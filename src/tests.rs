//! Проверка окна без экрана: события подаются прямо в egui, файлы не запускаются.

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2, ViewportCommand, ViewportId};

use crate::app::{App, WINDOW_BUTTON};
use crate::folder::tests::Folder;
use crate::prefs::Prefs;

const SIZE: Vec2 = Vec2::new(1180.0, 720.0);
/// Кнопка без подписи, левее кнопок окна.
const TWO_PANES: Pos2 = Pos2::new(SIZE.x - 3.0 * WINDOW_BUTTON - 31.0, 24.0);

struct Harness {
    ctx: egui::Context,
    app: App,
    texts: Vec<(String, Pos2)>,
    copied: Vec<String>,
    /// Что программа просила сделать с окном.
    asked: Vec<ViewportCommand>,
    maximized: bool,
    time: f64,
    focused: bool,
}

impl Harness {
    fn new(left: &Path, right: &Path) -> Self {
        let mut h = Self::fresh(left, right);
        h.settle();
        h
    }

    /// Ещё без единого кадра.
    fn fresh(left: &Path, right: &Path) -> Self {
        let mut prefs = Prefs::default();
        prefs.panes[0].tabs = vec![left.to_owned()];
        prefs.panes[1].tabs = vec![right.to_owned()];
        let ctx = egui::Context::default();
        crate::use_style(&ctx, false);
        let app = App::new(&ctx, &prefs);
        Self { ctx, app, texts: vec![], copied: vec![], asked: vec![], maximized: false, time: 0.0, focused: true }
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.time += 0.05;
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
            time: Some(self.time),
            focused: self.focused,
            events,
            ..Default::default()
        };
        input.viewports.entry(ViewportId::ROOT).or_default().maximized = Some(self.maximized);
        let output = self.ctx.run_ui(input, |ui| self.app.show(ui));
        self.texts.clear();
        for clipped in &output.shapes {
            gather(&clipped.shape, clipped.clip_rect, &mut self.texts);
        }
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                self.copied.push(text.clone());
            }
        }
        for viewport in output.viewport_output.values() {
            let ours = |c: &&ViewportCommand| !matches!(c, ViewportCommand::SetTheme(_));
            self.asked.extend(viewport.commands.iter().filter(ours).cloned());
        }
        output
    }

    fn quiet(&mut self, events: Vec<Event>) {
        // Текстуры в тесте никуда не загружаются.
        self.frame(events).textures_delta.clear();
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.quiet(vec![]);
        }
        // Папка и операции с файлами могут занять больше времени, чем три кадра.
        for _ in 0..2000 {
            let working = self.app.busy.is_busy();
            self.quiet(vec![]);
            let busy = |p: &crate::pane::Pane| {
                p.tab().listing.is_reading() || self.app.sizes.is_counting(&p.tab().path)
            };
            let opening = self.app.preview.as_ref().is_some_and(|p| p.is_loading());
            if !working && !opening && !self.app.panes.iter().any(busy) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.quiet(vec![]);
    }

    fn wait(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        for _ in 0..600 {
            self.quiet(vec![]);
            if ready(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("не дождались: {what}: {:?}", self.texts);
    }

    fn shows(&self, text: &str) -> bool {
        self.texts.iter().any(|(t, _)| t == text)
    }

    fn position(&self, text: &str) -> Pos2 {
        let found = self.texts.iter().find(|(t, _)| t == text);
        found.unwrap_or_else(|| panic!("нет «{text}» среди {:?}", self.texts)).1
    }

    fn click_at(&mut self, pos: Pos2, button: PointerButton, times: usize) {
        self.click_with(pos, button, times, Modifiers::NONE);
    }

    fn click_with(&mut self, pos: Pos2, button: PointerButton, times: usize, modifiers: Modifiers) {
        // Пауза, чтобы щелчок не слился с прошлым в двойной.
        self.time += 1.0;
        self.quiet(vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(pos)]);
        for pressed in [true, false].repeat(times) {
            self.quiet(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
        }
        self.quiet(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        self.settle();
    }

    fn click(&mut self, text: &str) {
        self.click_at(self.position(text), PointerButton::Primary, 1);
    }

    fn double_click(&mut self, text: &str) {
        self.click_at(self.position(text), PointerButton::Primary, 2);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        let pressed = true;
        let press = Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        let release = Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers };
        self.quiet(vec![Event::ModifiersChanged(modifiers), press]);
        self.quiet(vec![release, Event::ModifiersChanged(Modifiers::NONE)]);
        self.settle();
    }

    fn write(&mut self, text: &str) {
        for letter in text.chars() {
            self.quiet(vec![Event::Text(letter.to_string())]);
        }
        self.settle();
    }

    fn path(&self, pane: usize) -> &Path {
        &self.app.panes[pane].tab().path
    }

    fn event(&mut self, event: Event) {
        self.quiet(vec![event]);
        self.settle();
    }

    fn chosen(&self, pane: usize) -> Vec<&str> {
        self.app.panes[pane].tab().selection().iter().map(|e| &*e.text).collect()
    }

    fn selected(&self, pane: usize) -> Option<&str> {
        self.app.panes[pane].tab().selected().map(|e| &*e.text)
    }

    fn names(&self, pane: usize) -> Vec<&str> {
        let tab = self.app.panes[pane].tab();
        (0..tab.listing.shown.len()).map(|row| &*tab.entry(row).unwrap().text).collect()
    }
}

fn gather(shape: &Shape, clip: Rect, texts: &mut Vec<(String, Pos2)>) {
    match shape {
        Shape::Text(t) => {
            let at = t.pos + t.galley.rect.center().to_vec2();
            if clip.contains(at) {
                texts.push((t.galley.text().to_owned(), at));
            }
        }
        Shape::Vec(list) => list.iter().for_each(|s| gather(s, clip, texts)),
        _ => {}
    }
}

/// Слева папка с файлами, справа пустая.
fn sample(name: &str) -> (Folder, PathBuf, PathBuf) {
    let folder = Folder::new(name);
    let (left, right) = (folder.0.join("слева"), folder.0.join("справа"));
    std::fs::create_dir_all(left.join("Альбом").join("Лето")).unwrap();
    std::fs::create_dir_all(left.join("Музыка сборник")).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    folder.file("слева/отчёт 10.txt", 3000);
    folder.file("слева/Отчёт 2.txt", 10);
    folder.file("слева/кот.jpg", 200_000);
    (folder, left, right)
}

#[test]
fn walks_through_folders() {
    let (_folder, left, right) = sample("walk");
    let mut h = Harness::new(&left, &right);
    assert_eq!(h.names(0), ["Альбом", "Музыка сборник", "кот.jpg", "Отчёт 2.txt", "отчёт 10.txt"]);
    assert!(h.shows("Папка пуста") && h.shows("2 папки, 3 файла, 198 КБ"), "{:?}", h.texts);

    h.double_click("Альбом");
    assert_eq!(h.path(0), left.join("Альбом"));
    assert!(h.shows("Лето"));
    h.key(Key::Backspace, Modifiers::NONE);
    // После возврата выделена папка, из которой вышли.
    assert_eq!((h.path(0), h.selected(0)), (left.as_path(), Some("Альбом")));
    h.key(Key::ArrowLeft, Modifiers::ALT);
    assert_eq!(h.path(0), left.join("Альбом"));
    h.key(Key::ArrowRight, Modifiers::ALT);
    assert_eq!(h.path(0), left);

    h.key(Key::End, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("отчёт 10.txt"));
    h.key(Key::ArrowUp, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    h.double_click("кот.jpg");
    assert_eq!(h.app.opened, [left.join("Отчёт 2.txt"), left.join("кот.jpg")]);
}

#[test]
fn searches_while_typing() {
    let (_folder, left, right) = sample("search");
    let mut h = Harness::new(&left, &right);
    h.write("отч");
    assert_eq!(h.names(0), ["Отчёт 2.txt", "отчёт 10.txt"]);
    assert!(h.shows("отч"));
    h.write("ёт 10");
    assert_eq!(h.names(0), ["отчёт 10.txt"]);
    // Первый Enter только выбирает найденное, второй открывает.
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.app.opened.is_empty());
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.app.opened, [left.join("отчёт 10.txt")]);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!((h.names(0).len(), h.selected(0)), (5, Some("отчёт 10.txt")));
    h.write("zzz");
    assert!(h.shows("Ничего не найдено"));
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.names(0).len(), 5);
}

#[test]
fn opens_typed_path() {
    let (_folder, left, right) = sample("path");
    let mut h = Harness::new(&left, &right);
    h.key(Key::L, Modifiers::CTRL);
    h.write(&left.join("Альбом").display().to_string());
    assert_eq!(h.names(0).len(), 5, "путь не должен работать как поиск");
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.path(0), left.join("Альбом"));
    // Путь к файлу открывает его папку и выделяет файл.
    h.key(Key::L, Modifiers::CTRL);
    h.write(&left.join("кот.jpg").display().to_string());
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!((h.path(0), h.selected(0)), (left.as_path(), Some("кот.jpg")));
    h.key(Key::L, Modifiers::CTRL);
    h.write(&left.join("нет такой").display().to_string());
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.shows("Папка не найдена"));
    h.key(Key::ArrowLeft, Modifiers::ALT);
    assert_eq!(h.names(0).len(), 5);
}

#[test]
fn panes_and_tabs_are_independent() {
    let (_folder, left, right) = sample("tabs");
    let mut h = Harness::new(&left, &right);
    h.key(Key::Tab, Modifiers::NONE);
    assert_eq!(h.app.active, 1);
    h.key(Key::Backspace, Modifiers::NONE);
    assert_eq!((h.path(0), h.path(1)), (left.as_path(), right.parent().unwrap()));
    assert_eq!(h.selected(1), Some("справа"));

    h.click("кот.jpg");
    assert_eq!((h.app.active, h.selected(0)), (0, Some("кот.jpg")));
    h.key(Key::T, Modifiers::CTRL);
    h.double_click("Альбом");
    let tabs = |h: &Harness| -> Vec<String> { h.app.panes[0].tabs.iter().map(|t| t.title()).collect() };
    assert_eq!((tabs(&h), h.app.panes[0].current), (vec!["слева".into(), "Альбом".into()], 1));
    h.key(Key::Tab, Modifiers::CTRL);
    assert_eq!((h.app.panes[0].current, h.selected(0)), (0, Some("кот.jpg")));
    h.key(Key::Tab, Modifiers::CTRL | Modifiers::SHIFT);
    h.key(Key::W, Modifiers::CTRL);
    h.key(Key::W, Modifiers::CTRL);
    assert_eq!(tabs(&h), ["слева"]);

    h.click_at(TWO_PANES, PointerButton::Primary, 1);
    assert!(!h.app.two && !h.shows("справа"));
}

#[test]
fn menu_opens_folder_elsewhere_and_copies_path() {
    let (_folder, left, right) = sample("menu");
    let mut h = Harness::new(&left, &right);
    h.click_at(h.position("Альбом"), PointerButton::Secondary, 1);
    h.click("Открыть в другой панели");
    assert_eq!((h.path(0), h.path(1)), (left.as_path(), left.join("Альбом").as_path()));
    h.click_at(h.position("кот.jpg"), PointerButton::Secondary, 1);
    h.click("Скопировать путь");
    assert_eq!(h.copied, [left.join("кот.jpg").display().to_string()]);
    h.click_at(h.position("Музыка сборник"), PointerButton::Middle, 1);
    assert_eq!(h.app.panes[0].tabs.len(), 2);
}

#[test]
fn sorts_by_header_and_notices_changes() {
    let (folder, left, right) = sample("changes");
    let mut h = Harness::new(&left, &right);
    h.click("Размер");
    assert_eq!(h.names(0)[2..], ["кот.jpg", "отчёт 10.txt", "Отчёт 2.txt"]);
    h.click("Размер");
    assert_eq!(h.names(0)[2..], ["Отчёт 2.txt", "отчёт 10.txt", "кот.jpg"]);
    h.click("Имя");
    h.click("кот.jpg");
    folder.file("слева/абрикос.txt", 1);
    h.wait("новый файл", |h| h.shows("абрикос.txt"));
    // Список сдвинулся, а выделен тот же файл.
    assert_eq!(h.selected(0), Some("кот.jpg"));
    std::fs::remove_file(left.join("кот.jpg")).unwrap();
    h.wait("удаление", |h| !h.names(0).contains(&"кот.jpg"));
    // Размер изменился, а папка нет: видно после возвращения в окно.
    folder.file("слева/абрикос.txt", 5000);
    h.focused = false;
    h.settle();
    h.focused = true;
    h.wait("новый размер", |h| h.shows("4,9 КБ"));
}

#[test]
fn long_list_scrolls_to_selection() {
    let (folder, left, right) = sample("long");
    for i in 0..3000 {
        folder.file(&format!("справа/{i}.dat"), 0);
    }
    let mut h = Harness::new(&left, &right);
    h.wait("папка", |h| h.names(1).len() == 3000 && h.shows("0.dat"));
    assert!(h.texts.len() < 200, "рисуются только видимые строки");
    h.click("0.dat");
    h.key(Key::End, Modifiers::NONE);
    assert!(h.shows("2999.dat") && !h.shows("0.dat"));
    h.key(Key::PageUp, Modifiers::NONE);
    let selected = h.selected(1).unwrap().to_owned();
    assert!(h.shows(&selected) && selected != "2999.dat");
    h.key(Key::Home, Modifiers::NONE);
    assert!(h.shows("0.dat"));
}

#[test]
fn tabs_survive_restart() {
    let (_folder, left, right) = sample("restart");
    let mut h = Harness::new(&left, &right);
    h.key(Key::T, Modifiers::CTRL);
    h.double_click("Альбом");
    let saved = h.app.prefs([1000.0, 700.0]);
    let mut app = App::new(&h.ctx, &saved);
    assert_eq!(app.prefs([1000.0, 700.0]), saved);
    h.ctx.run_ui(RawInput::default(), |ui| app.show(ui)).textures_delta.clear();
    assert_eq!(app.panes[0].tab().path, left.join("Альбом"));
}

#[test]
fn selects_several() {
    let (_folder, left, right) = sample("several");
    let mut h = Harness::new(&left, &right);
    let primary = PointerButton::Primary;
    h.click("Альбом");
    h.click_with(h.position("кот.jpg"), primary, 1, Modifiers::CTRL);
    assert_eq!(h.chosen(0), ["Альбом", "кот.jpg"]);
    assert!(h.shows("Выделено: 2 объекта, 195 КБ"), "{:?}", h.texts);
    h.click_with(h.position("Альбом"), primary, 1, Modifiers::CTRL);
    assert_eq!(h.chosen(0), ["кот.jpg"]);
    h.click("кот.jpg");
    h.key(Key::ArrowDown, Modifiers::SHIFT);
    h.key(Key::ArrowDown, Modifiers::SHIFT);
    assert_eq!(h.chosen(0), ["кот.jpg", "Отчёт 2.txt", "отчёт 10.txt"]);
    h.key(Key::ArrowUp, Modifiers::SHIFT);
    assert_eq!(h.chosen(0), ["кот.jpg", "Отчёт 2.txt"]);
    // Скрытое поиском не остаётся выделенным: иначе удалилось бы невидимое.
    h.write("отчёт");
    assert_eq!(h.chosen(0), ["Отчёт 2.txt"]);
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::A, Modifiers::CTRL);
    assert_eq!(h.chosen(0).len(), 5);
    h.click_at(Pos2::new(400.0, 500.0), primary, 1);
    assert!(h.chosen(0).is_empty());
}

#[test]
fn moves_to_other_pane_and_back() {
    let (_folder, left, right) = sample("to-other");
    let mut h = Harness::new(&left, &right);
    h.click("Альбом");
    h.click_with(h.position("кот.jpg"), PointerButton::Primary, 1, Modifiers::CTRL);
    h.click("Переместить вправо");
    assert_eq!(h.names(1), ["Альбом", "кот.jpg"]);
    assert_eq!(h.names(0), ["Музыка сборник", "Отчёт 2.txt", "отчёт 10.txt"]);
    assert!(h.shows("Перемещено: 2 объекта"), "{:?}", h.texts);
    assert!(right.join("Альбом").join("Лето").is_dir());
    h.click("Отменить");
    assert_eq!((h.names(0).len(), h.names(1).len()), (5, 0));
    assert!(left.join("Альбом").join("Лето").is_dir());
    h.key(Key::Z, Modifiers::CTRL);
    assert!(h.shows("Отменять нечего"));
}

#[test]
fn clipboard_copies_and_moves() {
    let (_folder, left, right) = sample("clipboard");
    let mut h = Harness::new(&left, &right);
    h.click("кот.jpg");
    h.event(Event::Copy);
    h.key(Key::Tab, Modifiers::NONE);
    h.event(Event::Paste(String::new()));
    assert_eq!((h.names(1), h.chosen(1)), (vec!["кот.jpg"], vec!["кот.jpg"]));
    assert!(left.join("кот.jpg").exists() && h.app.clipboard.is_some());
    h.key(Key::Z, Modifiers::CTRL);
    assert!(h.names(1).is_empty() && left.join("кот.jpg").exists());

    h.click("отчёт 10.txt");
    h.event(Event::Cut);
    assert!(left.join("отчёт 10.txt").exists(), "вырезанное лежит на месте до вставки");
    h.event(Event::Paste(String::new()));
    assert!(h.shows("Файлы уже лежат в этой папке") && left.join("отчёт 10.txt").exists());
    h.key(Key::Tab, Modifiers::NONE);
    h.event(Event::Paste(String::new()));
    assert!(!left.join("отчёт 10.txt").exists() && right.join("отчёт 10.txt").exists());
    assert!(h.app.clipboard.is_none(), "вырезанное вставляется один раз");
    let steps = std::mem::take(&mut h.app.binned);
    crate::ops::tests::clean_bin(&crate::ops::Outcome { steps, ..Default::default() });
}

#[test]
fn renames_in_place() {
    let (_folder, left, right) = sample("rename-ui");
    let mut h = Harness::new(&left, &right);
    h.click("кот.jpg");
    h.key(Key::F2, Modifiers::NONE);
    // Выделено имя без расширения: набранное заменяет только его.
    h.write("пёс");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(left.join("пёс.jpg").exists() && !left.join("кот.jpg").exists(), "{:?}", h.names(0));
    assert_eq!(h.selected(0), Some("пёс.jpg"));
    h.key(Key::Z, Modifiers::CTRL);
    assert_eq!(h.selected(0), Some("кот.jpg"));

    h.key(Key::F2, Modifiers::NONE);
    h.write("передумал");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(left.join("кот.jpg").exists() && h.shows("кот.jpg"));
    h.key(Key::F2, Modifiers::NONE);
    h.write("что?");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.shows("В имени нельзя использовать \\ / : * ? \" < > |"), "{:?}", h.texts);
    // Занятое имя: чужой файл цел.
    h.click("Отчёт 2.txt");
    h.key(Key::F2, Modifiers::NONE);
    h.write("отчёт 10");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.shows("Не получилось: Имя «отчёт 10.txt» здесь уже занято"), "{:?}", h.texts);
    assert_eq!(std::fs::metadata(left.join("отчёт 10.txt")).unwrap().len(), 3000);
    // Щелчок мимо сохраняет имя, а выделенной остаётся новая строка.
    h.key(Key::F2, Modifiers::NONE);
    h.write("итог");
    h.click("Альбом");
    assert!(left.join("итог.txt").exists());
    assert_eq!(h.selected(0), Some("Альбом"));
}

#[test]
fn deletes_to_bin_and_restores() {
    let (_folder, left, right) = sample("bin-ui");
    let mut h = Harness::new(&left, &right);
    h.click("кот.jpg");
    h.key(Key::Delete, Modifiers::NONE);
    assert!(!left.join("кот.jpg").exists() && h.shows("В корзине: кот.jpg"), "{:?}", h.texts);
    assert_eq!(h.selected(0), Some("Отчёт 2.txt"));
    // Shift+Delete приходит как «Вырезать» и тоже ведёт только в корзину.
    h.quiet(vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::Cut]);
    h.quiet(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    h.settle();
    assert!(!left.join("Отчёт 2.txt").exists());
    h.key(Key::Z, Modifiers::CTRL);
    h.key(Key::Z, Modifiers::CTRL);
    assert_eq!(h.names(0).len(), 5);
    assert_eq!(std::fs::metadata(left.join("кот.jpg")).unwrap().len(), 200_000);
    // Пока набирают поиск, Delete правит текст, а не файлы.
    h.write("кот");
    h.key(Key::Delete, Modifiers::NONE);
    assert!(left.join("кот.jpg").exists());
    h.key(Key::Escape, Modifiers::NONE);
    // У привычных папок и дисков слева меню без удаления.
    h.click_at(h.position("Документы"), PointerButton::Secondary, 1);
    assert!(h.shows("Открыть в новой вкладке") && h.texts.iter().filter(|(t, _)| t == "В корзину").count() == 1);
}

#[test]
fn own_title_bar_controls_the_window() {
    let (_folder, left, right) = sample("title-bar");
    let mut h = Harness::new(&left, &right);
    let left_button = PointerButton::Primary;
    let nth = |n: f32| Pos2::new(SIZE.x - WINDOW_BUTTON * (n + 0.5), 24.0);
    // Самый угол тоже нажимается: туда удобно попадать не глядя.
    for pos in [nth(0.0), Pos2::new(SIZE.x - 1.0, 1.0)] {
        h.click_at(pos, left_button, 1);
        assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Close]);
    }
    h.click_at(nth(2.0), left_button, 1);
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Minimized(true)]);
    h.click_at(nth(1.0), left_button, 1);
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Maximized(true)]);
    h.maximized = true;
    h.click_at(nth(1.0), left_button, 1);
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Maximized(false)]);
    h.maximized = false;
    // Быстрый щелчок целиком попадает в один кадр.
    let button = |pos, pressed| Event::PointerButton { pos, button: left_button, pressed, modifiers: Modifiers::NONE };
    let quick = |pos| vec![Event::PointerMoved(pos), button(pos, true), button(pos, false)];
    h.quiet(quick(nth(1.0)));
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Maximized(true)]);
    let mut gone = quick(nth(1.0));
    gone.push(Event::PointerGone);
    h.quiet(gone);
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Maximized(true)]);

    let title = h.position("Проводник");
    h.click_at(title, left_button, 1);
    assert!(h.asked.is_empty());
    h.click_at(title, left_button, 2);
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::Maximized(true)]);
    h.time += 1.0;
    h.quiet(vec![Event::PointerMoved(title), button(title, true)]);
    for step in 1..5 {
        h.quiet(vec![Event::PointerMoved(title + Vec2::new(10.0 * step as f32, 5.0))]);
    }
    h.quiet(vec![button(title, false)]);
    assert_eq!(std::mem::take(&mut h.asked), [ViewportCommand::StartDrag]);
}

#[test]
fn path_is_clickable() {
    let (_folder, left, right) = sample("crumbs");
    let deep = left.join("Альбом").join("Лето");
    let mut h = Harness::new(&deep, &right);
    // Часть пути рисуется первой, раньше вкладок.
    assert!(h.position("слева").y < 48.0);
    h.click("слева");
    assert_eq!(h.path(0), left);
    // Последняя часть открывает ввод, и весь путь выделен: печать заменяет его.
    h.click("слева");
    assert!(h.shows(&left.display().to_string()), "{:?}", h.texts);
    h.write(&deep.display().to_string());
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.path(0), deep);
    assert!(h.position("Лето").y < 48.0 && h.position("Альбом").y < 48.0);
}

#[test]
fn space_shows_the_file() {
    let (folder, left, right) = sample("preview");
    std::fs::write(left.join("фото.bmp"), crate::preview::tests::bmp(40, 20)).unwrap();
    std::fs::write(left.join("яблоко.txt"), "первая строка\nвторая").unwrap();
    let mut h = Harness::new(&left, &right);
    let space = |h: &mut Harness| {
        h.quiet(vec![Event::Text(" ".into())]);
        h.key(Key::Space, Modifiers::NONE);
    };
    // Ничего не выделено: показывать нечего.
    space(&mut h);
    assert!(h.app.preview.is_none());
    h.click("фото.bmp");
    space(&mut h);
    assert!(h.texts.iter().any(|(t, _)| t.ends_with("40×20")), "{:?}", h.texts);
    // Стрелки листают, и просмотр следует за выделением.
    h.key(Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("яблоко.txt"));
    assert!(h.shows("первая строка") && h.shows("вторая"), "{:?}", h.texts);
    std::fs::write(left.join("яблоко.txt"), "стало иначе").unwrap();
    // Правили в другой программе и вернулись в окно.
    h.focused = false;
    h.quiet(vec![]);
    h.focused = true;
    h.wait("новый текст", |h| h.shows("стало иначе"));
    // Буквы не попадают в поиск под просмотром, а щелчок не выделяет строку под ним.
    h.write("кот");
    assert_eq!(h.app.panes[0].tab().filter, "");
    h.click_at(Pos2::new(600.0, 400.0), PointerButton::Primary, 1);
    assert!(h.app.preview.is_some() && h.selected(0) == Some("яблоко.txt") && h.app.active == 0);
    space(&mut h);
    assert!(h.app.preview.is_none() && !h.shows("стало иначе"));

    // Повреждённая картинка и папка тоже не мешают листать.
    h.click("кот.jpg");
    space(&mut h);
    assert!(h.shows("Картинка повреждена, или Windows не умеет открывать такие"), "{:?}", h.texts);
    h.click_at(Pos2::new(10.0, 700.0), PointerButton::Primary, 1);
    assert!(h.app.preview.is_none(), "щелчок мимо закрывает");
    h.click("Альбом");
    space(&mut h);
    assert!(h.shows("Папка"));
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.app.preview.is_none() && h.path(0) == left.join("Альбом"));
    drop(folder);
}

#[test]
fn space_plays_music_and_video() {
    let (_folder, left, right) = sample("media");
    std::fs::write(left.join("а.wav"), crate::player::tests::wav(60)).unwrap();
    std::fs::write(left.join("б.avi"), crate::player::tests::avi(64, 32, 100)).unwrap();
    std::fs::write(left.join("в.mp3"), "не музыка").unwrap();
    std::fs::write(left.join("г.ts"), "let a = 1;").unwrap();
    let frame = ([0, 0, 4, 2], 0, 1, 2);
    std::fs::write(left.join("д.gif"), crate::gif::tests::sample(&[frame, ([0, 0, 1, 1], 1, 1, 2)])).unwrap();
    let mut h = Harness::new(&left, &right);
    let state = |h: &Harness| h.app.preview.as_ref().unwrap().media().unwrap();
    h.click("а.wav");
    h.key(Key::Space, Modifiers::NONE);
    assert!(state(&h).playing && !state(&h).video, "{:?}", state(&h));
    assert!(h.shows("1:00") && h.texts.iter().any(|(t, _)| t.ends_with(" · 1:00")), "{:?}", h.texts);
    h.key(Key::P, Modifiers::NONE);
    h.wait("пауза", |h| !state(h).playing);
    let before = state(&h).time;
    h.key(Key::ArrowRight, Modifiers::SHIFT);
    assert!((state(&h).time - before - 5.0).abs() < 0.3, "{before} {:?}", state(&h));
    assert_eq!(h.selected(0), Some("а.wav"), "Shift со стрелкой не листает");
    // Щелчок по середине полосы.
    h.wait("время на экране", |h| h.shows("0:05"));
    let (from, to) = (h.position("0:05"), h.position("1:00"));
    h.click_at(from.lerp(to, 0.5), PointerButton::Primary, 1);
    assert!((state(&h).time - 30.0).abs() < 3.0, "{:?}", state(&h));
    // Громкость запоминается, но не звук, выключенный на время.
    h.key(Key::ArrowUp, Modifiers::SHIFT);
    h.key(Key::M, Modifiers::NONE);
    assert!((h.app.prefs([800.0, 600.0]).volume - 0.55).abs() < 0.001);

    h.key(Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("б.avi"));
    h.wait("видео", |h| state(h).video && state(h).playing);
    assert!(h.texts.iter().any(|(t, _)| t.ends_with(" · 64×32 · 0:10")), "{:?}", h.texts);
    // Щелчок по кадру ставит паузу, но просмотр не закрывает.
    h.click_at(Pos2::new(SIZE.x / 2.0, SIZE.y / 2.0), PointerButton::Primary, 1);
    h.wait("пауза по щелчку", |h| !state(h).playing);

    h.key(Key::ArrowRight, Modifiers::NONE);
    assert!(h.texts.iter().any(|(t, _)| t.starts_with("Не получается воспроизвести")), "{:?}", h.texts);
    h.key(Key::ArrowRight, Modifiers::NONE);
    assert!(h.shows("let a = 1;"), "программа с именем .ts — не видео: {:?}", h.texts);
    h.key(Key::ArrowRight, Modifiers::NONE);
    assert!(h.texts.iter().any(|(t, _)| t.ends_with(" · 4×2")), "{:?}", h.texts);
    h.quiet(vec![]);
    // Играющий файл можно удалить прямо из просмотра.
    (0..4).for_each(|_| h.key(Key::ArrowLeft, Modifiers::NONE));
    assert_eq!(h.selected(0), Some("а.wav"));
    h.wait("играет", |h| state(h).playing);
    h.key(Key::Delete, Modifiers::NONE);
    assert!(!left.join("а.wav").exists());
}

#[test]
fn shows_folder_sizes() {
    let (folder, left, right) = sample("folder-sizes");
    folder.file("слева/Альбом/Лето/море.jpg", 500 << 10);
    folder.file("слева/Музыка сборник/песня.mp3", 3 << 20);
    let mut h = Harness::new(&left, &right);
    assert!(h.shows("500 КБ") && h.shows("3,0 МБ"), "{:?}", h.texts);
    assert!(h.shows("2 папки, 3 файла, 3,7 МБ"), "{:?}", h.texts);
    h.click("Размер");
    assert_eq!(h.names(0)[..3], ["Музыка сборник", "Альбом", "кот.jpg"]);
    h.click("Размер");
    assert_eq!(h.names(0)[..2], ["Альбом", "Музыка сборник"]);
    h.click("Альбом");
    assert!(h.shows("Альбом, 500 КБ"));

    // Удаление глубоко внутри меняет размер папки выше, и отмена тоже.
    h.double_click("Альбом");
    h.double_click("Лето");
    h.click("море.jpg");
    h.key(Key::Delete, Modifiers::NONE);
    h.key(Key::Backspace, Modifiers::NONE);
    h.key(Key::Backspace, Modifiers::NONE);
    assert!(h.shows("Альбом, 0 Б"), "{:?}", h.texts);
    h.key(Key::Z, Modifiers::CTRL);
    assert!(h.shows("500 КБ"), "{:?}", h.texts);
    // Чужое изменение внутри папки пересчитывается по F5.
    folder.file("слева/Альбом/ещё.bin", 1 << 20);
    h.key(Key::F5, Modifiers::NONE);
    assert!(h.shows("1,5 МБ"), "{:?}", h.texts);
}

/// Картинки для описания: `cargo test -- --ignored tests::picture`. В FILER_SHOT папка,
/// где лежат «Отпуск» с файлом «Закат.jpg» и «Проекты».
#[test]
#[ignore = "рисует картинки, а не проверяет"]
fn picture() {
    let out = std::path::absolute(std::env::var("FILER_SHOT").unwrap()).unwrap();
    let (left, right) = (out.join("Отпуск"), out.join("Проекты"));
    let drive = |letter: &str, free: u64, total: u64| crate::places::Drive {
        root: format!("{letter}:\\").into(),
        title: format!("Диск {letter}"),
        space: Some((free << 30, total << 30)),
    };
    let drives = [drive("C", 212, 476), drive("P", 640, 931)];
    let (dark, light) = (egui::Theme::Dark, egui::Theme::Light);
    for (theme, name, open) in [(dark, "dark", false), (light, "light", false), (dark, "preview", true), (dark, "search", false)] {
        let mut h = Harness::fresh(&left, &right);
        crate::use_windows_font(&h.ctx);
        h.ctx.set_theme(theme);
        let mut canvas = crate::raster::Canvas::default();
        canvas.resize(SIZE.x as usize, SIZE.y as usize);
        let mut events = vec![];
        for i in 0..100 {
            if name == "search" {
                match i {
                    50 => {
                        let (key, modifiers) = (Key::F, Modifiers::CTRL | Modifiers::SHIFT);
                        events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
                    }
                    55 => events.push(Event::Text("горы".into())),
                    _ => {}
                }
            } else if i == 50 {
                let pos = h.position("Закат.jpg");
                events.push(Event::PointerMoved(pos));
                for pressed in [true, false] {
                    let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
                    events.push(Event::PointerButton { pos, button, pressed, modifiers });
                }
            }
            if i == 52 && open {
                let (key, modifiers) = (Key::Space, Modifiers::NONE);
                events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
            }
            h.app.pretend_drives(drives.to_vec());
            let mut output = h.frame(std::mem::take(&mut events));
            canvas.update_textures(&output.textures_delta);
            let shapes = h.ctx.tessellate(output.shapes, output.pixels_per_point);
            canvas.paint(shapes, output.pixels_per_point);
            canvas.free_textures(&output.textures_delta);
            output.textures_delta.clear();
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut ppm = format!("P6 {} {} 255\n", SIZE.x, SIZE.y).into_bytes();
        ppm.extend(canvas.pixels().iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
        std::fs::write(out.join(format!("{name}.ppm")), ppm).unwrap();
    }
}

/// cargo test --release -- --ignored --nocapture frame_speed
#[test]
#[ignore = "измерение, а не проверка"]
fn frame_speed() {
    let windir = PathBuf::from(std::env::var("WINDIR").unwrap());
    let big = windir.join("WinSxS");
    let start = std::time::Instant::now();
    let mut h = Harness::fresh(&windir.join("System32"), &big);
    crate::use_windows_font(&h.ctx);
    let mut canvas = crate::raster::Canvas::default();
    canvas.resize(SIZE.x as usize, SIZE.y as usize);
    let mut draw = |h: &mut Harness, events| {
        let start = std::time::Instant::now();
        let mut output = h.frame(events);
        canvas.update_textures(&output.textures_delta);
        let shapes = h.ctx.tessellate(output.shapes, output.pixels_per_point);
        canvas.paint(shapes, output.pixels_per_point);
        canvas.free_textures(&output.textures_delta);
        output.textures_delta.clear();
        start.elapsed()
    };
    draw(&mut h, vec![]);
    println!("запуск до готового первого кадра: {:?}", start.elapsed());
    std::thread::sleep(Duration::from_secs(2));
    for _ in 0..20 {
        draw(&mut h, vec![]);
    }
    let pos = Pos2::new(900.0, 400.0);
    let mut times: Vec<_> = (0..200)
        .map(|_| {
            let wheel = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0.0, -3.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            };
            draw(&mut h, vec![Event::PointerMoved(pos), wheel])
        })
        .collect();
    times.sort();
    println!("{} строк, прокрутка: обычно {:?}, худший {:?}", h.names(1).len(), times[100], times[199]);
    h.app.active = 1;
    let time = draw(&mut h, vec![Event::Text("microsoft".into())]);
    println!("поиск вместе с кадром: {time:?}, нашлось {}", h.names(1).len());
}

/// Найденное на всём диске: диском в тесте служит временная папка.
fn whole_disk(name: &str) -> (Folder, PathBuf, Harness) {
    let (folder, left, right) = sample(name);
    folder.file("слева/Альбом/Лето/кот на море.jpg", 70);
    folder.file("справа/Котёл.txt", 7);
    let mut h = Harness::new(&left, &right);
    h.app.disk = Some(folder.0.clone());
    (folder, left, h)
}

#[test]
fn searches_the_whole_disk() {
    let (_folder, left, mut h) = whole_disk("whole");
    h.key(Key::F, Modifiers::CTRL | Modifiers::SHIFT);
    assert!(h.shows("Наберите имя файла или его часть"), "{:?}", h.texts);
    h.write("кот");
    assert_eq!(h.names(0), ["кот на море.jpg", "кот.jpg", "Котёл.txt"]);
    assert!(h.shows("Поиск: кот") && h.shows("Найдено: 3. Без скрытых файлов"), "{:?}", h.texts);
    assert_eq!(h.path(0), left, "папка вкладки остаётся прежней");
    // Уточнение и возврат к прежнему тексту.
    h.write(" на");
    assert_eq!(h.names(0), ["кот на море.jpg"]);
    h.write(" суше");
    assert!(h.names(0).is_empty());

    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!((h.names(0).len(), h.path(0)), (5, left.as_path()));

    // Найденная папка открывается, а «Назад» возвращает к найденному.
    h.key(Key::F, Modifiers::CTRL | Modifiers::SHIFT);
    h.write("лето");
    h.double_click("Лето");
    assert_eq!((h.path(0), h.names(0)), (left.join("Альбом/Лето").as_path(), vec!["кот на море.jpg"]));
    h.key(Key::ArrowLeft, Modifiers::ALT);
    assert_eq!((h.names(0), h.selected(0)), (vec!["Лето"], Some("Лето")));
    h.key(Key::ArrowLeft, Modifiers::ALT);
    assert_eq!((h.names(0).len(), h.path(0)), (5, left.as_path()));
    h.key(Key::ArrowRight, Modifiers::ALT);
    assert_eq!(h.names(0), ["Лето"]);
}

#[test]
fn offers_the_whole_disk_when_folder_has_nothing() {
    let (_folder, left, mut h) = whole_disk("offer");
    h.write("котёл");
    assert!(h.shows("Ничего не найдено"));
    let offer = h.texts.iter().find(|(t, _)| t.starts_with("Искать на всём диске")).unwrap().1;
    h.click_at(offer, PointerButton::Primary, 1);
    assert_eq!(h.names(0), ["Котёл.txt"]);
    // Набор продолжается без лишнего щелчка.
    h.write(".txt");
    assert_eq!(h.names(0), ["Котёл.txt"]);
    // Тот же текст снова ищется в папке, потом опять на диске.
    h.click("Папка");
    assert!(h.names(0).is_empty() && h.path(0) == left);
    let disk = h.texts.iter().find(|(t, _)| t == "Весь диск" || t.starts_with("Диск ") && t.len() < 12);
    let at = disk.unwrap_or_else(|| panic!("{:?}", h.texts)).1;
    assert!(at.y < 48.0, "кнопка в строке поиска, а не диск слева");
    h.click_at(at, PointerButton::Primary, 1);
    assert_eq!(h.names(0), ["Котёл.txt"]);
}

#[test]
fn works_with_found_files() {
    let (folder, left, mut h) = whole_disk("found");
    h.key(Key::F, Modifiers::CTRL | Modifiers::SHIFT);
    h.write("кот");
    let sea = left.join("Альбом/Лето").join("кот на море.jpg");
    h.double_click("кот на море.jpg");
    assert_eq!(h.app.opened, [sea.clone()]);

    // Переименование: в поле только имя, файл остаётся в своей папке.
    h.key(Key::F2, Modifiers::NONE);
    h.event(Event::Text("котик".into()));
    h.key(Key::Enter, Modifiers::NONE);
    let renamed = sea.with_file_name("котик.jpg");
    assert!(renamed.is_file() && !sea.exists(), "{:?}", h.texts);
    assert_eq!((h.names(0), h.selected(0)), (vec!["кот.jpg", "Котёл.txt", "котик.jpg"], Some("котик.jpg")));
    h.key(Key::Z, Modifiers::CTRL);
    assert!(sea.is_file() && !renamed.exists());
    assert!(h.names(0).contains(&"кот на море.jpg"), "{:?}", h.names(0));

    // В результаты поиска вставлять нельзя, а копировать из них можно.
    h.click("кот на море.jpg");
    h.event(Event::Copy);
    assert_eq!(h.app.clipboard, Some((vec![sea], false)));
    h.event(Event::Paste(String::new()));
    assert!(h.shows("Здесь результаты поиска. Чтобы вставить, откройте папку"), "{:?}", h.texts);
    h.click("Копировать вправо");
    assert!(folder.0.join("справа/кот на море.jpg").is_file());

    h.click_at(h.position("Котёл.txt"), PointerButton::Secondary, 1);
    h.click("Открыть папку с этим файлом");
    assert_eq!((h.path(0), h.selected(0)), (folder.0.join("справа").as_path(), Some("Котёл.txt")));
}

impl Harness {
    fn button(&mut self, pos: Pos2, pressed: bool, modifiers: Modifiers) {
        let button = PointerButton::Primary;
        self.quiet(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
    }

    /// Пустая часть строки: правее имени, но левее размера.
    fn blank(&self, text: &str) -> Pos2 {
        Pos2::new(440.0, self.position(text).y)
    }

    /// Ведёт мышь с зажатой левой кнопкой и отпускает её.
    fn pull(&mut self, from: Pos2, to: Pos2, modifiers: Modifiers) {
        self.time += 1.0;
        self.quiet(vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(from)]);
        self.button(from, true, modifiers);
        for step in 1..=5 {
            self.quiet(vec![Event::PointerMoved(from.lerp(to, step as f32 / 5.0))]);
        }
        self.button(to, false, modifiers);
        self.quiet(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        self.settle();
    }
}

#[test]
fn selects_with_a_band() {
    let (_folder, left, right) = sample("band");
    let mut h = Harness::new(&left, &right);
    let below = h.position("отчёт 10.txt") + Vec2::new(0.0, 120.0);
    // С пустого места вверх и прямо со строки вниз.
    h.pull(below, h.position("кот.jpg"), Modifiers::NONE);
    assert_eq!(h.chosen(0), ["кот.jpg", "Отчёт 2.txt", "отчёт 10.txt"]);
    assert!(h.shows("Выделено: 3 объекта, 198 КБ"), "{:?}", h.texts);
    h.key(Key::Escape, Modifiers::NONE);
    h.click_at(below, PointerButton::Primary, 1);
    h.pull(h.blank("Альбом"), h.position("кот.jpg"), Modifiers::NONE);
    assert_eq!(h.chosen(0), ["Альбом", "Музыка сборник", "кот.jpg"]);
    // С Ctrl рамка дополняет, а уже выделенное снимает.
    h.pull(below, h.position("кот.jpg"), Modifiers::CTRL);
    assert_eq!(h.chosen(0), ["Альбом", "Музыка сборник", "Отчёт 2.txt", "отчёт 10.txt"]);
    h.pull(h.blank("кот.jpg"), h.position("Отчёт 2.txt"), Modifiers::SHIFT);
    assert_eq!(h.chosen(0).len(), 5);
    // Рамка по пустому месту снимает выделение, обычный щелчок и двойной работают как раньше.
    h.pull(below, below + Vec2::new(60.0, 40.0), Modifiers::NONE);
    assert!(h.chosen(0).is_empty());
    h.click("кот.jpg");
    assert_eq!(h.chosen(0), ["кот.jpg"]);
    h.double_click("кот.jpg");
    assert_eq!((h.app.opened.len(), h.path(0)), (1, left.as_path()));
    // Клавиши после рамки относятся к файлам, даже если до неё набирали поиск.
    h.write("о");
    h.pull(below, h.position("кот.jpg"), Modifiers::NONE);
    h.event(Event::Copy);
    assert_eq!(h.app.clipboard.as_ref().unwrap().0.len(), 3);
}

#[test]
fn band_scrolls_a_long_list() {
    let folder = Folder::new("band-long");
    (0..200).for_each(|i| folder.file(&format!("файл {i}.txt"), 1));
    let empty = Folder::new("band-empty");
    let mut h = Harness::new(&folder.0, &empty.0);
    let from = h.blank("файл 3.txt");
    h.quiet(vec![Event::PointerMoved(from)]);
    h.button(from, true, Modifiers::NONE);
    let under = Pos2::new(from.x, SIZE.y + 60.0);
    h.quiet(vec![Event::PointerMoved(under)]);
    h.wait("конец списка", |h| h.shows("файл 199.txt"));
    assert_eq!(h.chosen(0).len(), 197);
    // Обратно до самого начала: лишнее снова не выделено.
    h.quiet(vec![Event::PointerMoved(Pos2::new(from.x, 0.0))]);
    h.wait("начало списка", |h| h.shows("файл 0.txt"));
    h.button(Pos2::new(from.x, 0.0), false, Modifiers::NONE);
    h.settle();
    let first = ["файл 0.txt", "файл 1.txt", "файл 2.txt", "файл 3.txt"];
    assert_eq!(h.chosen(0), first);
    // Кнопка отпущена: движение мыши больше ничего не выделяет.
    h.quiet(vec![Event::PointerMoved(from + Vec2::new(0.0, 200.0))]);
    assert_eq!(h.chosen(0), first);
}

/// Держит файлы над этим местом, потом отпускает.
fn hold(h: &mut Harness, over: crate::drag::Over) {
    for dropped in [false, true] {
        crate::drag::pretend(Some(crate::drag::Over { dropped, ..over.clone() }));
        h.quiet(vec![]);
        if !dropped {
            h.quiet(vec![]);
        }
    }
    h.settle();
    crate::drag::pretend(None);
}

#[test]
fn pulls_files_by_name() {
    let (_folder, left, right) = sample("pull");
    let mut h = Harness::new(&left, &right);
    let away = h.position("Папка пуста");
    // За имя невыделенного файла тянется он один.
    h.pull(h.position("кот.jpg"), away, Modifiers::NONE);
    assert_eq!(crate::drag::take_out(), [left.join("кот.jpg")]);
    assert_eq!(h.chosen(0), ["кот.jpg"]);
    // За любое место выделенной строки тянется всё выделенное.
    h.click_with(h.position("Альбом"), PointerButton::Primary, 1, Modifiers::CTRL);
    h.pull(h.blank("кот.jpg"), away, Modifiers::NONE);
    assert_eq!(crate::drag::take_out(), [left.join("Альбом"), left.join("кот.jpg")]);
    // С пустой части строки начинается рамка, а не перетаскивание.
    h.pull(h.blank("Отчёт 2.txt"), h.blank("отчёт 10.txt"), Modifiers::NONE);
    assert!(crate::drag::take_out().is_empty());
    assert_eq!(h.chosen(0), ["Отчёт 2.txt", "отчёт 10.txt"]);
    // Простой щелчок ничего не тянет.
    h.click("кот.jpg");
    assert!(crate::drag::take_out().is_empty());
}

#[test]
fn drops_files_where_they_are_held() {
    use crate::drag::{Over, pretend, tests::held};
    let (folder, left, right) = sample("drop");
    let mut h = Harness::new(&left, &right);
    let empty = h.position("Папка пуста");
    let cat = [left.join("кот.jpg")];

    pretend(Some(held(&cat, empty)));
    h.quiet(vec![]);
    assert!(h.shows("Переместить в «справа»") && h.shows("кот.jpg"), "{:?}", h.texts);
    pretend(Some(Over { ctrl: true, ..held(&cat, empty) }));
    h.quiet(vec![]);
    assert!(h.shows("Копировать в «справа»"), "{:?}", h.texts);
    assert!(left.join("кот.jpg").exists() && !right.join("кот.jpg").exists(), "пока держат, ничего не меняется");

    hold(&mut h, held(&cat, empty));
    assert!(right.join("кот.jpg").exists() && !left.join("кот.jpg").exists(), "{:?}", h.texts);
    assert_eq!((h.app.active, h.chosen(1)), (1, vec!["кот.jpg"]));
    h.key(Key::Z, Modifiers::CTRL);
    assert!(left.join("кот.jpg").exists() && !right.join("кот.jpg").exists());

    // На папку в списке: файлы попадают в неё, а не в открытую.
    let album = h.position("Альбом");
    hold(&mut h, Over { ctrl: true, ..held(&cat, album) });
    assert!(left.join("Альбом/кот.jpg").exists() && left.join("кот.jpg").exists());
    // Туда же, где лежат, и папку в саму себя — нельзя.
    for (path, at) in [(cat[0].clone(), h.position("отчёт 10.txt")), (left.join("Альбом"), album)] {
        let over = held(&[path], at);
        pretend(Some(over.clone()));
        h.quiet(vec![]);
        assert!(!h.texts.iter().any(|(t, _)| t.starts_with("Переместить в «")), "{:?}", h.texts);
        hold(&mut h, over);
    }
    assert!(left.join("Альбом/Лето").exists() && left.join("кот.jpg").exists());

    // В найденное бросить нельзя, но на найденную папку можно.
    h.app.disk = Some(folder.0.clone());
    h.app.active = 0;
    h.key(Key::F, Modifiers::CTRL | Modifiers::SHIFT);
    h.write("лето");
    let summer = h.position("Лето");
    hold(&mut h, held(&cat, summer + Vec2::new(0.0, 200.0)));
    assert!(left.join("кот.jpg").exists());
    hold(&mut h, held(&cat, summer));
    assert!(left.join("Альбом/Лето/кот.jpg").exists() && !left.join("кот.jpg").exists());
}
