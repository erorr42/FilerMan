//! Копирование, перемещение, переименование, новая папка, удаление и отмена.
//!
//! Работу делает Windows (IFileOperation), как в Проводнике: она же спрашивает о замене,
//! показывает ход и просит права администратора.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows::Win32::Foundation::{E_ABORT, HWND};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IBindCtx,
};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE,
    FOFX_SHOWELEVATIONPROMPT, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_core::{HRESULT, HSTRING, PCWSTR, Ref, implement};

use crate::folder::long;
use crate::lang::{say, tr};

/// Пользователь сам прервал операцию.
const CANCELLED: [HRESULT; 3] = [HRESULT(0x8007_04C7_u32 as i32), HRESULT(0x8027_0000_u32 as i32),
    HRESULT(0x8027_0001_u32 as i32)];

#[derive(Clone, PartialEq, Debug)]
pub enum Work {
    Copy(Vec<PathBuf>, PathBuf),
    Move(Vec<PathBuf>, PathBuf),
    Rename(PathBuf, OsString),
    /// Много новых имён сразу. Порядок важен: имя может освободиться по ходу дела.
    Names(Vec<(PathBuf, OsString)>),
    Recycle(Vec<PathBuf>),
    /// Удалить мимо корзины. Согласие уже получено.
    Erase(Vec<PathBuf>),
    /// Новая папка внутри этой.
    NewFolder(PathBuf),
    /// Пустой текстовый файл в этой папке.
    NewFile(PathBuf),
    /// Каждый файл — в свою папку: так одна папка догоняет другую.
    Sync(Vec<(PathBuf, PathBuf)>),
    Undo(Vec<Step>),
}

/// Что получилось с одним файлом или папкой: этого достаточно для отмены.
#[derive(Clone, PartialEq, Debug)]
pub struct Step {
    /// Откуда взялось. `None` — появилось новое, для отмены его нужно убрать в корзину.
    pub original: Option<PathBuf>,
    pub now: PathBuf,
}

#[derive(Default, Debug)]
pub struct Outcome {
    pub steps: Vec<Step>,
    /// Что не удалось отменить: можно попробовать ещё раз.
    pub left: Vec<Step>,
    /// Заменено или слито с тем, что уже было: такое отменить нельзя.
    pub replaced: usize,
    /// Удалено насовсем.
    pub erased: Vec<PathBuf>,
    /// Осталось на месте, потому что корзины здесь нет.
    pub no_bin: Vec<PathBuf>,
    /// Осталось на прежнем месте, хотя должно было уйти: возможно, файл занят.
    pub stuck: Vec<PathBuf>,
    /// Все удавшиеся пути, их выделит список.
    pub made: Vec<PathBuf>,
    pub error: Option<String>,
}

/// Счётчик идущих операций, общий с окном.
#[derive(Default)]
pub struct Busy {
    count: AtomicUsize,
    closing: AtomicBool,
}

impl Busy {
    pub fn begin(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }

    pub fn end(&self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn is_busy(&self) -> bool {
        self.count.load(Ordering::SeqCst) > 0
    }

    /// Просьба закрыть окно. `false` — придётся подождать.
    pub fn close(&self) -> bool {
        self.closing.store(true, Ordering::SeqCst);
        !self.is_busy()
    }

    /// Закрываться раздумали.
    pub fn stay(&self) {
        self.closing.store(false, Ordering::SeqCst);
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    pub fn may_close(&self) -> bool {
        self.is_closing() && !self.is_busy()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Переместить, переименовать или, если некуда, убрать в корзину.
    Move,
    Copy,
    New,
    NewFile,
    Erase,
}

/// Одна просьба к Windows.
struct Request {
    /// Что взять; для новой папки или файла — будущий путь.
    from: PathBuf,
    /// Папка и имя назначения; `None` — удалить.
    to: Option<(PathBuf, OsString)>,
    way: Way,
    /// Исходный шаг, если это отмена.
    undo: Option<Step>,
}

/// Выполняет работу и ждёт конца, поэтому не для потока окна.
/// `quiet` — без окон Windows, на всё «да»: только для тестов.
pub fn run(window: isize, work: Work, quiet: bool) -> Outcome {
    // SAFETY: COM открывается и закрывается в этом же потоке, все объекты живут внутри perform.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let outcome = perform(window, work, quiet);
        if com.is_ok() {
            CoUninitialize();
        }
        outcome
    }
}

fn requests(work: Work) -> Vec<Request> {
    let into = |from: Vec<PathBuf>, to: PathBuf, way| {
        from.into_iter()
            .filter_map(|from| {
                let name = from.file_name()?.to_owned();
                Some(Request { from, to: Some((to.clone(), name)), way, undo: None })
            })
            .collect()
    };
    let away = |from: Vec<PathBuf>, way| {
        from.into_iter().map(|from| Request { from, to: None, way, undo: None }).collect()
    };
    match work {
        Work::Copy(from, to) => into(from, to, Way::Copy),
        Work::Move(from, to) => into(from, to, Way::Move),
        Work::Rename(from, name) => {
            let to = from.parent().map(|folder| (folder.to_owned(), name));
            // Без папки назначения просьба значила бы удаление.
            if to.is_none() {
                return Vec::new();
            }
            vec![Request { from, to, way: Way::Move, undo: None }]
        }
        Work::Names(list) => list
            .into_iter()
            .filter_map(|(from, name)| {
                let to = Some((from.parent()?.to_owned(), name));
                Some(Request { from, to, way: Way::Move, undo: None })
            })
            .collect(),
        Work::Recycle(from) => away(from, Way::Move),
        Work::Erase(from) => away(from, Way::Erase),
        Work::NewFolder(to) => {
            let name = free_name(&to, tr("Новая папка", "New folder"), "");
            vec![Request { from: to.join(&name), to: Some((to, name)), way: Way::New, undo: None }]
        }
        Work::NewFile(to) => {
            let name = free_name(&to, tr("Новый текстовый файл", "New text file"), ".txt");
            vec![Request { from: to.join(&name), to: Some((to, name)), way: Way::NewFile, undo: None }]
        }
        Work::Sync(list) => list
            .into_iter()
            .filter_map(|(from, to)| {
                let name = from.file_name()?.to_owned();
                Some(Request { from, to: Some((to, name)), way: Way::Copy, undo: None })
            })
            .collect(),
        Work::Undo(steps) => steps
            .into_iter()
            .rev()
            .filter_map(|step| {
                let to = match &step.original {
                    None => None,
                    Some(path) => Some((path.parent()?.to_owned(), path.file_name()?.to_owned())),
                };
                Some(Request { from: step.now.clone(), to, way: Way::Move, undo: Some(step) })
            })
            .collect(),
    }
}

/// Это имя, а если такое уже есть — с номером, как в Проводнике: «Новая папка (2)».
pub fn free_name(folder: &Path, name: &str, extension: &str) -> OsString {
    let names = std::iter::once(format!("{name}{extension}")).chain((2..).map(|n| format!("{name} ({n}){extension}")));
    names.map(OsString::from).find(|name| !exists(&folder.join(name))).unwrap_or_default()
}

/// # Safety
/// COM должен быть открыт в этом потоке.
unsafe fn perform(window: isize, work: Work, quiet: bool) -> Outcome {
    let erase = matches!(work, Work::Erase(_));
    let requests = requests(work);
    let mut outcome = Outcome::default();
    let log = Rc::new(RefCell::new(Log::default()));
    // Что занято до начала: заменённое отменить нельзя, и трогать его при отмене тоже.
    let mut taken = HashSet::new();
    let mut queued = Vec::new();
    // Что к этому времени уже получит другое имя: сейчас оно занято, а к своей очереди свободно.
    let mut freed = HashSet::new();
    // SAFETY: условия функции; строки живут дольше вызовов.
    let result: windows_core::Result<()> = unsafe {
        (|| {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            let mut flags = FOF_NO_CONNECTED_ELEMENTS | FOFX_SHOWELEVATIONPROMPT;
            flags |= match erase {
                // Об удалении насовсем программа уже спросила сама.
                true => FOF_NOCONFIRMATION,
                false => FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOFX_RECYCLEONDELETE,
            };
            if quiet {
                flags |= FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI;
            }
            // Копия рядом с оригиналом получает новое имя.
            let beside = |r: &Request| {
                let near = r.to.as_ref().is_some_and(|(to, _)| r.from.parent() == Some(to));
                matches!(r.way, Way::Copy | Way::New | Way::NewFile) && near
            };
            if requests.iter().any(beside) {
                flags |= FOF_RENAMEONCOLLISION;
            }
            operation.SetOperationFlags(FILEOPERATION_FLAGS(flags.0))?;
            if window != 0 {
                operation.SetOwnerWindow(HWND(window as _))?;
            }
            let sink: IFileOperationProgressSink = Sink { log: Rc::clone(&log), erase }.into();
            for request in requests {
                if let Some(name) = occupied(&request, &freed) {
                    outcome.error = Some(say!("Имя «{name}» здесь уже занято", "The name “{name}” is already taken here"));
                    outcome.left.extend(request.undo);
                    continue;
                }
                match add(&operation, &sink, &request) {
                    Ok(key) => {
                        let target = request.to.as_ref().map(|(to, name)| to.join(name));
                        let busy = target.is_some_and(|target| {
                            let same = lower(&target) == lower(&request.from);
                            !taken.insert(lower(&target)) || !same && exists(&target) && !freed.contains(&lower(&target))
                        });
                        if request.way == Way::Move {
                            freed.insert(lower(&request.from));
                        }
                        queued.push((request, key, busy));
                    }
                    Err(error) => {
                        outcome.error = Some(format!("{}: {}", request.from.display(), explain(&error)));
                        outcome.left.extend(request.undo.filter(|step| exists(&step.now)));
                    }
                }
            }
            if queued.is_empty() { Ok(()) } else { operation.PerformOperations() }
        })()
    };

    let log = log.borrow();
    for (request, key, busy) in queued {
        let done = log.done.iter().find(|(from, _)| *from == key).map(|(_, to)| to.clone());
        let gone = !exists(&request.from);
        match done {
            Some(Some(now)) if exists(&now) => {
                let now = as_asked(now, &request);
                let target = request.to.as_ref().map(|(to, name)| to.join(name));
                if busy && target.is_some_and(|target| lower(&target) == lower(&now)) {
                    outcome.replaced += 1;
                } else {
                    let original = (request.way == Way::Move).then(|| request.from.clone());
                    outcome.steps.push(Step { original, now: now.clone() });
                }
                forget_in_bin(&request.from);
                if !in_bin(&now) {
                    outcome.made.push(now);
                }
            }
            // Удалилось мимо корзины: вернуть нечего.
            Some(None) if gone && request.to.is_none() => outcome.erased.push(request.from),
            _ => {
                if log.no_bin && request.to.is_none() && !gone {
                    outcome.no_bin.push(request.from);
                } else if matches!(request.way, Way::Move | Way::Erase) && !gone {
                    outcome.stuck.push(request.from);
                }
                outcome.left.extend(request.undo);
            }
        }
    }
    if log.no_bin {
        outcome.error = Some(tr("Здесь нет корзины, поэтому ничего не удалено насовсем", "There is no Recycle Bin here, so nothing was deleted permanently").into());
    } else if let Err(error) = result
        && !CANCELLED.contains(&error.code())
    {
        outcome.error = Some(explain(&error));
    } else if let Some(code) = log.failed {
        outcome.error = Some(explain(&code.into()));
    }
    outcome
}

/// Переименование в занятое имя затёрло бы чужой файл. Смена только регистра букв не мешает.
fn occupied(request: &Request, freed: &HashSet<String>) -> Option<String> {
    let (folder, name) = request.to.as_ref()?;
    let target = folder.join(name);
    let rename = request.way == Way::Move && request.from.parent() == Some(folder);
    (rename && lower(&target) != lower(&request.from) && exists(&target) && !freed.contains(&lower(&target)))
        .then(|| name.to_string_lossy().into())
}

/// Ставит просьбу в очередь и отдаёт путь, по которому её узнает `Sink`.
unsafe fn add(
    operation: &IFileOperation,
    sink: &IFileOperationProgressSink,
    request: &Request,
) -> windows_core::Result<PathBuf> {
    // SAFETY: COM открыт, строки живут до конца вызовов.
    unsafe {
        let shell = |path: &Path| {
            SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(path.as_os_str()), None::<&IBindCtx>)
        };
        if let (Way::New | Way::NewFile, Some((folder, name))) = (request.way, &request.to) {
            let kind = if request.way == Way::New { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
            let name = HSTRING::from(name.as_os_str());
            operation.NewItem(&shell(folder)?, kind.0, &name, PCWSTR::null(), sink)?;
            // Новое всегда одно, путь к нему узнаем из ответа.
            return Ok(PathBuf::new());
        }
        let item = shell(&request.from)?;
        let key = path_of(&item).unwrap_or_else(|| request.from.clone());
        match &request.to {
            None => operation.DeleteItem(&item, sink)?,
            Some((folder, name)) if request.way == Way::Move && request.from.parent() == Some(folder) => {
                operation.RenameItem(&item, &HSTRING::from(name.as_os_str()), sink)?;
            }
            Some((folder, name)) => {
                let folder = shell(folder)?;
                let name = HSTRING::from(name.as_os_str());
                if request.way == Way::Copy {
                    operation.CopyItem(&item, &folder, &name, sink)?;
                } else {
                    operation.MoveItem(&item, &folder, &name, sink)?;
                }
            }
        }
        Ok(key)
    }
}

#[derive(Default)]
struct Log {
    /// Откуда и куда; `None` — без нового места.
    done: Vec<(PathBuf, Option<PathBuf>)>,
    no_bin: bool,
    failed: Option<HRESULT>,
}

/// Windows сообщает сюда, что стало с каждым файлом.
#[implement(IFileOperationProgressSink)]
struct Sink {
    log: Rc<RefCell<Log>>,
    /// Удалять насовсем разрешено.
    erase: bool,
}

impl Sink {
    fn note(&self, item: Ref<IShellItem>, result: HRESULT, new: Ref<IShellItem>) {
        if result.is_ok()
            && let Some(from) = item.as_ref().and_then(path_of)
        {
            self.log.borrow_mut().done.push((from, new.as_ref().and_then(path_of)));
        }
        if result.is_err() && !CANCELLED.contains(&result) {
            self.log.borrow_mut().failed.get_or_insert(result);
        }
    }
}

type Done = windows_core::Result<()>;

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> Done {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Done {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Done {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: &PCWSTR,
        result: HRESULT,
        new: Ref<IShellItem>,
    ) -> Done {
        self.note(item, result, new);
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Done {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        result: HRESULT,
        new: Ref<IShellItem>,
    ) -> Done {
        self.note(item, result, new);
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Done {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        result: HRESULT,
        new: Ref<IShellItem>,
    ) -> Done {
        self.note(item, result, new);
        Ok(())
    }
    /// Без этого признака Windows удалит файл насовсем: если на это не согласились, останавливаемся.
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Done {
        if !self.erase && flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.log.borrow_mut().no_bin = true;
            return Err(E_ABORT.into());
        }
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, item: Ref<IShellItem>, result: HRESULT, new: Ref<IShellItem>) -> Done {
        self.note(item, result, new);
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Done {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        result: HRESULT,
        new: Ref<IShellItem>,
    ) -> Done {
        match new.as_ref().and_then(path_of).filter(|_| result.is_ok()) {
            Some(new) => self.log.borrow_mut().done.push((PathBuf::new(), Some(new))),
            None if CANCELLED.contains(&result) => {}
            None => _ = self.log.borrow_mut().failed.get_or_insert(result),
        }
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Done {
        Ok(())
    }
    fn ResetTimer(&self) -> Done {
        Ok(())
    }
    fn PauseTimer(&self) -> Done {
        Ok(())
    }
    fn ResumeTimer(&self) -> Done {
        Ok(())
    }
}

fn path_of(item: &IShellItem) -> Option<PathBuf> {
    // SAFETY: строку с нулём на конце выделяет Windows, освобождаем её мы.
    unsafe {
        let text = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        Some(path.into())
    }
}

/// Windows отдаёт полные имена, даже если папку назвали коротко (`RUNNER~1`). Без этого заменённое
/// выглядело бы новым, и отмена отправила бы в корзину то, что лежало здесь раньше.
fn as_asked(now: PathBuf, request: &Request) -> PathBuf {
    match (&request.to, now.parent(), now.file_name()) {
        (Some((to, _)), Some(parent), Some(name)) if lower(&long(to)) == lower(&long(parent)) => to.join(name),
        _ => now,
    }
}

/// Сам путь, без перехода по ссылкам.
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn in_bin(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

/// Рядом с файлом `$R…` в корзине лежит запись `$I…`. Файл вернулся — запись больше не нужна.
fn forget_in_bin(path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if let Some(rest) = name.strip_prefix("$R")
        && in_bin(path)
        && !exists(path)
    {
        let _ = std::fs::remove_file(path.with_file_name(format!("$I{rest}")));
    }
}

fn explain(error: &windows_core::Error) -> String {
    match error.code().0 as u32 {
        0x8007_0002 | 0x8007_0003 => tr("не найдено, возможно, уже удалено или перенесено", "not found, it may have been deleted or moved already").into(),
        0x8007_0005 | 0x8027_0021 | 0x8027_0022 | 0x8027_003F => tr("нет доступа", "access denied").into(),
        0x8007_0020 | 0x8027_0027 | 0x8027_0028 => tr("файл занят другой программой", "the file is in use by another program").into(),
        0x8027_0009 | 0x8027_000A => tr("папку нельзя поместить в неё саму", "a folder cannot be put inside itself").into(),
        0x8007_0070 | 0x8027_0032 | 0x8027_0033 => tr("на диске не хватает места", "there is not enough space on the drive").into(),
        code => match error.message().trim() {
            "" => say!("ошибка 0x{code:08X}", "error 0x{code:08X}"),
            text => text.to_owned(),
        },
    }
}

/// Проверяет новое имя до обращения к Windows.
pub fn check_name(text: &str) -> Result<OsString, String> {
    // Точки и пробелы в конце Windows всё равно отбросит.
    let name = text.trim_start().trim_end_matches([' ', '.']);
    if name.is_empty() {
        return Err(tr("Имя не может быть пустым", "The name cannot be empty").into());
    }
    if name.contains(|c: char| "\\/:*?\"<>|".contains(c) || c.is_control()) {
        return Err(tr("В имени нельзя использовать \\ / : * ? \" < > |", "A name cannot contain \\ / : * ? \" < > |").into());
    }
    Ok(OsStr::new(name).to_owned())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    /// Убирает из корзины то, что туда положил сам тест.
    pub fn clean_bin(outcome: &Outcome) {
        for step in outcome.steps.iter().filter(|step| in_bin(&step.now)) {
            match step.now.is_dir() {
                true => std::fs::remove_dir_all(&step.now).unwrap(),
                false => std::fs::remove_file(&step.now).unwrap(),
            }
            forget_in_bin(&step.now);
        }
    }

    fn go(work: Work) -> Outcome {
        std::thread::spawn(|| run(0, work, true)).join().unwrap()
    }

    fn undo(outcome: &Outcome) -> Outcome {
        go(Work::Undo(outcome.steps.clone()))
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// Папки «а» и «б», в «а» файл и вложенная папка.
    fn sample(name: &str) -> (Folder, PathBuf, PathBuf) {
        let folder = Folder::new(name);
        let (a, b) = (folder.0.join("а"), folder.0.join("б"));
        std::fs::create_dir_all(a.join("альбом")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("кот.txt"), "кот").unwrap();
        std::fs::write(a.join("альбом").join("лето.txt"), "лето").unwrap();
        (folder, a, b)
    }

    #[test]
    fn copies_and_takes_copies_back() {
        let (_folder, a, b) = sample("copy");
        let done = go(Work::Copy(vec![a.join("кот.txt"), a.join("альбом")], b.clone()));
        assert_eq!((done.steps.len(), done.replaced, &done.error), (2, 0, &None), "{done:?}");
        assert_eq!(read(&b.join("альбом").join("лето.txt")), "лето");
        assert_eq!(read(&a.join("кот.txt")), "кот");
        let back = undo(&done);
        assert!(back.left.is_empty() && back.error.is_none(), "{back:?}");
        assert_eq!(std::fs::read_dir(&b).unwrap().count(), 0);
        assert_eq!(read(&a.join("альбом").join("лето.txt")), "лето");
        // Копии ушли в корзину, а не пропали.
        assert!(back.steps.len() == 2 && back.steps.iter().all(|s| in_bin(&s.now)), "{back:?}");
        clean_bin(&back);
    }

    #[test]
    fn copy_beside_gets_a_new_name() {
        let (_folder, a, _) = sample("beside");
        let done = go(Work::Copy(vec![a.join("кот.txt")], a.clone()));
        assert_eq!(done.steps.len(), 1, "{done:?}");
        assert_ne!(done.steps[0].now, a.join("кот.txt"));
        assert_eq!((read(&done.steps[0].now).as_str(), read(&a.join("кот.txt")).as_str()), ("кот", "кот"));
        clean_bin(&undo(&done));
        assert_eq!(read(&a.join("кот.txt")), "кот");
    }

    #[test]
    fn moves_there_and_back() {
        let (_folder, a, b) = sample("move");
        let done = go(Work::Move(vec![a.join("кот.txt"), a.join("альбом")], b.clone()));
        assert_eq!(std::fs::read_dir(&a).unwrap().count(), 0);
        assert_eq!(read(&b.join("альбом").join("лето.txt")), "лето");
        let back = undo(&done);
        assert!(back.left.is_empty(), "{back:?}");
        assert_eq!(read(&a.join("кот.txt")), "кот");
        assert_eq!(read(&a.join("альбом").join("лето.txt")), "лето");
        assert_eq!(std::fs::read_dir(&b).unwrap().count(), 0);
    }

    #[test]
    fn undo_never_touches_what_was_there_before() {
        let (_folder, a, b) = sample("merge");
        std::fs::create_dir(b.join("альбом")).unwrap();
        std::fs::write(b.join("альбом").join("своё.txt"), "своё").unwrap();
        std::fs::write(b.join("кот.txt"), "старый").unwrap();
        let done = go(Work::Copy(vec![a.join("альбом"), a.join("кот.txt")], b.clone()));
        assert_eq!((done.steps.len(), done.replaced), (0, 2), "{done:?}");
        assert_eq!(read(&b.join("альбом").join("своё.txt")), "своё");
        assert_eq!(read(&b.join("альбом").join("лето.txt")), "лето");
    }

    /// То же, если папка названа коротко. Где короткие имена выключены, путь останется прежним.
    #[test]
    fn undo_knows_short_names() {
        let (_folder, a, b) = sample("short name");
        std::fs::create_dir(b.join("альбом")).unwrap();
        let short = crate::folder::tests::short(&b);
        assert_eq!(long(&short), b);
        let done = go(Work::Copy(vec![a.join("альбом"), a.join("кот.txt")], short.clone()));
        assert_eq!((done.replaced, done.steps.len()), (1, 1), "{done:?}");
        assert_eq!(done.steps[0].now, short.join("кот.txt"));
        let back = undo(&done);
        assert!(b.join("альбом").join("лето.txt").exists() && !b.join("кот.txt").exists(), "{back:?}");
        clean_bin(&back);
    }

    #[test]
    fn renames_and_renames_back() {
        let (_folder, a, _) = sample("rename");
        for name in ["пёс.txt", "КОТ.txt"] {
            let done = go(Work::Rename(a.join("кот.txt"), name.into()));
            assert_eq!(done.steps, [Step { original: Some(a.join("кот.txt")), now: a.join(name) }]);
            let back = undo(&done);
            assert!(back.left.is_empty(), "{back:?}");
            let names: Vec<_> = std::fs::read_dir(&a).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert!(names.contains(&"кот.txt".into()), "{names:?}");
        }
        // Чужой файл с таким именем остаётся цел.
        std::fs::write(a.join("пёс.txt"), "пёс").unwrap();
        let done = go(Work::Rename(a.join("кот.txt"), "пёс.txt".into()));
        assert_eq!(read(&a.join("пёс.txt")), "пёс", "{done:?}");
    }

    #[test]
    fn renames_a_chain_and_back() {
        let folder = Folder::new("ops-names");
        for n in 1..4 {
            folder.file(&format!("{n}.txt"), n);
        }
        let file = |n: usize| folder.0.join(format!("{n}.txt"));
        let sizes = || (1..5).map(|n| std::fs::metadata(file(n)).map_or(0, |m| m.len())).collect::<Vec<_>>();
        let list = [(3, 4), (2, 3), (1, 2)].map(|(from, to)| (file(from), format!("{to}.txt").into()));
        let outcome = go(Work::Names(list.to_vec()));
        assert_eq!((outcome.steps.len(), outcome.replaced, &outcome.error), (3, 0, &None));
        assert_eq!(sizes(), [0, 1, 2, 3]);
        let back = undo(&outcome);
        assert_eq!((back.left.len(), back.replaced, &back.error), (0, 0, &None));
        assert_eq!(sizes(), [1, 2, 3, 0]);
    }

    #[test]
    fn recycles_and_restores() {
        let (_folder, a, _) = sample("bin");
        let paths = vec![a.join("кот.txt"), a.join("альбом")];
        let done = go(Work::Recycle(paths.clone()));
        assert!(!exists(&paths[0]) && !exists(&paths[1]), "{done:?}");
        assert!(done.steps.len() == 2 && done.steps.iter().all(|s| in_bin(&s.now)), "{done:?}");
        let records: Vec<_> = done
            .steps
            .iter()
            .map(|s| {
                let name = s.now.file_name().unwrap().to_string_lossy().replacen("$R", "$I", 1);
                s.now.with_file_name(name)
            })
            .collect();
        assert!(records.iter().all(|r| exists(r)));
        let back = undo(&done);
        assert!(back.left.is_empty() && back.error.is_none(), "{back:?}");
        assert_eq!(read(&paths[0]), "кот");
        assert_eq!(read(&paths[1].join("лето.txt")), "лето");
        assert!(!records.iter().any(|r| exists(r)), "в корзине остались записи");
    }

    #[test]
    fn busy_and_missing_files_are_reported() {
        let (_folder, a, b) = sample("busy");
        use std::os::windows::fs::OpenOptionsExt;
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(a.join("кот.txt")).unwrap();
        let done = go(Work::Recycle(vec![a.join("кот.txt")]));
        assert!(done.steps.is_empty(), "{done:?}");
        assert_eq!(done.error.as_deref(), Some("файл занят другой программой"));
        assert_eq!(read(&a.join("кот.txt")), "кот");
        drop(open);
        let done = go(Work::Move(vec![a.join("нет"), a.join("кот.txt")], b.clone()));
        assert!(done.error.is_some() && done.steps.len() == 1, "{done:?}");
        assert_eq!(read(&b.join("кот.txt")), "кот");
    }

    /// Где корзины нет, Windows удаляла бы насовсем. Создаём такой случай, не прося о корзине.
    #[test]
    fn never_deletes_for_good() {
        let (_folder, a, _) = sample("no-bin");
        let path = a.join("кот.txt");
        let log = Rc::new(RefCell::new(Log::default()));
        // SAFETY: COM открыт в этом потоке до конца теста.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
            operation.SetOperationFlags(FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).unwrap();
            let sink = Sink { log: Rc::clone(&log), erase: false }.into();
            let request = Request { from: path.clone(), to: None, way: Way::Move, undo: None };
            add(&operation, &sink, &request).unwrap();
            let _ = operation.PerformOperations();
        }
        assert!(log.borrow().no_bin && log.borrow().done.is_empty());
        assert_eq!(read(&path), "кот");
    }

    #[test]
    fn makes_folders_and_takes_them_back() {
        let (_folder, a, _) = sample("new");
        let first = go(Work::NewFolder(a.clone()));
        assert_eq!(first.steps, [Step { original: None, now: a.join("Новая папка") }], "{first:?}");
        assert_eq!((first.made.len(), &first.error), (1, &None));
        std::fs::write(a.join("Новая папка (2)"), "").unwrap();
        let second = go(Work::NewFolder(a.clone()));
        assert_eq!(second.made, [a.join("Новая папка (3)")], "{second:?}");
        assert!(second.made[0].is_dir());
        for made in [first, second] {
            let back = undo(&made);
            assert!(back.left.is_empty() && !exists(&made.made[0]), "{back:?}");
            clean_bin(&back);
        }
        let done = go(Work::NewFolder(a.join("нет такой")));
        assert!(done.steps.is_empty() && done.error.is_some(), "{done:?}");
    }

    #[test]
    fn erases_only_what_was_asked() {
        let (_folder, a, _) = sample("erase");
        std::fs::write(a.join("сосед.txt"), "сосед").unwrap();
        let mut locked = std::fs::metadata(a.join("кот.txt")).unwrap().permissions();
        locked.set_readonly(true);
        std::fs::set_permissions(a.join("кот.txt"), locked).unwrap();
        let done = go(Work::Erase(vec![a.join("кот.txt"), a.join("альбом")]));
        // Шаги для отмены появились бы, если бы файлы оказались в корзине.
        assert_eq!((done.erased.len(), done.steps.len(), &done.error), (2, 0, &None), "{done:?}");
        let names: Vec<_> = std::fs::read_dir(&a).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["сосед.txt"]);
    }

    /// Папка ссылается на соседнюю: удаляется сама ссылка, а не то, что за ней.
    #[test]
    fn erases_a_link_but_not_its_target() {
        let (_folder, a, b) = sample("erase-link");
        let link = b.join("ссылка");
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&a).output().unwrap();
        assert!(made.status.success() && link.join("кот.txt").exists());
        let done = go(Work::Erase(vec![link.clone()]));
        assert_eq!(done.erased.len(), 1, "{done:?}");
        assert!(!exists(&link));
        assert_eq!(read(&a.join("кот.txt")), "кот");
        assert_eq!(read(&a.join("альбом").join("лето.txt")), "лето");
    }

    /// Та же папка через сетевой путь к своему компьютеру: корзины у таких путей нет.
    #[test]
    fn says_where_there_is_no_bin() {
        let (_folder, a, _) = sample("no-bin-share");
        let text = a.display().to_string();
        let share = PathBuf::from(format!("\\\\localhost\\{}$\\{}", &text[..1], &text[3..]));
        if !share.exists() {
            eprintln!("общий доступ к диску закрыт, проверить нельзя");
            return;
        }
        let path = share.join("кот.txt");
        let done = go(Work::Recycle(vec![path.clone()]));
        assert_eq!(read(&a.join("кот.txt")), "кот", "{done:?}");
        assert_eq!(done.no_bin, std::slice::from_ref(&path), "{done:?}");
        assert_eq!(go(Work::Erase(vec![path])).erased.len(), 1);
        assert!(!exists(&a.join("кот.txt")));
    }

    /// Как в настоящей программе, с окнами Windows: на мелких файлах они не появляются.
    #[test]
    #[ignore = "при неожиданности Windows покажет вопрос: запускать отдельно"]
    fn works_with_windows_dialogs_allowed() {
        let (_folder, a, b) = sample("loud");
        let loud = |work| std::thread::spawn(|| run(0, work, false)).join().unwrap();
        for work in [
            Work::Move(vec![a.join("альбом"), a.join("кот.txt")], b.clone()),
            Work::Rename(a.join("кот.txt"), "пёс.txt".into()),
            Work::Recycle(vec![a.join("альбом"), a.join("кот.txt")]),
        ] {
            let done = loud(work);
            assert!(!done.steps.is_empty() && done.error.is_none(), "{done:?}");
            let back = loud(Work::Undo(done.steps));
            assert!(back.left.is_empty() && back.error.is_none(), "{back:?}");
            assert_eq!(read(&a.join("кот.txt")), "кот");
            assert_eq!(read(&a.join("альбом").join("лето.txt")), "лето");
        }
    }

    #[test]
    fn checks_names() {
        assert_eq!(check_name(" отчёт 2.txt. ").unwrap(), "отчёт 2.txt");
        for bad in ["", " . ", "а/б", "что?", "a\nb"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn window_waits_for_work() {
        let busy = Busy::default();
        busy.begin();
        assert!(!busy.close() && !busy.may_close());
        busy.stay();
        busy.end();
        assert!(!busy.may_close(), "закрываться раздумали");
        assert!(busy.close() && busy.may_close());
    }
}
