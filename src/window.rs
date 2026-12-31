//! Окно: события winit передаются в egui, готовый кадр выводится через GDI.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, HDC, ReleaseDC, SetDIBitsToDevice,
};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAR, APPBARDATA, DefSubclassProc,
    SHAppBarMessage, SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetClientRect, GetSystemMetrics, GetWindowRect,
    HTCLIENT, HTMAXBUTTON, HTTOP, IsZoomed, NCCALCSIZE_PARAMS, SM_CXICON, SM_CXPADDEDBORDER, SM_CXSMICON,
    SM_CYSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SYSTEM_METRICS_INDEX, SetWindowLongPtrW, SetWindowPos, WM_ENDSESSION, WM_ERASEBKGND,
    WM_NCCALCSIZE, WM_NCHITTEST, WM_QUERYENDSESSION, WNDPROC,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::error::OsError;
use winit::event::{KeyEvent, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
use winit::window::{Icon, Window, WindowId};

use crate::beat::Beat;
use crate::drag;
use crate::lang::tr;
use crate::ops::Busy;
use crate::raster::{Area, Canvas};
use crate::shell;
use crate::version;
use crate::wheel::Wheel;

pub struct Settings {
    pub title: &'static str,
    pub size: [f64; 2],
    pub min_size: [f64; 2],
    /// Номер значка в ресурсах exe.
    pub icon: u16,
    /// Пока идут операции с файлами, окно не закрывается.
    pub busy: Arc<Busy>,
    pub wheel: Wheel,
}

/// Если такт монитора почему-то не пришёл, кадр всё равно рисуется.
const NO_BEAT: Duration = Duration::from_millis(60);

enum Wake {
    /// Просьба перерисовать окно к указанному моменту.
    At(Instant),
    /// Экран начал новое обновление.
    Beat,
}

struct Runner<F> {
    settings: Settings,
    ctx: egui::Context,
    on_open: Option<Box<dyn FnOnce(isize)>>,
    /// Почему окно не открылось.
    failed: Option<OsError>,
    ui: F,
    open: Option<Open>,
    deadline: Option<Instant>,
    beat: Beat,
    screen: Option<String>,
    /// Ждём такта, чтобы нарисовать кадр, но не позже этого времени.
    asked: Option<Instant>,
    last_frame: Instant,
    /// Прошлый кадр просил продолжения: движение ещё идёт.
    moving: bool,
    /// Нажата нарисованная кнопка «Закрыть».
    close: bool,
    modifiers: ModifiersState,
}

struct Open {
    window: Window,
    hwnd: isize,
    input: egui_winit::State,
    canvas: Canvas,
    shown: bool,
    /// Когда кадр последний раз выводился целиком.
    whole: Instant,
}

/// Окно, которое закрыл пользователь: оно уже спрятано, но ещё существует.
pub struct Closed {
    /// Последний размер окна.
    pub size: [f64; 2],
    _window: Option<Window>,
}

/// Показывает окно и работает, пока его не закроют.
/// `on_end` получает размер окна, когда Windows выключается: потом она закрывает программу сама.
pub fn run(
    settings: Settings,
    ctx: egui::Context,
    on_open: impl FnOnce(isize) + 'static,
    on_end: impl Fn([f64; 2]) + 'static,
    ui: impl FnMut(&mut egui::Ui),
) -> Result<Closed, Box<dyn std::error::Error>> {
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let beat = Beat::start(move || _ = proxy.send_event(Wake::Beat));
    let proxy = event_loop.create_proxy();
    ctx.set_request_repaint_callback(move |info| {
        if let Some(when) = Instant::now().checked_add(info.delay) {
            let _ = proxy.send_event(Wake::At(when));
        }
    });
    let session = Session {
        on_end: Rc::new(on_end),
        size: settings.size,
        busy: Arc::clone(&settings.busy),
        held: false,
    };
    SESSION.set(Some(session));
    let mut runner = Runner {
        settings,
        ctx,
        on_open: Some(Box::new(on_open)),
        failed: None,
        ui,
        open: None,
        deadline: None,
        beat,
        screen: None,
        asked: None,
        last_frame: Instant::now(),
        moving: false,
        close: false,
        modifiers: ModifiersState::empty(),
    };
    let result = event_loop.run_app(&mut runner);
    SESSION.set(None);
    result?;
    if let Some(error) = runner.failed {
        return Err(error.into());
    }
    let window = runner.open.map(|open| open.window);
    if let Some(window) = &window {
        window.set_visible(false);
    }
    Ok(Closed { size: runner.settings.size, _window: window })
}

impl<F: FnMut(&mut egui::Ui)> Runner<F> {
    fn schedule(&mut self, when: Instant) {
        if when <= Instant::now() {
            self.ask();
        } else {
            self.deadline = Some(self.deadline.map_or(when, |d| d.min(when)));
        }
    }

    /// Кадр рисуется в начале следующего обновления экрана: чаще всё равно не видно.
    fn ask(&mut self) {
        if self.asked.is_none() {
            self.asked = Some(Instant::now() + NO_BEAT);
            self.beat.ask();
        }
    }

    /// Окно могли перенести на экран с другой частотой.
    fn follow_monitor(&mut self) {
        if let Some(open) = &self.open {
            let monitor = open.window.current_monitor();
            let name = monitor.as_ref().and_then(|m| m.name());
            if name != self.screen {
                self.beat.follow(name.clone(), monitor.and_then(|m| m.refresh_rate_millihertz()));
                self.screen = name;
            }
        }
    }

    /// `ours`: кадр попросили мы сами, а не Windows.
    fn redraw(&mut self, ours: bool) {
        let Some(open) = &mut self.open else { return };
        let size = open.window.inner_size();
        // У свёрнутого окна нулевой размер: рисовать нечего.
        if size.width == 0 || size.height == 0 {
            return;
        }
        // Развёрнутое окно должно помнить обычный размер, а не размер экрана.
        if open.shown && !open.window.is_maximized() {
            self.settings.size = size.to_logical::<f64>(open.window.scale_factor()).into();
            with_session(|session| session.size = self.settings.size);
        }
        let now = Instant::now();
        let passed = now - self.last_frame;
        self.last_frame = now;
        let mut input = open.input.take_egui_input(&open.window);
        // По этому рисуется кнопка «Развернуть».
        // Движение начинается с обычного шага, а не с времени, пока ничего не происходило.
        let step = if self.moving { passed.as_secs_f32() } else { 1.0 / 120.0 };
        let rolling = self.settings.wheel.apply(&mut input.events, step);
        let viewport = input.viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.maximized = Some(open.window.is_maximized());
        let mut output = self.ctx.run_ui(input, &mut self.ui);
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                shell::set_clipboard_text(open.hwnd, text);
            }
        }
        open.input.handle_platform_output(&open.window, output.platform_output);

        open.canvas.resize(size.width as usize, size.height as usize);
        open.canvas.update_textures(&output.textures_delta);
        let primitives = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let changed = open.canvas.paint(primitives, output.pixels_per_point);
        open.canvas.free_textures(&output.textures_delta);
        output.textures_delta.clear();

        if !open.shown {
            open.shown = true;
            // Без анимации открытия список виден сразу, а не после плавного проявления.
            allow_animation(open.hwnd, false);
            show_with_content(&open.window, open.hwnd, &open.canvas);
            allow_animation(open.hwnd, true);
        }
        // Обычно выводим только то, что изменилось. Раз в полсекунды и по просьбе Windows — всё:
        // содержимое окна могло пропасть.
        if !ours || !open.shown || open.whole.elapsed() > Duration::from_millis(500) {
            open.whole = Instant::now();
            present(open.hwnd, &open.canvas, open.canvas.whole());
        } else {
            present(open.hwnd, &open.canvas, changed);
        }

        let delays = output.viewport_output.values().map(|v| v.repaint_delay);
        let delay = if rolling { Duration::ZERO } else { delays.min().unwrap_or(Duration::MAX) };
        self.moving = delay.is_zero();
        // Кнопки окна нарисованы самой программой, поэтому и просьбы приходят от неё.
        for command in output.viewport_output.into_values().flat_map(|v| v.commands) {
            match command {
                egui::ViewportCommand::Close => self.close = true,
                egui::ViewportCommand::Minimized(on) => open.window.set_minimized(on),
                egui::ViewportCommand::Maximized(on) => open.window.set_maximized(on),
                // Дальше окно ведёт Windows: с прилипанием к краям экрана.
                egui::ViewportCommand::StartDrag => _ = open.window.drag_window(),
                _ => {}
            }
        }
        let paths = drag::take_out();
        if !paths.is_empty() {
            // Дальше мышь ведёт Windows: для содержимого окна она ушла.
            drag::launch(open.hwnd, paths);
        }
        if let Some(when) = Instant::now().checked_add(delay) {
            self.schedule(when);
        }
    }

    fn close(&mut self, event_loop: &ActiveEventLoop) {
        // Копирование оборвалось бы на середине: закроемся, когда оно закончится.
        if self.settings.busy.close() {
            event_loop.exit();
        } else {
            self.schedule(Instant::now());
        }
    }
}

impl<F: FnMut(&mut egui::Ui)> ApplicationHandler<Wake> for Runner<F> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        // Монитор мог смениться на меньший.
        let [mut w, mut h] = self.settings.size;
        if let Some(monitor) = event_loop.primary_monitor() {
            let screen = monitor.size().to_logical::<f64>(monitor.scale_factor());
            w = w.min(screen.width);
            h = h.min(screen.height);
        }
        let [min_w, min_h] = self.settings.min_size;
        // Окно появляется сразу с готовым кадром, без белой вспышки.
        let attributes = Window::default_attributes()
            .with_title(self.settings.title)
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(min_w, min_h))
            .with_window_icon(icon(self.settings.icon, SM_CXSMICON))
            .with_taskbar_icon(icon(self.settings.icon, SM_CXICON))
            // Приём файлов у программы свой: ей нужно знать, куда именно их бросают.
            .with_drag_and_drop(false)
            .with_visible(false);
        let window = match event_loop.create_window(attributes) {
            Ok(window) => window,
            Err(error) => {
                self.failed = Some(error);
                return event_loop.exit();
            }
        };
        let hwnd = match window.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        };
        remove_title(hwnd, LogicalSize::new(w, h).to_physical(window.scale_factor()));
        if let Some(on_open) = self.on_open.take() {
            on_open(hwnd);
        }
        drag::register(hwnd, &self.ctx);
        let input = egui_winit::State::new(
            self.ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(2048),
        );
        self.open = Some(Open { window, hwnd, input, canvas: Canvas::default(), shown: false, whole: Instant::now() });
        self.follow_monitor();
        // Скрытому окну Windows не присылает запрос на рисование.
        self.redraw(false);
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: StartCause) {
        let now = Instant::now();
        if self.deadline.take_if(|d| *d <= now).is_some() {
            self.ask();
        }
        if self.asked.take_if(|latest| *latest <= now).is_some() {
            self.redraw(true);
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, wake: Wake) {
        match wake {
            Wake::At(when) => self.schedule(when),
            // Рисуем сразу: через очередь Windows кадр мог бы опоздать к этому обновлению.
            Wake::Beat if self.asked.take().is_some() => self.redraw(true),
            Wake::Beat => {}
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        if let Some(open) = &self.open {
            drag::unregister(open.hwnd);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if std::mem::take(&mut self.close) {
            self.close(event_loop);
        }
        if self.settings.busy.may_close() {
            return event_loop.exit();
        }
        event_loop.set_control_flow(match self.deadline.into_iter().chain(self.asked).min() {
            Some(when) => ControlFlow::WaitUntil(when),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::CloseRequested => return self.close(event_loop),
            WindowEvent::RedrawRequested => return self.redraw(false),
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => self.follow_monitor(),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, .. } if is_paste(event, self.modifiers) => {
                // egui-winit вставляет из своего буфера: кладём туда текст из буфера Windows.
                if let Some(open) = &mut self.open {
                    let text = shell::clipboard_text(open.hwnd).unwrap_or_default();
                    if text.is_empty() {
                        // В буфере не текст: возможно, файлы. Сама egui о такой вставке промолчит.
                        let events = &mut open.input.egui_input_mut().events;
                        events.push(egui::Event::Paste(String::new()));
                    }
                    open.input.set_clipboard_text(text);
                }
            }
            _ => {}
        }
        if let Some(open) = &mut self.open
            && open.input.on_window_event(&open.window, &event).repaint
        {
            self.schedule(Instant::now());
        }
    }
}

fn is_paste(event: &KeyEvent, modifiers: ModifiersState) -> bool {
    // По месту клавиши, чтобы Ctrl+V работал и в русской раскладке.
    let is_v = event.physical_key == PhysicalKey::Code(KeyCode::KeyV)
        || matches!(&event.logical_key, winit::keyboard::Key::Character(c) if c.eq_ignore_ascii_case("v"));
    let is_insert = event.physical_key == PhysicalKey::Code(KeyCode::Insert);
    let is_paste_key = event.physical_key == PhysicalKey::Code(KeyCode::Paste);
    event.state.is_pressed()
        && (is_v && modifiers.control_key()
            || is_insert && modifiers.shift_key()
            || is_paste_key)
}

fn icon(id: u16, metric: SYSTEM_METRICS_INDEX) -> Option<Icon> {
    // SAFETY: функция без условий.
    let side = unsafe { GetSystemMetrics(metric) } as u32;
    Icon::from_resource(id, Some(PhysicalSize::new(side, side))).ok()
}

/// Что нужно, когда Windows выключается.
struct Session {
    on_end: Rc<dyn Fn([f64; 2])>,
    size: [f64; 2],
    busy: Arc<Busy>,
    /// Попросили Windows подождать, пока закончится работа с файлами.
    held: bool,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn with_session<T>(act: impl FnOnce(&mut Session) -> T) -> Option<T> {
    SESSION.with_borrow_mut(|session| session.as_mut().map(act))
}

/// Можно ли выключать Windows. Если файлы ещё копируются, она покажет, чего ждёт, а окно
/// закроется само, когда они закончатся. Выключить всё равно можно, это решает пользователь.
fn may_end(hwnd: HWND) -> bool {
    let wait = with_session(|session| {
        let wait = session.busy.is_busy();
        // Просьбу закрыться могли высказать и раньше, её отмена выключения не касается.
        if wait && !session.busy.is_closing() {
            session.busy.close();
            session.held = true;
        }
        wait
    });
    let wait = wait.unwrap_or(false);
    if wait {
        let reason: Vec<u16> = tr("Работаю с файлами…", "Working with files…").encode_utf16().chain([0]).collect();
        // SAFETY: окно принадлежит этому потоку, строка завершена нулём.
        unsafe { ShutdownBlockReasonCreate(hwnd, reason.as_ptr()) };
    }
    !wait
}

/// Windows решила, выключаться ли. После ответа программы может уже не быть.
fn session_ends(hwnd: HWND, ends: bool) {
    if ends {
        if let Some((on_end, size)) = with_session(|session| (Rc::clone(&session.on_end), session.size)) {
            on_end(size);
        }
        return;
    }
    // SAFETY: окно принадлежит этому потоку; причины может и не быть.
    unsafe { ShutdownBlockReasonDestroy(hwnd) };
    with_session(|session| {
        if std::mem::take(&mut session.held) {
            session.busy.stay();
        }
    });
}

/// Убирает заголовок Windows, чтобы программа рисовала свой. Остальная рамка настоящая:
/// тень, изменение размера и прилипание к краям экрана работают как у всех окон.
fn remove_title(hwnd: isize, size: PhysicalSize<i32>) {
    let hwnd = hwnd as HWND;
    let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: окно принадлежит этому потоку, обработчик имеет нужную сигнатуру.
    unsafe {
        if SetWindowSubclass(hwnd, Some(without_title), 1, 0) == 0 {
            return;
        }
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, flags | SWP_NOSIZE | SWP_FRAMECHANGED);
        // Место заголовка досталось содержимому: возвращаем задуманный размер.
        let (mut outer, mut inner) = (RECT::default(), RECT::default());
        GetWindowRect(hwnd, &mut outer);
        GetClientRect(hwnd, &mut inner);
        let width = outer.right - outer.left - inner.right + size.width;
        let height = outer.bottom - outer.top - inner.bottom + size.height;
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, width, height, flags);
    }
}

unsafe extern "system" fn without_title(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: для WM_NCCALCSIZE с ненулевым wParam lParam указывает на NCCALCSIZE_PARAMS,
    // остальные вызовы получают то же окно и те же параметры.
    unsafe {
        if msg == WM_NCCALCSIZE && w != 0 {
            let params = l as *mut NCCALCSIZE_PARAMS;
            let top = (*params).rgrc[0].top;
            let result = DefSubclassProc(hwnd, msg, w, l);
            let inner = &mut (*params).rgrc[0];
            inner.top = top;
            if IsZoomed(hwnd) != 0 {
                // Развёрнутое окно выступает за экран на толщину рамки.
                let dpi = version::dpi(hwnd);
                inner.top += version::metric(SM_CYSIZEFRAME, dpi)
                    + version::metric(SM_CXPADDEDBORDER, dpi);
                leave_room_for_taskbar(inner);
            }
            return result;
        }
        if msg == WM_QUERYENDSESSION {
            return may_end(hwnd).into();
        }
        if msg == WM_ENDSESSION {
            session_ends(hwnd, w != 0);
            return 0;
        }
        if version::is_11()
            && let Some(result) = version::maximize_button(hwnd, msg, w, l)
        {
            return result;
        }
        let result = DefSubclassProc(hwnd, msg, w, l);
        if msg == WM_NCHITTEST && result == HTCLIENT as LRESULT && IsZoomed(hwnd) == 0 {
            // Верхний край теперь внутри окна, а тянуть за него по-прежнему можно.
            let mut outer = RECT::default();
            GetWindowRect(hwnd, &mut outer);
            let y = i32::from((l >> 16) as i16);
            if y < outer.top + (version::dpi(hwnd) * 5 / 96) as i32 {
                return HTTOP as LRESULT;
            }
        }
        if msg == WM_NCHITTEST && result == HTCLIENT as LRESULT && version::is_11() && version::over_button(hwnd, l) {
            return HTMAXBUTTON as LRESULT;
        }
        result
    }
}

/// Скрытая панель задач выезжает, только если окно не закрывает её край целиком.
fn leave_room_for_taskbar(inner: &mut RECT) {
    for edge in [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM] {
        let mut data = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, uEdge: edge, ..Default::default() };
        // SAFETY: структура заполнена, запрос только читает.
        if unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAR, &mut data) } != 0 {
            match edge {
                ABE_LEFT => inner.left += 1,
                ABE_TOP => inner.top += 1,
                ABE_RIGHT => inner.right -= 1,
                _ => inner.bottom -= 1,
            }
        }
    }
}

fn allow_animation(hwnd: isize, allow: bool) {
    let disabled = i32::from(!allow);
    // SAFETY: указатель и размер описывают локальную переменную типа BOOL.
    // Ошибка не важна: окно просто откроется с анимацией.
    unsafe {
        DwmSetWindowAttribute(
            hwnd as HWND,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            (&raw const disabled).cast(),
            size_of::<i32>() as u32,
        );
    }
}

thread_local! {
    /// Прежний обработчик окна и готовый кадр. Заполнено только на время показа окна.
    static OPENING: Cell<Option<(WNDPROC, *const Canvas)>> = const { Cell::new(None) };
}

/// Показ окна занимает у Windows около 20 мс, и всё это время оно уже видно.
/// Поэтому кадр выводится изнутри показа, когда система просит закрасить фон.
fn show_with_content(window: &Window, hwnd: isize, canvas: &Canvas) {
    // SAFETY: окно принадлежит этому потоку, обработчик имеет нужную сигнатуру,
    // а winit возвращается на место сразу после показа. canvas живёт дольше вызова.
    unsafe {
        let ours = first_paint as *const () as usize;
        let previous = SetWindowLongPtrW(hwnd as HWND, GWLP_WNDPROC, ours as _);
        if previous == 0 {
            window.set_visible(true);
            return;
        }
        OPENING.set(Some((std::mem::transmute::<usize, WNDPROC>(previous as usize), canvas)));
        window.set_visible(true);
        SetWindowLongPtrW(hwnd as HWND, GWLP_WNDPROC, previous);
        OPENING.set(None);
    }
}

unsafe extern "system" fn first_paint(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: OPENING заполнено до конца показа, указатель на кадр в это время верен;
    // для WM_ERASEBKGND wParam — контекст рисования этого окна.
    unsafe {
        match OPENING.get() {
            Some((_, canvas)) if msg == WM_ERASEBKGND => {
                blit(w as HDC, &*canvas, (*canvas).whole());
                1
            }
            Some((previous, _)) => CallWindowProcW(previous, hwnd, msg, w, l),
            None => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

fn present(hwnd: isize, canvas: &Canvas, area: Area) {
    if area.is_empty() {
        return;
    }
    // SAFETY: контекст получен для этого же окна и сразу освобождается.
    unsafe {
        let dc = GetDC(hwnd as HWND);
        if !dc.is_null() {
            blit(dc, canvas, area);
            ReleaseDC(hwnd as HWND, dc);
        }
    }
}

/// # Safety
/// `dc` должен быть действующим контекстом рисования, `area` — лежать внутри кадра.
unsafe fn blit(dc: HDC, canvas: &Canvas, area: Area) {
    let (width, _) = canvas.size();
    let height = area.y1 - area.y0;
    let rows = &canvas.pixels()[area.y0 as usize * width..area.y1 as usize * width];
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Минус: строки идут сверху вниз.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: в rows ровно height строк по width пикселей, по 4 байта каждый.
    unsafe {
        SetDIBitsToDevice(
            dc,
            area.x0,
            area.y0,
            (area.x1 - area.x0) as u32,
            height as u32,
            area.x0,
            0,
            0,
            height as u32,
            rows.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
    };

    #[test]
    fn shutdown_waits_for_files() {
        let busy = Arc::new(Busy::default());
        let saved = Rc::new(Cell::new(None));
        let own = Rc::clone(&saved);
        let on_end = Rc::new(move |size| own.set(Some(size)));
        SESSION.set(Some(Session { on_end, size: [900.0, 600.0], busy: Arc::clone(&busy), held: false }));
        // Настоящего окна здесь нет, и причину Windows никому не покажет.
        let window = std::ptr::null_mut();
        assert!(may_end(window) && !busy.is_closing());
        busy.begin();
        assert!(!may_end(window) && busy.is_closing());
        // Пользователь передумал выключать: программа остаётся открытой.
        session_ends(window, false);
        assert!(!busy.is_closing() && saved.get().is_none());
        // А если он сам просил её закрыться, отмена выключения этого не меняет.
        busy.close();
        assert!(!may_end(window));
        session_ends(window, false);
        assert!(busy.is_closing());
        busy.end();
        assert!(busy.may_close() && may_end(window));
        session_ends(window, true);
        assert_eq!(saved.get(), Some([900.0, 600.0]));
    }

    /// Вывод по частям даёт ту же картинку, что и целиком. Рисуем в память, без окна.
    #[test]
    fn part_lands_in_its_place() {
        let mut canvas = Canvas::default();
        canvas.resize(8, 6);
        for (i, pixel) in canvas.pixels_mut().iter_mut().enumerate() {
            *pixel = i as u32 + 1;
        }
        let area = Area { x0: 2, y0: 1, x1: 5, y1: 4 };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 8,
                biHeight: -6,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: картинка 8 на 6 создаётся, читается и удаляется здесь же.
        let shown = unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bits = std::ptr::null_mut();
            let null = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null, 0);
            let old = SelectObject(dc, bitmap.cast());
            blit(dc, &canvas, area);
            let shown = std::slice::from_raw_parts(bits.cast::<u32>(), 48).to_vec();
            SelectObject(dc, old);
            DeleteObject(bitmap.cast());
            DeleteDC(dc);
            shown
        };
        for (i, pixel) in shown.iter().enumerate() {
            let (x, y) = (i as i32 % 8, i as i32 / 8);
            let inside = (2..5).contains(&x) && (1..4).contains(&y);
            assert_eq!(*pixel & 0xFF_FFFF, if inside { i as u32 + 1 } else { 0 }, "{x},{y}");
        }
    }
}
