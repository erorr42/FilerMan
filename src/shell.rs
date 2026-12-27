//! Проводник и буфер обмена Windows.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, GetLastError};
use windows_sys::Win32::UI::Shell::{
    DragQueryFileW, HDROP,
    ILCreateFromPathW, ILFree, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::lang::{say, tr};

const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
/// Что сделать при вставке: так Проводник отличает «Вырезать» от «Копировать».
const EFFECT: &str = "Preferred DropEffect";
const COPY: u32 = 1;
const MOVE: u32 = 2;
const LINK: u32 = 4;

/// Открывает папку в Проводнике и выделяет в ней файл. Может занять время, поэтому не для потока окна.
pub fn show_in_folder(path: &Path) -> Result<(), String> {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: путь завершён нулём; список освобождается один раз, COM закрывается, только если открыт.
    let code = unsafe {
        let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let item = ILCreateFromPathW(path.as_ptr());
        let code = (!item.is_null()).then(|| {
            let code = SHOpenFolderAndSelectItems(item, 0, null(), 0);
            ILFree(item);
            code
        });
        if com >= 0 {
            CoUninitialize();
        }
        code
    };
    match code {
        Some(code) if code >= 0 => Ok(()),
        Some(code) => Err(say!("Проводник не открыл папку (0x{code:08X})", "Explorer did not open the folder (0x{code:08X})")),
        None => Err(tr("Файл не найден", "File not found").into()),
    }
}

#[cfg_attr(test, allow(dead_code))]
/// Открывает файл так же, как двойной щелчок в Проводнике. Может занять время, поэтому
/// не для потока окна.
pub fn open(window: isize, path: &Path) -> Result<(), String> {
    // Программы ищут свои файлы рядом с собой.
    execute(window, path, path.parent().unwrap_or(path), "")
}

/// Открывает страницу в браузере. Тоже не для потока окна.
pub fn browse(window: isize, address: &str) -> Result<(), String> {
    execute(window, Path::new(address), Path::new(""), "")
}

/// Открывает терминал в этой папке: Windows Terminal, а если его нет — PowerShell.
#[cfg_attr(test, allow(dead_code))]
pub fn terminal(window: isize, folder: &Path) -> Result<(), String> {
    // Пути полные: иначе Windows запустила бы файл с таким же именем из самой этой папки.
    let place = |name: &str| std::env::var_os(name).map(PathBuf::from).unwrap_or_default();
    let new = place("LOCALAPPDATA").join("Microsoft\\WindowsApps\\wt.exe");
    // Это не обычный файл, а псевдоним приложения из Store: `exists` о нём сказал бы «нет».
    if new.symlink_metadata().is_ok() {
        return execute(window, &new, folder, "-d .");
    }
    execute(window, &place("SystemRoot").join("System32\\WindowsPowerShell\\v1.0\\powershell.exe"), folder, "")
}

fn execute(window: isize, file: &Path, folder: &Path, parameters: &str) -> Result<(), String> {
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (file, folder, parameters) = (wide(file), wide(folder), wide(Path::new(parameters)));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd: window as HWND,
        lpFile: file.as_ptr(),
        lpParameters: if parameters.len() > 1 { parameters.as_ptr() } else { null() },
        lpDirectory: if folder.len() > 1 { folder.as_ptr() } else { null() },
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: строки живы до конца вызова, COM закрывается, только если открыт.
    let error = unsafe {
        let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let error = (ShellExecuteExW(&mut info) == 0).then(|| GetLastError());
        if com >= 0 {
            CoUninitialize();
        }
        error
    };
    match error {
        None | Some(ERROR_CANCELLED) => Ok(()),
        Some(code) => Err(std::io::Error::from_raw_os_error(code as i32).to_string()),
    }
}

struct Clipboard;

impl Clipboard {
    fn open(hwnd: isize) -> Option<Self> {
        // SAFETY: закроет Drop. Буфер на мгновение может занять другая программа.
        (0..5).find_map(|attempt| {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            (unsafe { OpenClipboard(hwnd as HWND) } != 0).then_some(Self)
        })
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: буфер открыт этим же потоком.
        unsafe { CloseClipboard() };
    }
}

pub fn clipboard_text(hwnd: isize) -> Option<String> {
    let _open = Clipboard::open(hwnd)?;
    // SAFETY: память принадлежит буферу и не меняется, пока он открыт; читаем не дальше её размера.
    unsafe {
        let memory = GetClipboardData(CF_UNICODETEXT);
        if memory.is_null() {
            return None;
        }
        let at = GlobalLock(memory).cast::<u16>();
        if at.is_null() {
            return None;
        }
        let text = std::slice::from_raw_parts(at, GlobalSize(memory) / 2);
        let text = String::from_utf16_lossy(text.split(|&c| c == 0).next().unwrap_or_default());
        GlobalUnlock(memory);
        Some(text)
    }
}

pub fn set_clipboard_text(hwnd: isize, text: &str) {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let Some(_open) = Clipboard::open(hwnd) else { return };
    // SAFETY: выделено ровно под текст; после SetClipboardData памятью владеет Windows.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&text[..]));
        let at = if memory.is_null() { null_mut() } else { GlobalLock(memory).cast::<u16>() };
        if !at.is_null() {
            at.copy_from_nonoverlapping(text.as_ptr(), text.len());
            GlobalUnlock(memory);
            EmptyClipboard();
            SetClipboardData(CF_UNICODETEXT, memory);
        }
    }
}

/// Кладёт файлы в буфер так, что их можно вставить и в Проводнике.
#[cfg_attr(test, allow(dead_code))]
pub fn set_clipboard_files(hwnd: isize, paths: &[PathBuf], cut: bool) -> bool {
    let effect = if cut { MOVE } else { COPY | LINK };
    let Some(_open) = Clipboard::open(hwnd) else { return false };
    // SAFETY: буфер открыт; после удачного SetClipboardData памятью владеет Windows.
    unsafe {
        let format = effect_format();
        EmptyClipboard();
        let files = to_global(&drop_list(paths));
        !files.is_null()
            && !SetClipboardData(CF_HDROP, files).is_null()
            && !SetClipboardData(format, to_global(&effect.to_le_bytes())).is_null()
    }
}

/// Файлы из буфера и признак «вырезано».
#[cfg_attr(test, allow(dead_code))]
pub fn clipboard_files(hwnd: isize) -> Option<(Vec<PathBuf>, bool)> {
    let _open = Clipboard::open(hwnd)?;
    // SAFETY: память принадлежит буферу и не меняется, пока он открыт.
    unsafe {
        let files = GetClipboardData(CF_HDROP);
        if files.is_null() {
            return None;
        }
        let paths = read_drop(files.cast());
        let memory = GetClipboardData(effect_format());
        let mut cut = false;
        if !memory.is_null() && GlobalSize(memory) >= 4 {
            let at = GlobalLock(memory).cast::<u32>();
            if !at.is_null() {
                let effect = at.read_unaligned();
                cut = effect & MOVE != 0 && effect & COPY == 0;
                GlobalUnlock(memory);
            }
        }
        (!paths.is_empty()).then_some((paths, cut))
    }
}

/// Вырезанное вставляется один раз.
#[cfg_attr(test, allow(dead_code))]
pub fn clear_clipboard(hwnd: isize) {
    if let Some(_open) = Clipboard::open(hwnd) {
        // SAFETY: буфер открыт.
        unsafe { EmptyClipboard() };
    }
}

fn effect_format() -> u32 {
    let name: Vec<u16> = EFFECT.encode_utf16().chain([0]).collect();
    // SAFETY: имя завершено нулём.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

/// Список в виде DROPFILES: заголовок, пути через ноль, в конце ещё один ноль.
fn drop_list(paths: &[PathBuf]) -> Vec<u8> {
    let mut data = Vec::new();
    for field in [20u32, 0, 0, 0, 1] {
        data.extend(field.to_le_bytes());
    }
    for path in paths {
        data.extend(path.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
    }
    data.extend([0, 0]);
    data
}

/// # Safety
/// `files` должен указывать на список DROPFILES в общей памяти.
pub unsafe fn read_drop(files: HDROP) -> Vec<PathBuf> {
    // SAFETY: длина буфера берётся у самой функции, плюс место под ноль.
    unsafe {
        let count = DragQueryFileW(files, u32::MAX, null_mut(), 0);
        (0..count)
            .map(|i| {
                let mut path = vec![0u16; DragQueryFileW(files, i, null_mut(), 0) as usize + 1];
                let length = DragQueryFileW(files, i, path.as_mut_ptr(), path.len() as u32);
                OsString::from_wide(&path[..length as usize]).into()
            })
            .collect()
    }
}

fn to_global(data: &[u8]) -> *mut core::ffi::c_void {
    // SAFETY: выделено ровно под данные.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len());
        let at = if memory.is_null() { null_mut() } else { GlobalLock(memory).cast::<u8>() };
        if at.is_null() {
            return null_mut();
        }
        at.copy_from_nonoverlapping(data.as_ptr(), data.len());
        GlobalUnlock(memory);
        memory
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::GlobalFree;

    /// Разбирает список сама Windows; буфер обмена пользователя не трогаем.
    #[test]
    fn windows_understands_file_list() {
        let paths = ["C:\\кот.jpg".into(), "D:\\папка с пробелом\\日本.txt".into()];
        let memory = to_global(&drop_list(&paths));
        // SAFETY: память выделена выше и освобождается один раз.
        unsafe {
            assert_eq!(read_drop(memory.cast()), paths);
            GlobalFree(memory);
        }
    }
}
