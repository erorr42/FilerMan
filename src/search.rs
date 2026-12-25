//! Поиск по имени на всём диске. Имена собираются один раз и запоминаются, поэтому следующие
//! поиски почти мгновенные. Только чтение, внутрь файлов поиск не заглядывает.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, OPEN_EXISTING,
    WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

use crate::folder::{Entry, Update, describe};
use crate::sizes;

/// Больше строк человек всё равно не просмотрит.
pub const LIMIT: usize = 10_000;
/// Список имён старше этого при новом поиске перечитывается в фоне.
const FRESH: Duration = Duration::from_secs(120);
/// Сколько помнить имена после того, как поиск закрыт: они занимают десятки мегабайт.
const KEEP: Duration = Duration::from_secs(300);
/// Недочитанный диск, который больше не нужен, бросаем быстрее.
const PATIENCE: Duration = Duration::from_secs(3);
/// Сколько имён просматривать, не выпуская список из рук.
const STEP: usize = 20_000;

const DIR: u8 = 1;
const HIDDEN: u8 = 2;
/// Номер самого диска среди имён.
const ROOT: u32 = 0;
const NOWHERE: u32 = u32::MAX;

struct Item {
    /// Где начинается имя; кончается оно там, где начинается следующее.
    at: u32,
    parent: u32,
    flags: u8,
}

#[derive(Default)]
struct Names {
    /// Все имена подряд, в том виде, в каком их хранит `OsStr`.
    text: Vec<u8>,
    items: Vec<Item>,
    /// Появилось после чтения диска: пути от корня.
    extra: Vec<OsString>,
    done: bool,
    error: Option<String>,
}

impl Names {
    fn push(&mut self, name: &OsStr, parent: u32, attributes: u32) -> u32 {
        const UNSEEN: u32 = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
        let mut flags = if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 { DIR } else { 0 };
        flags |= if attributes & UNSEEN != 0 { HIDDEN } else { 0 };
        let id = self.items.len() as u32;
        self.items.push(Item { at: self.text.len() as u32, parent, flags });
        self.text.extend_from_slice(name.as_encoded_bytes());
        id
    }

    /// Хватит ли номеров: на диске может быть и больше четырёх миллиардов букв.
    fn is_full(&self) -> bool {
        self.text.len() > u32::MAX as usize - (1 << 20)
    }

    fn name(&self, id: usize) -> &[u8] {
        let end = self.items.get(id + 1).map_or(self.text.len(), |next| next.at as usize);
        &self.text[self.items[id].at as usize..end]
    }

    /// Путь от корня диска. `None`, если это корзина, потерянная запись или то, что скрыто.
    fn place(&self, id: usize, hidden: bool) -> Option<OsString> {
        let mut chain = Vec::with_capacity(16);
        let mut at = id as u32;
        while at != ROOT {
            let item = self.items.get(at as usize)?;
            // Испорченная таблица диска могла бы замкнуть путь в круг.
            if (item.flags & HIDDEN != 0 && !hidden) || chain.len() > 1000 {
                return None;
            }
            chain.push(at as usize);
            at = item.parent;
        }
        let top = self.name(*chain.last()?);
        if top.eq_ignore_ascii_case(b"$Recycle.Bin") {
            return None;
        }
        let mut path = Vec::with_capacity(chain.len() * 16);
        for &id in chain.iter().rev() {
            if !path.is_empty() {
                path.push(b'\\');
            }
            path.extend_from_slice(self.name(id));
        }
        // SAFETY: это целые имена из `OsStr`, между ними только обычная черта.
        Some(unsafe { OsString::from_encoded_bytes_unchecked(path) })
    }

    /// Просматривает имена начиная с `from` и складывает подходящие пути в `hits`.
    fn scan(&self, from: &mut usize, query: &Query, hidden: bool, hits: &mut Vec<OsString>) {
        let end = (*from + STEP).min(self.items.len());
        let mut lower = Vec::new();
        while *from < end && hits.len() < 500 {
            let id = *from;
            *from += 1;
            if id != ROOT as usize && query.matches(self.name(id), &mut lower) {
                hits.extend(self.place(id, hidden));
            }
        }
    }
}

struct Query(Vec<u8>);

impl Query {
    fn new(text: &str) -> Self {
        Self(text.trim().to_lowercase().into_bytes())
    }

    /// Имя сравнивается маленькими буквами, как и поиск внутри папки.
    fn matches(&self, name: &[u8], lower: &mut Vec<u8>) -> bool {
        lower.clear();
        if name.is_ascii() {
            lower.extend(name.iter().map(u8::to_ascii_lowercase));
        } else {
            lower.extend_from_slice(String::from_utf8_lossy(name).to_lowercase().as_bytes());
        }
        let Some((&first, rest)) = self.0.split_first() else { return true };
        let last = (lower.len() + 1).saturating_sub(self.0.len());
        (0..last).any(|at| lower[at] == first && lower[at + 1..].starts_with(rest))
    }
}

/// Имена одного диска: готовые или ещё читаются.
pub struct Index {
    pub id: u64,
    root: PathBuf,
    names: RwLock<Names>,
    /// Сколько имён уже прочитано, для строки внизу.
    count: AtomicUsize,
    stop: AtomicBool,
    done: AtomicBool,
    since: Instant,
}

impl Index {
    fn new(root: &Path) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut names = Names::default();
        names.push(OsStr::new(""), NOWHERE, FILE_ATTRIBUTE_DIRECTORY);
        Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            root: root.to_owned(),
            names: RwLock::new(names),
            count: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
            since: Instant::now(),
        })
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    fn finish(&self, ctx: &egui::Context, error: Option<String>) {
        if let Ok(mut names) = self.names.write() {
            names.done = true;
            names.error = error;
            names.text.shrink_to_fit();
            names.items.shrink_to_fit();
        }
        self.done.store(true, Ordering::Release);
        ctx.request_repaint();
    }
}

/// Что помнится об одном диске.
struct Disk {
    ready: Option<Arc<Index>>,
    coming: Option<Arc<Index>>,
    used: Instant,
    /// На диске что-то изменила сама программа.
    stale: bool,
}

impl Drop for Disk {
    fn drop(&mut self) {
        for index in self.ready.iter().chain(&self.coming) {
            index.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Перечитывать ли диск, если имена уже есть.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Renew {
    No,
    IfOld,
    Now,
}

#[derive(Default)]
pub struct Searcher {
    disks: HashMap<PathBuf, Disk>,
}

impl Searcher {
    /// Имена диска. Если их ещё нет, чтение начинается сейчас.
    pub fn open(&mut self, ctx: &egui::Context, root: &Path, renew: Renew) -> Arc<Index> {
        let disk = self.disks.entry(root.to_owned()).or_insert_with(|| Disk {
            ready: None,
            coming: None,
            used: Instant::now(),
            stale: false,
        });
        disk.used = Instant::now();
        disk.settle();
        let old = disk.ready.as_ref().is_some_and(|index| {
            let failed = index.names.read().is_ok_and(|names| names.error.is_some());
            failed || disk.stale || index.since.elapsed() > FRESH
        });
        let need = disk.ready.is_none() || renew == Renew::Now || (renew == Renew::IfOld && old);
        if need && disk.coming.is_none() {
            disk.stale = false;
            // Первого чтения человек ждёт, а повторное не должно мешать остальным программам.
            disk.coming = Some(build(ctx, root, disk.ready.is_some()));
        }
        let index = disk.ready.as_ref().or(disk.coming.as_ref());
        Arc::clone(index.expect("одно из двух всегда есть"))
    }

    /// Самые свежие готовые имена.
    pub fn ready(&mut self, root: &Path) -> Option<&Arc<Index>> {
        let disk = self.disks.get_mut(root)?;
        disk.settle();
        disk.ready.as_ref()
    }

    /// Диск, который сейчас читается.
    pub fn coming(&self, root: &Path) -> Option<&Arc<Index>> {
        self.disks.get(root)?.coming.as_ref()
    }

    /// Забывает диски, на которых давно не ищут. `open` — где поиск сейчас открыт.
    pub fn tidy(&mut self, open: &[&Path]) {
        self.disks.retain(|root, disk| {
            if open.contains(&root.as_path()) {
                disk.used = Instant::now();
            }
            if disk.used.elapsed() > PATIENCE
                && let Some(index) = disk.coming.take_if(|index| !index.is_done())
            {
                index.stop.store(true, Ordering::Relaxed);
            }
            let known = disk.ready.is_some() || disk.coming.is_some();
            known && disk.used.elapsed() < KEEP
        });
    }

    /// Программа изменила файлы. `made` — что появилось на новых местах.
    pub fn touched(&mut self, made: &[PathBuf]) {
        for (root, disk) in &mut self.disks {
            disk.stale = true;
            for index in disk.ready.iter().chain(&disk.coming) {
                if let Ok(mut names) = index.names.write() {
                    let inner = made.iter().filter_map(|path| path.strip_prefix(root).ok());
                    names.extra.extend(inner.map(|path| path.as_os_str().to_owned()));
                }
            }
        }
    }
}

impl Disk {
    fn settle(&mut self) {
        if let Some(index) = self.coming.take_if(|index| index.is_done()) {
            self.ready = Some(index);
        }
    }
}

fn build(ctx: &egui::Context, root: &Path, calm: bool) -> Arc<Index> {
    let index = Index::new(root);
    let (ctx, shared) = (ctx.clone(), Arc::clone(&index));
    std::thread::spawn(move || {
        // С правами администратора все имена можно взять сразу из таблицы диска.
        match read_table(&shared) {
            Some(names) => {
                shared.count.store(names.items.len(), Ordering::Relaxed);
                if let Ok(mut place) = shared.names.write() {
                    let extra = std::mem::take(&mut place.extra);
                    *place = Names { extra, ..names };
                }
                shared.finish(&ctx, None);
            }
            None => {
                let threads = sizes::threads(&shared.root);
                walk(&ctx, &shared, threads, calm);
            }
        }
    });
    index
}

struct Walk {
    /// Непрочитанные папки. Берём с конца: так очередь остаётся короткой.
    queue: Mutex<Vec<(u32, PathBuf)>>,
    more: Condvar,
    left: AtomicUsize,
}

fn walk(ctx: &egui::Context, index: &Arc<Index>, threads: usize, calm: bool) {
    let shared = Walk {
        queue: Mutex::new(vec![(ROOT, index.root.clone())]),
        more: Condvar::new(),
        left: AtomicUsize::new(1),
    };
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                if calm {
                    // SAFETY: псевдодескриптор своего потока действителен всегда.
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
                }
                walk_part(index, &shared);
                // Остальные могли уснуть, пока поиск закрывали.
                drop(shared.queue.lock());
                shared.more.notify_all();
            });
        }
    });
    // Пустой корень — это диск, который не удалось открыть.
    let error = std::fs::read_dir(&index.root).err().map(|error| describe(&error));
    index.finish(ctx, error);
}

fn walk_part(index: &Index, shared: &Walk) {
    let (mut found, mut inner) = (Vec::new(), Vec::new());
    loop {
        let (parent, path) = {
            let Ok(mut queue) = shared.queue.lock() else { return };
            loop {
                if index.stop.load(Ordering::Relaxed) || shared.left.load(Ordering::Acquire) == 0 {
                    return;
                }
                if let Some(next) = queue.pop() {
                    break next;
                }
                // Просьба остановиться приходит без сигнала, поэтому спим недолго.
                let Ok((woken, _)) = shared.more.wait_timeout(queue, Duration::from_millis(100)) else {
                    return;
                };
                queue = woken;
            }
        };
        read_folder(index, &path, &mut found);
        if !found.is_empty() {
            let Ok(mut names) = index.names.write() else { return };
            if !names.is_full() {
                for (name, attributes, enter) in found.drain(..) {
                    let id = names.push(&name, parent, attributes);
                    if enter {
                        inner.push((id, path.join(name)));
                    }
                }
            }
            index.count.store(names.items.len(), Ordering::Relaxed);
        }
        if !inner.is_empty() {
            shared.left.fetch_add(inner.len(), Ordering::Relaxed);
            let Ok(mut queue) = shared.queue.lock() else { return };
            queue.append(&mut inner);
            drop(queue);
            shared.more.notify_all();
        }
        if shared.left.fetch_sub(1, Ordering::Release) == 1 {
            drop(shared.queue.lock());
            shared.more.notify_all();
        }
    }
}

/// Имена прямо в этой папке; третье — заходить ли внутрь.
fn read_folder(index: &Index, path: &Path, found: &mut Vec<(OsString, u32, bool)>) {
    const CLOUD: u32 = FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    let Ok(items) = std::fs::read_dir(verbatim(path)) else { return };
    let at_root = path == index.root;
    for item in items.flatten() {
        if index.stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(about) = item.metadata() else { continue };
        let (name, attributes) = (item.file_name(), about.file_attributes());
        if at_root && name.eq_ignore_ascii_case("$Recycle.Bin") {
            continue;
        }
        // Ссылки ведут в другое место и могут замкнуться в круг, а список облачной папки
        // пришлось бы запрашивать из сети.
        let enter = about.is_dir() && attributes & CLOUD == 0;
        found.push((name, attributes, enter));
    }
}

/// Путь, для которого Windows не ограничивает длину.
fn verbatim(path: &Path) -> PathBuf {
    let text = path.as_os_str();
    let bytes = text.as_encoded_bytes();
    let mut long = OsString::from(match bytes {
        [_, b':', b'\\', ..] => "\\\\?\\",
        _ => "",
    });
    long.push(text);
    long.into()
}

/// Ищет в именах и отдаёт найденное со сведениями о файлах. Работает в своём потоке.
pub fn run(
    ctx: &egui::Context,
    index: &Index,
    text: &str,
    hidden: bool,
    stop: &AtomicBool,
    out: &dyn Fn(Update) -> bool,
) {
    let query = Query::new(text);
    let mut new: HashSet<OsString> =
        index.names.read().map(|names| names.extra.iter().cloned().collect()).unwrap_or_default();
    let (mut from, mut hits, mut batch, mut total) = (0, Vec::new(), Vec::new(), 0);
    let mut pause = Duration::from_millis(15);
    let mut sent = Instant::now();
    let mut over = false;
    while !over {
        let idle;
        if stop.load(Ordering::Relaxed) {
            return;
        }
        {
            let Ok(names) = index.names.read() else { return };
            // Быстрая таблица заменяет список целиком, но только пока в нём один корень.
            names.scan(&mut from, &query, hidden, &mut hits);
            let caught_up = from == names.items.len();
            over = names.done && caught_up;
            idle = caught_up && !over && hits.is_empty();
            if over && let Some(error) = &names.error {
                out(Update::Failed(error.clone()));
                return;
            }
        }
        if over {
            // Появившееся позже чтения диска; то, что нашлось и так, второй раз не нужно.
            hits.iter().for_each(|hit| _ = new.remove(hit));
            let mut lower = Vec::new();
            hits.extend(new.drain().filter(|path| {
                let name = Path::new(path).file_name().unwrap_or_default();
                query.matches(name.as_encoded_bytes(), &mut lower)
            }));
        }
        for hit in hits.drain(..) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if !over {
                new.remove(&hit);
            }
            // Имена могли устареть: чего на диске уже нет, того нет и в списке.
            batch.extend(look(&index.root, hit).filter(|entry| hidden || !entry.hidden));
            if total + batch.len() >= LIMIT {
                out(Update::Entries(batch));
                out(Update::Capped);
                out(Update::Done);
                return;
            }
        }
        if !batch.is_empty() && sent.elapsed() > pause {
            total += batch.len();
            if !out(Update::Entries(std::mem::take(&mut batch))) {
                return;
            }
            pause = Duration::from_millis(250);
            sent = Instant::now();
        }
        if idle {
            // Догнали чтение диска: ждём новых имён. Счётчик внизу окна тоже обновится.
            std::thread::sleep(Duration::from_millis(30));
            if sent.elapsed() > Duration::from_millis(250) {
                sent = Instant::now();
                ctx.request_repaint();
            }
        }
    }
    out(Update::Entries(batch));
    out(Update::Done);
}

/// Сведения о найденном файле. Сам файл при этом не открывается.
fn look(root: &Path, place: OsString) -> Option<Entry> {
    /// Признак ссылки в номере точки повторного разбора.
    const LINK: u32 = 0x2000_0000;
    let path = verbatim(&root.join(&place));
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut about = WIN32_FIND_DATAW::default();
    // SAFETY: путь завершён нулём, ответ пишется в свою структуру, поиск закрывается.
    unsafe {
        let level = FindExInfoBasic;
        let found =
            FindFirstFileExW(wide.as_ptr(), level, (&raw mut about).cast(), FindExSearchNameMatch, null(), 0);
        if found == INVALID_HANDLE_VALUE {
            return None;
        }
        FindClose(found);
    }
    let whole = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    let size = whole(about.nFileSizeHigh, about.nFileSizeLow);
    let modified = whole(about.ftLastWriteTime.dwHighDateTime, about.ftLastWriteTime.dwLowDateTime);
    let link = about.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && about.dwReserved0 & LINK != 0;
    let mut entry = Entry::found(root, place, about.dwFileAttributes, size, modified);
    entry.is_link = link;
    Some(entry)
}

/// Все имена NTFS одним чтением. Без прав администратора Windows не открывает диск, и тогда
/// `None`: остаётся обычный обход.
fn read_table(index: &Index) -> Option<Names> {
    let letter = match index.root.as_os_str().as_encoded_bytes() {
        [letter, b':', b'\\'] => char::from(*letter),
        _ => return None,
    };
    let device: Vec<u16> = format!("\\\\.\\{letter}:").encode_utf16().chain([0]).collect();
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    // SAFETY: имя завершено нулём, диск открывается только для чтения.
    let disk =
        unsafe { CreateFileW(device.as_ptr(), GENERIC_READ, share, null(), OPEN_EXISTING, 0, null_mut()) };
    if disk == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut table = Table::default();
    let ok = read_records(disk, index, &mut table);
    // SAFETY: дескриптор открыт выше и больше не нужен.
    unsafe { CloseHandle(disk) };
    (ok && !index.stop.load(Ordering::Relaxed)).then(|| table.names())
}

fn read_records(disk: HANDLE, index: &Index, table: &mut Table) -> bool {
    const END: i32 = 38;
    let mut ask = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: i64::MAX };
    // Из u64, чтобы записи лежали на выровненных адресах, как их ждёт Windows.
    let mut buffer = vec![0u64; 32 * 1024];
    loop {
        let mut length = 0;
        // SAFETY: размеры буферов верны, ответ пишется только в них.
        let ok = unsafe {
            DeviceIoControl(
                disk,
                FSCTL_ENUM_USN_DATA,
                (&raw const ask).cast(),
                size_of_val(&ask) as u32,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer[..]) as u32,
                &mut length,
                null_mut(),
            )
        };
        if ok == 0 {
            return std::io::Error::last_os_error().raw_os_error() == Some(END) && table.found > 0;
        }
        // SAFETY: Windows заполнила столько байтов этого буфера.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), length as usize) };
        let Some(next) = table.take(bytes) else { return false };
        // Номер должен расти, иначе чтение не кончилось бы.
        if next <= ask.StartFileReferenceNumber || index.stop.load(Ordering::Relaxed) || table.names.is_full() {
            return false;
        }
        ask.StartFileReferenceNumber = next;
        index.count.store(table.found, Ordering::Relaxed);
    }
}

/// Записи таблицы NTFS: у каждой свой номер и номер папки, папка может встретиться позже файла.
struct Table {
    names: Names,
    /// По номеру записи диска — наш номер.
    ids: Vec<u32>,
    found: usize,
}

impl Default for Table {
    fn default() -> Self {
        let mut names = Names::default();
        names.push(OsStr::new(""), NOWHERE, FILE_ATTRIBUTE_DIRECTORY);
        Self { names, ids: Vec::new(), found: 0 }
    }
}

impl Table {
    /// Корневая папка у NTFS всегда под этим номером.
    const TOP: u32 = 5;

    /// Разбирает одну порцию и возвращает номер, с которого просить следующую.
    /// `None`, если записи не такие, как ожидалось.
    fn take(&mut self, bytes: &[u8]) -> Option<u64> {
        let number = |at: usize, size: usize| -> Option<u64> {
            let part = bytes.get(at..at + size)?;
            Some(part.iter().rev().fold(0, |sum, &byte| sum << 8 | u64::from(byte)))
        };
        let next = number(0, 8)?;
        let mut at = 8;
        while at < bytes.len() {
            let length = number(at, 4)? as usize;
            if length < 60 || at + length > bytes.len() || number(at + 4, 2)? != 2 {
                return None;
            }
            // Старшие 16 битов — счётчик повторного использования записи.
            let record = |at| number(at, 8).and_then(|id| u32::try_from(id & 0xFFFF_FFFF_FFFF).ok());
            let (id, parent) = (record(at + 8)?, record(at + 16)?);
            let attributes = number(at + 52, 4)? as u32;
            let (size, start) = (number(at + 56, 2)? as usize, number(at + 58, 2)? as usize);
            if start + size > length {
                return None;
            }
            let name = &bytes[at + start..at + start + size];
            let wide: Vec<u16> = name.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
            if id != Self::TOP {
                let ours = self.names.push(&OsString::from_wide(&wide), parent, attributes);
                let id = id as usize;
                // Больше записей, чем бывает на самом большом диске: таблица испорчена.
                if id > 1 << 28 {
                    return None;
                }
                if id >= self.ids.len() {
                    self.ids.resize((id + 1).max(self.ids.len() * 3 / 2), NOWHERE);
                }
                self.ids[id] = ours;
                self.found += 1;
            }
            at += length;
        }
        Some(next)
    }

    /// Заменяет номера папок на наши.
    fn names(mut self) -> Names {
        for item in self.names.items.iter_mut().skip(1) {
            item.parent = match item.parent {
                Self::TOP => ROOT,
                parent => self.ids.get(parent as usize).copied().unwrap_or(NOWHERE),
            };
        }
        self.names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;
    use std::cell::RefCell;

    /// Ищет до конца и возвращает пути найденного по порядку имён.
    fn find(index: &Index, text: &str, hidden: bool) -> Vec<String> {
        let found = RefCell::new(Vec::new());
        run(&egui::Context::default(), index, text, hidden, &AtomicBool::new(false), &|update| {
            match update {
                Update::Entries(more) => {
                    found.borrow_mut().extend(more.iter().map(|e| e.name.to_string_lossy().into_owned()));
                }
                Update::Failed(error) => found.borrow_mut().push(error),
                _ => {}
            }
            true
        });
        let mut found = found.into_inner();
        found.sort();
        found
    }

    fn sample(name: &str) -> Folder {
        let folder = Folder::new(name);
        std::fs::create_dir_all(folder.0.join("Отчёты/2024/Старые")).unwrap();
        std::fs::create_dir_all(folder.0.join("$Recycle.Bin")).unwrap();
        for file in ["Отчёт.txt", "Отчёты/отчёт 1.txt", "Отчёты/2024/Старые/ОТЧЁТ.TXT", "Отчёты/2024/photo.JPG"] {
            folder.file(file, 5);
        }
        folder.file("$Recycle.Bin/отчёт удалённый.txt", 1);
        folder
    }

    #[test]
    fn finds_names_everywhere() {
        let folder = sample("everywhere");
        let ctx = egui::Context::default();
        for calm in [false, true] {
            // Поиск начинается сразу, пока диск ещё читается, и всё равно находит всё.
            let index = build(&ctx, &folder.0, calm);
            let all = ["Отчёт.txt", "Отчёты", "Отчёты\\2024\\Старые\\ОТЧЁТ.TXT", "Отчёты\\отчёт 1.txt"];
            assert_eq!(find(&index, " отчёт ", false), all);
            assert_eq!(find(&index, "photo.jpg", false), ["Отчёты\\2024\\photo.JPG"]);
            assert_eq!(find(&index, "нет такого", false), [""; 0]);
        }
    }

    #[test]
    fn forgets_what_is_gone_and_learns_what_is_new() {
        let folder = sample("changes-search");
        let ctx = egui::Context::default();
        let mut searcher = Searcher::default();
        let index = searcher.open(&ctx, &folder.0, Renew::IfOld);
        assert_eq!(find(&index, "1.txt", false), ["Отчёты\\отчёт 1.txt"]);
        let (old, new) = (folder.0.join("Отчёты/отчёт 1.txt"), folder.0.join("Отчёты").join("новый 1.txt"));
        std::fs::rename(old, &new).unwrap();
        assert_eq!(find(&index, "1.txt", false), [""; 0]);
        // Дважды: одно и то же не должно показаться два раза.
        searcher.touched(&[new.clone(), new, folder.0.join("Отчёт.txt")]);
        assert_eq!(find(&index, "1.txt", false), ["Отчёты\\новый 1.txt"]);
        assert_eq!(find(&index, "отчёт.txt", false), ["Отчёт.txt", "Отчёты\\2024\\Старые\\ОТЧЁТ.TXT"]);
        // Новый поиск видит, что имена устарели, и перечитывает диск, а старые пока годятся.
        assert_eq!(searcher.open(&ctx, &folder.0, Renew::IfOld).id, index.id);
        while !searcher.coming(&folder.0).is_none_or(|index| index.is_done()) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let fresh = Arc::clone(searcher.ready(&folder.0).unwrap());
        assert_ne!(fresh.id, index.id);
        assert_eq!(find(&fresh, "1.txt", false), ["Отчёты\\новый 1.txt"]);
        // Поиск закрыт, а имена пока помнятся.
        searcher.tidy(&[]);
        assert!(searcher.ready(&folder.0).is_some());
    }

    #[test]
    fn explains_missing_disk_and_stops() {
        let folder = Folder::new("missing-search");
        let index = build(&egui::Context::default(), &folder.0.join("нет"), false);
        assert_eq!(find(&index, "x", false), ["Папка не найдена"]);
        // Корзина исчезла вместе с чтением: зависнуть поиск не должен.
        let index = Index::new(&folder.0);
        run(&egui::Context::default(), &index, "x", false, &AtomicBool::new(true), &|_| panic!("ничего не ждём"));
    }

    /// Записи в том виде, в каком их отдаёт NTFS.
    fn record(id: u64, parent: u64, attributes: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let length = (60 + name.len()).next_multiple_of(8);
        let mut bytes = vec![0; length];
        // Старшие биты — счётчик, он не должен мешать.
        let count = 7 << 48;
        bytes[0..4].copy_from_slice(&(length as u32).to_le_bytes());
        bytes[4] = 2;
        bytes[8..16].copy_from_slice(&(id | count).to_le_bytes());
        bytes[16..24].copy_from_slice(&(parent | count).to_le_bytes());
        bytes[52..56].copy_from_slice(&attributes.to_le_bytes());
        bytes[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        bytes[58] = 60;
        bytes[60..60 + name.len()].copy_from_slice(&name);
        bytes
    }

    #[test]
    fn understands_the_disk_table() {
        const FOLDER: u32 = FILE_ATTRIBUTE_DIRECTORY;
        let mut table = Table::default();
        let bytes = [
            99u64.to_le_bytes().to_vec(),
            // Файл раньше своей папки.
            record(70, 60, 0, "кот.jpg"),
            record(60, 50, FOLDER, "Лето"),
            record(50, 5, FOLDER, "Фото"),
            record(5, 5, FOLDER, "."),
            record(80, 5, FOLDER | FILE_ATTRIBUTE_HIDDEN, "Тайное"),
            record(81, 80, 0, "кот 2.jpg"),
            record(82, 5, FOLDER, "$RECYCLE.BIN"),
            record(83, 82, 0, "кот 3.jpg"),
            record(84, 4000, 0, "кот без папки.jpg"),
            // Папки, замкнутые друг на друга.
            record(90, 91, FOLDER, "а"),
            record(91, 90, FOLDER, "б"),
            record(92, 91, 0, "кот в круге.jpg"),
        ];
        assert_eq!(table.take(&bytes.concat()), Some(99));
        let names = table.names();
        let search = |hidden| {
            let (mut from, mut hits, query) = (0, Vec::new(), Query::new("КОТ"));
            names.scan(&mut from, &query, hidden, &mut hits);
            assert_eq!(from, names.items.len());
            hits
        };
        assert_eq!(search(false), ["Фото\\Лето\\кот.jpg"]);
        assert_eq!(search(true), ["Фото\\Лето\\кот.jpg", "Тайное\\кот 2.jpg"]);
        // Обрезанная или незнакомая запись не принимается.
        assert_eq!(Table::default().take(&bytes.concat()[..100]), None);
        let mut other = [vec![0; 8], record(70, 5, 0, "x")].concat();
        other[12] = 3;
        assert_eq!(Table::default().take(&other), None);
    }

    /// cargo test --release -- --ignored --nocapture disk_search_speed
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn disk_search_speed() {
        let root = PathBuf::from(std::env::var("FILER_DISK").unwrap_or("C:\\".into()));
        let ctx = egui::Context::default();
        let start = Instant::now();
        let table = read_table(&Index::new(&root)).map(|names| names.items.len());
        println!("таблица диска: {table:?} имён за {:?}", start.elapsed());
        let start = Instant::now();
        let index = build(&ctx, &root, false);
        let first = RefCell::new(None);
        run(&ctx, &index, "notepad.exe", false, &AtomicBool::new(false), &|update| {
            if matches!(&update, Update::Entries(more) if !more.is_empty()) {
                first.borrow_mut().get_or_insert_with(|| start.elapsed());
            }
            true
        });
        println!("обход: {} имён, первое найдено за {:?}, всё за {:?}", index.count(), first.borrow(), start.elapsed());
        {
            let names = index.names.read().unwrap();
            println!("память: {} МБ", (names.text.len() + names.items.len() * size_of::<Item>()) >> 20);
        }
        for text in ["notepad.exe", "отчёт", "windows", "e"] {
            for _ in 0..2 {
                let start = Instant::now();
                let count = find(&index, text, false).len();
                println!("снова «{text}»: {count} за {:?}", start.elapsed());
            }
        }
    }
}
