//! Просмотр выделенного файла поверх списка: картинки, текст, а для остального — сведения.

use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, ColorImage, FontId, Id, Order, Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Ui, Vec2,
};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppPRGBA,
    IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VT_UI2;
use windows::core::{Interface, PCWSTR, w};
use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

use crate::app::{area, glyph, sign, text, tool};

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

enum Content {
    Picture { image: ColorImage, full: [u32; 2] },
    Text { text: String, cut: bool },
    Nothing(&'static str),
}

struct Request {
    id: u64,
    file: File,
    /// Больше этого картинка на экране не будет, в точках экрана.
    limit: [u32; 2],
}

enum Shown {
    Picture { tiles: Vec<(TextureHandle, Rect)>, size: Vec2, full: [u32; 2] },
    Text { text: String, cut: bool, rows: Vec<(usize, usize)>, columns: usize },
    Nothing(&'static str),
}

pub struct Preview {
    requests: Sender<Request>,
    answers: Receiver<(u64, Content)>,
    id: u64,
    wanted: Option<(File, [u32; 2])>,
    since: Instant,
    /// Для какого запроса и файла показано содержимое.
    shown: Option<(u64, PathBuf, Shown)>,
    /// Сдвинуть текст на столько страниц.
    pub pages: f32,
}

impl Preview {
    pub fn start(ctx: egui::Context) -> Self {
        let (requests, inbox) = channel::<Request>();
        let (outbox, answers) = channel();
        std::thread::spawn(move || {
            // SAFETY: COM включается и выключается в этом же потоке, фабрика освобождается раньше.
            unsafe {
                let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let factory: Option<IWICImagingFactory> =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();
                while let Ok(mut request) = inbox.recv() {
                    // При быстром листании промежуточные файлы не нужны.
                    while let Ok(newer) = inbox.try_recv() {
                        request = newer;
                    }
                    let content = read(factory.as_ref(), &request);
                    if outbox.send((request.id, content)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                drop(factory);
                if com {
                    CoUninitialize();
                }
            }
        });
        Self { requests, answers, id: 0, wanted: None, since: Instant::now(), shown: None, pages: 0.0 }
    }

    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.shown.as_ref().is_none_or(|(id, ..)| *id != self.id)
    }

    fn follow(&mut self, ctx: &egui::Context, file: File, limit: [u32; 2]) {
        if self.wanted.as_ref().is_none_or(|(f, l)| *f != file || *l != limit) {
            self.id += 1;
            if self.wanted.as_ref().is_none_or(|(f, _)| f.path != file.path) {
                self.since = Instant::now();
                self.pages = 0.0;
                ctx.request_repaint_after(PATIENCE);
            }
            self.wanted = Some((file.clone(), limit));
            let _ = self.requests.send(Request { id: self.id, file, limit });
        }
        for (id, content) in self.answers.try_iter() {
            if id != self.id {
                continue;
            }
            let shown = match content {
                Content::Picture { image, full } => {
                    let size = Vec2::new(image.width() as f32, image.height() as f32);
                    Shown::Picture { tiles: tiles(ctx, &image), size, full }
                }
                Content::Text { text, cut } => Shown::Text { text, cut, rows: vec![], columns: 0 },
                Content::Nothing(why) => Shown::Nothing(why),
            };
            let path = self.wanted.as_ref().map(|(f, _)| f.path.clone()).unwrap_or_default();
            self.shown = Some((id, path, shown));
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
            let limit = [body.width(), body.height()].map(|side| (side * scale).max(1.0) as u32);
            let is_dir = file.is_dir;
            let same = |path: &Path| path == file.path;
            let current = self.shown.as_ref().is_some_and(|(_, path, _)| same(path));
            self.follow(ctx, file.clone(), limit);
            let current = current || self.shown.as_ref().is_some_and(|(_, path, _)| same(path));

            let mut details = about.details.clone();
            if let Some((_, _, Shown::Picture { full: [w, h], .. })) = &self.shown
                && current
            {
                details += &format!(" · {w}×{h}");
            }
            if let Some(chosen) = head_ui(&mut area(ui, head, "head"), about, &details) {
                order = Some(chosen);
            }
            if !current && self.since.elapsed() > PATIENCE {
                note(ui, body, glyph::FOLDER, "Открываю…");
            } else if let Some((_, _, shown)) = &mut self.shown {
                let pages = std::mem::take(&mut self.pages);
                show(&mut area(ui, body, "body"), body, shown, is_dir, pages, scale);
            }
        });
        order
    }
}

fn head_ui(ui: &mut Ui, about: &About, details: &str) -> Option<Ask> {
    let rect = ui.max_rect();
    let mut order = None;
    let mut right = rect.right() - 8.0;
    let (at, count) = about.place;
    for (glyph, hint, enabled, what) in [
        (glyph::CLEAR, "Закрыть (Пробел или Esc)", true, Ask::Close),
        (glyph::OPEN, "Открыть в программе (Enter)", true, Ask::Open),
        (glyph::FORWARD, "Следующий (→)", at + 1 < count, Ask::Next),
        (glyph::BACK, "Предыдущий (←)", at > 0, Ask::Previous),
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
        Shown::Nothing(why) => note(ui, rect, if is_dir { glyph::FOLDER } else { glyph::PAGE }, why),
        Shown::Picture { tiles, size, .. } => {
            // Точка картинки в точку экрана, иначе она замылится. Пока окно меняет размер,
            // картинка прежнего размера просто сжимается.
            let size = *size / scale;
            let fit = (rect.width() / size.x).min(rect.height() / size.y).min(1.0);
            let min = rect.center() - size * fit / 2.0;
            let min = Pos2::new((min.x * scale).round() / scale, (min.y * scale).round() / scale);
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            for (tile, part) in tiles {
                let place = |p: Pos2| min + p.to_vec2() / scale * fit;
                let at = Rect::from_min_max(place(part.min), place(part.max));
                ui.painter().image(tile.id(), at, uv, Color32::WHITE);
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
                        None => put("… показано только начало файла", ui.visuals().weak_text_color()),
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

fn tiles(ctx: &egui::Context, image: &ColorImage) -> Vec<(TextureHandle, Rect)> {
    let [width, height] = [image.width(), image.height()];
    let mut tiles = Vec::new();
    for y in (0..height).step_by(TILE) {
        for x in (0..width).step_by(TILE) {
            let (w, h) = (TILE.min(width - x), TILE.min(height - y));
            let rows = (y..y + h).flat_map(|row| &image.pixels()[row * width + x..row * width + x + w]);
            let part = ColorImage::new([w, h], rows.copied().collect());
            let min = Pos2::new(x as f32, y as f32);
            let place = Rect::from_min_size(min, Vec2::new(w as f32, h as f32));
            tiles.push((ctx.load_texture("preview", part, TextureOptions::NEAREST), place));
        }
    }
    tiles
}

fn read(factory: Option<&IWICImagingFactory>, request: &Request) -> Content {
    let File { path, bytes, is_dir, in_cloud, .. } = &request.file;
    if *is_dir {
        return Content::Nothing("Папка");
    }
    if *in_cloud {
        // Открыть — значит скачать, а этого не просили.
        return Content::Nothing("Файл лежит только в облаке. Enter скачает и откроет его");
    }
    if *bytes == 0 {
        return Content::Nothing("Файл пуст");
    }
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if PICTURES.contains(&extension.as_str()) {
        return match factory.and_then(|factory| picture(factory, path, request.limit).ok()) {
            Some((image, full)) => Content::Picture { image, full },
            None => Content::Nothing("Картинка повреждена, или Windows не умеет открывать такие"),
        };
    }
    let mut start = Vec::new();
    let file = std::fs::File::open(path);
    if file.and_then(|file| file.take(TEXT_LIMIT as u64).read_to_end(&mut start)).is_err() {
        return Content::Nothing("Не получилось прочитать: файл занят или нет доступа");
    }
    match decode(&start) {
        Some(text) => Content::Text { text, cut: *bytes > start.len() as u64 },
        None => Content::Nothing("Для таких файлов просмотра нет"),
    }
}

/// Текст в UTF-8, UTF-16 или русской кодировке Windows. `None` — это не текст.
fn decode(bytes: &[u8]) -> Option<String> {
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

        let convert = |source: &IWICBitmapSource| -> windows::core::Result<IWICBitmapSource> {
            let converter = factory.CreateFormatConverter()?;
            let format = &GUID_WICPixelFormat32bppPRGBA;
            let (dither, palette) = (WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom);
            converter.Initialize(source, format, dither, None, 0.0, palette)?;
            converter.cast()
        };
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
            convert(&resize(&source)?)?
        } else {
            resize(&convert(&source)?)?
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
        read(Some(&factory), &Request { id: 0, file, limit })
    }

    #[test]
    fn opens_pictures() {
        let folder = Folder::new("pictures");
        let path = folder.0.join("точка.bmp");
        std::fs::write(&path, bmp(7, 3)).unwrap();
        let Content::Picture { image, full } = open(&path, [100, 100]) else { panic!() };
        assert_eq!((full, image.resolution()), ([7, 3], [7, 3]), "маленькая не растягивается");
        assert_eq!(image.pixels()[..2], [Color32::RED, Color32::BLUE]);
        std::fs::write(&path, bmp(3000, 1500)).unwrap();
        let Content::Picture { image, full } = open(&path, [600, 600]) else { panic!() };
        assert_eq!((full, image.resolution()), ([3000, 1500], [600, 300]));
        std::fs::write(&path, b"BM not a picture").unwrap();
        assert!(matches!(open(&path, [9, 9]), Content::Nothing(why) if why.contains("повреждена")));
        assert!(matches!(open(&folder.0.join("нет.txt"), [9, 9]), Content::Nothing(why) if why.contains("прочитать")));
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
                if let Content::Picture { full, image } = open(path, [1600, 900]) {
                    println!("{} КБ, {full:?} -> {:?}: {:?}", bytes >> 10, image.resolution(), start.elapsed());
                }
            }
        }
    }
}
