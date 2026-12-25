//! Перетаскивание файлов мышью: между панелями, в другие программы и из них.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, POINTL, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONUP};
use windows_core::{HSTRING, Ref, Result, implement};

use crate::shell;

const CF_HDROP: u16 = 15;

/// Файлы, которые сейчас держат над окном.
#[derive(Clone)]
pub struct Over {
    pub paths: Arc<[PathBuf]>,
    /// Место в окне, в точках экрана.
    pub at: (i32, i32),
    pub ctrl: bool,
    pub shift: bool,
    /// Что разрешает программа, из которой тянут.
    pub can_copy: bool,
    pub can_move: bool,
    /// Кнопку отпустили.
    pub dropped: bool,
}

impl Over {
    /// Переместить или скопировать в папку `to`; `None`, если так нельзя.
    /// Как в Проводнике: на том же диске — переместить, на другой — скопировать.
    pub fn cut(&self, to: &Path) -> Option<bool> {
        let root = |path: &Path| path.ancestors().last().map(|root| root.as_os_str().to_ascii_lowercase());
        let near = self.paths.iter().all(|path| root(path) == root(to));
        let cut = match (self.ctrl, self.shift) {
            (true, _) => false,
            (_, true) => true,
            _ => near,
        };
        let cut = if cut { self.can_move } else { !self.can_copy };
        // Папку нельзя положить в неё саму, а перемещать туда, где файл и лежит, незачем.
        let inside = self.paths.iter().any(|path| to.starts_with(path));
        let useless = cut && self.paths.iter().all(|path| path.parent() == Some(to));
        let allowed = self.can_copy || self.can_move;
        (allowed && !inside && !useless && !self.paths.is_empty()).then_some(cut)
    }
}

thread_local! {
    static OVER: RefCell<Option<Over>> = const { RefCell::new(None) };
    /// Что программа ответила в последнем кадре: `Some(true)` — переместит.
    static ANSWER: Cell<Option<bool>> = const { Cell::new(None) };
    /// Файлы, которые потянули из окна.
    static OUT: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// Что сейчас держат над окном. Отпущенное отдаётся один раз.
pub fn over() -> Option<Over> {
    OVER.with_borrow_mut(|over| match over {
        Some(files) if files.dropped => over.take(),
        _ => over.clone(),
    })
}

pub fn answer(cut: Option<bool>) {
    ANSWER.set(cut);
}

/// Потянуть эти файлы. Начнётся после кадра.
pub fn begin(paths: Vec<PathBuf>) {
    OUT.set(paths);
}

pub fn take_out() -> Vec<PathBuf> {
    OUT.take()
}

#[cfg(test)]
pub fn pretend(over: Option<Over>) {
    OVER.set(over);
}

/// Начинает перетаскивание. Windows ведёт его до самого конца, не возвращая управление,
/// поэтому для него свой поток, а окно продолжает рисоваться.
pub fn launch(hwnd: isize, paths: Vec<PathBuf>) {
    // SAFETY: окно принадлежит этому потоку. Настоящее отпускание кнопки получит уже Windows,
    // поэтому окну сообщаем о нём сами, иначе мышь осталась бы «зажатой».
    let main = unsafe {
        SendMessageW(HWND(hwnd as _), WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(0)));
        GetCurrentThreadId()
    };
    std::thread::spawn(move || {
        // SAFETY: OLE закрывается, только если открыт; поток на время делит с окном
        // состояние мыши и клавиш, без этого Windows не увидит зажатую кнопку.
        unsafe {
            if OleInitialize(None).is_err() {
                return;
            }
            let own = GetCurrentThreadId();
            let joined = AttachThreadInput(own, main, true).as_bool();
            if let Ok(data) = data_object(&paths) {
                // Ответ не нужен: перемещает и удаляет исходные файлы сам получатель, не мы.
                let _ = SHDoDragDrop(None, &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK);
            }
            if joined {
                let _ = AttachThreadInput(own, main, false);
            }
            OleUninitialize();
        }
    });
}

/// Файлы в том виде, в каком их отдаёт сам Проводник: его понимают все программы.
fn data_object(paths: &[PathBuf]) -> Result<IDataObject> {
    // SAFETY: списки созданы здесь и освобождаются один раз, пустые отброшены.
    unsafe {
        let lists: Vec<*const ITEMIDLIST> = paths
            .iter()
            .map(|path| ILCreateFromPathW(&HSTRING::from(path.as_os_str())).cast_const())
            .filter(|list| !list.is_null())
            .collect();
        let items = SHCreateShellItemArrayFromIDLists(&lists);
        lists.iter().for_each(|&list| ILFree(Some(list)));
        items?.BindToHandler(None, &BHID_DataObject)
    }
}

fn files_of(data: Option<&IDataObject>) -> Vec<PathBuf> {
    let Some(data) = data else { return Vec::new() };
    let format = FORMATETC {
        cfFormat: CF_HDROP,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: просим список файлов в общей памяти и освобождаем её после чтения.
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else { return Vec::new() };
        let paths = shell::read_drop(medium.u.hGlobal.0.cast());
        ReleaseStgMedium(&mut medium);
        paths
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: isize,
    ctx: egui::Context,
}

/// Окно начинает принимать файлы.
pub fn register(hwnd: isize, ctx: &egui::Context) {
    let target: IDropTarget = Target { hwnd, ctx: ctx.clone() }.into();
    // SAFETY: поток окна, OLE остаётся открытым до конца программы.
    // Без приёма файлов программа работает дальше, поэтому ошибка не важна.
    unsafe {
        let _ = OleInitialize(None);
        let _ = RegisterDragDrop(HWND(hwnd as _), &target);
    }
}

pub fn unregister(hwnd: isize) {
    // SAFETY: окно ещё существует.
    unsafe { _ = RevokeDragDrop(HWND(hwnd as _)) };
}

impl Target {
    fn place(&self, at: &POINTL) -> (i32, i32) {
        let mut at = POINT { x: at.x, y: at.y };
        // SAFETY: точка своя, окно действительное.
        unsafe { _ = ScreenToClient(HWND(self.hwnd as _), &mut at) };
        (at.x, at.y)
    }

    /// # Safety
    /// `effect` — указатель, полученный от Windows; на входе в нём разрешённые действия.
    unsafe fn follow(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT, dropped: bool) {
        OVER.with_borrow_mut(|over| {
            if let Some(over) = over {
                over.at = self.place(at);
                over.ctrl = keys.contains(MK_CONTROL);
                over.shift = keys.contains(MK_SHIFT);
                over.dropped = dropped;
            }
        });
        self.ctx.request_repaint();
        let reply = match ANSWER.get() {
            // Исходные файлы переносим мы сами. Если назвать это перемещением, программа,
            // из которой тянули, может попытаться удалить их ещё раз.
            Some(true) if dropped => DROPEFFECT_NONE,
            Some(true) => DROPEFFECT_MOVE,
            Some(false) => DROPEFFECT_COPY,
            None => DROPEFFECT_NONE,
        };
        // SAFETY: условие функции.
        unsafe { *effect = reply };
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: указатель от Windows.
        let allowed = unsafe { *effect };
        let paths = files_of(data.as_ref());
        ANSWER.set(None);
        OVER.set((!paths.is_empty()).then(|| Over {
            paths: paths.into(),
            at: (0, 0),
            ctrl: false,
            shift: false,
            can_copy: allowed.contains(DROPEFFECT_COPY),
            can_move: allowed.contains(DROPEFFECT_MOVE),
            dropped: false,
        }));
        // SAFETY: указатель от Windows.
        unsafe { self.follow(keys, at, effect, false) };
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: указатель от Windows.
        unsafe { self.follow(keys, at, effect, false) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        OVER.set(None);
        self.ctx.request_repaint();
        Ok(())
    }

    fn Drop(
        &self,
        _: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: указатель от Windows.
        unsafe { self.follow(keys, at, effect, true) };
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;
    use windows::Win32::UI::Shell::BHID_SFUIObject;

    pub fn held(paths: &[PathBuf], at: egui::Pos2) -> Over {
        let at = (at.x as i32, at.y as i32);
        let paths = paths.into();
        Over { paths, at, ctrl: false, shift: false, can_copy: true, can_move: true, dropped: false }
    }

    #[test]
    fn chooses_between_move_and_copy() {
        let over = held(&["C:\\А\\кот.jpg".into(), "c:\\А\\Лето".into()], egui::Pos2::ZERO);
        let to = |path: &str, over: &Over| over.cut(Path::new(path));
        assert_eq!(to("C:\\Б", &over), Some(true));
        assert_eq!(to("D:\\Б", &over), Some(false));
        assert_eq!(to("C:\\А", &over), None, "файлы уже здесь");
        assert_eq!(to("c:\\А\\Лето\\Море", &over), None, "папка внутрь себя");
        assert_eq!(to("C:\\А", &Over { ctrl: true, ..over.clone() }), Some(false));
        assert_eq!(to("D:\\Б", &Over { shift: true, ..over.clone() }), Some(true));
        assert_eq!(to("C:\\Б", &Over { can_move: false, ..over.clone() }), Some(false));
        assert_eq!(to("C:\\Б", &Over { can_move: false, can_copy: false, ..over }), None);
    }

    /// Настоящий набор файлов Windows проходит через наш приёмник.
    #[test]
    fn understands_what_windows_gives() {
        let folder = Folder::new("drag");
        folder.file("кот.jpg", 1);
        std::fs::create_dir(folder.0.join("Лето")).unwrap();
        folder.file("Лето/море.jpg", 1);
        let paths = [folder.0.join("кот.jpg"), folder.0.join("Лето").join("море.jpg")];
        // SAFETY: OLE открыт на время теста, окна нет, указатели ведут на свои переменные.
        unsafe {
            OleInitialize(None).unwrap();
            let data = data_object(&paths).unwrap();
            let target: IDropTarget = Target { hwnd: 0, ctx: egui::Context::default() }.into();
            let point = POINTL::default();
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(&data, MK_CONTROL, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE, "пока окно не ответило, бросать некуда");
            let held = over().unwrap();
            assert_eq!(held.paths[..], paths);
            assert!(held.ctrl && held.can_copy && !held.can_move);
            answer(Some(true));
            effect = DROPEFFECT_MOVE;
            target.DragOver(MODIFIERKEYS_FLAGS(0), point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_MOVE);
            target.Drop(&data, MODIFIERKEYS_FLAGS(0), point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE, "удалять исходные файлы никому не нужно");
            assert!(over().unwrap().dropped && over().is_none(), "бросок отдаётся один раз");
            drop((target, data));

            // И наоборот: наш набор принимает папка так, как это делает Проводник.
            let to = folder.0.join("в Проводнике");
            std::fs::create_dir(&to).unwrap();
            let list = ILCreateFromPathW(&HSTRING::from(to.as_os_str()));
            let place = SHCreateShellItemArrayFromIDLists(&[list.cast_const()]).unwrap().GetItemAt(0).unwrap();
            ILFree(Some(list));
            let explorer: IDropTarget = place.BindToHandler(None, &BHID_SFUIObject).unwrap();
            let data = data_object(&paths).unwrap();
            let (left, mut effect) = (MODIFIERKEYS_FLAGS(1), DROPEFFECT_COPY);
            explorer.DragEnter(&data, left | MK_CONTROL, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            explorer.Drop(&data, MK_CONTROL, point, &mut effect).unwrap();
            for _ in 0..500 {
                if to.join("кот.jpg").exists() && to.join("море.jpg").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(to.join("кот.jpg").exists() && to.join("море.jpg").exists());
            assert!(paths.iter().all(|path| path.exists()));
            drop((explorer, data));
            OleUninitialize();
        }
    }
}
