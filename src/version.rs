//! Отличия версий Windows 10 и 11.

use std::cell::Cell;
use std::sync::OnceLock;

use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetDC, GetDeviceCaps, LOGPIXELSX, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, ReleaseDC, ScreenToClient,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::DefSubclassProc;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, HTMAXBUTTON, SYSTEM_METRICS_INDEX, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
    WM_NCMOUSEMOVE,
};

/// Номер сборки Windows; у первой Windows 10 это 10240, у первой Windows 11 — 22000.
fn build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        // На своём компьютере так можно посмотреть, как окно поведёт себя в Windows 11.
        #[cfg(debug_assertions)]
        if let Some(build) = std::env::var("FILER_WINDOWS_BUILD").ok().and_then(|text| text.parse().ok()) {
            return build;
        }
        let size = size_of::<OSVERSIONINFOW>() as u32;
        let mut version = OSVERSIONINFOW { dwOSVersionInfoSize: size, ..Default::default() };
        // SAFETY: размер структуры указан, функция только заполняет её.
        unsafe { RtlGetVersion(&mut version) };
        version.dwBuildNumber
    })
}

pub fn is_11() -> bool {
    build() >= 22000
}

/// Меню Windows в тёмной теме тоже тёмное. Имени у этих функций нет, только номера;
/// где их нет, меню останется светлым.
#[cfg_attr(test, allow(dead_code))]
pub fn allow_dark_menus() {
    if build() < 17763 {
        return;
    }
    let uxtheme: Vec<u16> = "uxtheme.dll\0".encode_utf16().collect();
    // SAFETY: номера и виды функций не меняются с версии 1809; единица значит «как в системе».
    unsafe {
        let uxtheme = LoadLibraryExW(uxtheme.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if uxtheme.is_null() {
            return;
        }
        let find = |number: usize| GetProcAddress(uxtheme, number as *const u8);
        if let (Some(allow), Some(refresh)) = (find(135), find(136)) {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(i32) -> i32>(allow)(1);
            std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn()>(refresh)();
        }
    }
}

type DpiForWindow = unsafe extern "system" fn(HWND) -> u32;
type MetricForDpi = unsafe extern "system" fn(SYSTEM_METRICS_INDEX, u32) -> i32;

/// Эти функции появились в версии 1607. Если просить их обычным способом, на более ранних
/// Windows 10 программа не запустится совсем.
fn modern() -> Option<(DpiForWindow, MetricForDpi)> {
    static FOUND: OnceLock<Option<(DpiForWindow, MetricForDpi)>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let user32: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        // SAFETY: имена завершены нулём, а виды функций взяты из описания Windows.
        unsafe {
            let user32 = GetModuleHandleW(user32.as_ptr());
            let dpi = GetProcAddress(user32, c"GetDpiForWindow".as_ptr().cast())?;
            let metric = GetProcAddress(user32, c"GetSystemMetricsForDpi".as_ptr().cast())?;
            Some((
                std::mem::transmute::<unsafe extern "system" fn() -> isize, DpiForWindow>(dpi),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, MetricForDpi>(metric),
            ))
        }
    })
}

/// Масштаб экрана под окном: 96 — это 100 %.
pub fn dpi(hwnd: HWND) -> u32 {
    match modern() {
        // SAFETY: функция только читает.
        Some((dpi, _)) => unsafe { dpi(hwnd) },
        None => old_dpi(hwnd),
    }
}

/// Размер части окна при этом масштабе.
pub fn metric(what: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    match modern() {
        // SAFETY: функция только читает.
        Some((_, metric)) => unsafe { metric(what, dpi) },
        None => old_metric(what, dpi),
    }
}

fn old_dpi(hwnd: HWND) -> u32 {
    let (mut x, mut y) = (96, 96);
    // SAFETY: ответ пишется в свои переменные; при ошибке остаётся обычный масштаб.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x
}

fn old_metric(what: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    // SAFETY: функции только читают, контекст экрана сразу возвращается.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        // Windows отвечает для масштаба главного экрана, пересчитываем в нужный.
        let main = GetDeviceCaps(screen, LOGPIXELSX as i32).max(1);
        ReleaseDC(std::ptr::null_mut(), screen);
        (GetSystemMetrics(what) as f32 * dpi as f32 / main as f32).round() as i32
    }
}

thread_local! {
    /// Где в окне нарисована кнопка «Развернуть», в точках экрана.
    static BUTTON: Cell<egui::Rect> = const { Cell::new(egui::Rect::NOTHING) };
}

pub fn set_maximize_button(rect: egui::Rect) {
    BUTTON.set(rect);
}

fn to_client(hwnd: HWND, mut at: POINT) -> POINT {
    // SAFETY: точка своя, окно действительное.
    unsafe { ScreenToClient(hwnd, &mut at) };
    at
}

fn is_inside(at: POINT) -> bool {
    BUTTON.get().contains(egui::Pos2::new(at.x as f32, at.y as f32))
}

fn from_message(l: LPARAM) -> POINT {
    POINT { x: i32::from(l as i16), y: i32::from((l >> 16) as i16) }
}

/// `l` — точка из WM_NCHITTEST.
pub fn over_button(hwnd: HWND, l: LPARAM) -> bool {
    is_inside(to_client(hwnd, from_message(l)))
}

/// В Windows 11 над кнопкой «Развернуть» появляется выбор раскладки, но только если окно
/// называет это место настоящей кнопкой. Мышь над ней перестаёт быть мышью над содержимым,
/// поэтому её движения и нажатия передаются программе вручную.
///
/// # Safety
/// Вызывается только из обработчика этого окна с его же параметрами.
pub unsafe fn maximize_button(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    // SAFETY: окно и сообщения настоящие, координаты пересчитаны в координаты окна.
    unsafe {
        if msg == WM_MOUSELEAVE {
            // Windows считает, что мышь ушла из окна, а она всего лишь над кнопкой.
            let mut at = POINT::default();
            GetCursorPos(&mut at);
            return is_inside(to_client(hwnd, at)).then_some(0);
        }
        if msg == WM_NCMOUSELEAVE {
            DefSubclassProc(hwnd, WM_MOUSELEAVE, 0, 0);
            return None;
        }
        if w != HTMAXBUTTON as WPARAM {
            return None;
        }
        let inner = match msg {
            WM_NCMOUSEMOVE => WM_MOUSEMOVE,
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => WM_LBUTTONDOWN,
            WM_NCLBUTTONUP => WM_LBUTTONUP,
            _ => return None,
        };
        let at = to_client(hwnd, from_message(l));
        let at = (at.x as u16 as u32 | (at.y as u16 as u32) << 16) as LPARAM;
        // Нажатие приходит без положения мыши, поэтому сначала сообщаем, где она.
        DefSubclassProc(hwnd, WM_MOUSEMOVE, 0, at);
        if inner != WM_MOUSEMOVE {
            DefSubclassProc(hwnd, inner, 0, at);
        }
        if msg == WM_NCMOUSEMOVE {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE | TME_NONCLIENT,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
            // Саму Windows тоже нужно известить: по этому движению она и показывает раскладки.
            return None;
        }
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, SM_CXPADDEDBORDER, SM_CYSIZEFRAME};

    /// Запасной путь для первых Windows 10 отвечает так же, как новые функции.
    #[test]
    fn old_windows_gets_the_same_answers() {
        assert!(build() >= 10240 && modern().is_some());
        // SAFETY: функция без условий.
        let window = unsafe { GetDesktopWindow() };
        let scale = old_dpi(window);
        assert!((96..=480).contains(&scale), "{scale}");
        for what in [SM_CYSIZEFRAME, SM_CXPADDEDBORDER] {
            assert!((metric(what, 96) - old_metric(what, 96)).abs() <= 1);
        }
    }
}
