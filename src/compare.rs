//! Сравнение двух открытых папок: чего не хватает и что новее. Само ничего не меняет.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use egui::{RichText, ScrollArea};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SYSTEM,
};

use crate::app::ACCENT;
use crate::dialog::{self, Ask, Job, Progress};
use crate::folder::describe;
use crate::format;
use crate::lang::{say, tr};
use crate::ops::Work;

/// На флешках (FAT) время хранится с точностью до двух секунд.
const CLOSE: u64 = 20_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum What {
    OnlyLeft,
    OnlyRight,
    NewerLeft,
    NewerRight,
    /// Отличаются, а какой новее, не понять: решать человеку.
    Differ,
}

#[derive(Debug)]
struct Row {
    /// Путь от начала папки.
    place: PathBuf,
    what: What,
    is_dir: bool,
    size: u64,
    /// Участвует в копировании.
    on: bool,
}

#[derive(Default, Debug)]
struct Report {
    rows: Vec<Row>,
    same: usize,
    /// Папки и файлы, которые не удалось прочитать.
    failed: usize,
}

struct Item {
    name: PathBuf,
    is_dir: bool,
    size: u64,
    modified: u64,
    in_cloud: bool,
}

/// Содержимое папки по именам без учёта регистра. Ссылки и служебные файлы Windows не нужны.
fn read(path: &Path) -> std::io::Result<BTreeMap<String, Item>> {
    const CLOUD: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    let mut list = BTreeMap::new();
    for item in std::fs::read_dir(path)? {
        let item = item?;
        let about = item.metadata()?;
        let attributes = about.file_attributes();
        if attributes & FILE_ATTRIBUTE_SYSTEM != 0 || !about.is_dir() && !about.is_file() {
            continue;
        }
        let entry = Item {
            name: item.file_name().into(),
            is_dir: about.is_dir(),
            size: about.len(),
            modified: about.last_write_time(),
            in_cloud: attributes & CLOUD != 0,
        };
        list.insert(item.file_name().to_string_lossy().to_lowercase(), entry);
    }
    Ok(list)
}

fn compare(left: &Path, right: &Path, progress: &Progress) -> Result<Report, String> {
    for path in [left, right] {
        read(path).map_err(|error| format!("{}: {}", path.display(), describe(&error)))?;
    }
    let mut report = Report::default();
    let mut queue = vec![PathBuf::new()];
    while let Some(place) = queue.pop() {
        if progress.is_stopped() {
            break;
        }
        let (Ok(ours), Ok(mut theirs)) = (read(&left.join(&place)), read(&right.join(&place))) else {
            // Не прочитали — не значит, что там пусто: предлагать копирование нельзя.
            report.failed += 1;
            continue;
        };
        let mut row = |item: &Item, what| {
            let on = what != What::Differ;
            report.rows.push(Row { place: place.join(&item.name), what, is_dir: item.is_dir, size: item.size, on });
        };
        for (key, a) in &ours {
            let Some(b) = theirs.remove(key) else {
                row(a, What::OnlyLeft);
                continue;
            };
            if a.is_dir && b.is_dir {
                queue.push(place.join(&a.name));
                continue;
            }
            if a.is_dir != b.is_dir {
                row(a, What::Differ);
                continue;
            }
            let near = a.modified.abs_diff(b.modified) <= CLOSE;
            let newer = if a.modified > b.modified { What::NewerLeft } else { What::NewerRight };
            if a.size != b.size {
                row(if a.modified > b.modified { a } else { &b }, if near { What::Differ } else { newer });
            } else if near {
                report.same += 1;
            } else if a.in_cloud || b.in_cloud {
                // Чтобы сравнить содержимое, файл пришлось бы скачать.
                row(if newer == What::NewerLeft { a } else { &b }, newer);
            } else {
                match same(&left.join(&place).join(&a.name), &right.join(&place).join(&b.name), progress) {
                    Ok(true) => report.same += 1,
                    Ok(false) => row(if newer == What::NewerLeft { a } else { &b }, newer),
                    Err(_) => report.failed += 1,
                }
            }
        }
        theirs.values().for_each(|b| row(b, What::OnlyRight));
        progress.add(1);
    }
    report.rows.sort_by_cached_key(|row| row.place.to_string_lossy().to_lowercase());
    Ok(report)
}

/// Одинаковое ли содержимое. Размеры уже совпали.
fn same(a: &Path, b: &Path, progress: &Progress) -> std::io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut one, mut two) = (vec![0; 1 << 18], vec![0; 1 << 18]);
    loop {
        if progress.is_stopped() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let length = a.read(&mut one)?;
        if length == 0 {
            return Ok(b.read(&mut two)? == 0);
        }
        // Файл мог стать короче, пока его читали: это уже другой файл.
        if let Err(error) = b.read_exact(&mut two[..length]) {
            return if error.kind() == std::io::ErrorKind::UnexpectedEof { Ok(false) } else { Err(error) };
        }
        if one[..length] != two[..length] {
            return Ok(false);
        }
    }
}

/// Окошко сравнения.
pub struct Compare {
    left: PathBuf,
    right: PathBuf,
    job: Job<Result<Report, String>>,
    report: Option<Result<Report, String>>,
}

impl Compare {
    /// `Err` — эти папки сравнивать нет смысла.
    pub fn start(ctx: &egui::Context, left: PathBuf, right: PathBuf) -> Result<Self, String> {
        let [a, b] = [&left, &right].map(|path| PathBuf::from(path.to_string_lossy().to_lowercase()));
        if a == b {
            return Err(tr("В обеих панелях одна и та же папка", "Both panes show the same folder").into());
        }
        if a.starts_with(&b) || b.starts_with(&a) {
            return Err(tr("Одна из этих папок лежит внутри другой", "One of these folders is inside the other").into());
        }
        let paths = (left.clone(), right.clone());
        let job = Job::start(ctx, move |progress| compare(&paths.0, &paths.1, progress));
        Ok(Self { left, right, job, report: None })
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.report.is_none()
    }

    /// Что и куда скопировать, чтобы папка справа (или слева) догнала другую.
    fn plan(&self, to_right: bool) -> Vec<(PathBuf, PathBuf)> {
        let Some(Ok(report)) = &self.report else { return Vec::new() };
        let (from, to) = if to_right { (&self.left, &self.right) } else { (&self.right, &self.left) };
        let ours = |what| match to_right {
            true => matches!(what, What::OnlyLeft | What::NewerLeft),
            false => matches!(what, What::OnlyRight | What::NewerRight),
        };
        let rows = report.rows.iter().filter(|row| row.on && ours(row.what));
        rows.map(|row| (from.join(&row.place), row.place.parent().map_or(to.clone(), |folder| to.join(folder)))).collect()
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Ask> {
        if let Some(report) = self.job.receive() {
            self.report = Some(report);
        }
        let mut ask = None;
        let closed = dialog::show(ctx, "compare", 760.0, tr("Сравнение папок", "Compare folders"), |ui| {
            for (side, path) in [(tr("Слева", "Left"), &self.left), (tr("Справа", "Right"), &self.right)] {
                ui.label(RichText::new(format!("{side}: {}", path.display())).weak());
            }
            ui.add_space(8.0);
            match &mut self.report {
                None => {
                    let folders = self.job.progress.done.load(std::sync::atomic::Ordering::Relaxed) as usize;
                    dialog::waiting(ui, &self.job.progress, &say!("Сравниваю, папок: {}", "Comparing, folders: {}", format::number(folders)));
                }
                Some(Err(error)) => _ = ui.colored_label(ui.visuals().error_fg_color, &*error),
                Some(Ok(report)) => {
                    let mut line = match report.rows.len() {
                        0 => tr("Отличий нет", "No differences").to_owned(),
                        n => say!("Отличий: {}", "Differences: {}", format::number(n)),
                    };
                    line += &say!(". Одинаковых файлов: {}", ". Identical files: {}", format::number(report.same));
                    if report.failed > 0 {
                        line += &say!(". Не удалось прочитать: {}", ". Could not be read: {}", format::number(report.failed));
                    }
                    ui.label(line);
                    ui.add_space(6.0);
                    let area = ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let count = report.rows.len();
                    area.show_rows(ui, dialog::LINE, count, |ui, range| {
                        for row in &mut report.rows[range] {
                            row_ui(ui, row);
                        }
                    });
                }
            }
            dialog::buttons(ui, |ui| {
                if ui.button(tr("Закрыть", "Close")).clicked() {
                    ask = Some(Ask::Close);
                }
                if !matches!(self.report, Some(Ok(_))) {
                    return;
                }
                for (to_right, title) in [(true, tr("Докопировать вправо", "Copy to the right")), (false, tr("Докопировать влево", "Copy to the left"))] {
                    let plan = self.plan(to_right);
                    let hint = tr("Недостающее и более новое. Ничего не удаляется, о замене Windows спросит", "What is missing or newer. Nothing is deleted, and Windows asks before replacing");
                    let button = egui::Button::new(format!("{title}: {}", format::number(plan.len())));
                    if ui.add_enabled(!plan.is_empty(), button).on_hover_text(hint).clicked() {
                        ask = Some(Ask::Work(Work::Sync(plan)));
                    }
                }
            });
        });
        if closed { Some(Ask::Close) } else { ask }
    }
}

fn row_ui(ui: &mut egui::Ui, row: &mut Row) {
    let (rect, response) = dialog::row(ui);
    let (strong, weak) = (ui.visuals().text_color(), ui.visuals().weak_text_color());
    let can = row.what != What::Differ;
    if can {
        let square = egui::Rect::from_center_size(rect.left_center() + egui::Vec2::new(12.0, 0.0), egui::Vec2::splat(18.0));
        ui.put(square, egui::Checkbox::without_text(&mut row.on));
        if response.clicked() {
            row.on = !row.on;
        }
    }
    let (text, color) = match row.what {
        What::OnlyLeft => (tr("только слева →", "only on the left →"), ACCENT),
        What::OnlyRight => (tr("← только справа", "← only on the right"), ACCENT),
        What::NewerLeft => (tr("слева новее →", "newer on the left →"), strong),
        What::NewerRight => (tr("← справа новее", "← newer on the right"), strong),
        What::Differ => (tr("отличаются", "differ"), weak),
    };
    let size = if row.is_dir { tr("папка", "folder").to_owned() } else { format::size(row.size) };
    let place = row.place.display().to_string();
    let width = rect.width();
    dialog::put(ui, rect, 28.0, width - 240.0, &place, if row.on { strong } else { weak });
    dialog::put(ui, rect, width - 230.0, width - 155.0, &size, weak);
    dialog::put(ui, rect, width - 145.0, width, text, color);
    response.on_hover_text(place);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;
    use std::time::{Duration, SystemTime};

    fn put(path: &Path, text: &str, ago: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(ago)).unwrap();
    }

    #[test]
    fn finds_what_is_missing_and_what_is_newer() {
        let folder = Folder::new("compare");
        let (left, right) = (folder.0.join("л"), folder.0.join("п"));
        put(&left.join("одинаковый.txt"), "x", 1000);
        put(&right.join("ОДИНАКОВЫЙ.txt"), "x", 1001);
        // Дата другая, а содержимое то же.
        put(&left.join("копия.txt"), "то же", 1000);
        put(&right.join("копия.txt"), "то же", 9000);
        put(&left.join("в\\новее.txt"), "новое", 10);
        put(&right.join("в\\новее.txt"), "старо", 5000);
        put(&left.join("старее.txt"), "a", 5000);
        put(&right.join("старее.txt"), "bbb", 10);
        put(&left.join("только слева\\внутри.txt"), "1", 10);
        put(&right.join("в\\справа.txt"), "2", 10);
        put(&left.join("спор.txt"), "1", 100);
        put(&right.join("спор.txt"), "22", 100);
        let report = compare(&left, &right, &Progress::default()).unwrap();
        let rows: Vec<_> = report.rows.iter().map(|row| (row.place.display().to_string(), row.what, row.on)).collect();
        let expected = [
            ("в\\новее.txt", What::NewerLeft, true),
            ("в\\справа.txt", What::OnlyRight, true),
            ("спор.txt", What::Differ, false),
            ("старее.txt", What::NewerRight, true),
            ("только слева", What::OnlyLeft, true),
        ];
        assert_eq!(rows, expected.map(|(place, what, on)| (place.to_owned(), what, on)));
        assert_eq!((report.same, report.failed), (2, 0));
        assert!(compare(&left, &folder.0.join("нет"), &Progress::default()).is_err());

        let ctx = egui::Context::default();
        let mut window = Compare::start(&ctx, left.clone(), right.clone()).unwrap();
        window.report = Some(Ok(report));
        assert_eq!(window.plan(true), [(left.join("в\\новее.txt"), right.join("в")), (left.join("только слева"), right.clone())]);
        assert_eq!(window.plan(false), [(right.join("в\\справа.txt"), left.join("в")), (right.join("старее.txt"), left.clone())]);
        assert!(Compare::start(&ctx, left.clone(), folder.0.join("Л")).is_err());
        assert!(Compare::start(&ctx, left.clone(), folder.0.clone()).is_err());
    }
}
