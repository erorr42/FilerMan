//! Настройки между запусками: размер окна, вид списков и открытые вкладки.

use std::path::{Path, PathBuf};

use crate::folder::{SortBy, View};
use crate::lang::windows_is_english;

pub const MIN_SIZE: [f64; 2] = [720.0, 420.0];
const MAX_TABS: usize = 50;

#[derive(Clone, PartialEq, Debug)]
pub struct PanePrefs {
    pub view: View,
    pub tabs: Vec<PathBuf>,
    pub current: usize,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Prefs {
    pub size: [f64; 2],
    pub two: bool,
    pub active: usize,
    /// Громкость просмотра, от 0 до 1.
    pub volume: f32,
    pub english: bool,
    /// Папки, которые выбрал сам пользователь.
    pub favorites: Vec<PathBuf>,
    pub panes: [PanePrefs; 2],
}

impl Default for Prefs {
    fn default() -> Self {
        let view = View { sort: SortBy::Name, descending: false, hidden: false, tiles: false };
        let pane = PanePrefs { view, tabs: Vec::new(), current: 0 };
        Self { size: [1180.0, 720.0], two: true, active: 0, volume: 0.5, english: windows_is_english(), favorites: Vec::new(), panes: [pane.clone(), pane] }
    }
}

const SORTS: [(SortBy, &str); 4] =
    [(SortBy::Name, "name"), (SortBy::Kind, "kind"), (SortBy::Size, "size"), (SortBy::Modified, "modified")];

pub fn path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("filerman").join("settings.txt"))
}

/// До версии 0.1.1 программа называлась filer, и настройки лежали в папке с этим именем.
pub fn load_own(path: &Path) -> Prefs {
    let old = path.parent().map(|folder| folder.with_file_name("filer").join("settings.txt"));
    load(old.as_deref().filter(|old| !path.exists() && old.exists()).unwrap_or(path))
}

pub fn load(path: &Path) -> Prefs {
    std::fs::read_to_string(path).map(|text| parse(&text)).unwrap_or_default()
}

pub fn save(path: &Path, prefs: &Prefs) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, to_text(prefs))
}

/// Непонятные и испорченные строки пропускаются: для них остаётся обычное значение.
fn parse(text: &str) -> Prefs {
    let mut prefs = Prefs::default();
    for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
        let (key, value) = (key.trim(), value.trim());
        let side = |i: usize| {
            value.parse().ok().filter(|v| (MIN_SIZE[i]..=20_000.0).contains(v))
        };
        match key {
            "width" => prefs.size[0] = side(0).unwrap_or(prefs.size[0]),
            "height" => prefs.size[1] = side(1).unwrap_or(prefs.size[1]),
            "two" => prefs.two = value.parse().unwrap_or(prefs.two),
            "volume" => {
                let volume = value.parse().ok().filter(|v| (0.0..=1.0).contains(v));
                prefs.volume = volume.unwrap_or(prefs.volume);
            }
            "language" => match value {
                "ru" => prefs.english = false,
                "en" => prefs.english = true,
                _ => {}
            },
            "favorite" => {
                let path = PathBuf::from(value);
                if path.is_absolute() && prefs.favorites.len() < MAX_TABS && !prefs.favorites.contains(&path) {
                    prefs.favorites.push(path);
                }
            }
            "active" => prefs.active = value.parse().ok().filter(|&n| n < 2).unwrap_or(0),
            _ => {
                let Some((name, pane)) = key.split_once('.') else { continue };
                let Some(pane) = pane.parse().ok().and_then(|n: usize| prefs.panes.get_mut(n))
                else {
                    continue;
                };
                let view = &mut pane.view;
                match name {
                    "sort" => {
                        let sort = SORTS.iter().find(|(_, name)| *name == value);
                        view.sort = sort.map_or(view.sort, |(sort, _)| *sort);
                    }
                    "descending" => view.descending = value.parse().unwrap_or(view.descending),
                    "hidden" => view.hidden = value.parse().unwrap_or(view.hidden),
                    "tiles" => view.tiles = value.parse().unwrap_or(view.tiles),
                    "current" => pane.current = value.parse().unwrap_or(0),
                    "tab" if pane.tabs.len() < MAX_TABS && Path::new(value).is_absolute() => {
                        pane.tabs.push(value.into());
                    }
                    _ => {}
                }
            }
        }
    }
    for pane in &mut prefs.panes {
        pane.current = pane.current.min(pane.tabs.len().saturating_sub(1));
    }
    prefs
}

fn to_text(prefs: &Prefs) -> String {
    use std::fmt::Write;
    let mut text = format!(
        "width={:.0}\nheight={:.0}\ntwo={}\nactive={}\nvolume={:.2}\nlanguage={}\n",
        prefs.size[0], prefs.size[1], prefs.two, prefs.active, prefs.volume,
        if prefs.english { "en" } else { "ru" }
    );
    for path in &prefs.favorites {
        // В строку запись не может не удаться.
        let _ = writeln!(text, "favorite={}", path.display());
    }
    for (n, pane) in prefs.panes.iter().enumerate() {
        let sort = SORTS.iter().find(|(s, _)| *s == pane.view.sort).map_or("", |(_, name)| name);
        let _ = write!(
            text,
            "sort.{n}={sort}\ndescending.{n}={}\nhidden.{n}={}\ntiles.{n}={}\ncurrent.{n}={}\n",
            pane.view.descending, pane.view.hidden, pane.view.tiles, pane.current
        );
        for tab in &pane.tabs {
            let _ = writeln!(text, "tab.{n}={}", tab.display());
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_restart() {
        let folder = crate::folder::tests::Folder::new("prefs");
        let file = folder.0.join("новая папка").join("settings.txt");
        assert_eq!(load(&file), Prefs::default());
        for (sort, _) in SORTS {
            let view = View { sort, descending: true, hidden: true, tiles: true };
            let pane = PanePrefs { view, tabs: vec!["C:\\".into(), "D:\\а = б".into()], current: 1 };
            let panes = [pane, Prefs::default().panes[1].clone()];
            let prefs = Prefs { size: [1000.0, 700.0], two: false, active: 1, volume: 0.25, english: true, favorites: vec!["C:\\а = б".into(), "\\\\сервер\\x".into()], panes };
            save(&file, &prefs).unwrap();
            assert_eq!(load(&file), prefs);
        }
    }

    #[test]
    fn keeps_settings_from_the_old_name() {
        let folder = crate::folder::tests::Folder::new("prefs-old");
        let [old, new] = ["filer", "filerman"].map(|name| folder.0.join(name).join("settings.txt"));
        let [before, after] = [0.25, 0.75].map(|volume| Prefs { volume, ..Prefs::default() });
        assert_eq!(load_own(&new), Prefs::default());
        save(&old, &before).unwrap();
        assert_eq!(load_own(&new), before);
        save(&new, &after).unwrap();
        assert_eq!((load_own(&new), load(&old)), (after, before));
    }

    #[test]
    fn broken_file_gives_defaults() {
        let broken = "width=-5\nheight=NaN\ntwo=2\nactive=7\nvolume=2\nsort.0=?\ncurrent.0=9\ntab.5=C:\\\n\
                      tab.0=\ntab.1=не путь\ntab\nfavorite=\nfavorite=x\n\0\u{1}=x";
        assert_eq!(parse(broken), Prefs::default());
    }
}
