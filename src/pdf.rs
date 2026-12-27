//! Страницы PDF. Рисует их сама Windows, поэтому программа ничего не скачивает и не запускает.

use std::path::Path;

use egui::ColorImage;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::{IRandomAccessStream, InMemoryRandomAccessStream};
use windows::Win32::Graphics::Imaging::{IWICImagingFactory, WICDecodeMetadataCacheOnDemand};
use windows::Win32::System::Com::IStream;
use windows::Win32::System::WinRT::{CreateRandomAccessStreamOnFile, CreateStreamOverRandomAccessStream};
use windows::core::{HSTRING, Result};

use crate::lang::Text;
use crate::preview::{convert, shrink};

/// Открытый файл: следующая страница рисуется быстрее, чем первая.
pub struct Pdf {
    document: PdfDocument,
    pub count: usize,
}

impl Pdf {
    pub fn open(path: &Path) -> Result<Self> {
        // SAFETY: строка живёт до конца вызова; 0 — только чтение.
        let stream: IRandomAccessStream = unsafe { CreateRandomAccessStreamOnFile(&HSTRING::from(path.as_os_str()), 0)? };
        let document = PdfDocument::LoadFromStreamAsync(&stream)?.join()?;
        let count = document.PageCount()? as usize;
        Ok(Self { document, count })
    }

    /// Страница, вписанная в `limit`. Буквы чёткие при любом размере.
    pub fn page(&self, factory: &IWICImagingFactory, at: usize, limit: [u32; 2]) -> Result<ColorImage> {
        let page = self.document.GetPage(at as u32)?;
        let size = page.Size()?;
        let fit = (limit[0] as f32 / size.Width.max(1.0)).min(limit[1] as f32 / size.Height.max(1.0));
        let options = PdfPageRenderOptions::new()?;
        options.SetDestinationWidth(((size.Width * fit) as u32).max(1))?;
        options.SetDestinationHeight(((size.Height * fit) as u32).max(1))?;
        let drawn = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&drawn, &options)?.join()?;
        // SAFETY: поток с картинкой живёт до конца функции.
        unsafe {
            let stream: IStream = CreateStreamOverRandomAccessStream(&drawn)?;
            let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            shrink(factory, &convert(factory, &frame.into())?, limit)
        }
    }
}

pub fn explain(error: &windows::core::Error) -> Text {
    match error.code().0 as u32 {
        // ERROR_WRONG_PASSWORD.
        0x8007_052B => Text("PDF закрыт паролем. Enter откроет его в другой программе", "The PDF is protected with a password. Enter opens it in another program"),
        _ => Text("PDF повреждён, или Windows не может его открыть", "The PDF is damaged, or Windows cannot open it"),
    }
}
