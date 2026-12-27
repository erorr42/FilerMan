//! Страницы PDF. Читает и рисует их сама Windows, без видеокарты и без сторонних программ.

use std::mem::transmute;
use std::path::Path;
use std::ptr::{null, null_mut};

use egui::{Color32, ColorImage};
use windows::Data::Pdf::PdfDocument;
use windows::Storage::Streams::IRandomAccessStream;
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::D2D_COLOR_F;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::Win32::System::WinRT::CreateRandomAccessStreamOnFile;
use windows::Win32::System::WinRT::Pdf::{IPdfRendererNative, PDF_RENDER_PARAMS};
use windows::core::{Error, HRESULT, HSTRING, Interface, Result, w};

use crate::lang::Text;
use crate::player::{CreateDevice, function};

type CreateRenderer = unsafe extern "system" fn(*mut core::ffi::c_void, *mut Option<IPdfRendererNative>) -> HRESULT;

/// Открытый файл: следующая страница рисуется быстрее, чем первая.
///
/// Устройство для рисования своё. Обычный способ, `RenderToStreamAsync`, заводит общее на всю
/// программу, и Windows освобождает его слишком поздно: выход из программы кончался бы сбоем.
pub struct Pdf {
    document: PdfDocument,
    renderer: IPdfRendererNative,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    pub count: usize,
}

impl Pdf {
    pub fn open(path: &Path) -> Result<Self> {
        // SAFETY: строка живёт до конца вызова; 0 — только чтение.
        let stream: IRandomAccessStream = unsafe { CreateRandomAccessStreamOnFile(&HSTRING::from(path.as_os_str()), 0)? };
        let document = PdfDocument::LoadFromStreamAsync(&stream)?.join()?;
        let count = document.PageCount()? as usize;
        let (device, context) = device()?;
        // SAFETY: тип функции такой, как в описании Windows, указатели действительны.
        // Библиотека уже загружена: документ открыла она же.
        let renderer = unsafe {
            let create = function(w!("windows.data.pdf.dll"), c"PdfCreateRenderer").ok_or_else(Error::empty)?;
            let create = transmute::<unsafe extern "system" fn() -> isize, CreateRenderer>(create);
            let mut renderer = None;
            create(device.cast::<IDXGIDevice>()?.as_raw(), &mut renderer).ok()?;
            renderer.ok_or_else(Error::empty)?
        };
        Ok(Self { document, renderer, context, device, count })
    }

    /// Страница, вписанная в `limit`. Буквы чёткие при любом размере.
    pub fn page(&self, at: usize, limit: [u32; 2]) -> Result<ColorImage> {
        let page = self.document.GetPage(at as u32)?;
        let size = page.Size()?;
        let fit = (limit[0] as f32 / size.Width.max(1.0)).min(limit[1] as f32 / size.Height.max(1.0));
        let [width, height] = [size.Width, size.Height].map(|side| ((side * fit) as u32).clamp(1, 16_384));
        let mut about = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let options = PDF_RENDER_PARAMS {
            DestinationWidth: width,
            DestinationHeight: height,
            // У страницы своего фона нет, а бумага белая.
            BackgroundColor: D2D_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
            IgnoreHighContrast: true,
            ..Default::default()
        };
        // SAFETY: объекты действительны, размеры текстур одинаковы; читаем только строки
        // отображённой памяти, шаг между ними сообщает Windows.
        unsafe {
            let texture = |about: &D3D11_TEXTURE2D_DESC| -> Result<ID3D11Texture2D> {
                let mut texture = None;
                self.device.CreateTexture2D(about, None, Some(&mut texture))?;
                texture.ok_or_else(Error::empty)
            };
            let drawn = texture(&about)?;
            self.renderer.RenderPageToSurface(&page, &drawn.cast::<IDXGISurface>()?, POINT::default(), Some(&options))?;
            // Прочитать напрямую можно только такую копию.
            about.BindFlags = 0;
            about.Usage = D3D11_USAGE_STAGING;
            about.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let copy = texture(&about)?;
            self.context.CopyResource(&copy, &drawn);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mut pixels = Vec::with_capacity(width as usize * height as usize);
            for row in 0..height as usize {
                let line = mapped.pData.cast::<u8>().add(row * mapped.RowPitch as usize);
                let line = std::slice::from_raw_parts(line, width as usize * 4);
                pixels.extend(line.as_chunks::<4>().0.iter().map(|&[b, g, r, _]| Color32::from_rgb(r, g, b)));
            }
            self.context.Unmap(&copy, 0);
            Ok(ColorImage::new([width as usize, height as usize], pixels))
        }
    }
}

/// Рисует процессор, а не видеокарта: страница одна, а драйверы бывают разные.
fn device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    // SAFETY: тип функции такой, как в описании Windows, указатели ведут на локальные переменные.
    unsafe {
        let create = function(w!("d3d11.dll"), c"D3D11CreateDevice").ok_or_else(Error::empty)?;
        let create = transmute::<unsafe extern "system" fn() -> isize, CreateDevice>(create);
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT.0;
        let (kind, sdk) = (D3D_DRIVER_TYPE_WARP, D3D11_SDK_VERSION);
        create(null_mut(), kind, HMODULE::default(), flags, null(), 0, sdk, &mut device, null_mut(), &mut context).ok()?;
    }
    device.zip(context).ok_or_else(Error::empty)
}

pub fn explain(error: &Error) -> Text {
    match error.code().0 as u32 {
        // ERROR_WRONG_PASSWORD.
        0x8007_052B => Text("PDF закрыт паролем. Enter откроет его в другой программе", "The PDF is protected with a password. Enter opens it in another program"),
        _ => Text("PDF повреждён, или Windows не может его открыть", "The PDF is damaged, or Windows cannot open it"),
    }
}
