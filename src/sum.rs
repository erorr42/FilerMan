//! Контрольная сумма SHA-256: совпала — файл скачался целиком и его никто не менял.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;

use egui::{RichText, TextEdit};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
};

use crate::dialog::{self, Ask, Job, Progress};
use crate::lang::{say, tr};
use crate::pane::name_of;

pub type Digest = [u8; 32];

/// Считает сама Windows: у неё это быстро, и своя реализация не нужна.
pub struct Sha(BCRYPT_HASH_HANDLE);

impl Sha {
    pub fn new() -> Self {
        let mut handle = null_mut();
        // SAFETY: место под результат настоящее, остальное Windows выделит сама.
        let code = unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, null_mut(), 0, null(), 0, 0) };
        assert!(code >= 0, "BCryptCreateHash: 0x{code:08X}");
        Self(handle)
    }

    pub fn add(&mut self, bytes: &[u8]) {
        // SAFETY: длина верная, `self.0` создан в `new`.
        let code = unsafe { BCryptHashData(self.0, bytes.as_ptr(), bytes.len() as u32, 0) };
        assert!(code >= 0, "BCryptHashData: 0x{code:08X}");
    }

    pub fn finish(self) -> Digest {
        let mut digest = [0; 32];
        // SAFETY: у SHA-256 ровно 32 байта.
        let code = unsafe { BCryptFinishHash(self.0, digest.as_mut_ptr(), 32, 0) };
        assert!(code >= 0, "BCryptFinishHash: 0x{code:08X}");
        digest
    }
}

impl Drop for Sha {
    fn drop(&mut self) {
        // SAFETY: закрывается один раз.
        unsafe { BCryptDestroyHash(self.0) };
    }
}

/// Сумма первых `most` байт файла. `None` — попросили остановиться.
pub fn of_file(path: &Path, most: u64, progress: &Progress) -> std::io::Result<Option<Digest>> {
    let mut file = File::open(path)?.take(most);
    let mut buffer = vec![0; 1 << 20];
    let mut sha = Sha::new();
    loop {
        if progress.is_stopped() {
            return Ok(None);
        }
        let length = file.read(&mut buffer)?;
        if length == 0 {
            return Ok(Some(sha.finish()));
        }
        sha.add(&buffer[..length]);
        progress.add(length as u64);
    }
}

pub fn hex(digest: &Digest) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Окошко с суммой одного файла.
pub struct Sum {
    path: PathBuf,
    job: Job<Result<String, String>>,
    result: Option<Result<String, String>>,
    /// Сумма с сайта, с которой нужно сравнить.
    expected: String,
}

impl Sum {
    pub fn start(ctx: &egui::Context, path: PathBuf) -> Self {
        let file = path.clone();
        let job = Job::start(ctx, move |progress| {
            let size = std::fs::metadata(&file).map_or(0, |about| about.len());
            progress.total.store(size, Ordering::Relaxed);
            let digest = of_file(&file, u64::MAX, progress).map_err(|e| e.to_string())?;
            Ok(digest.map(|digest| hex(&digest)).unwrap_or_default())
        });
        Self { path, job, result: None, expected: String::new() }
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.result.is_none()
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Ask> {
        if let Some(result) = self.job.receive() {
            self.result = Some(result);
        }
        let mut ask = None;
        let title = say!("SHA-256: {}", "SHA-256: {}", name_of(&self.path));
        let closed = dialog::show(ctx, "sum", 600.0, &title, |ui| {
            match &self.result {
                None => dialog::waiting(ui, &self.job.progress, tr("Читаю файл…", "Reading the file…")),
                Some(Err(error)) => _ = ui.colored_label(ui.visuals().error_fg_color, error),
                Some(Ok(sum)) => {
                    ui.label(RichText::new(sum).monospace().size(13.0));
                    ui.add_space(12.0);
                    ui.label(RichText::new(tr("Вставьте сумму с сайта, чтобы сравнить:", "Paste the sum from the website to compare:")).weak());
                    ui.add(TextEdit::singleline(&mut self.expected).desired_width(f32::INFINITY).margin(egui::Vec2::new(8.0, 6.0)));
                    ui.add_space(4.0);
                    let good = egui::Color32::from_rgb(70, 160, 90);
                    match verdict(&self.expected, sum) {
                        None => _ = ui.label(""),
                        Some(true) => _ = ui.colored_label(good, tr("Совпадает: это тот самый файл", "Matches: this is the very same file")),
                        Some(false) => {
                            ui.colored_label(ui.visuals().error_fg_color, tr("Не совпадает: файл другой или повреждён", "Does not match: the file is different or damaged"));
                        }
                    }
                }
            }
            dialog::buttons(ui, |ui| {
                if ui.button(tr("Закрыть", "Close")).clicked() {
                    ask = Some(Ask::Close);
                }
                if let Some(Ok(sum)) = &self.result
                    && ui.button(tr("Скопировать", "Copy")).clicked()
                {
                    ui.ctx().copy_text(sum.clone());
                }
            });
        });
        if closed { Some(Ask::Close) } else { ask }
    }
}

/// Вставленное бывает с пробелами, большими буквами и именем файла после суммы.
fn verdict(expected: &str, sum: &str) -> Option<bool> {
    let text = expected.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    let joined: String = text.chars().filter(|c| !c.is_whitespace() && *c != ':').collect();
    Some(joined == sum || text.split_whitespace().any(|word| word == sum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::tests::Folder;

    #[test]
    fn known_sums() {
        let folder = Folder::new("sum");
        let path = folder.0.join("a.bin");
        let sum = |bytes: &[u8], most| {
            std::fs::write(&path, bytes).unwrap();
            hex(&of_file(&path, most, &Progress::default()).unwrap().unwrap())
        };
        // Примеры из описания алгоритма.
        assert_eq!(sum(b"", u64::MAX), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sum(b"abc", u64::MAX), abc);
        assert_eq!(sum(b"abcdef", 3), abc);
        assert_eq!(sum(&vec![b'a'; 1_000_000 * 3][..1_000_000], u64::MAX), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        assert_eq!(verdict("", abc), None);
        assert_eq!(verdict(&format!("  {} *a.bin\n", abc.to_uppercase()), abc), Some(true));
        assert_eq!(verdict(&abc.replace("de", "de "), abc), Some(true));
        assert_eq!(verdict(&abc[1..], abc), Some(false));
    }
}
