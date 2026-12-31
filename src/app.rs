//! Окно: верхняя строка, места и диски слева, одна или две панели с вкладками.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange, LayoutJob, TextWrapping};
use egui::{
    Align, Align2, Color32, Event, FocusDirection, FontId, Id, Key, Layout, Modifiers, PointerButton,
    Pos2, Rect, Response, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2,
    ViewportCommand,
};

use crate::archive;
use crate::compare::Compare;
use crate::dialog::{self, Progress};
use crate::drag::{self, Over};
use crate::inside;
use crate::folder::{Entry, Known, SortBy, Watcher};
use crate::format;
use crate::icons::{self, IconId, Icons};
use crate::lang::{Text, is_english, say, set_english, tr};
use crate::locks::Holders;
use crate::map::Map;
use crate::menu::{Answer, Menus, Ours, Target, What};
use crate::names::{self, Names};
use crate::ops::{self, Busy, Outcome, Step, Work};
use crate::pane::{Pane, Tab, name_of};
use crate::places::{self, Drives, Place};
use crate::prefs::Prefs;
use crate::search::{self, Renew, Searcher};
use crate::preview::{About, Ask, File, Preview, Turn};
use crate::sizes::Sizes;
use crate::sum::Sum;
use crate::thumbs::{self, Thumbs};
use crate::twins::Twins;
use crate::update::Update;
use crate::watch::Watch;
use crate::{explorer, pack, shell, shortcut, version};

pub const ACCENT: Color32 = Color32::from_rgb(78, 140, 255);
const ERROR: Color32 = Color32::from_rgb(215, 80, 70);
pub const ROW: f32 = 28.0;
/// Верхняя полоса: она же заголовок окна.
/// Плитка с миниатюрой: наименьшая ширина и высота.
const TILE: Vec2 = Vec2::new(122.0, 146.0);

const TOP: f32 = 48.0;
const SIDE: f32 = 196.0;
const TABS: f32 = 42.0;
const FOOTER: f32 = 30.0;
const BAR: f32 = 48.0;
/// Просвет между карточками.
const GAP: f32 = 8.0;
/// Ширина кнопок окна вместе с просветами.
pub const WINDOW_BUTTON: f32 = 42.0;

/// Значки из шрифта Windows.
pub mod glyph {
    pub const BACK: &str = "\u{E72B}";
    pub const FORWARD: &str = "\u{E72A}";
    pub const UP: &str = "\u{E74A}";
    pub const SEARCH: &str = "\u{E721}";
    pub const EYE: &str = "\u{E890}";
    pub const GEAR: &str = "\u{E713}";
    pub const COMPARE: &str = "\u{E8AB}";
    pub const CLEAR: &str = "\u{E711}";
    pub const COPY: &str = "\u{E8C8}";
    pub const MOVE: &str = "\u{E8DE}";
    pub const CUT: &str = "\u{E8C6}";
    pub const PASTE: &str = "\u{E77F}";
    pub const LIST: &str = "\u{E8FD}";
    pub const TILES: &str = "\u{E80A}";
    pub const NEW: &str = "\u{E8F4}";
    pub const RENAME: &str = "\u{E8AC}";
    pub const BIN: &str = "\u{E74D}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const NEXT: &str = "\u{E76C}";
    pub const OPEN: &str = "\u{E8A7}";
    pub const PAGE: &str = "\u{E7C3}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const SOUND: &str = "\u{E767}";
    pub const MUTE: &str = "\u{E74F}";
    pub const MUSIC: &str = "\u{E8D6}";
}
/// Сколько последних действий можно отменить.
const HISTORY: usize = 50;
/// После долгой операции выделение не трогаем: человек уже занят другим.
/// В тестах предела нет: на занятом компьютере и мелочь может длиться дольше.
const SELECT_WITHIN: Duration = Duration::from_secs(if cfg!(test) { 600 } else { 3 });
pub const OBJECTS: format::Forms = (["объект", "объекта", "объектов"], ["item", "items"]);
const FILES: format::Forms = (["файл", "файла", "файлов"], ["file", "files"]);
const FOLDERS: format::Forms = (["папка", "папки", "папок"], ["folder", "folders"]);
/// Как часто проверять, не изменились ли открытые папки.
const WATCH: Duration = Duration::from_secs(1);
/// Папки больше этой сами перечитываются, только когда в них что-то добавили или убрали.
const SMALL: usize = 5000;

/// Что сделать с папкой или файлом. Выполняется после рисования кадра.
enum Action {
    /// Язык интерфейса: `true` — английский.
    Language(bool),
    /// Открыть строку списка: папку здесь, файл в его программе.
    Enter(usize, PathBuf),
    Go(PathBuf),
    NewTab(usize, PathBuf),
    CloseTab(usize, usize),
    OtherPane(usize, PathBuf),
    ShowInExplorer(PathBuf),
    /// Открыть папку, в которой лежит найденное.
    Reveal(usize, PathBuf),
    /// Где искать набранное.
    Seek(usize, Where),
    /// Открыть в той программе, которая для этого назначена в Windows.
    Launch(PathBuf),
    /// Второе — выделить ли результат.
    Work(Work, bool),
    ToOther { cut: bool },
    Clip { cut: bool },
    Paste,
    Rename,
    /// Новая папка в открытой.
    NewFolder,
    Recycle,
    /// Спросить, удалять ли выделенное насовсем.
    Erase,
    Undo,
    Look,
    /// Меню Windows для выделенного, для этого пути или для открытой папки.
    System(On),
    Properties(On),
    /// Добавить папку в избранное или убрать оттуда.
    Star(PathBuf),
    /// Пустой текстовый файл в открытой папке.
    NewFile,
    /// Сложить выделенное в архив.
    Pack,
    /// Достать из архива всё.
    Unpack(PathBuf),
    /// Остановить архивирование или распаковку.
    StopTask,
    /// Кто держит выделенное.
    Holders,
    Sum(PathBuf),
    /// Сравнить папки в двух панелях.
    Compare,
    /// Найти одинаковые файлы в этой папке.
    Twins(PathBuf),
    Terminal(PathBuf),
    /// Карта: что занимает место в этой папке.
    Map(PathBuf),
}

/// Окошко с отчётом поверх списка.
pub enum Tool {
    Holders(Holders),
    Sum(Sum),
    Compare(Compare),
    Twins(Twins),
    Map(Map),
}

impl Tool {
    fn ui(&mut self, ctx: &egui::Context) -> Option<dialog::Ask> {
        match self {
            Self::Holders(tool) => tool.ui(ctx),
            Self::Sum(tool) => tool.ui(ctx),
            Self::Compare(tool) => tool.ui(ctx),
            Self::Twins(tool) => tool.ui(ctx),
            Self::Map(tool) => tool.ui(ctx),
        }
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        match self {
            Self::Holders(tool) => tool.is_working(),
            Self::Sum(tool) => tool.is_working(),
            Self::Compare(tool) => tool.is_working(),
            Self::Twins(tool) => tool.is_working(),
            Self::Map(tool) => tool.is_working(),
        }
    }
}

/// Долгая работа с архивом: её ход виден внизу, и её можно остановить.
struct Task {
    title: &'static str,
    progress: Arc<Progress>,
}

/// Где идёт поиск.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Where {
    Folder,
    /// Внутри файлов этой папки и всех вложенных.
    Inside,
    Disk,
}

/// Что сделать с тем, что достали из архива.
enum After {
    Copy(PathBuf),
    Clip,
    Open,
}

/// Чем закончилось: файлы, уже лежащие во временной папке, или ошибка.
type Unpacked = (After, Result<Vec<PathBuf>, String>);

#[derive(Clone)]
enum On {
    /// Второе — просили с клавиатуры, мышь может быть где угодно.
    Selected { keys: bool },
    Path(PathBuf),
    Inside,
}

/// Куда упадут файлы, если отпустить кнопку сейчас.
struct Landing {
    path: PathBuf,
    pane: Option<usize>,
    /// Что подсветить.
    rect: Rect,
}

/// Рамка, которой выделяют файлы с зажатой левой кнопкой.
struct Band {
    pane: usize,
    tab: u64,
    /// Где её начали: от начала списка, чтобы прокрутка не сдвигала.
    from: Vec2,
    before: HashSet<OsString>,
    flip: bool,
    /// Что уже выделено: первая и последняя линия, первый и последний столбец.
    rows: Option<[usize; 4]>,
}

/// Имя, которое сейчас правят прямо в списке.
struct Rename {
    pane: usize,
    tab: u64,
    folder: PathBuf,
    name: OsString,
    text: String,
    /// Поле только что появилось: взять ввод на себя.
    fresh: bool,
    drawn: bool,
}

/// Вопрос перед удалением насовсем.
struct Confirm {
    paths: Vec<PathBuf>,
    /// Просили убрать в корзину, но её здесь нет.
    no_bin: bool,
    /// Какую кнопку нажмёт Enter.
    yes: bool,
}

/// Законченная операция.
struct Finished {
    outcome: Outcome,
    /// «Скопировано» и «копирование»: для сообщения и для отмены.
    words: [&'static str; 2],
    what: String,
    undo: bool,
    select: bool,
    /// Создавали папку: ей сразу дают имя.
    new: bool,
    started: Instant,
    /// Панель и вкладка, из которой всё началось, и строка, на которую встать.
    from: (usize, u64, Option<OsString>),
    /// Вырезанное вставлено: буфер больше не нужен.
    clear: bool,
    /// Закончилась работа с архивом.
    task: bool,
}

struct Message {
    text: String,
    is_error: bool,
}

pub struct App {
    pub window: Arc<AtomicIsize>,
    pub panes: [Pane; 2],
    pub active: usize,
    pub two: bool,
    omni: String,
    /// Строку сейчас правят, менять её текст нельзя.
    typing: bool,
    places: Vec<Place>,
    favorites: Vec<PathBuf>,
    /// Есть ли строка «Открыть в FilerMan» в меню Проводника. `None` — ещё не смотрели.
    in_explorer: Option<bool>,
    update: Update,
    drives: Drives,
    letters: u32,
    icons: Icons,
    thumbs: Thumbs,
    watcher: Watcher,
    watch: Watch,
    /// Папка панели изменилась, но ещё не перечитана.
    stale: [Option<PathBuf>; 2],
    pub sizes: Sizes,
    pub searcher: Searcher,
    /// Тесты ищут не на диске, а в своей папке.
    #[cfg(test)]
    pub disk: Option<PathBuf>,
    /// Какие вкладки и папки были видны в прошлом кадре.
    open: [Option<(u64, PathBuf)>; 2],
    checked: Instant,
    focused: bool,
    message: Option<Message>,
    pub busy: Arc<Busy>,
    finished: (Sender<Finished>, Receiver<Finished>),
    unpacked: (Sender<Unpacked>, Receiver<Unpacked>),
    /// Что можно отменить, последнее в конце.
    history: Vec<(String, Vec<Step>)>,
    rename: Option<Rename>,
    /// Окошко с новыми именами сразу для многих файлов.
    names: Option<Names>,
    pub tool: Option<Tool>,
    task: Option<Task>,
    /// Новая папка, которая вот-вот появится в списке: панель, вкладка и имя.
    naming: Option<(usize, u64, OsString)>,
    menus: Menus,
    /// Где на экране выделенная строка.
    focus_at: Pos2,
    confirm: Option<Confirm>,
    band: Option<Band>,
    /// Файлы, которые держат над окном, и место под ними.
    over: Option<Over>,
    landing: Option<Landing>,
    /// Просмотр открыт и следует за выделением.
    pub preview: Option<Preview>,
    volume: f32,
    errors: (Sender<String>, Receiver<String>),
    actions: Vec<Action>,
    now: u64,
    /// Сколько строк помещается в панели, для PageUp и PageDown.
    page: usize,
    /// Сколько плиток в ряду; у списка — одна.
    cols: usize,
    /// Тесты проверяют, что должно открыться, но ничего не запускают.
    #[cfg(test)]
    pub opened: Vec<PathBuf>,
    #[cfg(test)]
    pub clipboard: Option<(Vec<PathBuf>, bool)>,
    #[cfg(test)]
    pub terminals: Vec<PathBuf>,
    #[cfg(test)]
    pub binned: Vec<Step>,
    #[cfg(test)]
    pub system: Vec<(Target, What)>,
}

impl App {
    pub fn new(ctx: &egui::Context, prefs: &Prefs) -> Self {
        let places = places::places();
        let root = PathBuf::from(std::env::var("SystemDrive").unwrap_or("C:".into()) + "\\");
        let home = |title| {
            let place = places.iter().find(|p| p.title.0 == title);
            place.map_or(root.as_path(), |p| p.path.as_path())
        };
        let mut panes =
            [("Загрузки", 0), ("Документы", 1)].map(|(title, n)| Pane::new(&prefs.panes[n], home(title)));
        let shown = if prefs.two { 0..2 } else { prefs.active..prefs.active + 1 };
        panes[shown].iter_mut().for_each(|pane| pane.update(ctx));
        Self {
            window: Arc::new(AtomicIsize::new(0)),
            panes,
            active: prefs.active,
            two: prefs.two,
            omni: String::new(),
            typing: false,
            places,
            favorites: prefs.favorites.clone(),
            in_explorer: None,
            update: Update::new(crate::REPO),
            drives: Drives::start(ctx.clone()),
            letters: places::letters(),
            icons: Icons::start(ctx),
            watcher: Watcher::start(ctx.clone()),
            watch: Watch::start(ctx.clone()),
            stale: [None, None],
            sizes: Sizes::default(),
            searcher: Searcher::default(),
            #[cfg(test)]
            disk: None,
            open: [None, None],
            checked: Instant::now(),
            focused: true,
            message: None,
            busy: Arc::default(),
            finished: channel(),
            unpacked: channel(),
            history: Vec::new(),
            rename: None,
            names: None,
            tool: None,
            task: None,
            naming: None,
            menus: Menus::new(),
            focus_at: Pos2::ZERO,
            confirm: None,
            band: None,
            over: None,
            landing: None,
            preview: None,
            volume: prefs.volume,
            errors: channel(),
            actions: Vec::new(),
            now: format::now(),
            page: 10,
            cols: 1,
            thumbs: Thumbs::new(),
            #[cfg(test)]
            opened: Vec::new(),
            #[cfg(test)]
            clipboard: None,
            #[cfg(test)]
            terminals: Vec::new(),
            #[cfg(test)]
            binned: Vec::new(),
            #[cfg(test)]
            system: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn draws_thumbs(&self) -> bool {
        self.thumbs.is_loading()
    }

    /// Выдуманные диски для картинок в описании.
    #[cfg(test)]
    pub fn pretend_drives(&mut self, drives: Vec<places::Drive>) {
        self.drives.list = drives;
    }

    pub fn prefs(&self, size: [f64; 2]) -> Prefs {
        let panes = [self.panes[0].prefs(), self.panes[1].prefs()];
        Prefs {
            size,
            two: self.two,
            active: self.active,
            volume: self.volume,
            english: is_english(),
            favorites: self.favorites.clone(),
            panes,
        }
    }

    /// Открывает то, с чем запустили программу: папку в новой вкладке или файл в его папке.
    pub fn open_asked(&mut self, text: &str) {
        // Из «"C:\"» получается «C:"»: черта перед кавычкой её отменяет.
        let text = text.trim().trim_matches('"');
        let here = std::env::current_dir().unwrap_or_default();
        if text.is_empty() {
            return;
        }
        let (path, select) = resolve(text, &here);
        let pane = self.pane();
        let same = pane.tab().path == path;
        if !same {
            pane.open_tab(path);
        }
        pane.tab_mut().select_later(select.into_iter().collect());
        if same {
            // Эта папка уже могла прочитаться, и сам список больше не обновится.
            let view = pane.view;
            pane.tab_mut().arrange(view);
        }
    }

    fn pane(&mut self) -> &mut Pane {
        &mut self.panes[self.active]
    }

    fn visible(&self) -> Vec<usize> {
        if self.two { vec![0, 1] } else { vec![self.active] }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.now = format::now();
        self.icons.receive(ctx.pixels_per_point());
        self.thumbs.receive(ctx.pixels_per_point());
        self.drives.receive();
        if let Some(error) = self.errors.1.try_iter().last() {
            self.fail(error);
        }
        while let Ok(finished) = self.finished.1.try_recv() {
            self.finish(&ctx, finished);
        }
        while let Ok((after, result)) = self.unpacked.1.try_recv() {
            self.use_unpacked(&ctx, after, result);
        }
        if let Some((ok, text)) = self.update.receive() {
            self.message = Some(Message { text, is_error: !ok });
        }
        for answer in self.menus.answers() {
            self.obey(&ctx, answer);
        }
        self.keys(&ctx);
        self.watch(&ctx);
        for n in self.visible() {
            self.panes[n].update(&ctx);
        }
        self.search(&ctx);
        self.count(&ctx);
        self.name_new();
        self.over = drag::over();
        self.landing = None;

        let all = ui.max_rect();
        ui.painter().rect_filled(all, 0.0, ui.visuals().panel_fill);
        let (top, rest) = all.split_top_bottom_at_y(all.top() + TOP);
        let (rest, bar) = rest.split_top_bottom_at_y(rest.bottom() - BAR);
        let (side, main) = rest.split_left_right_at_x(rest.left() + SIDE);
        let main = main.with_max_x(main.right() - GAP);
        if let Some(rename) = &mut self.rename {
            rename.drawn = false;
        }
        self.top(&mut area(ui, top, "top"));
        self.side(&mut area(ui, side.shrink2(Vec2::new(GAP, 0.0)), "side"));
        let visible = self.visible();
        let width = (main.width() + GAP) / visible.len() as f32;
        for (i, n) in visible.into_iter().enumerate() {
            let left = (main.left() + width * i as f32).round();
            let right = (main.left() + width * (i + 1) as f32 - GAP).round();
            let rect = Rect::from_x_y_ranges(left..=right, main.y_range());
            self.pane_ui(&mut area(ui, rect, ("pane", n)), n);
        }
        self.bar(&mut area(ui, bar.with_min_x(main.left()).shrink2(Vec2::new(0.0, GAP)), "bar"));
        if !version::is_11() && !ui.input(|i| i.viewport().maximized.unwrap_or(false)) {
            // Сверху рамки Windows больше нет, а край окна должен быть виден на любом фоне.
            // Windows 11 обводит окно сама и скругляет ему углы.
            let line = Stroke::new(1.0, ui.visuals().window_stroke.color);
            ui.painter().hline(all.x_range(), all.top() + 0.5, line);
        }
        self.thumbs.send(&ctx);
        self.landing_ui(&ctx);
        self.preview_ui(&ctx, rest_of(all));
        self.confirm_ui(&ctx, all);
        self.names_ui(&ctx);
        self.tool_ui(&ctx);
        // Строка исчезла или открыта другая папка: править больше нечего.
        self.rename.take_if(|rename| !rename.drawn && !rename.fresh);
        for action in std::mem::take(&mut self.actions) {
            self.act(&ctx, action);
        }
    }

    /// Где искать, если искать на всём диске.
    fn disk_of(&self, path: &Path) -> PathBuf {
        #[cfg(test)]
        if let Some(disk) = &self.disk {
            return disk.clone();
        }
        path.ancestors().last().unwrap_or(path).to_owned()
    }

    /// Начинает поиск на диске, если текст изменился или имена диска обновились.
    fn search(&mut self, ctx: &egui::Context) {
        for n in self.visible() {
            let hidden = self.panes[n].view.hidden;
            let tab = self.panes[n].tab_mut();
            let Some(disk) = tab.disk.clone() else { continue };
            if tab.inside {
                let Some(renew) = tab.seek.take() else { continue };
                if tab.filter.trim().chars().count() < inside::SHORTEST {
                    tab.listing.clear();
                    tab.unselect();
                } else {
                    tab.listing.look_inside(ctx, &disk, &tab.filter, hidden, renew == Renew::No);
                }
                continue;
            }
            if tab.filter.trim().is_empty() {
                if tab.seek.take().is_some() {
                    tab.listing.clear();
                    tab.unselect();
                }
                continue;
            }
            if tab.seek.is_none() && !tab.listing.is_reading() {
                // Диск перечитан: найденное сверяется со свежими именами.
                let fresh = self.searcher.ready(&disk).is_some_and(|index| index.id != tab.index);
                tab.seek = fresh.then_some(Renew::No);
            }
            let Some(renew) = tab.seek.take() else { continue };
            let index = self.searcher.open(ctx, &disk, renew);
            tab.index = index.id;
            let known = index.is_done();
            let keep = known && !tab.listing.entries.is_empty();
            tab.listing.search(ctx, index, &tab.filter, hidden, keep);
            if known {
                // Имена уже в памяти: обычно всё находится раньше, чем рисуется кадр.
                self.panes[n].receive(true);
            }
        }
        let open: Vec<&Path> = self.panes.iter().flat_map(|p| &p.tabs).filter_map(|t| t.disk.as_deref()).collect();
        self.searcher.tidy(&open);
    }

    /// Размеры папок для открытых списков.
    fn count(&mut self, ctx: &egui::Context) {
        let visible = self.visible();
        for n in 0..2 {
            let tab = self.panes[n].tab();
            let now = visible.contains(&n).then(|| (tab.id, tab.path.clone()));
            if self.open[n] != now {
                if let Some((_, path)) = &now {
                    self.sizes.renew(path, false);
                }
                // Сообщение относилось к прошлой папке.
                self.message = None;
                self.open[n] = now;
            }
        }
        let open: Vec<&Path> = visible.iter().map(|&n| self.panes[n].tab().path.as_path()).collect();
        self.sizes.receive(ctx, &open);
        for n in visible {
            let view = self.panes[n].view;
            let tab = self.panes[n].tab_mut();
            // У архива размеры папок известны сразу.
            if tab.disk.is_some() || tab.zip {
                continue;
            }
            let versions = (tab.listing.version, self.sizes.version);
            if tab.filled == versions || tab.listing.is_reading() {
                continue;
            }
            self.sizes.fill(ctx, &tab.path, &mut tab.listing.entries, view.hidden);
            // Пока идёт подсчёт, строки не прыгают под мышью: порядок меняется один раз в конце.
            let changed = tab.filled.0 != versions.0;
            if view.sort == SortBy::Size && (changed || !self.sizes.is_counting(&tab.path)) {
                tab.arrange(view);
            }
            tab.filled = (tab.listing.version, self.sizes.version);
        }
    }

    fn watch(&mut self, ctx: &egui::Context) {
        let visible = self.visible();
        let tabs = visible.iter().map(|&n| self.panes[n].tab());
        let mut open: Vec<_> = tabs
            .filter(|tab| tab.disk.is_none() && !tab.zip)
            .map(|tab| (tab.path.clone(), tab.listing.entries.len()))
            .collect();
        open.dedup_by(|a, b| a.0 == b.0);
        self.watch.follow(open);
        for path in self.watcher.changed().into_iter().chain(self.watch.changed()) {
            for &n in &visible {
                if self.panes[n].tab().path == path && self.panes[n].tab().disk.is_none() {
                    self.stale[n] = Some(path.clone());
                }
            }
        }
        for n in visible {
            // Если папка как раз читается, она перечитается сразу после.
            let tab = self.panes[n].tab();
            if self.stale[n].is_some() && !tab.listing.is_reading() {
                let same = self.stale[n].take().is_some_and(|path| path == tab.path);
                if same && tab.disk.is_none() {
                    self.panes[n].refresh(ctx);
                }
            }
        }
        let focused = ctx.input(|i| i.focused);
        if focused && !self.focused {
            // Вернулись в окно: у файлов могли измениться размер и дата.
            self.drives.refresh();
            for n in self.visible() {
                // Поиск внутри файлов слишком долгий, чтобы повторять его без просьбы.
                if self.panes[n].tab().listing.entries.len() < SMALL && !self.panes[n].tab().inside {
                    self.panes[n].refresh(ctx);
                }
            }
        }
        self.focused = focused;
        if self.checked.elapsed() >= WATCH {
            self.checked = Instant::now();
            let letters = places::letters();
            if letters != self.letters {
                self.letters = letters;
                self.drives.refresh();
            }
            for n in self.visible() {
                let tab = self.panes[n].tab();
                if !tab.listing.is_reading() && tab.disk.is_none() {
                    self.watcher.ask(&tab.path, tab.listing.stamp);
                }
            }
        }
        ctx.request_repaint_after(WATCH);
    }

    fn act(&mut self, ctx: &egui::Context, action: Action) {
        self.message = None;
        let changes = matches!(
            action,
            Action::Rename | Action::Recycle | Action::Erase | Action::NewFolder | Action::NewFile | Action::Paste | Action::Pack
                | Action::ToOther { cut: true } | Action::Clip { cut: true }
                | Action::System(On::Selected { .. } | On::Inside) | Action::Properties(On::Selected { .. } | On::Inside)
        );
        if changes && self.pane().tab().zip {
            return self.fail(READ_ONLY.get().into());
        }
        match action {
            Action::Enter(n, path) => {
                self.active = n;
                let tab = self.panes[n].tab();
                let is_dir = tab.listing.entries.iter().any(|e| e.is_dir && tab.path_of(e) == path);
                if is_dir {
                    return self.panes[n].go(ctx, path, None);
                }
                if archive::is_inside(&path) {
                    return self.unpack(ctx, vec![path], After::Open);
                }
                if archive::is_zip(&path) && path.is_file() {
                    return self.panes[n].go(ctx, path, None);
                }
                // Ярлык на папку открываем здесь же, а не в Проводнике.
                match shortcut::target(&path).filter(|t| t.is_dir()) {
                    Some(target) => self.panes[n].go(ctx, target, None),
                    None => self.open(ctx, path),
                }
            }
            Action::Go(path) => self.pane().go(ctx, path, None),
            Action::NewTab(n, path) => {
                self.active = n;
                self.panes[n].open_tab(path);
            }
            Action::CloseTab(n, at) => self.panes[n].close_tab(at),
            Action::OtherPane(n, path) => {
                self.two = true;
                self.active = 1 - n;
                self.pane().go(ctx, path, None);
            }
            Action::Reveal(n, path) => {
                self.active = n;
                if let Some(folder) = path.parent() {
                    self.panes[n].go(ctx, folder.to_owned(), path.file_name().map(OsString::from));
                }
            }
            Action::Launch(path) => self.open(ctx, path),
            Action::Seek(n, place) => {
                self.active = n;
                let path = self.panes[n].tab().path.clone();
                if place == Where::Inside && self.panes[n].tab().zip {
                    return self.fail(tr("Внутри архива искать по содержимому нельзя", "Cannot search inside files of an archive").into());
                }
                let root = match place {
                    Where::Folder => None,
                    Where::Inside => Some(path),
                    Where::Disk => Some(self.disk_of(&path)),
                };
                self.panes[n].search_on(root, place == Where::Inside);
                self.omni = self.panes[n].tab().filter.clone();
                self.focus_omni(ctx, false);
            }
            Action::ShowInExplorer(path) => {
                // О том, что лежит внутри архива, Проводник по такому пути не узнает.
                let path = archive::split(&path).map_or(path, |(zip, _)| zip);
                self.in_background(ctx, move |_| shell::show_in_folder(&path));
            }
            Action::Work(work, select) => self.start(ctx, work, select),
            Action::ToOther { cut } => {
                let to = self.panes[1 - self.active].tab();
                if to.disk.is_some() {
                    return self.fail(tr("В другой панели открыт поиск, а не папка", "The other pane shows a search, not a folder").into());
                }
                let to = to.path.clone();
                self.transfer(ctx, self.selected_paths(), to, cut);
            }
            Action::Clip { cut } => self.clip(ctx, self.selected_paths(), cut),
            Action::Paste if self.pane().tab().disk.is_some() => {
                self.fail(tr("Здесь результаты поиска. Чтобы вставить, откройте папку", "These are search results. Open a folder to paste").into());
            }
            Action::Paste => match self.read_clipboard() {
                Some((paths, cut)) => {
                    let to = self.pane().tab().path.clone();
                    self.transfer(ctx, paths, to, cut);
                }
                None => self.fail(tr("В буфере нет файлов", "There are no files on the clipboard").into()),
            },
            Action::Rename => self.begin_rename(),
            Action::Recycle => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.start(ctx, Work::Recycle(paths), true);
                }
            }
            Action::NewFolder | Action::NewFile if self.pane().tab().disk.is_some() => {
                self.fail(tr("Здесь результаты поиска. Откройте папку, в которой это нужно создать", "These are search results. Open the folder where you want to create it").into());
            }
            Action::NewFolder | Action::NewFile => {
                // Среди отобранных по имени новое не было бы видно.
                self.pane().clear_filter();
                let to = self.pane().tab().path.clone();
                let work = if matches!(action, Action::NewFolder) { Work::NewFolder(to) } else { Work::NewFile(to) };
                self.start(ctx, work, true);
            }
            Action::Erase => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.confirm = Some(Confirm { paths, no_bin: false, yes: false });
                }
            }
            Action::Look => {
                if self.pane().tab().selected().is_some() {
                    self.preview = Some(Preview::start(ctx.clone(), self.volume));
                }
            }
            Action::Undo => self.undo(ctx),
            Action::Pack => {
                let paths = self.selected_paths();
                let Some(first) = paths.first() else { return };
                let what = if paths.len() == 1 { name_of(first) } else { format::count(paths.len(), OBJECTS) };
                let words = [tr("Создан архив", "Archive created"), tr("создание архива", "creating an archive")];
                self.run_task(ctx, tr("Сжимаю", "Compressing"), words, what, move |progress| pack::pack(&paths, progress));
            }
            Action::Unpack(path) => {
                let words = [tr("Распаковано", "Extracted"), tr("распаковка", "extracting")];
                self.run_task(ctx, tr("Распаковываю", "Extracting"), words, name_of(&path), move |progress| pack::unpack(&path, progress));
            }
            Action::StopTask => {
                if let Some(task) = &self.task {
                    task.progress.stop();
                }
            }
            Action::Holders => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.tool = Some(Tool::Holders(Holders::start(ctx, paths)));
                }
            }
            Action::Sum(path) => self.tool = Some(Tool::Sum(Sum::start(ctx, path))),
            Action::Compare => {
                if !self.two {
                    return self.fail(tr("Откройте вторую панель, а в ней папку для сравнения", "Open the second pane with the folder to compare").into());
                }
                let tabs = [self.panes[0].tab(), self.panes[1].tab()];
                if tabs.iter().any(|tab| tab.zip || tab.disk.is_some()) {
                    return self.fail(tr("Сравнить можно только две обычные папки, не архив и не поиск", "Only two ordinary folders can be compared, not an archive or a search").into());
                }
                match Compare::start(ctx, tabs[0].path.clone(), tabs[1].path.clone()) {
                    Ok(tool) => self.tool = Some(Tool::Compare(tool)),
                    Err(error) => self.fail(error),
                }
            }
            Action::Twins(path) => match Twins::start(ctx, path, self.pane().view.hidden) {
                Ok(tool) => self.tool = Some(Tool::Twins(tool)),
                Err(error) => self.fail(error),
            },
            Action::Map(path) => self.tool = Some(Tool::Map(Map::start(ctx, path))),
            #[cfg(test)]
            Action::Terminal(path) => self.terminals.push(path),
            #[cfg(not(test))]
            Action::Terminal(path) => self.in_background(ctx, move |window| shell::terminal(window, &path)),
            Action::Language(english) => {
                set_english(english);
                self.message = None;
                // Подписи дисков готовит фоновый поток.
                self.drives.refresh();
                #[cfg(not(test))]
                if explorer::is_on() {
                    let _ = explorer::set(true);
                }
                ctx.request_repaint();
            }
            Action::Star(path) => match self.favorites.iter().position(|p| *p == path) {
                Some(at) => _ = self.favorites.remove(at),
                None => self.favorites.push(path),
            },
            Action::System(on) => self.system(ctx, on, false),
            Action::Properties(on) => self.system(ctx, on, true),
        }
        ctx.request_repaint();
    }

    /// Меню Windows или сразу «Свойства».
    fn system(&mut self, ctx: &egui::Context, on: On, properties: bool) {
        let tab = self.panes[self.active].tab();
        let keys = matches!(on, On::Selected { keys: true });
        let target = match on {
            On::Path(path) => Target::Files(vec![path]),
            On::Selected { .. } if tab.selected().is_some() || !tab.marks.is_empty() => {
                Target::Files(self.selected_paths())
            }
            // Свойства самой открытой папки.
            _ if properties => Target::Files(vec![tab.path.clone()]),
            _ if tab.disk.is_some() => return,
            _ => Target::Inside(tab.path.clone()),
        };
        let what = match properties {
            true => What::Properties,
            false => {
                let mouse = ctx.input(|i| i.pointer.latest_pos()).filter(|_| !keys);
                let at = mouse.unwrap_or(self.focus_at) * ctx.pixels_per_point();
                let more = ctx.input(|i| i.modifiers.shift) && !keys;
                What::Show { at: (at.x as i32, at.y as i32), more }
            }
        };
        #[cfg(test)]
        self.system.push((target, what));
        #[cfg(not(test))]
        self.menus.ask(ctx, self.window.load(Ordering::Relaxed), target, what);
    }

    /// Выполняет то, что выбрали в меню Windows, своими средствами: с отменой и без лишних окон.
    pub fn obey(&mut self, ctx: &egui::Context, answer: Answer) {
        self.message = None;
        let (ours, target) = match answer {
            Answer::Failed(error) => return self.fail(error),
            Answer::Ours(ours, target) => (ours, target),
        };
        let (Target::Files(paths), inside) = (match target {
            Target::Inside(path) => (Target::Files(vec![path]), true),
            files => (files, false),
        }) else {
            return;
        };
        match ours {
            Ours::Open => self.actions.extend(paths.into_iter().next().map(Action::Go)),
            Ours::Cut => self.clip(ctx, paths, true),
            Ours::Copy => self.clip(ctx, paths, false),
            Ours::Recycle => self.start(ctx, Work::Recycle(paths), true),
            Ours::Paste => {
                let to = paths.into_iter().next().filter(|path| inside || path.is_dir());
                match self.read_clipboard().zip(to) {
                    Some(((paths, cut), to)) => self.transfer(ctx, paths, to, cut),
                    None => self.fail(tr("В буфере нет файлов", "There are no files on the clipboard").into()),
                }
            }
        }
    }

    fn fail(&mut self, text: String) {
        self.message = Some(Message { text, is_error: true });
    }

    fn tell(&mut self, text: String) {
        self.message = Some(Message { text, is_error: false });
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let tab = self.panes[self.active].tab();
        tab.selection().into_iter().map(|e| tab.path_of(e)).collect()
    }

    /// Достаёт файлы из архива в фоне, а потом делает с ними то, о чём просили.
    fn unpack(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, after: After) {
        self.tell(tr("Достаю из архива…", "Extracting from the archive…").into());
        let (ctx, done, busy) = (ctx.clone(), self.unpacked.0.clone(), Arc::clone(&self.busy));
        busy.begin();
        std::thread::spawn(move || {
            let result = archive::take_out(&paths);
            if let (After::Open, Ok(files)) = (&after, &result) {
                // Правки во временной копии пропали бы: пусть программа сразу попросит другое имя.
                for file in files {
                    if let Ok(about) = file.metadata() {
                        let mut rights = about.permissions();
                        rights.set_readonly(true);
                        let _ = std::fs::set_permissions(file, rights);
                    }
                }
            }
            let _ = done.send((after, result));
            busy.end();
            ctx.request_repaint();
        });
    }

    fn use_unpacked(&mut self, ctx: &egui::Context, after: After, result: Result<Vec<PathBuf>, String>) {
        self.message = None;
        match (after, result) {
            (_, Err(error)) => self.fail(say!("Не получилось достать из архива: {error}", "Could not extract from the archive: {error}")),
            (After::Copy(to), Ok(paths)) => self.start(ctx, Work::Copy(paths, to), true),
            (After::Clip, Ok(paths)) => self.clip(ctx, paths, false),
            (After::Open, Ok(paths)) => paths.into_iter().for_each(|path| self.open(ctx, path)),
        }
    }

    fn transfer(&mut self, ctx: &egui::Context, mut paths: Vec<PathBuf>, to: PathBuf, cut: bool) {
        if archive::split(&to).is_some() {
            return self.fail(READ_ONLY.get().into());
        }
        if paths.first().is_some_and(|path| archive::is_inside(path)) {
            return self.unpack(ctx, paths, After::Copy(to));
        }
        if cut {
            paths.retain(|path| path.parent() != Some(&to));
            if paths.is_empty() {
                return self.fail(tr("Файлы уже лежат в этой папке", "The files are already in this folder").into());
            }
        }
        if !paths.is_empty() {
            let work = if cut { Work::Move(paths, to) } else { Work::Copy(paths, to) };
            self.start(ctx, work, true);
        }
    }

    fn undo(&mut self, ctx: &egui::Context) {
        if self.busy.is_busy() {
            return self.fail(tr("Сначала дождитесь конца текущей операции", "Wait for the current operation to finish first").into());
        }
        match self.history.pop() {
            Some((what, steps)) => self.launch(ctx, Work::Undo(steps), [tr("Отменено", "Undone"), ""], what, true),
            None => self.tell(tr("Отменять нечего", "Nothing to undo").into()),
        }
    }

    fn start(&mut self, ctx: &egui::Context, work: Work, select: bool) {
        let many: Vec<PathBuf>;
        let (words, paths) = match &work {
            Work::Copy(paths, _) => ([tr("Скопировано", "Copied"), tr("копирование", "copying")], &paths[..]),
            Work::Move(paths, _) => ([tr("Перемещено", "Moved"), tr("перемещение", "moving")], &paths[..]),
            Work::Rename(path, _) => ([tr("Переименовано", "Renamed"), tr("переименование", "renaming")], std::slice::from_ref(path)),
            Work::Names(list) => {
                many = list.iter().map(|(path, _)| path.clone()).collect();
                ([tr("Переименовано", "Renamed"), tr("переименование", "renaming")], &many[..])
            }
            Work::Recycle(paths) => ([tr("В корзине", "In the Recycle Bin"), tr("удаление", "deleting")], &paths[..]),
            Work::Erase(paths) => ([ERASED.get(), ""], &paths[..]),
            Work::NewFolder(to) => ([tr("Создана папка", "Folder created"), tr("создание папки", "creating a folder")], std::slice::from_ref(to)),
            Work::NewFile(to) => ([tr("Создан файл", "File created"), tr("создание файла", "creating a file")], std::slice::from_ref(to)),
            Work::Sync(list) => {
                many = list.iter().map(|(from, _)| from.clone()).collect();
                ([tr("Скопировано", "Copied"), tr("копирование", "copying")], &many[..])
            }
            Work::Undo(_) => return,
        };
        let what = match paths {
            [path] => name_of(path),
            _ => format::count(paths.len(), OBJECTS),
        };
        self.launch(ctx, work, words, what, select);
    }

    fn launch(
        &mut self,
        ctx: &egui::Context,
        work: Work,
        words: [&'static str; 2],
        what: String,
        select: bool,
    ) {
        let tab = self.panes[self.active].tab();
        let from = (self.active, tab.id, tab.neighbour());
        let new = matches!(work, Work::NewFolder(_) | Work::NewFile(_));
        let undo = matches!(work, Work::Undo(_));
        let clear = match (&work, self.read_clipboard()) {
            (Work::Move(paths, _), Some((clip, true))) => *paths == clip,
            _ => false,
        };
        let (ctx, done, busy) = (ctx.clone(), self.finished.0.clone(), Arc::clone(&self.busy));
        let window = self.window.load(Ordering::Relaxed);
        let started = Instant::now();
        // Переименовать или убрать папку Windows не даст, пока мы следим за папкой внутри неё.
        let pause = (!matches!(work, Work::Copy(..) | Work::Sync(_) | Work::NewFolder(_) | Work::NewFile(_))).then(|| self.watch.pause());
        busy.begin();
        std::thread::spawn(move || {
            pause.iter().for_each(|pause| pause.wait());
            let outcome = ops::run(window, work, cfg!(test));
            drop(pause);
            let _ = done.send(Finished { outcome, words, what, undo, select, new, started, from, clear, task: false });
            busy.end();
            ctx.request_repaint();
        });
    }

    /// Долгая работа с архивом. Одновременно идёт только одна.
    fn run_task(
        &mut self,
        ctx: &egui::Context,
        title: &'static str,
        words: [&'static str; 2],
        what: String,
        work: impl FnOnce(&Progress) -> Outcome + Send + 'static,
    ) {
        if self.task.is_some() {
            return self.fail(tr("Сначала дождитесь конца работы с прошлым архивом", "Wait for the previous archive to finish first").into());
        }
        let progress = Arc::new(Progress::default());
        self.task = Some(Task { title, progress: Arc::clone(&progress) });
        let from = (self.active, self.panes[self.active].tab().id, None);
        let (ctx, done, busy) = (ctx.clone(), self.finished.0.clone(), Arc::clone(&self.busy));
        let started = Instant::now();
        busy.begin();
        std::thread::spawn(move || {
            let outcome = work(&progress);
            let _ = done.send(Finished { outcome, words, what, undo: false, select: true, new: false, started, from, clear: false, task: true });
            busy.end();
            ctx.request_repaint();
        });
    }

    fn tool_ui(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.tool.as_mut().and_then(|tool| tool.ui(ctx)) else { return };
        match ask {
            dialog::Ask::Close => self.tool = None,
            dialog::Ask::Work(work) => {
                self.tool = None;
                self.actions.push(Action::Work(work, false));
            }
            dialog::Ask::Reveal(path) => {
                self.tool = None;
                self.actions.push(Action::Reveal(self.active, path));
            }
            dialog::Ask::Show(path) => self.actions.push(Action::ShowInExplorer(path)),
            dialog::Ask::Fail(text) => {
                self.tool = None;
                self.fail(text);
            }
        }
        ctx.request_repaint();
    }

    fn finish(&mut self, ctx: &egui::Context, done: Finished) {
        let Finished { outcome, words, mut what, undo, .. } = done;
        if done.task {
            self.task = None;
        }
        #[cfg(test)]
        self.binned.extend(outcome.steps.iter().filter(|_| undo).cloned());
        for step in outcome.steps.iter().chain(&outcome.left) {
            self.sizes.touched(&step.now);
            step.original.iter().for_each(|path| self.sizes.touched(path));
        }
        outcome.made.iter().chain(&outcome.erased).for_each(|path| self.sizes.touched(path));
        self.searcher.touched(&outcome.made);
        let erased = outcome.erased.len();
        let removed = !undo && (erased > 0 || outcome.steps.iter().any(|step| step.original.is_some()));
        let worked = !outcome.steps.is_empty() || outcome.replaced > 0 || erased > 0;
        if let ([made], true) = (&outcome.made[..], done.new || done.task) {
            what = name_of(made);
            let (pane, tab, _) = done.from;
            self.naming = made.file_name().filter(|_| done.new).map(|name| (pane, tab, name.to_owned()));
        }
        let stuck = outcome.stuck;
        // Корзины не нашлось, и Windows спросила об удалении сама.
        let past = !undo && erased > 0 && outcome.steps.is_empty();
        let mut text = format!("{}: {what}", if past { ERASED.get() } else { words[0] });
        if !past && erased > 0 {
            text += &say!(". Мимо корзины: {}, это отменить нельзя", ". Past the Recycle Bin: {}, this cannot be undone", format::count(erased, OBJECTS));
        }
        if undo {
            if !outcome.left.is_empty() {
                self.history.push((what, outcome.left));
            }
        } else {
            if outcome.replaced > 0 {
                let count = format::count(outcome.replaced, OBJECTS);
                text += &say!(". Заменено или объединено: {count}, это отменить нельзя", ". Replaced or merged: {count}, this cannot be undone");
            }
            if !outcome.steps.is_empty() {
                self.history.push((format!("{} ({what})", words[1]), outcome.steps));
                if self.history.len() > HISTORY {
                    self.history.remove(0);
                }
            }
        }
        let ask = !undo && !outcome.no_bin.is_empty();
        if ask {
            self.confirm = Some(Confirm { paths: outcome.no_bin, no_bin: true, yes: false });
        }
        match outcome.error {
            Some(_) if ask => self.message = None,
            Some(error) if worked => self.fail(say!("Сделано не всё: {error}", "Not everything was done: {error}")),
            Some(error) => self.fail(say!("Не получилось: {error}", "Did not work: {error}")),
            None if worked => self.tell(text),
            // Пользователь сам отказался в окне Windows.
            None => self.tell(tr("Ничего не изменилось", "Nothing has changed").into()),
        }
        if !ask && !stuck.is_empty() {
            // Чаще всего файл просто открыт в другой программе: тогда скажем, в какой.
            self.in_background(ctx, move |_| crate::locks::blame(&stuck).map_or(Ok(()), Err));
        }
        if done.clear && worked {
            self.clear_clipboard();
        }
        let select = done.select && worked && done.started.elapsed() < SELECT_WITHIN;
        for n in self.visible() {
            let tab = self.panes[n].tab_mut();
            if select {
                // В найденном имена — это пути от корня диска, в папке — просто имена.
                let whole = tab.disk.is_some();
                let here = outcome.made.iter().filter_map(|path| path.strip_prefix(tab.base()).ok());
                let here = here.filter(|path| whole || path.components().count() == 1);
                let names: Vec<_> = here.map(|path| path.as_os_str().to_owned()).collect();
                // Скопированное остаётся выделенным на прежнем месте.
                let chosen = tab.selection();
                // Список мог обновиться раньше, и тогда выделения уже нет.
                let left = removed && chosen.is_empty()
                    || chosen.iter().any(|e| !tab.path_of(e).exists());
                if !names.is_empty() {
                    tab.select_later(names);
                } else if (n, tab.id) == (done.from.0, done.from.1) && left {
                    tab.select_later(done.from.2.iter().cloned().collect());
                }
            }
            self.panes[n].reload(ctx);
        }
        self.drives.refresh();
    }

    fn clip(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, cut: bool) {
        if paths.is_empty() {
            return;
        }
        if archive::is_inside(&paths[0]) {
            // Другим программам нужны настоящие файлы.
            return self.unpack(ctx, paths, After::Clip);
        }
        let what = format::count(paths.len(), OBJECTS);
        if !self.write_clipboard(paths, cut) {
            return self.fail(tr("Буфер обмена занят другой программой, попробуйте ещё раз", "Another program is using the clipboard, try again").into());
        }
        self.tell(match cut {
            true => say!("Вырезано: {what}. Ctrl+V переместит", "Cut: {what}. Ctrl+V will move"),
            false => say!("В буфере: {what}. Ctrl+V вставит копию", "On the clipboard: {what}. Ctrl+V will paste a copy"),
        });
    }

    #[cfg(not(test))]
    fn write_clipboard(&mut self, paths: Vec<PathBuf>, cut: bool) -> bool {
        shell::set_clipboard_files(self.window.load(Ordering::Relaxed), &paths, cut)
    }

    #[cfg(not(test))]
    fn read_clipboard(&self) -> Option<(Vec<PathBuf>, bool)> {
        shell::clipboard_files(self.window.load(Ordering::Relaxed))
    }

    #[cfg(not(test))]
    fn clear_clipboard(&mut self) {
        shell::clear_clipboard(self.window.load(Ordering::Relaxed));
    }

    #[cfg(test)]
    fn write_clipboard(&mut self, paths: Vec<PathBuf>, cut: bool) -> bool {
        self.clipboard = Some((paths, cut));
        true
    }

    #[cfg(test)]
    fn read_clipboard(&self) -> Option<(Vec<PathBuf>, bool)> {
        self.clipboard.clone()
    }

    #[cfg(test)]
    fn clear_clipboard(&mut self) {
        self.clipboard = None;
    }

    fn begin_rename(&mut self) {
        let pane = self.active;
        let tab = self.panes[pane].tab_mut();
        let [entry] = tab.selection()[..] else {
            return self.begin_names();
        };
        self.rename = Some(Rename {
            pane,
            tab: tab.id,
            folder: tab.base().to_owned(),
            name: entry.name.clone(),
            text: entry.text.to_string(),
            fresh: true,
            drawn: false,
        });
        tab.reveal = true;
    }

    /// Выделено несколько: новые имена задаются правилом.
    fn begin_names(&mut self) {
        let tab = self.panes[self.active].tab();
        let items: Vec<names::Item> = tab.selection().iter().map(|e| (e.name.clone(), e.is_dir)).collect();
        if items.is_empty() {
            return self.fail(tr("Выделите, что переименовать", "Select what to rename").into());
        }
        if tab.disk.is_some() {
            return self.fail(tr("Из результатов поиска можно переименовывать только по одному", "Search results can only be renamed one by one").into());
        }
        let present = tab.listing.entries.iter().map(|e| e.text.to_string());
        self.names = Some(Names::new(tab.path.clone(), items, present));
    }

    fn names_ui(&mut self, ctx: &egui::Context) {
        let Some(answer) = self.names.as_mut().and_then(|names| names.ui(ctx)) else { return };
        self.names = None;
        if let names::Answer::Rename(list) = answer {
            self.actions.push(Action::Work(Work::Names(list), true));
        }
        ctx.request_repaint();
    }

    /// Открыто окошко, которому принадлежат все щелчки и клавиши.
    fn is_asking(&self) -> bool {
        self.confirm.is_some() || self.names.is_some() || self.tool.is_some()
    }

    /// Новая папка появилась в списке: предлагает дать ей имя.
    fn name_new(&mut self) {
        let Some((n, id, name)) = &self.naming else { return };
        let tab = self.panes[*n].tab();
        if tab.listing.is_reading() && tab.id == *id {
            return;
        }
        let here = tab.id == *id && self.active == *n && !self.typing && !self.is_asking();
        let ready = here && tab.selected().is_some_and(|entry| entry.name == *name);
        self.naming = None;
        if ready {
            self.begin_rename();
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context, all: Rect) {
        let Some(confirm) = &mut self.confirm else { return };
        let what = match &confirm.paths[..] {
            [path] => say!("«{}»", "“{}”", name_of(path)),
            paths => format::count(paths.len(), OBJECTS),
        };
        let lines = match confirm.no_bin {
            true => [tr("Здесь нет корзины. Если удалить,", "There is no Recycle Bin here."), tr("вернуть будет нельзя.", "The files cannot be restored.")],
            false => [tr("Удаление пройдёт мимо корзины,", "This bypasses the Recycle Bin."), tr("вернуть будет нельзя.", "The files cannot be restored.")],
        };
        let mut answer = None;
        let layer = egui::Area::new(Id::unique("confirm")).order(egui::Order::Foreground);
        let shown = layer.fixed_pos(all.min).constrain(false).fade_in(false).show(ctx, |ui| {
            ui.set_clip_rect(all);
            // Забирает щелчки себе: пока не ответили, список недоступен.
            ui.allocate_exact_size(all.size(), Sense::click_and_drag());
            ui.painter().rect_filled(all, 0.0, Color32::from_black_alpha(150));
            let size = Vec2::new((all.width() - 40.0).min(420.0), 196.0);
            let card = Rect::from_center_size(all.center(), size);
            let visuals = ui.visuals();
            let border = Stroke::new(1.0, visuals.window_stroke.color);
            let (strong, weak) = (visuals.text_color(), visuals.weak_text_color());
            ui.painter().rect(card, 12.0, visuals.window_fill, border, StrokeKind::Inside);
            let left = card.left() + 64.0;
            let right = card.right() - 20.0;
            sign(ui, card.min + Vec2::new(36.0, 34.0), glyph::WARNING, 24.0, ERROR);
            text(ui, Pos2::new(left, card.top() + 34.0), right, tr("Удалить насовсем?", "Delete permanently?"), 17.0, strong);
            text(ui, Pos2::new(left, card.top() + 66.0), right, &what, 14.0, strong);
            for (i, line) in lines.iter().enumerate() {
                text(ui, Pos2::new(left, card.top() + 90.0 + 19.0 * i as f32), right, line, 13.0, weak);
            }
            for (yes, title, x) in [(true, tr("Удалить", "Delete"), 236.0), (false, tr("Отмена", "Cancel"), 120.0)] {
                let min = Pos2::new(card.right() - x, card.bottom() - 52.0);
                let at = Rect::from_min_size(min, Vec2::new(if yes { 108.0 } else { 100.0 }, 34.0));
                let button = ui.interact(at, ui.scope_id().with(title), Sense::click());
                let chosen = confirm.yes == yes;
                let line = Stroke::new(if chosen { 1.5 } else { 1.0 }, if chosen { ACCENT } else { border.color });
                ui.painter().rect(at, 8.0, Color32::TRANSPARENT, line, StrokeKind::Inside);
                pill(ui, at, &button, false);
                let color = if yes { ERROR } else { strong };
                ui.painter().text(at.center(), Align2::CENTER_CENTER, title, FontId::proportional(14.0), color);
                if button.clicked() {
                    answer = Some(yes);
                }
            }
        });
        ctx.move_to_top(shown.response.layer_id);
        if let Some(yes) = answer {
            self.answer_confirm(yes);
            ctx.request_repaint();
        }
    }

    fn answer_confirm(&mut self, yes: bool) {
        if let Some(confirm) = self.confirm.take().filter(|_| yes) {
            self.actions.push(Action::Work(Work::Erase(confirm.paths), true));
        }
    }

    /// `select` — выделить файл под новым именем. Если щёлкнули по другой строке, остаётся она.
    fn commit_rename(&mut self, select: bool) {
        let Some(rename) = self.rename.take() else { return };
        if Path::new(&rename.name).file_name().is_some_and(|name| rename.text == name.to_string_lossy()) {
            return;
        }
        match ops::check_name(&rename.text) {
            Ok(name) => {
                let work = Work::Rename(rename.folder.join(rename.name), name);
                self.actions.push(Action::Work(work, select));
            }
            Err(error) => self.fail(error),
        }
    }

    #[cfg(test)]
    fn open(&mut self, _: &egui::Context, path: PathBuf) {
        self.opened.push(path);
    }

    #[cfg(not(test))]
    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.in_background(ctx, move |window| {
            shell::open(window, &path).map_err(|e| format!("{}: {e}", name_of(&path)))
        });
    }

    fn in_background(
        &self,
        ctx: &egui::Context,
        work: impl FnOnce(isize) -> Result<(), String> + Send + 'static,
    ) {
        let (ctx, errors) = (ctx.clone(), self.errors.0.clone());
        let window = self.window.load(Ordering::Relaxed);
        std::thread::spawn(move || {
            if let Err(error) = work(window) {
                let _ = errors.send(error);
                ctx.request_repaint();
            }
        });
    }

    fn omni_id() -> Id {
        Id::unique("omni")
    }

    fn focus_omni(&mut self, ctx: &egui::Context, all: bool) {
        let id = Self::omni_id();
        ctx.memory_mut(|m| m.request_focus(id));
        let end = CCursor::new(self.omni.chars().count());
        let start = if all { CCursor::new(0) } else { end };
        let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::two(start, end)));
        TextEdit::store_state(ctx, id, state);
        self.typing = true;
    }

    fn leave_omni(&mut self, ctx: &egui::Context) {
        ctx.memory_mut(|m| m.surrender_focus(Self::omni_id()));
        self.typing = false;
    }

    /// Клавиши разбираются до рисования: иначе Tab и стрелки забрала бы сама egui.
    fn keys(&mut self, ctx: &egui::Context) {
        let menu = egui::Popup::is_any_open(ctx);
        let pressed = |modifiers: Modifiers, key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        let (ctrl, alt, none) = (Modifiers::CTRL, Modifiers::ALT, Modifiers::NONE);

        if let Some(confirm) = &mut self.confirm {
            for key in [Key::Tab, Key::ArrowLeft, Key::ArrowRight] {
                confirm.yes ^= pressed(none, key);
            }
            let yes = confirm.yes;
            if pressed(none, Key::Escape) {
                self.answer_confirm(false);
            } else if pressed(none, Key::Enter) {
                self.answer_confirm(yes);
            }
            // Больше ни одна клавиша до списка не доходит.
            let ours = |e: &Event| matches!(e, Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_));
            ctx.input_mut(|i| i.events.retain(|e| !ours(e)));
            return;
        }
        if let Some(names) = &self.names {
            // Остальное достаётся полям ввода.
            if pressed(none, Key::Enter)
                && let Ok(list) = names.ready()
            {
                self.names = None;
                self.actions.push(Action::Work(Work::Names(list), true));
            }
            return;
        }
        if self.tool.is_some() {
            return;
        }
        if self.rename.is_some() {
            if pressed(none, Key::Enter) {
                self.commit_rename(true);
            } else if pressed(none, Key::Escape) {
                self.rename = None;
            }
            return;
        }

        if pressed(ctrl | Modifiers::SHIFT, Key::Tab) {
            let pane = self.pane();
            pane.current = (pane.current + pane.tabs.len() - 1) % pane.tabs.len();
        }
        if pressed(ctrl, Key::Tab) {
            let pane = self.pane();
            pane.current = (pane.current + 1) % pane.tabs.len();
        }
        if pressed(none, Key::Tab) {
            self.leave_omni(ctx);
            if self.two {
                self.active = 1 - self.active;
            }
        }
        ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
        if pressed(ctrl, Key::T) {
            let path = self.pane().tab().path.clone();
            self.pane().open_tab(path);
        }
        if pressed(ctrl, Key::W) {
            let at = self.pane().current;
            self.pane().close_tab(at);
        }
        if pressed(ctrl, Key::H) {
            let pane = self.pane();
            pane.show_hidden(!pane.view.hidden);
        }
        for (key, tiles) in [(Key::Num1, false), (Key::Num2, true)] {
            if pressed(ctrl, key) {
                self.pane().show_tiles(tiles);
            }
        }
        if pressed(none, Key::F5) {
            self.drives.refresh();
            for n in self.visible() {
                self.sizes.renew(&self.panes[n].tab().path, true);
                self.panes[n].refresh(ctx);
                let tab = self.panes[n].tab_mut();
                tab.seek = tab.disk.is_some().then_some(Renew::Now);
            }
        }
        if pressed(ctrl, Key::L) || pressed(alt, Key::D) || pressed(none, Key::F4) {
            self.omni = self.pane().tab().path.display().to_string();
            self.focus_omni(ctx, true);
        }
        if pressed(ctrl | Modifiers::SHIFT, Key::F) {
            self.actions.push(Action::Seek(self.active, Where::Disk));
        }
        if pressed(ctrl, Key::M) && !self.pane().tab().zip {
            let path = self.pane().tab().path.clone();
            self.actions.push(Action::Map(path));
        }
        if pressed(ctrl, Key::D) {
            self.actions.push(Action::Compare);
        }
        if pressed(ctrl, Key::G) {
            self.actions.push(Action::Seek(self.active, Where::Inside));
        }
        if pressed(ctrl, Key::F) {
            self.omni = self.pane().tab().filter.clone();
            self.focus_omni(ctx, true);
        }
        let (back, forward) = ctx.input(|i| {
            let clicked = |button| i.pointer.button_clicked(button);
            (clicked(PointerButton::Extra1), clicked(PointerButton::Extra2))
        });
        if pressed(alt, Key::ArrowLeft) || back {
            self.pane().go_history(ctx, true);
        }
        if pressed(alt, Key::ArrowRight) || forward {
            self.pane().go_history(ctx, false);
        }
        if pressed(alt, Key::ArrowUp) {
            self.pane().go_up(ctx);
        }

        if menu {
            return;
        }
        if self.preview.is_some() {
            return self.preview_keys(ctx);
        }
        if self.typing {
            if pressed(none, Key::Escape) {
                self.pane().clear_filter();
                self.leave_omni(ctx);
            } else if pressed(none, Key::Enter) {
                self.submit(ctx);
            } else if pressed(none, Key::ArrowDown) {
                self.leave_omni(ctx);
                let tab = self.pane().tab_mut();
                tab.move_cursor(tab.cursor.unwrap_or(0));
            }
            return;
        }

        if space(ctx) {
            self.actions.push(Action::Look);
        }
        let shift = ctx.input(|i| i.modifiers.shift);
        for (key, action) in [
            (Key::F2, Action::Rename),
            (Key::Delete, if shift { Action::Erase } else { Action::Recycle }),
        ] {
            if pressed(none, key) {
                self.actions.push(action);
            }
        }
        // Раньше простого Enter: иначе файл бы открылся.
        if pressed(alt, Key::Enter) {
            self.actions.push(Action::Properties(On::Selected { keys: true }));
        }
        if pressed(Modifiers::SHIFT, Key::F10) {
            self.actions.push(Action::System(On::Selected { keys: true }));
        }
        if pressed(ctrl | Modifiers::SHIFT, Key::N) {
            self.actions.push(Action::NewFolder);
        }
        if pressed(ctrl, Key::Z) {
            self.actions.push(Action::Undo);
        }
        if pressed(ctrl, Key::A) {
            self.pane().tab_mut().mark_all();
        }
        ctx.input_mut(|i| {
            i.events.retain(|event| {
                self.actions.push(match event {
                    Event::Copy => Action::Clip { cut: false },
                    // Так приходит Shift+Delete.
                    Event::Cut if shift => Action::Erase,
                    Event::Cut => Action::Clip { cut: true },
                    Event::Paste(_) => Action::Paste,
                    _ => return true,
                });
                false
            });
        });

        let (page, cols) = (self.page, self.cols);
        let tiles = self.pane().view.tiles;
        let tab = self.pane().tab_mut();
        let at = tab.cursor;
        let last = tab.listing.shown.len().saturating_sub(1);
        // Вниз из неполного ряда — на последнюю плитку, из последнего ряда — никуда.
        let down = |at: usize| if at + cols <= last || at / cols < last / cols { at + cols } else { at };
        if tiles {
            for (key, to) in [
                (Key::ArrowRight, at.map_or(0, |at| at + 1)),
                (Key::ArrowLeft, at.unwrap_or(0).saturating_sub(1)),
            ] {
                if pressed(none, key) {
                    if shift { tab.extend_to(to) } else { tab.move_cursor(to) }
                }
            }
        }
        for (key, to) in [
            (Key::ArrowDown, at.map_or(0, down)),
            (Key::ArrowUp, at.map_or(0, |at| at.checked_sub(cols).unwrap_or(at))),
            (Key::PageDown, at.unwrap_or(0) + page),
            (Key::PageUp, at.unwrap_or(0).saturating_sub(page)),
            (Key::Home, 0),
            (Key::End, usize::MAX),
        ] {
            if pressed(none, key) {
                if shift { tab.extend_to(to) } else { tab.move_cursor(to) }
            }
        }
        if pressed(none, Key::Backspace) {
            self.pane().go_up(ctx);
        }
        if pressed(none, Key::Escape) {
            self.pane().clear_filter();
            self.pane().tab_mut().marks.clear();
            self.band = None;
            self.message = None;
        }
        if pressed(none, Key::Enter) {
            let n = self.active;
            let tab = self.panes[n].tab();
            if let Some(entry) = tab.selected() {
                self.actions.push(Action::Enter(n, tab.path_of(entry)));
            }
        }
        // Поиск начинается с первой набранной буквы. Пробел оставлен для просмотра.
        let typed = ctx.input_mut(|i| {
            let mut typed = String::new();
            i.events.retain(|event| match event {
                Event::Text(text) if !text.starts_with(' ') => {
                    typed += text;
                    false
                }
                _ => true,
            });
            typed
        });
        if !typed.is_empty() {
            self.omni = self.pane().tab().filter.clone() + &typed;
            self.apply_omni();
            self.focus_omni(ctx, false);
        }
    }

    fn preview_keys(&mut self, ctx: &egui::Context) {
        let pressed = |key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        if space(ctx) || pressed(Key::Escape) {
            self.preview = None;
        }
        if let Some(preview) = self.preview.as_mut().filter(|preview| preview.plays()) {
            let (none, shift) = (Modifiers::NONE, Modifiers::SHIFT);
            // Сначала сочетания с Shift: иначе стрелка сработала бы как обычная.
            for (modifiers, key, turn) in [
                (shift, Key::ArrowLeft, Turn::Move(-5.0)),
                (shift, Key::ArrowRight, Turn::Move(5.0)),
                (shift, Key::ArrowUp, Turn::Louder(0.05)),
                (shift, Key::ArrowDown, Turn::Louder(-0.05)),
                (none, Key::P, Turn::Pause),
                (none, Key::M, Turn::Mute),
            ] {
                for _ in 0..ctx.input_mut(|i| i.count_and_consume_key(modifiers, key)) {
                    preview.turn(turn);
                }
            }
        }
        for (key, ask) in [
            (Key::ArrowUp, Ask::Previous),
            (Key::ArrowLeft, Ask::Previous),
            (Key::ArrowDown, Ask::Next),
            (Key::ArrowRight, Ask::Next),
            (Key::Enter, Ask::Open),
        ] {
            if pressed(key) {
                self.answer(ask);
            }
        }
        for (key, pages) in [(Key::PageDown, 1.0), (Key::PageUp, -1.0), (Key::Home, -1e6), (Key::End, 1e6)] {
            if pressed(key)
                && let Some(preview) = &mut self.preview
            {
                preview.pages = pages;
            }
        }
        let (shift, cut) = ctx.input(|i| (i.modifiers.shift, i.events.contains(&Event::Cut)));
        let delete = pressed(Key::Delete);
        if shift && (delete || cut) {
            self.actions.push(Action::Erase);
        } else if delete {
            self.actions.push(Action::Recycle);
        }
        // Остальное набранное не должно незаметно попасть в поиск под просмотром.
        ctx.input_mut(|i| {
            i.events.retain(|e| !matches!(e, Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut));
        });
    }

    fn answer(&mut self, ask: Ask) {
        let n = self.active;
        let tab = self.panes[n].tab_mut();
        match ask {
            Ask::Close => self.preview = None,
            Ask::Previous => tab.move_cursor(tab.cursor.unwrap_or(0).saturating_sub(1)),
            Ask::Next => tab.move_cursor(tab.cursor.map_or(0, |at| at + 1)),
            Ask::Open => {
                if let Some(entry) = tab.selected() {
                    self.actions.push(Action::Enter(n, tab.path_of(entry)));
                }
                self.preview = None;
            }
        }
    }

    fn preview_ui(&mut self, ctx: &egui::Context, rect: Rect) {
        let Some(mut preview) = self.preview.take() else { return };
        let tab = self.panes[self.active].tab();
        let Some((entry, at)) = tab.selected().zip(tab.cursor) else {
            // Пока список обновляется, выделение может на миг пропасть.
            self.preview = tab.listing.is_reading().then_some(preview);
            return;
        };
        let file = File {
            path: tab.path_of(entry),
            bytes: entry.size,
            modified: entry.modified,
            is_dir: entry.is_dir,
            in_cloud: entry.in_cloud,
        };
        let size = size_text(entry);
        let date = format::date(entry.modified, self.now);
        let details = if size.is_empty() { date } else { format!("{size} · {date}") };
        let place = (at, tab.listing.shown.len());
        let about = About { name: entry.text.to_string(), details, place };
        let ask = preview.ui(ctx, rect, file, &about);
        self.volume = preview.volume;
        self.preview = Some(preview);
        if let Some(ask) = ask {
            self.answer(ask);
            ctx.request_repaint();
        }
    }

    /// Набранный текст — путь, если похож на него, иначе поиск по этой папке.
    fn apply_omni(&mut self) {
        let text = self.omni.trim();
        let filter = if looks_like_path(text) { String::new() } else { text.to_owned() };
        self.pane().set_filter(&filter);
    }

    fn submit(&mut self, ctx: &egui::Context) {
        let text = self.omni.trim().trim_matches('"').to_owned();
        self.leave_omni(ctx);
        self.message = None;
        if !looks_like_path(&text) {
            // Файл не запускается сразу: сначала видно, что именно нашлось.
            let tab = self.pane().tab_mut();
            tab.move_cursor(tab.cursor.unwrap_or(0));
            return;
        }
        let (path, select) = resolve(&text, &self.pane().tab().path);
        if select.is_some() || path != self.pane().tab().path || self.pane().tab().disk.is_some() {
            self.pane().go(ctx, path, select);
        }
    }

    /// Полоса вместо заголовка Windows: за свободное место окно перетаскивается.
    fn top(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let all = ui.max_rect();
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        // Под остальным: кнопки и строка пути забирают щелчки первыми.
        let empty = ui.interact(all, ui.scope_id().with("drag"), Sense::click_and_drag());
        if empty.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if empty.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        let y = all.center().y;
        let mark = Rect::from_center_size(Pos2::new(all.left() + 27.0, y), Vec2::new(18.0, 14.0));
        folder_mark(ui, mark);
        let at = Pos2::new(all.left() + 45.0, y);
        text(ui, at, all.left() + SIDE, "FilerMan", 14.5, ui.visuals().text_color());

        let mut right = all.right();
        for (what, hint) in
            [(Sign::Close, tr("Закрыть", "Close")), (Sign::Maximize(maximized), tr("Развернуть", "Maximize")), (Sign::Minimize, tr("Свернуть", "Minimize"))]
        {
            let rect = Rect::from_x_y_ranges(right - WINDOW_BUTTON..=right, all.y_range());
            right -= WINDOW_BUTTON;
            if matches!(what, Sign::Maximize(_)) {
                version::set_maximize_button(rect * ctx.pixels_per_point());
            }
            let hint = if maximized && hint == tr("Развернуть", "Maximize") { tr("Вернуть размер", "Restore") } else { hint };
            if window_button(ui, rect, what, hint).clicked() {
                ctx.send_viewport_cmd(match what {
                    Sign::Close => ViewportCommand::Close,
                    Sign::Maximize(on) => ViewportCommand::Maximized(!on),
                    Sign::Minimize => ViewportCommand::Minimized(true),
                });
            }
        }

        let tools = Rect::from_x_y_ranges(all.left() + SIDE..=right - 14.0, all.y_range());
        let mut ui = area(ui, tools, "tools");
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let tab = self.panes[self.active].tab();
            let up = tab.path.parent().is_some() || tab.disk.is_some();
            let (back, forward) = (tab.can_go(true), tab.can_go(false));
            if tool(ui, back, false, glyph::BACK, tr("Назад (Alt+←)", "Back (Alt+←)")).clicked() {
                self.pane().go_history(&ctx, true);
            }
            if tool(ui, forward, false, glyph::FORWARD, tr("Вперёд (Alt+→)", "Forward (Alt+→)")).clicked() {
                self.pane().go_history(&ctx, false);
            }
            if tool(ui, up, false, glyph::UP, tr("На уровень выше (Backspace)", "Up one level (Backspace)")).clicked() {
                self.pane().go_up(&ctx);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let two = tool(ui, true, self.two, "", tr("Две панели", "Two panes"));
                two_panes_sign(ui, two.rect.center(), self.two);
                if two.clicked() {
                    self.two = !self.two;
                }
                if self.two && tool(ui, true, false, glyph::COMPARE, tr("Сравнить папки в панелях (Ctrl+D)", "Compare the folders in the panes (Ctrl+D)")).clicked() {
                    self.actions.push(Action::Compare);
                }
                let pane = &mut self.panes[self.active];
                let hint = tr("Показывать скрытые файлы (Ctrl+H)", "Show hidden files (Ctrl+H)");
                if tool(ui, true, pane.view.hidden, glyph::EYE, hint).clicked() {
                    pane.show_hidden(!pane.view.hidden);
                }
                let gear = tool(ui, true, false, glyph::GEAR, tr("Настройки", "Settings"));
                let menu = egui::Popup::menu(&gear).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                if menu.show(|ui| self.settings_ui(ui)).is_none() {
                    // Меню Проводника могли поменять и без нас, поэтому спросим снова.
                    self.in_explorer = None;
                }
                ui.add_space(4.0);
                self.omni_ui(ui);
            });
        });
    }

    fn settings_ui(&mut self, ui: &mut Ui) {
        ui.set_width(300.0);
        let line = ui.visuals().weak_text_color().gamma_multiply(0.6);
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, line);
        let mut on = *self.in_explorer.get_or_insert_with(explorer::is_on);
        let title = tr("«Открыть в FilerMan» в меню Проводника", "“Open in FilerMan” in the Explorer menu");
        let hint = tr("Правая кнопка по папке или диску. В Windows 11 строка лежит в «Показать дополнительные параметры»", "Right-click a folder or a drive. In Windows 11 it is under “Show more options”");
        if ui.checkbox(&mut on, title).on_hover_text(hint).changed() {
            self.in_explorer = None;
            if let Err(error) = explorer::set(on) {
                self.fail(say!("Не получилось: {error}", "Did not work: {error}"));
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            if let Some(page) = self.update.button(ui, true) {
                self.in_background(ui.ctx(), move |window| shell::browse(window, &page));
            }
        });
    }

    fn omni_ui(&mut self, ui: &mut Ui) {
        let tab = self.panes[self.active].tab();
        let whole = tab.disk.is_some();
        let filtered = whole || !tab.filter.is_empty();
        if !self.typing {
            self.omni = match tab.filter.as_str() {
                "" if !whole => tab.path.display().to_string(),
                filter => filter.to_owned(),
            };
        }
        let size = Vec2::new(ui.available_width(), 34.0);
        let (rect, field) = ui.allocate_exact_size(size, Sense::click());
        let editing = self.typing || filtered;
        let border = match (editing, field.hovered()) {
            (true, _) => ACCENT,
            (false, true) => ui.visuals().weak_text_color().gamma_multiply(0.6),
            _ => ui.visuals().window_stroke.color,
        };
        let fill = ui.visuals().extreme_bg_color;
        ui.painter().rect(rect, 9.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
        if !editing {
            return self.crumbs(ui, rect, field);
        }
        let weak = ui.visuals().weak_text_color();
        sign(ui, Pos2::new(rect.left() + 18.0, rect.center().y), glyph::SEARCH, 13.0, weak);
        let mut inner = rect.shrink2(Vec2::new(0.0, 6.0));
        inner.min.x += 32.0;
        inner.max.x -= 34.0;
        if filtered {
            let cross = Rect::from_center_size(Pos2::new(rect.right() - 18.0, rect.center().y), Vec2::splat(24.0));
            let clear = ui.interact(cross, ui.scope_id().with("clear"), Sense::click());
            pill(ui, cross, &clear, false);
            sign(ui, cross.center(), glyph::CLEAR, 11.0, weak);
            if clear.on_hover_text(tr("Показать всё (Esc)", "Show everything (Esc)")).clicked() {
                self.pane().clear_filter();
                self.leave_omni(ui.ctx());
                return;
            }
        }
        // Где искать. В узком окне остаётся одна кнопка-переключатель.
        let tab = self.panes[self.active].tab();
        let now = match (whole, tab.inside) {
            (false, _) => Where::Folder,
            (true, true) => Where::Inside,
            (true, false) => Where::Disk,
        };
        let disk = disk_name(&self.disk_of(&tab.path));
        let all = [(tr("Папка", "Folder"), Where::Folder), (tr("В файлах", "In files"), Where::Inside), (&disk, Where::Disk)];
        let choices = &all[if rect.width() < 420.0 { 2 } else { 0 }..];
        for &(title, place) in choices.iter().rev() {
            let font = FontId::proportional(12.5);
            let size = ui.painter().layout_no_wrap(title.to_owned(), font, weak).size();
            let at = Rect::from_x_y_ranges(inner.right() - size.x - 16.0..=inner.right(), rect.shrink(5.0).y_range());
            inner.max.x = at.left() - 3.0;
            let button = ui.interact(at, ui.scope_id().with(("where", place as u8)), Sense::click());
            pill(ui, at, &button, place == now);
            let color = if place == now { ACCENT } else { weak };
            text(ui, Pos2::new(at.left() + 8.0, at.center().y), at.right(), title, 12.5, color);
            let hint = match place {
                Where::Disk => tr("Искать на всём диске (Ctrl+Shift+F)", "Search the whole drive (Ctrl+Shift+F)"),
                Where::Inside => tr("Искать текст внутри файлов этой папки и вложенных (Ctrl+G)", "Search for text inside the files of this folder and its subfolders (Ctrl+G)"),
                Where::Folder => tr("Искать только в этой папке", "Search this folder only"),
            };
            if button.on_hover_text(hint).clicked() {
                let again = choices.len() == 1 && place == now;
                self.actions.push(Action::Seek(self.active, if again { Where::Folder } else { place }));
            }
        }
        inner.max.x -= 4.0;
        let hint = match now {
            Where::Disk => tr("Имя файла или его часть", "File name or part of it"),
            Where::Inside => tr("Слова из файла", "Words from the file"),
            Where::Folder => tr("Путь или поиск в этой папке", "Path or search in this folder"),
        };
        let edit = TextEdit::singleline(&mut self.omni)
            .id(Self::omni_id())
            .hint_text(hint)
            .frame(egui::Frame::NONE)
            .align(Align2::LEFT_CENTER)
            .desired_width(f32::INFINITY);
        let response = ui.put(inner, edit);
        if response.changed() {
            self.typing = true;
            self.apply_omni();
            ui.ctx().request_repaint();
        } else if response.gained_focus() && !self.typing {
            self.focus_omni(ui.ctx(), true);
        } else if response.lost_focus() {
            self.typing = false;
        }
    }

    /// Путь по частям: щелчок по части открывает её, по пустому месту — даёт ввести свой.
    fn crumbs(&mut self, ui: &mut Ui, rect: Rect, field: Response) {
        const STEP: f32 = 16.0;
        let font = FontId::proportional(13.5);
        let path = self.panes[self.active].tab().path.clone();
        let mut left = rect.width() - 90.0;
        let mut parts = Vec::new();
        for (i, part) in path.ancestors().enumerate() {
            let name = name_of(part);
            let width = ui.painter().layout_no_wrap(name.clone(), font.clone(), ACCENT).size().x + 14.0;
            // Последняя папка видна всегда, остальные — сколько поместится.
            if i > 0 && width + STEP > left {
                break;
            }
            left -= width + STEP;
            parts.push((part, name, width));
        }
        let visuals = ui.visuals();
        let (strong, weak) = (visuals.text_color(), visuals.weak_text_color());
        let (mut x, y) = (rect.left() + 6.0, rect.center().y);
        if parts.last().is_some_and(|(part, ..)| part.parent().is_some()) {
            text(ui, Pos2::new(x + 6.0, y), x + 24.0, "…", 13.5, weak);
            x += 22.0;
        }
        let mut edit = field.clicked();
        for (i, (part, name, width)) in parts.iter().enumerate().rev() {
            let right = (x + width).min(rect.right() - 34.0);
            let at = Rect::from_x_y_ranges(x..=right, rect.shrink(5.0).y_range());
            let response = ui.interact(at, ui.scope_id().with(("crumb", i)), Sense::click());
            if response.hovered() {
                ui.painter().rect_filled(at, 6.0, soft(ui.visuals(), true));
            }
            let color = if i == 0 || response.hovered() { strong } else { weak };
            text(ui, Pos2::new(x + 7.0, y), right, name, 13.5, color);
            if i > 0 {
                sign(ui, Pos2::new(right + STEP / 2.0, y), glyph::NEXT, 8.0, weak);
            }
            x = right + STEP;
            if response.middle_clicked() {
                self.actions.push(Action::NewTab(self.active, part.to_path_buf()));
            } else if response.clicked() && i > 0 {
                self.actions.push(Action::Go(part.to_path_buf()));
            }
            edit |= response.clicked() && i == 0;
        }
        sign(ui, Pos2::new(rect.right() - 18.0, y), glyph::SEARCH, 13.0, weak);
        if edit {
            self.focus_omni(ui.ctx(), true);
        }
        field.on_hover_text(tr("Ввести путь (Ctrl+L). Для поиска в папке просто начните печатать", "Type a path (Ctrl+L). To search the folder, just start typing"));
    }

    fn side(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let here = self.panes[self.active].tab().path.clone();
            let mut chosen = Vec::new();
            if !self.favorites.is_empty() {
                side_title(ui, tr("Избранное", "Favorites"));
                for path in &self.favorites {
                    let icon = self.icons.get(&IconId::Own(path.clone())).map(|t| t.id());
                    let row = side_row(ui, &name_of(path), icon, here == *path, None);
                    chosen.push((row.on_hover_text(path.display().to_string()), path));
                }
                ui.add_space(10.0);
            }
            side_title(ui, tr("Места", "Places"));
            for place in &self.places {
                let icon = self.icons.get(&IconId::Own(place.path.clone())).map(|t| t.id());
                chosen.push((side_row(ui, place.title.get(), icon, here == place.path, None), &place.path));
            }
            ui.add_space(10.0);
            side_title(ui, tr("Диски", "Drives"));
            for drive in &self.drives.list {
                let icon = self.icons.get(&IconId::Own(drive.root.clone())).map(|t| t.id());
                let row = side_row(ui, &drive.title, icon, here == drive.root, Some(drive.space));
                chosen.push((row, &drive.root));
            }
            let chosen: Vec<_> = chosen.into_iter().map(|(response, path)| (response, path.clone())).collect();
            for (response, path) in &chosen {
                self.offer_landing(ui, response.rect, path, None);
                if response.clicked() {
                    self.actions.push(Action::Go(path.clone()));
                }
                if response.middle_clicked() {
                    self.actions.push(Action::NewTab(self.active, path.clone()));
                }
                let starred = self.favorites.contains(path);
                folder_menu(response, &mut self.actions, self.active, path, None, false, starred);
            }
        });
    }

    fn pane_ui(&mut self, ui: &mut Ui, n: usize) {
        let rect = ui.max_rect();
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| rect.contains(p)))
            && !egui::Popup::is_any_open(ui.ctx())
            && self.preview.is_none()
            && !self.is_asking()
        {
            self.active = n;
        }
        let current = self.two && self.active == n;
        let border = if current { ACCENT.gamma_multiply(0.75) } else { ui.visuals().window_stroke.color };
        let fill = ui.visuals().window_fill;
        ui.painter().rect(rect, 11.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
        let (tabs, rest) = rect.split_top_bottom_at_y(rect.top() + TABS);
        let (head, rest) = rest.split_top_bottom_at_y(rest.top() + ROW);
        let (list, footer) = rest.split_top_bottom_at_y(rest.bottom() - FOOTER);
        self.tabs_ui(&mut area(ui, tabs.shrink2(Vec2::new(7.0, 6.0)), "tabs"), n);
        self.head_ui(&mut area(ui, head, "head"), n);
        self.list_ui(&mut area(ui, list, "list"), n);
        self.footer_ui(ui, footer.shrink2(Vec2::new(14.0, 0.0)), n);
    }

    fn tabs_ui(&mut self, ui: &mut Ui, n: usize) {
        let rect = ui.max_rect();
        let pane = &mut self.panes[n];
        let count = pane.tabs.len() as f32;
        let width = ((rect.width() - 30.0) / count).min(170.0);
        let mut select = None;
        for (i, tab) in pane.tabs.iter().enumerate() {
            let min = Pos2::new(rect.left() + width * i as f32, rect.top());
            let at = Rect::from_min_size(min, Vec2::new(width - 3.0, rect.height()));
            let response = ui.interact(at, ui.scope_id().with(tab.id), Sense::click());
            let current = i == pane.current;
            let visuals = ui.visuals();
            if current || response.hovered() {
                let fill = soft(visuals, current);
                ui.painter().rect_filled(at, 7.0, fill);
            }
            let color = if current { visuals.text_color() } else { visuals.weak_text_color() };
            let cross = Rect::from_center_size(Pos2::new(at.right() - 13.0, at.center().y), Vec2::splat(18.0));
            let closable = count > 1.0 && width > 50.0 && (current || response.hovered());
            let right = if closable { cross.left() - 2.0 } else { at.right() - 8.0 };
            text(ui, Pos2::new(at.left() + 9.0, at.center().y), right, &tab.title(), 13.5, color);
            let mut close = response.middle_clicked();
            if closable {
                let button = ui.interact(cross, ui.scope_id().with((tab.id, "x")), Sense::click());
                if button.hovered() {
                    ui.painter().rect_filled(cross, 4.0, ui.visuals().widgets.hovered.bg_fill);
                }
                for side in [-1.0, 1.0] {
                    let arm = Vec2::new(3.5, 3.5 * side);
                    let line = [cross.center() - arm, cross.center() + arm];
                    ui.painter().line_segment(line, Stroke::new(1.2, color));
                }
                close |= button.clicked();
            }
            if close {
                self.actions.push(Action::CloseTab(n, i));
            } else if response.clicked() {
                select = Some(i);
            }
            if !response.context_menu_opened() {
                response.on_hover_text(tab.path.display().to_string());
            }
        }
        if let Some(i) = select {
            pane.current = i;
        }
        let min = Pos2::new(rect.left() + width * count, rect.top());
        let plus = Rect::from_min_size(min, Vec2::new(26.0, rect.height()));
        let response = ui.interact(plus, ui.scope_id().with("plus"), Sense::click());
        let color = ui.visuals().text_color();
        if response.hovered() {
            ui.painter().rect_filled(plus, 7.0, soft(ui.visuals(), false));
        }
        for arm in [Vec2::new(5.0, 0.0), Vec2::new(0.0, 5.0)] {
            ui.painter().line_segment([plus.center() - arm, plus.center() + arm], Stroke::new(1.2, color));
        }
        if response.on_hover_text(tr("Новая вкладка (Ctrl+T)", "New tab (Ctrl+T)")).clicked() {
            self.actions.push(Action::NewTab(n, self.panes[n].tab().path.clone()));
        }
    }

    fn head_ui(&mut self, ui: &mut Ui, n: usize) {
        let columns = Columns::new(ui.max_rect());
        let view = self.panes[n].view;
        let mut chosen = None;
        for (sort, title, range, right) in [
            (SortBy::Name, tr("Имя", "Name"), Some((columns.name.0 - 24.0, columns.name.1)), false),
            (SortBy::Kind, tr("Тип", "Type"), columns.kind, false),
            (SortBy::Size, tr("Размер", "Size"), Some(columns.size), true),
            (SortBy::Modified, tr("Изменён", "Modified"), columns.date, true),
        ] {
            let Some(range) = range else { continue };
            let rect = Rect::from_x_y_ranges(range.0..=range.1, ui.max_rect().y_range());
            let response = ui.interact(rect, ui.scope_id().with(title), Sense::click());
            let color = match response.hovered() {
                true => ui.visuals().text_color(),
                false => ui.visuals().weak_text_color(),
            };
            let font = FontId::proportional(12.5);
            let (at, align) = match right {
                true => (rect.right_center(), Align2::RIGHT_CENTER),
                false => (rect.left_center(), Align2::LEFT_CENTER),
            };
            let drawn = ui.painter().text(at, align, title, font, color);
            if view.sort == sort {
                let x = if right { drawn.left() - 9.0 } else { drawn.right() + 9.0 };
                let tip = if view.descending { 2.5 } else { -2.5 };
                let point = |dx: f32, dy: f32| Pos2::new(x + dx, rect.center().y + dy);
                let points = vec![point(-4.0, -tip), point(4.0, -tip), point(0.0, tip)];
                ui.painter().add(Shape::convex_polygon(points, color, Stroke::NONE));
            }
            if response.clicked() {
                chosen = Some(sort);
            }
        }
        if let Some(sort) = chosen {
            self.panes[n].sort_by(sort);
        }
    }

    fn list_ui(&mut self, ui: &mut Ui, n: usize) {
        let rect = ui.max_rect();
        let tab = self.panes[n].tab();
        if tab.disk.is_none() {
            let path = tab.path.clone();
            self.offer_landing(ui, rect, &path, Some(n));
        }
        let tab = self.panes[n].tab();
        let count = tab.listing.shown.len();
        if let Some(note) = note(tab) {
            let color = if tab.listing.error.is_some() { ERROR } else { ui.visuals().weak_text_color() };
            let at = rect.center_top() + Vec2::new(0.0, (rect.height() * 0.4).min(200.0));
            let above = at - Vec2::new(0.0, 42.0);
            let what = match (&tab.listing.error, tab.filter.is_empty() && tab.disk.is_none()) {
                (Some(_), _) => glyph::WARNING,
                (_, false) => glyph::SEARCH,
                _ => glyph::FOLDER,
            };
            sign(ui, above, what, 38.0, color.gamma_multiply(0.5));
            ui.painter().text(at, Align2::CENTER_CENTER, note, FontId::proportional(14.0), color);
        }
        let offer = tab.disk.is_none() && !tab.filter.is_empty() && count == 0 && !tab.listing.is_reading();
        // Под строками: щелчок по пустому месту снимает выделение.
        let empty = ui.interact(rect, ui.scope_id().with("empty"), row_sense(ui));
        let mut pulled = empty.drag_started_by(PointerButton::Primary);
        if empty.clicked() {
            self.panes[n].tab_mut().unselect();
        }
        if empty.secondary_clicked() && ui.input(|i| i.modifiers.shift) {
            self.actions.push(Action::System(On::Inside));
        } else {
            let here = self.panes[n].tab().disk.is_none();
            let mut sorted = None;
            empty.context_menu(|ui| {
                if ui.button(tr("Новая папка", "New folder")).clicked() {
                    self.actions.push(Action::NewFolder);
                }
                if ui.button(tr("Новый текстовый файл", "New text file")).clicked() {
                    self.actions.push(Action::NewFile);
                }
                if ui.button(tr("Вставить", "Paste")).clicked() {
                    self.actions.push(Action::Paste);
                }
                ui.menu_button(tr("Сортировать", "Sort by"), |ui| {
                    for (sort, title) in [
                        (SortBy::Name, tr("По имени", "Name")),
                        (SortBy::Kind, tr("По типу", "Type")),
                        (SortBy::Size, tr("По размеру", "Size")),
                        (SortBy::Modified, tr("По дате", "Date modified")),
                    ] {
                        if ui.radio(self.panes[n].view.sort == sort, title).clicked() {
                            sorted = Some(sort);
                            ui.close();
                        }
                    }
                });
                if here {
                    let path = &self.panes[n].tab().path;
                    star_menu(ui, &mut self.actions, path, self.favorites.contains(path));
                    if !self.panes[n].tab().zip {
                        ui.menu_button(MORE.get(), |ui| more_folder_menu(ui, &mut self.actions, path));
                    }
                    ui.separator();
                    system_menu(ui, &mut self.actions, On::Inside);
                }
            });
            if let Some(sort) = sorted {
                self.panes[n].sort_by(sort);
            }
        }
        if offer {
            let title = say!("Искать на всём диске ({})", "Search the whole drive ({})", disk_name(&self.disk_of(&self.panes[n].tab().path)));
            let at = rect.center_top() + Vec2::new(0.0, (rect.height() * 0.4).min(200.0) + 38.0);
            let place = Rect::from_center_size(at, Vec2::new((rect.width() - 20.0).min(250.0), 32.0));
            let button = ui.interact(place, ui.scope_id().with("whole"), Sense::click());
            pill(ui, place, &button, true);
            ui.painter().text(at, Align2::CENTER_CENTER, title, FontId::proportional(13.5), ACCENT);
            if button.clicked() {
                self.actions.push(Action::Seek(n, Where::Disk));
            }
            // Списка сейчас нет, а его пустая область забрала бы щелчок.
            let tab = self.panes[n].tab_mut();
            (tab.reveal, tab.to_top) = (false, false);
            return;
        }
        let tab = self.panes[n].tab();
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let grid = Grid::new(rect.width(), self.panes[n].view.tiles);
        let height = grid.cell.y;
        if self.active == n {
            self.page = (rect.height() / height).floor().max(1.0) as usize * grid.cols;
            self.cols = grid.cols;
        }
        let area_id = ("rows", tab.id);
        let mut area = ScrollArea::vertical().id_salt(area_id).auto_shrink(false).animated(false);
        let id = ui.scope_id().with(("offset", tab.id));
        let offset: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
        if tab.reveal {
            let top = (tab.cursor.unwrap_or(0) / grid.cols) as f32 * height;
            let lowest = (top + height - rect.height()).max(0.0);
            // Новая папка: выделенная строка сразу посередине, иначе сдвигаем не больше нужного.
            let to = match tab.to_top {
                true if top + height > rect.height() => (top - rect.height() / 2.0).max(0.0),
                true => 0.0,
                false => offset.clamp(lowest, top.max(lowest)),
            };
            area = area.vertical_scroll_offset(to);
        } else if tab.to_top {
            area = area.vertical_scroll_offset(0.0);
        } else if let Some(shift) = self.band_scroll(ui, rect, n) {
            area = area.vertical_scroll_offset((offset + shift).max(0.0));
        }
        let shown = tab.listing.shown.iter().map(|&i| tab.listing.entries[i as usize].size);
        let largest = shown.max().unwrap_or(0);
        let output = area.show_rows(ui, height, count.div_ceil(grid.cols), |ui, lines| {
            for line in lines {
                let size = Vec2::new(ui.available_width(), height);
                let (whole, _) = ui.allocate_exact_size(size, Sense::hover());
                for col in 0..grid.cols.min(count - line * grid.cols) {
                    let min = whole.min + Vec2::new(grid.cell.x * col as f32, 0.0);
                    let cell = Rect::from_min_size(min, grid.cell);
                    pulled |= self.row_ui(ui, n, line * grid.cols + col, cell, largest);
                }
            }
        });
        let offset = output.state.clamped_offset().y;
        ui.data_mut(|d| d.insert_temp(id, offset));
        if pulled {
            self.begin_band(ui, rect, n, offset);
        }
        self.band_ui(ui, rect, n, offset, grid);
        let tab = self.panes[n].tab_mut();
        // Пока папка читается, выделяемый файл может ещё не найтись.
        tab.reveal = false;
        tab.to_top = false;
    }

    /// Под мышью с файлами оказалась папка `path`. Последняя из вызванных в кадре важнее.
    fn offer_landing(&mut self, ui: &Ui, rect: Rect, path: &Path, pane: Option<usize>) {
        let Some(over) = &self.over else { return };
        let at = Pos2::new(over.at.0 as f32, over.at.1 as f32) / ui.ctx().pixels_per_point();
        let seen = rect.intersect(ui.clip_rect());
        if seen.contains(at) && self.preview.is_none() && !self.is_asking() {
            let rect = rect.shrink(1.0);
            self.landing = Some(Landing { path: path.to_owned(), pane, rect });
        }
    }

    /// Подсвечивает место и пишет, что произойдёт; если кнопку отпустили, выполняет.
    fn landing_ui(&mut self, ctx: &egui::Context) {
        let Some(over) = self.over.take() else { return };
        let landing = self.landing.take().and_then(|l| Some((over.cut(&l.path)?, l)));
        drag::answer(landing.as_ref().map(|(cut, _)| *cut));
        let Some((cut, Landing { path, pane, rect })) = landing else { return };
        if over.dropped {
            if let Some(n) = pane {
                self.active = n;
            }
            self.message = None;
            return self.transfer(ctx, over.paths.to_vec(), path, cut);
        }
        let visuals = ctx.global_style().visuals.clone();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::unique("landing")));
        let line = Stroke::new(1.5, ACCENT);
        painter.rect(rect, 8.0, ACCENT.gamma_multiply(0.10), line, StrokeKind::Inside);
        let what = match &over.paths[..] {
            [path] => name_of(path),
            paths => format::count(paths.len(), OBJECTS),
        };
        let verb = if cut { tr("Переместить", "Move") } else { tr("Копировать", "Copy") };
        let title = say!("{verb} в «{}»", "{verb} to “{}”", name_of(&path));
        let font = FontId::proportional(13.0);
        let lines = [(title, visuals.text_color()), (what, visuals.weak_text_color())].map(|(line, color)| {
            let mut job = LayoutJob::simple_singleline(line, font.clone(), color);
            job.wrap = TextWrapping::truncate_at_width(320.0);
            painter.layout_job(job)
        });
        let width = lines[0].size().x.max(lines[1].size().x) + 22.0;
        let size = Vec2::new(width, 44.0);
        let at = Pos2::new(over.at.0 as f32, over.at.1 as f32) / ctx.pixels_per_point();
        // У края окна подпись переходит на другую сторону мыши.
        let all = ctx.content_rect();
        let min = Pos2::new(
            (at.x + 18.0).min(all.right() - size.x - 6.0),
            if at.y + 70.0 > all.bottom() { at.y - 54.0 } else { at.y + 18.0 },
        );
        let card = Rect::from_min_size(min, size);
        let border = Stroke::new(1.0, visuals.window_stroke.color);
        painter.rect(card, 8.0, visuals.window_fill, border, StrokeKind::Inside);
        for (i, line) in lines.into_iter().enumerate() {
            painter.galley(card.min + Vec2::new(11.0, 5.0 + 17.0 * i as f32), line, ACCENT);
        }
    }

    /// Рамка дошла до края списка: на сколько его прокрутить в этом кадре.
    fn band_scroll(&self, ui: &Ui, rect: Rect, n: usize) -> Option<f32> {
        if let Some(over) = &self.over {
            // С файлами в руках список прокручивается у самых краёв, изнутри.
            let at = Pos2::new(over.at.0 as f32, over.at.1 as f32) / ui.ctx().pixels_per_point();
            let near = if at.y < rect.top() + 24.0 { -400.0 } else { 400.0 };
            if !rect.contains(at) || rect.shrink2(Vec2::new(0.0, 24.0)).contains(at) {
                return None;
            }
            ui.ctx().request_repaint();
            return Some(near * ui.input(|i| i.stable_dt).min(0.05));
        }
        self.band.as_ref().filter(|band| band.pane == n)?;
        let y = ui.input(|i| i.pointer.latest_pos())?.y;
        let past = if y < rect.top() { y - rect.top() } else { (y - rect.bottom()).max(0.0) };
        if past == 0.0 {
            return None;
        }
        ui.ctx().request_repaint();
        // Чем дальше мышь от края, тем быстрее.
        let speed = (past * 12.0).clamp(-3000.0, 3000.0);
        Some(speed * ui.input(|i| i.stable_dt).min(0.05))
    }

    fn begin_band(&mut self, ui: &Ui, rect: Rect, n: usize, offset: f32) {
        let Some(at) = ui.input(|i| i.pointer.press_origin()) else { return };
        self.leave_omni(ui.ctx());
        self.active = n;
        let modifiers = ui.input(|i| i.modifiers);
        let tab = self.panes[n].tab();
        let before = match modifiers.ctrl || modifiers.shift {
            true => tab.selection().iter().map(|e| e.name.clone()).collect(),
            false => HashSet::new(),
        };
        let from = at - rect.min + Vec2::new(0.0, offset);
        self.band = Some(Band { pane: n, tab: tab.id, from, before, flip: modifiers.ctrl, rows: None });
    }

    fn band_ui(&mut self, ui: &Ui, rect: Rect, n: usize, offset: f32, grid: Grid) {
        let Some(band) = self.band.as_mut().filter(|band| band.pane == n) else { return };
        let tab = self.panes[n].tab_mut();
        let (at, down) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down()));
        if let Some(at) = at.filter(|_| band.tab == tab.id) {
            let count = tab.listing.shown.len();
            let to = at.clamp(rect.min, rect.max) - rect.min + Vec2::new(0.0, offset);
            let line = |y: f32| (y.max(0.0) / grid.cell.y) as usize;
            let col = |x: f32| ((x.max(0.0) / grid.cell.x) as usize).min(grid.cols - 1);
            let (low, high) = (band.from.min(to), band.from.max(to));
            let rows = [line(low.y), line(high.y).min(count.div_ceil(grid.cols)), col(low.x), col(high.x)];
            if band.rows != Some(rows) {
                band.rows = Some(rows);
                let [top, bottom, left, right] = rows;
                let lines = (top..=bottom).flat_map(|line| (left..=right).map(move |col| line * grid.cols + col));
                let marked: Vec<usize> = lines.filter(|&row| row < count).collect();
                tab.mark_rows(&marked, line(to.y) * grid.cols + col(to.x), &band.before, band.flip);
                // Подсветка строк уже нарисована по-старому.
                ui.ctx().request_repaint();
            }
            let place = |at: Vec2| rect.min + at - Vec2::new(0.0, offset);
            let frame = Rect::from_two_pos(place(band.from), place(to));
            let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            let line = Stroke::new(1.0, ACCENT.gamma_multiply(0.8));
            painter.rect(frame, 2.0, ACCENT.gamma_multiply(0.12), line, StrokeKind::Inside);
        }
        if !down || band.tab != tab.id {
            self.band = None;
            ui.ctx().request_repaint();
        }
    }

    /// Строка или плитка. Возвращает `true`, если от неё потянули рамку.
    fn row_ui(&mut self, ui: &mut Ui, n: usize, row: usize, rect: Rect, largest: u64) -> bool {
        let response = ui.interact(rect, ui.scope_id().with(("row", row)), row_sense(ui));
        let mut pulled = response.drag_started_by(PointerButton::Primary);
        let tab = self.panes[n].tab();
        let Some(entry) = tab.entry(row) else { return pulled };
        let visuals = ui.visuals();
        let selected = tab.is_selected(row);
        let fill = match (selected, response.hovered()) {
            (true, _) if self.active == n => Some(ACCENT.gamma_multiply(0.28)),
            (true, _) => Some(soft(visuals, true)),
            (false, true) => Some(soft(visuals, false)),
            _ => None,
        };
        let tiles = self.panes[n].view.tiles;
        let back = rect.shrink2(if tiles { Vec2::splat(3.0) } else { Vec2::new(6.0, 1.0) });
        if let Some(fill) = fill {
            ui.painter().rect_filled(back, 7.0, fill);
        }
        let color = if entry.hidden { visuals.weak_text_color() } else { visuals.text_color() };
        let renaming = self.rename.as_ref().is_some_and(|rename| {
            rename.tab == tab.id && rename.pane == n && rename.folder == tab.base() && rename.name == entry.name
        });
        let look = match tiles {
            true => tile_look(ui, back, entry, tab.base(), &mut self.thumbs, color, renaming),
            false => row_look(ui, rect, entry, tab.base(), &mut self.icons, color, renaming, largest, self.now),
        };

        let path = tab.path_of(entry);
        let is_dir = entry.is_dir;
        let (found, in_zip) = (tab.disk.is_some(), tab.zip);
        if tiles && !response.context_menu_opened() && self.band.is_none() {
            let size = size_text(entry);
            let date = format::date(entry.modified, self.now);
            let about = if size.is_empty() { date } else { format!("{size} · {date}") };
            let place = if found { format!("\n{}", entry.place) } else { String::new() };
            response.clone().on_hover_text(format!("{}\n{about}{place}", entry.text));
        }
        if response.double_clicked() {
            self.actions.push(Action::Enter(n, path.clone()));
        }
        if response.middle_clicked() && is_dir {
            self.actions.push(Action::NewTab(n, path.clone()));
        }
        let one = tab.marks.len() <= 1;
        if pulled {
            // За значок, имя и выделенную строку тянется файл, с пустого места — рамка.
            let from = ui.input(|i| i.pointer.press_origin());
            if selected || from.is_some_and(|from| look.file.contains(from)) {
                pulled = false;
                if !selected {
                    let tab = self.panes[n].tab_mut();
                    tab.move_cursor(row);
                    tab.reveal = false;
                }
                self.active = n;
                self.leave_omni(ui.ctx());
                if self.panes[n].tab().zip {
                    self.fail(tr("Из архива файлы достают копированием: Ctrl+C или кнопка «Копировать»", "To take files out of an archive, copy them: Ctrl+C or the “Copy” button").into());
                } else {
                    drag::begin(self.selected_paths());
                }
            }
        }
        if self.active == n && self.panes[n].tab().cursor == Some(row) {
            self.focus_at = rect.left_bottom() + Vec2::new(40.0, 0.0);
        }
        if is_dir {
            self.offer_landing(ui, back, &path, None);
        }
        // С Shift открывается сразу меню Windows.
        let shift = ui.input(|i| i.modifiers.shift);
        if response.secondary_clicked() && shift {
            self.actions.push(Action::System(On::Selected { keys: false }));
        } else if is_dir {
            let starred = self.favorites.contains(&path);
            folder_menu(&response, &mut self.actions, n, &path, Some(one), found, starred);
        } else {
            response.context_menu(|ui| {
                if ui.button(tr("Открыть", "Open")).clicked() {
                    self.actions.push(Action::Enter(n, path.clone()));
                }
                if archive::is_zip(&path) && !in_zip && ui.button(tr("Открыть в другой программе", "Open in another program")).clicked() {
                    self.actions.push(Action::Launch(path.clone()));
                }
                if found && ui.button(REVEAL.get()).clicked() {
                    self.actions.push(Action::Reveal(n, path.clone()));
                }
                common_menu(ui, &mut self.actions, &path, Some(one), Kind { is_dir: false, in_zip });
            });
        }
        if response.clicked() || response.secondary_clicked() || response.middle_clicked() {
            self.active = n;
            // Щёлкнутая строка и так видна, прокручивать не нужно.
            let modifiers = ui.input(|i| i.modifiers);
            let tab = self.panes[n].tab_mut();
            if response.secondary_clicked() && tab.is_selected(row) {
                // Меню относится ко всему выделенному.
            } else if modifiers.shift && !response.secondary_clicked() {
                tab.extend_to(row);
            } else if modifiers.ctrl {
                tab.toggle(row);
            } else {
                tab.move_cursor(row);
            }
            tab.reveal = false;
        }
        if renaming {
            self.rename_ui(ui, look.field);
        }
        pulled
    }

    fn rename_ui(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(rename) = &mut self.rename else { return };
        let id = Id::unique("rename");
        rename.drawn = true;
        if std::mem::take(&mut rename.fresh) {
            // Расширение обычно оставляют, поэтому выделено только имя.
            let path = Path::new(&rename.text);
            let stem = match rename.folder.join(&rename.name).is_dir() {
                true => rename.text.chars().count(),
                false => path.file_stem().map_or(0, |stem| stem.to_string_lossy().chars().count()),
            };
            let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            let range = CCursorRange::two(CCursor::new(0), CCursor::new(stem));
            state.cursor.set_char_range(Some(range));
            TextEdit::store_state(ui.ctx(), id, state);
            ui.memory_mut(|m| m.request_focus(id));
        }
        let edit = TextEdit::singleline(&mut rename.text).id(id).margin(Vec2::new(5.0, 2.0));
        if ui.put(rect, edit).lost_focus() {
            self.commit_rename(false);
        }
    }

    fn bar(&mut self, ui: &mut Ui) {
        let any = self.panes[self.active].tab().selected().is_some()
            || !self.panes[self.active].tab().marks.is_empty();
        let side = if self.active == 0 { tr("вправо", "right") } else { tr("влево", "left") };
        // В узком окне остаются одни значки, подписи — в подсказках.
        let short = ui.available_width() < 700.0;
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let mut button = |enabled, glyph, title: &str, hint: &str, action| {
                let shown = if short { "" } else { title };
                let hint = if short { &format!("{title}. {hint}") } else { hint };
                if labelled(ui, enabled, glyph, shown).on_hover_text(hint).clicked() {
                    self.actions.push(action);
                }
            };
            if self.two {
                let hint = tr("Из этой панели в другую. Через буфер: Ctrl+C и Ctrl+V", "From this pane to the other. With the clipboard: Ctrl+C and Ctrl+V");
                button(any, glyph::COPY, &say!("Копировать {side}", "Copy {side}"), hint, Action::ToOther { cut: false });
                let hint = tr("Из этой панели в другую. Через буфер: Ctrl+X и Ctrl+V", "From this pane to the other. With the clipboard: Ctrl+X and Ctrl+V");
                button(any, glyph::MOVE, &say!("Переместить {side}", "Move {side}"), hint, Action::ToOther { cut: true });
            } else {
                button(any, glyph::COPY, tr("Копировать", "Copy"), "Ctrl+C", Action::Clip { cut: false });
                button(any, glyph::CUT, tr("Вырезать", "Cut"), "Ctrl+X", Action::Clip { cut: true });
                button(true, glyph::PASTE, tr("Вставить", "Paste"), "Ctrl+V", Action::Paste);
            }
            button(true, glyph::NEW, tr("Новая папка", "New folder"), "Ctrl+Shift+N", Action::NewFolder);
            button(any, glyph::RENAME, tr("Переименовать", "Rename"), "F2", Action::Rename);
            button(any, glyph::BIN, tr("В корзину", "Recycle"), "Delete", Action::Recycle);
            let hint = self.history.last().map_or(String::new(), |(what, _)| format!("Ctrl+Z: {what}"));
            button(!self.history.is_empty(), glyph::UNDO, tr("Отменить", "Undo"), &hint, Action::Undo);
            if self.busy.is_closing() {
                ui.label(tr("Закончу с файлами и закроюсь", "Will close when the files are done"));
            } else if let Some(task) = &self.task {
                let percent = task.progress.part().map_or(0.0, |part| part * 100.0);
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                ui.label(format!("{}… {percent:.0}%", task.title));
                if ui.button(tr("Остановить", "Stop")).clicked() {
                    self.actions.push(Action::StopTask);
                }
            } else if self.busy.is_busy() {
                ui.label(tr("Работаю с файлами…", "Working with files…"));
            }
            // В узком окне места нет: язык меняют один раз, а кнопки выше нужны всегда.
            if ui.available_width() > 90.0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // На кнопке тот язык, который она включит, и на нём же.
                    let other = tr("English", "Русский");
                    if ui.add(egui::Button::new(other).small().frame_when_inactive(false)).clicked() {
                        self.actions.push(Action::Language(!is_english()));
                    }
                });
            }
        });
    }

    /// Строка внизу, когда открыт поиск по диску.
    fn found_text(&self, n: usize) -> String {
        let (tab, hidden) = (self.panes[n].tab(), self.panes[n].view.hidden);
        if tab.marks.len() > 1 {
            return summary(tab);
        }
        if tab.filter.trim().is_empty() {
            return String::new();
        }
        let mut line = say!("Найдено: {}", "Found: {}", format::number(tab.listing.shown.len()));
        if tab.inside {
            if tab.filter.trim().chars().count() < inside::SHORTEST {
                return String::new();
            }
            line += &say!(". Проверено файлов: {}", ". Files checked: {}", format::number(tab.listing.looked));
            if tab.listing.is_reading() {
                line += tr(", ищу…", ", searching…");
            } else if tab.listing.capped {
                line += tr(". Показано не всё: наберите больше слов", ". Not everything is shown: type more words");
            } else if !hidden {
                line += tr(". Без скрытых файлов", ". Hidden files not included");
            }
            return line;
        }
        if tab.listing.capped {
            line = say!("Показаны первые {}, уточните имя", "First {} shown, type more of the name", format::number(search::LIMIT));
        }
        let coming = tab.disk.as_ref().and_then(|disk| self.searcher.coming(disk));
        match coming.filter(|index| !index.is_done()) {
            Some(index) => line += &say!(". Читаю диск, имён: {}", ". Reading the drive, names: {}", format::number(index.count())),
            None if !hidden => line += tr(". Без скрытых файлов", ". Hidden files not included"),
            None => {}
        }
        line
    }

    fn footer_ui(&mut self, ui: &Ui, mut rect: Rect, n: usize) {
        let tiles = self.panes[n].view.tiles;
        for (on, glyph, hint) in [(true, glyph::TILES, tr("Миниатюры (Ctrl+2)", "Thumbnails (Ctrl+2)")), (false, glyph::LIST, tr("Список (Ctrl+1)", "List (Ctrl+1)"))] {
            let at = Rect::from_min_max(Pos2::new(rect.right() - 26.0, rect.top() + 3.0), rect.max - Vec2::new(0.0, 3.0));
            rect.max.x -= 28.0;
            let button = ui.interact(at, ui.scope_id().with(("look", on)), Sense::click());
            pill(ui, at, &button, tiles == on);
            let color = if tiles == on { ACCENT } else { ui.visuals().weak_text_color() };
            sign(ui, at.center(), glyph, 13.0, color);
            if button.on_hover_text(hint).clicked() {
                self.active = n;
                self.panes[n].show_tiles(on);
            }
        }
        let tab = self.panes[n].tab();
        let line = if tab.disk.is_some() { self.found_text(n) } else { summary(tab) };
        let (mut line, mut color) = (line, ui.visuals().weak_text_color());
        if let Some(message) = self.message.as_ref().filter(|_| self.active == n) {
            line = message.text.replace(['\r', '\n'], " ");
            color = if message.is_error { ERROR } else { ui.visuals().text_color() };
        }
        text(ui, rect.left_center(), rect.right() - 6.0, &line, 12.5, color);
    }
}

/// Где у строки или плитки сам файл: отсюда его тянут мышью, и здесь правят имя.
struct Look {
    file: Rect,
    field: Rect,
}

#[expect(clippy::too_many_arguments)]
fn row_look(
    ui: &Ui,
    rect: Rect,
    entry: &Entry,
    base: &Path,
    icons: &mut Icons,
    color: Color32,
    renaming: bool,
    largest: u64,
    now: u64,
) -> Look {
    let columns = Columns::new(rect);
    let weak = ui.visuals().weak_text_color();
    if let Some(icon) = icons.get(&IconId::of(entry, base)) {
        draw_icon(ui, icon.id(), Pos2::new(columns.name.0 - 16.0, rect.center().y));
    }
    let y = rect.center().y;
    if !renaming {
        let (left, end) = columns.name;
        // Рядом с найденным видно, где оно лежит; имени достаётся большая часть места.
        let edge = if entry.place.is_empty() { end } else { left + (end - left) * 0.6 };
        text(ui, Pos2::new(left, y), edge, &entry.text, 14.0, color);
        if !entry.place.is_empty() {
            let font = FontId::proportional(14.0);
            let used = ui.painter().layout_no_wrap(entry.text.to_string(), font, color).size().x;
            let from = (left + used).min(edge) + 12.0;
            let place = short_place(&entry.place, end - from, |part| {
                ui.painter().layout_no_wrap(part.to_owned(), FontId::proportional(12.0), weak).size().x
            });
            text(ui, Pos2::new(from, y + 1.0), end, &place, 12.0, weak);
        }
    }
    let right = |x: f32, text: String| {
        let font = FontId::proportional(12.5);
        ui.painter().text(Pos2::new(x, y), Align2::RIGHT_CENTER, text, font, weak);
    };
    if let Some((left, end)) = columns.kind {
        text(ui, Pos2::new(left, y), end, &entry.extension().to_uppercase(), 12.5, weak);
    }
    right(columns.size.1, size_text(entry));
    // Доля от самого большого в списке: сразу видно, что занимает место.
    let whole = columns.size.1 - columns.size.0;
    let part = whole * (entry.size as f64 / largest.max(1) as f64) as f32;
    // Полоска короче двух точек похожа на соринку.
    if part >= 2.0 {
        let bar = Rect::from_min_max(
            Pos2::new(columns.size.1 - part, rect.bottom() - 5.0),
            Pos2::new(columns.size.1, rect.bottom() - 3.0),
        );
        ui.painter().rect_filled(bar, 1.0, ACCENT.gamma_multiply(0.8));
    }
    if let Some((_, end)) = columns.date {
        right(end, format::date(entry.modified, now));
    }
    let name = ui.painter().layout_no_wrap(entry.text.to_string(), FontId::proportional(14.0), color).size().x;
    let end = (columns.name.0 + name + 6.0).min(columns.name.1);
    Look {
        file: Rect::from_x_y_ranges(columns.name.0 - 26.0..=end, rect.y_range()),
        field: Rect::from_x_y_ranges(columns.name.0 - 5.0..=columns.name.1, rect.shrink(1.0).y_range()),
    }
}

fn tile_look(
    ui: &Ui,
    rect: Rect,
    entry: &Entry,
    base: &Path,
    thumbs: &mut Thumbs,
    color: Color32,
    renaming: bool,
) -> Look {
    let side = thumbs::SIDE;
    let scale = ui.ctx().pixels_per_point();
    let place = Rect::from_min_size(Pos2::new(rect.center().x - side / 2.0, rect.top() + 5.0), Vec2::splat(side));
    let mut file = place.shrink(side / 4.0);
    if let Some(picture) = thumbs.get(entry, base) {
        // Точка в точку: готовая картинка уже нужного размера.
        let size = picture.resolution_vec2() / scale;
        let min = place.center() - size / 2.0;
        let min = Pos2::new((min.x * scale).round(), (min.y * scale).round()) / scale;
        file = Rect::from_min_size(min, size);
        let whole = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(picture.id(), file, whole, Color32::WHITE);
    }
    let top = place.bottom() + 4.0;
    if !renaming {
        let mut job = LayoutJob::simple(entry.text.to_string(), FontId::proportional(12.5), color, rect.width() - 8.0);
        job.wrap.max_rows = 2;
        job.halign = Align::Center;
        let name = ui.painter().layout_job(job);
        let at = Pos2::new(rect.center().x, top);
        file = file.union(name.rect.translate(at.to_vec2()));
        ui.painter().galley(at, name, color);
    }
    let field = Rect::from_x_y_ranges(rect.left() + 2.0..=rect.right() - 2.0, top..=top + 26.0);
    Look { file, field }
}

/// Как разложены записи: строками или плитками.
#[derive(Clone, Copy)]
struct Grid {
    cols: usize,
    cell: Vec2,
}

impl Grid {
    fn new(width: f32, tiles: bool) -> Self {
        if !tiles {
            return Self { cols: 1, cell: Vec2::new(width, ROW) };
        }
        let cols = (width / TILE.x).floor().max(1.0);
        Self { cols: cols as usize, cell: Vec2::new(width / cols, TILE.y) }
    }
}

struct Columns {
    name: (f32, f32),
    /// Расширение: видно и по имени, поэтому только в широкой панели.
    kind: Option<(f32, f32)>,
    size: (f32, f32),
    /// В узкой панели даты нет: имя важнее.
    date: Option<(f32, f32)>,
}

impl Columns {
    fn new(rect: Rect) -> Self {
        let right = rect.right() - 14.0;
        let date = (rect.width() >= 360.0).then_some((right - 104.0, right));
        let right = if date.is_some() { right - 112.0 } else { right };
        let kind = (rect.width() >= 560.0).then_some((right - 148.0, right - 90.0));
        let end = kind.map_or(right - 84.0, |(left, _)| left - 8.0);
        Self { name: (rect.left() + 38.0, end), kind, size: (right - 74.0, right), date }
    }
}

pub fn area(ui: &mut Ui, rect: Rect, salt: impl std::hash::Hash + std::fmt::Debug) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(salt));
    child.set_clip_rect(rect.expand(2.0).intersect(ui.clip_rect()));
    child
}

/// Всё окно, кроме верхней полосы: её кнопки работают и во время просмотра.
fn rest_of(all: Rect) -> Rect {
    all.with_min_y(all.top() + TOP)
}

/// Нажат ли пробел. Удержание не считается, иначе просмотр замигал бы.
fn space(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| {
        let mut pressed = false;
        i.events.retain(|event| match event {
            Event::Key { key: Key::Space, pressed: true, repeat, modifiers, .. } if modifiers.is_none() => {
                pressed |= !repeat;
                false
            }
            Event::Text(text) => text != " ",
            _ => true,
        });
        pressed
    })
}

/// Мышью по списку тянут рамку, а пальцем его прокручивают.
fn row_sense(ui: &Ui) -> Sense {
    if ui.input(|i| i.any_touches()) { Sense::click() } else { Sense::click_and_drag() }
}

/// Подложка выбранного или того, что под мышью: заметна и в светлой, и в тёмной теме.
fn soft(visuals: &egui::Visuals, strong: bool) -> Color32 {
    visuals.text_color().gamma_multiply(if strong { 0.13 } else { 0.06 })
}

/// Одна строка текста по центру высоты; что не помещается, заменяется многоточием.
pub fn text(ui: &Ui, left: Pos2, right: f32, text: &str, size: f32, color: Color32) {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), FontId::proportional(size), color);
    job.wrap = TextWrapping::truncate_at_width((right - left.x).max(0.0));
    let galley = ui.painter().layout_job(job);
    let at = Pos2::new(left.x, left.y - galley.size().y / 2.0);
    ui.painter().galley(at, galley, color);
}

fn draw_icon(ui: &Ui, texture: egui::TextureId, center: Pos2) {
    // Ровно по точкам экрана, иначе значок замылится.
    let scale = ui.ctx().pixels_per_point();
    let min = center - Vec2::splat(icons::SIZE / 2.0);
    let min = Pos2::new((min.x * scale).round() / scale, (min.y * scale).round() / scale);
    let side = (icons::SIZE * scale).round() / scale;
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter().image(texture, Rect::from_min_size(min, Vec2::splat(side)), uv, Color32::WHITE);
}

/// Значок из шрифта, серединой в точке.
pub fn sign(ui: &Ui, center: Pos2, glyph: &str, size: f32, color: Color32) {
    ui.painter().text(center, Align2::CENTER_CENTER, glyph, FontId::proportional(size), color);
}

/// Подложка кнопки: плавно появляется под мышью.
fn pill(ui: &Ui, rect: Rect, response: &Response, on: bool) {
    let shown = ui.ctx().animate_bool(response.id, response.hovered());
    if on {
        ui.painter().rect_filled(rect, 8.0, ACCENT.gamma_multiply(0.22));
    }
    if shown > 0.0 {
        let press = if response.is_pointer_button_down_on() { 0.16 } else { 0.09 };
        ui.painter().rect_filled(rect, 8.0, ui.visuals().text_color().gamma_multiply(press * shown));
    }
}

fn faded(visuals: &egui::Visuals, enabled: bool) -> Color32 {
    if enabled { visuals.text_color() } else { visuals.weak_text_color().gamma_multiply(0.45) }
}

/// Квадратная кнопка со значком. `on` — включённый переключатель.
pub fn tool(ui: &mut Ui, enabled: bool, on: bool, glyph: &str, hint: &str) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(34.0), sense);
    if enabled {
        pill(ui, rect, &response, on);
    }
    let color = if on { ACCENT } else { faded(ui.visuals(), enabled) };
    sign(ui, rect.center(), glyph, 15.0, color);
    response.on_hover_text(hint)
}

/// Кнопка нижней полосы: значок и подпись.
fn labelled(ui: &mut Ui, enabled: bool, glyph: &str, title: &str) -> Response {
    let color = faded(ui.visuals(), enabled);
    let label = ui.painter().layout_no_wrap(title.to_owned(), FontId::proportional(13.5), color);
    let width = if title.is_empty() { 36.0 } else { label.size().x + 46.0 };
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), sense);
    let visuals = ui.visuals();
    let border = Stroke::new(1.0, visuals.window_stroke.color);
    ui.painter().rect(rect, 8.0, visuals.window_fill, border, StrokeKind::Inside);
    if enabled {
        pill(ui, rect, &response, false);
    }
    let y = rect.center().y;
    sign(ui, Pos2::new(rect.left() + 18.0, y), glyph, 14.0, if enabled { ACCENT } else { color });
    if !title.is_empty() {
        ui.painter().galley(Pos2::new(rect.left() + 33.0, y - label.size().y / 2.0), label, color);
    }
    response
}

/// Значок программы слева вверху.
fn folder_mark(ui: &Ui, rect: Rect) {
    let tab = Rect::from_min_size(rect.min - Vec2::new(0.0, 2.0), Vec2::new(8.0, 6.0));
    ui.painter().rect_filled(tab, 2.0, ACCENT.gamma_multiply(0.7));
    ui.painter().rect_filled(rect, 3.0, ACCENT);
}

/// Две панели рядом; включённые закрашены.
fn two_panes_sign(ui: &Ui, center: Pos2, on: bool) {
    let color = if on { ACCENT } else { ui.visuals().text_color() };
    let fill = if on { ACCENT.gamma_multiply(0.35) } else { Color32::TRANSPARENT };
    for x in [-4.5, 4.5] {
        let half = Rect::from_center_size(center + Vec2::new(x, 0.0), Vec2::new(7.0, 13.0));
        ui.painter().rect(half, 2.0, fill, Stroke::new(1.2, color), StrokeKind::Middle);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Sign {
    Minimize,
    /// Внутри — развёрнуто ли окно сейчас.
    Maximize(bool),
    Close,
}

/// Кнопка окна. Щелчок ловит вся её клетка до края экрана, видна только середина.
fn window_button(ui: &Ui, rect: Rect, what: Sign, hint: &str) -> Response {
    let name = match what {
        Sign::Minimize => "minimize",
        Sign::Maximize(_) => "maximize",
        Sign::Close => "close",
    };
    let response = ui.interact(rect, ui.scope_id().with(name), Sense::click());
    let back = Rect::from_center_size(rect.center(), Vec2::new(34.0, 30.0));
    let mut color = ui.visuals().text_color();
    if what == Sign::Close {
        let shown = ui.ctx().animate_bool(response.id, response.hovered());
        let red = if response.is_pointer_button_down_on() { ERROR.gamma_multiply(0.8) } else { ERROR };
        ui.painter().rect_filled(back, 8.0, red.gamma_multiply(shown));
        color = color.lerp_to_gamma(Color32::WHITE, shown);
    } else {
        pill(ui, back, &response, false);
    }
    let (c, stroke) = (rect.center(), Stroke::new(1.4, color));
    let painter = ui.painter();
    let square = |shift: Vec2, side: f32| Rect::from_center_size(c + shift, Vec2::splat(side));
    match what {
        Sign::Minimize => _ = painter.hline(c.x - 5.0..=c.x + 5.0, c.y, stroke),
        Sign::Maximize(false) => {
            painter.rect_stroke(square(Vec2::ZERO, 10.0), 2.5, stroke, StrokeKind::Middle);
        }
        Sign::Maximize(true) => {
            painter.rect_stroke(square(Vec2::new(-1.5, 1.5), 8.0), 2.0, stroke, StrokeKind::Middle);
            // От заднего окна виден только уголок.
            let corner = [Vec2::new(-1.5, -5.5), Vec2::new(5.5, -5.5), Vec2::new(5.5, 1.5)];
            painter.add(Shape::line(corner.map(|d| c + d).to_vec(), stroke));
        }
        Sign::Close => {
            for side in [-1.0, 1.0] {
                let arm = Vec2::new(4.8, 4.8 * side);
                painter.line_segment([c - arm, c + arm], stroke);
            }
        }
    }
    response.on_hover_text(hint)
}

fn side_title(ui: &mut Ui, title: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
    let at = Pos2::new(rect.left() + 9.0, rect.center().y);
    text(ui, at, rect.right(), title, 12.0, ui.visuals().weak_text_color());
}

/// `space`: у дисков внешнее `Some`, внутри — свободно и всего, если диск ответил.
fn side_row(
    ui: &mut Ui,
    title: &str,
    icon: Option<egui::TextureId>,
    current: bool,
    space: Option<Option<(u64, u64)>>,
) -> Response {
    let height = if matches!(space, Some(Some(_))) { 50.0 } else { 30.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let visuals = ui.visuals();
    if current || response.hovered() {
        let fill = soft(visuals, current);
        ui.painter().rect_filled(rect, 8.0, fill);
    }
    if current {
        let mark = Rect::from_center_size(rect.left_center() + Vec2::new(1.5, 0.0), Vec2::new(3.0, 16.0));
        ui.painter().rect_filled(mark, 1.5, ACCENT);
    }
    let y = rect.top() + 15.0;
    if let Some(icon) = icon {
        draw_icon(ui, icon, Pos2::new(rect.left() + 18.0, y));
    }
    let left = rect.left() + 34.0;
    text(ui, Pos2::new(left, y), rect.right() - 6.0, title, 13.5, visuals.text_color());
    if let Some(Some((free, total))) = space {
        let bar = Rect::from_min_max(Pos2::new(left, y + 11.0), Pos2::new(rect.right() - 8.0, y + 15.0));
        ui.painter().rect_filled(bar, 2.0, visuals.widgets.noninteractive.bg_stroke.color);
        let used = 1.0 - free as f32 / total as f32;
        let color = if used > 0.92 { ERROR } else { ACCENT };
        let filled = Rect::from_min_size(bar.min, Vec2::new(bar.width() * used.clamp(0.0, 1.0), 4.0));
        ui.painter().rect_filled(filled, 2.0, color);
        let line = say!("свободно {}", "{} free", format::size(free));
        text(ui, Pos2::new(left, y + 24.0), rect.right(), &line, 11.5, visuals.weak_text_color());
    }
    response
}

/// `edit` — это строка списка, её можно менять; внутри — выделена ли она одна.
fn folder_menu(
    response: &Response,
    actions: &mut Vec<Action>,
    n: usize,
    path: &Path,
    edit: Option<bool>,
    found: bool,
    starred: bool,
) {
    response.context_menu(|ui| {
        if ui.button(tr("Открыть", "Open")).clicked() {
            actions.push(Action::Go(path.to_owned()));
        }
        if ui.button(tr("Открыть в новой вкладке", "Open in a new tab")).clicked() {
            actions.push(Action::NewTab(n, path.to_owned()));
        }
        if ui.button(tr("Открыть в другой панели", "Open in the other pane")).clicked() {
            actions.push(Action::OtherPane(n, path.to_owned()));
        }
        star_menu(ui, actions, path, starred);
        if found && ui.button(REVEAL.get()).clicked() {
            actions.push(Action::Reveal(n, path.to_owned()));
        }
        common_menu(ui, actions, path, edit, Kind { is_dir: true, in_zip: archive::is_inside(path) });
    });
}

fn star_menu(ui: &mut Ui, actions: &mut Vec<Action>, path: &Path, starred: bool) {
    let title = match starred {
        true => tr("Убрать из избранного", "Remove from favorites"),
        false => tr("Добавить в избранное", "Add to favorites"),
    };
    if ui.button(title).clicked() {
        actions.push(Action::Star(path.to_owned()));
    }
}

/// На чём открыли меню.
#[derive(Clone, Copy)]
struct Kind {
    is_dir: bool,
    in_zip: bool,
}

/// То, что нужно реже.
fn more_menu(ui: &mut Ui, actions: &mut Vec<Action>, path: &Path, edit: Option<bool>, is_dir: bool) {
    if edit.is_some() && ui.button(tr("Кто держит файл", "Who holds the file")).clicked() {
        actions.push(Action::Holders);
    }
    if is_dir {
        more_folder_menu(ui, actions, path);
    } else if ui.button(tr("Контрольная сумма SHA-256", "SHA-256 checksum")).clicked() {
        actions.push(Action::Sum(path.to_owned()));
    }
}

fn more_folder_menu(ui: &mut Ui, actions: &mut Vec<Action>, path: &Path) {
    if ui.button(tr("Карта: что занимает место", "Map: what takes space")).clicked() {
        actions.push(Action::Map(path.to_owned()));
    }
    if ui.button(tr("Найти одинаковые файлы", "Find identical files")).clicked() {
        actions.push(Action::Twins(path.to_owned()));
    }
    if ui.button(tr("Открыть терминал здесь", "Open a terminal here")).clicked() {
        actions.push(Action::Terminal(path.to_owned()));
    }
}

fn common_menu(ui: &mut Ui, actions: &mut Vec<Action>, path: &Path, edit: Option<bool>, kind: Kind) {
    ui.separator();
    if let Some(one) = edit {
        if one && ui.button(tr("Просмотр (Пробел)", "Preview (Space)")).clicked() {
            actions.push(Action::Look);
        }
        if ui.button(tr("Вырезать", "Cut")).clicked() {
            actions.push(Action::Clip { cut: true });
        }
        if ui.button(tr("Копировать", "Copy")).clicked() {
            actions.push(Action::Clip { cut: false });
        }
        if ui.button(if one { tr("Переименовать", "Rename") } else { tr("Переименовать…", "Rename…") }).clicked() {
            actions.push(Action::Rename);
        }
        if ui.button(tr("В корзину", "Recycle")).clicked() {
            actions.push(Action::Recycle);
        }
        if ui.button(tr("Удалить насовсем…", "Delete permanently…")).clicked() {
            actions.push(Action::Erase);
        }
        ui.separator();
        if !kind.in_zip {
            if !kind.is_dir && archive::is_zip(path) && ui.button(tr("Распаковать", "Extract")).clicked() {
                actions.push(Action::Unpack(path.to_owned()));
            }
            if ui.button(tr("Сжать в архив ZIP", "Compress to a ZIP archive")).clicked() {
                actions.push(Action::Pack);
            }
        }
    }
    if !kind.in_zip {
        ui.menu_button(MORE.get(), |ui| more_menu(ui, actions, path, edit, kind.is_dir));
    }
    if ui.button(tr("Показать в Проводнике", "Show in Explorer")).clicked() {
        actions.push(Action::ShowInExplorer(path.to_owned()));
    }
    if ui.button(tr("Скопировать путь", "Copy path")).clicked() {
        ui.ctx().copy_text(path.display().to_string());
    }
    ui.separator();
    let on = if edit.is_some() { On::Selected { keys: false } } else { On::Path(path.to_owned()) };
    system_menu(ui, actions, on);
}

/// Последние строки любого меню.
fn system_menu(ui: &mut Ui, actions: &mut Vec<Action>, on: On) {
    let hint = tr("Команды других программ, например 7-Zip, и «Отправить». Сразу: Shift и правая кнопка", "Commands of other programs, such as 7-Zip, and “Send to”. Directly: Shift and right-click");
    if ui.button(tr("Меню Windows…", "Windows menu…")).on_hover_text(hint).clicked() {
        actions.push(Action::System(on.clone()));
    }
    if ui.button(tr("Свойства", "Properties")).clicked() {
        actions.push(Action::Properties(on));
    }
}

const READ_ONLY: Text = Text("Внутри архива ничего менять нельзя. Скопируйте файлы в обычную папку", "Nothing can be changed inside an archive. Copy the files to an ordinary folder");
const ERASED: Text = Text("Удалено насовсем", "Deleted permanently");
const MORE: Text = Text("Ещё", "More");
const REVEAL: Text = Text("Открыть папку с этим файлом", "Open the folder with this file");

/// «Диск C»; у сетевой папки буквы нет.
fn disk_name(root: &Path) -> String {
    match root.as_os_str().as_encoded_bytes() {
        [letter, b':', ..] => say!("Диск {}", "Drive {}", char::from(*letter).to_ascii_uppercase()),
        _ => tr("Весь диск", "Whole drive").into(),
    }
}

/// Путь, у которого видны последние папки: они говорят о файле больше, чем начало.
fn short_place(place: &str, room: f32, width: impl Fn(&str) -> f32) -> String {
    if width(place) <= room {
        return place.to_owned();
    }
    let cuts = place.match_indices('\\').map(|(at, _)| format!("…{}", &place[at..]));
    // Хотя бы самая близкая папка видна всегда, пусть и не целиком.
    let mut last = String::new();
    for cut in cuts {
        last = cut;
        if width(&last) <= room {
            break;
        }
    }
    last
}

/// Надпись вместо списка, если показывать нечего.
fn note(tab: &Tab) -> Option<String> {
    if let Some(error) = &tab.listing.error {
        return Some(error.clone());
    }
    if !tab.listing.shown.is_empty() {
        return None;
    }
    if let Some(disk) = &tab.disk {
        let short = tab.filter.trim().chars().count() < inside::SHORTEST;
        return Some(match tab.filter.trim() {
            _ if tab.inside && short => tr("Наберите слова, которые есть в файле", "Type words that are in the file").into(),
            "" => tr("Наберите имя файла или его часть", "Type a file name or part of it").into(),
            _ if tab.listing.is_reading() || tab.seek.is_some() => tr("Ищу…", "Searching…").into(),
            _ if tab.inside => tr("В файлах этой папки такого текста нет", "There is no such text in the files of this folder").into(),
            _ => say!("{}: ничего не найдено", "{}: nothing found", disk_name(disk)),
        });
    }
    Some(match (tab.listing.is_reading(), tab.filter.is_empty()) {
        (true, _) => tr("Читаю папку…", "Reading the folder…").into(),
        (false, true) if tab.listing.entries.is_empty() => tr("Папка пуста", "The folder is empty").into(),
        (false, true) => tr("Здесь только скрытые файлы", "There are only hidden files here").into(),
        (false, false) => tr("Ничего не найдено", "Nothing found").into(),
    })
}

/// Размер для колонки: у папки он может быть ещё не посчитан или посчитан не весь.
fn size_text(entry: &Entry) -> String {
    let size = format::size(entry.size);
    match entry.known {
        _ if !entry.is_dir => size,
        Known::No => String::new(),
        Known::Counting if entry.size == 0 => "…".into(),
        Known::Counting => size + "…",
        Known::Exact => size,
        // Внутрь не пустили совсем.
        Known::AtLeast if entry.size == 0 => "—".into(),
        Known::AtLeast => say!("от {size}", "{size} or more"),
    }
}

/// Общий размер; если посчитано не всё, это видно.
fn total_text<'a>(entries: impl Iterator<Item = &'a Entry>) -> String {
    let (mut size, mut counting, mut partial) = (0, false, false);
    for entry in entries {
        size += entry.size;
        counting |= entry.is_dir && entry.known == Known::Counting;
        partial |= entry.is_dir && !entry.is_link && matches!(entry.known, Known::AtLeast | Known::No);
    }
    // «От 5 ГБ» и “5 GB or more”: в английском это в конце.
    let (from, or_more) = if partial { (tr("от ", ""), tr("", " or more")) } else { ("", "") };
    let more = if counting { tr(", считаю…", ", counting…") } else { "" };
    format!("{from}{}{or_more}{more}", format::size(size))
}

fn summary(tab: &Tab) -> String {
    let chosen = tab.selection();
    if let [entry] = chosen[..] {
        return match size_text(entry).as_str() {
            "" | "…" | "—" => entry.text.to_string(),
            size => format!("{}, {size}", entry.text),
        };
    }
    if !chosen.is_empty() {
        let total = total_text(chosen.iter().copied());
        return say!("Выделено: {}, {total}", "Selected: {}, {total}", format::count(chosen.len(), OBJECTS));
    }
    let shown = || tab.listing.shown.iter().map(|&i| &tab.listing.entries[i as usize]);
    let folders = shown().filter(|e| e.is_dir).count();
    let files = format::count(tab.listing.shown.len() - folders, FILES);
    let folders = format::count(folders, FOLDERS);
    format!("{folders}, {files}, {}", total_text(shown()))
}

fn looks_like_path(text: &str) -> bool {
    text.contains(['\\', '/', ':', '%'])
}

/// Куда ведёт набранный путь. Если это файл, открывается его папка, а файл выделяется.
fn resolve(text: &str, here: &Path) -> (PathBuf, Option<OsString>) {
    let mut text = expand(text).replace('/', "\\");
    // «D:» без черты для Windows — текущая папка диска, а не его корень.
    if text.ends_with(':') {
        text.push('\\');
    }
    let path = here.join(text);
    let path = std::path::absolute(&path).unwrap_or(path);
    match (path.is_file(), path.parent()) {
        (true, Some(folder)) => (folder.to_owned(), path.file_name().map(OsString::from)),
        _ => (path, None),
    }
}

/// Подставляет переменные вида `%APPDATA%`; незнакомые остаются как есть.
fn expand(text: &str) -> String {
    let mut parts = text.split('%');
    let mut result = parts.next().unwrap_or_default().to_owned();
    let mut rest: Vec<&str> = parts.collect();
    rest.reverse();
    while let Some(name) = rest.pop() {
        match std::env::var(name) {
            Ok(value) if !name.is_empty() && !rest.is_empty() => {
                result += &value;
                result += rest.pop().unwrap_or_default();
            }
            _ => {
                result.push('%');
                result += name;
            }
        }
    }
    result
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn understands_typed_paths() {
        let here = Path::new("C:\\Windows");
        let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
        assert_eq!(resolve("C:", here), ("C:\\".into(), None));
        assert_eq!(resolve("%WINDIR%/System32", here), (windir.join("System32"), None));
        assert_eq!(resolve(".\\System32\\..\\Fonts", here), ("C:\\Windows\\Fonts".into(), None));
        assert_eq!(resolve("%WINDIR%\\explorer.exe", here), (windir, Some("explorer.exe".into())));
        assert_eq!(expand("100%"), "100%");
        assert_eq!(expand("%нет такой%\\x"), "%нет такой%\\x");
        assert!(!looks_like_path("отчёт 2024"));
    }
}
