//! Windows сама сообщает об изменениях в открытых папках, и список обновляется сразу.
//!
//! Пока папка под наблюдением, Windows не даёт переименовать папки над ней. Поэтому на время
//! своих операций наблюдение прекращается, а съёмные и сетевые диски не наблюдаются совсем:
//! иначе флешку не удалось бы извлечь. За ними следит проверка раз в секунду из `folder`.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    BusType1394, BusTypeMmc, BusTypeSd, BusTypeUsb, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, OPEN_EXISTING,
    ReadDirectoryChangesW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

/// Первое изменение видно сразу, а если они идут одно за другим, паузы растут.
const PAUSE: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(1);
/// После такой тишины следующее изменение снова видно сразу.
const QUIET: Duration = Duration::from_secs(2);
/// Папку сейчас открыть нельзя: через столько попробовать ещё раз.
const RETRY: Duration = Duration::from_secs(1);
/// Дольше операция не ждёт, пока наблюдение прекратится.
const RELEASE: Duration = Duration::from_secs(1);

struct Event(HANDLE);

// SAFETY: событием Windows можно пользоваться из любого потока.
unsafe impl Send for Event {}
// SAFETY: то же самое.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Self {
        // SAFETY: событие без имени, сбрасывается само; закроет Drop.
        Self(unsafe { CreateEventW(null(), 0, 0, null()) })
    }

    fn set(&self) {
        // SAFETY: событие действительно.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: событие своё и закрывается один раз.
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Default)]
struct State {
    /// Папки и сколько в них записей.
    wanted: Vec<(PathBuf, usize)>,
    paused: usize,
    /// Наблюдение прекращено, папки свободны.
    released: bool,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    wake: Event,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Watch {
    shared: Arc<Shared>,
    changed: Receiver<PathBuf>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.state().closed = true;
        self.shared.wake.set();
    }
}

/// Пока живёт, ни одна папка не наблюдается.
pub struct Pause(Arc<Shared>);

impl Pause {
    /// Ждёт, пока Windows отпустит папки. Не для потока окна.
    pub fn wait(&self) {
        let busy = |state: &mut State| !state.released;
        let _ = self.0.changed.wait_timeout_while(self.0.state(), RELEASE, busy);
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        self.0.state().paused -= 1;
        self.0.wake.set();
    }
}

impl Watch {
    pub fn start(ctx: egui::Context) -> Self {
        let state = Mutex::new(State { released: true, ..State::default() });
        let shared = Arc::new(Shared { state, changed: Condvar::new(), wake: Event::new() });
        let (reply, changed) = channel();
        let own = Arc::clone(&shared);
        std::thread::spawn(move || {
            run(&own, |path| {
                let _ = reply.send(path.to_owned());
                ctx.request_repaint();
            });
        });
        Self { shared, changed }
    }

    /// За какими папками следить. Можно вызывать каждый кадр.
    pub fn follow(&self, wanted: Vec<(PathBuf, usize)>) {
        let mut state = self.shared.state();
        let same = state.wanted.iter().map(|(path, _)| path).eq(wanted.iter().map(|(path, _)| path));
        state.wanted = wanted;
        drop(state);
        if !same {
            self.shared.wake.set();
        }
    }

    /// Папки, в которых что-то изменилось.
    pub fn changed(&self) -> Vec<PathBuf> {
        self.changed.try_iter().collect()
    }

    pub fn pause(&self) -> Pause {
        let mut state = self.shared.state();
        state.paused += 1;
        state.released = false;
        drop(state);
        self.shared.wake.set();
        Pause(Arc::clone(&self.shared))
    }
}

fn run(shared: &Shared, report: impl Fn(&Path)) {
    let mut open: Vec<Folder> = Vec::new();
    loop {
        let wanted = {
            let state = shared.state();
            if state.closed {
                return;
            }
            if state.paused > 0 { Vec::new() } else { state.wanted.clone() }
        };
        open.retain(|folder| wanted.iter().any(|(path, _)| *path == folder.path));
        {
            let mut state = shared.state();
            state.released = open.is_empty();
            shared.changed.notify_all();
        }
        let mut until: Option<Instant> = None;
        let mut sooner = |at: Instant| until = Some(until.map_or(at, |until| until.min(at)));
        let now = Instant::now();
        for (path, _) in &wanted {
            if open.iter().any(|folder| folder.path == *path) || !is_fixed(path) {
                continue;
            }
            // Пока открывали прошлую папку, могла начаться операция.
            if shared.state().paused > 0 {
                break;
            }
            shared.state().released = false;
            match Folder::open(path) {
                Some(folder) => open.push(folder),
                None => sooner(now + RETRY),
            }
        }
        for folder in &mut open {
            if let Some(at) = folder.resume {
                if at > now {
                    sooner(at);
                } else if !folder.ask() {
                    folder.gone = true;
                }
            }
        }
        // Папку удалили или отключили её диск.
        if open.iter().any(|folder| folder.gone) {
            open.iter().filter(|folder| folder.gone).for_each(|folder| report(&folder.path));
            open.retain(|folder| !folder.gone);
            sooner(now + RETRY);
        }

        let mut events = vec![shared.wake.0];
        events.extend(open.iter().filter(|folder| folder.resume.is_none()).map(|folder| folder.event.0));
        let wait = until.map_or(INFINITE, |at| at.saturating_duration_since(now).as_millis() as u32 + 1);
        // SAFETY: события живут дольше ожидания. Событие папки не сбрасывается само.
        unsafe { WaitForMultipleObjects(events.len() as u32, events.as_ptr(), 0, wait) };
        for folder in open.iter_mut().filter(|folder| folder.resume.is_none()) {
            if folder.is_changed() {
                let count = wanted.iter().find(|(path, _)| *path == folder.path).map_or(0, |(_, count)| *count);
                folder.rest(count);
                report(&folder.path);
            }
        }
    }
}

/// То, что заполняет Windows. Пока вопрос не закрыт, эта память не должна двигаться.
struct Answer {
    state: OVERLAPPED,
    /// Что именно изменилось, нам не важно, поэтому хватает небольшого места.
    data: [u32; 256],
}

struct Folder {
    path: PathBuf,
    handle: HANDLE,
    event: Event,
    answer: Box<Answer>,
    /// Вопрос сейчас не задан: задать его в это время.
    resume: Option<Instant>,
    pause: Duration,
    last: Option<Instant>,
    gone: bool,
}

impl Folder {
    fn open(path: &Path) -> Option<Self> {
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: имя завершено нулём. Папку по-прежнему можно удалить или переименовать.
        let handle = unsafe {
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;
            CreateFileW(name.as_ptr(), FILE_LIST_DIRECTORY, share, null(), OPEN_EXISTING, flags, null_mut())
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut folder = Self {
            path: path.to_owned(),
            handle,
            // SAFETY: событие без имени; сбрасывает его Windows, когда задан новый вопрос.
            event: Event(unsafe { CreateEventW(null(), 1, 0, null()) }),
            answer: Box::new(Answer { state: OVERLAPPED::default(), data: [0; 256] }),
            resume: Some(Instant::now()),
            pause: PAUSE,
            last: None,
            gone: false,
        };
        folder.ask().then_some(folder)
    }

    /// Просит Windows сообщить о следующем изменении. Те, что были между вопросами, она помнит.
    fn ask(&mut self) -> bool {
        let what = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        self.answer.state = OVERLAPPED { hEvent: self.event.0, ..Default::default() };
        let size = size_of_val(&self.answer.data) as u32;
        // SAFETY: прошлый вопрос уже закрыт; память живёт в куче, пока не закрыт этот.
        let asked = unsafe {
            let data = self.answer.data.as_mut_ptr().cast();
            ReadDirectoryChangesW(self.handle, data, size, 0, what, null_mut(), &mut self.answer.state, None)
        };
        if asked != 0 {
            self.resume = None;
        }
        asked != 0
    }

    fn is_changed(&self) -> bool {
        // SAFETY: событие действительно.
        unsafe { WaitForSingleObject(self.event.0, 0) == WAIT_OBJECT_0 }
    }

    fn rest(&mut self, count: usize) {
        let now = Instant::now();
        self.pause = match self.last {
            Some(last) if now - last < QUIET => (self.pause * 2).min(LONGEST),
            _ => PAUSE,
        };
        self.last = Some(now);
        // Большую папку долго перечитывать.
        let least = Duration::from_millis(count as u64 / 50);
        self.resume = Some(now + self.pause.max(least));
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // SAFETY: незакрытый вопрос отменяется, и только после этого освобождается его память.
        unsafe {
            if self.resume.is_none() {
                CancelIoEx(self.handle, &self.answer.state);
                let mut size = 0;
                GetOverlappedResult(self.handle, &self.answer.state, &mut size, 1);
            }
            CloseHandle(self.handle);
        }
    }
}

/// Диск внутри компьютера: его не извлекают на ходу.
fn is_fixed(path: &Path) -> bool {
    let root = path.ancestors().last().unwrap_or(path).to_string_lossy();
    let Some(letter) = root.strip_suffix(":\\") else { return false };
    let wide = |text: String| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let mut about = STORAGE_DEVICE_DESCRIPTOR::default();
    // SAFETY: строки завершены нулём, размеры структур указаны верно, диск только спрашивают.
    unsafe {
        if GetDriveTypeW(wide(format!("{letter}:\\")).as_ptr()) != DRIVE_FIXED {
            return false;
        }
        let name = wide(format!("\\\\.\\{letter}:"));
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let disk = CreateFileW(name.as_ptr(), 0, share, null(), OPEN_EXISTING, 0, null_mut());
        if disk == INVALID_HANDLE_VALUE {
            return true;
        }
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty,
            QueryType: PropertyStandardQuery,
            ..Default::default()
        };
        let mut size = 0;
        DeviceIoControl(
            disk,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut about).cast(),
            size_of_val(&about) as u32,
            &mut size,
            null_mut(),
        );
        CloseHandle(disk);
    }
    // Если диск не ответил, здесь нули: такой наблюдается как обычный.
    about.RemovableMedia == 0 && ![BusTypeUsb, BusTypeSd, BusTypeMmc, BusType1394].contains(&about.BusType)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder as Temp;

    fn waits(watch: &Watch, path: &Path) -> bool {
        (0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            watch.changed().iter().any(|changed| changed == path)
        })
    }

    #[test]
    fn hears_changes_and_lets_go() {
        let temp = Temp::new("watch");
        let inner = temp.0.join("внешняя").join("внутренняя");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(is_fixed(&inner), "временная папка на съёмном диске, проверить нельзя");
        let watch = Watch::start(egui::Context::default());
        watch.follow(vec![(inner.clone(), 0), (temp.0.clone(), 0)]);
        std::thread::sleep(Duration::from_millis(100));
        // Новый файл, новый размер того же файла, удаление.
        std::fs::write(inner.join("а.txt"), "1").unwrap();
        assert!(waits(&watch, &inner));
        std::thread::sleep(Duration::from_millis(1200));
        watch.changed();
        std::fs::write(inner.join("а.txt"), "12345").unwrap();
        assert!(waits(&watch, &inner));
        std::fs::remove_file(inner.join("а.txt")).unwrap();
        assert!(waits(&watch, &inner));
        // Во второй папке своё.
        temp.file("б.txt", 1);
        assert!(waits(&watch, &temp.0));

        // Папку над открытой Windows не отдаёт, пока наблюдение не прекращено.
        let (outer, other) = (temp.0.join("внешняя"), temp.0.join("другая"));
        assert!(std::fs::rename(&outer, &other).is_err());
        let pause = watch.pause();
        pause.wait();
        std::fs::rename(&outer, &other).unwrap();
        std::fs::rename(&other, &outer).unwrap();
        drop(pause);
        std::thread::sleep(Duration::from_millis(100));
        watch.changed();
        std::fs::write(inner.join("в.txt"), "1").unwrap();
        assert!(waits(&watch, &inner), "после операции наблюдение продолжается");

        // Саму открытую папку можно удалить и создать заново.
        std::fs::remove_dir_all(&inner).unwrap();
        assert!(waits(&watch, &inner));
        std::fs::create_dir(&inner).unwrap();
        std::thread::sleep(RETRY + Duration::from_millis(1200));
        watch.changed();
        std::fs::write(inner.join("г.txt"), "1").unwrap();
        assert!(waits(&watch, &inner));
        assert!(!is_fixed(Path::new("\\\\localhost\\C$\\")));
    }

    #[test]
    fn busy_folder_does_not_flood() {
        let temp = Temp::new("watch-busy");
        let watch = Watch::start(egui::Context::default());
        watch.follow(vec![(temp.0.clone(), 0)]);
        std::thread::sleep(Duration::from_millis(100));
        let end = Instant::now() + Duration::from_secs(3);
        let mut told = 0;
        while Instant::now() < end {
            temp.file("журнал.txt", 1);
            told += watch.changed().len();
        }
        assert!((3..=8).contains(&told), "{told}");
    }
}
