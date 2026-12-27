//! Одинаковые файлы: сравнивается содержимое, а не имена. Лишние копии уходят в корзину.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use egui::{RichText, ScrollArea};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SYSTEM, GetFileInformationByHandle,
};

use crate::dialog::{self, Ask, Job, Progress};
use crate::folder::describe;
use crate::lang::{say, tr};
use crate::ops::Work;
use crate::pane::name_of;
use crate::{format, sizes, sum};

/// Сначала сравнивается только начало: у большинства файлов отличается уже оно.
const START: u64 = 64 << 10;

#[derive(Debug, Clone)]
struct Twin {
    path: PathBuf,
    modified: u64,
    /// Отмечен как лишний.
    on: bool,
}

#[derive(Debug)]
struct Group {
    size: u64,
    files: Vec<Twin>,
}

#[derive(Default, Debug)]
struct Report {
    groups: Vec<Group>,
    failed: usize,
}

/// Папки самой Windows и программ: там одинаковые файлы нужны на своих местах.
fn forbidden() -> Vec<PathBuf> {
    let names = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"];
    let paths = names.iter().filter_map(std::env::var_os);
    paths.map(|path| PathBuf::from(path.to_string_lossy().to_lowercase())).collect()
}

fn is_forbidden(path: &Path, list: &[PathBuf]) -> bool {
    let path = PathBuf::from(path.to_string_lossy().to_lowercase());
    list.iter().any(|folder| path.starts_with(folder))
}

fn find(root: &Path, hidden: bool, progress: &Progress) -> Result<Report, String> {
    std::fs::read_dir(root).map_err(|error| describe(&error))?;
    let skip = forbidden();
    let mut report = Report::default();
    let mut by_size: HashMap<u64, Vec<Twin>> = HashMap::new();
    let mut queue = vec![root.to_owned()];
    while let Some(folder) = queue.pop() {
        if progress.is_stopped() {
            return Ok(report);
        }
        let Ok(items) = std::fs::read_dir(&folder) else {
            report.failed += 1;
            continue;
        };
        for item in items.flatten() {
            let Ok(about) = item.metadata() else { continue };
            let attributes = about.file_attributes();
            let cloud = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
            if attributes & (FILE_ATTRIBUTE_SYSTEM | cloud) != 0 || !hidden && attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
                continue;
            }
            let path = item.path();
            if about.is_dir() {
                if !is_forbidden(&path, &skip) {
                    queue.push(path);
                }
            } else if about.is_file() && about.len() > 0 {
                by_size.entry(about.len()).or_default().push(Twin { path, modified: about.last_write_time(), on: false });
            }
        }
    }
    let groups: Vec<(u64, Vec<Twin>)> = by_size.into_iter().filter(|(_, files)| files.len() > 1).collect();
    let work: u64 = groups.iter().map(|(size, files)| size.saturating_mul(files.len() as u64)).fold(0, u64::saturating_add);
    progress.total.store(work.max(1), Ordering::Relaxed);

    let (next, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let found = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..sizes::threads(root) {
            scope.spawn(|| {
                while let Some((size, files)) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let equal = split(*size, files, &failed, progress);
                    found.lock().unwrap_or_else(PoisonError::into_inner).extend(equal);
                }
            });
        }
    });
    report.failed += failed.into_inner();
    report.groups = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    for group in &mut report.groups {
        // Первым остаётся файл с самым коротким именем, а из них — самый старый: это не «фото (2)».
        group.files.sort_by_cached_key(|file| (name_of(&file.path).chars().count(), file.modified, file.path.clone()));
    }
    report.groups.sort_by_key(|group| std::cmp::Reverse((group.size * (group.files.len() as u64 - 1), group.size)));
    Ok(report)
}

/// Делит файлы одного размера на группы с одинаковым содержимым.
fn split(size: u64, files: &[Twin], failed: &AtomicUsize, progress: &Progress) -> Vec<Group> {
    let mut unique = HashSet::new();
    // Одно содержимое под двумя именами (жёсткая ссылка) места не занимает: это не копия.
    let mut groups = vec![files.iter().filter(|file| number(&file.path).is_none_or(|id| unique.insert(id))).cloned().collect::<Vec<_>>()];
    for most in [START, u64::MAX] {
        if most == u64::MAX && size <= START {
            break;
        }
        groups = groups
            .into_iter()
            .filter(|files| files.len() > 1)
            .flat_map(|files| {
                let mut equal: HashMap<sum::Digest, Vec<Twin>> = HashMap::new();
                for file in files {
                    match sum::of_file(&file.path, most, progress) {
                        Ok(Some(digest)) => equal.entry(digest).or_default().push(file),
                        Ok(None) => return Vec::new(),
                        Err(_) => _ = failed.fetch_add(1, Ordering::Relaxed),
                    }
                }
                equal.into_values().collect()
            })
            .collect();
    }
    groups.into_iter().filter(|files| files.len() > 1).map(|files| Group { size, files }).collect()
}

/// Номер файла на диске: у двух имён одного файла он общий.
fn number(path: &Path) -> Option<(u32, u64)> {
    let file = File::open(path).ok()?;
    let mut about = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: дескриптор действителен, пока жив `file`.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut about) };
    (ok != 0).then(|| (about.dwVolumeSerialNumber, u64::from(about.nFileIndexHigh) << 32 | u64::from(about.nFileIndexLow)))
}

/// Окошко с одинаковыми файлами.
pub struct Twins {
    root: PathBuf,
    job: Job<Result<Report, String>>,
    report: Option<Result<Report, String>>,
    /// Строки списка: группа и файл в ней; без файла — заголовок группы.
    lines: Vec<(usize, Option<usize>)>,
}

impl Twins {
    /// `Err` — в этой папке искать нельзя.
    pub fn start(ctx: &egui::Context, root: PathBuf, hidden: bool) -> Result<Self, String> {
        if is_forbidden(&root, &forbidden()) {
            return Err(tr("Здесь файлы Windows и программ: их копии нужны на своих местах", "These are files of Windows and programs: their copies are needed where they are").into());
        }
        let path = root.clone();
        let job = Job::start(ctx, move |progress| find(&path, hidden, progress));
        Ok(Self { root, job, report: None, lines: Vec::new() })
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.report.is_none()
    }

    fn take(&mut self, report: Result<Report, String>) {
        if let Ok(report) = &report {
            let line = |(at, group): (usize, &Group)| {
                std::iter::once((at, None)).chain((0..group.files.len()).map(move |file| (at, Some(file))))
            };
            self.lines = report.groups.iter().enumerate().flat_map(line).collect();
        }
        self.report = Some(report);
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Ask> {
        if let Some(report) = self.job.receive() {
            self.take(report);
        }
        let mut ask = None;
        let title = say!("Одинаковые файлы: {}", "Identical files: {}", name_of(&self.root));
        let closed = dialog::show(ctx, "twins", 760.0, &title, |ui| {
            match &mut self.report {
                None => dialog::waiting(ui, &self.job.progress, tr("Сравниваю содержимое файлов…", "Comparing the contents of files…")),
                Some(Err(error)) => _ = ui.colored_label(ui.visuals().error_fg_color, &*error),
                Some(Ok(report)) => {
                    let extra: u64 = report.groups.iter().map(|group| group.size * (group.files.len() as u64 - 1)).sum();
                    let mut line = match report.groups.is_empty() {
                        true => tr("Одинаковых файлов нет", "There are no identical files").to_owned(),
                        false => say!("Лишние копии занимают {}. Один файл в каждой группе всегда остаётся", "Extra copies take {}. One file in each group always stays", format::size(extra)),
                    };
                    if report.failed > 0 {
                        line += &say!(". Не удалось прочитать: {}", ". Could not be read: {}", format::number(report.failed));
                    }
                    ui.label(line);
                    ui.add_space(6.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let area = ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]);
                    let (lines, root) = (&self.lines, &self.root);
                    area.show_rows(ui, dialog::LINE, lines.len(), |ui, range| {
                        for &(at, file) in &lines[range] {
                            if let Some(path) = line_ui(ui, &mut report.groups[at], file, root) {
                                ask = Some(Ask::Show(path));
                            }
                        }
                    });
                }
            }
            dialog::buttons(ui, |ui| {
                if ui.button(tr("Закрыть", "Close")).clicked() {
                    ask = Some(Ask::Close);
                }
                let Some(Ok(report)) = &mut self.report else { return };
                if report.groups.is_empty() {
                    return;
                }
                let (count, size) = marked(report);
                let title = say!("В корзину: {}, {}", "Recycle: {}, {}", format::number(count), format::size(size));
                if ui.add_enabled(count > 0, egui::Button::new(title)).clicked() {
                    ask = Some(check(report).map_or_else(Ask::Fail, |paths| Ask::Work(Work::Recycle(paths))));
                }
                let title = if count > 0 { tr("Снять отметки", "Clear all") } else { tr("Отметить лишние", "Mark extra copies") };
                if ui.button(title).clicked() {
                    for group in &mut report.groups {
                        group.files.iter_mut().enumerate().for_each(|(at, file)| file.on = count == 0 && at > 0);
                    }
                }
            });
        });
        if closed { Some(Ask::Close) } else { ask }
    }
}

fn marked(report: &Report) -> (usize, u64) {
    let marked = |group: &Group| group.files.iter().filter(|file| file.on).count();
    let count = report.groups.iter().map(marked).sum();
    (count, report.groups.iter().map(|group| group.size * marked(group) as u64).sum())
}

/// Пути отмеченных. `Err`, если за это время файлы изменились: сравнивали уже не их.
fn check(report: &Report) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for group in report.groups.iter().filter(|group| group.files.iter().any(|file| file.on)) {
        let same = |file: &Twin| {
            std::fs::metadata(&file.path).is_ok_and(|about| about.len() == group.size && about.last_write_time() == file.modified)
        };
        // Важны и те, что уйдут, и те, что останутся: иначе пропала бы последняя копия.
        if let Some(file) = group.files.iter().find(|file| !same(file)) {
            let name = name_of(&file.path);
            return Err(say!("«{name}» изменился или исчез. Поищите одинаковые файлы заново", "“{name}” has changed or disappeared. Look for identical files again"));
        }
        if group.files.iter().all(|file| file.on) {
            return Err(tr("Отмечены все копии файла", "All copies of a file are marked").into());
        }
        paths.extend(group.files.iter().filter(|file| file.on).map(|file| file.path.clone()));
    }
    Ok(paths)
}

/// Возвращает путь, если файл просят показать.
fn line_ui(ui: &mut egui::Ui, group: &mut Group, file: Option<usize>, root: &Path) -> Option<PathBuf> {
    let (strong, weak) = (ui.visuals().text_color(), ui.visuals().weak_text_color());
    let Some(at) = file else {
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::new(ui.available_width(), dialog::LINE), egui::Sense::hover());
        let title = format!("{} × {}", group.files.len(), format::size(group.size));
        dialog::put(ui, rect, 4.0, rect.width(), &title, crate::app::ACCENT);
        return None;
    };
    let (rect, response) = dialog::row(ui);
    // Последнюю неотмеченную копию отметить нельзя.
    let last = !group.files[at].on && group.files.iter().filter(|file| !file.on).count() == 1;
    let file = &mut group.files[at];
    let square = egui::Rect::from_center_size(rect.left_center() + egui::Vec2::new(16.0, 0.0), egui::Vec2::splat(18.0));
    let hint = tr("Это последняя копия, она остаётся", "This is the last copy, it stays");
    ui.add_enabled_ui(!last, |ui| ui.put(square, egui::Checkbox::without_text(&mut file.on)).on_disabled_hover_text(hint));
    let show = egui::Rect::from_min_max(egui::Pos2::new(rect.right() - 80.0, rect.top()), rect.max);
    let place = file.path.strip_prefix(root).unwrap_or(&file.path).display().to_string();
    dialog::put(ui, rect, 34.0, rect.width() - 190.0, &place, if file.on { weak } else { strong });
    dialog::put(ui, rect, rect.width() - 180.0, rect.width() - 85.0, &format::date(file.modified, format::now()), weak);
    if response.clicked() && !last {
        file.on = !file.on;
    }
    let link = ui.put(show, egui::Button::new(RichText::new(tr("показать", "show")).size(12.5)).frame(false));
    response.on_hover_text(file.path.display().to_string());
    link.clicked().then(|| file.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    #[test]
    fn finds_only_real_copies() {
        let folder = Folder::new("twins");
        std::fs::create_dir_all(folder.0.join("вложенная")).unwrap();
        let put = |name: &str, bytes: &[u8]| std::fs::write(folder.0.join(name), bytes).unwrap();
        // Начало у всех общее, отличается только конец.
        let mut long = vec![7u8; 200_000];
        put("фото.jpg", &long);
        put("вложенная\\фото (2).jpg", &long);
        put("вложенная\\другое имя.jpg", &long);
        *long.last_mut().unwrap() = 8;
        put("не то.jpg", &long);
        put("a.txt", b"one");
        put("b1.txt", b"one");
        put("c.txt", b"two");
        put("пусто1", b"");
        put("пусто2", b"");
        // Второе имя того же файла места не занимает.
        std::fs::hard_link(folder.0.join("c.txt"), folder.0.join("ссылка.txt")).unwrap();
        let mut report = find(&folder.0, true, &Progress::default()).unwrap();
        let names: Vec<Vec<String>> = report.groups.iter().map(|g| g.files.iter().map(|f| name_of(&f.path)).collect()).collect();
        assert_eq!(names, [vec!["фото.jpg", "фото (2).jpg", "другое имя.jpg"], vec!["a.txt", "b1.txt"]]);
        assert_eq!(report.failed, 0);

        // Удалить можно только пока всё как было, и не последнюю копию.
        report.groups[1].files[1].on = true;
        assert_eq!(marked(&report), (1, 3));
        assert_eq!(check(&report).unwrap(), [folder.0.join("b1.txt")]);
        report.groups[1].files[0].on = true;
        assert!(check(&report).is_err());
        report.groups[1].files[0].on = false;
        put("a.txt", b"changed");
        assert!(check(&report).unwrap_err().contains("a.txt"));
    }

    #[test]
    fn stays_away_from_windows_and_stops() {
        let windir = PathBuf::from(std::env::var("SystemRoot").unwrap());
        let ctx = egui::Context::default();
        assert!(Twins::start(&ctx, windir.join("system32"), false).is_err());
        let progress = Progress::default();
        progress.stop();
        assert!(find(Path::new("C:\\"), false, &progress).unwrap().groups.is_empty());
    }
}
