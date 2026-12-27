//! Какая программа держит файл или папку и мешает их удалить, переместить или переименовать.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{RichText, ScrollArea};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx};
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
use windows_core::{GUID, HSTRING};
use windows_sys::Wdk::Storage::FileSystem::{FileProcessIdsUsingFileInformation, NtQueryInformationFile};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    WM_CLOSE,
};

use crate::dialog::{self, Ask, Job, Progress};
use crate::lang::{say, tr};
use crate::pane::name_of;

const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// Предел на случай, если спросили про целый диск.
const MOST: usize = 100_000;

pub struct Holder {
    pid: u32,
    pub name: String,
    /// Что именно открыто: первый найденный файл и сколько их всего.
    pub file: PathBuf,
    files: usize,
    /// Программу можно попросить закрыться: у неё есть обычное окно.
    polite: bool,
}

#[derive(Default)]
pub struct Report {
    pub holders: Vec<Holder>,
    /// Проверено не всё: слишком много файлов, вышло время или не пустили.
    partial: bool,
}

/// Кто держит эти файлы и всё, что лежит в папках. `within` ограничивает время.
pub fn find(paths: &[PathBuf], within: Option<Duration>, progress: &Progress) -> Report {
    let begin = Instant::now();
    let mut found: HashMap<u32, (PathBuf, usize)> = HashMap::new();
    let mut queue = paths.to_vec();
    let (mut looked, mut partial) = (0, false);
    let mut buffer = vec![0usize; 256];
    while let Some(item) = queue.pop() {
        if progress.is_stopped() || looked >= MOST || within.is_some_and(|most| begin.elapsed() > most) {
            partial = true;
            break;
        }
        looked += 1;
        match users_of(&item, &mut buffer) {
            Some(pids) => pids.into_iter().for_each(|pid| found.entry(pid).or_insert_with(|| (item.clone(), 0)).1 += 1),
            None => partial = true,
        }
        // По ссылкам на другие папки не ходим: их удаление не затрагивает.
        if item.symlink_metadata().is_ok_and(|about| about.is_dir()) {
            match std::fs::read_dir(&item) {
                Ok(items) => queue.extend(items.flatten().map(|item| item.path())),
                Err(_) => partial = true,
            }
        }
    }
    // Себя не показываем: на время работы с файлами слежение за папками и так отпускает их.
    found.remove(&std::process::id());
    if found.is_empty() {
        return Report { holders: Vec::new(), partial };
    }
    let programs = programs();
    let windows = windows();
    let mut holders: Vec<Holder> = found
        .into_iter()
        // Пока искали, программа могла закрыться.
        .filter_map(|(pid, (file, files))| {
            let exe = programs.get(&pid)?;
            // Окна Проводника — это и панель задач: её закрывать нельзя.
            let polite = !exe.eq_ignore_ascii_case("explorer.exe") && windows.iter().any(|(_, owner)| *owner == pid);
            Some(Holder { pid, name: title(pid, exe), file, files, polite })
        })
        .collect();
    holders.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.name.cmp(&b.name)));
    Report { holders, partial }
}

/// Номера процессов, у которых открыт этот файл или папка.
fn users_of(path: &Path, buffer: &mut Vec<usize>) -> Option<Vec<u32>> {
    // Доступ только к свойствам: так открывается даже полностью занятый файл.
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    for _ in 0..8 {
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: дескриптор действителен, размер в байтах совпадает с буфером.
        let code = unsafe {
            NtQueryInformationFile(
                file.as_raw_handle(),
                &mut status,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer[..]) as u32,
                FileProcessIdsUsingFileInformation,
            )
        };
        if code == STATUS_INFO_LENGTH_MISMATCH {
            buffer.resize(buffer.len() * 4, 0);
            continue;
        }
        if code < 0 {
            return None;
        }
        // Раскладка: число (u32 с выравниванием), затем сами номера.
        let count = (buffer[0] as u32 as usize).min(buffer.len() - 1);
        return Some(buffer[1..=count].iter().map(|&pid| pid as u32).collect());
    }
    None
}

/// Имена файлов всех запущенных программ. Так видны и те, о которых подробнее узнать нельзя.
fn programs() -> HashMap<u32, String> {
    let mut list = HashMap::new();
    // SAFETY: снимок закрывается один раз, размер записи задан, как требует Windows.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return list;
        }
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let name = entry.szExeFile.split(|&c| c == 0).next().unwrap_or_default();
            list.insert(entry.th32ProcessID, String::from_utf16_lossy(name));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    list
}

/// «Microsoft Word» вместо «WINWORD.EXE», если программа о себе это сообщает.
fn title(pid: u32, exe: &str) -> String {
    if pid == 4 {
        return tr("Windows (ядро системы)", "Windows (system kernel)").into();
    }
    let described = path_of(pid).and_then(|path| description(&path));
    described.map_or_else(|| exe.to_owned(), |text| format!("{text} ({exe})"))
}

fn path_of(pid: u32) -> Option<PathBuf> {
    let mut text = vec![0u16; 1024];
    let mut length = text.len() as u32;
    // SAFETY: дескриптор закрывается один раз, длина буфера верная.
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, text.as_mut_ptr(), &mut length);
        CloseHandle(process);
        ok != 0
    };
    ok.then(|| OsString::from_wide(&text[..length as usize]).into())
}

/// Описание программы, как в свойствах её файла.
fn description(path: &Path) -> Option<String> {
    /// `System.FileDescription`.
    const DESCRIPTION: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0x0CEF7D53_FA64_11D1_A203_0000F81FEDEE), pid: 3 };
    // SAFETY: COM закрывается, только если открыт; строка освобождается один раз.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let text = (|| {
            let name = HSTRING::from(path.as_os_str());
            let item: IShellItem2 = SHCreateItemFromParsingName(&name, None::<&IBindCtx>).ok()?;
            let raw = item.GetString(&DESCRIPTION).ok()?;
            let text = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0.cast()));
            text.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        text
    }
}

/// Обычные окна программ, те же, что на панели задач, и чьи они.
fn windows() -> Vec<(isize, u32)> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> i32 {
        // SAFETY: `list` — это вектор ниже, он жив, пока идёт перебор.
        unsafe {
            if IsWindowVisible(window) != 0 && GetWindow(window, GW_OWNER).is_null() && GetWindowTextLengthW(window) > 0 {
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                (*(list as *mut Vec<(isize, u32)>)).push((window as isize, pid));
            }
        }
        1
    }
    let mut list: Vec<(isize, u32)> = Vec::new();
    // SAFETY: функция вызывается только до возврата из EnumWindows.
    unsafe { EnumWindows(Some(add), &raw mut list as LPARAM) };
    list
}

/// Просит программу закрыться так же, как крестик: она успеет спросить о несохранённом.
fn ask_to_close(pid: u32) {
    for (window, _) in windows().into_iter().filter(|(_, owner)| *owner == pid) {
        // SAFETY: сообщение без указателей; окно могло уже исчезнуть, это не ошибка.
        unsafe { PostMessageW(window as HWND, WM_CLOSE, 0, 0) };
    }
}

/// Одна строка о том, кто помешал. `None` — никто.
pub fn blame(paths: &[PathBuf]) -> Option<String> {
    let report = find(paths, Some(Duration::from_secs(3)), &Progress::default());
    let first = report.holders.first()?;
    let more = report.holders.len() - 1;
    let others = if more > 0 { say!(" и ещё {more}", " and {more} more") } else { String::new() };
    let (file, name) = (name_of(&first.file), &first.name);
    Some(say!(
        "Не вышло: «{file}» держит {name}{others}. Подробнее: правая кнопка → Ещё → Кто держит файл",
        "Did not work: “{file}” is held by {name}{others}. More: right-click → More → Who holds the file"
    ))
}

/// Окошко «Кто держит файл».
pub struct Holders {
    paths: Vec<PathBuf>,
    job: Job<Report>,
    report: Option<Report>,
}

impl Holders {
    pub fn start(ctx: &egui::Context, paths: Vec<PathBuf>) -> Self {
        let job = Self::look(ctx, paths.clone(), Duration::ZERO);
        Self { paths, job, report: None }
    }

    fn look(ctx: &egui::Context, paths: Vec<PathBuf>, delay: Duration) -> Job<Report> {
        Job::start(ctx, move |progress| {
            std::thread::sleep(delay);
            find(&paths, None, progress)
        })
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.report.is_none()
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Ask> {
        if let Some(report) = self.job.receive() {
            self.report = Some(report);
        }
        let mut ask = None;
        // Через сколько проверить снова.
        let mut again = None;
        let title = match &self.paths[..] {
            [path] => say!("Кто держит «{}»", "Who holds “{}”", name_of(path)),
            _ => tr("Кто держит эти файлы", "Who holds these files").into(),
        };
        let closed = dialog::show(ctx, "holders", 560.0, &title, |ui| {
            match &self.report {
                None => dialog::waiting(ui, &self.job.progress, tr("Проверяю, какие программы открыли эти файлы…", "Checking which programs have these files open…")),
                Some(report) if report.holders.is_empty() => {
                    ui.label(tr("Файл никем не занят: его можно удалять и перемещать.", "Nothing holds it: it can be deleted and moved."));
                }
                Some(report) => {
                    ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                        for holder in &report.holders {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width() - 170.0);
                                    ui.label(RichText::new(&holder.name).strong());
                                    let more = holder.files - 1;
                                    let more = if more > 0 { say!(" и ещё {more}", " and {more} more") } else { String::new() };
                                    let file = ui.label(RichText::new(name_of(&holder.file) + &more).weak().size(12.5));
                                    file.on_hover_text(holder.file.display().to_string());
                                });
                                let hint = tr("Как крестиком: программа спросит, если что-то не сохранено", "Like the close button: the program will ask about unsaved work");
                                if holder.polite && ui.button(tr("Попросить закрыться", "Ask to close")).on_hover_text(hint).clicked() {
                                    ask_to_close(holder.pid);
                                    again = Some(Duration::from_millis(1200));
                                }
                            });
                            ui.add_space(6.0);
                        }
                    });
                    if report.holders.iter().any(|holder| !holder.polite) {
                        ui.label(RichText::new(tr("У некоторых программ нет окна. Завершить такую можно в TaskMan или диспетчере задач.", "Some programs have no window. End them in TaskMan or Task Manager.")).weak().size(12.5));
                    }
                }
            }
            if self.report.as_ref().is_some_and(|report| report.partial) {
                ui.label(RichText::new(tr("Проверено не всё: часть файлов открыть не удалось или их слишком много.", "Not everything was checked: some files could not be opened, or there are too many.")).weak().size(12.5));
            }
            dialog::buttons(ui, |ui| {
                if ui.button(tr("Закрыть", "Close")).clicked() {
                    ask = Some(Ask::Close);
                }
                if ui.add_enabled(self.report.is_some(), egui::Button::new(tr("Проверить снова", "Check again"))).clicked() {
                    again = Some(Duration::ZERO);
                }
            });
        });
        if let Some(delay) = again {
            self.report = None;
            self.job = Self::look(ctx, self.paths.clone(), delay);
        }
        if closed { Some(Ask::Close) } else { ask }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;
    use std::process::{Child, Command, Stdio};

    /// Копия ping.exe, запущенная из папки: её файл занят, пока она работает.
    pub fn run_from(folder: &Folder) -> (Child, PathBuf) {
        let deep = folder.0.join("внутри");
        std::fs::create_dir_all(&deep).unwrap();
        let exe = deep.join("занят.exe");
        let windir = std::env::var("WINDIR").unwrap();
        std::fs::copy(format!("{windir}\\System32\\ping.exe"), &exe).unwrap();
        let child = Command::new(&exe).args(["-n", "30", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
        (child, exe)
    }

    #[test]
    fn finds_program_by_file_and_by_folder() {
        let folder = Folder::new("locks");
        let (mut child, exe) = run_from(&folder);
        let reports = [exe.clone(), folder.0.clone()].map(|path| find(&[path], None, &Progress::default()));
        let told = blame(std::slice::from_ref(&folder.0));
        child.kill().unwrap();
        child.wait().unwrap();
        for report in reports {
            let holder = report.holders.iter().find(|holder| holder.pid == child.id()).expect("программа не найдена");
            assert_eq!(holder.file, exe);
            assert!(holder.name.contains("занят.exe") && !holder.polite, "{}", holder.name);
        }
        assert!(told.unwrap().contains("занят.exe"));
        assert!(blame(std::slice::from_ref(&folder.0)).is_none());
    }

    /// Настоящее окно, за краем экрана: программа держит файл, и её просят закрыться.
    #[test]
    #[ignore = "на несколько секунд открывает окно другой программы"]
    fn asks_a_window_to_close() {
        let folder = Folder::new("polite");
        folder.file("отчёт.txt", 10);
        let file = folder.0.join("отчёт.txt");
        let script = format!(
            "Add-Type -A System.Windows.Forms; $f=[IO.File]::Open('{}','Open','Read','None'); $w=New-Object Windows.Forms.Form; \
             $w.Text='FilerMan test'; $w.StartPosition='Manual'; $w.Left=-9000; [void]$w.ShowDialog(); $f.Close()",
            file.display()
        );
        let mut child = Command::new("powershell").args(["-NoProfile", "-Command", &script]).spawn().unwrap();
        let begin = Instant::now();
        let pid = child.id();
        let ready = || find(std::slice::from_ref(&file), None, &Progress::default()).holders.iter().any(|h| h.pid == pid && h.polite);
        while !ready() {
            assert!(begin.elapsed() < Duration::from_secs(20), "окно не появилось");
            std::thread::sleep(Duration::from_millis(100));
        }
        ask_to_close(pid);
        while child.try_wait().unwrap().is_none() {
            if begin.elapsed() > Duration::from_secs(30) {
                child.kill().unwrap();
                panic!("программа не закрылась");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(find(&[file], None, &Progress::default()).holders.is_empty());
    }

    #[test]
    fn stops_when_asked() {
        let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
        let progress = Progress::default();
        progress.stop();
        let begin = Instant::now();
        assert!(find(&[windir], None, &progress).partial && begin.elapsed() < Duration::from_secs(1));
    }
}
