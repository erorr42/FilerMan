//! Содержимое папки: читается в фоне и появляется по мере чтения. Только чтение.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

use windows_sys::Win32::Globalization::{
    LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE, SORT_DIGITSASNUMBERS, SORT_STRINGSORT,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SYSTEM,
    GetLongPathNameW,
};

use crate::archive::{self, Zip};
use crate::inside;
use crate::lang::tr;
use crate::search::{self, Index};

/// Сколько окно ждёт папку, прежде чем показать пустой список: обычная папка успевает
/// прочитаться, и переход выглядит мгновенным.
const FIRST_WAIT: Duration = Duration::from_millis(25);

/// Что известно о размере папки.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Known {
    No,
    /// Ещё считается, пока столько.
    Counting,
    Exact,
    /// Часть содержимого прочитать нельзя.
    AtLeast,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: OsString,
    pub text: Box<str>,
    /// Имя маленькими буквами, для поиска.
    lower: Box<str>,
    /// У найденного на диске — папка, в которой оно лежит; `name` тогда путь от корня.
    pub place: Box<str>,
    /// Ключ порядка: сравнение ключей даёт тот же порядок, что и в Windows.
    key: Box<[u8]>,
    pub is_dir: bool,
    pub hidden: bool,
    /// Содержимое лежит в облаке: чтение файла запустило бы загрузку.
    pub in_cloud: bool,
    /// Папка-ссылка: её содержимое лежит в другом месте.
    pub is_link: bool,
    /// У папки — сумма всего внутри, насколько она известна.
    pub size: u64,
    pub known: Known,
    /// Время изменения, как хранит Windows: сотни наносекунд с 1601 года.
    pub modified: u64,
}

impl Entry {
    pub fn new(name: OsString, attributes: u32, size: u64, modified: u64) -> Self {
        const CLOUD: u32 = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN;
        let text = name.to_string_lossy().into_owned();
        Self {
            lower: text.to_lowercase().into(),
            key: sort_key(&text),
            text: text.into(),
            place: "".into(),
            name,
            is_dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            hidden: attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0,
            in_cloud: attributes & CLOUD != 0,
            is_link: false,
            size,
            known: Known::No,
            modified,
        }
    }

    /// Найденное поиском: `place` — путь от корня диска.
    pub fn found(root: &Path, place: OsString, attributes: u32, size: u64, modified: u64) -> Self {
        let path = root.join(&place);
        let entry = Self::new(path.file_name().unwrap_or_default().to_owned(), attributes, size, modified);
        let folder = path.parent().unwrap_or(root).display().to_string();
        Self { name: place, place: folder.into(), ..entry }
    }

    /// Расширение маленькими буквами, без точки.
    pub fn extension(&self) -> &str {
        match self.lower.rfind('.') {
            Some(at) if !self.is_dir => &self.lower[at + 1..],
            _ => "",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortBy {
    Name,
    /// По расширению.
    Kind,
    Size,
    Modified,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    pub sort: SortBy,
    pub descending: bool,
    pub hidden: bool,
    /// Плитки с миниатюрами вместо строк.
    pub tiles: bool,
}

pub enum Update {
    /// Время изменения папки до чтения.
    Stamp(Option<u64>),
    Entries(Vec<Entry>),
    /// Нашлось больше, чем показывается.
    Capped,
    /// Сколько файлов уже проверил поиск по содержимому.
    Looked(usize),
    Done,
    Failed(String),
}

/// Идущее чтение. Если оно больше не нужно, поток останавливается сам.
struct Reading {
    updates: Receiver<Update>,
    stop: Arc<AtomicBool>,
    /// Что уже пришло. При обновлении старый список виден, пока новый не готов целиком.
    fresh: Vec<Entry>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Номера видимых записей в нужном порядке.
    pub shown: Vec<u32>,
    pub error: Option<String>,
    pub capped: bool,
    pub looked: usize,
    /// Время изменения самой папки перед чтением: по нему видно, что пора обновиться.
    pub stamp: Option<u64>,
    reading: Option<Reading>,
    refreshing: bool,
    /// Растёт при каждом изменении списка.
    pub version: u64,
}

impl Listing {
    /// Читает папку. `keep` — та же папка обновляется, старый список пока остаётся.
    pub fn start(&mut self, ctx: &egui::Context, path: &Path, keep: bool) {
        if !keep {
            self.entries.clear();
            self.shown.clear();
        }
        let (ctx, path) = (ctx.clone(), path.to_owned());
        self.begin(keep, move |out, stop| {
            let _ = out.send(Update::Stamp(stamp(&path)));
            read(&ctx, &path, out, stop);
            ctx.request_repaint();
        });
    }

    /// Ищет на всём диске. `keep` — прошлое найденное остаётся, пока не готово новое.
    pub fn search(&mut self, ctx: &egui::Context, index: Arc<Index>, text: &str, hidden: bool, keep: bool) {
        if !keep {
            self.entries.clear();
            self.shown.clear();
        }
        let (ctx, text) = (ctx.clone(), text.to_owned());
        self.begin(keep, move |out, stop| {
            let send = |update| {
                let sent = out.send(update).is_ok();
                ctx.request_repaint();
                sent
            };
            search::run(&ctx, &index, &text, hidden, stop, &send);
            ctx.request_repaint();
        });
    }

    /// Ищет текст внутри файлов этой папки и всех вложенных.
    pub fn look_inside(&mut self, ctx: &egui::Context, root: &Path, text: &str, hidden: bool, keep: bool) {
        if !keep {
            self.entries.clear();
            self.shown.clear();
        }
        let (ctx, root, text) = (ctx.clone(), root.to_owned(), text.to_owned());
        self.begin(keep, move |out, stop| {
            inside::run(&root, &text, hidden, stop, &|update| {
                let sent = out.send(update).is_ok();
                ctx.request_repaint();
                sent
            });
        });
    }

    fn begin(&mut self, keep: bool, work: impl FnOnce(&Sender<Update>, &AtomicBool) + Send + 'static) {
        self.refreshing = keep;
        self.error = None;
        self.capped = false;
        self.looked = 0;
        self.stamp = None;
        let (out, updates) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::spawn(move || work(&out, &stopped));
        self.reading = Some(Reading { updates, stop, fresh: Vec::new() });
    }

    /// Пустой список: прежнее чтение останавливается.
    pub fn clear(&mut self) {
        *self = Self { version: self.version + 1, ..Self::default() };
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Забирает прочитанное. `true`, если список изменился и его нужно упорядочить.
    pub fn receive(&mut self, wait: bool) -> bool {
        let Some(reading) = &mut self.reading else { return false };
        let until = Instant::now() + FIRST_WAIT;
        let (mut changed, mut finished) = (false, false);
        loop {
            let left = if wait { until.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
            match reading.updates.recv_timeout(left) {
                Ok(Update::Entries(more)) if self.refreshing => reading.fresh.extend(more),
                Ok(Update::Entries(more)) => {
                    self.entries.extend(more);
                    changed = true;
                }
                Ok(Update::Stamp(stamp)) => self.stamp = stamp,
                Ok(Update::Capped) => self.capped = true,
                Ok(Update::Looked(count)) => self.looked = count,
                Ok(Update::Done) => finished = true,
                Ok(Update::Failed(error)) => {
                    self.entries.clear();
                    self.error = Some(error);
                    self.reading = None;
                    return true;
                }
                Err(_) => break,
            }
            if finished {
                if self.refreshing {
                    self.entries = std::mem::take(&mut reading.fresh);
                    changed = true;
                }
                self.reading = None;
                break;
            }
        }
        changed
    }

    pub fn arrange(&mut self, view: View, filter: &str) {
        self.version += 1;
        let filter = filter.trim().to_lowercase();
        let entries = &self.entries;
        self.shown.clear();
        self.shown.extend((0..entries.len() as u32).filter(|&i| {
            let e = &entries[i as usize];
            (view.hidden || !e.hidden) && e.lower.contains(&filter)
        }));
        self.shown.sort_unstable_by(|&a, &b| {
            let (a, b) = (&entries[a as usize], &entries[b as usize]);
            // У найденного на диске имена повторяются, тогда решает папка.
            let by_name = || a.key.cmp(&b.key).then_with(|| a.name.cmp(&b.name));
            let order = match view.sort {
                SortBy::Name => by_name(),
                SortBy::Kind => a.extension().cmp(b.extension()).then_with(by_name),
                // Пока размеры папок не посчитаны, они остаются по именам.
                SortBy::Size if a.is_dir && b.is_dir && a.size == b.size => return by_name(),
                SortBy::Size => a.size.cmp(&b.size).then_with(by_name),
                SortBy::Modified => a.modified.cmp(&b.modified).then_with(by_name),
            };
            // Папки всегда выше файлов.
            b.is_dir.cmp(&a.is_dir).then(if view.descending { order.reverse() } else { order })
        });
    }
}

fn read(ctx: &egui::Context, path: &Path, out: &Sender<Update>, stop: &AtomicBool) {
    if let Some((zip, inner)) = archive::split(path) {
        match Zip::open(&zip).and_then(|zip| zip.list(&inner)) {
            Ok(entries) => _ = out.send(Update::Entries(entries)).and_then(|()| out.send(Update::Done)),
            Err(error) => _ = out.send(Update::Failed(error)),
        }
        return;
    }
    // Большая папка показывается частями: первая сразу, следующие реже, чтобы не мешать.
    let mut pause = Duration::from_millis(15);
    let mut sent = Instant::now();
    let mut batch = Vec::new();
    let items = match std::fs::read_dir(path) {
        Ok(items) => items,
        Err(error) => {
            let _ = out.send(Update::Failed(describe(&error)));
            return;
        }
    };
    for item in items {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Сведения Windows отдаёт вместе с именем, отдельного обращения к файлу нет.
        let Ok(item) = item else { continue };
        let Ok(about) = item.metadata() else { continue };
        let (attributes, time) = (about.file_attributes(), about.last_write_time());
        let entry = Entry::new(item.file_name(), attributes, about.file_size(), time);
        batch.push(Entry { is_link: about.file_type().is_symlink(), ..entry });
        if batch.len() % 256 == 0 && sent.elapsed() > pause {
            if out.send(Update::Entries(std::mem::take(&mut batch))).is_err() {
                return;
            }
            ctx.request_repaint();
            pause = Duration::from_millis(250);
            sent = Instant::now();
        }
    }
    let _ = out.send(Update::Entries(batch));
    let _ = out.send(Update::Done);
}

pub fn describe(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(2 | 3 | 267) => tr("Папка не найдена", "Folder not found").into(),
        Some(5) => tr("Нет доступа к этой папке", "No access to this folder").into(),
        Some(21) => tr("Диск не готов: вставьте его или подключите заново", "The drive is not ready: insert it or connect it again").into(),
        Some(53 | 64 | 67 | 1231) => tr("Сетевая папка недоступна", "The network folder is unavailable").into(),
        _ => error.to_string(),
    }
}

/// Порядок имён как в Проводнике: без учёта регистра, «2» раньше «10».
fn sort_key(text: &str) -> Box<[u8]> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut key = [0u8; 4096];
    // SAFETY: длина строки в символах, длина буфера для ключа в байтах, как требует LCMAP_SORTKEY.
    let length = unsafe {
        LCMapStringEx(
            null(),
            LCMAP_SORTKEY | NORM_IGNORECASE | SORT_DIGITSASNUMBERS | SORT_STRINGSORT,
            wide.as_ptr(),
            wide.len() as i32,
            key.as_mut_ptr().cast(),
            key.len() as i32,
            null(),
            null_mut(),
            0,
        )
    };
    match length {
        1.. => key[..length as usize].into(),
        _ => text.to_lowercase().as_bytes().into(),
    }
}

type Question = (PathBuf, Option<u64>);

/// Проверяет в фоне, не изменились ли открытые папки. Папка при этом не остаётся занятой,
/// поэтому флешку можно извлечь, а папку удалить.
pub struct Watcher {
    ask: SyncSender<Question>,
    changed: Receiver<PathBuf>,
}

impl Watcher {
    pub fn start(ctx: egui::Context) -> Self {
        // Короткая очередь: если сетевая папка не отвечает, вопросы не копятся.
        let (ask, questions) = sync_channel::<Question>(2);
        let (reply, changed) = channel();
        std::thread::spawn(move || {
            while let Ok((path, known)) = questions.recv() {
                if stamp(&path) != known {
                    if reply.send(path).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
        Self { ask, changed }
    }

    pub fn ask(&self, path: &Path, known: Option<u64>) {
        let _ = self.ask.try_send((path.to_owned(), known));
    }

    pub fn changed(&self) -> Vec<PathBuf> {
        self.changed.try_iter().collect()
    }
}

fn stamp(path: &Path) -> Option<u64> {
    // Внутри архива всё меняется только вместе с ним.
    let zip = archive::split(path).map(|(zip, _)| zip);
    std::fs::metadata(zip.as_deref().unwrap_or(path)).ok().map(|m| m.last_write_time())
}

/// Полные имена вместо коротких вроде `RUNNER~1`: Windows отвечает полными, и пути должны совпадать.
pub fn long(path: &Path) -> PathBuf {
    if !path.to_string_lossy().contains('~') {
        return path.to_owned();
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut text = vec![0u16; 1024];
    loop {
        // SAFETY: строка с нулём на конце, длина буфера верная.
        let length = unsafe { GetLongPathNameW(wide.as_ptr(), text.as_mut_ptr(), text.len() as u32) } as usize;
        match length {
            0 => return path.to_owned(),
            _ if length < text.len() => return OsString::from_wide(&text[..length]).into(),
            _ => text.resize(length + 1, 0),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cmp::Ordering::{Equal, Less};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows_sys::Win32::UI::Shell::StrCmpLogicalW;

    /// Временная папка теста, удаляется вместе с содержимым.
    pub struct Folder(pub PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            let id = std::process::id();
            let path = std::env::temp_dir().join(format!("filer-test-{name}-{id}"));
            std::fs::create_dir_all(&path).unwrap();
            Self(long(&path))
        }

        pub fn file(&self, name: &str, size: usize) {
            std::fs::write(self.0.join(name), vec![b'x'; size]).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn short(path: &Path) -> PathBuf {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut text = [0u16; 1024];
        // SAFETY: строка с нулём на конце, длина буфера верная.
        let length = unsafe { GetShortPathNameW(wide.as_ptr(), text.as_mut_ptr(), text.len() as u32) } as usize;
        assert!(length > 0 && length < text.len());
        OsString::from_wide(&text[..length]).into()
    }

    pub const VIEW: View = View { sort: SortBy::Name, descending: false, hidden: false, tiles: false };

    fn names(listing: &Listing) -> Vec<&str> {
        listing.shown.iter().map(|&i| &*listing.entries[i as usize].text).collect()
    }

    fn load(path: &Path) -> Listing {
        let mut listing = Listing::default();
        listing.start(&egui::Context::default(), path, false);
        while listing.is_reading() {
            listing.receive(true);
        }
        listing
    }

    #[test]
    fn sorts_and_filters() {
        let folder = Folder::new("sort");
        std::fs::create_dir(folder.0.join("Яблоко")).unwrap();
        std::fs::create_dir(folder.0.join("арбуз")).unwrap();
        for (name, size) in [("файл10.txt", 5), ("Файл2.txt", 50), ("a.bin", 500)] {
            folder.file(name, size);
        }
        let mut listing = load(&folder.0);
        listing.arrange(VIEW, "");
        assert_eq!(names(&listing), ["арбуз", "Яблоко", "a.bin", "Файл2.txt", "файл10.txt"]);
        listing.arrange(View { sort: SortBy::Size, descending: true, ..VIEW }, "");
        assert_eq!(names(&listing), ["арбуз", "Яблоко", "a.bin", "Файл2.txt", "файл10.txt"]);
        listing.arrange(View { sort: SortBy::Size, ..VIEW }, "ФАЙЛ");
        assert_eq!(names(&listing), ["файл10.txt", "Файл2.txt"]);
        let entry = |name: &str| listing.entries.iter().find(|e| &*e.text == name).unwrap();
        assert_eq!((entry("a.bin").size, entry("a.bin").extension()), (500, "bin"));
        assert_eq!(entry("арбуз").extension(), "");
    }

    #[test]
    fn hidden_files_are_optional() {
        let hidden = Entry::new("desktop.ini".into(), FILE_ATTRIBUTE_HIDDEN, 1, 0);
        let mut listing = Listing { entries: vec![hidden], ..Listing::default() };
        listing.arrange(VIEW, "");
        assert!(listing.shown.is_empty());
        listing.arrange(View { hidden: true, ..VIEW }, "");
        assert_eq!(listing.shown.len(), 1);
    }

    #[test]
    fn explains_errors_and_refreshes_in_place() {
        let folder = Folder::new("errors");
        assert_eq!(load(&folder.0.join("нет")).error.unwrap(), "Папка не найдена");
        folder.file("один", 1);
        let mut listing = load(&folder.0);
        assert_eq!(listing.entries.len(), 1);
        let before = stamp(&folder.0);
        std::thread::sleep(Duration::from_millis(20));
        folder.file("два", 1);
        assert_ne!(stamp(&folder.0), before);
        listing.start(&egui::Context::default(), &folder.0, true);
        // Пока читается новый, старый список не пропадает.
        assert_eq!(listing.entries.len(), 1);
        while listing.is_reading() {
            listing.receive(true);
        }
        assert_eq!(listing.entries.len(), 2);
    }

    /// Порядок сверяется с функцией, которой пользуется сам Проводник.
    #[test]
    fn order_is_the_same_as_in_explorer() {
        let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
        let mut listing = load(&windir.join("System32"));
        listing.arrange(View { hidden: true, ..VIEW }, "");
        let wide = |i: u32| -> Vec<u16> {
            listing.entries[i as usize].text.encode_utf16().chain([0]).collect()
        };
        let (mut wrong, mut all) = (Vec::new(), 0);
        for pair in listing.shown.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            if listing.entries[a as usize].is_dir != listing.entries[b as usize].is_dir {
                continue;
            }
            all += 1;
            // SAFETY: обе строки завершены нулём.
            let order = unsafe { StrCmpLogicalW(wide(a).as_ptr(), wide(b).as_ptr()) }.cmp(&0);
            if !matches!(order, Less | Equal) {
                wrong.push((&listing.entries[a as usize].text, &listing.entries[b as usize].text));
            }
        }
        println!("пар {all}, иначе {}: {:?}", wrong.len(), &wrong[..wrong.len().min(8)]);
        assert!(all > 1000 && wrong.len() * 100 < all, "{} из {all}", wrong.len());
    }

    /// cargo test --release -- --ignored --nocapture reading_speed
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn reading_speed() {
        let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
        for name in ["System32", "WinSxS", "WinSxS\\Manifests"] {
            let path = windir.join(name);
            for _ in 0..3 {
                let start = Instant::now();
                let mut listing = Listing::default();
                listing.start(&egui::Context::default(), &path, false);
                while listing.entries.is_empty() && listing.is_reading() {
                    listing.receive(true);
                }
                let first = start.elapsed();
                while listing.is_reading() {
                    listing.receive(true);
                }
                let read = start.elapsed();
                listing.arrange(VIEW, "");
                let total = start.elapsed();
                let start = Instant::now();
                listing.arrange(VIEW, "microsoft");
                println!(
                    "{name}: {} записей, первые {first:?}, все {read:?}, с сортировкой {total:?}, поиск {:?}",
                    listing.entries.len(),
                    start.elapsed()
                );
            }
        }
    }
}
