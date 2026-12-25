//! Значки файлов, как в Windows: достаются в фоне и только для видимых строк.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::Once;
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW,
    HBITMAP, ReleaseDC,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CopyImage, DestroyIcon, GetIconInfo, GetSystemMetrics, HICON, ICONINFO, IMAGE_ICON, SM_CXSMICON,
};

use crate::folder::Entry;

/// Сторона значка в точках egui.
pub const SIZE: f32 = 16.0;
/// Столько значков держим в памяти, потом начинаем заново.
const LIMIT: usize = 2000;

/// Чей значок нужен.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum IconId {
    Folder,
    /// Одинаковый у всех файлов с этим расширением.
    Kind(Box<str>),
    /// Свой у каждого: программы, ярлыки, диски.
    Own(PathBuf),
}

impl IconId {
    pub fn of(entry: &Entry, folder: &Path) -> Self {
        match entry.extension() {
            _ if entry.is_dir => Self::Folder,
            // Файл из облака не трогаем: чтение значка скачало бы его.
            "exe" | "lnk" | "ico" | "url" | "msc" | "cpl" | "scr" if !entry.in_cloud => {
                Self::Own(folder.join(&entry.name))
            }
            kind => Self::Kind(kind.into()),
        }
    }
}

struct Request {
    id: IconId,
    pixels: usize,
}

type Loaded = (IconId, usize, TextureHandle);

pub struct Icons {
    /// Быстрые значки по расширению и медленные из самих файлов: одни не ждут других.
    kinds: Sender<Request>,
    own: Sender<Request>,
    loaded: Receiver<Loaded>,
    /// `None` — значок уже запрошен, но ещё не готов.
    ready: HashMap<IconId, Option<TextureHandle>>,
    pixels: usize,
}

impl Icons {
    pub fn start(ctx: &egui::Context) -> Self {
        let (done, loaded) = channel();
        let worker = || {
            let (request, requests) = channel();
            let (ctx, done) = (ctx.clone(), done.clone());
            std::thread::spawn(move || work(&ctx, &requests, &done));
            request
        };
        Self { kinds: worker(), own: worker(), loaded, ready: HashMap::new(), pixels: 16 }
    }

    /// Готовый значок; если его ещё нет, просит загрузить.
    pub fn get(&mut self, id: &IconId) -> Option<&TextureHandle> {
        if !self.ready.contains_key(id) {
            let worker = if matches!(id, IconId::Own(_)) { &self.own } else { &self.kinds };
            let _ = worker.send(Request { id: id.clone(), pixels: self.pixels });
            self.ready.insert(id.clone(), None);
        }
        self.ready.get(id)?.as_ref()
    }

    /// Вызывается в начале кадра. При другом масштабе экрана значки нужны другого размера.
    pub fn receive(&mut self, scale: f32) {
        let pixels = (SIZE * scale).round().max(1.0) as usize;
        if pixels != self.pixels || self.ready.len() > LIMIT {
            self.pixels = pixels;
            self.ready.clear();
        }
        for (id, pixels, icon) in self.loaded.try_iter() {
            if pixels == self.pixels {
                self.ready.insert(id, Some(icon));
            }
        }
    }
}

fn work(ctx: &egui::Context, requests: &Receiver<Request>, done: &Sender<Loaded>) {
    // SAFETY: часть значков Windows достаёт через COM; поток живёт до конца программы.
    unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    while let Ok(first) = requests.recv() {
        for Request { id, pixels } in std::iter::once(first).chain(requests.try_iter()) {
            let image = find(&id, pixels)
                .unwrap_or_else(|| ColorImage::filled([pixels, pixels], Color32::TRANSPARENT));
            let icon = ctx.load_texture("icon", image, TextureOptions::NEAREST);
            if done.send((id, pixels, icon)).is_err() {
                return;
            }
        }
        ctx.request_repaint();
    }
}

pub fn find(id: &IconId, pixels: usize) -> Option<ColorImage> {
    // Самое первое обращение готовит в Windows общий список значков. Если в это время спросит
    // и другой поток, он получит отказ, поэтому первый раз проходит один.
    static READY: Once = Once::new();
    READY.call_once(|| drop(load("папка", FILE_ATTRIBUTE_DIRECTORY, true, pixels)));
    match id {
        IconId::Folder => load("папка", FILE_ATTRIBUTE_DIRECTORY, true, pixels),
        IconId::Kind(kind) => load(&format!("файл.{kind}"), FILE_ATTRIBUTE_NORMAL, true, pixels),
        IconId::Own(path) => {
            let path = path.to_string_lossy();
            load(&path, 0, false, pixels)
                .or_else(|| load(&path, FILE_ATTRIBUTE_NORMAL, true, pixels))
        }
    }
}

/// `by_name` — к диску не обращаться, судить только по имени и признакам.
fn load(name: &str, attributes: u32, by_name: bool, pixels: usize) -> Option<ColorImage> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut info = SHFILEINFOW::default();
    let side = pixels as i32;
    // SAFETY: имя завершено нулём, размер info указан верно; оба значка освобождаются здесь же.
    unsafe {
        // Маленький значок не растягиваем: крупный, если его уменьшить, чётче.
        let small = side <= GetSystemMetrics(SM_CXSMICON);
        let flags = SHGFI_ICON
            | if small { SHGFI_SMALLICON } else { SHGFI_LARGEICON }
            | if by_name { SHGFI_USEFILEATTRIBUTES } else { 0 };
        let size = size_of::<SHFILEINFOW>() as u32;
        if SHGetFileInfoW(name.as_ptr(), attributes, &mut info, size, flags) == 0
            || info.hIcon.is_null()
        {
            return None;
        }
        let icon: HICON = CopyImage(info.hIcon.cast(), IMAGE_ICON, side, side, 0).cast();
        DestroyIcon(info.hIcon);
        if icon.is_null() {
            return None;
        }
        let image = to_image(icon, pixels);
        DestroyIcon(icon);
        image
    }
}

fn to_image(icon: HICON, pixels: usize) -> Option<ColorImage> {
    let mut info = ICONINFO::default();
    // SAFETY: значок действителен, info — локальная переменная.
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return None;
    }
    let color = read_bitmap(info.hbmColor, [pixels; 2]);
    let mask = read_bitmap(info.hbmMask, [pixels; 2]);
    // SAFETY: GetIconInfo отдаёт копии картинок, освобождать их должны мы.
    unsafe {
        DeleteObject(info.hbmColor.cast());
        DeleteObject(info.hbmMask.cast());
    }
    let (color, mask) = (color?, mask?);
    // У старых значков прозрачность хранится только в маске: белое — прозрачно.
    let has_alpha = color.iter().any(|p| p >> 24 != 0);
    let image = color
        .iter()
        .zip(&mask)
        .map(|(p, m)| {
            let alpha = match has_alpha {
                true => (p >> 24) as u8,
                false if m & 0x00FF_FFFF == 0 => 255,
                false => 0,
            };
            Color32::from_rgba_unmultiplied((p >> 16) as u8, (p >> 8) as u8, *p as u8, alpha)
        })
        .collect();
    Some(ColorImage::new([pixels, pixels], image))
}

/// Картинка любого размера, которую отдала Windows.
pub fn picture(bitmap: HBITMAP) -> Option<ColorImage> {
    let mut about = BITMAP::default();
    // SAFETY: размер структуры указан верно.
    let known = unsafe { GetObjectW(bitmap.cast(), size_of::<BITMAP>() as i32, (&raw mut about).cast()) };
    let size = [about.bmWidth as usize, about.bmHeight.unsigned_abs() as usize];
    if known == 0 || size[0] * size[1] == 0 {
        return None;
    }
    let data = read_bitmap(bitmap, size)?;
    let parts = |p: &u32| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8];
    // Без прозрачности на её месте нули. С ней цвет обычно уже умножен на прозрачность,
    // и тогда он не бывает ярче неё.
    let solid = data.iter().all(|p| p >> 24 == 0);
    let multiplied = data.iter().map(parts).all(|[r, g, b, a]| r.max(g).max(b) <= a);
    let image = data
        .iter()
        .map(parts)
        .map(|[r, g, b, a]| match (solid, multiplied) {
            (true, _) => Color32::from_rgb(r, g, b),
            (_, true) => Color32::from_rgba_premultiplied(r, g, b, a),
            _ => Color32::from_rgba_unmultiplied(r, g, b, a),
        })
        .collect();
    Some(ColorImage::new(size, image))
}

fn read_bitmap(bitmap: HBITMAP, [width, height]: [usize; 2]) -> Option<Vec<u32>> {
    if bitmap.is_null() {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut data = vec![0u32; width * height];
    // SAFETY: в буфере ровно height строк по width точек, как указано в info.
    let lines = unsafe {
        let dc = GetDC(null_mut());
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            data.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(null_mut(), dc);
        lines
    };
    (lines as usize == height).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_icons_for_everything() {
        let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
        let ids = [
            IconId::Folder,
            IconId::Kind("txt".into()),
            IconId::Kind("такого нет".into()),
            IconId::Kind("".into()),
            IconId::Own(windir.join("explorer.exe")),
            IconId::Own(windir.join("нет такого.exe")),
        ];
        for id in ids {
            for side in [16, 24, 32] {
                let image = find(&id, side).unwrap();
                assert_eq!(image.resolution(), [side, side]);
                let visible = image.pixels().iter().filter(|p| p.a() > 0).count();
                assert!(visible > side * side / 5, "{id:?}: {visible}");
            }
        }
    }

    #[test]
    fn cloud_files_are_not_touched() {
        let entry = |attributes| Entry::new("a.EXE".into(), attributes, 1, 1);
        let folder = Path::new("C:\\x");
        assert_eq!(IconId::of(&entry(0), folder), IconId::Own("C:\\x\\a.EXE".into()));
        // FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        assert_eq!(IconId::of(&entry(0x40_0000), folder), IconId::Kind("exe".into()));
    }
}

#[cfg(test)]
mod start_tests {
    use super::*;

    /// Как при запуске программы: оба потока спрашивают Windows одновременно и впервые.
    #[test]
    #[ignore = "нужен свежий процесс: запускать отдельно"]
    fn first_icons_are_right() {
        let places = crate::places::places();
        let workers: Vec<_> = (0..2)
            .map(|n| {
                let paths: Vec<_> = places.iter().map(|p| p.path.clone()).collect();
                std::thread::spawn(move || {
                    // SAFETY: поток тут же заканчивается.
                    unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
                    let load_all = || -> Vec<_> {
                        match n {
                            0 => paths.iter().map(|p| find(&IconId::Own(p.clone()), 16)).collect(),
                            _ => ["txt", "jpg", "zip", "pdf"].map(|k| find(&IconId::Kind(k.into()), 16)).into(),
                        }
                    };
                    (load_all(), load_all())
                })
            })
            .collect();
        for worker in workers {
            let (first, second) = worker.join().unwrap();
            let same: Vec<bool> = first.iter().zip(&second).map(|(a, b)| a.is_some() && a == b).collect();
            assert!(same.iter().all(|s| *s), "{same:?}");
        }
    }
}
