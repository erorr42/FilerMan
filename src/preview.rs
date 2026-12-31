//! Просмотр выделенного файла поверх списка: картинки, видео, музыка, текст, а для остального — сведения.

use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, ColorImage, FontId, Id, Order, Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Ui, Vec2,
};
use windows::Win32::Foundation::{GENERIC_READ, PROPERTYKEY, SIZE};
use windows::Win32::Graphics::Gdi::{DeleteObject, HPALETTE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppPRGBA,
    IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapIgnoreAlpha, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::VT_UI2;
use windows::Win32::UI::Shell::{
    IShellItem2, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, w};
use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

use crate::archive;
use crate::pdf::{self, Pdf};
use crate::app::{ACCENT, area, glyph, sign, text, tool};
use crate::format;
use crate::gif::{Film, Gif};
use crate::lang::{Text, say, tr};
use crate::player::{Player, State};

/// Больше этого из текстового файла не читаем: просмотр должен открываться сразу.
const TEXT_LIMIT: usize = 1 << 20;
/// Наибольшая сторона одной текстуры egui; большая картинка режется на части.
const TILE: usize = 2048;
const LINE: f32 = 18.0;
/// Прошлый файл остаётся на экране это время, чтобы при листании ничего не мигало.
const PATIENCE: Duration = Duration::from_millis(250);
const PICTURES: [&str; 23] = [
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "dib", "ico", "tif", "tiff", "webp", "heic",
    "heif", "avif", "jxl", "jxr", "wdp", "dng", "cr2", "cr3", "nef", "arw",
];

const VIDEO: [&str; 21] = [
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "asf", "mpg", "mpeg", "mpe", "m2v", "m2ts", "mts",
    "ts", "3gp", "3g2", "3gpp", "vob", "ogv", "flv",
];
const MUSIC: [&str; 16] = [
    "mp3", "m4a", "m4b", "m4r", "aac", "adts", "flac", "wav", "wma", "ogg", "oga", "opus", "ac3", "ec3",
    "amr", "mka",
];
/// Обложка альбома, в точках экрана.
const COVER: i32 = 512;
const BAR: f32 = 46.0;

/// Что показать. Если что-то изменилось, файл читается заново.
#[derive(Clone, PartialEq)]
pub struct File {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: u64,
    pub is_dir: bool,
    pub in_cloud: bool,
}

/// Подписи вокруг просмотра.
pub struct About {
    pub name: String,
    pub details: String,
    /// Номер строки в списке и сколько их всего.
    pub place: (usize, usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ask {
    Close,
    Open,
    Previous,
    Next,
}

/// Управление видео и музыкой.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Turn {
    Pause,
    Mute,
    /// На столько секунд вперёд или назад.
    Move(f64),
    Louder(f32),
}

enum Content {
    Picture { image: ColorImage, full: [u32; 2], moving: bool },
    Media { music: bool, cover: Option<ColorImage>, title: String, artist: String },
    Text { text: String, cut: bool },
    /// Страница документа, её номер с нуля и сколько их всего.
    Page { image: ColorImage, at: usize, count: usize },
    Nothing(Text),
}

/// Что пригодится для следующего запроса.
#[derive(Default)]
struct Kept {
    /// Файл из архива и куда его достали.
    taken: Option<(File, PathBuf)>,
    pdf: Option<(File, Pdf)>,
}

struct Request {
    id: u64,
    file: File,
    /// Больше этого картинка на экране не будет, в точках экрана.
    limit: [u32; 2],
    /// Какую страницу документа показать.
    page: usize,
}

enum Shown {
    Picture { screen: Screen, full: [u32; 2] },
    /// Кадр или обложка; у музыки без обложки пусто.
    Media { screen: Option<Screen>, music: bool, title: String, artist: String },
    Text { text: String, cut: bool, rows: Vec<(usize, usize)>, columns: usize },
    Page { screen: Screen, at: usize, count: usize },
    Nothing(Text),
}

/// Картинка на экране, разрезанная на текстуры.
struct Screen {
    tiles: Vec<(TextureHandle, Rect)>,
    size: Vec2,
}

impl Screen {
    fn new(ctx: &egui::Context, image: &ColorImage) -> Self {
        let size = Vec2::new(image.width() as f32, image.height() as f32);
        let load = |(part, place)| (ctx.load_texture("preview", part, TextureOptions::NEAREST), place);
        Self { tiles: cut(image).map(load).collect(), size }
    }

    /// Новый кадр на том же месте: текстуры остаются прежними.
    fn set(&mut self, ctx: &egui::Context, image: &ColorImage) {
        if self.size != Vec2::new(image.width() as f32, image.height() as f32) {
            *self = Self::new(ctx, image);
            return;
        }
        for ((tile, _), (part, _)) in self.tiles.iter_mut().zip(cut(image)) {
            tile.set(part, TextureOptions::NEAREST);
        }
    }

    /// Точка картинки в точку экрана, иначе она замылится. Пока окно меняет размер,
    /// картинка прежнего размера просто сжимается.
    fn paint(&self, ui: &Ui, rect: Rect, scale: f32) -> Rect {
        let size = self.size / scale;
        let fit = (rect.width() / size.x).min(rect.height() / size.y).min(1.0);
        let min = rect.center() - size * fit / 2.0;
        let min = Pos2::new((min.x * scale).round() / scale, (min.y * scale).round() / scale);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        for (tile, part) in &self.tiles {
            let place = |p: Pos2| min + p.to_vec2() / scale * fit;
            let at = Rect::from_min_max(place(part.min), place(part.max));
            ui.painter().image(tile.id(), at, uv, Color32::WHITE);
        }
        Rect::from_min_size(min, size * fit)
    }
}

/// Потоки, которые читают файлы для просмотра.
static READERS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Ждёт потоки просмотра, но недолго. Документ PDF и всё, чем он рисуется, должны
/// освободиться раньше, чем закроется программа.
pub fn finish() {
    let readers = READERS.lock().map(|mut list| std::mem::take(&mut *list)).unwrap_or_default();
    let begin = Instant::now();
    while readers.iter().any(|reader| !reader.is_finished()) && begin.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub struct Preview {
    ctx: egui::Context,
    requests: Sender<Request>,
    /// Номер запроса, где на самом деле лежит файл, и что показать.
    answers: Receiver<(u64, PathBuf, Content)>,
    id: u64,
    wanted: Option<(File, [u32; 2])>,
    since: Instant,
    /// Для какого запроса и файла показано содержимое.
    shown: Option<(u64, PathBuf, Shown)>,
    /// Сдвинуть текст на столько страниц.
    pub pages: f32,
    /// Страница документа: нужная сейчас и последняя, о которой просили.
    page: (usize, usize),
    /// На сколько уже прокрутили колесо до следующей страницы.
    turned: f32,
    film: Option<Film>,
    /// Появляется с первым видео или музыкой.
    player: Option<Player>,
    pub volume: f32,
    muted: bool,
}

impl Preview {
    pub fn start(ctx: egui::Context, volume: f32) -> Self {
        let own = ctx.clone();
        let (requests, inbox) = channel::<Request>();
        let (outbox, answers) = channel();
        let reader = std::thread::spawn(move || {
            // SAFETY: COM включается и выключается в этом же потоке, фабрика освобождается раньше.
            unsafe {
                let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let factory: Option<IWICImagingFactory> =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();
                let mut kept = Kept::default();
                while let Ok(mut request) = inbox.recv() {
                    // При быстром листании промежуточные файлы не нужны.
                    while let Ok(newer) = inbox.try_recv() {
                        request = newer;
                    }
                    let (path, content) = open(factory.as_ref(), request.file.clone(), &request, &mut kept);
                    if outbox.send((request.id, path, content)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                drop((factory, kept));
                if com {
                    CoUninitialize();
                }
            }
        });
        if let Ok(mut readers) = READERS.lock() {
            readers.retain(|reader| !reader.is_finished());
            readers.push(reader);
        }
        Self {
            ctx: own,
            requests,
            answers,
            id: 0,
            wanted: None,
            since: Instant::now(),
            shown: None,
            pages: 0.0,
            page: (0, 0),
            turned: 0.0,
            film: None,
            player: None,
            volume,
            muted: false,
        }
    }

    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.shown.as_ref().is_none_or(|(id, ..)| *id != self.id)
            || self.media().is_some_and(|state| !state.ready && state.failed.is_none())
    }

    /// Открытое сейчас видео или музыка.
    pub fn media(&self) -> Option<State> {
        let (id, _, shown) = self.shown.as_ref()?;
        let state = self.player.as_ref()?.state();
        (*id == self.id && matches!(shown, Shown::Media { .. })).then_some(state)
    }

    pub fn plays(&self) -> bool {
        self.media().is_some_and(|state| state.ready)
    }

    pub fn turn(&mut self, turn: Turn) {
        let Some((state, player)) = self.media().zip(self.player.as_ref()) else { return };
        match turn {
            Turn::Pause => player.play(!state.playing),
            Turn::Move(by) => player.seek(state.time + by),
            Turn::Mute => self.muted = !self.muted,
            Turn::Louder(by) => {
                self.volume = (self.volume + by).clamp(0.0, 1.0);
                self.muted = false;
            }
        }
        player.volume(if self.muted { 0.0 } else { self.volume });
        self.ctx.request_repaint();
    }

    fn follow(&mut self, ctx: &egui::Context, file: File, limit: [u32; 2]) {
        let settled = self.shown.as_ref().is_some_and(|(id, ..)| *id == self.id);
        if let Some((old, l)) = &mut self.wanted
            && *old == file
            && *l != limit
            && settled
            && (self.film.is_some() || matches!(&self.shown, Some((.., Shown::Media { .. }))))
        {
            // Идущее видео из-за нового размера окна не начинается сначала.
            *l = limit;
            self.film.iter().for_each(|film| film.resize(limit));
            self.player.iter().for_each(|player| player.resize(limit));
        }
        if self.wanted.as_ref().is_none_or(|(f, _)| f.path != file.path) {
            self.page = (0, 0);
        }
        if self.wanted.as_ref().is_none_or(|(f, l)| *f != file || *l != limit) || self.page.0 != self.page.1 {
            self.page.1 = self.page.0;
            self.film = None;
            self.player.iter().for_each(Player::stop);
            self.id += 1;
            if self.wanted.as_ref().is_none_or(|(f, _)| f.path != file.path) {
                self.since = Instant::now();
                self.pages = 0.0;
                ctx.request_repaint_after(PATIENCE);
            }
            self.wanted = Some((file.clone(), limit));
            let _ = self.requests.send(Request { id: self.id, file, limit, page: self.page.0 });
        }
        for (id, real, content) in self.answers.try_iter() {
            if id != self.id {
                continue;
            }
            let shown = match content {
                Content::Picture { image, full, moving } => {
                    if moving && let Some((_, limit)) = &self.wanted {
                        self.film = Some(Film::start(ctx.clone(), &real, *limit));
                    }
                    Shown::Picture { screen: Screen::new(ctx, &image), full }
                }
                Content::Media { music, cover, title, artist } => {
                    let volume = if self.muted { 0.0 } else { self.volume };
                    let player = self.player.get_or_insert_with(|| Player::start(ctx.clone(), volume));
                    if let Some((_, limit)) = &self.wanted {
                        player.resize(*limit);
                        player.load(&real, music);
                    }
                    let screen = cover.map(|cover| Screen::new(ctx, &cover));
                    Shown::Media { screen, music, title, artist }
                }
                Content::Text { text, cut } => Shown::Text { text, cut, rows: vec![], columns: 0 },
                Content::Page { image, at, count } => {
                    // Просили страницу после последней — показана последняя.
                    self.page = (at, at);
                    Shown::Page { screen: Screen::new(ctx, &image), at, count }
                }
                Content::Nothing(why) => Shown::Nothing(why),
            };
            let path = self.wanted.as_ref().map(|(f, _)| f.path.clone()).unwrap_or_default();
            self.shown = Some((id, path, shown));
        }
        if let Some((id, _, shown)) = &mut self.shown
            && *id == self.id
        {
            let film = self.film.as_ref().and_then(Film::take);
            let frame = self.player.as_ref().and_then(Player::take);
            match shown {
                Shown::Picture { screen, .. } => {
                    if let Some(image) = &film {
                        screen.set(ctx, image);
                    }
                }
                Shown::Media { screen, music: false, .. } => {
                    if let Some(image) = &frame {
                        screen.get_or_insert_with(|| Screen::new(ctx, image)).set(ctx, image);
                    }
                }
                _ => {}
            }
        }
    }

    /// Рисует просмотр поверх `rect`.
    pub fn ui(&mut self, ctx: &egui::Context, rect: Rect, file: File, about: &About) -> Option<Ask> {
        let mut order = None;
        let layer = egui::Area::new(Id::unique("preview")).order(Order::Middle);
        layer.fixed_pos(rect.min).constrain(false).fade_in(false).show(ctx, |ui| {
            ui.set_clip_rect(rect);
            let (_, outside) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
            ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(150));
            let card = rect.shrink2(Vec2::new((rect.width() * 0.05).min(60.0), 14.0));
            // Щелчок по самой карточке её не закрывает.
            ui.interact(card, ui.scope_id().with("card"), Sense::click_and_drag());
            if outside.clicked() {
                order = Some(Ask::Close);
            }
            let visuals = ui.visuals();
            let border = Stroke::new(1.0, visuals.window_stroke.color);
            ui.painter().rect(card, 12.0, visuals.window_fill, border, StrokeKind::Inside);
            let (head, body) = card.split_top_bottom_at_y(card.top() + 48.0);
            let body = body.shrink2(Vec2::new(18.0, 0.0)).with_max_y(card.bottom() - 14.0);

            let scale = ctx.pixels_per_point();
            let is_dir = file.is_dir;
            let video = extension(&file.path);
            let video = VIDEO.contains(&video.as_str());
            // Под видео остаётся место для кнопок.
            let height = if video { body.height() - BAR } else { body.height() };
            let limit = [body.width(), height].map(|side| (side * scale).max(1.0) as u32);
            let same = |path: &Path| path == file.path;
            let current = self.shown.as_ref().is_some_and(|(_, path, _)| same(path));
            if current {
                self.turn_page(ui, body);
            }
            self.follow(ctx, file.clone(), limit);
            let current = current || self.shown.as_ref().is_some_and(|(_, path, _)| same(path));

            let mut details = about.details.clone();
            if let Some((_, _, Shown::Picture { full: [w, h], .. })) = &self.shown
                && current
            {
                details += &format!(" · {w}×{h}");
            }
            if let Some((_, _, Shown::Page { at, count, .. })) = &self.shown
                && current
            {
                details += &say!(" · страница {} из {count}", " · page {} of {count}", at + 1);
            }
            let media = self.media().filter(|_| current);
            if let Some(state) = &media {
                if state.video {
                    details += &format!(" · {}×{}", state.full[0], state.full[1]);
                }
                if state.length > 0.0 {
                    details += &format!(" · {}", format::clock(state.length));
                }
            }
            if let Some(chosen) = head_ui(&mut area(ui, head, "head"), about, &details) {
                order = Some(chosen);
            }
            let opening = !current || media.as_ref().is_some_and(|s| !s.ready && s.failed.is_none());
            if let Some(State { failed: Some(why), .. }) = &media {
                note(ui, body, glyph::PAGE, why.get());
            } else if opening && self.since.elapsed() > PATIENCE {
                note(ui, body, glyph::FOLDER, tr("Открываю…", "Opening…"));
            } else if let Some(state) = media.filter(|state| state.ready) {
                self.media_ui(&mut area(ui, body, "media"), &state, &about.name, scale);
            } else if let Some((_, _, shown)) = &mut self.shown {
                let pages = std::mem::take(&mut self.pages);
                show(&mut area(ui, body, "body"), body, shown, is_dir, pages, scale);
            }
        });
        order
    }
}

impl Preview {
    /// Клавиши и колесо листают страницы документа.
    fn turn_page(&mut self, ui: &Ui, rect: Rect) {
        /// Столько точек прокрутки — одна страница.
        const STEP: f32 = 80.0;
        let Some((id, _, Shown::Page { at, count, .. })) = &self.shown else { return };
        let mut by = std::mem::take(&mut self.pages) as isize;
        if ui.rect_contains_pointer(rect) {
            self.turned -= ui.input(|i| i.smooth_scroll_delta.y);
            let whole = (self.turned / STEP).trunc();
            self.turned -= whole * STEP;
            by = by.saturating_add(whole as isize);
        }
        // Пока страница рисуется, отсчитываем от той, о которой уже просили.
        let from = if *id == self.id { *at } else { self.page.0 };
        self.page.0 = from.saturating_add_signed(by).min(count.saturating_sub(1));
    }

    fn media_ui(&mut self, ui: &mut Ui, state: &State, name: &str, scale: f32) {
        let rect = ui.max_rect();
        let (view, bar) = rect.split_top_bottom_at_y(rect.bottom() - BAR);
        let Some((.., Shown::Media { screen, music, title, artist })) = &self.shown else { return };
        if state.video && !*music {
            if let Some(screen) = screen {
                screen.paint(ui, view, scale);
            }
            if ui.interact(view, ui.scope_id().with("video"), Sense::click()).clicked() {
                self.turn(Turn::Pause);
            }
        } else {
            let side = (view.height() - 90.0).clamp(60.0, 260.0);
            let cover = Rect::from_center_size(view.center() - Vec2::new(0.0, 34.0), Vec2::splat(side));
            let weak = ui.visuals().weak_text_color();
            match screen {
                Some(screen) => _ = screen.paint(ui, cover, scale),
                None => {
                    ui.painter().rect_filled(cover, 16.0, ACCENT.gamma_multiply(0.12));
                    sign(ui, cover.center(), glyph::MUSIC, side * 0.36, ACCENT);
                }
            }
            let title = if title.is_empty() { name } else { title };
            for (line, size, down, color) in
                [(title, 17.0, 26.0, ui.visuals().text_color()), (artist.as_str(), 14.0, 50.0, weak)]
            {
                let font = FontId::proportional(size);
                let mut job = egui::text::LayoutJob::simple_singleline(line.to_owned(), font, color);
                job.wrap = egui::text::TextWrapping::truncate_at_width(view.width());
                let line = ui.painter().layout_job(job);
                let at = Pos2::new(view.center().x - line.size().x / 2.0, cover.bottom() + down - line.size().y / 2.0);
                ui.painter().galley(at, line, color);
            }
        }

        let y = bar.center().y + 5.0;
        let weak = ui.visuals().weak_text_color();
        let mut button = |x: f32, glyph, hint: &str| {
            let at = Rect::from_min_size(Pos2::new(x, y - 17.0), Vec2::splat(34.0));
            tool(&mut area(ui, at, hint), true, false, glyph, hint).clicked()
        };
        let (glyph, hint) = match state.playing {
            true => (glyph::PAUSE, tr("Пауза (P)", "Pause (P)")),
            false => (glyph::PLAY, tr("Играть (P)", "Play (P)")),
        };
        let pause = button(bar.left() - 6.0, glyph, hint);
        // В узком окне остаётся только выключатель звука.
        let wide = bar.width() > 420.0;
        let sound = bar.right() - if wide { 130.0 } else { 30.0 };
        let silent = self.muted || self.volume == 0.0;
        let glyph = if silent { glyph::MUTE } else { glyph::SOUND };
        let mute = button(sound, glyph, if silent { tr("Включить звук (M)", "Unmute (M)") } else { tr("Без звука (M)", "Mute (M)") });
        if pause {
            self.turn(Turn::Pause);
        }
        if mute {
            self.turn(if self.volume == 0.0 { Turn::Louder(0.5) } else { Turn::Mute });
        }
        if wide {
            let line = Rect::from_x_y_ranges(sound + 42.0..=bar.right() - 4.0, y - 10.0..=y + 10.0);
            let shown = if self.muted { 0.0 } else { self.volume };
            if let Some(volume) = slider(ui, line, "volume", shown) {
                self.turn(Turn::Louder(volume - self.volume));
            }
        }

        // Место под время не меняется, пока оно идёт.
        let font = FontId::proportional(12.5);
        let total = format::clock(state.length);
        let room = ui.painter().layout_no_wrap(total.replace(|c: char| c.is_ascii_digit(), "0"), font.clone(), weak);
        let room = room.size().x.max(26.0) + 12.0;
        let (left, right) = (bar.left() + 34.0, sound - 8.0);
        let time = format::clock(state.time);
        ui.painter().text(Pos2::new(left + room - 12.0, y), Align2::RIGHT_CENTER, time, font.clone(), weak);
        if state.length > 0.0 {
            ui.painter().text(Pos2::new(right, y), Align2::RIGHT_CENTER, total, font, weak);
            let line = Rect::from_x_y_ranges(left + room..=right - room, y - 10.0..=y + 10.0);
            if line.width() > 40.0
                && let Some(to) = slider(ui, line, "time", (state.time / state.length) as f32)
                && let Some(player) = &self.player
            {
                player.seek(f64::from(to) * state.length);
                ui.ctx().request_repaint();
            }
        }
        if state.playing {
            // Кадры видео приходят сами, а время и ползунок музыки обновляем отсюда.
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }
}

/// Полоса с ползунком, от 0 до 1. Возвращает новое значение, если его двигают.
fn slider(ui: &Ui, rect: Rect, salt: &str, value: f32) -> Option<f32> {
    let response = ui.interact(rect.expand2(Vec2::new(6.0, 0.0)), ui.scope_id().with(salt), Sense::click_and_drag());
    let held = response.is_pointer_button_down_on();
    let to = response.interact_pointer_pos().filter(|_| held || response.clicked());
    let to = to.map(|at| ((at.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
    let value = to.unwrap_or(value).clamp(0.0, 1.0);
    let y = rect.center().y;
    let x = rect.left() + rect.width() * value;
    let line = Rect::from_x_y_ranges(rect.x_range(), y - 2.0..=y + 2.0);
    let round = CornerRadius::same(2);
    ui.painter().rect_filled(line, round, ui.visuals().text_color().gamma_multiply(0.16));
    ui.painter().rect_filled(line.with_max_x(x), round, ACCENT);
    let active = held || response.hovered();
    ui.painter().circle_filled(Pos2::new(x, y), if active { 7.0 } else { 5.0 }, ACCENT);
    // Мышь стоит на месте — звать проигрыватель незачем.
    to.filter(|_| response.drag_delta() != Vec2::ZERO || ui.input(|i| i.pointer.any_pressed()))
}

fn head_ui(ui: &mut Ui, about: &About, details: &str) -> Option<Ask> {
    let rect = ui.max_rect();
    let mut order = None;
    let mut right = rect.right() - 8.0;
    let (at, count) = about.place;
    for (glyph, hint, enabled, what) in [
        (glyph::CLEAR, tr("Закрыть (Пробел или Esc)", "Close (Space or Esc)"), true, Ask::Close),
        (glyph::OPEN, tr("Открыть в программе (Enter)", "Open in its program (Enter)"), true, Ask::Open),
        (glyph::FORWARD, tr("Следующий (→)", "Next (→)"), at + 1 < count, Ask::Next),
        (glyph::BACK, tr("Предыдущий (←)", "Previous (←)"), at > 0, Ask::Previous),
    ] {
        let button = Rect::from_min_size(Pos2::new(right - 34.0, rect.top() + 7.0), Vec2::splat(34.0));
        right -= 38.0;
        if tool(&mut area(ui, button, hint), enabled, false, glyph, hint).clicked() {
            order = Some(what);
        }
    }
    let visuals = ui.visuals();
    let font = FontId::proportional(12.5);
    let details = ui.painter().layout_no_wrap(details.to_owned(), font, visuals.weak_text_color());
    let (left, y) = (rect.left() + 18.0, rect.center().y);
    // Имя важнее: подробности прячутся, если им не хватает места.
    let room = right - 14.0 - details.size().x;
    let end = if room > left + 160.0 { room - 14.0 } else { right };
    if room > left + 160.0 {
        ui.painter().galley(Pos2::new(room, y - details.size().y / 2.0), details, Color32::PLACEHOLDER);
    }
    text(ui, Pos2::new(left, y), end, &about.name, 15.0, visuals.text_color());
    order
}

fn note(ui: &Ui, rect: Rect, glyph: &str, line: &str) {
    let color = ui.visuals().weak_text_color();
    sign(ui, rect.center() - Vec2::new(0.0, 30.0), glyph, 56.0, color.gamma_multiply(0.5));
    let at = rect.center() + Vec2::new(0.0, 32.0);
    ui.painter().text(at, Align2::CENTER_CENTER, line, FontId::proportional(14.0), color);
}

fn show(ui: &mut Ui, rect: Rect, shown: &mut Shown, is_dir: bool, pages: f32, scale: f32) {
    match shown {
        Shown::Nothing(why) => note(ui, rect, if is_dir { glyph::FOLDER } else { glyph::PAGE }, why.get()),
        Shown::Picture { screen, .. } | Shown::Page { screen, .. } => {
            screen.paint(ui, rect, scale);
        }
        // Прошлое видео при листании: последний кадр остаётся, пока не откроется новый файл.
        Shown::Media { screen, music, .. } => {
            if let Some(screen) = screen.as_ref().filter(|_| !*music) {
                screen.paint(ui, rect.with_max_y(rect.bottom() - BAR), scale);
            }
        }
        Shown::Text { text, cut, rows, columns } => {
            let font = FontId::monospace(13.0);
            let color = ui.visuals().text_color();
            let probe = ui.painter().layout_no_wrap("0".repeat(50), font.clone(), color);
            let fits = ((rect.width() - 14.0) / (probe.size().x / 50.0)).max(10.0) as usize;
            if *columns != fits {
                (*columns, *rows) = (fits, wrap(text, fits));
            }
            let id = ui.scope_id().with("offset");
            let mut scroll = ScrollArea::vertical().auto_shrink(false).animated(false);
            if pages != 0.0 {
                let now: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
                scroll = scroll.vertical_scroll_offset((now + pages * (rect.height() - LINE)).max(0.0));
            }
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let total = rows.len() + usize::from(*cut);
            let output = scroll.id_salt(text.as_ptr() as usize).show_rows(ui, LINE, total, |ui, range| {
                for row in range {
                    let size = Vec2::new(ui.available_width(), LINE);
                    let (at, _) = ui.allocate_exact_size(size, Sense::hover());
                    let at = at.left_center();
                    let put = |line: &str, color| {
                        ui.painter().text(at, Align2::LEFT_CENTER, line, font.clone(), color)
                    };
                    match rows.get(row) {
                        Some(&(from, to)) => put(&text[from..to], color),
                        None => put(tr("… показано только начало файла", "… only the beginning of the file is shown"), ui.visuals().weak_text_color()),
                    };
                }
            });
            ui.data_mut(|d| d.insert_temp(id, output.state.clamped_offset().y));
        }
    }
}

/// Делит текст на строки не длиннее `columns`, по возможности по пробелам.
fn wrap(text: &str, columns: usize) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let (mut from, end) = (start, start + line.len());
        start = end + 1;
        loop {
            let rest = &text[from..end];
            let Some((cut, _)) = rest.char_indices().nth(columns) else {
                rows.push((from, end));
                break;
            };
            // Пробел остаётся в конце строки. Совсем короткая строка хуже разрезанного слова.
            let to = match rest[..cut].rfind(' ') {
                Some(space) if space > cut / 2 => space + 1,
                _ => cut,
            };
            rows.push((from, from + to));
            from += to;
        }
    }
    rows
}

fn cut(image: &ColorImage) -> impl Iterator<Item = (ColorImage, Rect)> {
    let [width, height] = [image.width(), image.height()];
    (0..height).step_by(TILE).flat_map(move |y| {
        (0..width).step_by(TILE).map(move |x| {
            let (w, h) = (TILE.min(width - x), TILE.min(height - y));
            let rows = (y..y + h).flat_map(|row| &image.pixels()[row * width + x..row * width + x + w]);
            let part = ColorImage::new([w, h], rows.copied().collect());
            let min = Pos2::new(x as f32, y as f32);
            let place = Rect::from_min_size(min, Vec2::new(w as f32, h as f32));
            (part, place)
        })
    })
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Достаёт файл из архива, если он там, и читает его. Возвращает и то, где он теперь лежит.
fn open(factory: Option<&IWICImagingFactory>, mut file: File, request: &Request, kept: &mut Kept) -> (PathBuf, Content) {
    /// Больше этого из архива доставали бы слишком долго.
    const MOST: u64 = 300 << 20;
    if !file.is_dir && file.bytes > 0 && archive::is_inside(&file.path) {
        if file.bytes > MOST {
            return (file.path, Content::Nothing(Text("Файл в архиве слишком большой. Скопируйте его в обычную папку", "The file in the archive is too large. Copy it to an ordinary folder")));
        }
        let ready = kept.taken.as_ref().filter(|(known, _)| *known == file).map(|(_, real)| real.clone());
        let real = ready.or_else(|| archive::take_out(std::slice::from_ref(&file.path)).ok()?.pop());
        let Some(real) = real else {
            return (file.path, Content::Nothing(Text("Не получилось достать файл из архива", "Could not extract the file from the archive")));
        };
        kept.taken = Some((file.clone(), real.clone()));
        file.path = real;
    }
    let content = read(factory, &file, request, kept);
    (file.path, content)
}

fn document(file: &File, request: &Request, kept: &mut Kept) -> windows::core::Result<Content> {
    if kept.pdf.as_ref().is_none_or(|(known, _)| known != file) {
        kept.pdf = Some((file.clone(), Pdf::open(&file.path)?));
    }
    let Some((_, pdf)) = &kept.pdf else { return Err(windows::core::Error::empty()) };
    let at = request.page.min(pdf.count.saturating_sub(1));
    Ok(Content::Page { image: pdf.page(at, request.limit)?, at, count: pdf.count })
}

fn read(factory: Option<&IWICImagingFactory>, file: &File, request: &Request, kept: &mut Kept) -> Content {
    let File { path, bytes, is_dir, in_cloud, .. } = file;
    if *is_dir {
        return Content::Nothing(Text("Папка", "Folder"));
    }
    if *in_cloud {
        // Открыть — значит скачать, а этого не просили.
        return Content::Nothing(Text("Файл лежит только в облаке. Enter скачает и откроет его", "The file is only in the cloud. Enter downloads and opens it"));
    }
    if *bytes == 0 {
        return Content::Nothing(Text("Файл пуст", "The file is empty"));
    }
    let extension = extension(path);
    let music = MUSIC.contains(&extension.as_str());
    if music || VIDEO.contains(&extension.as_str()) && is_video(path, &extension) {
        let cover = factory.filter(|_| music).and_then(|factory| cover(factory, path).ok());
        let [title, artist] = if music { names(path) } else { Default::default() };
        return Content::Media { music, cover, title, artist };
    }
    if extension != "pdf" {
        // Иначе прошлый документ оставался бы занятым, пока открыт просмотр.
        kept.pdf = None;
    } else {
        return document(file, request, kept).unwrap_or_else(|error| Content::Nothing(pdf::explain(&error)));
    }
    if extension == "gif"
        && let Some(factory) = factory
        && let Ok((image, full, frames)) = first_frame(factory, path, request.limit)
    {
        return Content::Picture { image, full, moving: frames > 1 };
    }
    if PICTURES.contains(&extension.as_str()) {
        return match factory.and_then(|factory| picture(factory, path, request.limit).ok()) {
            Some((image, full)) => Content::Picture { image, full, moving: false },
            None => Content::Nothing(Text("Картинка повреждена, или Windows не умеет открывать такие", "The picture is damaged, or Windows cannot open this kind")),
        };
    }
    let mut start = Vec::new();
    let file = std::fs::File::open(path);
    if file.and_then(|file| file.take(TEXT_LIMIT as u64).read_to_end(&mut start)).is_err() {
        return Content::Nothing(Text("Не получилось прочитать: файл занят или нет доступа", "Could not read it: the file is in use or access is denied"));
    }
    match decode(&start) {
        Some(text) => Content::Text { text, cut: *bytes > start.len() as u64 },
        None => Content::Nothing(Text("Для таких файлов просмотра нет", "There is no preview for this kind of file")),
    }
}

fn first_frame(
    factory: &IWICImagingFactory,
    path: &Path,
    limit: [u32; 2],
) -> windows::core::Result<(ColorImage, [u32; 2], u32)> {
    let mut gif = Gif::open(factory, path)?;
    gif.step()?;
    Ok((gif.image(limit)?, gif.size, gif.frames))
}

/// Под именем `.ts` и `.mts` чаще лежит программа, чем видео: у видео каждые 188 байт стоит метка.
fn is_video(path: &Path, extension: &str) -> bool {
    if !matches!(extension, "ts" | "mts") {
        return true;
    }
    let mut start = [0; 200];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start));
    read.is_ok() && (start[0] == 0x47 && start[188] == 0x47 || start[4] == 0x47 && start[196] == 0x47)
}

/// Обложка альбома, какую показывает и сам Проводник.
fn cover(factory: &IWICImagingFactory, path: &Path) -> windows::core::Result<ColorImage> {
    // SAFETY: картинка от Windows освобождается один раз, после копирования.
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let handle = item.GetImage(SIZE { cx: COVER, cy: COVER }, SIIGBF_THUMBNAILONLY)?;
        let bitmap = factory.CreateBitmapFromHBITMAP(handle, HPALETTE::default(), WICBitmapIgnoreAlpha);
        let image = bitmap.and_then(|bitmap| shrink(factory, &convert(factory, &bitmap)?, [260, 260]));
        let _ = DeleteObject(handle.into());
        image
    }
}

/// Название и исполнитель из самого файла; пусто, если их нет.
fn names(path: &Path) -> [String; 2] {
    const TITLE: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };
    const ARTIST: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0x56a3372e_ce9c_11d2_9f0e_006097c686f6), pid: 2 };
    // SAFETY: строки от Windows освобождаются один раз, после копирования.
    unsafe {
        let item = SHCreateItemFromParsingName::<_, _, IShellItem2>(&HSTRING::from(path.as_os_str()), None);
        [TITLE, ARTIST].map(|key| {
            let Ok(line) = item.as_ref().map_err(Clone::clone).and_then(|item| item.GetString(&key)) else {
                return String::new();
            };
            let text = line.to_string().unwrap_or_default();
            CoTaskMemFree(Some(line.0.cast()));
            text.trim().to_owned()
        })
    }
}

/// Приводит картинку к виду, в котором её рисует программа.
pub fn convert(factory: &IWICImagingFactory, source: &IWICBitmapSource) -> windows::core::Result<IWICBitmapSource> {
    // SAFETY: обычные вызовы с действительными объектами.
    unsafe {
        let converter = factory.CreateFormatConverter()?;
        let format = &GUID_WICPixelFormat32bppPRGBA;
        let (dither, palette) = (WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom);
        converter.Initialize(source, format, dither, None, 0.0, palette)?;
        converter.cast()
    }
}

/// Уже приведённая картинка, вписанная в `limit`; маленькая остаётся как есть.
pub fn shrink(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    limit: [u32; 2],
) -> windows::core::Result<ColorImage> {
    // SAFETY: размер буфера совпадает с размером картинки.
    unsafe {
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        let fit = (f64::from(limit[0]) / f64::from(w)).min(f64::from(limit[1]) / f64::from(h));
        let mut source = source.clone();
        if fit < 1.0 {
            [w, h] = [w, h].map(|side| ((f64::from(side) * fit) as u32).max(1));
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, w, h, WICBitmapInterpolationModeFant)?;
            // Уменьшение само меняет местами красный и синий: приводим к нужному виду снова.
            source = convert(factory, &scaler)?;
        }
        let mut bytes = vec![0u8; w as usize * h as usize * 4];
        source.CopyPixels(std::ptr::null(), w * 4, &mut bytes)?;
        let pixels = bytes.as_chunks::<4>().0.iter();
        let pixels = pixels.map(|&[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a)).collect();
        Ok(ColorImage::new([w as usize, h as usize], pixels))
    }
}

/// Текст в UTF-8, UTF-16 или русской кодировке Windows. `None` — это не текст.
pub fn decode(bytes: &[u8]) -> Option<String> {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|pair| unit(*pair)).collect();
        String::from_utf16_lossy(&units)
    };
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => wide(rest, u16::from_be_bytes),
        _ if bytes.contains(&0) => return None,
        _ => {
            let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
            match std::str::from_utf8(bytes) {
                Ok(text) => text.to_owned(),
                // Последняя буква могла попасть на границу прочитанного.
                Err(e) if e.error_len().is_none() => {
                    String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
                }
                Err(_) => ansi(bytes)?,
            }
        }
    };
    let odd = text.chars().filter(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x0C' | '\x1B'));
    if odd.count() * 50 > text.chars().count() {
        return None;
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
    Some(text.chars().filter(|c| *c == '\n' || !c.is_control()).collect())
}

fn ansi(bytes: &[u8]) -> Option<String> {
    let length = i32::try_from(bytes.len()).ok()?;
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: длины буферов переданы верно; одному байту соответствует не больше одной единицы.
    let written = unsafe {
        MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, wide.as_mut_ptr(), length)
    };
    (written > 0).then(|| String::from_utf16_lossy(&wide[..written as usize]))
}

/// Картинка, уменьшенная до `limit`, и её настоящий размер.
fn picture(
    factory: &IWICImagingFactory,
    path: &Path,
    limit: [u32; 2],
) -> windows::core::Result<(ColorImage, [u32; 2])> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: путь завершён нулём, размер буфера совпадает с размером картинки.
    unsafe {
        let options = WICDecodeMetadataCacheOnDemand;
        let decoder =
            factory.CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, options)?;
        // В значках несколько размеров: нужен самый большой.
        let mut best: Option<(u64, IWICBitmapFrameDecode)> = None;
        let icon = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ico"));
        for i in 0..if icon { decoder.GetFrameCount()? } else { 1 } {
            let frame = decoder.GetFrame(i)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let area = u64::from(w) * u64::from(h);
            if best.as_ref().is_none_or(|(most, _)| area > *most) {
                best = Some((area, frame));
            }
        }
        let frame = best.ok_or_else(windows::core::Error::empty)?.1;
        let turned = orientation(&frame);
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let sideways = turned >= 5;
        let [most_w, most_h] = if sideways { [limit[1], limit[0]] } else { limit };
        let fit = (f64::from(most_w) / f64::from(w)).min(f64::from(most_h) / f64::from(h)).min(1.0);
        let [small_w, small_h] = [w, h].map(|side| ((f64::from(side) * fit) as u32).max(1));

        let resize = |source: &IWICBitmapSource| -> windows::core::Result<IWICBitmapSource> {
            if fit >= 1.0 {
                return Ok(source.clone());
            }
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(source, small_w, small_h, WICBitmapInterpolationModeFant)?;
            scaler.cast()
        };
        let source: IWICBitmapSource = frame.cast()?;
        // Обычный JPEG уменьшается ещё при чтении, это в разы быстрее. Остальное сначала
        // приводим к одному виду: прозрачность и палитру нельзя уменьшать как есть.
        let result = if frame.GetPixelFormat()? == GUID_WICPixelFormat24bppBGR {
            convert(factory, &resize(&source)?)?
        } else {
            // Уменьшение само меняет местами красный и синий, поэтому приводим дважды.
            convert(factory, &resize(&convert(factory, &source)?)?)?
        };
        let mut bytes = vec![0u8; small_w as usize * small_h as usize * 4];
        result.CopyPixels(std::ptr::null(), small_w * 4, &mut bytes)?;
        let pixels = bytes.as_chunks::<4>().0.iter();
        let pixels = pixels.map(|&[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a)).collect();
        let full = if sideways { [h, w] } else { [w, h] };
        Ok((turn(pixels, [small_w as usize, small_h as usize], turned), full))
    }
}

/// Как телефон держали при съёмке: число от 1 до 8, 1 — поворачивать не нужно.
fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
    // SAFETY: значение читается, только если его вид — целое без знака в два байта.
    unsafe {
        let mut value = PROPVARIANT::default();
        let read = frame
            .GetMetadataQueryReader()
            .and_then(|reader| reader.GetMetadataByName(w!("System.Photo.Orientation"), &mut value));
        let inner = &value.Anonymous.Anonymous;
        match read {
            Ok(()) if inner.vt == VT_UI2 => inner.Anonymous.uiVal.clamp(1, 8),
            _ => 1,
        }
    }
}

fn turn(pixels: Vec<Color32>, [w, h]: [usize; 2], orientation: u16) -> ColorImage {
    if !(2..=8).contains(&orientation) {
        return ColorImage::new([w, h], pixels);
    }
    let [new_w, new_h] = if orientation >= 5 { [h, w] } else { [w, h] };
    let mut turned = Vec::with_capacity(pixels.len());
    for y in 0..new_h {
        for x in 0..new_w {
            let (from_x, from_y) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            turned.push(pixels[from_y * w + from_x]);
        }
    }
    ColorImage::new([new_w, new_h], turned)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    /// Картинка BMP: верхний левый угол красный, остальное синее.
    pub fn bmp(w: u32, h: u32) -> Vec<u8> {
        let row = (w * 3).next_multiple_of(4);
        let mut file = b"BM".to_vec();
        for value in [54 + row * h, 0, 54, 40, w, h, 1 | 24 << 16, 0, row * h, 0, 0, 0, 0] {
            file.extend(value.to_le_bytes());
        }
        // Строки в файле идут снизу вверх.
        for y in (0..h).rev() {
            let mut line: Vec<u8> =
                (0..w).flat_map(|x| if x == 0 && y == 0 { [0, 0, 255] } else { [255, 0, 0] }).collect();
            line.resize(row as usize, 0);
            file.extend(line);
        }
        file
    }

    fn open(path: &Path, limit: [u32; 2]) -> Content {
        // SAFETY: COM в этом потоке остаётся включённым до его конца.
        let factory: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let bytes = path.metadata().map_or(1, |m| m.len());
        let file = File { path: path.to_owned(), bytes, modified: 0, is_dir: false, in_cloud: false };
        let request = Request { id: 0, file: file.clone(), limit, page: 0 };
        super::open(Some(&factory), file, &request, &mut Kept::default()).1
    }

    #[test]
    fn opens_pictures() {
        let folder = Folder::new("pictures");
        let path = folder.0.join("точка.bmp");
        std::fs::write(&path, bmp(7, 3)).unwrap();
        let Content::Picture { image, full, .. } = open(&path, [100, 100]) else { panic!() };
        assert_eq!((full, image.resolution()), ([7, 3], [7, 3]), "маленькая не растягивается");
        assert_eq!(image.pixels()[..2], [Color32::RED, Color32::BLUE]);
        std::fs::write(&path, bmp(3000, 1500)).unwrap();
        let Content::Picture { image, full, .. } = open(&path, [600, 600]) else { panic!() };
        assert_eq!((full, image.resolution()), ([3000, 1500], [600, 300]));
        std::fs::write(&path, b"BM not a picture").unwrap();
        assert!(matches!(open(&path, [9, 9]), Content::Nothing(why) if why.0.contains("повреждена")));
        assert!(matches!(open(&folder.0.join("нет.txt"), [9, 9]), Content::Nothing(why) if why.0.contains("прочитать")));
    }

    #[test]
    fn turns_photos_upright() {
        let gray = |v: &[u8]| v.iter().map(|v| Color32::from_gray(*v)).collect::<Vec<_>>();
        // 1 2 3
        // 4 5 6
        for (orientation, size, expected) in [
            (1, [3, 2], [1, 2, 3, 4, 5, 6]),
            (2, [3, 2], [3, 2, 1, 6, 5, 4]),
            (3, [3, 2], [6, 5, 4, 3, 2, 1]),
            (4, [3, 2], [4, 5, 6, 1, 2, 3]),
            (5, [2, 3], [1, 4, 2, 5, 3, 6]),
            (6, [2, 3], [4, 1, 5, 2, 6, 3]),
            (7, [2, 3], [6, 3, 5, 2, 4, 1]),
            (8, [2, 3], [3, 6, 2, 5, 1, 4]),
        ] {
            let image = turn(gray(&[1, 2, 3, 4, 5, 6]), [3, 2], orientation);
            assert_eq!((image.resolution(), image.pixels()), (size, &gray(&expected)[..]), "{orientation}");
        }
    }

    #[test]
    fn understands_text() {
        let text = |bytes: &[u8]| decode(bytes);
        assert_eq!(text("Привет\r\nмир\t!".as_bytes()).unwrap(), "Привет\nмир    !");
        assert_eq!(text(b"\xEF\xBB\xBFabc").unwrap(), "abc");
        let wide = |order: fn(u16) -> [u8; 2]| "\u{FEFF}Да\n".encode_utf16().flat_map(order).collect::<Vec<_>>();
        assert_eq!(text(&wide(u16::to_le_bytes)).unwrap(), "Да\n");
        assert_eq!(text(&wide(u16::to_be_bytes)).unwrap(), "Да\n");
        // Буква разрезана концом прочитанного.
        assert_eq!(text(&"аб".as_bytes()[..3]).unwrap(), "а");
        assert_eq!(text(b"MZ\x90\0\x03"), None);
        assert_eq!(text(&(1..=255).collect::<Vec<u8>>()), None);
        // Старая русская кодировка читается там, где она выбрана в Windows.
        // SAFETY: функция без условий.
        if unsafe { windows_sys::Win32::Globalization::GetACP() } == 1251 {
            assert_eq!(text(b"\xCF\xF0\xE8\xE2\xE5\xF2").unwrap(), "Привет");
        }
    }

    #[test]
    fn wraps_long_lines() {
        let lines = |text: &str, n| wrap(text, n).iter().map(|&(a, b)| text[a..b].to_owned()).collect::<Vec<_>>();
        assert_eq!(lines("раз два три\n\nконец", 8), ["раз два ", "три", "", "конец"]);
        assert_eq!(lines("оченьдлинноеслово", 7), ["оченьдл", "инноесл", "ово"]);
        assert_eq!(lines("", 5), [""]);
    }

    /// cargo test --release -- --ignored --nocapture picture_speed
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn picture_speed() {
        let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
        let mut found = vec![windir.join("Web")];
        let mut pictures = vec![];
        while let Some(folder) = found.pop() {
            for item in std::fs::read_dir(folder).unwrap().flatten() {
                match item.path() {
                    path if path.is_dir() => found.push(path),
                    path => pictures.push((item.metadata().unwrap().len(), path)),
                }
            }
        }
        pictures.sort();
        for (bytes, path) in pictures.iter().rev().take(4) {
            for _ in 0..2 {
                let start = Instant::now();
                if let Content::Picture { full, image, .. } = open(path, [1600, 900]) {
                    println!("{} КБ, {full:?} -> {:?}: {:?}", bytes >> 10, image.resolution(), start.elapsed());
                }
            }
        }
    }

    /// Картинка с прозрачностью, целиком и уменьшенная: красный остаётся красным.
    #[test]
    fn keeps_colors_when_shrinking() {
        let folder = Folder::new("colors");
        let path = folder.0.join("a.bmp");
        let orange = Color32::from_rgb(253, 164, 0);
        for bits in [24u32, 32] {
            let (side, row) = (64u32, (64 * bits / 8).next_multiple_of(4));
            let mut file = b"BM".to_vec();
            for value in [54 + row * side, 0, 54, 40, side, side, 1 | bits << 16, 0, row * side, 0, 0, 0, 0] {
                file.extend(value.to_le_bytes());
            }
            file.extend([0, 164, 253, 255][..bits as usize / 8].repeat((side * side) as usize));
            std::fs::write(&path, file).unwrap();
            for limit in [64, 20] {
                let Content::Picture { image, .. } = open(&path, [limit; 2]) else { panic!() };
                assert_eq!(image.resolution(), [limit as usize; 2]);
                assert!(image.pixels().iter().all(|c| *c == orange), "{bits} {limit} {:?}", image.pixels()[0]);
            }
        }
        // То же для обложек и GIF.
        // SAFETY: COM в этом потоке включён, размер буфера верный.
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let bytes = orange.to_array().repeat(64 * 64);
            let format = &GUID_WICPixelFormat32bppPRGBA;
            let bitmap = factory.CreateBitmapFromMemory(64, 64, format, 256, &bytes).unwrap();
            for limit in [64, 20] {
                assert_eq!(shrink(&factory, &bitmap, [limit; 2]).unwrap().pixels()[0], orange);
            }
        }
    }
}
