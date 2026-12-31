//! Вкладка с папкой и панель из вкладок: переходы, история, выделение.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::archive;
use crate::folder::{Entry, Listing, SortBy, View, long};
use crate::lang::{say, tr};
use crate::prefs::PanePrefs;
use crate::search::Renew;

/// Что вспомнить, вернувшись в папку.
struct Visit {
    path: PathBuf,
    selected: Option<OsString>,
    /// Был открыт поиск: где и что искали.
    search: Option<Hunt>,
}

/// Где и что искали.
#[derive(Clone)]
struct Hunt {
    root: PathBuf,
    text: String,
    inside: bool,
}

pub struct Tab {
    pub id: u64,
    pub path: PathBuf,
    pub listing: Listing,
    pub filter: String,
    /// Поиск идёт на всём диске: здесь его корень. `path` остаётся папкой, из которой искали.
    pub disk: Option<PathBuf>,
    /// Поиск идёт не по именам, а внутри файлов. Тогда `disk` — папка, в которой ищем.
    pub inside: bool,
    /// Открыто содержимое архива: здесь ничего нельзя менять.
    pub zip: bool,
    /// Пора начать поиск заново.
    pub seek: Option<Renew>,
    /// По каким именам искали в прошлый раз.
    pub index: u64,
    /// Номер выделенной строки среди видимых.
    pub cursor: Option<usize>,
    /// Выделенные имена, если выделено не только то, что под курсором.
    pub marks: HashSet<OsString>,
    /// Откуда тянется выделение с Shift.
    anchor: Option<OsString>,
    /// Что выделить, когда папка перечитается.
    want_marks: Vec<OsString>,
    /// Имя, которое нужно выделить, как только оно появится в списке.
    want: Option<OsString>,
    /// Прокрутить список к выделенной строке.
    pub reveal: bool,
    pub to_top: bool,
    back: Vec<Visit>,
    forward: Vec<Visit>,
    /// Для каких версий списка и размеров папок список уже заполнен.
    pub filled: (u64, u64),
    /// Папка ещё не читалась: вкладки с прошлого раза читаются, только когда их откроют.
    asleep: bool,
}

impl Tab {
    fn new(id: u64, path: PathBuf) -> Self {
        Self {
            id,
            path: long(&path),
            listing: Listing::default(),
            filter: String::new(),
            disk: None,
            inside: false,
            zip: false,
            seek: None,
            index: 0,
            cursor: None,
            marks: HashSet::new(),
            anchor: None,
            want_marks: Vec::new(),
            want: None,
            reveal: false,
            to_top: true,
            back: Vec::new(),
            forward: Vec::new(),
            filled: (0, 0),
            asleep: true,
        }
    }

    pub fn title(&self) -> String {
        match (&self.disk, self.filter.trim()) {
            (Some(_), "") => tr("Поиск", "Search").into(),
            (Some(_), filter) => say!("Поиск: {filter}", "Search: {filter}"),
            _ => name_of(&self.path),
        }
    }

    /// Полный путь строки списка.
    pub fn path_of(&self, entry: &Entry) -> PathBuf {
        self.base().join(&entry.name)
    }

    /// Откуда отсчитываются имена в списке.
    pub fn base(&self) -> &Path {
        self.disk.as_ref().unwrap_or(&self.path)
    }

    /// Меняет папку на поиск по диску или обратно. Старый список больше не годится.
    fn switch(&mut self, disk: Option<PathBuf>, inside: bool) {
        self.inside = inside;
        self.asleep = disk.is_none();
        self.seek = disk.is_some().then_some(Renew::IfOld);
        self.disk = disk;
        self.listing.clear();
        self.unselect();
        self.want = None;
        self.want_marks.clear();
        self.to_top = true;
    }

    fn visit(&self) -> Visit {
        Visit {
            path: self.path.clone(),
            selected: self.selected_name(),
            search: self.disk.clone().map(|root| Hunt { root, text: self.filter.clone(), inside: self.inside }),
        }
    }

    pub fn selected(&self) -> Option<&Entry> {
        self.entry(self.cursor?)
    }

    pub fn entry(&self, row: usize) -> Option<&Entry> {
        self.listing.entries.get(*self.listing.shown.get(row)? as usize)
    }

    pub fn can_go(&self, back: bool) -> bool {
        !if back { &self.back } else { &self.forward }.is_empty()
    }

    fn selected_name(&self) -> Option<OsString> {
        self.selected().map(|e| e.name.clone())
    }

    /// Упорядочивает список, сохраняя выделение на том же файле.
    pub fn arrange(&mut self, view: View) {
        let selected = self.selected_name();
        self.arrange_keeping(view, selected);
    }

    fn arrange_keeping(&mut self, view: View, selected: Option<OsString>) {
        let keep = self.want.clone().or(selected);
        // Имена найденных внутри файлов с набранным никак не связаны.
        let filter = if self.inside { "" } else { self.filter.as_str() };
        self.listing.arrange(view, filter);
        self.cursor = keep.and_then(|name| self.entry_row(&name));
        if self.cursor.is_some() && self.want.take().is_some() {
            self.reveal = true;
        }
        if !self.listing.is_reading() {
            self.want = None;
            if !self.want_marks.is_empty() {
                self.marks = self.want_marks.drain(..).collect();
            }
        }
        // Действовать можно только с тем, что видно в списке.
        if !self.marks.is_empty() {
            let all = (0..self.listing.shown.len()).filter_map(|row| self.entry(row));
            let kept = all.filter(|e| self.marks.contains(&e.name)).map(|e| e.name.clone()).collect();
            self.marks = kept;
        }
        if self.cursor.is_none() && !self.filter.is_empty() && !self.listing.shown.is_empty() {
            self.cursor = Some(0);
        }
    }

    pub fn move_cursor(&mut self, to: usize) {
        self.place_cursor(to);
        self.marks.clear();
        self.anchor = self.selected_name();
    }

    fn place_cursor(&mut self, to: usize) {
        self.want = None;
        self.want_marks.clear();
        self.cursor = self.listing.shown.len().checked_sub(1).map(|last| to.min(last));
        self.reveal = true;
    }

    /// Shift: выделяет всё от прошлого места до этого.
    pub fn extend_to(&mut self, to: usize) {
        let anchor = self.anchor.clone().or_else(|| self.selected_name());
        self.place_cursor(to);
        let Some(end) = self.cursor else { return };
        let named = |name| self.entry_row(name);
        let start = anchor.as_ref().and_then(named).unwrap_or(end);
        let range = start.min(end)..=start.max(end);
        self.marks = range.filter_map(|row| self.entry(row)).map(|e| e.name.clone()).collect();
        self.anchor = anchor.or_else(|| self.selected_name());
    }

    /// Рамка: выделяет строки `rows`. `before` было выделено раньше: с Ctrl (`flip`) рамка
    /// меняет выделение на обратное, иначе добавляет к нему.
    pub fn mark_rows(&mut self, rows: &[usize], end: usize, before: &HashSet<OsString>, flip: bool) {
        let mut marks = before.clone();
        for name in rows.iter().filter_map(|&row| self.entry(row)).map(|e| e.name.clone()) {
            if !marks.remove(&name) || !flip {
                marks.insert(name);
            }
        }
        self.want = None;
        self.want_marks.clear();
        let near = rows.iter().copied().min_by_key(|row| row.abs_diff(end));
        self.cursor = near.filter(|_| !marks.is_empty());
        self.anchor = self.selected_name();
        self.marks = marks;
    }

    /// Ctrl: добавляет строку к выделенным или убирает её.
    pub fn toggle(&mut self, row: usize) {
        if self.marks.is_empty() {
            self.marks.extend(self.selected_name());
        }
        self.place_cursor(row);
        let Some(name) = self.selected_name() else { return };
        if !self.marks.remove(&name) {
            self.marks.insert(name.clone());
        }
        self.anchor = Some(name);
        if self.marks.is_empty() {
            self.cursor = None;
        }
    }

    pub fn mark_all(&mut self) {
        let all = (0..self.listing.shown.len()).filter_map(|row| self.entry(row));
        self.marks = all.map(|e| e.name.clone()).collect();
    }

    pub fn unselect(&mut self) {
        self.marks.clear();
        self.cursor = None;
        self.anchor = None;
    }

    fn entry_row(&self, name: &OsString) -> Option<usize> {
        (0..self.listing.shown.len()).find(|&row| self.entry(row).is_some_and(|e| e.name == *name))
    }

    pub fn is_selected(&self, row: usize) -> bool {
        match self.marks.is_empty() {
            true => self.cursor == Some(row),
            false => self.entry(row).is_some_and(|e| self.marks.contains(&e.name)),
        }
    }

    /// Выделенные записи в том порядке, в каком они видны.
    pub fn selection(&self) -> Vec<&Entry> {
        if self.marks.is_empty() {
            return self.selected().into_iter().collect();
        }
        let all = (0..self.listing.shown.len()).filter_map(|row| self.entry(row));
        all.filter(|e| self.marks.contains(&e.name)).collect()
    }

    /// На что встать, если выделенное исчезнет: следующая строка, а в конце списка — прошлая.
    pub fn neighbour(&self) -> Option<OsString> {
        let rows = 0..self.listing.shown.len();
        let last = rows.clone().rev().find(|&row| self.is_selected(row))?;
        let after = last + 1..rows.end;
        let row = after.chain((0..last).rev()).find(|&row| !self.is_selected(row))?;
        Some(self.entry(row)?.name.clone())
    }

    /// Выделит эти имена, как только они появятся в списке.
    pub fn select_later(&mut self, names: Vec<OsString>) {
        self.want = names.first().cloned();
        self.marks.clear();
        self.want_marks = if names.len() > 1 { names } else { Vec::new() };
    }
}

/// Имя папки для вкладки; у диска — его буква.
pub fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into())
}

pub struct Pane {
    pub tabs: Vec<Tab>,
    pub current: usize,
    pub view: View,
    next_id: u64,
}

impl Pane {
    pub fn new(prefs: &PanePrefs, home: &Path) -> Self {
        let mut pane = Self { tabs: Vec::new(), current: 0, view: prefs.view, next_id: 0 };
        for path in &prefs.tabs {
            pane.push(path.clone());
        }
        if pane.tabs.is_empty() {
            pane.push(home.to_owned());
        }
        pane.current = prefs.current.min(pane.tabs.len() - 1);
        pane
    }

    pub fn prefs(&self) -> PanePrefs {
        PanePrefs {
            view: self.view,
            tabs: self.tabs.iter().map(|t| t.path.clone()).collect(),
            current: self.current,
        }
    }

    fn push(&mut self, path: PathBuf) {
        self.next_id += 1;
        self.tabs.push(Tab::new(self.next_id, path));
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.current]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.current]
    }

    pub fn open_tab(&mut self, path: PathBuf) {
        self.next_id += 1;
        self.current += 1;
        self.tabs.insert(self.current, Tab::new(self.next_id, path));
    }

    /// Последняя вкладка не закрывается.
    pub fn close_tab(&mut self, at: usize) {
        if self.tabs.len() > 1 && at < self.tabs.len() {
            self.tabs.remove(at);
            if at < self.current || self.current == self.tabs.len() {
                self.current -= 1;
            }
        }
    }

    fn load(&mut self, ctx: &egui::Context, keep: bool) {
        let view = self.view;
        let tab = self.tab_mut();
        tab.asleep = false;
        tab.zip = tab.disk.is_none() && archive::split(&tab.path).is_some();
        if tab.disk.is_some() {
            // Имена диска хранит окно, оно и начнёт поиск.
            tab.seek = tab.seek.or(Some(Renew::No));
            return;
        }
        let path = tab.path.clone();
        tab.listing.start(ctx, &path, keep);
        if !keep {
            tab.unselect();
            tab.want_marks.clear();
            tab.to_top = true;
            tab.listing.receive(true);
            tab.arrange(view);
        }
    }

    /// Вызывается каждый кадр: читает проснувшуюся вкладку и забирает готовое.
    pub fn update(&mut self, ctx: &egui::Context) {
        if self.tab().asleep {
            self.load(ctx, false);
        }
        self.receive(false);
    }

    /// Забирает готовое. `wait` — немного подождать, чтобы список не мигнул.
    pub fn receive(&mut self, wait: bool) {
        let view = self.view;
        let tab = self.tab_mut();
        if !tab.listing.is_reading() {
            return;
        }
        // Имя берём до замены списка: потом под тем же номером окажется другой файл.
        let selected = tab.selected_name();
        if tab.listing.receive(wait) {
            tab.arrange_keeping(view, selected);
        }
    }

    pub fn refresh(&mut self, ctx: &egui::Context) {
        if !self.tab().listing.is_reading() {
            self.load(ctx, true);
        }
    }

    /// Перечитывает папку, даже если она уже читается: в ней только что что-то изменилось.
    pub fn reload(&mut self, ctx: &egui::Context) {
        self.load(ctx, true);
    }

    pub fn go(&mut self, ctx: &egui::Context, path: PathBuf, select: Option<OsString>) {
        let path = long(&path);
        let tab = self.tab_mut();
        if path != tab.path || tab.disk.is_some() {
            let left = tab.visit();
            tab.back.push(left);
            tab.path = path;
            tab.forward.clear();
        }
        if tab.disk.is_some() {
            tab.switch(None, false);
        }
        tab.want = select;
        tab.filter.clear();
        self.load(ctx, false);
    }

    pub fn go_up(&mut self, ctx: &egui::Context) {
        if self.tab().disk.is_some() {
            // Над найденным — папка, из которой искали.
            return self.clear_filter();
        }
        let path = &self.tab().path;
        if let Some(parent) = path.parent().map(Path::to_owned) {
            let from = path.file_name().map(OsString::from);
            self.go(ctx, parent, from);
        }
    }

    pub fn go_history(&mut self, ctx: &egui::Context, back: bool) {
        let tab = self.tab_mut();
        let from = if back { &mut tab.back } else { &mut tab.forward };
        let Some(visit) = from.pop() else { return };
        let left = tab.visit();
        if back { &mut tab.forward } else { &mut tab.back }.push(left);
        tab.path = visit.path;
        if visit.search.is_some() || tab.disk.is_some() {
            let inside = visit.search.as_ref().is_some_and(|hunt| hunt.inside);
            tab.switch(visit.search.as_ref().map(|hunt| hunt.root.clone()), inside);
        }
        tab.filter = visit.search.map(|hunt| hunt.text).unwrap_or_default();
        tab.want = visit.selected;
        self.load(ctx, false);
    }

    pub fn set_filter(&mut self, filter: &str) {
        let view = self.view;
        let tab = self.tab_mut();
        if tab.filter != filter {
            tab.filter = filter.to_owned();
            tab.to_top = true;
            if tab.disk.is_some() {
                // Прошлое найденное видно, пока не готово новое, если подходит и под него.
                tab.seek = Some(Renew::IfOld);
                tab.marks.clear();
            }
            tab.arrange(view);
        }
    }

    /// Показывает папку целиком; поиск по диску закрывается.
    pub fn clear_filter(&mut self) {
        if self.tab().disk.is_some() {
            self.search_on(None, false);
            self.tab_mut().filter.clear();
        } else {
            self.set_filter("");
        }
    }

    /// Ищет то же самое на всём диске или, без `disk`, снова в папке. `inside` — внутри файлов.
    pub fn search_on(&mut self, disk: Option<PathBuf>, inside: bool) {
        let tab = self.tab_mut();
        if tab.disk == disk && tab.inside == inside {
            return;
        }
        if disk.is_some() {
            // «Назад» из найденного ведёт в папку, из которой искали.
            let left = tab.visit();
            tab.back.push(left);
            tab.forward.clear();
        } else {
            tab.back.pop_if(|visit| visit.path == tab.path && visit.search.is_none());
        }
        tab.switch(disk, inside);
    }

    pub fn sort_by(&mut self, sort: SortBy) {
        // Большие и новые обычно интереснее, поэтому они сразу сверху.
        self.view.descending = match self.view.sort == sort {
            true => !self.view.descending,
            false => !matches!(sort, SortBy::Name | SortBy::Kind),
        };
        self.view.sort = sort;
        self.arrange_all();
    }

    pub fn show_tiles(&mut self, on: bool) {
        self.view.tiles = on;
        let tab = self.tab_mut();
        tab.reveal = tab.cursor.is_some();
        tab.to_top = !tab.reveal;
    }

    pub fn show_hidden(&mut self, on: bool) {
        self.view.hidden = on;
        // Поиск по диску скрытое пропускает, поэтому ищет заново.
        self.tabs.iter_mut().filter(|t| t.disk.is_some()).for_each(|t| t.seek = Some(Renew::No));
        self.arrange_all();
    }

    pub fn arrange_all(&mut self) {
        let view = self.view;
        self.tabs.iter_mut().for_each(|tab| tab.arrange(view));
        self.tab_mut().reveal = true;
    }
}
