//! Размеры и даты в привычном виде.

use std::ptr::null;

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

use crate::lang::{Text, is_english, say, tr};

const DAY: u64 = 864_000_000_000;

pub fn size(bytes: u64) -> String {
    const UNITS: [Text; 5] = [Text("Б", "B"), Text("КБ", "KB"), Text("МБ", "MB"), Text("ГБ", "GB"), Text("ТБ", "TB")];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let text = if unit == 0 || value >= 99.95 { format!("{value:.0}") } else { format!("{value:.1}") };
    format!("{} {}", text.replace('.', tr(",", ".")), UNITS[unit].get())
}

/// «1 234 567»: пробелы неразрывные. По-английски — “1,234,567”.
pub fn number(value: usize) -> String {
    let digits = value.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push_str(tr("\u{A0}", ","));
        }
        text.push(digit);
    }
    text
}

/// Время в записи: «3:05», «1:02:03».
pub fn clock(seconds: f64) -> String {
    let all = seconds.max(0.0) as u64;
    let (h, m, s) = (all / 3600, all / 60 % 60, all % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Сейчас, как хранит Windows.
pub fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap_or_default().as_nanos() as u64 / 100 + 116_444_736_000_000_000
}

/// «сегодня 14:05», «вчера 9:30», «12 дек», «3 мая 2024».
pub fn date(time: u64, now: u64) -> String {
    const MONTHS: [[&str; 12]; 2] = [
        ["янв", "фев", "мар", "апр", "мая", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"],
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
    ];
    let Some(at) = local(time) else { return String::new() };
    let same = |other: Option<SYSTEMTIME>| {
        other.is_some_and(|o| (o.wYear, o.wMonth, o.wDay) == (at.wYear, at.wMonth, at.wDay))
    };
    let today = local(now);
    if same(today) {
        return say!("сегодня {}:{:02}", "today {}:{:02}", at.wHour, at.wMinute);
    }
    if same(local(now.saturating_sub(DAY))) {
        return say!("вчера {}:{:02}", "yesterday {}:{:02}", at.wHour, at.wMinute);
    }
    let month = MONTHS[usize::from(is_english())].get(at.wMonth as usize - 1).copied().unwrap_or_default();
    match today.is_some_and(|t| t.wYear == at.wYear) {
        true => format!("{} {month}", at.wDay),
        false => format!("{} {month} {}", at.wDay, at.wYear),
    }
}

fn local(time: u64) -> Option<SYSTEMTIME> {
    if time == 0 {
        return None;
    }
    let time = FILETIME { dwLowDateTime: time as u32, dwHighDateTime: (time >> 32) as u32 };
    let (mut world, mut here) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: указатели ведут на локальные переменные, пустой часовой пояс — текущий.
    let ok = unsafe {
        FileTimeToSystemTime(&time, &mut world) != 0
            && SystemTimeToTzSpecificLocalTime(null(), &world, &mut here) != 0
    };
    (ok && (1..=12).contains(&here.wMonth)).then_some(here)
}

/// Слово при числе: русские формы для 1, 2 и 5, английские для одного и для многих.
pub type Forms = ([&'static str; 3], [&'static str; 2]);

/// «1 файл», «2 файла», «5 файлов»; “1 file”, “2 files”.
pub fn count(n: usize, ([one, few, many], english): Forms) -> String {
    if is_english() {
        return format!("{n} {}", english[usize::from(n != 1)]);
    }
    let word = match (n % 10, n % 100) {
        (_, 11..=14) => many,
        (1, _) => one,
        (2..=4, _) => few,
        _ => many,
    };
    format!("{n} {word}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(size(0), "0 Б");
        assert_eq!(size(1536), "1,5 КБ");
        assert_eq!(size(1023), "1,0 КБ");
        assert_eq!(size(5 << 30), "5,0 ГБ");
        assert_eq!(size(250 << 20), "250 МБ");
        let now = now();
        assert!(date(now, now).starts_with("сегодня "));
        assert!(date(now - DAY, now).starts_with("вчера "));
        // 1 января 2020 года.
        assert_eq!(date(132_223_536_000_000_000, now), "1 янв 2020");
        assert_eq!(date(0, now), "");
        let files = (["файл", "файла", "файлов"], ["file", "files"]);
        let words: Vec<_> = [1, 3, 5, 11, 21, 112].iter().map(|&n| count(n, files)).collect();
        assert_eq!(words, ["1 файл", "3 файла", "5 файлов", "11 файлов", "21 файл", "112 файлов"]);

        crate::lang::set_english(true);
        assert_eq!([0, 1, 21].map(|n| count(n, files)), ["0 files", "1 file", "21 files"]);
        assert_eq!((size(1536).as_str(), number(1_234_567).as_str()), ("1.5 KB", "1,234,567"));
        assert!(date(now, now).starts_with("today "));
        assert_eq!(date(132_223_536_000_000_000, now), "1 Jan 2020");
    }
}
