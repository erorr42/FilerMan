//! Диски и привычные папки для боковой колонки.

use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, Sender, channel};

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use crate::lang::{Text, say, tr};

const REMOVABLE: u32 = 2;
const REMOTE: u32 = 4;
const CD: u32 = 5;

#[derive(Clone, PartialEq, Debug)]
pub struct Drive {
    pub root: PathBuf,
    pub title: String,
    /// Свободно и всего, байты. `None` — диск не вставлен или ещё не ответил.
    pub space: Option<(u64, u64)>,
}

pub struct Place {
    pub title: Text,
    pub path: PathBuf,
}

pub fn places() -> Vec<Place> {
    let all: [(Text, GUID); 6] = [
        (Text("Рабочий стол", "Desktop"), FOLDERID_Desktop),
        (Text("Загрузки", "Downloads"), FOLDERID_Downloads),
        (Text("Документы", "Documents"), FOLDERID_Documents),
        (Text("Картинки", "Pictures"), FOLDERID_Pictures),
        (Text("Музыка", "Music"), FOLDERID_Music),
        (Text("Видео", "Videos"), FOLDERID_Videos),
    ];
    all.into_iter()
        .filter_map(|(title, id)| Some(Place { title, path: known_folder(&id)? }))
        .collect()
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut text = null_mut();
    // SAFETY: Windows выделяет строку с нулём на конце, освобождаем её мы.
    unsafe {
        let ok = SHGetKnownFolderPath(id, 0, null_mut(), &mut text) >= 0 && !text.is_null();
        let path = ok.then(|| {
            let length = (0..).take_while(|&i| *text.add(i) != 0).count();
            PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(text, length)))
        });
        CoTaskMemFree(text.cast());
        path
    }
}

/// Диски опрашиваются в фоне: сетевой или уснувший диск может отвечать долго.
pub struct Drives {
    ask: Sender<()>,
    answers: Receiver<Vec<Drive>>,
    pub list: Vec<Drive>,
}

impl Drives {
    pub fn start(ctx: egui::Context) -> Self {
        let (ask, questions) = channel();
        let (reply, answers) = channel();
        std::thread::spawn(move || {
            let mut known: Vec<Drive> = Vec::new();
            while questions.recv().is_ok() {
                // Несколько просьб подряд — один опрос.
                while questions.try_recv().is_ok() {}
                known = roots(&known);
                let show = |list: &[Drive]| {
                    ctx.request_repaint();
                    reply.send(list.to_vec()).is_ok()
                };
                if !show(&known) {
                    return;
                }
                for i in 0..known.len() {
                    let fresh = about(&known[i].root);
                    if fresh != known[i] {
                        known[i] = fresh;
                        show(&known);
                    }
                }
            }
        });
        let drives = Self { ask, answers, list: Vec::new() };
        drives.refresh();
        drives
    }

    pub fn refresh(&self) {
        let _ = self.ask.send(());
    }

    pub fn receive(&mut self) {
        if let Some(list) = self.answers.try_iter().last() {
            self.list = list;
        }
    }
}

/// Какие буквы дисков сейчас есть, по биту на букву. Сами диски при этом не просыпаются.
pub fn letters() -> u32 {
    // SAFETY: функция без условий.
    unsafe { GetLogicalDrives() }
}

/// Буквы дисков без обращения к самим дискам; то, что уже известно, сохраняется.
fn roots(known: &[Drive]) -> Vec<Drive> {
    let mask = letters();
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let letter = char::from(b'A' + i);
            let root = PathBuf::from(format!("{letter}:\\"));
            known.iter().find(|d| d.root == root).cloned().unwrap_or_else(|| Drive {
                title: say!("Диск {letter}", "Drive {letter}"),
                root,
                space: None,
            })
        })
        .collect()
}

fn about(root: &Path) -> Drive {
    let text = root.to_string_lossy();
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let letter = text.chars().next().unwrap_or('?');
    let mut label = [0u16; 261];
    let (mut free, mut total) = (0, 0);
    // SAFETY: путь завершён нулём, длина буфера указана в символах, ненужные ответы пусты.
    let (kind, named, sized) = unsafe {
        let kind = GetDriveTypeW(wide.as_ptr());
        let named = GetVolumeInformationW(
            wide.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        ) != 0;
        let sized = GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, null_mut()) != 0;
        (kind, named, sized)
    };
    let label = String::from_utf16_lossy(label.split(|&c| c == 0).next().unwrap_or_default());
    let title = if named && !label.is_empty() {
        format!("{label} ({letter}:)")
    } else {
        let kind = match kind {
            REMOVABLE => tr("Съёмный диск", "Removable drive"),
            REMOTE => tr("Сетевой диск", "Network drive"),
            CD => tr("Дисковод", "Disc drive"),
            _ => tr("Диск", "Drive"),
        };
        format!("{kind} {letter}")
    };
    Drive { root: root.to_owned(), title, space: (sized && total > 0).then_some((free, total)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_system_drive_and_places() {
        let system = std::env::var("SystemDrive").unwrap() + "\\";
        let mut drives = Drives::start(egui::Context::default());
        for _ in 0..500 {
            drives.receive();
            if drives.list.iter().any(|d| d.root == Path::new(&system) && d.space.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let drive = drives.list.iter().find(|d| d.root == Path::new(&system)).unwrap();
        let (free, total) = drive.space.unwrap();
        assert!(free > 0 && free < total && !drive.title.is_empty());
        let places = places();
        assert!(places.iter().any(|p| p.title.0 == "Документы" && p.path.is_absolute()));
    }
}
