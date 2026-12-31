//! Архивы ZIP: что внутри и как это достать. Сам архив никогда не меняется, новые делает `pack`.
//!
//! Путь внутри архива выглядит как обычный: `C:\фото.zip\лето\море.jpg`.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, LocalFileTimeToFileTime,
};
use windows_sys::Win32::System::WindowsProgramming::DosDateTimeToFileTime;

use crate::dialog::Progress;
use crate::folder::{Entry, Known};
use crate::lang::{say, tr};

/// Оглавление больше этого бывает только у испорченных архивов.
const MOST: u64 = 1 << 30;
pub const END: u32 = 0x0605_4b50;
pub const END64: u32 = 0x0606_4b50;
pub const LOCATOR64: u32 = 0x0706_4b50;
pub const ITEM: u32 = 0x0201_4b50;
pub const LOCAL: u32 = 0x0403_4b50;

struct Item {
    /// Путь внутри архива: через `\`, без черты в начале и в конце.
    name: String,
    is_dir: bool,
    size: u64,
    packed: u64,
    method: u16,
    locked: bool,
    crc: u32,
    /// Где в архиве лежит сам файл.
    at: u64,
    modified: u64,
}

pub struct Zip {
    path: PathBuf,
    items: Vec<Item>,
}

/// Архив и путь внутри него. `None` — это обычное место на диске.
pub fn split(path: &Path) -> Option<(PathBuf, PathBuf)> {
    // Папок с «.zip» в имени мало, поэтому диск почти никогда не спрашиваем.
    let zip = path.ancestors().find(|part| is_zip(part) && part.is_file())?;
    Some((zip.to_owned(), path.strip_prefix(zip).ok()?.to_owned()))
}

pub fn is_zip(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Лежит ли это внутри архива. Сам архив — обычный файл.
pub fn is_inside(path: &Path) -> bool {
    split(path).is_some_and(|(_, inner)| !inner.as_os_str().is_empty())
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> u64 {
    let mut whole = [0; 8];
    whole[..N].copy_from_slice(&bytes[at..at + N]);
    u64::from_le_bytes(whole)
}

fn broken() -> String {
    tr("Архив повреждён", "The archive is damaged").into()
}

impl Zip {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let items = table(&mut file).map_err(|e| e.to_string())?.ok_or_else(broken)?;
        let items = parse(&items).ok_or_else(broken)?;
        Ok(Self { path: path.to_owned(), items })
    }

    /// Содержимое одной папки архива, как у обычной.
    pub fn list(&self, inner: &Path) -> Result<Vec<Entry>, String> {
        let base = inner.to_string_lossy().to_lowercase();
        let mut found = base.is_empty();
        let mut files = Vec::new();
        let mut folders: HashMap<String, (String, u64, u64)> = HashMap::new();
        for item in &self.items {
            let Some(rest) = under(&item.name, &base) else { continue };
            found = true;
            if rest.is_empty() {
                continue;
            }
            match rest.split_once('\\') {
                None if !item.is_dir => {
                    files.push(Entry::new(rest.into(), FILE_ATTRIBUTE_NORMAL, item.size, item.modified));
                }
                // Папки бывают и без собственной записи: о них говорят только пути файлов.
                other => {
                    let name = other.map_or(rest, |(first, _)| first);
                    let folder = folders.entry(name.to_lowercase()).or_insert_with(|| (name.to_owned(), 0, 0));
                    folder.1 = folder.1.saturating_add(item.size);
                    folder.2 = folder.2.max(item.modified);
                }
            }
        }
        if !found {
            return Err(tr("Папка не найдена", "Folder not found").into());
        }
        // Повторы в архиве бывают: важна последняя запись.
        let mut seen = HashSet::new();
        let mut entries: Vec<Entry> = files.into_iter().rev().filter(|e| seen.insert(e.text.to_lowercase())).collect();
        entries.extend(folders.into_values().map(|(name, size, modified)| {
            let mut entry = Entry::new(name.into(), FILE_ATTRIBUTE_DIRECTORY, size, modified);
            entry.known = Known::Exact;
            entry
        }));
        Ok(entries)
    }

    /// Достаёт файлы и папки из `inner` в папку `to`. Возвращает, где они теперь лежат.
    pub fn extract(&self, inner: &[PathBuf], to: &Path) -> Result<Vec<PathBuf>, String> {
        let mut file = File::open(&self.path).map_err(|e| e.to_string())?;
        // Если архив скачан из интернета, об этом должны знать и файлы из него: Windows
        // предупредит перед запуском программы.
        let mark = std::fs::read(stream(&self.path)).ok();
        let mut result = Vec::new();
        for wanted in inner {
            let base = wanted.to_string_lossy().to_lowercase();
            let top = to.join(safe(&wanted.file_name().unwrap_or_default().to_string_lossy()));
            let mut found = false;
            for item in &self.items {
                let Some(rest) = under(&item.name, &base) else { continue };
                found = true;
                let place = rest.split('\\').filter(|part| !part.is_empty()).fold(top.clone(), |path, part| path.join(safe(part)));
                self.unpack(&mut file, item, &place, mark.as_deref(), &Progress::default())
                    .map_err(|error| format!("{}: {error}", item.name))?;
            }
            if !found {
                return Err(say!("{}: нет в архиве", "{}: not in the archive", wanted.display()));
            }
            result.push(top);
        }
        Ok(result)
    }

    /// Достаёт в новую папку `to` всё, что лежит в папке `inner`; пустая строка — весь архив.
    pub fn extract_all(&self, inner: &str, to: &Path, progress: &Progress) -> Result<(), String> {
        let mut file = File::open(&self.path).map_err(|e| e.to_string())?;
        let mark = std::fs::read(stream(&self.path)).ok();
        let base = inner.to_lowercase();
        std::fs::create_dir(to).map_err(|e| e.to_string())?;
        for item in &self.items {
            let Some(rest) = under(&item.name, &base) else { continue };
            let place = rest.split('\\').filter(|part| !part.is_empty()).fold(to.to_owned(), |path, part| path.join(safe(part)));
            self.unpack(&mut file, item, &place, mark.as_deref(), progress)
                .map_err(|error| format!("{}: {error}", item.name))?;
        }
        Ok(())
    }

    /// Папка, в которой лежит всё остальное, если она такая одна.
    pub fn only_folder(&self) -> Option<&str> {
        let first = self.items.first()?.name.split('\\').next()?;
        let same = |item: &Item| under(&item.name, &first.to_lowercase()).is_some_and(|rest| item.is_dir || !rest.is_empty());
        self.items.iter().all(same).then_some(first)
    }

    /// Сколько места займёт всё, что внутри.
    pub fn size(&self) -> u64 {
        self.items.iter().fold(0, |sum, item| sum.saturating_add(item.size))
    }

    /// Небольшой файл целиком в память.
    pub fn read(&self, name: &str, most: u64) -> Option<Vec<u8>> {
        let item = self.items.iter().rev().find(|item| item.name.eq_ignore_ascii_case(name) && item.size <= most)?;
        let mut bytes = Vec::new();
        copy(&mut File::open(&self.path).ok()?, item, &mut bytes).ok()?;
        Some(bytes)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|item| item.name.as_str())
    }

    fn unpack(&self, file: &mut File, item: &Item, place: &Path, mark: Option<&[u8]>, progress: &Progress) -> Result<(), String> {
        let text = |e: std::io::Error| e.to_string();
        if item.is_dir {
            return std::fs::create_dir_all(place).map_err(text);
        }
        std::fs::create_dir_all(place.parent().unwrap_or(place)).map_err(text)?;
        let mut out = File::create(place).map_err(text)?;
        copy(file, item, &mut Counted { out: &mut out, progress })?;
        // Дата не так важна, чтобы из-за неё отказываться от файла.
        if let Some(time) = item.modified.checked_sub(116_444_736_000_000_000) {
            let _ = out.set_modified(UNIX_EPOCH + Duration::from_nanos(time.saturating_mul(100)));
        }
        drop(out);
        if let Some(mark) = mark {
            // На диске без потоков, например FAT, пометить нечем.
            let _ = std::fs::write(stream(place), mark);
        }
        Ok(())
    }
}

/// Считает записанное и останавливается, когда просят.
struct Counted<'a> {
    out: &'a mut File,
    progress: &'a Progress,
}

impl Write for Counted<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.progress.is_stopped() {
            return Err(std::io::Error::other(tr("остановлено", "stopped")));
        }
        let length = self.out.write(bytes)?;
        self.progress.add(length as u64);
        Ok(length)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Отметка Windows о том, откуда взялся файл.
fn stream(path: &Path) -> OsString {
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    name
}

/// Остаток пути, если он лежит в `base` или совпадает с ним.
fn under<'a>(name: &'a str, base: &str) -> Option<&'a str> {
    if base.is_empty() {
        return Some(name);
    }
    // Длина строки в маленьких буквах бывает другой, поэтому части сравниваются по одной.
    let mut rest = name;
    for wanted in base.split('\\') {
        let (part, after) = rest.split_once('\\').unwrap_or((rest, ""));
        if part.to_lowercase() != wanted {
            return None;
        }
        rest = after;
    }
    Some(rest)
}

/// Буквы, которых в имени файла Windows быть не может.
pub fn safe(name: &str) -> String {
    let name: String = name.chars().map(|c| if "/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
    let trimmed = name.trim_end_matches([' ', '.']);
    if trimmed.is_empty() { "_".into() } else { trimmed.to_owned() }
}

/// Оглавление архива как есть. `None` — это не архив ZIP.
fn table(file: &mut File) -> std::io::Result<Option<Vec<u8>>> {
    let length = file.seek(SeekFrom::End(0))?;
    // Запись о конце лежит последней, после неё бывает только примечание до 64 КБ.
    let tail = length.min(22 + 65_535 + 20);
    file.seek(SeekFrom::Start(length - tail))?;
    let mut end = vec![0; tail as usize];
    file.read_exact(&mut end)?;
    let last = (0..end.len().saturating_sub(21)).rev().find(|&at| number::<4>(&end, at) == u64::from(END));
    let Some(at) = last else { return Ok(None) };
    let (mut size, mut start) = (number::<4>(&end, at + 12), number::<4>(&end, at + 16));
    let mut finish = length - tail + at as u64;
    if at >= 20 && number::<4>(&end, at - 20) == u64::from(LOCATOR64) {
        // Большой архив: настоящие числа лежат в отдельной записи.
        let mut big = [0; 56];
        file.seek(SeekFrom::Start(number::<8>(&end, at - 20 + 8)))?;
        file.read_exact(&mut big)?;
        if number::<4>(&big, 0) == u64::from(END64) {
            (size, start) = (number::<8>(&big, 40), number::<8>(&big, 48));
            finish = number::<8>(&end, at - 20 + 8);
        }
    }
    if size > MOST || start.checked_add(size).is_none_or(|to| to > finish) {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![0; size as usize];
    file.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}

fn parse(mut rest: &[u8]) -> Option<Vec<Item>> {
    let mut items = Vec::new();
    while !rest.is_empty() {
        if rest.len() < 46 || number::<4>(rest, 0) != u64::from(ITEM) {
            return None;
        }
        let [name, extra, note] = [28, 30, 32].map(|at| number::<2>(rest, at) as usize);
        let whole = 46 + name + extra + note;
        if rest.len() < whole {
            return None;
        }
        let (flags, method) = (number::<2>(rest, 8), number::<2>(rest, 10) as u16);
        let (mut packed, mut size, mut at) = (number::<4>(rest, 20), number::<4>(rest, 24), number::<4>(rest, 42));
        // Числа, которым не хватило места, лежат в дополнении в этом же порядке.
        let mut more = &rest[46 + name..46 + name + extra];
        while more.len() >= 4 {
            let (kind, length) = (number::<2>(more, 0), number::<2>(more, 2) as usize);
            let body = more.get(4..4 + length)?;
            if kind == 1 {
                let mut numbers = body.as_chunks::<8>().0.iter().map(|bytes| u64::from_le_bytes(*bytes));
                for value in [&mut size, &mut packed, &mut at] {
                    if *value == u64::from(u32::MAX) {
                        *value = numbers.next()?;
                    }
                }
            }
            more = &more[4 + length..];
        }
        let raw = &rest[46..46 + name];
        let text = match flags & 0x800 {
            0 => oem(raw),
            _ => String::from_utf8_lossy(raw).into_owned(),
        };
        let text = text.replace('/', "\\");
        let is_dir = text.ends_with('\\');
        // «..» и диск в пути вывели бы файл за пределы папки: так делают только вредоносные архивы.
        let outside = text.split('\\').any(|part| part == "..") || text.contains(':');
        let parts: Vec<&str> = text.split('\\').filter(|part| !part.is_empty() && *part != ".").collect();
        if !outside && !parts.is_empty() {
            items.push(Item {
                name: parts.join("\\"),
                is_dir,
                size: if is_dir { 0 } else { size },
                packed,
                method,
                locked: flags & 1 != 0,
                crc: number::<4>(rest, 16) as u32,
                at,
                modified: time(number::<2>(rest, 14) as u16, number::<2>(rest, 12) as u16),
            });
        }
        rest = &rest[whole..];
    }
    Some(items)
}

/// Имена без пометки UTF-8 записаны в старой кодировке: у русской Windows это 866.
fn oem(raw: &[u8]) -> String {
    let mut wide = vec![0u16; raw.len()];
    // SAFETY: длины буферов настоящие; одному байту соответствует не больше одной единицы.
    let length = unsafe {
        MultiByteToWideChar(CP_OEMCP, 0, raw.as_ptr(), raw.len() as i32, wide.as_mut_ptr(), wide.len() as i32)
    };
    String::from_utf16_lossy(&wide[..length.max(0) as usize])
}

/// Дата MS-DOS по местному времени — в то, как её хранит Windows. Ноль, если даты нет.
fn time(date: u16, time: u16) -> u64 {
    let (mut local, mut utc) = (FILETIME::default(), FILETIME::default());
    // SAFETY: указатели ведут на локальные переменные.
    let ok = unsafe {
        DosDateTimeToFileTime(date, time, &mut local) != 0 && LocalFileTimeToFileTime(&local, &mut utc) != 0
    };
    if ok { u64::from(utc.dwHighDateTime) << 32 | u64::from(utc.dwLowDateTime) } else { 0 }
}

fn copy(file: &mut File, item: &Item, out: &mut impl Write) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    if item.locked {
        return Err(tr("закрыт паролем, достаньте его другой программой", "protected with a password, extract it with another program").into());
    }
    if !matches!(item.method, 0 | 8) {
        return Err(tr("сжат незнакомым способом, достаньте его другой программой", "compressed in an unknown way, extract it with another program").into());
    }
    let mut head = [0; 30];
    file.seek(SeekFrom::Start(item.at)).map_err(text)?;
    file.read_exact(&mut head).map_err(text)?;
    if number::<4>(&head, 0) != u64::from(LOCAL) {
        return Err(broken());
    }
    let skip = number::<2>(&head, 26) + number::<2>(&head, 28);
    file.seek(SeekFrom::Current(skip as i64)).map_err(text)?;
    let mut packed = file.take(item.packed);
    let mut input = vec![0; 1 << 16];
    let mut output = vec![0; 1 << 17];
    let mut state = (item.method == 8).then(|| InflateState::new_boxed(DataFormat::Raw));
    let (mut written, mut crc) = (0u64, u32::MAX);
    let (mut from, mut to) = (0, 0);
    let mut put = |bytes: &[u8]| -> Result<(), String> {
        written += bytes.len() as u64;
        // Обещали меньше: так устроены «бомбы», которые заполняют весь диск.
        if written > item.size {
            return Err(broken());
        }
        crc = bytes.iter().fold(crc, |crc, byte| CRC[(crc as u8 ^ byte) as usize] ^ (crc >> 8));
        out.write_all(bytes).map_err(text)
    };
    loop {
        if from == to {
            (from, to) = (0, packed.read(&mut input).map_err(text)?);
        }
        let Some(state) = &mut state else {
            if to == 0 {
                break;
            }
            put(&input[..to])?;
            from = to;
            continue;
        };
        let step = inflate(state, &input[from..to], &mut output, MZFlush::None);
        from += step.bytes_consumed;
        put(&output[..step.bytes_written])?;
        match step.status {
            Ok(MZStatus::StreamEnd) => break,
            Ok(_) if step.bytes_consumed + step.bytes_written > 0 => {}
            _ => return Err(broken()),
        }
    }
    if written != item.size || !crc != item.crc {
        return Err(broken());
    }
    Ok(())
}

pub static CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let (mut value, mut bit) = (n as u32, 0);
        while bit < 8 {
            value = if value & 1 == 1 { value >> 1 ^ 0xEDB8_8320 } else { value >> 1 };
            bit += 1;
        }
        table[n] = value;
        n += 1;
    }
    table
};

/// Временная папка этого запуска. Удаляется, когда программа закрывается.
fn temp() -> &'static Path {
    static TEMP: OnceLock<PathBuf> = OnceLock::new();
    TEMP.get_or_init(|| std::env::temp_dir().join(format!("FilerMan-{}", std::process::id())))
}

/// Достаёт файлы и папки из архива во временную папку. Все они должны лежать в одном архиве.
pub fn take_out(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let parts: Vec<_> = paths.iter().filter_map(|path| split(path)).collect();
    let Some((zip, _)) = parts.first() else { return Ok(paths.to_vec()) };
    let inner: Vec<PathBuf> = parts.iter().map(|(_, inner)| inner.clone()).collect();
    let to = temp().join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    std::fs::create_dir_all(&to).map_err(|e| e.to_string())?;
    Zip::open(zip)?.extract(&inner, &to)
}

/// Убирает за собой. Файл, который ещё открыт в другой программе, останется.
pub fn clean() {
    let ours = temp();
    let normal = ours.components().all(|part| !matches!(part, Component::ParentDir));
    if normal && ours.is_dir() {
        let _ = std::fs::remove_dir_all(ours);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    /// Собирает архив без сжатия. Имена сразу в байтах: кодировка бывает разной.
    pub fn stored(files: &[(&[u8], &[u8], u16)]) -> Vec<u8> {
        let (mut body, mut table) = (Vec::new(), Vec::new());
        for (name, data, flags) in files {
            let crc = !data.iter().fold(u32::MAX, |crc, b| CRC[(crc as u8 ^ b) as usize] ^ (crc >> 8));
            let at = body.len() as u32;
            // Полдень 27 декабря 2026 года.
            let (time, date) = (12u16 << 11, 46u16 << 9 | 12 << 5 | 27);
            let mut common = Vec::new();
            for number in [20u16, *flags, 0, time, date] {
                common.extend(number.to_le_bytes());
            }
            for number in [crc, data.len() as u32, data.len() as u32] {
                common.extend(number.to_le_bytes());
            }
            common.extend((name.len() as u16).to_le_bytes());
            common.extend(0u16.to_le_bytes());
            body.extend(LOCAL.to_le_bytes());
            body.extend(&common);
            body.extend(*name);
            body.extend(*data);
            table.extend(ITEM.to_le_bytes());
            table.extend(20u16.to_le_bytes());
            table.extend(&common);
            table.extend([0; 10]);
            table.extend(at.to_le_bytes());
            table.extend(*name);
        }
        let start = body.len() as u32;
        body.extend(&table);
        body.extend(END.to_le_bytes());
        body.extend([0; 4]);
        body.extend((files.len() as u16).to_le_bytes());
        body.extend((files.len() as u16).to_le_bytes());
        body.extend((table.len() as u32).to_le_bytes());
        body.extend(start.to_le_bytes());
        body.extend(0u16.to_le_bytes());
        body
    }

    const UTF8: u16 = 0x800;

    fn texts(entries: Vec<Entry>) -> Vec<(String, bool, u64)> {
        let mut list: Vec<_> = entries.iter().map(|e| (e.text.to_string(), e.is_dir, e.size)).collect();
        list.sort();
        list
    }

    #[test]
    fn lists_folders_and_takes_files_out() {
        let folder = Folder::new("zip");
        let zip = folder.0.join("Фото.ZIP");
        let files: [(&[u8], &[u8], u16); 5] = [
            ("лето/море.txt".as_bytes(), b"wave", UTF8),
            ("лето/горы/пик.txt".as_bytes(), b"snow!", UTF8),
            // «привет.txt» в кодировке 866, как пишут старые программы.
            (b"\xAF\xE0\xA8\xA2\xA5\xE2.txt", b"hi", 0),
            ("пусто/".as_bytes(), b"", UTF8),
            // Попытка выйти за пределы папки.
            (b"../evil.txt", b"x", UTF8),
        ];
        std::fs::write(&zip, stored(&files)).unwrap();
        let open = Zip::open(&zip).unwrap();
        let root = texts(open.list(Path::new("")).unwrap());
        // SAFETY: функция без условий.
        let russian = unsafe { windows_sys::Win32::Globalization::GetOEMCP() } == 866;
        assert_eq!(root.len(), 3);
        assert!(!russian || root.contains(&("привет.txt".into(), false, 2)), "{root:?}");
        assert!(root.contains(&("лето".into(), true, 9)) && root.contains(&("пусто".into(), true, 0)), "{root:?}");
        let summer = texts(open.list(Path::new("ЛЕТО")).unwrap());
        assert_eq!(summer, [("горы".into(), true, 5), ("море.txt".into(), false, 4)]);
        assert!(open.list(Path::new("зима")).is_err());

        assert_eq!(split(&zip.join("лето")), Some((zip.clone(), "лето".into())));
        assert!(is_inside(&zip.join("лето")) && !is_inside(&zip) && split(&folder.0).is_none());

        let to = folder.0.join("сюда");
        let taken = open.extract(&["лето".into(), "лето\\море.txt".into()], &to).unwrap();
        assert_eq!(taken, [to.join("лето"), to.join("море.txt")]);
        assert_eq!(std::fs::read(to.join("лето\\горы\\пик.txt")).unwrap(), b"snow!");
        assert_eq!(std::fs::read(&taken[1]).unwrap(), b"wave");
        let changed = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
        assert!(changed(&taken[1]) > UNIX_EPOCH + Duration::from_secs(1_790_000_000));
        assert!(!folder.0.join("evil.txt").exists());
    }

    #[test]
    fn mark_from_the_internet_is_kept() {
        let folder = Folder::new("zip-mark");
        let zip = folder.0.join("a.zip");
        std::fs::write(&zip, stored(&[(b"a.exe", b"MZ", UTF8)])).unwrap();
        std::fs::write(stream(&zip), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        let taken = Zip::open(&zip).unwrap().extract(&["a.exe".into()], &folder.0).unwrap();
        assert!(std::fs::read_to_string(stream(&taken[0])).unwrap().contains("ZoneId=3"));
    }

    /// Архив, который сделала сама Windows: со сжатием.
    #[test]
    fn unpacks_what_windows_packed() {
        let folder = Folder::new("zip-real");
        let text = "Очень повторяющаяся строка. ".repeat(20_000);
        std::fs::write(folder.0.join("Текст.txt"), &text).unwrap();
        let zip = folder.0.join("real.zip");
        let command = format!(
            "Compress-Archive -LiteralPath '{}' -DestinationPath '{}'",
            folder.0.join("Текст.txt").display(),
            zip.display()
        );
        let done = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &command])
            // Запущенный из PowerShell 7, прежний нашёл бы его модули, а они ему не подходят.
            .env_remove("PSModulePath")
            .status();
        assert!(done.unwrap().success());
        assert!(std::fs::metadata(&zip).unwrap().len() < text.len() as u64 / 10);
        let taken = Zip::open(&zip).unwrap().extract(&["Текст.txt".into()], &folder.0.join("x")).unwrap();
        assert_eq!(std::fs::read_to_string(&taken[0]).unwrap(), text);
    }

    #[test]
    fn damaged_archives_are_refused() {
        let folder = Folder::new("zip-bad");
        let good = stored(&[(b"a.txt", b"hello", UTF8), (b"b.txt", b"secret", UTF8 | 1)]);
        let zip = folder.0.join("a.zip");
        let try_out = |bytes: &[u8], name: &str| {
            std::fs::write(&zip, bytes).unwrap();
            Zip::open(&zip).and_then(|zip| zip.extract(&[name.into()], &folder.0.join("x")))
        };
        assert!(try_out(&good, "a.txt").is_ok());
        assert!(try_out(&good, "b.txt").unwrap_err().contains("паролем"));
        // Испорчен сам файл: не сходится контрольная сумма.
        let mut bad = good.clone();
        bad[36] ^= 1;
        assert!(try_out(&bad, "a.txt").is_err());
        // Обрезанный или вовсе не архив: ошибка, а не падение.
        for length in 0..good.len() {
            assert!(try_out(&good[..length], "a.txt").is_err(), "{length}");
        }
        for at in good.len() - 140..good.len() {
            let mut bad = good.clone();
            bad[at] = 0xFF;
            let _ = try_out(&bad, "a.txt");
        }
    }
}
