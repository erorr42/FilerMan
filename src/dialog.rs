//! Окошко поверх списка: общий вид, фоновая работа, которая останавливается вместе с ним.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};

use egui::{Align, Color32, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::ops::Work;

pub const LINE: f32 = 24.0;

/// Рисует окошко. `true` — его закрыли клавишей Esc или щелчком мимо.
pub fn show(ctx: &egui::Context, id: &str, width: f32, title: &str, body: impl FnOnce(&mut Ui)) -> bool {
    let visuals = ctx.global_style().visuals.clone();
    let line = Stroke::new(1.0, visuals.window_stroke.color);
    let frame = egui::Frame::new().fill(visuals.window_fill).stroke(line).corner_radius(12.0).inner_margin(20.0);
    let modal = egui::Modal::new(egui::Id::unique(id)).frame(frame).show(ctx, |ui| {
        ui.set_width(width.min(ui.ctx().content_rect().width() - 60.0));
        // Иначе в светлой теме пустые поля сливаются с окошком.
        ui.visuals_mut().widgets.inactive.bg_stroke = line;
        ui.label(RichText::new(title).size(17.0).strong());
        ui.add_space(8.0);
        body(ui);
    });
    modal.should_close()
}

/// Нижний ряд: кнопки справа, первая — самая правая.
pub fn buttons(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    ui.with_layout(Layout::right_to_left(Align::Center), body);
}

/// Строка списка с подсветкой под мышью.
pub fn row(ui: &mut Ui) -> (Rect, egui::Response) {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), LINE), Sense::click());
    if response.hovered() {
        let fill = ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.5);
        ui.painter().rect_filled(rect, 5.0, fill);
    }
    (rect, response)
}

pub fn put(ui: &Ui, rect: Rect, left: f32, right: f32, text: &str, color: Color32) {
    crate::app::text(ui, Pos2::new(rect.left() + left, rect.center().y), rect.left() + right, text, 13.0, color);
}

/// О чём окошко просит программу.
pub enum Ask {
    Close,
    /// Сделать это с файлами и закрыть окошко.
    Work(Work),
    /// Показать файл в Проводнике, окошко остаётся.
    Show(PathBuf),
    /// Закрыть окошко и выделить это в списке.
    Reveal(PathBuf),
    Fail(String),
}

/// Ход фоновой работы, виден из обоих потоков.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    stop: AtomicBool,
}

impl Progress {
    pub fn add(&self, more: u64) {
        self.done.fetch_add(more, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// От 0 до 1; `None`, пока объём работы неизвестен.
    pub fn part(&self) -> Option<f32> {
        let total = self.total.load(Ordering::Relaxed);
        let done = self.done.load(Ordering::Relaxed);
        (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
}

/// Фоновая работа окошка. Если окошко закрыли, поток останавливается сам.
pub struct Job<T> {
    pub progress: Arc<Progress>,
    result: Receiver<T>,
}

impl<T: Send + 'static> Job<T> {
    pub fn start(ctx: &egui::Context, work: impl FnOnce(&Progress) -> T + Send + 'static) -> Self {
        let progress = Arc::new(Progress::default());
        let (done, result) = channel();
        let (ctx, shared) = (ctx.clone(), Arc::clone(&progress));
        std::thread::spawn(move || {
            let _ = done.send(work(&shared));
            ctx.request_repaint();
        });
        Self { progress, result }
    }

    pub fn receive(&self) -> Option<T> {
        self.result.try_recv().ok()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.progress.stop();
    }
}

/// Полоска и подпись, пока работа идёт.
pub fn waiting(ui: &mut Ui, progress: &Progress, text: &str) {
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
    ui.label(RichText::new(text).weak());
    ui.add_space(6.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, 3.0, ui.visuals().widgets.noninteractive.bg_stroke.color);
    if let Some(part) = progress.part() {
        let filled = Rect::from_min_size(rect.min, Vec2::new(rect.width() * part, rect.height()));
        ui.painter().rect_filled(filled, 3.0, crate::app::ACCENT);
    }
}
