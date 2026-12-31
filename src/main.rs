#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod archive;
mod beat;
mod compare;
mod crash;
mod dialog;
mod drag;
mod explorer;
mod folder;
mod format;
mod gif;
mod icons;
mod inside;
mod lang;
mod locks;
mod map;
mod menu;
mod names;
mod ops;
mod pack;
mod pane;
mod pdf;
mod places;
mod player;
mod prefs;
mod preview;
mod raster;
mod search;
mod shell;
mod shortcut;
mod sizes;
mod sum;
#[cfg(test)]
mod tests;
mod thumbs;
mod twins;
mod update;
mod version;
mod watch;
mod wheel;
mod window;

use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;

use egui::{Color32, FontId, TextStyle, Theme};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
};

/// Откуда узнавать о новых версиях.
const REPO: &str = "erorr42/FilerMan";

fn main() -> ExitCode {
    let log = prefs::path().map(|file| file.with_file_name("crash.log"));
    crash::watch("FilerMan", log, || {});
    match work() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            crash::tell(&lang::say!("Не удалось открыть окно: {error}", "Could not open the window: {error}"));
            ExitCode::FAILURE
        }
    }
}

fn work() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = egui::Context::default();
    let file = prefs::path();
    let saved = file.as_deref().map(prefs::load_own).unwrap_or_default();
    lang::set_english(saved.english);
    // Папки начинают читаться раньше окна, чтобы список был готов к первому кадру.
    let mut app = app::App::new(&ctx, &saved);
    if let Some(asked) = std::env::args_os().nth(1) {
        app.open_asked(&asked.to_string_lossy());
    }
    // Проводник запускает программу прямо в папке, и ту было бы не удалить, пока окно открыто.
    let _ = std::env::set_current_dir(std::env::var_os("WINDIR").unwrap_or("C:\\".into()));
    std::thread::spawn(explorer::renew);
    let hwnd = app.window.clone();
    let busy = app.busy.clone();
    use_windows_font(&ctx);
    let animate = windows_animates();
    use_style(&ctx, animate);
    let app = Rc::new(RefCell::new(app));
    let save = {
        let app = Rc::clone(&app);
        move |size| {
            // Занято, только если Windows выключается посреди кадра: тогда останутся прежние настройки.
            if let (Some(file), Ok(app)) = (&file, app.try_borrow()) {
                // Сообщить об ошибке уже негде; в следующий раз будет обычный вид.
                let _ = prefs::save(file, &app.prefs(size));
            }
        }
    };
    let closed = window::run(
        window::Settings {
            title: "FilerMan",
            size: saved.size,
            min_size: prefs::MIN_SIZE,
            icon: 1,
            busy,
            wheel: wheel::Wheel::new(app::ROW * wheel_lines(), animate),
        },
        ctx,
        move |handle| hwnd.store(handle, std::sync::atomic::Ordering::Relaxed),
        save.clone(),
        |ui| app.borrow_mut().show(ui),
    )?;
    save(closed.size);
    // Окна из меню Windows связаны с окном программы, поэтому оно исчезает последним.
    menu::wait_for_windows();
    // Открытый просмотр закрывается вместе с окном.
    app.borrow_mut().preview = None;
    preview::finish();
    archive::clean();
    drop(closed);
    Ok(())
}

/// Цвета и формы; тема, светлая или тёмная, берётся из Windows.
fn use_style(ctx: &egui::Context, animate: bool) {
    let gray = Color32::from_rgb;
    // Фон окна, карточка, поле ввода, граница, текст, второстепенный текст.
    let dark = [gray(22, 23, 27), gray(31, 33, 39), gray(14, 15, 18), gray(48, 51, 60), gray(228, 230, 235), gray(158, 163, 175)];
    let light = [gray(236, 239, 244), gray(255, 255, 255), gray(250, 251, 253), gray(214, 219, 228), gray(28, 31, 38), gray(92, 99, 112)];
    for (theme, [base, card, field, border, text, weak]) in [(Theme::Dark, dark), (Theme::Light, light)] {
        ctx.style_mut_of(theme, |style| {
            style.animation_time = if animate { 0.12 } else { 0.0 };
            style.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
            style.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
            style.spacing.button_padding = egui::Vec2::new(10.0, 5.0);
            let visuals = &mut style.visuals;
            visuals.panel_fill = base;
            visuals.window_fill = card;
            visuals.extreme_bg_color = field;
            visuals.window_stroke.color = border;
            visuals.menu_corner_radius = 10.into();
            visuals.window_corner_radius = 10.into();
            visuals.selection.bg_fill = app::ACCENT.gamma_multiply(0.45);
            visuals.weak_text_color = Some(weak);
            let widgets = &mut visuals.widgets;
            for look in [
                &mut widgets.noninteractive,
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
                &mut widgets.open,
            ] {
                look.corner_radius = 7.into();
            }
            widgets.noninteractive.bg_stroke.color = border;
            widgets.noninteractive.fg_stroke.color = text;
            widgets.inactive.fg_stroke.color = text;
        });
    }
}

/// Сколько строк за щелчок колеса выбрано в настройках мыши Windows.
fn wheel_lines() -> f32 {
    let mut lines = 3u32;
    // SAFETY: для этого запроса функция пишет одно число.
    unsafe {
        SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast(), 0);
    }
    // Огромное число означает «на страницу».
    if lines > 100 { 15.0 } else { lines as f32 }
}

/// Настройка Windows «Анимировать элементы управления и элементы внутри окна».
fn windows_animates() -> bool {
    let mut on = 1i32;
    // SAFETY: для этого запроса функция пишет один BOOL.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0);
    }
    on != 0
}

/// Segoe UI, как в остальной системе, и значки Windows; если их нет, остаётся встроенный шрифт.
fn use_windows_font(ctx: &egui::Context) {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut fonts = egui::FontDefinitions::default();
    let family = fonts.families.entry(egui::FontFamily::Proportional).or_default();
    // Последний вставляется первым: сначала буквы, потом значки.
    for file in ["segmdl2.ttf", "segoeui.ttf"] {
        if let Ok(bytes) = std::fs::read(format!("{windir}\\Fonts\\{file}")) {
            fonts.font_data.insert(file.into(), egui::FontData::from_owned(bytes).into());
            family.insert(0, file.into());
        }
    }
    ctx.set_fonts(fonts);
}
