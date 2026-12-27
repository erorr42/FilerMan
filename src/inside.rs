//! Поиск по содержимому: какие файлы в папке и всех вложенных содержат набранный текст.
//!
//! Читаются текстовые файлы и документы Office и LibreOffice: внутри это архивы ZIP с текстом.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};

use crate::archive::Zip;
use crate::folder::{Entry, Update, describe};
use crate::preview::decode;
use crate::search::LIMIT;
use crate::sizes;

/// Короче искать нет смысла: нашлось бы почти всё.
pub const SHORTEST: usize = 2;
/// Текстов больше этого почти не бывает, а читать их долго.
const MOST: u64 = 32 << 20;
/// По столько файлов берёт себе один поток.
const PORTION: usize = 32;
const DOCUMENTS: [&str; 6] = ["docx", "xlsx", "pptx", "odt", "ods", "odp"];

enum Job {
    Folder(PathBuf),
    Files(Vec<(PathBuf, Entry)>),
}

struct Shared<'a> {
    root: &'a Path,
    needle: String,
    hidden: bool,
    stop: &'a AtomicBool,
    out: &'a (dyn Fn(Update) -> bool + Sync),
    /// Берём с конца: так очередь остаётся короткой.
    queue: Mutex<Vec<Job>>,
    /// Сколько работы ещё не закончено, вместе с той, что уже выполняется.
    left: AtomicUsize,
    looked: AtomicUsize,
    found: AtomicUsize,
}

pub fn run(root: &Path, text: &str, hidden: bool, stop: &AtomicBool, out: &(dyn Fn(Update) -> bool + Sync)) {
    if let Err(error) = std::fs::read_dir(root) {
        out(Update::Failed(describe(&error)));
        return;
    }
    let shared = Shared {
        root,
        needle: text.trim().to_lowercase(),
        hidden,
        stop,
        out,
        queue: Mutex::new(vec![Job::Folder(root.to_owned())]),
        left: AtomicUsize::new(1),
        looked: AtomicUsize::new(0),
        found: AtomicUsize::new(0),
    };
    std::thread::scope(|scope| {
        for _ in 0..sizes::threads(root) {
            scope.spawn(|| shared.work());
        }
        let mut sent = Instant::now();
        while !shared.is_over() {
            std::thread::sleep(Duration::from_millis(20));
            if sent.elapsed() > Duration::from_millis(250) {
                sent = Instant::now();
                out(Update::Looked(shared.looked.load(Ordering::Relaxed)));
            }
        }
    });
    if !stop.load(Ordering::Relaxed) {
        out(Update::Looked(shared.looked.load(Ordering::Relaxed)));
        if shared.is_full() {
            out(Update::Capped);
        }
        out(Update::Done);
    }
}

impl Shared<'_> {
    fn is_full(&self) -> bool {
        self.found.load(Ordering::Relaxed) >= LIMIT
    }

    fn is_over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.is_full() || self.left.load(Ordering::Acquire) == 0
    }

    fn work(&self) {
        while !self.is_over() {
            let job = self.queue.lock().unwrap_or_else(PoisonError::into_inner).pop();
            match job {
                Some(Job::Folder(path)) => self.open(&path),
                Some(Job::Files(files)) => files.into_iter().for_each(|(path, entry)| self.look(&path, entry)),
                None => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
            }
            self.left.fetch_sub(1, Ordering::Release);
        }
    }

    fn add(&self, job: Job) {
        self.left.fetch_add(1, Ordering::Relaxed);
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).push(job);
    }

    fn open(&self, path: &Path) {
        let Ok(items) = std::fs::read_dir(path) else { return };
        let mut files = Vec::new();
        for item in items.flatten() {
            if self.is_over() {
                return;
            }
            let Ok(about) = item.metadata() else { continue };
            let attributes = about.file_attributes();
            if !self.hidden && attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
                continue;
            }
            // Ссылки ведут в другое место и могут замкнуться в круг: у них не папка и не файл.
            if about.is_dir() {
                self.add(Job::Folder(item.path()));
            } else if about.is_file() && about.file_size() > 0 {
                let path = item.path();
                let Ok(place) = path.strip_prefix(self.root) else { continue };
                let time = about.last_write_time();
                let entry = Entry::found(self.root, place.as_os_str().to_owned(), attributes, about.file_size(), time);
                files.push((path, entry));
                if files.len() == PORTION {
                    self.add(Job::Files(std::mem::take(&mut files)));
                }
            }
        }
        if !files.is_empty() {
            self.add(Job::Files(files));
        }
    }

    fn look(&self, path: &Path, entry: Entry) {
        if self.is_over() {
            return;
        }
        self.looked.fetch_add(1, Ordering::Relaxed);
        // Файл из облака пришлось бы скачать.
        if !entry.in_cloud
            && holds(path, entry.extension(), entry.size, &self.needle)
            && self.found.fetch_add(1, Ordering::Relaxed) < LIMIT
        {
            (self.out)(Update::Entries(vec![entry]));
        }
    }
}

fn holds(path: &Path, extension: &str, size: u64, needle: &str) -> bool {
    use std::io::Read;
    if size > MOST {
        return false;
    }
    if DOCUMENTS.contains(&extension) {
        return Zip::open(path).is_ok_and(|zip| document(&zip).to_lowercase().contains(needle));
    }
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut bytes = Vec::new();
    // По началу обычно видно, что это не текст: тогда остальное не читаем.
    let start = file.by_ref().take(8192).read_to_end(&mut bytes);
    let wide = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    if start.is_err() || !wide && bytes.contains(&0) {
        return false;
    }
    file.read_to_end(&mut bytes).is_ok()
        && decode(&bytes).is_some_and(|text| text.to_lowercase().contains(needle))
}

/// Весь текст документа.
fn document(zip: &Zip) -> String {
    let wanted = |name: &&str| {
        let name = name.to_lowercase();
        let sheet = name.starts_with("ppt\\slides\\slide") || name.starts_with("xl\\worksheets\\sheet");
        sheet && name.ends_with(".xml")
            || matches!(
                name.as_str(),
                "word\\document.xml" | "word\\footnotes.xml" | "word\\comments.xml" | "xl\\sharedstrings.xml" | "content.xml"
            )
    };
    let parts = zip.names().filter(wanted).filter_map(|name| zip.read(name, MOST));
    parts.map(|bytes| plain(&String::from_utf8_lossy(&bytes))).collect::<Vec<_>>().join("\n")
}

/// Текст без разметки XML. Слово бывает разбито на куски, поэтому пробелы ставятся только
/// там, где кончается абзац или ячейка.
fn plain(xml: &str) -> String {
    let mut text = String::with_capacity(xml.len() / 4);
    for (i, part) in xml.split('<').enumerate() {
        let (tag, after) = if i == 0 { ("", part) } else { part.split_once('>').unwrap_or((part, "")) };
        let name = tag.split([' ', '/']).find(|name| !name.is_empty()).unwrap_or_default();
        let ends = tag.starts_with('/') || tag.ends_with('/');
        if ends && matches!(name, "w:p" | "w:br" | "w:tab" | "a:p" | "a:br" | "si" | "c" | "text:p" | "text:h" | "text:s" | "text:tab") {
            text.push(' ');
        }
        text += after;
    }
    // «&» последним: иначе «&amp;lt;» превратилось бы в «<».
    for (code, letter) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("&amp;", "&")] {
        if text.contains(code) {
            text = text.replace(code, letter);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::stored;
    use crate::folder::tests::Folder;

    fn find(root: &Path, text: &str, hidden: bool) -> Vec<String> {
        let found = Mutex::new(Vec::new());
        let done = AtomicBool::new(false);
        run(root, text, hidden, &AtomicBool::new(false), &|update| {
            match update {
                Update::Entries(list) => found.lock().unwrap().extend(list.iter().map(|e| e.name.to_string_lossy().into_owned())),
                Update::Done => done.store(true, Ordering::Relaxed),
                _ => {}
            }
            true
        });
        assert!(done.load(Ordering::Relaxed));
        let mut found = found.into_inner().unwrap();
        found.sort();
        found
    }

    #[test]
    fn finds_words_in_texts_and_documents() {
        let folder = Folder::new("inside");
        let deep = folder.0.join("а\\б\\в");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(folder.0.join("utf8.txt"), "Смета на Ремонт кухни").unwrap();
        // «ремонт» в кодировке 1251 и UTF-16.
        std::fs::write(deep.join("ansi.txt"), b"\xF0\xE5\xEC\xEE\xED\xF2").unwrap();
        let wide: Vec<u8> = "\u{FEFF}наш РЕМОНТ".encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(deep.join("wide.txt"), wide).unwrap();
        std::fs::write(folder.0.join("другое.txt"), "ничего нужного").unwrap();
        std::fs::write(folder.0.join("ремонт.bin"), b"\0\x01remont\0").unwrap();
        // Word делит слова на куски, а абзацы — нет.
        let xml = "<w:document><w:p><w:r><w:t>Ре</w:t></w:r><w:r><w:t>монт</w:t></w:r></w:p><w:p><w:t>R&amp;D</w:t></w:p></w:document>";
        let docx = stored(&[(b"word/document.xml", xml.as_bytes(), 0x800)]);
        std::fs::write(folder.0.join("отчёт.docx"), docx).unwrap();

        // SAFETY: функция без условий.
        let russian = unsafe { windows_sys::Win32::Globalization::GetACP() } == 1251;
        let mut expected = vec!["utf8.txt", "а\\б\\в\\wide.txt", "отчёт.docx"];
        if russian {
            expected.insert(1, "а\\б\\в\\ansi.txt");
        }
        assert_eq!(find(&folder.0, " ремонт ", false), expected);
        assert_eq!(find(&folder.0, "монт r&d", false), ["отчёт.docx"]);
        assert!(find(&folder.0, "такого нет", false).is_empty());
    }

    #[test]
    fn stops_at_once() {
        let windir = std::env::var("WINDIR").unwrap();
        let begin = Instant::now();
        run(Path::new(&windir), "не важно", false, &AtomicBool::new(true), &|_| true);
        assert!(begin.elapsed() < Duration::from_secs(2));
    }
}
