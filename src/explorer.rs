//! Строка «Открыть в FilerMan» в меню папок Проводника. Ставится и убирается галочкой.
//!
//! Записи только для этого пользователя, поэтому права администратора не нужны.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegGetValueW, RegSetValueExW,
};

use crate::lang::tr;

const CLASSES: &str = "Software\\Classes";
/// Где появляется строка и как Windows называет там папку: сама папка, пустое место в ней, диск.
const PLACES: [(&str, &str); 3] =
    [("Directory", "%1"), ("Directory\\Background", "%V"), ("Drive", "%1")];

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn command(exe: &Path, folder: &str) -> String {
    format!("\"{}\" \"{folder}\"", exe.display())
}

fn key(classes: &str, place: &str) -> String {
    format!("{classes}\\{place}\\shell\\FilerMan")
}

fn read(path: &str) -> Option<String> {
    let mut text = vec![0u16; 4096];
    let mut size = size_of_val(&text[..]) as u32;
    // SAFETY: строки завершены нулём, размер буфера указан в байтах.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(path).as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let end = text.iter().position(|&c| c == 0)?;
    (code == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..end]))
}

fn write(path: &str, name: &str, value: &str) -> Result<(), String> {
    let (value, name) = (wide(value), wide(name));
    let mut key = null_mut();
    // SAFETY: строки завершены нулём, размер значения указан в байтах, раздел закрывается один раз.
    let code = unsafe {
        let made = RegCreateKeyExW(
            HKEY_CURRENT_USER, wide(path).as_ptr(), 0, null(), 0, KEY_SET_VALUE, null(), &mut key, null_mut(),
        );
        match made {
            ERROR_SUCCESS => {
                let size = size_of_val(&value[..]) as u32;
                let code = RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, value.as_ptr().cast(), size);
                RegCloseKey(key);
                code
            }
            code => code,
        }
    };
    check(code)
}

fn check(code: u32) -> Result<(), String> {
    match code {
        ERROR_SUCCESS => Ok(()),
        code => Err(std::io::Error::from_raw_os_error(code as i32).to_string()),
    }
}

fn set_in(classes: &str, exe: &Path, on: bool) -> Result<(), String> {
    for (place, folder) in PLACES {
        let key = key(classes, place);
        if on {
            write(&key, "", tr("Открыть в FilerMan", "Open in FilerMan"))?;
            write(&key, "Icon", &exe.display().to_string())?;
            write(&format!("{key}\\command"), "", &command(exe, folder))?;
        } else {
            // SAFETY: строка завершена нулём; удаляется только раздел, который создали выше.
            let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&key).as_ptr()) };
            if code != ERROR_FILE_NOT_FOUND {
                check(code)?;
            }
        }
    }
    Ok(())
}

fn is_on_in(classes: &str, exe: &Path) -> bool {
    PLACES.iter().all(|(place, folder)| {
        read(&format!("{}\\command", key(classes, place))).is_some_and(|now| now == command(exe, folder))
    })
}

/// Программу перенесли, а строка в меню вела на старое место: теперь она ведёт сюда.
/// Другую копию, которая ещё на месте, не трогаем.
fn renew_in(classes: &str, exe: &Path) {
    let Some(old) = read(&format!("{}\\command", key(classes, PLACES[0].0))) else { return };
    let gone = old.strip_prefix('"').and_then(|rest| rest.split('"').next()).is_some_and(|old| !Path::new(old).exists());
    if gone {
        // Не вышло — останется как было, галочка это покажет.
        let _ = set_in(classes, exe, true);
    }
}

fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// Есть ли строка в меню и ведёт ли она к этой программе.
pub fn is_on() -> bool {
    exe().is_some_and(|exe| is_on_in(CLASSES, &exe))
}

pub fn set(on: bool) -> Result<(), String> {
    set_in(CLASSES, &exe().unwrap_or_default(), on)
}

pub fn renew() {
    if let Some(exe) = exe() {
        renew_in(CLASSES, &exe);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Свой раздел реестра на время теста: настоящее меню не меняется.
    struct Sandbox(String);

    impl Drop for Sandbox {
        fn drop(&mut self) {
            // SAFETY: удаляется только раздел, созданный этим тестом.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
        }
    }

    #[test]
    fn menu_item_comes_and_goes() {
        let sandbox = Sandbox(format!("Software\\filerman-test-{}", std::process::id()));
        let classes = &sandbox.0;
        let here = std::env::current_exe().unwrap();
        let gone = Path::new("C:\\нет такой папки\\FilerMan.exe");
        assert!(!is_on_in(classes, &here));
        // Без разрешения ничего само не появляется.
        renew_in(classes, &here);
        assert!(!is_on_in(classes, &here));

        set_in(classes, gone, true).unwrap();
        assert!(is_on_in(classes, gone) && !is_on_in(classes, &here));
        let line = read(&format!("{classes}\\Directory\\Background\\shell\\FilerMan\\command")).unwrap();
        assert_eq!(line, "\"C:\\нет такой папки\\FilerMan.exe\" \"%V\"");
        renew_in(classes, &here);
        assert!(is_on_in(classes, &here));
        // Копия на месте: чужую запись не перехватываем.
        renew_in(classes, gone);
        assert!(is_on_in(classes, &here));

        set_in(classes, &here, false).unwrap();
        assert!(!is_on_in(classes, &here) && read(&key(classes, "Drive")).is_none());
        set_in(classes, &here, false).unwrap();
    }
}
