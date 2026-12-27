//! Собственное меню Windows: в нём есть всё, что добавили другие программы, и «Свойства».
//!
//! Меню и всё, что из него открывают, живёт в своём потоке: чужие дополнения бывают медленными,
//! и список файлов их не ждёт.

// Тесты ничего не показывают, поэтому поток меню им не нужен.
#![cfg_attr(test, allow(dead_code))]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFObject, BHID_SFUIObject, CMF_EXTENDEDVERBS, CMF_ITEMMENU, CMF_NORMAL, CMIC_MASK_PTINVOKE,
    CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, ILCreateFromPathW,
    ILFree, IShellFolder, IShellItemArray, SEE_MASK_UNICODE, SHCreateShellItemArrayFromIDLists, SHMultiFileProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW, EnumWindows,
    GWL_STYLE, GetForegroundWindow, GetMessageW, GetWindowLongW, GetWindowThreadProcessId, HMENU, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
    TranslateMessage, WM_APP, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WNDCLASSW,
    WS_CAPTION, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows_core::{BOOL, Error, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, PSTR, Result, w};

use crate::lang::{Text, say, tr};
use crate::version;

/// Для чего меню.
#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    Files(Vec<PathBuf>),
    /// Пустое место в открытой папке.
    Inside(PathBuf),
}

#[derive(Clone, PartialEq, Debug)]
pub enum What {
    /// Показать меню в этом месте окна. `more` — с редкими командами, как с Shift в Проводнике.
    Show { at: (i32, i32), more: bool },
    Properties,
}

/// Команда из меню, которую программа выполняет сама: так её можно отменить.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ours {
    Open,
    Cut,
    Copy,
    Paste,
    Recycle,
}

pub enum Answer {
    Ours(Ours, Target),
    Failed(String),
}

struct Request {
    window: isize,
    target: Target,
    what: What,
}

/// Поток заводится при первом обращении: большинству запусков он не нужен.
pub struct Menus {
    requests: Option<Sender<Request>>,
    /// Невидимое окно потока меню.
    hidden: Arc<AtomicIsize>,
    answers: (Sender<Answer>, Receiver<Answer>),
}

impl Menus {
    pub fn new() -> Self {
        Self { requests: None, hidden: Arc::default(), answers: channel() }
    }

    pub fn ask(&mut self, ctx: &egui::Context, window: isize, target: Target, what: What) {
        let requests = self.requests.get_or_insert_with(|| {
            let (send, requests) = channel();
            let (hidden, answers, ctx) = (Arc::clone(&self.hidden), self.answers.0.clone(), ctx.clone());
            std::thread::spawn(move || {
                work(&requests, &hidden, |answer| {
                    let _ = answers.send(answer);
                    ctx.request_repaint();
                });
            });
            send
        });
        let _ = requests.send(Request { window, target, what });
        let hidden = self.hidden.load(Ordering::SeqCst);
        if hidden != 0 {
            // SAFETY: сообщение без данных, оно только будит поток.
            unsafe { _ = PostMessageW(Some(HWND(hidden as _)), WM_APP, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn answers(&self) -> Vec<Answer> {
        self.answers.1.try_iter().collect()
    }
}

static USED: AtomicBool = AtomicBool::new(false);

/// Окно программы закрыто, а «Свойства» или упаковка в архив из меню могут быть ещё открыты.
/// Они живут внутри программы, поэтому она ждёт, пока их закроют.
pub fn wait_for_windows() {
    const QUIET: Duration = Duration::from_secs(1);
    let mut empty = Instant::now();
    while USED.load(Ordering::Relaxed) && empty.elapsed() < QUIET {
        let mut found = false;
        // SAFETY: функция вызывается только во время EnumWindows, указатель ведёт на found.
        unsafe { _ = EnumWindows(Some(is_ours), LPARAM((&raw mut found) as isize)) };
        if found {
            empty = Instant::now();
        }
        // Те окна обращаются к окну программы и без ответа зависли бы.
        let mut message = MSG::default();
        // SAFETY: обычная обработка сообщений своего потока.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

unsafe extern "system" fn is_ours(window: HWND, found: LPARAM) -> BOOL {
    // SAFETY: found — указатель на bool из wait_for_windows.
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        // Служебные окна тоже бывают «видимыми», но заголовка у них нет.
        let titled = GetWindowLongW(window, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        if process == GetCurrentProcessId() && titled && IsWindowVisible(window).as_bool() {
            *(found.0 as *mut bool) = true;
            return false.into();
        }
    }
    true.into()
}

thread_local! {
    /// Меню, которое сейчас на экране: свои строки оно рисует само.
    static OPEN: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

fn work(requests: &Receiver<Request>, hidden: &AtomicIsize, answer: impl Fn(Answer)) {
    // SAFETY: поток живёт до конца программы, окно и OLE принадлежат ему.
    unsafe {
        let _ = OleInitialize(None);
        version::allow_dark_menus();
        let class = w!("filer menu");
        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let window =
            CreateWindowExW(WS_EX_TOOLWINDOW, class, None, WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None);
        let Ok(window) = window else {
            return answer(Answer::Failed(tr("Меню Windows не открылось", "The Windows menu did not open").into()));
        };
        hidden.store(window.0 as isize, Ordering::SeqCst);
        loop {
            for request in requests.try_iter() {
                USED.store(true, Ordering::Relaxed);
                let target = request.target.clone();
                match serve(window, request) {
                    Ok(None) => {}
                    Ok(Some(ours)) => answer(Answer::Ours(ours, target)),
                    Err(error) if is_refusal(error.code()) => {}
                    Err(error) => {
                        let text = error.message();
                        let known = text == APART.get();
                        let text = if known { text } else { say!("Windows не выполнила команду: {}", "Windows did not carry out the command: {}", text.trim()) };
                        answer(Answer::Failed(text));
                    }
                }
            }
            let mut message = MSG::default();
            if !GetMessageW(&mut message, None, 0, 0).as_bool() {
                return;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Пользователь сам передумал.
fn is_refusal(code: HRESULT) -> bool {
    [0x8007_04C7_u32, 0x8000_4004, 0x8027_0000].contains(&(code.0 as u32))
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(message, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR)
        && let Some(menu) = OPEN.with_borrow(Clone::clone)
    {
        let mut result = LRESULT(0);
        // SAFETY: сообщение передаётся меню в том же виде, в каком пришло от Windows.
        unsafe {
            if let Ok(menu) = menu.cast::<IContextMenu3>() {
                if menu.HandleMenuMsg2(message, w, l, Some(&mut result)).is_ok() {
                    return result;
                }
            } else if let Ok(menu) = menu.cast::<IContextMenu2>()
                && message != WM_MENUCHAR
                && menu.HandleMenuMsg(message, w, l).is_ok()
            {
                return LRESULT((message != WM_INITMENUPOPUP).into());
            }
        }
    }
    // SAFETY: обычная обработка сообщения.
    unsafe { DefWindowProcW(window, message, w, l) }
}

struct Popup(HMENU);

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: меню создано нами и удаляется один раз.
        unsafe { _ = DestroyMenu(self.0) };
    }
}

const APART: Text = Text(
    "Выделенное лежит в разных папках, для него у Windows нет общего меню",
    "The selected items are in different folders, Windows has no common menu for them",
);
/// Номер первой строки; ноль означает, что ничего не выбрано.
const FIRST: u32 = 1;

/// # Safety
/// OLE должен быть открыт, `hidden` — окно этого потока.
unsafe fn serve(hidden: HWND, request: Request) -> Result<Option<Ours>> {
    let Request { window, target, what } = request;
    let main = HWND(window as _);
    // SAFETY: условия функции; меню и строки живут до конца вызовов.
    unsafe {
        if let Target::Files(files) = &target
            && files.iter().any(|file| file.parent() != files[0].parent())
        {
            // Общего меню у файлов из разных папок нет, а общие свойства есть.
            if what != What::Properties {
                return Err(Error::new(E_INVALIDARG, APART.get()));
            }
            return SHMultiFileProperties(&items(files)?.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)?, 0).map(|()| None);
        }
        let menu = menu_of(main, &target)?;
        let more = matches!(what, What::Show { more: true, .. });
        let popup = fill(&menu, &target, more)?;
        let What::Show { at, .. } = what else {
            invoke(&menu, main, &target, Verb::Name("properties"), None)?;
            return Ok(None);
        };
        let mut at = POINT { x: at.0, y: at.1 };
        let _ = ClientToScreen(main, &mut at);
        // Без этого меню не закрылось бы от щелчка мимо него.
        let _ = SetForegroundWindow(hidden);
        OPEN.set(Some(menu.clone()));
        let chosen = TrackPopupMenuEx(popup.0, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, hidden, None).0;
        OPEN.set(None);
        if GetForegroundWindow() == hidden {
            let _ = SetForegroundWindow(main);
        }
        let Some(id) = (chosen as u32).checked_sub(FIRST) else { return Ok(None) };
        if let Some(ours) = verb(&menu, id).and_then(|verb| ours(&verb, &target)) {
            return Ok(Some(ours));
        }
        invoke(&menu, main, &target, Verb::Id(id), Some(at))?;
        Ok(None)
    }
}

fn ours(verb: &str, target: &Target) -> Option<Ours> {
    Some(match (verb.to_ascii_lowercase().as_str(), target) {
        ("open", Target::Files(files)) if files.len() == 1 && files[0].is_dir() => Ours::Open,
        ("cut", Target::Files(_)) => Ours::Cut,
        ("copy", Target::Files(_)) => Ours::Copy,
        ("delete", Target::Files(_)) => Ours::Recycle,
        ("paste", _) => Ours::Paste,
        _ => return None,
    })
}

unsafe fn menu_of(window: HWND, target: &Target) -> Result<IContextMenu> {
    // SAFETY: OLE открыт вызывающим.
    unsafe {
        match target {
            Target::Files(files) => items(files)?.BindToHandler(None, &BHID_SFUIObject),
            Target::Inside(folder) => {
                let item = items(std::slice::from_ref(folder))?.GetItemAt(0)?;
                let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject)?;
                folder.CreateViewObject(window)
            }
        }
    }
}

pub fn items(paths: &[PathBuf]) -> Result<IShellItemArray> {
    // SAFETY: списки созданы здесь и освобождаются один раз, пустые отброшены.
    unsafe {
        let lists: Vec<*const ITEMIDLIST> = paths
            .iter()
            .map(|path| ILCreateFromPathW(&HSTRING::from(path.as_os_str())).cast_const())
            .filter(|list| !list.is_null())
            .collect();
        let items = SHCreateShellItemArrayFromIDLists(&lists);
        lists.iter().for_each(|&list| ILFree(Some(list)));
        items
    }
}

unsafe fn fill(menu: &IContextMenu, target: &Target, more: bool) -> Result<Popup> {
    let kind = if matches!(target, Target::Files(_)) { CMF_ITEMMENU } else { CMF_NORMAL };
    let flags = kind | if more { CMF_EXTENDEDVERBS } else { 0 };
    // SAFETY: меню создано здесь же.
    unsafe {
        let popup = Popup(CreatePopupMenu()?);
        menu.QueryContextMenu(popup.0, 0, FIRST, 0x7FFF, flags).ok()?;
        Ok(popup)
    }
}

/// Внутреннее имя команды; его дают не все.
unsafe fn verb(menu: &IContextMenu, id: u32) -> Option<String> {
    let mut name = [0u16; 128];
    // SAFETY: место под имя своё, его размер указан в символах.
    unsafe {
        let place = PSTR(name.as_mut_ptr().cast());
        menu.GetCommandString(id as usize, GCS_VERBW, None, place, name.len() as u32 - 1).ok()?;
    }
    let end = name.iter().position(|&c| c == 0)?;
    (end > 0).then(|| String::from_utf16_lossy(&name[..end]))
}

enum Verb {
    Id(u32),
    Name(&'static str),
}

unsafe fn invoke(menu: &IContextMenu, window: HWND, target: &Target, verb: Verb, at: Option<POINT>) -> Result<()> {
    let folder = match target {
        Target::Files(files) => files.first().and_then(|file| file.parent()).unwrap_or(Path::new("")),
        Target::Inside(folder) => folder,
    };
    let folder = HSTRING::from(folder.as_os_str());
    let (narrow, wide) = match &verb {
        Verb::Id(_) => (String::new(), HSTRING::new()),
        Verb::Name(name) => (format!("{name}\0"), HSTRING::from(*name)),
    };
    let (narrow, wide) = match verb {
        // Номер команды передаётся на месте указателя.
        Verb::Id(id) => (PCSTR(id as usize as *const u8), PCWSTR(id as usize as *const u16)),
        Verb::Name(_) => (PCSTR(narrow.as_ptr()), PCWSTR(wide.as_ptr())),
    };
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: SEE_MASK_UNICODE | if at.is_some() { CMIC_MASK_PTINVOKE } else { 0 },
        hwnd: window,
        lpVerb: narrow,
        lpVerbW: wide,
        lpDirectoryW: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: at.unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: строки живут до конца вызова, размер структуры указан.
    unsafe { menu.InvokeCommand((&raw const info).cast()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID, GetMenuStringW, MF_BYPOSITION};

    /// Строки меню и их внутренние имена. Само меню на экран не выводится.
    unsafe fn lines(target: &Target) -> Vec<(String, String)> {
        // SAFETY: OLE открыт в тесте.
        unsafe {
            let menu = menu_of(HWND::default(), target).unwrap();
            let popup = fill(&menu, target, false).unwrap();
            (0..GetMenuItemCount(Some(popup.0)))
                .map(|row| {
                    let mut text = [0u16; 200];
                    let length = GetMenuStringW(popup.0, row as u32, Some(&mut text), MF_BYPOSITION);
                    let id = GetMenuItemID(popup.0, row);
                    let name = (id != 0 && id != u32::MAX).then(|| verb(&menu, id - FIRST)).flatten();
                    (String::from_utf16_lossy(&text[..length as usize]), name.unwrap_or_default())
                })
                .collect()
        }
    }

    #[test]
    fn windows_gives_its_menu() {
        let folder = Folder::new("menu-shell");
        folder.file("кот.txt", 3);
        folder.file("архив.zip", 3);
        std::fs::create_dir(folder.0.join("Лето")).unwrap();
        folder.file("Лето/море.txt", 3);
        let path = |name: &str| folder.0.join(name);
        // SAFETY: OLE открыт на время теста, меню никому не показывается.
        unsafe {
            OleInitialize(None).unwrap();
            for files in [
                vec![path("кот.txt")],
                vec![path("Лето")],
                vec![path("кот.txt"), path("архив.zip")],
                vec!["C:\\".into()],
            ] {
                let target = Target::Files(files);
                let lines = lines(&target);
                eprintln!("{target:?}\n  {lines:?}");
                let has = |name: &str| lines.iter().any(|(_, verb)| verb == name);
                assert!(has("properties") && has("copy"), "{lines:?}");
            }
            let inside = lines(&Target::Inside(folder.0.clone()));
            eprintln!("{inside:?}");
            assert!(inside.iter().any(|(_, verb)| verb == "properties"), "{inside:?}");

            // Найденное на диске бывает из разных папок.
            let apart = Target::Files(vec![path("кот.txt"), path("Лето").join("море.txt")]);
            let show = What::Show { at: (0, 0), more: false };
            let error = serve(HWND::default(), Request { window: 0, target: apart, what: show }).unwrap_err();
            assert_eq!(error.message(), APART.get());

            // Команда выполняется: ярлык рядом с файлом появляется без вопросов.
            let target = Target::Files(vec![path("кот.txt")]);
            let menu = menu_of(HWND::default(), &target).unwrap();
            let _popup = fill(&menu, &target, false).unwrap();
            invoke(&menu, HWND::default(), &target, Verb::Name("link"), None).unwrap();
        }
        let links = std::fs::read_dir(&folder.0).unwrap().filter(|e| {
            e.as_ref().unwrap().path().extension().is_some_and(|e| e == "lnk")
        });
        assert_eq!(links.count(), 1);
    }

    #[test]
    fn keeps_undoable_commands_for_itself() {
        let folder = Folder::new("menu-ours");
        folder.file("кот.txt", 3);
        let (dir, file) = (Target::Files(vec![folder.0.clone()]), Target::Files(vec![folder.0.join("кот.txt")]));
        assert_eq!(ours("open", &dir), Some(Ours::Open));
        assert_eq!(ours("open", &file), None);
        assert_eq!(ours("Delete", &file), Some(Ours::Recycle));
        assert_eq!(ours("paste", &Target::Inside(folder.0.clone())), Some(Ours::Paste));
        assert_eq!(ours("properties", &file), None);
    }
}
