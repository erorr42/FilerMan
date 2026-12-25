//! Миниатюры и крупные значки для вида плиткой. Делает их Windows, как и для Проводника,
//! в фоне и только для того, что сейчас видно.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use egui::{ColorImage, TextureHandle, TextureOptions};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY,
};
use windows_core::{Error, HRESULT, HSTRING};

use crate::folder::Entry;
use crate::icons::{self, IconId};

/// Наибольшая сторона миниатюры и сторона значка в точках egui.
pub const SIDE: f32 = 96.0;
const ICON: f32 = 64.0;
/// Столько памяти занимают готовые картинки, потом забываются давно не виденные.
const LIMIT: usize = 32 << 20;
const WORKERS: usize = 3;
const RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Key {
    /// Время и размер — чтобы изменённый файл получил новую миниатюру.
    File(PathBuf, u64, u64),
    Icon(IconId),
}

struct Request {
    key: Key,
    /// Файл, с которого взять картинку.
    path: PathBuf,
    pixels: [i32; 2],
}

#[derive(Default)]
struct Queue {
    /// То, что нужно сейчас, самое важное в конце.
    waiting: Vec<Request>,
    working: HashSet<Key>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type Loaded = (Key, [i32; 2], Result<TextureHandle, Miss>);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Miss {
    /// Для таких файлов миниатюр не бывает.
    Never,
    /// Файл занят или Windows не успела: стоит спросить ещё раз.
    NotNow,
}

struct Ready {
    /// `None` — миниатюры у файла нет.
    picture: Option<TextureHandle>,
    again: Option<Instant>,
    seen: u64,
}

pub struct Thumbs {
    shared: Arc<Shared>,
    loaded: (Sender<Loaded>, Receiver<Loaded>),
    ready: HashMap<Key, Ready>,
    /// Чего не хватило в этом кадре.
    missing: Vec<Request>,
    pixels: [i32; 2],
    frame: u64,
    started: bool,
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.shared.queue().closed = true;
        self.shared.wake.notify_all();
    }
}

impl Thumbs {
    pub fn new() -> Self {
        Self {
            shared: Arc::default(),
            loaded: channel(),
            ready: HashMap::new(),
            missing: Vec::new(),
            pixels: [0; 2],
            frame: 0,
            started: false,
        }
    }

    /// Вызывается в начале кадра.
    pub fn receive(&mut self, scale: f32) {
        self.frame += 1;
        let pixels = [SIDE, ICON].map(|side| (side * scale).round().max(1.0) as i32);
        if pixels != self.pixels {
            self.pixels = pixels;
            self.ready.clear();
        }
        for (key, pixels, picture) in self.loaded.1.try_iter() {
            if pixels == self.pixels {
                let again = (picture.as_ref().err() == Some(&Miss::NotNow)).then(|| Instant::now() + RETRY);
                self.ready.insert(key, Ready { picture: picture.ok(), again, seen: self.frame });
            }
        }
        let bytes = |ready: &Ready| ready.picture.as_ref().map_or(0, |picture| picture.byte_size());
        let mut total: usize = self.ready.values().map(bytes).sum();
        if total > LIMIT {
            let mut old: Vec<_> = self.ready.iter().map(|(key, ready)| (ready.seen, key.clone())).collect();
            old.sort_unstable_by_key(|(seen, _)| *seen);
            // Нарисованное в прошлом кадре, скорее всего, понадобится и в этом.
            for (_, key) in old.into_iter().filter(|(seen, _)| seen + 2 < self.frame) {
                if total <= LIMIT / 2 {
                    break;
                }
                total -= self.ready.remove(&key).as_ref().map_or(0, bytes);
            }
        }
    }

    /// Миниатюра, а пока её нет или быть не может — крупный значок.
    pub fn get(&mut self, entry: &Entry, folder: &Path) -> Option<TextureHandle> {
        let path = folder.join(&entry.name);
        // Файл из облака не трогаем: ради миниатюры его пришлось бы скачать.
        if !entry.is_dir && !entry.in_cloud {
            let key = Key::File(path.clone(), entry.modified, entry.size);
            if let Some(picture) = self.find(key, &path) {
                return Some(picture);
            }
        }
        let id = IconId::of(entry, folder);
        // У открытой папки значок может быть особым, а нужен обычный.
        let path = if id == IconId::Folder { std::env::var_os("WINDIR").map_or(path, PathBuf::from) } else { path };
        self.find(Key::Icon(id), &path)
    }

    fn find(&mut self, key: Key, path: &Path) -> Option<TextureHandle> {
        if let Some(ready) = self.ready.get_mut(&key) {
            ready.seen = self.frame;
            if ready.again.is_none_or(|at| at > Instant::now()) {
                return ready.picture.clone();
            }
        }
        if !self.missing.iter().any(|request| request.key == key) {
            self.missing.push(Request { key, path: path.to_owned(), pixels: self.pixels });
        }
        None
    }

    /// Вызывается в конце кадра: то, что уже прокрутили мимо, больше не готовится.
    pub fn send(&mut self, ctx: &egui::Context) {
        let mut missing = std::mem::take(&mut self.missing);
        if missing.is_empty() && !self.started {
            return;
        }
        if !self.started {
            self.started = true;
            for _ in 0..WORKERS {
                let (shared, done, ctx) = (Arc::clone(&self.shared), self.loaded.0.clone(), ctx.clone());
                std::thread::spawn(move || work(&shared, &done, &ctx));
            }
        }
        // Значки готовятся первыми: они быстрые, и плитки сразу не пустые.
        missing.reverse();
        missing.sort_by_key(|request| matches!(request.key, Key::Icon(_)));
        let mut queue = self.shared.queue();
        missing.retain(|request| !queue.working.contains(&request.key));
        let any = !missing.is_empty();
        queue.waiting = missing;
        drop(queue);
        if any {
            self.shared.wake.notify_all();
        }
    }

    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        let queue = self.shared.queue();
        !queue.waiting.is_empty() || !queue.working.is_empty()
    }
}

fn work(shared: &Shared, done: &Sender<Loaded>, ctx: &egui::Context) {
    // SAFETY: миниатюры Windows достаёт через COM; поток живёт до конца программы.
    unsafe { _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    loop {
        let request = {
            let idle = |queue: &mut Queue| queue.waiting.is_empty() && !queue.closed;
            let queue = shared.wake.wait_while(shared.queue(), idle);
            let mut queue = queue.unwrap_or_else(PoisonError::into_inner);
            if queue.closed {
                return;
            }
            let Some(request) = queue.waiting.pop() else { continue };
            queue.working.insert(request.key.clone());
            request
        };
        let image = match &request.key {
            Key::File(..) => load(&request.path, request.pixels[0], SIIGBF_THUMBNAILONLY),
            Key::Icon(id) => load(&request.path, request.pixels[1], SIIGBF_ICONONLY)
                .or_else(|miss| icons::find(id, request.pixels[1].min(32) as usize).ok_or(miss)),
        };
        let picture = image.map(|image| ctx.load_texture("thumb", image, TextureOptions::NEAREST));
        let sent = done.send((request.key.clone(), request.pixels, picture));
        shared.queue().working.remove(&request.key);
        if sent.is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn load(path: &Path, side: i32, kind: SIIGBF) -> Result<ColorImage, Miss> {
    const NO_THUMBNAIL: HRESULT = HRESULT(0x8004_B200_u32 as i32);
    let miss = |error: Error| if error.code() == NO_THUMBNAIL { Miss::Never } else { Miss::NotNow };
    // SAFETY: картинка от Windows освобождается один раз, после копирования.
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).map_err(miss)?;
        let bitmap = item.GetImage(SIZE { cx: side, cy: side }, kind).map_err(miss)?;
        let image = icons::picture(bitmap.0.cast());
        let _ = DeleteObject(bitmap.into());
        image.ok_or(Miss::NotNow)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    /// Картинка BMP: сверху красная, снизу синяя.
    pub fn bmp(w: i32, h: i32) -> Vec<u8> {
        let size = (w * h * 4) as u32;
        let mut file = b"BM".to_vec();
        for n in [54 + size, 0, 54, 40, w as u32, h as u32, 1 | 32 << 16, 0, size, 0, 0, 0, 0] {
            file.extend(n.to_le_bytes());
        }
        // Строки в BMP идут снизу вверх.
        for y in 0..h {
            let pixel = if y < h / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            (0..w).for_each(|_| file.extend(pixel));
        }
        file
    }

    #[test]
    fn windows_makes_thumbnails_and_icons() {
        let folder = Folder::new("thumbs");
        std::fs::write(folder.0.join("флаг.bmp"), bmp(400, 200)).unwrap();
        folder.file("записка.txt", 5);
        let path = |name: &str| folder.0.join(name);
        let run = || {
            // SAFETY: поток тут же заканчивается.
            unsafe { _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let image = load(&path("флаг.bmp"), 96, SIIGBF_THUMBNAILONLY).unwrap();
            assert_eq!(image.resolution(), [96, 48]);
            let at = |x: usize, y: usize| image[(x, y)].to_array();
            assert!(at(48, 8)[0] > 240 && at(48, 8)[2] < 15, "сверху красное: {:?}", at(48, 8));
            assert!(at(48, 40)[2] > 240 && at(48, 40)[0] < 15, "снизу синее: {:?}", at(48, 40));
            assert_eq!(at(48, 8)[3], 255);
            assert!(load(&path("записка.txt"), 96, SIIGBF_THUMBNAILONLY).err() == Some(Miss::Never));
            assert!(load(&path("нет.bmp"), 96, SIIGBF_THUMBNAILONLY).err() == Some(Miss::NotNow));
            for name in ["записка.txt", ""] {
                let icon = load(&path(name), 64, SIIGBF_ICONONLY).unwrap();
                assert_eq!(icon.resolution(), [64, 64]);
                // Углы прозрачны, середина нет, цвета не ярче своей прозрачности.
                assert_eq!(icon[(0, 0)].a(), 0);
                assert!(icon.pixels().iter().filter(|p| p.a() == 255).count() > 800);
                assert!(icon.pixels().iter().all(|p| p.r().max(p.g()).max(p.b()) <= p.a()));
            }
        };
        std::thread::scope(|scope| scope.spawn(run).join().unwrap());
    }

    /// Сколько ждать миниатюр: FILER_SHOT — папка с картинками.
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn thumb_speed() {
        let folder = std::path::absolute(std::env::var("FILER_SHOT").unwrap()).unwrap();
        std::thread::scope(|scope| {
            let files: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
            for part in files.chunks(files.len().div_ceil(WORKERS)) {
                let part = part.to_vec();
                scope.spawn(move || {
                    // SAFETY: поток тут же заканчивается.
                    unsafe { _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                    for path in part {
                        let start = std::time::Instant::now();
                        let item: windows_core::Result<IShellItemImageFactory> =
                            unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) };
                        let image = item.and_then(|item| unsafe { item.GetImage(SIZE { cx: 96, cy: 96 }, SIIGBF_THUMBNAILONLY) });
                        let what = image.map(|bitmap| icons::picture(bitmap.0.cast()).map(|image| image.resolution()));
                        eprintln!("{:?} {what:?} {:?}", path.file_name().unwrap(), start.elapsed());
                    }
                });
            }
        });
    }

    #[test]
    fn forgets_old_pictures() {
        let ctx = egui::Context::default();
        let mut thumbs = Thumbs::new();
        thumbs.receive(1.0);
        let big = ctx.load_texture("t", ColorImage::filled([1024, 1024], egui::Color32::RED), TextureOptions::NEAREST);
        for n in 0..12 {
            let key = Key::File("C:\\а".into(), n, 0);
            thumbs.ready.insert(key, Ready { picture: Some(big.clone()), again: None, seen: n });
        }
        thumbs.frame = 11;
        thumbs.receive(1.0);
        let mut left: Vec<u64> = thumbs.ready.values().map(|ready| ready.seen).collect();
        left.sort_unstable();
        assert_eq!(left, [8, 9, 10, 11]);
    }
}
