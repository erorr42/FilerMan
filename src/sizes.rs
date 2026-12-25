//! Размеры папок: считаются в фоне для папок, которые сейчас открыты. Только чтение.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

use crate::folder::{Entry, Known};

/// Размер моложе этого при возвращении в папку не пересчитывается.
const FRESH: Duration = Duration::from_secs(60);
/// Как часто показывать, сколько уже насчитано.
const SHOW_EVERY: Duration = Duration::from_millis(200);
/// Столько открытых папок помним.
const REMEMBER: usize = 200;
const REMOTE: u32 = 4;

struct Value {
    bytes: u64,
    known: Known,
    /// Пора пересчитать; старый размер пока виден.
    stale: bool,
    when: Instant,
}

/// Папка из списка, размер которой считается.
struct Root {
    name: OsString,
    bytes: AtomicU64,
    /// Сколько вложенных папок ещё не прочитано.
    left: AtomicUsize,
    denied: AtomicBool,
}

struct Shared {
    roots: Vec<Root>,
    /// Непрочитанные папки. Берём с конца: так очередь остаётся короткой.
    queue: Mutex<Vec<(usize, PathBuf)>>,
    more: Condvar,
    left: AtomicUsize,
    stop: AtomicBool,
}

/// Идущий подсчёт. Если папку закрыли, останавливается сам.
struct Job(Arc<Shared>);

impl Drop for Job {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
        self.0.more.notify_all();
    }
}

#[derive(Default)]
pub struct Sizes {
    known: HashMap<PathBuf, HashMap<OsString, Value>>,
    jobs: HashMap<PathBuf, Job>,
    shown: Option<Instant>,
    /// Растёт, когда меняются размеры: по нему видно, что список пора обновить.
    pub version: u64,
}

impl Sizes {
    /// Забирает насчитанное. `open` — папки, которые сейчас видны.
    pub fn receive(&mut self, ctx: &egui::Context, open: &[&Path]) {
        self.jobs.retain(|path, _| open.contains(&path.as_path()));
        if self.known.len() > REMEMBER {
            self.known.retain(|path, _| open.contains(&path.as_path()));
        }
        if self.jobs.is_empty() {
            return;
        }
        let over = self.jobs.values().any(|job| job.0.left.load(Ordering::Acquire) == 0);
        if !over && self.shown.is_some_and(|shown| shown.elapsed() < SHOW_EVERY) {
            ctx.request_repaint_after(SHOW_EVERY);
            return;
        }
        self.shown = Some(Instant::now());
        self.version += 1;
        for (path, Job(job)) in &self.jobs {
            let known = self.known.entry(path.clone()).or_default();
            for root in &job.roots {
                let done = root.left.load(Ordering::Acquire) == 0;
                let bytes = root.bytes.load(Ordering::Relaxed);
                let state = match (done, root.denied.load(Ordering::Relaxed)) {
                    (false, _) => Known::Counting,
                    (true, false) => Known::Exact,
                    (true, true) => Known::AtLeast,
                };
                let now = Instant::now();
                match known.get_mut(&root.name) {
                    // Прежний размер виден, пока не готов новый.
                    Some(old) if !done && old.known != Known::Counting => {}
                    // Готовое не трогаем, иначе потеряется просьба пересчитать.
                    Some(old) if done && old.known != Known::Counting && !old.stale => {}
                    Some(old) => *old = Value { bytes, known: state, stale: false, when: now },
                    None => {
                        let value = Value { bytes, known: state, stale: false, when: now };
                        known.insert(root.name.clone(), value);
                    }
                }
            }
        }
        self.jobs.retain(|_, job| job.0.left.load(Ordering::Acquire) > 0);
        if !self.jobs.is_empty() {
            ctx.request_repaint_after(SHOW_EVERY);
        }
    }

    pub fn is_counting(&self, folder: &Path) -> bool {
        self.jobs.contains_key(folder)
    }

    /// Папку открыли заново или нажали F5 (`all`).
    pub fn renew(&mut self, folder: &Path, all: bool) {
        if let Some(known) = self.known.get_mut(folder) {
            // Недосчитанное начинаем сначала.
            known.retain(|_, value| value.known != Known::Counting);
            known.values_mut().for_each(|v| v.stale |= all || v.when.elapsed() > FRESH);
        }
        self.jobs.remove(folder);
        self.version += 1;
    }

    /// Программа изменила этот файл или папку: размеры всех папок над ним устарели.
    pub fn touched(&mut self, path: &Path) {
        for above in path.ancestors() {
            if let (Some(folder), Some(name)) = (above.parent(), above.file_name())
                && (self.known.get(folder).is_some_and(|known| known.contains_key(name))
                    || self.jobs.contains_key(folder))
            {
                if let Some(value) = self.known.get_mut(folder).and_then(|k| k.get_mut(name)) {
                    value.stale = true;
                }
                // Идущий подсчёт мог уже пройти это место.
                if self.jobs.remove(folder).is_some() {
                    self.renew(folder, false);
                }
                self.version += 1;
            }
        }
    }

    /// Записывает размеры в список и начинает считать недостающее.
    pub fn fill(&mut self, ctx: &egui::Context, folder: &Path, entries: &mut [Entry], hidden: bool) {
        let known = self.known.get(folder);
        let mut need = Vec::new();
        for entry in entries.iter_mut().filter(|e| e.is_dir) {
            let value = known.and_then(|known| known.get(&entry.name));
            (entry.size, entry.known) = value.map_or((0, Known::No), |v| (v.bytes, v.known));
            if !entry.is_link && (hidden || !entry.hidden) && value.is_none_or(|v| v.stale) {
                need.push(entry.name.clone());
            }
        }
        if need.is_empty() || self.jobs.contains_key(folder) || is_remote(folder) {
            return;
        }
        let threads = threads(folder);
        self.jobs.insert(folder.to_owned(), start(ctx, folder, need, threads, true));
        ctx.request_repaint_after(SHOW_EVERY);
    }
}

fn start(ctx: &egui::Context, folder: &Path, names: Vec<OsString>, threads: usize, calm: bool) -> Job {
    let queue: Vec<_> = names.iter().map(|name| folder.join(name)).enumerate().rev().collect();
    let root = |name| Root {
        name,
        bytes: AtomicU64::new(0),
        left: AtomicUsize::new(1),
        denied: AtomicBool::new(false),
    };
    let shared = Arc::new(Shared {
        left: AtomicUsize::new(queue.len()),
        roots: names.into_iter().map(root).collect(),
        queue: Mutex::new(queue),
        more: Condvar::new(),
        stop: AtomicBool::new(false),
    });
    for _ in 0..threads {
        let (ctx, shared) = (ctx.clone(), Arc::clone(&shared));
        std::thread::spawn(move || {
            if calm {
                // SAFETY: псевдодескриптор своего потока действителен всегда.
                // Диск и процессор сначала достаются остальным программам.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            }
            work(&ctx, &shared);
        });
    }
    Job(shared)
}

fn work(ctx: &egui::Context, shared: &Shared) {
    let mut inner = Vec::new();
    loop {
        let (at, path) = {
            let Ok(mut queue) = shared.queue.lock() else { return };
            loop {
                if shared.stop.load(Ordering::Relaxed) || shared.left.load(Ordering::Acquire) == 0 {
                    return;
                }
                if let Some(next) = queue.pop() {
                    break next;
                }
                let Ok(woken) = shared.more.wait(queue) else { return };
                queue = woken;
            }
        };
        let root = &shared.roots[at];
        let bytes = read(&path, &shared.stop, &mut inner, &root.denied);
        root.bytes.fetch_add(bytes, Ordering::Relaxed);
        if !inner.is_empty() {
            root.left.fetch_add(inner.len(), Ordering::Relaxed);
            shared.left.fetch_add(inner.len(), Ordering::Relaxed);
            let Ok(mut queue) = shared.queue.lock() else { return };
            queue.extend(inner.drain(..).map(|path| (at, path)));
            drop(queue);
            shared.more.notify_all();
        }
        root.left.fetch_sub(1, Ordering::Release);
        if shared.left.fetch_sub(1, Ordering::Release) == 1 {
            // Замок нужен, чтобы никто не уснул между проверкой и этим сигналом.
            drop(shared.queue.lock());
            shared.more.notify_all();
            ctx.request_repaint();
        }
    }
}

/// Сумма файлов прямо в этой папке; вложенные папки складываются в `inner`.
fn read(path: &Path, stop: &AtomicBool, inner: &mut Vec<PathBuf>, denied: &AtomicBool) -> u64 {
    const CLOUD: u32 = FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    let Ok(items) = std::fs::read_dir(path) else {
        denied.store(true, Ordering::Relaxed);
        return 0;
    };
    let mut bytes = 0;
    for item in items {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Some(about) = item.as_ref().ok().and_then(|item| item.metadata().ok()) else {
            denied.store(true, Ordering::Relaxed);
            continue;
        };
        if about.is_file() {
            bytes += about.file_size();
        } else if about.is_dir() && about.file_attributes() & CLOUD != 0 {
            // Чтение такой папки запросило бы её список из облака.
            denied.store(true, Ordering::Relaxed);
        } else if about.is_dir() {
            // Ссылки сюда не попадают: они ведут в другое место и могут замкнуться в круг.
            inner.extend(item.map(|item| item.path()));
        }
    }
    bytes
}

/// По сети обход занял бы очень много времени.
fn is_remote(folder: &Path) -> bool {
    let Some(root) = folder.ancestors().last() else { return true };
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: путь завершён нулём.
    root.as_os_str().to_string_lossy().starts_with("\\\\")
        || unsafe { GetDriveTypeW(wide.as_ptr()) } == REMOTE
}

/// Обычный жёсткий диск от нескольких потоков только замедлится.
pub fn threads(folder: &Path) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    if seeks(folder) { 1 } else { (cores / 2).clamp(1, 4) }
}

/// Есть ли у диска подвижные головки. Если Windows не знает, считаем, что есть.
fn seeks(folder: &Path) -> bool {
    let root = folder.ancestors().last().unwrap_or(folder).to_string_lossy();
    let device = format!("\\\\.\\{}", root.trim_end_matches('\\'));
    let wide: Vec<u16> = device.encode_utf16().chain([0]).collect();
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut length = 0;
    // SAFETY: диск открывается без права чтения, размеры буферов верны, дескриптор закрывается.
    let ok = unsafe {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let disk = CreateFileW(wide.as_ptr(), 0, share, null(), OPEN_EXISTING, 0, null_mut());
        if disk == INVALID_HANDLE_VALUE {
            return true;
        }
        let ok = DeviceIoControl(
            disk,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut length,
            null_mut(),
        );
        CloseHandle(disk);
        ok != 0
    };
    !ok || answer.IncursSeekPenalty != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    fn count(folder: &Path, names: &[&str], threads: usize, calm: bool) -> Vec<(u64, bool)> {
        let names = names.iter().map(OsString::from).collect();
        let job = start(&egui::Context::default(), folder, names, threads, calm);
        while job.0.left.load(Ordering::Acquire) > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let roots = job.0.roots.iter();
        roots.map(|r| (r.bytes.load(Ordering::Relaxed), r.denied.load(Ordering::Relaxed))).collect()
    }

    #[test]
    fn adds_up_everything_inside() {
        let folder = Folder::new("sizes");
        std::fs::create_dir_all(folder.0.join("а/б/в")).unwrap();
        std::fs::create_dir_all(folder.0.join("пусто")).unwrap();
        for (name, size) in [("а/1", 1000), ("а/б/2", 200), ("а/б/в/3", 30), ("рядом", 9)] {
            folder.file(name, size);
        }
        for i in 0..300 {
            std::fs::create_dir_all(folder.0.join(format!("много/{i}/внутри"))).unwrap();
            folder.file(&format!("много/{i}/внутри/файл"), 7);
        }
        // Ссылка на папку выше: без защиты обход не кончился бы.
        let link = folder.0.join("а").join("круг");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &folder.0])
            .output()
            .unwrap();
        assert!(made.status.success());
        for threads in [1, 4] {
            let sizes = count(&folder.0, &["а", "пусто", "много", "нет такой"], threads, true);
            assert_eq!(sizes, [(1230, false), (0, false), (2100, false), (0, true)]);
        }
        std::fs::remove_dir(link).unwrap();
    }

    #[test]
    fn knows_the_disk() {
        assert!(is_remote(Path::new("\\\\server\\share\\x")));
        assert!(!is_remote(Path::new(&std::env::temp_dir())));
        assert!((1..=4).contains(&threads(&std::env::temp_dir())));
    }

    /// cargo test --release -- --ignored --nocapture counting_speed
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn counting_speed() {
        for drive in 'C'..='H' {
            println!("{drive}: с головками {}", seeks(&PathBuf::from(format!("{drive}:\\"))));
        }
        let (folder, name) = (Path::new("C:\\"), ["Program Files"]);
        println!("разогрев: {:?}", count(folder, &name, 4, false));
        for (threads, calm) in [(1, false), (2, false), (4, false), (8, false), (4, true), (1, true)] {
            let start = Instant::now();
            count(folder, &name, threads, calm);
            println!("потоков {threads}, тихо {calm}: {:?}", start.elapsed());
        }
    }
}
