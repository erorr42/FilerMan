//! Карта диска: чем больше места занимает папка или файл, тем больше прямоугольник. Только чтение.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use egui::{Align, Color32, CursorIcon, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SPARSE_FILE, GetCompressedFileSizeW, GetDiskFreeSpaceExW,
    INVALID_FILE_SIZE,
};

use crate::app::{ACCENT, text};
use crate::dialog::{self, Ask, Job, Progress};
use crate::folder::describe;
use crate::lang::{Text, say, tr};
use crate::pane::name_of;
use crate::{format, sizes};

const CLOUD: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
/// Файлы мельче этого и не из самых больших в своей папке складываются вместе: иначе на диске
/// с миллионом файлов не хватило бы памяти.
const SMALL: u64 = 256 << 10;
const BIGGEST: usize = 24;
/// Меньше прямоугольники не рисуются: в них всё равно не попасть мышью.
const LEAST: f32 = 6.0;
const HEADER: f32 = 17.0;
const DEPTH: u32 = 14;
const MOST_TILES: usize = 4000;

struct File {
    name: Box<OsStr>,
    size: u64,
}

#[derive(Default)]
struct Folder {
    name: Box<OsStr>,
    parent: u32,
    /// Вложенные папки лежат подряд: первая и сколько их.
    inner: (u32, u32),
    /// Самые большие первыми.
    files: Vec<File>,
    /// Мелкие файлы вместе: сколько занимают и сколько их.
    rest: (u64, u32),
    /// Вместе со всем вложенным.
    total: u64,
}

#[derive(Default)]
struct Tree {
    /// Первая — та, с которой начали. Вложенная всегда дальше той, в которой лежит.
    folders: Vec<Folder>,
    /// Занято на диске, но прочитать не удалось. Известно, только если карта всего диска.
    hidden: u64,
    denied: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Folder(u32),
    File(u32, u32),
    Rest(u32),
    Hidden,
}

/// Занято на диске. `None`, если это не корень диска.
fn used(path: &Path) -> Option<u64> {
    if path.parent().is_some() {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut total, mut free) = (0, 0);
    // SAFETY: путь завершён нулём, указатели ведут на локальные переменные.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), null_mut(), &mut total, &mut free) } != 0;
    ok.then(|| total.saturating_sub(free))
}

/// Сжатые и разреженные файлы занимают меньше, чем в них написано.
fn on_disk(path: &Path, size: u64) -> u64 {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0;
    // SAFETY: путь завершён нулём. Ошибка отличается от настоящего размера только кодом.
    unsafe {
        SetLastError(0);
        let low = GetCompressedFileSizeW(wide.as_ptr(), &mut high);
        if low == INVALID_FILE_SIZE && GetLastError() != 0 {
            return size;
        }
        u64::from(high) << 32 | u64::from(low)
    }
}

struct Walk<'a> {
    folders: Mutex<Vec<Folder>>,
    queue: Mutex<Vec<(u32, PathBuf)>>,
    /// Сколько папок ещё не прочитано, вместе с теми, что читаются.
    left: AtomicUsize,
    denied: AtomicUsize,
    progress: &'a Progress,
}

fn scan(root: &Path, progress: &Progress) -> Result<Tree, String> {
    std::fs::read_dir(root).map_err(|error| describe(&error))?;
    let used = used(root);
    progress.total.store(used.unwrap_or(0), Ordering::Relaxed);
    let walk = Walk {
        folders: Mutex::new(vec![Folder { name: root.as_os_str().into(), ..Default::default() }]),
        queue: Mutex::new(vec![(0, root.to_owned())]),
        left: AtomicUsize::new(1),
        denied: AtomicUsize::new(0),
        progress,
    };
    std::thread::scope(|scope| {
        for _ in 0..sizes::threads(root) {
            scope.spawn(|| walk.work());
        }
    });
    let mut folders = walk.folders.into_inner().unwrap_or_else(PoisonError::into_inner);
    for at in (1..folders.len()).rev() {
        let (total, parent) = (folders[at].total, folders[at].parent as usize);
        folders[parent].total = folders[parent].total.saturating_add(total);
    }
    let hidden = used.map_or(0, |used| used.saturating_sub(folders[0].total));
    // Доли процента — это служебные записи самой файловой системы, о них говорить незачем.
    let hidden = if hidden > used.unwrap_or(0) / 200 { hidden } else { 0 };
    Ok(Tree { folders, hidden, denied: walk.denied.into_inner() })
}

impl Walk<'_> {
    fn work(&self) {
        while self.left.load(Ordering::Acquire) > 0 && !self.progress.is_stopped() {
            let next = self.queue.lock().unwrap_or_else(PoisonError::into_inner).pop();
            match next {
                Some((at, path)) => {
                    self.read(at, &path);
                    self.left.fetch_sub(1, Ordering::Release);
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn read(&self, at: u32, path: &Path) {
        let Ok(items) = std::fs::read_dir(path) else {
            self.denied.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let (mut inner, mut files) = (Vec::new(), Vec::new());
        for item in items.flatten() {
            let Ok(about) = item.metadata() else { continue };
            let attributes = about.file_attributes();
            // Лежащее в облаке места здесь не занимает, а ссылки ведут в другое место.
            if attributes & CLOUD != 0 {
                continue;
            }
            if about.is_dir() {
                inner.push(item.file_name());
            } else if about.is_file() && about.len() > 0 {
                let size = match attributes & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) {
                    0 => about.len(),
                    _ => on_disk(&item.path(), about.len()),
                };
                files.push(File { name: item.file_name().into(), size });
            }
        }
        files.sort_unstable_by_key(|file| std::cmp::Reverse(file.size));
        let total: u64 = files.iter().map(|file| file.size).sum();
        self.progress.add(total);
        let keep = files.iter().enumerate().take_while(|(n, file)| *n < BIGGEST || file.size >= SMALL).count();
        let rest = files.split_off(keep);
        files.shrink_to_fit();
        let rest = (rest.iter().map(|file| file.size).sum(), rest.len() as u32);

        let mut folders = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
        let first = folders.len() as u32;
        let count = inner.len() as u32;
        folders.extend(inner.iter().map(|name| Folder { name: name.as_os_str().into(), parent: at, ..Default::default() }));
        let folder = &mut folders[at as usize];
        (folder.inner, folder.files, folder.rest, folder.total) = ((first, count), files, rest, total);
        drop(folders);
        if count > 0 {
            self.left.fetch_add(count as usize, Ordering::Relaxed);
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.extend(inner.into_iter().zip(first..).map(|(name, at)| (at, path.join(name))));
        }
    }
}

impl Tree {
    /// Что лежит прямо в папке, самое большое первым.
    fn children(&self, at: u32) -> Vec<(Item, u64)> {
        let folder = &self.folders[at as usize];
        let (first, count) = folder.inner;
        let folders = (first..first + count).map(|n| (Item::Folder(n), self.folders[n as usize].total));
        let files = folder.files.iter().zip(0..).map(|(file, n)| (Item::File(at, n), file.size));
        let hidden = (at == 0).then_some((Item::Hidden, self.hidden));
        let mut list: Vec<(Item, u64)> =
            folders.chain(files).chain([(Item::Rest(at), folder.rest.0)]).chain(hidden).filter(|(_, size)| *size > 0).collect();
        list.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        list
    }

    fn size(&self, item: Item) -> u64 {
        match item {
            Item::Folder(0) => self.folders[0].total + self.hidden,
            Item::Folder(at) => self.folders[at as usize].total,
            Item::File(at, n) => self.folders[at as usize].files[n as usize].size,
            Item::Rest(at) => self.folders[at as usize].rest.0,
            Item::Hidden => self.hidden,
        }
    }

    fn name(&self, item: Item) -> String {
        match item {
            Item::Folder(at) => self.folders[at as usize].name.to_string_lossy().into_owned(),
            Item::File(at, n) => self.folders[at as usize].files[n as usize].name.to_string_lossy().into_owned(),
            Item::Rest(at) => say!("мелкие файлы: {}", "small files: {}", format::number(self.folders[at as usize].rest.1 as usize)),
            Item::Hidden => tr("не удалось прочитать", "could not be read").into(),
        }
    }

    /// Последняя папка в цепочке, где в каждой лежит только одна следующая: показывать их
    /// друг в друге — только тратить место.
    fn end(&self, mut at: u32) -> u32 {
        loop {
            let folder = &self.folders[at as usize];
            let (first, count) = folder.inner;
            // Пустые папки по соседству не видны и так.
            let mut full = (first..first + count).filter(|n| self.folders[*n as usize].total > 0);
            match (full.next(), full.next()) {
                (Some(next), None) if folder.files.is_empty() => at = next,
                _ => return at,
            }
        }
    }

    /// Надпись на прямоугольнике: у цепочки папок — все имена сразу.
    fn title(&self, item: Item) -> String {
        let Item::Folder(from) = item else { return self.name(item) };
        let line = self.line(self.end(from));
        let start = line.iter().position(|at| *at == from).unwrap_or(0);
        line[start..].iter().map(|at| self.name(Item::Folder(*at))).collect::<Vec<_>>().join("\\")
    }

    /// Папка, в которой это лежит.
    fn holder(&self, item: Item) -> u32 {
        match item {
            Item::Folder(at) => self.folders[at as usize].parent,
            Item::File(at, _) | Item::Rest(at) => at,
            Item::Hidden => 0,
        }
    }

    /// Папки от начальной до этой.
    fn line(&self, mut at: u32) -> Vec<u32> {
        let mut line = vec![at];
        while at != 0 {
            at = self.folders[at as usize].parent;
            line.push(at);
        }
        line.reverse();
        line
    }

    fn path(&self, item: Item) -> PathBuf {
        let folder = |at| self.line(at).into_iter().map(|at| &*self.folders[at as usize].name).collect::<PathBuf>();
        match item {
            Item::Folder(at) => folder(at),
            Item::File(at, n) => folder(at).join(&*self.folders[at as usize].files[n as usize].name),
            Item::Rest(at) => folder(at),
            Item::Hidden => folder(0),
        }
    }
}

/// Делит прямоугольник по размерам так, чтобы части были ближе к квадратам. Размеры — по убыванию.
fn split(sizes: &[u64], place: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().map(|size| *size as f64).sum();
    let mut result = Vec::with_capacity(sizes.len());
    if total <= 0.0 || place.width() <= 0.0 || place.height() <= 0.0 {
        return vec![Rect::from_min_size(place.min, Vec2::ZERO); sizes.len()];
    }
    let scale = f64::from(place.width()) * f64::from(place.height()) / total;
    let areas: Vec<f64> = sizes.iter().map(|size| *size as f64 * scale).collect();
    let (mut left, mut top) = (f64::from(place.left()), f64::from(place.top()));
    let (right, bottom) = (f64::from(place.right()), f64::from(place.bottom()));
    let mut rest = &areas[..];
    while !rest.is_empty() {
        let (width, height) = ((right - left).max(0.0), (bottom - top).max(0.0));
        let side = width.min(height).max(1e-6);
        // Худшее отношение сторон в ряду: добавляем, пока оно не портится.
        let worst = |sum: f64, big: f64, small: f64| {
            let thick = sum / side;
            (thick * thick / small.max(1e-9)).max(big / (thick * thick).max(1e-9))
        };
        let (mut count, mut sum) = (1, rest[0]);
        while count < rest.len() {
            let next = sum + rest[count];
            if worst(next, rest[0], rest[count]) > worst(sum, rest[0], rest[count - 1]) {
                break;
            }
            (count, sum) = (count + 1, next);
        }
        let thick = sum / side;
        let mut along = if width >= height { top } else { left };
        for area in &rest[..count] {
            let length = if thick > 0.0 { area / thick } else { 0.0 };
            let (min, size) = match width >= height {
                true => ((left, along), (thick, length)),
                false => ((along, top), (length, thick)),
            };
            result.push(Rect::from_min_size(Pos2::new(min.0 as f32, min.1 as f32), Vec2::new(size.0 as f32, size.1 as f32)));
            along += length;
        }
        if width >= height { left += thick } else { top += thick }
        rest = &rest[count..];
    }
    result
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Video,
    Picture,
    Sound,
    Archive,
    Program,
    Document,
    Other,
}

const KINDS: [(Kind, Text, Color32); 7] = [
    (Kind::Video, Text("видео", "video"), Color32::from_rgb(96, 104, 214)),
    (Kind::Picture, Text("картинки", "pictures"), Color32::from_rgb(38, 148, 134)),
    (Kind::Sound, Text("музыка", "music"), Color32::from_rgb(178, 84, 166)),
    (Kind::Archive, Text("архивы и образы", "archives and images"), Color32::from_rgb(196, 128, 40)),
    (Kind::Program, Text("программы", "programs"), Color32::from_rgb(58, 122, 190)),
    (Kind::Document, Text("документы", "documents"), Color32::from_rgb(104, 142, 58)),
    (Kind::Other, Text("остальное", "other"), Color32::from_rgb(112, 118, 130)),
];

fn kind(name: &OsStr) -> Kind {
    let extension = Path::new(name).extension().unwrap_or_default().to_string_lossy().to_lowercase();
    match extension.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "ts" | "mpg" | "flv" | "bik" | "usm" => Kind::Video,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "tif" | "tiff" | "psd" | "raw" | "cr2" | "nef"
        | "arw" | "dng" | "tga" | "dds" | "exr" => Kind::Picture,
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "wma" | "opus" | "wem" | "bnk" => Kind::Sound,
        "zip" | "7z" | "rar" | "gz" | "xz" | "zst" | "tar" | "cab" | "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "wim"
        | "esd" | "pak" | "ucas" | "bak" => Kind::Archive,
        "exe" | "dll" | "msi" | "sys" | "lib" | "pdb" | "obj" | "ocx" | "msix" | "appx" | "jar" | "node" => Kind::Program,
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pdf" | "txt" | "odt" | "epub" | "djvu" | "fb2" | "csv" => Kind::Document,
        _ => Kind::Other,
    }
}

struct Tile {
    item: Item,
    rect: Rect,
    /// Папка, в которой видно содержимое.
    open: bool,
    depth: u32,
}

/// Раскладывает папку по прямоугольнику вместе с вложенными, пока хватает места.
fn lay(tree: &Tree, at: u32, place: Rect) -> Vec<Tile> {
    let mut tiles = Vec::new();
    // Сначала крупное: если всё не поместится, пропадут мелочи.
    let mut queue = std::collections::VecDeque::from([(at, place, 0)]);
    while let Some((at, place, depth)) = queue.pop_front() {
        let list = tree.children(at);
        let sizes: Vec<u64> = list.iter().map(|(_, size)| *size).collect();
        for ((item, _), rect) in list.into_iter().zip(split(&sizes, place)) {
            if rect.width() < LEAST || rect.height() < LEAST || tiles.len() >= MOST_TILES {
                continue;
            }
            let rect = rect.shrink(0.5);
            let named = rect.width() >= 56.0 && rect.height() >= 44.0;
            let inside = rect.shrink(2.0).with_min_y(rect.top() + if named { HEADER } else { 2.0 });
            let open = matches!(item, Item::Folder(_)) && depth + 1 < DEPTH && inside.width() > 14.0 && inside.height() > 14.0;
            if let (Item::Folder(at), true) = (item, open) {
                queue.push_back((tree.end(at), inside, depth + 1));
            }
            tiles.push(Tile { item, rect, open, depth });
        }
    }
    tiles
}

/// Окошко с картой.
pub struct Map {
    root: PathBuf,
    job: Job<Result<Tree, String>>,
    tree: Option<Result<Tree, String>>,
    /// Папка, которая сейчас занимает всю карту.
    at: u32,
    tiles: Vec<Tile>,
    /// Для какого места и какой папки они разложены.
    laid: Option<(Rect, u32)>,
    chosen: Option<Item>,
}

impl Map {
    pub fn start(ctx: &egui::Context, root: PathBuf) -> Self {
        let path = root.clone();
        let job = Job::start(ctx, move |progress| scan(&path, progress));
        Self { root, job, tree: None, at: 0, tiles: Vec::new(), laid: None, chosen: None }
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.tree.is_none()
    }

    fn open(&mut self, at: u32) {
        (self.at, self.chosen) = (at, None);
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Ask> {
        if let Some(tree) = self.job.receive() {
            self.tree = Some(tree);
        }
        let mut ask = None;
        let screen = ctx.content_rect();
        let title = say!("Что занимает место: {}", "What takes space: {}", name_of(&self.root));
        let closed = dialog::show(ctx, "map", 1400.0, &title, |ui| {
            let mut go = None;
            match &self.tree {
                None => {
                    let done = self.job.progress.done.load(Ordering::Relaxed);
                    dialog::waiting(ui, &self.job.progress, &say!("Читаю папки, насчитано {}…", "Reading folders, {} so far…", format::size(done)));
                }
                Some(Err(error)) => _ = ui.colored_label(ui.visuals().error_fg_color, error),
                Some(Ok(tree)) => {
                    ui.horizontal(|ui| {
                        let up = self.at != 0;
                        if ui.add_enabled(up, egui::Button::new(tr("↑ Выше", "↑ Up"))).clicked() {
                            go = Some(tree.folders[self.at as usize].parent);
                        }
                        let line = tree.line(self.at);
                        // В узком окне важнее последние папки.
                        let from = line.len().saturating_sub(5);
                        if from > 0 {
                            ui.label("…");
                        }
                        for (n, &at) in line.iter().enumerate().skip(from) {
                            if n > from {
                                ui.label(RichText::new("›").weak());
                            }
                            let name = RichText::new(tree.name(Item::Folder(at)));
                            if ui.add(egui::Button::new(if at == self.at { name.strong() } else { name }).frame(false)).clicked() {
                                go = Some(at);
                            }
                        }
                        ui.label(RichText::new(format::size(tree.size(Item::Folder(self.at)))).weak());
                    });
                    ui.add_space(4.0);
                    let size = Vec2::new(ui.available_width(), (screen.height() - 270.0).max(180.0));
                    let (place, response) = ui.allocate_exact_size(size, Sense::click());
                    if self.laid != Some((place, self.at)) {
                        self.tiles = lay(tree, self.at, place);
                        self.laid = Some((place, self.at));
                    }
                    let pointer = response.hover_pos();
                    // Вложенные нарисованы позже, поэтому ищем с конца.
                    let under = pointer.and_then(|at| self.tiles.iter().rev().find(|tile| tile.rect.contains(at))).map(|tile| tile.item);
                    paint(ui, tree, &self.tiles, under, self.chosen);
                    if self.tiles.is_empty() {
                        ui.painter().text(place.center(), egui::Align2::CENTER_CENTER, tr("Здесь пусто", "Nothing here"), egui::FontId::proportional(14.0), ui.visuals().weak_text_color());
                    }
                    if let Some(item) = under {
                        ui.set_cursor_icon(CursorIcon::PointingHand);
                        if response.double_clicked() {
                            // Двойной щелчок по файлу открывает папку, в которой он лежит.
                            go = Some(tree.end(if let Item::Folder(at) = item { at } else { tree.holder(item) }));
                        } else if response.clicked() {
                            self.chosen = Some(item);
                        }
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        for (_, title, color) in KINDS {
                            let (rect, _) = ui.allocate_exact_size(Vec2::splat(11.0), Sense::hover());
                            ui.painter().rect_filled(rect, 2.0, color);
                            ui.label(RichText::new(title.get()).size(12.0).weak());
                        }
                    });
                    let about = under.or(self.chosen).map_or_else(
                        || match tree.denied {
                            0 => tr("Щелчок выделяет, двойной щелчок открывает папку на всю карту", "Click to select, double-click to fill the map with a folder").to_owned(),
                            n => say!("Не удалось прочитать папок: {}. Часть из них видна только администратору", "Folders that could not be read: {}. Some are visible only to an administrator", format::number(n)),
                        },
                        |item| format!("{} · {}", format::size(tree.size(item)), match item {
                            Item::Folder(_) | Item::File(..) => tree.path(item).display().to_string(),
                            _ => tree.name(item),
                        }),
                    );
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::hover());
                    text(ui, rect.left_center(), rect.right(), &about, 13.0, ui.visuals().text_color());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(tr("Закрыть", "Close")).clicked() {
                    ask = Some(Ask::Close);
                }
                let Some(Ok(tree)) = &self.tree else { return };
                let chosen = self.chosen.filter(|item| *item != Item::Hidden && *item != Item::Folder(0));
                let hint = tr("Окошко закроется, а файл или папка будет выделена в списке", "This window closes, and the file or folder is selected in the list");
                if ui.add_enabled(chosen.is_some(), egui::Button::new(tr("Показать в списке", "Show in the list"))).on_hover_text(hint).clicked() {
                    ask = chosen.map(|item| Ask::Reveal(tree.path(item)));
                }
                let folder = chosen.and_then(|item| if let Item::Folder(at) = item { Some(at) } else { None });
                if ui.add_enabled(folder.is_some(), egui::Button::new(tr("Открыть на всю карту", "Fill the map"))).clicked() {
                    go = folder;
                }
            });
            if let Some(at) = go {
                self.open(at);
                ui.request_repaint();
            }
        });
        if closed { Some(Ask::Close) } else { ask }
    }
}

fn paint(ui: &egui::Ui, tree: &Tree, tiles: &[Tile], under: Option<Item>, chosen: Option<Item>) {
    let dark = ui.visuals().dark_mode;
    let painter = ui.painter();
    let line = ui.visuals().window_stroke.color;
    for tile in tiles {
        // Чем глубже папка, тем чуть светлее (в светлой теме — темнее): вложенность видно без рамок.
        let step = (tile.depth as u8).min(6) * 7;
        let ground = if dark { Color32::from_gray(38 + step) } else { Color32::from_gray(232 - step) };
        let fill = match tile.item {
            Item::Folder(_) => ground,
            Item::File(at, n) => {
                let kind = kind(&tree.folders[at as usize].files[n as usize].name);
                KINDS.iter().find(|(known, ..)| *known == kind).map_or(ground, |(_, _, color)| *color)
            }
            Item::Rest(_) => KINDS[6].2.gamma_multiply(if dark { 0.55 } else { 0.7 }),
            Item::Hidden => Color32::from_rgb(120, 70, 70),
        };
        painter.rect_filled(tile.rect, 2.0, fill);
        let is_folder = matches!(tile.item, Item::Folder(_));
        if is_folder {
            painter.rect_stroke(tile.rect, 2.0, Stroke::new(1.0, line), StrokeKind::Inside);
        }
        if tile.rect.width() < 56.0 || tile.rect.height() < if tile.open { 44.0 } else { 18.0 } {
            continue;
        }
        let color = if is_folder { ui.visuals().text_color() } else { Color32::WHITE };
        let left = tile.rect.left() + 5.0;
        let (name, size) = (tree.title(tile.item), format::size(tree.size(tile.item)));
        let top = tile.rect.top() + 9.5;
        if tile.open || tile.rect.height() < 36.0 {
            text(ui, Pos2::new(left, top), tile.rect.right() - 3.0, &format!("{name} · {size}"), 11.5, color);
        } else {
            text(ui, Pos2::new(left, top), tile.rect.right() - 3.0, &name, 11.5, color);
            text(ui, Pos2::new(left, top + 14.0), tile.rect.right() - 3.0, &size, 11.0, color.gamma_multiply(0.8));
        }
    }
    for (item, width, color) in [(under, 1.5, ui.visuals().strong_text_color()), (chosen, 2.5, ACCENT)] {
        if let Some(tile) = item.and_then(|item| tiles.iter().find(|tile| tile.item == item)) {
            painter.rect_stroke(tile.rect, 2.0, Stroke::new(width, color), StrokeKind::Inside);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::folder::tests::Folder as Place;

    #[test]
    fn rectangles_fill_the_place_by_size() {
        let place = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(600.0, 400.0));
        let sizes = [600, 600, 400, 300, 200, 200, 100];
        let parts = split(&sizes, place);
        let whole: u64 = sizes.iter().sum();
        for (size, part) in sizes.iter().zip(&parts) {
            let wanted = 600.0 * 400.0 * *size as f32 / whole as f32;
            assert!((part.area() - wanted).abs() < wanted * 0.01, "{part:?} {wanted}");
            assert!(place.expand(0.1).contains_rect(*part));
            assert!(part.aspect_ratio() < 4.0 && part.aspect_ratio() > 0.25, "{part:?}");
        }
        for (n, a) in parts.iter().enumerate() {
            assert!(parts[n + 1..].iter().all(|b| a.intersect(*b).width() < 0.1 || a.intersect(*b).height() < 0.1));
        }
        assert_eq!(split(&[], place), []);
        assert_eq!(split(&[0, 0], place).len(), 2);
        // Огромный разброс размеров не ломает счёт.
        assert!(split(&[1 << 45, 1, 1], place).iter().all(|part| part.min.x.is_finite() && part.max.y.is_finite()));
    }

    #[test]
    fn counts_folders_and_finds_paths() {
        let folder = Place::new("map");
        for name in ["а\\б", "пусто"] {
            std::fs::create_dir_all(folder.0.join(name)).unwrap();
        }
        folder.file("фильм.mkv", 900_000);
        folder.file("а\\фото.jpg", 300_000);
        folder.file("а\\б\\архив.zip", 500_000);
        for n in 0..40 {
            folder.file(&format!("а\\б\\мелочь{n}.txt"), 100);
        }
        let progress = Progress::default();
        let tree = scan(&folder.0, &progress).unwrap();
        assert_eq!(tree.size(Item::Folder(0)), 1_704_000);
        assert_eq!(progress.done.load(Ordering::Relaxed), 1_704_000);
        assert_eq!((tree.hidden, tree.denied), (0, 0));
        let top: Vec<String> = tree.children(0).iter().map(|(item, _)| tree.name(*item)).collect();
        assert_eq!(top, ["фильм.mkv", "а"]);
        let Item::Folder(a) = tree.children(0)[1].0 else { panic!() };
        let Item::Folder(b) = tree.children(a)[0].0 else { panic!() };
        let inner = tree.children(b);
        assert_eq!(tree.path(inner[0].0), folder.0.join("а\\б\\архив.zip"));
        // Самые большие файлы видны по отдельности, остальные — вместе.
        assert_eq!(tree.folders[b as usize].files.len(), BIGGEST);
        assert_eq!(tree.folders[b as usize].rest, ((41 - BIGGEST as u64) * 100, 41 - BIGGEST as u32));
        assert_eq!(tree.holder(inner[0].0), b);
        assert_eq!(tree.line(b), [0, a, b]);
        assert_eq!((tree.end(a), tree.title(Item::Folder(a))), (a, "а".into()));

        let tiles = lay(&tree, 0, Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0)));
        let find = |item| tiles.iter().find(|tile| tile.item == item).unwrap();
        assert!(find(Item::Folder(a)).open && find(Item::Folder(a)).rect.contains_rect(find(Item::Folder(b)).rect));
        // Папка, в которой лежит одна папка, показывается вместе с ней.
        std::fs::create_dir_all(folder.0.join("раз\\два\\пусто")).unwrap();
        folder.file("раз\\два\\три.bin", 10);
        let tree = scan(&folder.0, &Progress::default()).unwrap();
        let one = tree.children(0).iter().map(|(item, _)| *item).find(|item| tree.name(*item) == "раз").unwrap();
        assert_eq!(tree.title(one), "раз\\два");
        assert!(scan(&folder.0.join("нет"), &Progress::default()).is_err());
    }

    /// Весь системный диск: cargo test --release -- --ignored --nocapture whole_drive
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn whole_drive() {
        for root in std::env::var("FILER_MAP").unwrap_or("C:\\".into()).split(';') {
            let begin = std::time::Instant::now();
            let tree = scan(Path::new(root), &Progress::default()).unwrap();
            let files: usize = tree.folders.iter().map(|folder| folder.files.len()).sum();
            let rest: u32 = tree.folders.iter().map(|folder| folder.rest.1).sum();
            println!(
                "{root}: {:?}, папок {}, файлов отдельно {files}, вместе {rest}, занято {}, не видно {}, без доступа {}",
                begin.elapsed(), tree.folders.len(), format::size(tree.folders[0].total), format::size(tree.hidden), tree.denied
            );
            let begin = std::time::Instant::now();
            let tiles = lay(&tree, 0, Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 450.0)));
            println!("   разложено за {:?}: {}", begin.elapsed(), tiles.len());
        }
    }
}
