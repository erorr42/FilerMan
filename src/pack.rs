//! Создание архива ZIP и распаковка целиком. Оба дела идут в фоне, их можно остановить.
//!
//! Недоделанного не остаётся: архив пишется под временным именем, а папка с неполной
//! распаковкой удаляется.

use std::fs::{File, Metadata};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use miniz_oxide::deflate::core::CompressorOxide;
use miniz_oxide::deflate::stream::deflate;
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows_sys::Win32::System::WindowsProgramming::FileTimeToDosDateTime;

use crate::archive::{CRC, END, END64, ITEM, LOCAL, LOCATOR64, Zip};
use crate::dialog::Progress;
use crate::lang::{say, tr};
use crate::ops::{Outcome, Step, free_name};
use crate::pane::name_of;

/// Уже сжато: второй раз только потратить время.
const PACKED: [&str; 30] = [
    "zip", "7z", "rar", "gz", "xz", "zst", "cab", "jpg", "jpeg", "png", "gif", "webp", "heic", "avif", "mp3", "m4a",
    "aac", "ogg", "opus", "flac", "wma", "mp4", "mkv", "mov", "avi", "webm", "wmv", "docx", "xlsx", "pptx",
];
/// С этого размера числа могут не поместиться в 32 бита. Запас — на случай, если сжатое вышло больше.
const BIG: u64 = 0xF000_0000;
const NO_ROOM: u32 = u32::MAX;

/// Что положить в архив.
struct Source {
    path: PathBuf,
    /// Имя в архиве, через `/`; у папок с чертой в конце.
    name: String,
    is_dir: bool,
    size: u64,
    modified: u64,
}

/// Запись для оглавления.
struct Written {
    name: String,
    is_dir: bool,
    method: u16,
    time: u32,
    crc: u32,
    packed: u64,
    size: u64,
    at: u64,
}

/// Складывает файлы и папки в новый архив рядом с первым из них.
pub fn pack(paths: &[PathBuf], progress: &Progress) -> Outcome {
    let Some(folder) = paths.first().and_then(|path| path.parent()) else { return Outcome::default() };
    let title = match paths {
        [path] if path.is_dir() => name_of(path),
        [path] => path.file_stem().map_or_else(|| name_of(path), |stem| stem.to_string_lossy().into_owned()),
        _ => folder.file_name().map_or_else(|| tr("Архив", "Archive").into(), |name| name.to_string_lossy().into_owned()),
    };
    let part = folder.join(free_name(folder, &title, ".zip.part"));
    let (mut sources, mut links) = (Vec::new(), 0);
    let result = collect(paths, &part, &mut sources, &mut links, progress).and_then(|()| {
        progress.total.store(sources.iter().map(|source| source.size).sum::<u64>().max(1), Ordering::Relaxed);
        write(&part, sources, progress)
    });
    let made = result.and_then(|finished| {
        let zip = folder.join(free_name(folder, &title, ".zip"));
        match finished {
            true => std::fs::rename(&part, &zip).map(|()| Some(zip)).map_err(|e| e.to_string()),
            false => Ok(None),
        }
    });
    if !matches!(made, Ok(Some(_))) {
        // Файла может и не быть: до него дело не дошло.
        let _ = std::fs::remove_file(&part);
    }
    let mut outcome = outcome(made);
    if links > 0 && outcome.error.is_none() && !outcome.made.is_empty() {
        outcome.error = Some(say!("ссылки на другие папки не попали в архив: {links}", "links to other folders were left out: {links}"));
    }
    outcome
}

/// Достаёт всё из архива в новую папку рядом с ним.
pub fn unpack(path: &Path, progress: &Progress) -> Outcome {
    let Some(folder) = path.parent() else { return Outcome::default() };
    let made = Zip::open(path).and_then(|zip| {
        // Если внутри и так одна папка, вторая вокруг неё не нужна.
        let only = zip.only_folder().map(str::to_owned);
        let title = only.clone().unwrap_or_else(|| {
            path.file_stem().map_or_else(|| name_of(path), |stem| stem.to_string_lossy().into_owned())
        });
        let to = folder.join(free_name(folder, crate::archive::safe(&title).as_str(), ""));
        progress.total.store(zip.size().max(1), Ordering::Relaxed);
        let result = zip.extract_all(only.as_deref().unwrap_or_default(), &to, progress);
        let stopped = progress.is_stopped();
        if (result.is_err() || stopped) && to.is_dir() {
            // Папки не было до нас: имя выбрано свободное.
            let _ = std::fs::remove_dir_all(&to);
        }
        if stopped { Ok(None) } else { result.map(|()| Some(to)) }
    });
    outcome(made)
}

fn outcome(made: Result<Option<PathBuf>, String>) -> Outcome {
    match made {
        Ok(Some(path)) => Outcome { steps: vec![Step { original: None, now: path.clone() }], made: vec![path], ..Default::default() },
        Ok(None) => Outcome::default(),
        Err(error) => Outcome { error: Some(error), ..Default::default() },
    }
}

fn collect(paths: &[PathBuf], part: &Path, list: &mut Vec<Source>, links: &mut usize, progress: &Progress) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    let mut queue = Vec::new();
    for path in paths.iter().rev() {
        let mut name = name_of(path);
        // Из результатов поиска одинаковые имена приходят из разных папок.
        if !names.insert(name.to_lowercase()) {
            let (stem, extension) = name.rsplit_once('.').map_or((name.clone(), String::new()), |(a, b)| (a.to_owned(), format!(".{b}")));
            name = (2..).map(|n| format!("{stem} ({n}){extension}")).find(|name| names.insert(name.to_lowercase())).unwrap_or_default();
        }
        queue.push((path.clone(), name));
    }
    while let Some((path, name)) = queue.pop() {
        if progress.is_stopped() {
            return Ok(());
        }
        if path == *part {
            continue;
        }
        let text = |error: std::io::Error| format!("{}: {error}", path.display());
        let about: Metadata = path.symlink_metadata().map_err(text)?;
        let modified = about.last_write_time();
        if about.is_dir() {
            list.push(Source { path: path.clone(), name: format!("{name}/"), is_dir: true, size: 0, modified });
            for item in std::fs::read_dir(&path).map_err(text)? {
                let item = item.map_err(text)?;
                queue.push((item.path(), format!("{name}/{}", item.file_name().to_string_lossy())));
            }
        } else if about.is_file() {
            list.push(Source { path, name, is_dir: false, size: about.len(), modified });
        } else {
            *links += 1;
        }
    }
    Ok(())
}

/// `false` — попросили остановиться.
fn write(part: &Path, sources: Vec<Source>, progress: &Progress) -> Result<bool, String> {
    let text = |error: std::io::Error| error.to_string();
    if progress.is_stopped() {
        return Ok(false);
    }
    let mut out = BufWriter::with_capacity(1 << 18, File::create_new(part).map_err(text)?);
    let (mut at, mut table) = (0, Vec::new());
    for source in sources {
        let name = source.path.display().to_string();
        match add(&mut out, source, at, progress).map_err(|error| format!("{name}: {error}"))? {
            Some((written, end)) => {
                at = end;
                table.push(written);
            }
            None => return Ok(false),
        }
    }
    finish(&mut out, at, &table).and_then(|()| out.flush()).map_err(text)?;
    Ok(true)
}

/// Заголовок перед файлом. У больших файлов размеры лежат в дополнении.
fn header(entry: &Written, big: bool) -> Vec<u8> {
    let mut head = LOCAL.to_le_bytes().to_vec();
    let numbers = [if big { 45 } else { 20 }, 0x800, entry.method, entry.time as u16, (entry.time >> 16) as u16];
    head.extend(numbers.iter().flat_map(|number: &u16| number.to_le_bytes()));
    let sizes = if big { [NO_ROOM; 2] } else { [entry.packed as u32, entry.size as u32] };
    head.extend([entry.crc, sizes[0], sizes[1]].iter().flat_map(|number| number.to_le_bytes()));
    head.extend((entry.name.len() as u16).to_le_bytes());
    head.extend((if big { 20u16 } else { 0 }).to_le_bytes());
    head.extend(entry.name.as_bytes());
    if big {
        head.extend([1u16, 16].iter().flat_map(|number| number.to_le_bytes()));
        head.extend([entry.size, entry.packed].iter().flat_map(|number| number.to_le_bytes()));
    }
    head
}

/// Пишет один файл и возвращает, где кончилась запись. `None` — попросили остановиться.
fn add(out: &mut BufWriter<File>, source: Source, at: u64, progress: &Progress) -> Result<Option<(Written, u64)>, String> {
    let text = |error: std::io::Error| error.to_string();
    if source.name.len() > usize::from(u16::MAX) {
        return Err(tr("слишком длинный путь", "the path is too long").into());
    }
    let extension = source.path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let method = if source.is_dir || source.size == 0 || PACKED.contains(&extension.as_str()) { 0 } else { 8 };
    let big = source.size >= BIG;
    let mut entry =
        Written { name: source.name, is_dir: source.is_dir, method, time: dos(source.modified), crc: 0, packed: 0, size: 0, at };
    let start = header(&entry, big);
    out.write_all(&start).map_err(text)?;
    if source.is_dir {
        return Ok(Some((entry, at + start.len() as u64)));
    }

    let mut file = File::open(&source.path).map_err(text)?;
    let mut input = vec![0; 1 << 18];
    let mut output = vec![0; 1 << 18];
    let mut press = (method == 8).then(|| {
        let mut press = Box::<CompressorOxide>::default();
        press.set_format_and_level(DataFormat::Raw, 6);
        press
    });
    let mut crc = u32::MAX;
    loop {
        if progress.is_stopped() {
            return Ok(None);
        }
        let length = file.read(&mut input).map_err(text)?;
        let mut rest = &input[..length];
        crc = rest.iter().fold(crc, |crc, byte| CRC[(crc as u8 ^ byte) as usize] ^ (crc >> 8));
        entry.size += length as u64;
        progress.add(length as u64);
        match &mut press {
            None => {
                out.write_all(rest).map_err(text)?;
                entry.packed += length as u64;
                if length == 0 {
                    break;
                }
            }
            Some(press) => {
                let last = length == 0;
                let mode = if last { MZFlush::Finish } else { MZFlush::None };
                let mut done = false;
                while !done && (last || !rest.is_empty()) {
                    let step = deflate(press, rest, &mut output, mode);
                    out.write_all(&output[..step.bytes_written]).map_err(text)?;
                    entry.packed += step.bytes_written as u64;
                    rest = &rest[step.bytes_consumed..];
                    match step.status {
                        Ok(status) => done = status == MZStatus::StreamEnd,
                        Err(error) => return Err(format!("{error:?}")),
                    }
                }
                if last {
                    break;
                }
            }
        }
    }
    entry.crc = !crc;
    if !big && entry.size.max(entry.packed) >= u64::from(NO_ROOM) {
        // Пока читали, файл вырос за 4 ГБ, а место под большие числа не оставлено.
        return Err(tr("файл изменился, пока его читали", "the file changed while it was being read").into());
    }
    let end = at + start.len() as u64 + entry.packed;
    // Теперь размеры и сумма известны.
    out.seek(SeekFrom::Start(at)).map_err(text)?;
    out.write_all(&header(&entry, big)).map_err(text)?;
    out.seek(SeekFrom::Start(end)).map_err(text)?;
    Ok(Some((entry, end)))
}

/// Оглавление и конец архива.
fn finish(out: &mut BufWriter<File>, start: u64, table: &[Written]) -> std::io::Result<()> {
    let mut bytes = Vec::new();
    for entry in table {
        let limit = u64::from(NO_ROOM);
        let mut more = Vec::new();
        // Порядок задан: размер, сжатый размер, место.
        let [size, packed, at] = [entry.size, entry.packed, entry.at].map(|value| {
            if value < limit {
                return value as u32;
            }
            more.extend(value.to_le_bytes());
            NO_ROOM
        });
        let version = if more.is_empty() { 20u16 } else { 45 };
        bytes.extend(ITEM.to_le_bytes());
        let numbers = [version, version, 0x800, entry.method, entry.time as u16, (entry.time >> 16) as u16];
        bytes.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        bytes.extend([entry.crc, packed, size].iter().flat_map(|number| number.to_le_bytes()));
        let extra = if more.is_empty() { 0 } else { more.len() as u16 + 4 };
        // Дальше: примечание, номер диска и внутренние признаки — нули.
        bytes.extend([entry.name.len() as u16, extra, 0, 0, 0].iter().flat_map(|number| number.to_le_bytes()));
        bytes.extend((if entry.is_dir { 0x10u32 } else { 0x20 }).to_le_bytes());
        bytes.extend(at.to_le_bytes());
        bytes.extend(entry.name.as_bytes());
        if !more.is_empty() {
            bytes.extend([1, more.len() as u16].iter().flat_map(|number| number.to_le_bytes()));
            bytes.extend(more);
        }
    }
    let (size, count) = (bytes.len() as u64, table.len() as u64);
    if count >= u64::from(u16::MAX) || start.max(size) >= u64::from(NO_ROOM) {
        bytes.extend(END64.to_le_bytes());
        bytes.extend(44u64.to_le_bytes());
        bytes.extend([45u16, 45].iter().flat_map(|number| number.to_le_bytes()));
        bytes.extend([0; 8]);
        bytes.extend([count, count, size, start].iter().flat_map(|number| number.to_le_bytes()));
        bytes.extend(LOCATOR64.to_le_bytes());
        bytes.extend([0; 4]);
        bytes.extend((start + size).to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
    }
    let short = count.min(u64::from(u16::MAX)) as u16;
    bytes.extend(END.to_le_bytes());
    bytes.extend([0, 0, short, short].iter().flat_map(|number| number.to_le_bytes()));
    bytes.extend([size, start].iter().flat_map(|value| (*value.min(&u64::from(NO_ROOM)) as u32).to_le_bytes()));
    bytes.extend([0; 2]);
    out.write_all(&bytes)
}

/// Время как в MS-DOS: дата в старших битах, время в младших. Если даты нет — 1 января 1980 года.
fn dos(modified: u64) -> u32 {
    let utc = FILETIME { dwLowDateTime: modified as u32, dwHighDateTime: (modified >> 32) as u32 };
    let (mut local, mut date, mut time) = (FILETIME::default(), 0u16, 0u16);
    // SAFETY: указатели ведут на локальные переменные.
    let ok = unsafe {
        FileTimeToLocalFileTime(&utc, &mut local) != 0 && FileTimeToDosDateTime(&local, &mut date, &mut time) != 0
    };
    if ok { u32::from(date) << 16 | u32::from(time) } else { 0x21 << 16 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    fn made(outcome: &Outcome) -> PathBuf {
        assert!(outcome.error.is_none(), "{outcome:?}");
        outcome.made[0].clone()
    }

    #[test]
    fn packs_and_unpacks_the_same() {
        let folder = Folder::new("pack");
        let root = folder.0.join("Отчёты");
        std::fs::create_dir_all(root.join("пусто")).unwrap();
        std::fs::create_dir_all(root.join("a\\b")).unwrap();
        let long = "Одна и та же строка, она хорошо сжимается. ".repeat(40_000);
        // Байты, которые почти не сжимаются.
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..700_000).map(|_| { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 24) as u8 }).collect();
        let files: [(&str, &[u8]); 5] =
            [("текст.txt", long.as_bytes()), ("a\\b\\шум.bin", &noise), ("a\\фото.jpg", &noise), ("пустой.txt", b""), ("a\\x", b"1")];
        for (name, data) in files {
            std::fs::write(root.join(name), data).unwrap();
        }
        let progress = Progress::default();
        let zip = made(&pack(std::slice::from_ref(&root), &progress));
        assert_eq!(zip, folder.0.join("Отчёты.zip"));
        assert_eq!(progress.part(), Some(1.0));
        assert!(std::fs::metadata(&zip).unwrap().len() < 1_500_000);
        assert!(!folder.0.join("Отчёты.zip.part").exists());

        // Внутри одна папка, она и появится, но рядом с прежней — под другим именем.
        let back = made(&unpack(&zip, &Progress::default()));
        assert_eq!(back, folder.0.join("Отчёты (2)"));
        let same = |back: &Path| {
            for (name, data) in files {
                assert!(std::fs::read(back.join(name)).unwrap() == data, "{name}");
            }
            assert!(back.join("пусто").is_dir());
        };
        same(&back);

        // Тот же архив открывает и сама Windows.
        let other = folder.0.join("windows");
        let command = format!("Expand-Archive -LiteralPath '{}' -DestinationPath '{}'", zip.display(), other.display());
        let done = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &command])
            // Запущенный из PowerShell 7, прежний нашёл бы его модули, а они ему не подходят.
            .env_remove("PSModulePath")
            .status();
        assert!(done.unwrap().success());
        same(&other.join("Отчёты"));

        // Дата сохраняется с точностью до двух секунд.
        let date = |path: PathBuf| std::fs::metadata(path).unwrap().last_write_time() / 10_000_000;
        assert!(date(root.join("текст.txt")).abs_diff(date(back.join("текст.txt"))) <= 2);
    }

    #[test]
    fn several_files_get_the_name_of_the_folder() {
        let folder = Folder::new("pack-many");
        let place = folder.0.join("Лето");
        std::fs::create_dir_all(place.join("x")).unwrap();
        let paths = [place.join("a.txt"), place.join("x\\a.txt"), place.join("b.txt")];
        paths.iter().for_each(|path| std::fs::write(path, path.display().to_string()).unwrap());
        let zip = made(&pack(&paths, &Progress::default()));
        assert_eq!(zip, place.join("Лето.zip"));
        let mut names: Vec<_> = Zip::open(&zip).unwrap().names().map(str::to_owned).collect();
        names.sort();
        assert_eq!(names.len(), 3);
        assert!(names[0] == "a (2).txt" && names[1] == "a.txt" && names[2] == "b.txt", "{names:?}");
        // Внутри несколько файлов: они окажутся в папке с именем архива.
        assert_eq!(made(&unpack(&zip, &Progress::default())), place.join("Лето"));
        assert_eq!(std::fs::read(place.join("Лето\\b.txt")).unwrap(), std::fs::read(&paths[2]).unwrap());
    }

    #[test]
    fn leaves_nothing_when_stopped_or_failed() {
        let folder = Folder::new("pack-stop");
        folder.file("a.bin", 100_000);
        let path = folder.0.join("a.bin");
        let count = || std::fs::read_dir(&folder.0).unwrap().count();
        let stopped = Progress::default();
        stopped.stop();
        let outcome = pack(std::slice::from_ref(&path), &stopped);
        assert!(outcome.made.is_empty() && outcome.error.is_none() && count() == 1);

        // Один файл прочитать нельзя: неполного архива быть не должно.
        let missing = folder.0.join("нет.bin");
        let outcome = pack(&[path.clone(), missing], &Progress::default());
        assert!(outcome.error.unwrap().contains("нет.bin") && count() == 1);

        let zip = made(&pack(&[path], &Progress::default()));
        assert!(unpack(&zip, &stopped).made.is_empty() && count() == 2);
        let mut bytes = std::fs::read(&zip).unwrap();
        bytes[60] ^= 0xFF;
        std::fs::write(&zip, bytes).unwrap();
        assert!(unpack(&zip, &Progress::default()).error.is_some() && count() == 2);
    }

    /// Больше 65 535 файлов: оглавлению нужна запись большого архива.
    #[test]
    fn end_record_of_a_large_archive() {
        let folder = Folder::new("pack-64");
        let path = folder.0.join("big.zip");
        let mut out = BufWriter::new(File::create(&path).unwrap());
        let table: Vec<Written> = (0..70_000)
            .map(|n| Written { name: format!("{n}.txt"), is_dir: false, method: 0, time: 0x21 << 16, crc: 0, packed: 0, size: if n == 5 { 5 << 30 } else { 0 }, at: 0 })
            .collect();
        finish(&mut out, 0, &table).unwrap();
        out.flush().unwrap();
        let zip = Zip::open(&path).unwrap();
        assert_eq!(zip.names().count(), 70_000);
        assert_eq!(zip.size(), 5 << 30);
    }
}
