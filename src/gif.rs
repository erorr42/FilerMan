//! Анимация GIF: кадры собираются по одному в своём потоке, а не хранятся все сразу.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::ColorImage;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPRGBA, IWICBitmapDecoder, IWICImagingFactory,
    IWICMetadataQueryReader, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::{VT_UI1, VT_UI2};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{Error, PCWSTR, Result, w};

use crate::preview::{convert, shrink};

/// Больше этого GIF не оживляем: он читается в память целиком.
const LIMIT: u64 = 256 << 20;
/// Больше этого точек в кадре — почти наверняка испорченный файл.
const MOST: usize = 50_000_000;

type Point = [u8; 4];

pub struct Gif {
    factory: IWICImagingFactory,
    decoder: IWICBitmapDecoder,
    pub size: [u32; 2],
    pub frames: u32,
    next: u32,
    canvas: Vec<Point>,
    /// Что сделать с прошлым кадром перед следующим.
    after: After,
}

enum After {
    Keep,
    Clear([usize; 4]),
    Restore(Vec<Point>),
}

impl Gif {
    pub fn open(factory: &IWICImagingFactory, path: &Path) -> Result<Self> {
        if path.metadata()?.len() > LIMIT {
            return Err(Error::empty());
        }
        // Файл не остаётся открытым: его можно удалить или переименовать, пока он показан.
        let bytes = std::fs::read(path)?;
        // SAFETY: поток хранит свою копию данных.
        unsafe {
            let stream = SHCreateMemStream(Some(&bytes)).ok_or_else(Error::empty)?;
            let options = WICDecodeMetadataCacheOnDemand;
            let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), options)?;
            let about = decoder.GetMetadataQueryReader()?;
            let side = |name| number(&about, name).filter(|side| *side > 0).ok_or_else(Error::empty);
            let size = [side(w!("/logscrdesc/Width"))?, side(w!("/logscrdesc/Height"))?];
            let points = size[0] as usize * size[1] as usize;
            if points > MOST {
                return Err(Error::empty());
            }
            let frames = decoder.GetFrameCount()?;
            let canvas = vec![[0; 4]; points];
            Ok(Self { factory: factory.clone(), decoder, size, frames, next: 0, canvas, after: After::Keep })
        }
    }

    /// Рисует следующий кадр поверх прошлых и говорит, сколько его показывать.
    pub fn step(&mut self) -> Result<Duration> {
        if self.next == 0 {
            self.canvas.fill([0; 4]);
            self.after = After::Keep;
        }
        let width = self.size[0] as usize;
        match std::mem::replace(&mut self.after, After::Keep) {
            After::Keep => {}
            After::Clear([x0, y0, x1, y1]) => {
                for y in y0..y1 {
                    self.canvas[y * width + x0..y * width + x1].fill([0; 4]);
                }
            }
            After::Restore(canvas) => self.canvas = canvas,
        }
        // SAFETY: размер буфера совпадает с размером кадра.
        unsafe {
            let frame = self.decoder.GetFrame(self.next)?;
            self.next = (self.next + 1) % self.frames.max(1);
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let about = frame.GetMetadataQueryReader().ok();
            let read = |name| about.as_ref().and_then(|about| number(about, name)).unwrap_or(0) as usize;
            let (left, top) = (read(w!("/imgdesc/Left")), read(w!("/imgdesc/Top")));
            let mut bytes = vec![0u8; w as usize * h as usize * 4];
            convert(&self.factory, &frame)?.CopyPixels(std::ptr::null(), w * 4, &mut bytes)?;

            // Кадр может выходить за край: лишнее отбрасываем.
            let x1 = (left + w as usize).min(width);
            let y1 = (top + h as usize).min(self.size[1] as usize);
            let (x0, y0) = (left.min(x1), top.min(y1));
            let old = (read(w!("/grctlext/Disposal")) == 3).then(|| self.canvas.clone());
            for (y, line) in (y0..y1).zip(bytes.as_chunks::<4>().0.chunks_exact(w as usize)) {
                for (to, from) in self.canvas[y * width + x0..y * width + x1].iter_mut().zip(line) {
                    if from[3] != 0 {
                        *to = *from;
                    }
                }
            }
            self.after = match old {
                Some(old) => After::Restore(old),
                None if read(w!("/grctlext/Disposal")) == 2 => After::Clear([x0, y0, x1, y1]),
                None => After::Keep,
            };
            // Как в браузерах: слишком короткая пауза значит «не указана».
            let delay = match read(w!("/grctlext/Delay")) {
                0 | 1 => 10,
                delay => delay,
            };
            Ok(Duration::from_millis(delay as u64 * 10))
        }
    }

    pub fn image(&self, limit: [u32; 2]) -> Result<ColorImage> {
        let [w, h] = self.size;
        let bytes = self.canvas.as_flattened();
        // SAFETY: в буфере ровно h строк по w точек.
        unsafe {
            let format = &GUID_WICPixelFormat32bppPRGBA;
            let bitmap = self.factory.CreateBitmapFromMemory(w, h, format, w * 4, bytes)?;
            shrink(&self.factory, &bitmap, limit)
        }
    }
}

/// Целое число из описания картинки.
fn number(about: &IWICMetadataQueryReader, name: PCWSTR) -> Option<u32> {
    // SAFETY: значение читается, только если его вид совпал.
    unsafe {
        let mut value = PROPVARIANT::default();
        about.GetMetadataByName(name, &mut value).ok()?;
        let inner = &value.Anonymous.Anonymous;
        match inner.vt {
            VT_UI1 => Some(inner.Anonymous.bVal.into()),
            VT_UI2 => Some(inner.Anonymous.uiVal.into()),
            _ => None,
        }
    }
}

struct Reel {
    frame: Mutex<Option<ColorImage>>,
    limit: Mutex<[u32; 2]>,
    stop: AtomicBool,
}

/// Идущая анимация. Останавливается, когда её убирают.
pub struct Film(Arc<Reel>);

impl Film {
    pub fn start(ctx: egui::Context, path: &Path, limit: [u32; 2]) -> Self {
        let reel = Arc::new(Reel { frame: Mutex::default(), limit: Mutex::new(limit), stop: AtomicBool::new(false) });
        let (path, shared) = (path.to_owned(), Arc::clone(&reel));
        std::thread::spawn(move || {
            // SAFETY: COM включается и выключается в этом же потоке, всё его убрано раньше.
            unsafe {
                let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                // Испорченный кадр просто останавливает анимацию на последнем целом.
                let _ = play(&ctx, &path, &shared);
                if com {
                    CoUninitialize();
                }
            }
        });
        Self(reel)
    }

    pub fn resize(&self, limit: [u32; 2]) {
        *self.0.limit.lock().unwrap() = limit;
    }

    pub fn take(&self) -> Option<ColorImage> {
        self.0.frame.lock().unwrap().take()
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

fn play(ctx: &egui::Context, path: &Path, reel: &Reel) -> Result<()> {
    // SAFETY: COM включён тем, кто вызвал.
    let factory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
    let mut gif = Gif::open(&factory, path)?;
    let mut due = Instant::now();
    loop {
        let delay = gif.step()?;
        let image = gif.image(*reel.limit.lock().unwrap())?;
        sleep_until(due, reel);
        // Свёрнутому окну кадры не нужны: ждём, пока заберут прошлый.
        while reel.frame.lock().unwrap().is_some() && !reel.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if reel.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        *reel.frame.lock().unwrap() = Some(image);
        ctx.request_repaint();
        // Отставшая анимация идёт дальше с этого места, а не догоняет рывком.
        due = (due + delay).max(Instant::now());
    }
}

fn sleep_until(due: Instant, reel: &Reel) {
    while !reel.stop.load(Ordering::Relaxed) {
        let left = due.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;
    use egui::Color32;

    /// GIF 4×2 из кадров: место, размер, цвет (0 красный, 1 синий, 2 прозрачный), что потом, пауза.
    pub fn sample(frames: &[([u8; 4], u8, u8, u8)]) -> Vec<u8> {
        let mut file = b"GIF89a\x04\0\x02\0\x91\0\0".to_vec();
        file.extend([255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0]);
        for &([x, y, w, h], color, disposal, delay) in frames {
            file.extend([0x21, 0xF9, 4, disposal << 2 | 1, delay, 0, 2, 0]);
            file.extend([0x2C, x, 0, y, 0, w, 0, h, 0, 0, 2]);
            // Перед каждой точкой — код очистки, поэтому длина кода не растёт.
            let codes = (0..w * h).flat_map(|_| [4, color]).chain([5]);
            let bits: Vec<u8> = codes.flat_map(|code| (0..3).map(move |bit| code >> bit & 1)).collect();
            let data: Vec<u8> =
                bits.chunks(8).map(|byte| byte.iter().rev().fold(0, |all, bit| all << 1 | bit)).collect();
            file.push(data.len() as u8);
            file.extend(data);
            file.push(0);
        }
        file.push(0x3B);
        file
    }

    #[test]
    fn puts_frames_together() {
        let folder = Folder::new("gif");
        let path = folder.0.join("a.gif");
        let all = [0, 0, 4, 2];
        let frames = [(all, 0, 1, 5), ([1, 0, 2, 1], 1, 2, 0), ([3, 1, 1, 1], 1, 3, 7), ([0, 0, 1, 1], 2, 1, 9)];
        std::fs::write(&path, sample(&frames)).unwrap();
        // SAFETY: COM в этом потоке остаётся включённым до его конца.
        let factory: IWICImagingFactory = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let mut gif = Gif::open(&factory, &path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!((gif.size, gif.frames), ([4, 2], 4));
        let mut shown = || {
            let delay = gif.step().unwrap().as_millis();
            let image = gif.image([100, 100]).unwrap();
            let letter = |c: &Color32| match *c {
                Color32::RED => 'к',
                Color32::BLUE => 'с',
                Color32::TRANSPARENT => '.',
                _ => '?',
            };
            (image.pixels().iter().map(letter).collect::<String>(), delay)
        };
        for _ in 0..2 {
            assert_eq!(shown(), ("кккккккк".into(), 50));
            assert_eq!(shown(), ("кссккккк".into(), 100));
            // Второй кадр после себя стирает своё место, третий возвращает как было.
            assert_eq!(shown(), ("к..кк".to_owned() + "ккс", 70));
            assert_eq!(shown(), ("к..ккккк".into(), 90));
        }
        assert_eq!(gif.image([2, 2]).unwrap().resolution(), [2, 1]);
    }

    #[test]
    fn film_moves_by_itself() {
        let folder = Folder::new("film");
        let path = folder.0.join("a.gif");
        let all = [0, 0, 4, 2];
        std::fs::write(&path, sample(&[(all, 0, 1, 3), (all, 1, 1, 3)])).unwrap();
        let film = Film::start(egui::Context::default(), &path, [9, 9]);
        let (start, mut colors) = (Instant::now(), vec![]);
        while colors.len() < 5 {
            assert!(start.elapsed() < Duration::from_secs(10));
            colors.extend(film.take().map(|image| image.pixels()[0]));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(colors[..4], [Color32::RED, Color32::BLUE, Color32::RED, Color32::BLUE]);
        assert!(start.elapsed() >= Duration::from_millis(110));
    }
}
