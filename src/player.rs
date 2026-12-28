//! Видео и музыка средствами самой Windows (Media Foundation). Всё происходит в своём потоке:
//! окно только забирает готовые кадры и отдаёт приказы.

use std::ffi::{CStr, c_void};
use std::mem::transmute;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage};
use windows::Win32::Foundation::{HMODULE, RECT, S_OK};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapCacheOnDemand,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFByteStream, IMFDXGIDeviceManager, IMFMediaEngine,
    IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
    MF_MEDIA_ENGINE_AUDIOONLY, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DXGI_MANAGER,
    MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_FORCEMUTE, MF_MEDIA_ENGINE_READY_HAVE_CURRENT_DATA,
    MF_MEDIA_ENGINE_READY_HAVE_METADATA, MF_MEDIA_ENGINE_SYNCHRONOUS_CLOSE, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION, MFSTARTUP_FULL,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, STGM_READ,
    STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
use windows::core::{BSTR, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, Result, w};
use windows_core::implement;

use crate::lang::Text;

const NO_CODEC: Text = Text(
    "Не получается воспроизвести: файл повреждён, или в Windows нет нужного кодека",
    "Cannot play this: the file is damaged, or Windows does not have the codec",
);
const NO_MEDIA: Text = Text(
    "В этой Windows нет средств для видео и музыки. Их добавляет Media Feature Pack",
    "This Windows has no support for video and music. The Media Feature Pack adds it",
);
/// Меньше этого маленькое видео растягивается, больше — было бы мутно.
const STRETCH: f64 = 2.0;

/// Что сейчас происходит с файлом.
#[derive(Clone, Default, Debug)]
pub struct State {
    load: u64,
    /// Известны длина и размер кадра.
    pub ready: bool,
    pub failed: Option<Text>,
    pub playing: bool,
    pub ended: bool,
    pub time: f64,
    /// 0, если длина неизвестна.
    pub length: f64,
    pub video: bool,
    pub full: [u32; 2],
}

enum Order {
    Load { load: u64, path: PathBuf, music: bool },
    Stop,
    Play(bool),
    Seek(f64),
    Volume(f64),
    Resize([u32; 2]),
    /// Событие проигрывателя Windows.
    Event { load: u64, failed: bool },
    Quit,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    frame: Mutex<Option<ColorImage>>,
}

pub struct Player {
    orders: Sender<Order>,
    shared: Arc<Shared>,
}

impl Player {
    pub fn start(ctx: egui::Context, volume: f32) -> Self {
        let (orders, inbox) = channel();
        let shared = Arc::new(Shared::default());
        let (events, to) = (orders.clone(), Arc::clone(&shared));
        std::thread::spawn(move || {
            // SAFETY: COM включается и выключается в этом же потоке, всё его убрано раньше.
            unsafe {
                let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                work(&ctx, &inbox, events, &to);
                if com {
                    CoUninitialize();
                }
            }
        });
        let player = Self { orders, shared };
        player.volume(volume);
        player
    }

    fn send(&self, order: Order) {
        // Поток живёт, пока жив проигрыватель; если он упал, просмотр просто молчит.
        let _ = self.orders.send(order);
    }

    pub fn load(&self, path: &Path, music: bool) {
        let mut state = self.shared.state.lock().unwrap();
        let load = state.load + 1;
        *state = State { load, ..State::default() };
        *self.shared.frame.lock().unwrap() = None;
        self.send(Order::Load { load, path: path.to_owned(), music });
    }

    pub fn stop(&self) {
        let mut state = self.shared.state.lock().unwrap();
        *state = State { load: state.load + 1, ..State::default() };
        *self.shared.frame.lock().unwrap() = None;
        self.send(Order::Stop);
    }

    pub fn play(&self, on: bool) {
        self.shared.state.lock().unwrap().playing = on;
        self.send(Order::Play(on));
    }

    pub fn seek(&self, time: f64) {
        let mut state = self.shared.state.lock().unwrap();
        // На экране ползунок сразу на новом месте, даже если файл ещё ищет его.
        state.time = time.clamp(0.0, state.length);
        state.ended = false;
        self.send(Order::Seek(state.time));
    }

    /// Громкость на слух растёт неравномерно, поэтому квадрат.
    pub fn volume(&self, volume: f32) {
        self.send(Order::Volume(f64::from(volume * volume)));
    }

    pub fn resize(&self, limit: [u32; 2]) {
        self.send(Order::Resize(limit));
    }

    pub fn state(&self) -> State {
        self.shared.state.lock().unwrap().clone()
    }

    pub fn take(&self) -> Option<ColorImage> {
        self.shared.frame.lock().unwrap().take()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.send(Order::Quit);
    }
}

/// Функции Windows, которых может не быть: в выпусках «N» нет Media Foundation, и обычная
/// привязка не дала бы программе запуститься. Заодно запуск не ждёт лишних библиотек.
struct Library {
    shutdown: unsafe extern "system" fn() -> HRESULT,
    attributes: unsafe extern "system" fn(*mut Option<IMFAttributes>, u32) -> HRESULT,
    manager: unsafe extern "system" fn(*mut u32, *mut Option<IMFDXGIDeviceManager>) -> HRESULT,
    stream: unsafe extern "system" fn(*mut c_void, *mut Option<IMFByteStream>) -> HRESULT,
}

pub fn function(library: PCWSTR, name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
    // SAFETY: имена завершены нулём, библиотека ищется только в папке Windows.
    unsafe {
        let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        GetProcAddress(library, PCSTR(name.as_ptr().cast()))
    }
}

impl Library {
    fn open() -> Option<Self> {
        let get = |name| function(w!("mfplat.dll"), name);
        type Plain = unsafe extern "system" fn() -> isize;
        // SAFETY: виды функций взяты из описания Windows.
        unsafe {
            let library = Self {
                shutdown: transmute::<Plain, unsafe extern "system" fn() -> HRESULT>(get(c"MFShutdown")?),
                attributes: transmute::<Plain, unsafe extern "system" fn(*mut Option<IMFAttributes>, u32) -> HRESULT>(
                    get(c"MFCreateAttributes")?,
                ),
                manager: transmute::<
                    Plain,
                    unsafe extern "system" fn(*mut u32, *mut Option<IMFDXGIDeviceManager>) -> HRESULT,
                >(get(c"MFCreateDXGIDeviceManager")?),
                stream: transmute::<
                    Plain,
                    unsafe extern "system" fn(*mut c_void, *mut Option<IMFByteStream>) -> HRESULT,
                >(get(c"MFCreateMFByteStreamOnStream")?),
            };
            let start = transmute::<Plain, unsafe extern "system" fn(u32, u32) -> HRESULT>(get(c"MFStartup")?);
            start(MF_VERSION, MFSTARTUP_FULL).is_ok().then_some(library)
        }
    }
}

/// Видеокарта: распаковывает видео и уменьшает кадр.
struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
    /// Куда рисуется кадр и откуда его читает процессор.
    target: Option<([u32; 2], ID3D11Texture2D, ID3D11Texture2D)>,
}

pub type CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    D3D_DRIVER_TYPE,
    HMODULE,
    u32,
    *const i32,
    u32,
    u32,
    *mut Option<ID3D11Device>,
    *mut i32,
    *mut Option<ID3D11DeviceContext>,
) -> HRESULT;

impl Gpu {
    fn open(library: &Library) -> Option<Self> {
        // SAFETY: вид функции взят из описания Windows, указатели ведут на свои переменные.
        unsafe {
            let create = function(w!("d3d11.dll"), c"D3D11CreateDevice")?;
            let create = transmute::<unsafe extern "system" fn() -> isize, CreateDevice>(create);
            let (mut device, mut context) = (None, None);
            let flags = (D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).0;
            let (kind, sdk) = (D3D_DRIVER_TYPE_HARDWARE, D3D11_SDK_VERSION);
            let none = HMODULE::default();
            create(null_mut(), kind, none, flags, null(), 0, sdk, &mut device, null_mut(), &mut context)
                .ok()
                .ok()?;
            let (device, context) = (device?, context?);
            // Видеокартой одновременно пользуются и потоки Windows.
            let _ = device.cast::<ID3D11Multithread>().ok()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            (library.manager)(&mut token, &mut manager).ok().ok()?;
            let manager = manager?;
            manager.ResetDevice(&device, token).ok()?;
            Some(Self { device, context, manager, target: None })
        }
    }

    fn frame(&mut self, engine: &IMFMediaEngine, size: [u32; 2]) -> Result<ColorImage> {
        // SAFETY: размеры текстур совпадают, а строки читаются в границах, данных Windows.
        unsafe {
            if self.target.as_ref().is_none_or(|(old, ..)| *old != size) {
                let mut about = D3D11_TEXTURE2D_DESC {
                    Width: size[0],
                    Height: size[1],
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    ..Default::default()
                };
                let (mut near, mut far) = (None, None);
                self.device.CreateTexture2D(&about, None, Some(&mut near))?;
                about.Usage = D3D11_USAGE_STAGING;
                about.BindFlags = 0;
                about.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                self.device.CreateTexture2D(&about, None, Some(&mut far))?;
                self.target = near.zip(far).map(|(near, far)| (size, near, far));
            }
            let Some((_, near, far)) = &self.target else { return Err(windows::core::Error::empty()) };
            engine.TransferVideoFrame(near, None, &whole(size), None)?;
            self.context.CopyResource(far, near);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(far, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let (w, h) = (size[0] as usize, size[1] as usize);
            let mut pixels = Vec::with_capacity(w * h);
            for y in 0..h {
                let line = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
                pixels.extend(std::slice::from_raw_parts(line.cast::<[u8; 4]>(), w).iter().map(opaque));
            }
            self.context.Unmap(far, 0);
            Ok(ColorImage::new([w, h], pixels))
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.target = None;
        // SAFETY: видеокартой больше никто не пользуется; без этого память она вернёт нескоро.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
            if let Ok(device) = self.device.cast::<IDXGIDevice3>() {
                device.Trim();
            }
        }
    }
}

/// То же без видеокарты: медленнее, но работает везде.
fn slow_frame(engine: &IMFMediaEngine, size: [u32; 2]) -> Result<ColorImage> {
    // SAFETY: размер буфера совпадает с размером картинки.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let format = &GUID_WICPixelFormat32bppBGRA;
        let bitmap = factory.CreateBitmap(size[0], size[1], format, WICBitmapCacheOnDemand)?;
        engine.TransferVideoFrame(&bitmap, None, &whole(size), None)?;
        let mut bytes = vec![0u8; size[0] as usize * size[1] as usize * 4];
        bitmap.CopyPixels(null(), size[0] * 4, &mut bytes)?;
        let pixels = bytes.as_chunks::<4>().0.iter().map(opaque).collect();
        Ok(ColorImage::new(size.map(|side| side as usize), pixels))
    }
}

fn whole([w, h]: [u32; 2]) -> RECT {
    RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }
}

fn opaque(&[b, g, r, _]: &[u8; 4]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

#[implement(IMFMediaEngineNotify)]
struct Listener {
    load: u64,
    orders: Sender<Order>,
}

impl IMFMediaEngineNotify_Impl for Listener_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        // Спрашивать проигрыватель отсюда нельзя: он может ждать нас.
        let failed = event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32;
        let _ = self.orders.send(Order::Event { load: self.load, failed });
        Ok(())
    }
}

/// Открытый файл.
struct Playing {
    load: u64,
    engine: IMFMediaEngine,
    path: PathBuf,
    music: bool,
    /// Куда перемотать, когда закончится прошлая перемотка.
    seek: Option<f64>,
    /// До этого времени ждём кадр, даже если стоит пауза.
    until: Instant,
    /// Кадр нужен заново: сменился размер окна.
    again: bool,
}

impl Drop for Playing {
    fn drop(&mut self) {
        // SAFETY: проигрыватель создан здесь и больше не используется.
        unsafe { _ = self.engine.Shutdown() };
    }
}

fn open(
    library: &Library,
    gpu: Option<&Gpu>,
    events: &Sender<Order>,
    load: u64,
    path: &Path,
    music: bool,
) -> Result<Playing> {
    // SAFETY: COM включён, указатели ведут на свои переменные.
    unsafe {
        let mut attributes = None;
        (library.attributes)(&mut attributes, 4).ok()?;
        let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
        let listener: IMFMediaEngineNotify = Listener { load, orders: events.clone() }.into();
        attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &listener)?;
        attributes.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
        // Закрытие дожидается конца, иначе память видеокарты освобождалась бы не вся.
        attributes.SetUINT32(&MF_MEDIA_ENGINE_SYNCHRONOUS_CLOSE, 1)?;
        if let Some(gpu) = gpu {
            attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &gpu.manager)?;
        }
        let factory: IMFMediaEngineClassFactory =
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
        let mut flags = if music { MF_MEDIA_ENGINE_AUDIOONLY.0 } else { 0 };
        if cfg!(test) {
            flags |= MF_MEDIA_ENGINE_FORCEMUTE.0;
        }
        let engine = factory.CreateInstance(flags as u32, &attributes)?;
        let until = Instant::now();
        let playing = Playing { load, engine, path: path.to_owned(), music, seek: None, until, again: false };

        // Свой поток вместо пути: файл можно удалить и переименовать, пока он играет, и в имени
        // могут быть любые знаки. По имени Windows узнаёт только вид файла.
        let mode = STGM_READ.0 | STGM_SHARE_DENY_NONE.0;
        let file = SHCreateStreamOnFileEx(&HSTRING::from(path.as_os_str()), mode, 0, false, None)?;
        let mut stream = None;
        (library.stream)(file.as_raw(), &mut stream).ok()?;
        let extension = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        let stream = stream.ok_or_else(windows::core::Error::empty)?;
        let name = BSTR::from(format!("file.{extension}"));
        playing.engine.cast::<IMFMediaEngineEx>()?.SetSourceFromByteStream(&stream, &name)?;
        Ok(playing)
    }
}

/// Размер кадра на экране: вписан в `limit` с настоящими пропорциями.
fn fit([w, h]: [u32; 2], limit: [u32; 2]) -> [u32; 2] {
    let [w, h] = [w, h].map(|side| f64::from(side.max(1)));
    let scale = (f64::from(limit[0]) / w).min(f64::from(limit[1]) / h).min(STRETCH);
    [w, h].map(|side| ((side * scale).round() as u32).max(1))
}

/// # Safety
/// В этом потоке должен быть включён COM.
unsafe fn work(ctx: &egui::Context, inbox: &Receiver<Order>, events: Sender<Order>, shared: &Shared) {
    let mut library: Option<Library> = None;
    let mut gpu: Option<Gpu> = None;
    let mut no_gpu = false;
    let mut now: Option<Playing> = None;
    let mut volume = 1.0;
    let mut limit = [1, 1];
    'work: loop {
        let mut orders = Vec::new();
        // SAFETY: проигрыватель открыт.
        let wait = now.as_ref().and_then(|p| unsafe {
            let playing = !p.engine.IsPaused().as_bool() && !p.engine.IsEnded().as_bool();
            let lively = playing || p.seek.is_some() || p.again || p.until > Instant::now();
            lively.then_some(Duration::from_millis(if p.music { 30 } else { 3 }))
        });
        match wait {
            Some(wait) => std::thread::sleep(wait),
            None => match inbox.recv() {
                Ok(order) => orders.push(order),
                Err(_) => break,
            },
        }
        orders.extend(inbox.try_iter());

        // Прошлые файлы, если их листали быстро, открывать уже незачем.
        let last = orders.iter().rposition(|o| matches!(o, Order::Load { .. } | Order::Stop));
        for (i, order) in orders.into_iter().enumerate() {
            let old = last.is_some_and(|last| i < last);
            // SAFETY: проигрыватель открыт; ошибки управления приходят событием.
            unsafe {
                match order {
                    Order::Quit => break 'work,
                    Order::Volume(to) => {
                        volume = to;
                        now.iter().for_each(|p| _ = p.engine.SetVolume(volume));
                    }
                    Order::Resize(to) => {
                        limit = to;
                        now.iter_mut().for_each(|p| p.again = true);
                    }
                    _ if old => {}
                    Order::Stop => now = None,
                    Order::Load { load, path, music } => {
                        // Старый файл закрывается раньше, чем открывается новый.
                        drop(now.take());
                        if library.is_none() {
                            library = Library::open();
                        }
                        let Some(library) = &library else {
                            fail(ctx, shared, load, NO_MEDIA);
                            continue;
                        };
                        if gpu.is_none() && !music && !no_gpu {
                            gpu = Gpu::open(library);
                            no_gpu = gpu.is_none();
                        }
                        match open(library, gpu.as_ref(), &events, load, &path, music) {
                            Ok(p) => {
                                let _ = p.engine.SetVolume(volume);
                                let _ = p.engine.Play();
                                now = Some(p);
                            }
                            Err(_) => fail(ctx, shared, load, NO_CODEC),
                        }
                    }
                    Order::Play(on) => {
                        if let Some(p) = &mut now {
                            if on && p.engine.IsEnded().as_bool() {
                                p.seek = Some(0.0);
                            }
                            let _ = if on { p.engine.Play() } else { p.engine.Pause() };
                        }
                    }
                    Order::Seek(to) => now.iter_mut().for_each(|p| p.seek = Some(to)),
                    Order::Event { load, failed } => {
                        if failed && now.as_ref().is_some_and(|p| p.load == load) {
                            now = None;
                            fail(ctx, shared, load, NO_CODEC);
                        }
                    }
                }
            }
        }

        let Some(p) = &mut now else { continue };
        // SAFETY: проигрыватель открыт.
        let lost = unsafe {
            if p.engine.GetReadyState() < MF_MEDIA_ENGINE_READY_HAVE_METADATA.0 as u16 {
                continue;
            }
            if !p.engine.IsSeeking().as_bool()
                && let Some(to) = p.seek.take()
            {
                let _ = p.engine.SetCurrentTime(to);
                p.until = Instant::now() + Duration::from_secs(2);
            }
            let full = tell(ctx, shared, p);
            full.is_some_and(|full| draw(ctx, shared, p, gpu.as_mut(), fit(full, limit)).is_err())
        };
        if lost && gpu.is_some() {
            // Видеокарта подвела (например, обновился драйвер): продолжаем без неё.
            (gpu, no_gpu) = (None, true);
            // SAFETY: проигрыватель открыт.
            let time = unsafe { p.engine.GetCurrentTime() };
            let (load, path, music) = (p.load, p.path.clone(), p.music);
            let _ = events.send(Order::Load { load, path, music });
            let _ = events.send(Order::Seek(time));
        }
    }
    drop(now);
    drop(gpu);
    if let Some(library) = library {
        // SAFETY: всё созданное уже закрыто.
        unsafe { _ = (library.shutdown)() };
    }
}

fn fail(ctx: &egui::Context, shared: &Shared, load: u64, why: Text) {
    let mut state = shared.state.lock().unwrap();
    if state.load == load {
        state.failed = Some(why);
        state.playing = false;
        ctx.request_repaint();
    }
}

/// Рассказывает окну, что происходит. Возвращает размер видео, если оно есть.
///
/// # Safety
/// Проигрыватель должен знать, что за файл открыт.
unsafe fn tell(ctx: &egui::Context, shared: &Shared, p: &Playing) -> Option<[u32; 2]> {
    // SAFETY: условие функции, указатели ведут на свои переменные.
    unsafe {
        let video = !p.music && p.engine.HasVideo().as_bool();
        let (mut w, mut h, mut x, mut y) = (0, 0, 0, 0);
        if video {
            let _ = p.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h));
            let _ = p.engine.GetVideoAspectRatio(Some(&mut x), Some(&mut y));
        }
        let ended = p.engine.IsEnded().as_bool();
        let playing = !p.engine.IsPaused().as_bool() && !ended;
        let length = p.engine.GetDuration();
        let mut state = shared.state.lock().unwrap();
        if state.load != p.load {
            return None;
        }
        let changed = !state.ready || state.playing != playing || state.ended != ended;
        state.ready = true;
        (state.playing, state.ended, state.video) = (playing, ended, video);
        state.length = if length.is_finite() { length } else { 0.0 };
        state.full = [w, h];
        if p.seek.is_none() && !p.engine.IsSeeking().as_bool() {
            state.time = p.engine.GetCurrentTime();
        }
        drop(state);
        if changed {
            ctx.request_repaint();
        }
        // Точки видео бывают не квадратными: верим пропорциям.
        let height = if x > 0 && y > 0 { (f64::from(w) * f64::from(y) / f64::from(x)).round() as u32 } else { h };
        (w > 0 && h > 0).then_some([w, height])
    }
}

/// Отдаёт окну новый кадр, если он есть.
///
/// # Safety
/// Проигрыватель должен знать, что за файл открыт.
unsafe fn draw(
    ctx: &egui::Context,
    shared: &Shared,
    p: &mut Playing,
    gpu: Option<&mut Gpu>,
    size: [u32; 2],
) -> Result<()> {
    // SAFETY: условие функции. Ответ нужен точный: S_FALSE значит «нового кадра нет».
    let fresh = unsafe {
        let mut time = 0;
        (Interface::vtable(&p.engine).OnVideoStreamTick)(p.engine.as_raw(), &mut time) == S_OK
    };
    // SAFETY: условие функции.
    let any = unsafe { p.engine.GetReadyState() } >= MF_MEDIA_ENGINE_READY_HAVE_CURRENT_DATA.0 as u16;
    if !fresh && !(p.again && any) {
        return Ok(());
    }
    if fresh {
        p.until = Instant::now();
    }
    p.again = false;
    let image = match gpu {
        Some(gpu) => gpu.frame(&p.engine, size)?,
        None => slow_frame(&p.engine, size)?,
    };
    let state = shared.state.lock().unwrap();
    if state.load == p.load {
        *shared.frame.lock().unwrap() = Some(image);
        ctx.request_repaint();
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut all = name.to_vec();
        all.extend((data.len() as u32).to_le_bytes());
        all.extend(data);
        all.resize(all.len().next_multiple_of(2), 0);
        all
    }

    fn numbers(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_le_bytes()).collect()
    }

    /// Тишина в WAV.
    pub fn wav(seconds: u32) -> Vec<u8> {
        let format = numbers(&[1 | 1 << 16, 8000, 16000, 2 | 16 << 16]);
        let sound = vec![0; seconds as usize * 16000];
        let body = [b"WAVE".to_vec(), chunk(b"fmt ", &format), chunk(b"data", &sound)].concat();
        chunk(b"RIFF", &body)
    }

    /// Видео без сжатия, 10 кадров в секунду: первая половина красная, вторая синяя.
    pub fn avi(w: u32, h: u32, frames: u32) -> Vec<u8> {
        let bytes = (w * 3).next_multiple_of(4) * h;
        let list = |name: &[u8; 4], body: &[u8]| chunk(b"LIST", &[name, body].concat());
        let main = numbers(&[100_000, bytes * 10, 0, 0x10, frames, 0, 1, bytes, w, h, 0, 0, 0, 0]);
        let mut stream = b"vidsDIB ".to_vec();
        stream.extend(numbers(&[0, 0, 0, 1, 10, 0, frames, bytes, u32::MAX, 0, 0, w | h << 16]));
        let format = numbers(&[40, w, h, 1 | 24 << 16, 0, bytes, 0, 0, 0, 0]);
        let stream = list(b"strl", &[chunk(b"strh", &stream), chunk(b"strf", &format)].concat());
        let head = list(b"hdrl", &[chunk(b"avih", &main), stream].concat());
        let (mut movie, mut index) = (vec![], vec![]);
        for i in 0..frames {
            index.extend(b"00db");
            index.extend(numbers(&[0x10, 4 + movie.len() as u32, bytes]));
            let color = if i < frames / 2 { [0, 0, 255] } else { [255, 0, 0] };
            movie.extend(chunk(b"00db", &color.repeat(bytes as usize / 3 + 1)[..bytes as usize]));
        }
        let body = [b"AVI ".to_vec(), head, list(b"movi", &movie), chunk(b"idx1", &index)].concat();
        chunk(b"RIFF", &body)
    }

    fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Some(found) = ready() {
                return found;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("не дождались: {what}");
    }

    #[test]
    fn plays_video() {
        let folder = Folder::new("video");
        // Знаки, которые в адресе значили бы другое.
        let path = folder.0.join("кино #1 100%.avi");
        std::fs::write(&path, avi(64, 32, 40)).unwrap();
        let player = Player::start(egui::Context::default(), 0.5);
        player.resize([96, 200]);
        player.load(&path, false);
        let near = |image: &ColorImage, color: Color32| {
            let at = image.pixels()[image.width() * (image.height() / 2) + image.width() / 2];
            at.to_array().iter().zip(color.to_array()).all(|(a, b)| a.abs_diff(b) < 40)
        };
        let first = wait("первый кадр", || player.take());
        assert_eq!(first.resolution(), [96, 48]);
        assert!(near(&first, Color32::RED), "{:?}", first.pixels()[48 * 24]);
        let state = player.state();
        assert!(state.ready && state.playing && state.video && state.full == [64, 32], "{state:?}");
        assert!((state.length - 4.0).abs() < 0.2, "{state:?}");

        player.play(false);
        wait("пауза", || (!player.state().playing).then_some(()));
        player.seek(3.0);
        assert_eq!(player.state().time, 3.0);
        wait("синий кадр после перемотки", || player.take().filter(|image| near(image, Color32::BLUE)));
        assert!(!player.state().playing);
        // Окно меняет размер, а видео стоит на паузе.
        player.resize([32, 200]);
        wait("кадр нового размера", || player.take().filter(|image| image.resolution() == [32, 16]));
        // Открытый файл можно переименовать и удалить.
        let other = folder.0.join("другое.avi");
        std::fs::rename(&path, &other).unwrap();
        std::fs::remove_file(&other).unwrap();

        player.play(true);
        wait("конец", || player.state().ended.then_some(()));
        std::fs::write(&path, b"not a video at all").unwrap();
        player.load(&path, false);
        assert_eq!(wait("ошибка", || player.state().failed), NO_CODEC);
        player.stop();
        assert!(player.state().failed.is_none() && player.take().is_none());
    }

    #[test]
    fn plays_without_video_card() {
        let folder = Folder::new("no-gpu");
        let path = folder.0.join("a.avi");
        std::fs::write(&path, avi(64, 32, 10)).unwrap();
        // SAFETY: COM в этом потоке остаётся включённым до его конца.
        unsafe { _ = CoInitializeEx(None, COINIT_MULTITHREADED) };
        let library = Library::open().unwrap();
        let (events, _inbox) = channel();
        let playing = open(&library, None, &events, 1, &path, false).unwrap();
        // SAFETY: проигрыватель открыт.
        let image = unsafe {
            playing.engine.Play().unwrap();
            wait("кадр", || {
                let mut time = 0;
                let fresh = (Interface::vtable(&playing.engine).OnVideoStreamTick)(playing.engine.as_raw(), &mut time);
                (fresh == S_OK).then(|| slow_frame(&playing.engine, [32, 16]).unwrap())
            })
        };
        assert!(image.pixels()[32 * 8 + 16].r() > 200 && image.pixels()[32 * 8 + 16].b() < 60);
    }

    #[test]
    fn keeps_proportions() {
        assert_eq!(fit([1920, 1080], [960, 900]), [960, 540]);
        assert_eq!(fit([100, 50], [960, 900]), [200, 100]);
        assert_eq!(fit([4000, 1], [100, 100]), [100, 1]);
    }

    /// Ролики из FILER_MEDIA: cargo test --release -- --ignored --nocapture media_speed
    #[test]
    #[ignore = "измерение, а не проверка"]
    fn media_speed() {
        let mut files: Vec<_> =
            std::fs::read_dir(std::env::var("FILER_MEDIA").unwrap()).unwrap().flatten().map(|f| f.path()).collect();
        files.sort();
        let ctx = egui::Context::default();
        let player = Player::start(ctx.clone(), 0.5);
        player.resize([1600, 860]);
        for path in files {
            let extension = path.extension().unwrap().to_string_lossy().into_owned();
            let music = ["mp3", "flac", "m4a", "ogg", "opus", "wav", "wma"].contains(&&*extension);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let start = Instant::now();
            player.load(&path, music);
            let ready = loop {
                let state = player.state();
                if state.ready || state.failed.is_some() || start.elapsed().as_secs() > 8 {
                    break state;
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            if !ready.ready {
                println!("{name}: НЕ ИГРАЕТ {:?}", ready.failed);
                continue;
            }
            let opened = start.elapsed();
            let (mut first, mut times, mut size) = (None, vec![], [0, 0]);
            let mut canvas = crate::raster::Canvas::default();
            canvas.resize(1920, 1080);
            let (mut texture, mut drawing) = (None::<egui::TextureHandle>, Duration::ZERO);
            while start.elapsed() < Duration::from_secs(4) && !player.state().ended {
                if let Some(image) = player.take() {
                    first.get_or_insert(start.elapsed());
                    times.push(Instant::now());
                    size = image.resolution();
                    let began = Instant::now();
                    match &mut texture {
                        Some(texture) => texture.set(image, Default::default()),
                        None => texture = Some(ctx.load_texture("a", image, Default::default())),
                    }
                    let id = texture.as_ref().unwrap().id();
                    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                        let at = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32));
                        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
                        let painter = ui.ctx().layer_painter(egui::LayerId::background());
                        painter.with_clip_rect(at).image(id, at, uv, Color32::WHITE);
                    });
                    canvas.update_textures(&output.textures_delta);
                    canvas.paint(ctx.tessellate(output.shapes, 1.0), 1.0);
                    canvas.free_textures(&output.textures_delta);
                    output.textures_delta.clear();
                    drawing += began.elapsed();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut steps: Vec<_> = times.windows(2).map(|t| (t[1] - t[0]).as_secs_f64() * 1000.0).collect();
            let long = steps.iter().sum::<f64>();
            steps.sort_by(f64::total_cmp);
            let state = player.state();
            println!(
                "{name}: {:?}, {:.1} с, открыт за {} мс, первый кадр {:?} мс; кадров/с {:.1}, самый долгий шаг {:.0} мс, на экране {size:?}, рисование {:.1} мс",
                state.full, state.length, opened.as_millis(), first.map(|f| f.as_millis()),
                steps.len() as f64 * 1000.0 / long, steps.last().copied().unwrap_or(0.0),
                drawing.as_secs_f64() * 1000.0 / times.len().max(1) as f64,
            );
        }
    }
}
