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
            let asking = self.app.tool.as_ref().is_some_and(|tool| tool.is_working());
            if !working && !opening && !asking && !self.app.panes.iter().any(busy) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // Окошко встаёт посередине, только когда узнает свой новый размер.
        for _ in 0..if self.app.tool.is_some() { 4 } else { 1 } {
            self.quiet(vec![]);
        }
    }

    fn close_preview(&mut self) {
        self.app.preview = None;
        crate::preview::finish();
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

/// Надписи, в которых остались русские буквы.
fn russian(h: &Harness) -> Vec<&str> {
    let is_russian = |text: &&str| text.chars().any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'));
    h.texts.iter().map(|(text, _)| text.as_str()).filter(is_russian).filter(|text| *text != "Русский").collect()
}

#[test]
fn speaks_english() {
    let folder = Folder::new("english");
    let (left, right) = (folder.0.join("left"), folder.0.join("right"));
    std::fs::create_dir_all(left.join("Album")).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    folder.file("left/cat.txt", 1536);
    folder.file("left/dog.png", 0);
    let mut h = Harness::new(&left, &right);
    assert!(!russian(&h).is_empty());
    h.click("English");
    // Подписи дисков приходят из другого потока, а язык в тестах у каждого потока свой.
    h.app.pretend_drives(vec![]);
    h.settle();
    let check = |h: &Harness, what: &str| assert!(russian(h).is_empty(), "{what}: {:?}", russian(h));
    assert!(h.shows("1 folder, 2 files, 1.5 KB") && h.shows("The folder is empty"), "{:?}", h.texts);
    check(&h, "окно");

    h.click("cat.txt");
    h.key(Key::C, Modifiers::CTRL);
    check(&h, "буфер");
    for target in ["cat.txt", "Album"] {
        h.click_at(h.position(target), PointerButton::Secondary, 1);
        assert!(h.shows("Properties"), "{:?}", h.texts);
        check(&h, "меню");
        h.key(Key::Escape, Modifiers::NONE);
    }
    h.click("cat.txt");
    h.key(Key::Space, Modifiers::NONE);
    check(&h, "просмотр");
    h.key(Key::Escape, Modifiers::NONE);
    h.click("dog.png");
    h.key(Key::Space, Modifiers::NONE);
    assert!(h.shows("The file is empty"), "{:?}", h.texts);
    h.key(Key::Escape, Modifiers::NONE);
    shift_delete(&mut h);
    assert!(h.shows("Delete permanently?"), "{:?}", h.texts);
    check(&h, "вопрос");
    h.key(Key::Escape, Modifiers::NONE);
    h.write("zzz");
    assert!(h.shows("Nothing found"), "{:?}", h.texts);
    check(&h, "поиск");
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::Z, Modifiers::CTRL);
    assert!(h.shows("Nothing to undo"), "{:?}", h.texts);

    assert!(h.app.prefs([1000.0, 700.0]).english);
    h.click("Русский");
    assert!(h.shows("Папка пуста") && !h.app.prefs([1000.0, 700.0]).english);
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
fn favorites_are_kept_in_the_side_panel() {
    let (_folder, left, right) = sample("favorites");
    let mut h = Harness::new(&left, &right);
    let album = left.join("Альбом");
    assert!(!h.shows("Избранное"));
    h.click_at(h.position("Альбом"), PointerButton::Secondary, 1);
    h.click("Добавить в избранное");
    assert!(h.shows("Избранное"));
    assert_eq!(h.app.prefs([1180.0, 720.0]).favorites, std::slice::from_ref(&album));
    // Первая надпись — в полосе слева, вторая — в списке.
    h.click("Альбом");
    assert_eq!(h.path(0), album);
    // Открытую папку убирают через пустое место в ней.
    h.click_at(Pos2::new(400.0, 500.0), PointerButton::Secondary, 1);
    h.click("Убрать из избранного");
    assert!(!h.shows("Избранное") && h.app.prefs([1180.0, 720.0]).favorites.is_empty());
}

#[test]
fn opens_what_it_was_started_with() {
    let (_folder, left, right) = sample("asked");
    let mut h = Harness::fresh(&left, &right);
    let count = h.app.panes[0].tabs.len();
    // Файл: открыта его папка, и он выделен. Прежние вкладки на месте.
    h.app.open_asked(&left.join("кот.jpg").display().to_string());
    h.settle();
    assert_eq!((h.path(0), h.selected(0)), (left.as_path(), Some("кот.jpg")));
    assert_eq!(h.app.panes[0].tabs.len(), count);
    h.app.open_asked(&format!("\"{}\"", left.join("Альбом").display()));
    h.settle();
    assert_eq!(h.path(0), left.join("Альбом"));
    assert_eq!(h.app.panes[0].tabs.len(), count + 1);
    // Так приходит корень диска: черта перед кавычкой съедает кавычку.
    h.app.open_asked("C:\"");
    assert_eq!(h.path(0), Path::new("C:\\"));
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
fn renames_many_by_a_rule() {
    let (_folder, left, right) = sample("rename-many");
    let mut h = Harness::new(&left, &right);
    h.click("Отчёт 2.txt");
    h.click_with(h.position("отчёт 10.txt"), PointerButton::Primary, 1, Modifiers::CTRL);
    h.key(Key::F2, Modifiers::NONE);
    assert!(h.shows("Переименовать: 2 объекта") && h.shows("Имена пока прежние"), "{:?}", h.texts);
    // Поле уже с курсором: набранное добавляется к звёздочке.
    h.key(Key::A, Modifiers::COMMAND);
    h.write("Итог #");
    assert!(h.shows("Итог 1.txt") && h.shows("Итог 2.txt"), "{:?}", h.texts);
    // Клавиши списка в это время не работают.
    h.key(Key::Delete, Modifiers::NONE);
    assert!(left.join("Отчёт 2.txt").exists());
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.shows("Переименовано: 2 объекта"), "{:?}", h.texts);
    assert_eq!(std::fs::metadata(left.join("Итог 1.txt")).unwrap().len(), 10);
    assert_eq!(h.chosen(0), ["Итог 1.txt", "Итог 2.txt"]);
    h.key(Key::Z, Modifiers::CTRL);
    assert!(left.join("отчёт 10.txt").exists() && left.join("Отчёт 2.txt").exists(), "{:?}", h.names(0));

    // Занятое имя видно заранее, и кнопка не действует.
    h.click("Отчёт 2.txt");
    h.click_with(h.position("кот.jpg"), PointerButton::Primary, 1, Modifiers::CTRL);
    h.key(Key::F2, Modifiers::NONE);
    h.key(Key::A, Modifiers::COMMAND);
    h.write("отчёт 10");
    assert!(h.shows("Так назвать нельзя: 1") && h.shows("отчёт 10.txt — имя уже занято"), "{:?}", h.texts);
    h.key(Key::Enter, Modifiers::NONE);
    h.click("Отмена");
    assert!(left.join("кот.jpg").exists() && !h.shows("Новое имя"));
}

#[test]
fn sorts_by_type() {
    let (_folder, left, right) = sample("type");
    let mut h = Harness::new(&left, &right);
    // В двух панелях столбец не помещается, но порядок можно выбрать в меню.
    assert!(!h.shows("Тип"));
    h.click_at(Pos2::new(400.0, 500.0), PointerButton::Secondary, 1);
    h.click_at(h.position("Сортировать"), PointerButton::Primary, 1);
    h.click("По типу");
    assert_eq!(h.names(0), ["Альбом", "Музыка сборник", "кот.jpg", "Отчёт 2.txt", "отчёт 10.txt"]);
    h.click_at(TWO_PANES, PointerButton::Primary, 1);
    assert!(h.shows("Тип") && h.shows("JPG") && h.shows("TXT"));
    h.click("Тип");
    assert_eq!(h.names(0)[2..], ["отчёт 10.txt", "Отчёт 2.txt", "кот.jpg"]);
}

#[test]
fn deletes_to_bin_and_restores() {
    let (_folder, left, right) = sample("bin-ui");
    let mut h = Harness::new(&left, &right);
    h.click("кот.jpg");
    h.key(Key::Delete, Modifiers::NONE);
    assert!(!left.join("кот.jpg").exists() && h.shows("В корзине: кот.jpg"), "{:?}", h.texts);
    assert_eq!(h.selected(0), Some("Отчёт 2.txt"));
    h.key(Key::Delete, Modifiers::NONE);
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

/// Shift+Delete приходит как «Вырезать».
fn shift_delete(h: &mut Harness) {
    h.quiet(vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::Cut]);
    h.quiet(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    h.settle();
}

#[test]
fn erases_only_after_a_yes() {
    let (_folder, left, right) = sample("erase-ui");
    let mut h = Harness::new(&left, &right);
    h.click("кот.jpg");
    let (cat, album) = (left.join("кот.jpg"), left.join("Альбом"));
    // Отказ клавишей, кнопкой и клавишей Enter: сама она ничего не удаляет.
    for no in 0..3 {
        shift_delete(&mut h);
        assert!(h.shows("Удалить насовсем?") && h.shows("«кот.jpg»"), "{:?}", h.texts);
        match no {
            0 => h.key(Key::Escape, Modifiers::NONE),
            1 => h.click("Отмена"),
            _ => h.key(Key::Enter, Modifiers::NONE),
        }
        assert!(cat.exists() && !h.shows("Удалить насовсем?"));
    }
    // Пока вопрос открыт, список не слушает ни мышь, ни клавиши.
    shift_delete(&mut h);
    let below = h.position("Альбом");
    h.click_at(below, PointerButton::Primary, 2);
    h.write("отчёт");
    h.key(Key::Delete, Modifiers::NONE);
    h.key(Key::End, Modifiers::NONE);
    assert_eq!((h.path(0), h.chosen(0), h.names(0).len()), (left.as_path(), vec!["кот.jpg"], 5));
    h.key(Key::ArrowLeft, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    assert!(!cat.exists() && h.shows("Удалено насовсем: кот.jpg"), "{:?}", h.texts);
    assert_eq!(h.selected(0), Some("Отчёт 2.txt"));
    h.key(Key::Z, Modifiers::CTRL);
    assert!(h.shows("Отменять нечего") && !cat.exists(), "{:?}", h.texts);
    // Из меню и мышью.
    h.click_at(h.position("Альбом"), PointerButton::Secondary, 1);
    h.click("Удалить насовсем…");
    h.click("Удалить");
    assert!(!album.exists());
    assert_eq!(h.names(0), ["Музыка сборник", "Отчёт 2.txt", "отчёт 10.txt"]);
    // И поверх просмотра.
    h.click("Отчёт 2.txt");
    h.key(Key::Space, Modifiers::NONE);
    shift_delete(&mut h);
    h.click("Отмена");
    assert!(left.join("Отчёт 2.txt").exists() && h.app.preview.is_some());
}

#[test]
fn offers_to_erase_where_there_is_no_bin() {
    let (_folder, left, right) = sample("no-bin-ui");
    let text = left.display().to_string();
    let share = PathBuf::from(format!("\\\\localhost\\{}$\\{}", &text[..1], &text[3..]));
    if !share.exists() {
        eprintln!("общий доступ к диску закрыт, проверить нельзя");
        return;
    }
    let mut h = Harness::new(&share, &right);
    h.click("кот.jpg");
    h.key(Key::Delete, Modifiers::NONE);
    assert!(h.shows("Здесь нет корзины. Если удалить,") && left.join("кот.jpg").exists(), "{:?}", h.texts);
    h.click("Отмена");
    assert!(left.join("кот.jpg").exists());
    h.key(Key::Delete, Modifiers::NONE);
    h.click("Удалить");
    assert!(!left.join("кот.jpg").exists() && h.shows("Удалено насовсем: кот.jpg"), "{:?}", h.texts);
}

#[test]
fn asks_windows_for_its_menu() {
    use crate::menu::{Answer, Ours, Target, What};
    let (_folder, left, right) = sample("system");
    let mut h = Harness::new(&left, &right);
    let (cat, album) = (left.join("кот.jpg"), left.join("Альбом"));
    let at = h.position("кот.jpg");
    h.click_at(at, PointerButton::Secondary, 1);
    h.click("Свойства");
    let shift = Modifiers::SHIFT;
    h.click("Альбом");
    // Shift с правой кнопкой не выделяет всё между строками и не открывает своё меню.
    h.click_with(at, PointerButton::Secondary, 1, shift);
    assert!(!h.shows("Скопировать путь"));
    assert_eq!(h.chosen(0), ["кот.jpg"]);
    let cats = Target::Files(vec![cat.clone()]);
    let shown = What::Show { at: (at.x as i32, at.y as i32), more: true };
    assert_eq!(h.app.system, [(cats.clone(), What::Properties), (cats.clone(), shown)]);
    // Меню относится ко всему выделенному, а без выделения — к папке.
    h.key(Key::A, Modifiers::CTRL);
    h.click_at(at, PointerButton::Secondary, 1);
    h.click("Меню Windows…");
    let Some((Target::Files(files), What::Show { more: false, .. })) = h.app.system.pop() else { panic!() };
    assert_eq!(files.len(), 5);
    h.key(Key::Enter, Modifiers::ALT);
    assert!(matches!(h.app.system.pop(), Some((Target::Files(files), What::Properties)) if files.len() == 5));
    assert!(h.app.opened.is_empty());
    let below = h.position("отчёт 10.txt") + Vec2::new(0.0, 90.0);
    h.click_with(below, PointerButton::Secondary, 1, shift);
    assert!(matches!(h.app.system.pop(), Some((Target::Inside(path), _)) if path == left));

    // Привычные команды из того меню выполняются здесь же и отменяются.
    let ctx = h.ctx.clone();
    h.app.obey(&ctx, Answer::Ours(Ours::Recycle, cats.clone()));
    h.settle();
    assert!(!cat.exists() && h.shows("В корзине: кот.jpg"), "{:?}", h.texts);
    h.key(Key::Z, Modifiers::CTRL);
    assert!(cat.exists());
    h.app.obey(&ctx, Answer::Ours(Ours::Copy, cats));
    h.app.obey(&ctx, Answer::Ours(Ours::Paste, Target::Files(vec![album.clone()])));
    h.settle();
    assert!(album.join("кот.jpg").exists());
    h.app.obey(&ctx, Answer::Ours(Ours::Open, Target::Files(vec![album.clone()])));
    h.settle();
    assert_eq!(h.path(0), album);
}

#[test]
fn shows_thumbnails_in_tiles() {
    let folder = Folder::new("tiles");
    (0..60).for_each(|i| folder.file(&format!("файл {i}.txt"), i));
    std::fs::write(folder.0.join("А флаг.bmp"), crate::thumbs::tests::bmp(400, 200)).unwrap();
    let empty = Folder::new("tiles-empty");
    let mut h = Harness::new(&folder.0, &empty.0);
    h.key(Key::Num2, Modifiers::CTRL);
    assert!(h.app.panes[0].view.tiles && !h.app.panes[1].view.tiles);
    h.wait("миниатюры", |h| !h.app.draws_thumbs());
    // Первый ряд: плитки стоят рядом, а не друг под другом.
    let at = |h: &Harness, name: &str| h.position(name);
    let first = at(&h, "А флаг.bmp");
    let cols = (0..60).take_while(|i| (at(&h, &format!("файл {i}.txt")).y - first.y).abs() < 1.0).count() + 1;
    assert!(cols >= 3, "{cols}");
    let below = cols - 1;
    h.click("А флаг.bmp");
    h.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(h.selected(0), Some(format!("файл {below}.txt").as_str()));
    h.key(Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.selected(0), Some(format!("файл {}.txt", below + 1).as_str()));
    h.key(Key::ArrowUp, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("файл 0.txt"));
    h.key(Key::ArrowLeft, Modifiers::NONE);
    h.key(Key::ArrowUp, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("А флаг.bmp"));
    h.key(Key::End, Modifiers::NONE);
    assert!(h.shows("файл 59.txt") && !h.shows("А флаг.bmp"), "список прокрутился к последней плитке");
    h.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("файл 59.txt"));
    h.key(Key::Home, Modifiers::NONE);

    // Рамка берёт прямоугольник, а не всё подряд: два столбца на две линии.
    let from = at(&h, &format!("файл {}.txt", below + 1)) + Vec2::new(52.0, 0.0);
    h.pull(from, first, Modifiers::NONE);
    let mut expected = vec!["А флаг.bmp".to_owned(), "файл 0.txt".into()];
    expected.extend([format!("файл {below}.txt"), format!("файл {}.txt", below + 1)]);
    assert_eq!(h.chosen(0), expected);
    // Shift по-прежнему выделяет подряд, двойной щелчок открывает, имя правится под картинкой.
    h.click("файл 0.txt");
    h.click_with(at(&h, "файл 3.txt"), PointerButton::Primary, 1, Modifiers::SHIFT);
    assert_eq!(h.chosen(0).len(), 4);
    h.double_click("файл 1.txt");
    assert_eq!(h.app.opened, [folder.0.join("файл 1.txt")]);
    h.click("файл 1.txt");
    h.key(Key::F2, Modifiers::NONE);
    h.write("я");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(folder.0.join("я.txt").exists(), "{:?}", h.texts);
    assert_eq!(h.selected(0), Some("я.txt"));
    h.key(Key::Num1, Modifiers::CTRL);
    assert!(!h.app.panes[0].view.tiles && h.shows("я.txt"), "выделенное остаётся на виду");
}

#[test]
fn opens_short_names_as_full() {
    let (_folder, left, right) = sample("full names");
    let mut h = Harness::new(&crate::folder::tests::short(&left), &right);
    assert_eq!(h.path(0), left);
    h.app.panes[0].go(&h.ctx, crate::folder::tests::short(&right), None);
    assert_eq!(h.path(0), right);
}

#[test]
fn makes_a_folder_and_names_it() {
    let (_folder, left, right) = sample("new-ui");
    let mut h = Harness::new(&left, &right);
    // Отобранный список открывается целиком, иначе папку не было бы видно.
    h.write("кот");
    h.key(Key::ArrowDown, Modifiers::NONE);
    h.key(Key::N, Modifiers::CTRL | Modifiers::SHIFT);
    assert!(left.join("Новая папка").is_dir(), "{:?}", h.texts);
    h.write("Проекты");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(left.join("Проекты").is_dir() && !left.join("Новая папка").exists(), "{:?}", h.texts);
    assert_eq!(h.selected(0), Some("Проекты"));
    // Отмена возвращает имя, потом убирает папку.
    h.key(Key::Z, Modifiers::CTRL);
    assert!(left.join("Новая папка").is_dir());
    h.key(Key::Z, Modifiers::CTRL);
    assert!(!left.join("Новая папка").exists());
    let outcome = crate::ops::Outcome { steps: std::mem::take(&mut h.app.binned), ..Default::default() };
    crate::ops::tests::clean_bin(&outcome);
    // Из меню пустого места, во вторую панель; Esc оставляет обычное имя.
    h.click_at(h.position("Папка пуста") + Vec2::new(0.0, 60.0), PointerButton::Secondary, 1);
    h.click_at(menu_item(&h, "Новая папка"), PointerButton::Primary, 1);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.names(1), ["Новая папка"]);
    assert!(right.join("Новая папка").is_dir());
}

/// Щелчок по строке в «Ещё».
fn more(h: &mut Harness, on: Pos2, text: &str) {
    h.click_at(on, PointerButton::Secondary, 1);
    let more = h.texts.iter().find(|(t, _)| t == "Ещё" || t == "More").unwrap_or_else(|| panic!("{:?}", h.texts)).1;
    h.click_at(more, PointerButton::Primary, 1);
    h.click(text);
}

#[test]
fn makes_a_text_file_and_opens_a_terminal() {
    let (_folder, left, right) = sample("new-file");
    let mut h = Harness::new(&left, &right);
    let empty = h.position("Папка пуста") + Vec2::new(0.0, 60.0);
    h.click_at(empty, PointerButton::Secondary, 1);
    h.click("Новый текстовый файл");
    assert!(h.shows("Создан файл: Новый текстовый файл.txt"), "{:?}", h.texts);
    h.write("заметка");
    h.key(Key::Enter, Modifiers::NONE);
    // Правится только имя, расширение остаётся.
    assert_eq!(h.names(1), ["заметка.txt"]);
    assert_eq!(std::fs::metadata(right.join("заметка.txt")).unwrap().len(), 0);
    let empty = Pos2::new(h.position("заметка.txt").x, SIZE.y - 200.0);
    more(&mut h, empty, "Открыть терминал здесь");
    let album = h.position("Альбом");
    more(&mut h, album, "Открыть терминал здесь");
    assert_eq!(h.app.terminals, [right.clone(), left.join("Альбом")]);
}

#[test]
fn makes_an_archive_and_unpacks_it() {
    let (_folder, left, right) = sample("pack-ui");
    let mut h = Harness::new(&left, &right);
    h.click_at(h.position("кот.jpg"), PointerButton::Secondary, 1);
    assert!(!h.shows("Распаковать"));
    h.click("Сжать в архив ZIP");
    assert!(h.shows("Создан архив: кот.zip"), "{:?}", h.texts);
    assert_eq!(h.selected(0), Some("кот.zip"));
    h.click_at(h.position("кот.zip"), PointerButton::Secondary, 1);
    h.click("Распаковать");
    assert!(h.shows("Распаковано: кот"), "{:?}", h.texts);
    assert_eq!(std::fs::metadata(left.join("кот\\кот.jpg")).unwrap().len(), 200_000);
    // Отмена убирает то, что появилось.
    h.key(Key::Z, Modifiers::CTRL);
    assert!(!left.join("кот").exists() && left.join("кот.zip").exists());
    let outcome = crate::ops::Outcome { steps: std::mem::take(&mut h.app.binned), ..Default::default() };
    crate::ops::tests::clean_bin(&outcome);
    // Внутри архива новых архивов не делают.
    h.double_click("кот.zip");
    h.click_at(h.position("кот.jpg"), PointerButton::Secondary, 1);
    assert!(!h.shows("Сжать в архив ZIP") && !h.shows("Ещё"), "{:?}", h.texts);
}

#[test]
fn brings_the_other_folder_up_to_date() {
    let (_folder, left, right) = sample("compare-ui");
    std::fs::create_dir_all(right.join("Альбом")).unwrap();
    std::fs::write(left.join("Альбом\\новое.txt"), "1").unwrap();
    std::fs::write(right.join("только справа.txt"), "2").unwrap();
    let mut h = Harness::new(&left, &right);
    h.key(Key::D, Modifiers::CTRL);
    assert!(h.shows("Сравнение папок") && h.shows("Отличий: 7. Одинаковых файлов: 0"), "{:?}", h.texts);
    // Снятая отметка: этот файл не копируется.
    let row = h.texts.iter().rfind(|(text, _)| text == "кот.jpg").unwrap().1;
    h.click_at(row, PointerButton::Primary, 1);
    h.click("Докопировать вправо: 5");
    assert!(!h.shows("Сравнение папок") && h.shows("Скопировано: 5 объектов"), "{:?}", h.texts);
    assert_eq!(std::fs::read(right.join("Альбом\\новое.txt")).unwrap(), b"1");
    assert!(right.join("Альбом\\Лето").is_dir() && right.join("Отчёт 2.txt").exists());
    assert!(!right.join("кот.jpg").exists() && !left.join("только справа.txt").exists());

    // Кнопка есть только при двух панелях, а сравнивать папку с её же частью нельзя.
    h.double_click("Альбом");
    h.app.panes[1].open_tab(left.clone());
    h.settle();
    h.key(Key::D, Modifiers::CTRL);
    assert!(h.shows("Одна из этих папок лежит внутри другой"), "{:?}", h.texts);
}

#[test]
fn finds_copies_and_keeps_one() {
    let (folder, left, right) = sample("twins-ui");
    folder.file("слева/Альбом/кот (2).jpg", 200_000);
    folder.file("слева/Альбом/Лето/котик.jpg", 200_000);
    let mut h = Harness::new(&left, &right);
    let empty = Pos2::new(h.position("кот.jpg").x, SIZE.y - 200.0);
    more(&mut h, empty, "Найти одинаковые файлы");
    assert!(h.shows("3 × 195 КБ"), "{:?}", h.texts);
    h.click("Отметить лишние");
    // Последнюю копию отметить нельзя.
    let last = h.texts.iter().rfind(|(text, _)| text == "кот.jpg").unwrap().1;
    h.click_at(last, PointerButton::Primary, 1);
    h.click("В корзину: 2, 391 КБ");
    assert!(left.join("кот.jpg").exists() && !left.join("Альбом\\кот (2).jpg").exists());
    assert!(!left.join("Альбом\\Лето\\котик.jpg").exists() && h.shows("В корзине: 2 объекта"), "{:?}", h.texts);
    h.key(Key::Z, Modifiers::CTRL);
    assert!(left.join("Альбом\\кот (2).jpg").exists());
}

#[test]
fn map_shows_what_takes_space() {
    let (folder, left, right) = sample("map-ui");
    folder.file("слева/Альбом/Лето/фильм.mkv", 3_000_000);
    folder.file("слева/Альбом/обложка.png", 60_000);
    let mut h = Harness::new(&left, &right);
    h.key(Key::M, Modifiers::CTRL);
    assert!(h.shows("Что занимает место: слева"), "{:?}", h.texts);
    assert!(h.shows("Альбом · 2,9 МБ") && h.shows("фильм.mkv") && h.shows("видео"), "{:?}", h.texts);
    // Двойной щелчок по папке открывает её на всю карту, кнопка возвращает назад.
    h.double_click("Альбом · 2,9 МБ");
    assert!(h.shows("Лето · 2,9 МБ") && !h.shows("Альбом · 2,9 МБ"), "{:?}", h.texts);
    h.click("↑ Выше");
    assert!(h.shows("Альбом · 2,9 МБ"));
    h.click("фильм.mkv");
    h.click("Показать в списке");
    assert_eq!((h.path(0), h.selected(0)), (left.join("Альбом\\Лето").as_path(), Some("фильм.mkv")));
    let album = h.position("фильм.mkv");
    h.key(Key::Backspace, Modifiers::NONE);
    more(&mut h, album, "Карта: что занимает место");
    assert!(h.shows("Что занимает место: Лето"), "{:?}", h.texts);
}

#[test]
fn shows_the_checksum() {
    let (_folder, left, right) = sample("sum-ui");
    std::fs::write(left.join("abc.txt"), "abc").unwrap();
    let mut h = Harness::new(&left, &right);
    let file = h.position("abc.txt");
    more(&mut h, file, "Контрольная сумма SHA-256");
    let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(h.shows(sum), "{:?}", h.texts);
    h.click("Скопировать");
    assert_eq!(h.copied, [sum]);
    // Поиск в списке в это время не начинается.
    h.write("zz");
    assert!(h.app.panes[0].tab().filter.is_empty());
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.shows(sum));
}

#[test]
fn tells_who_holds_the_file() {
    let (folder, _, right) = sample("holders-ui");
    let (mut child, exe) = crate::locks::tests::run_from(&folder);
    let mut h = Harness::new(exe.parent().unwrap(), &right);
    h.click("занят.exe");
    h.key(Key::Delete, Modifiers::NONE);
    let told = |h: &Harness| h.texts.iter().any(|(text, _)| text.starts_with("Не вышло: «занят.exe» держит"));
    h.wait("кто держит", told);
    assert!(exe.exists());
    let file = h.position("занят.exe");
    more(&mut h, file, "Кто держит файл");
    assert!(h.shows("Кто держит «занят.exe»"), "{:?}", h.texts);
    child.kill().unwrap();
    child.wait().unwrap();
    h.click("Проверить снова");
    assert!(h.shows("Файл никем не занят: его можно удалять и перемещать."), "{:?}", h.texts);
}

/// Окошки по-английски и картинки с ними: `cargo test -- --ignored tests::tool_pictures`, папка в FILER_SHOT.
#[test]
#[ignore = "рисует картинки, а не проверяет"]
fn tool_pictures() {
    let out = std::path::absolute(std::env::var("FILER_SHOT").unwrap()).unwrap();
    let (folder, left, right) = sample("tool-pictures");
    folder.file("слева/Альбом/кот (2).jpg", 200_000);
    folder.file("справа/Отчёт 2.txt", 12);
    folder.file("справа/смета.xlsx", 40_000);
    let (mut child, _) = crate::locks::tests::run_from(&folder);
    crate::lang::set_english(std::env::var_os("FILER_ENGLISH").is_some());
    for (theme, prefix) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
        for name in ["compare", "twins", "sum", "holders", "menu", "map"] {
            let mut h = Harness::fresh(&left, &right);
            crate::use_windows_font(&h.ctx);
            h.ctx.set_theme(theme);
            let mut canvas = crate::raster::Canvas::default();
            canvas.resize(SIZE.x as usize, SIZE.y as usize);
            for i in 0..80 {
                if i == 20 {
                    let ctx = h.ctx.clone();
                    use crate::app::Tool;
                    h.app.tool = match name {
                        "compare" => Some(Tool::Compare(crate::compare::Compare::start(&ctx, left.clone(), right.clone()).unwrap())),
                        "twins" => Some(Tool::Twins(crate::twins::Twins::start(&ctx, left.clone(), true).unwrap())),
                        "sum" => Some(Tool::Sum(crate::sum::Sum::start(&ctx, left.join("кот.jpg")))),
                        "map" => Some(Tool::Map(crate::map::Map::start(&ctx, std::env::var_os("FILER_MAP").map_or(folder.0.clone(), PathBuf::from)))),
                        "holders" => Some(Tool::Holders(crate::locks::Holders::start(&ctx, vec![folder.0.clone()]))),
                        _ => None,
                    };
                }
                let mut events = vec![];
                if name == "menu" && i == 30 {
                    let (pos, button, modifiers) = (h.position("кот.jpg"), PointerButton::Secondary, Modifiers::NONE);
                    events.push(Event::PointerMoved(pos));
                    events.extend([true, false].map(|pressed| Event::PointerButton { pos, button, pressed, modifiers }));
                }
                if name == "menu" && i == 40 {
                    events.push(Event::PointerMoved(h.position(crate::lang::tr("Ещё", "More"))));
                }
                let mut output = h.frame(events);
                canvas.update_textures(&output.textures_delta);
                let shapes = h.ctx.tessellate(output.shapes, output.pixels_per_point);
                canvas.paint(shapes, output.pixels_per_point);
                canvas.free_textures(&output.textures_delta);
                output.textures_delta.clear();
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut ppm = format!("P6 {} {} 255\n", SIZE.x, SIZE.y).into_bytes();
            ppm.extend(canvas.pixels().iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
            std::fs::write(out.join(format!("{prefix}-{name}.ppm")), ppm).unwrap();
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Строка меню: такая же подпись есть и на кнопке внизу.
fn menu_item(h: &Harness, text: &str) -> Pos2 {
    let below = |y: f32| y < SIZE.y - 48.0;
    h.texts.iter().find(|(t, at)| t == text && below(at.y)).unwrap_or_else(|| panic!("{:?}", h.texts)).1
}

/// Обычные программы дописывают файл, не меняя саму папку: раньше это было видно не сразу.
#[test]
fn sees_changes_of_a_file_at_once() {
    let (folder, left, right) = sample("instant");
    let mut h = Harness::new(&left, &right);
    std::thread::sleep(Duration::from_millis(200));
    h.settle();
    folder.file("слева/кот.jpg", 5);
    let started = std::time::Instant::now();
    h.wait("новый размер", |h| h.app.panes[0].tab().listing.entries.iter().any(|e| e.size == 5));
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
}

/// Справа открыта папка внутри той, что переименовывают слева.
#[test]
fn renames_a_folder_open_inside() {
    let (_folder, left, _) = sample("open-inside");
    let mut h = Harness::new(&left, &left.join("Альбом").join("Лето"));
    std::thread::sleep(Duration::from_millis(200));
    h.settle();
    h.click("Альбом");
    h.key(Key::F2, Modifiers::NONE);
    h.write("Фото");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(left.join("Фото").join("Лето").is_dir(), "{:?}", h.texts);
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

    let title = h.position("FilerMan");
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

/// Самый простой PDF: столько пустых страниц, сколько просили.
fn pdf(pages: usize) -> Vec<u8> {
    let kids: Vec<_> = (0..pages).map(|n| format!("{} 0 R", n + 3)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", kids.join(" ")),
    ];
    objects.extend((0..pages).map(|_| "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_owned()));
    let (mut text, mut places) = ("%PDF-1.4\n".to_owned(), Vec::new());
    for (n, object) in objects.iter().enumerate() {
        places.push(text.len());
        text += &format!("{} 0 obj\n{object}\nendobj\n", n + 1);
    }
    let start = text.len();
    text += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    places.iter().for_each(|at| text += &format!("{at:010} 00000 n \n"));
    text += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n", objects.len() + 1);
    text.into_bytes()
}

#[test]
fn space_shows_pdf_pages() {
    let (_folder, left, right) = sample("pdf");
    std::fs::write(left.join("акт.pdf"), pdf(3)).unwrap();
    std::fs::write(left.join("битый.pdf"), "%PDF-1.4 ничего").unwrap();
    let mut h = Harness::new(&left, &right);
    let page = |h: &Harness, text: &str| h.texts.iter().any(|(t, _)| t.ends_with(text));
    h.click("акт.pdf");
    h.quiet(vec![Event::Text(" ".into())]);
    h.key(Key::Space, Modifiers::NONE);
    assert!(page(&h, "страница 1 из 3"), "{:?}", h.texts);
    h.key(Key::PageDown, Modifiers::NONE);
    assert!(page(&h, "страница 2 из 3"), "{:?}", h.texts);
    h.key(Key::End, Modifiers::NONE);
    h.key(Key::PageDown, Modifiers::NONE);
    assert!(page(&h, "страница 3 из 3"), "{:?}", h.texts);
    h.key(Key::Home, Modifiers::NONE);
    assert!(page(&h, "страница 1 из 3"), "{:?}", h.texts);
    h.key(Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.selected(0), Some("битый.pdf"));
    assert!(page(&h, "PDF повреждён, или Windows не может его открыть"), "{:?}", h.texts);
    h.close_preview();
}

#[test]
fn walks_inside_an_archive() {
    let (_folder, left, right) = sample("in-zip");
    let zip = left.join("фото.zip");
    let files: [(&[u8], &[u8], u16); 3] = [
        ("лето/море.txt".as_bytes(), b"wave", 0x800),
        ("лето/горы/пик.txt".as_bytes(), b"snow", 0x800),
        ("заметка.txt".as_bytes(), "внутри архива".as_bytes(), 0x800),
    ];
    std::fs::write(&zip, crate::archive::tests::stored(&files)).unwrap();
    let before = std::fs::read(&zip).unwrap();
    let mut h = Harness::new(&left, &right);
    h.double_click("фото.zip");
    assert_eq!((h.path(0), h.names(0)), (zip.as_path(), vec!["лето", "заметка.txt"]));
    assert!(h.app.opened.is_empty());

    // Просмотр и открытие: файл достаётся во временную папку.
    h.click("заметка.txt");
    h.quiet(vec![Event::Text(" ".into())]);
    h.key(Key::Space, Modifiers::NONE);
    h.wait("текст из архива", |h| h.shows("внутри архива"));
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    h.wait("открытый файл", |h| !h.app.opened.is_empty());
    let opened = h.app.opened.pop().unwrap();
    assert_eq!(std::fs::read_to_string(&opened).unwrap(), "внутри архива");
    assert!(opened.starts_with(std::env::temp_dir()) && opened.metadata().unwrap().permissions().readonly());

    // Менять ничего нельзя, и архив остаётся прежним.
    for (key, modifiers) in [(Key::Delete, Modifiers::NONE), (Key::F2, Modifiers::NONE), (Key::N, Modifiers::CTRL | Modifiers::SHIFT)] {
        h.key(key, modifiers);
        assert!(h.shows("Внутри архива ничего менять нельзя. Скопируйте файлы в обычную папку"), "{key:?}: {:?}", h.texts);
    }

    // Папка копируется в другую панель вместе с содержимым, и это можно отменить.
    h.click("лето");
    h.click("Копировать вправо");
    h.wait("скопированная папка", |h| h.shows("Скопировано: лето"));
    assert_eq!(std::fs::read(right.join("лето\\горы\\пик.txt")).unwrap(), b"snow");
    h.key(Key::Z, Modifiers::CTRL);
    assert!(!right.join("лето").exists());

    // Ctrl+C отдаёт настоящие файлы, их примет любая программа.
    h.double_click("лето");
    assert_eq!(h.names(0), ["горы", "море.txt"]);
    h.click("море.txt");
    h.event(Event::Copy);
    h.wait("файл в буфере", |h| h.app.clipboard.is_some());
    let (paths, cut) = h.app.clipboard.clone().unwrap();
    assert!(!cut && std::fs::read(&paths[0]).unwrap() == b"wave");

    // Вверх: из папки в архив, из архива — в папку с ним.
    h.key(Key::Backspace, Modifiers::NONE);
    assert_eq!((h.path(0), h.selected(0)), (zip.as_path(), Some("лето")));
    h.key(Key::Backspace, Modifiers::NONE);
    assert_eq!((h.path(0), h.selected(0)), (left.as_path(), Some("фото.zip")));
    // И сюда тоже ничего не вставить.
    h.app.panes[1].go(&h.ctx.clone(), zip.clone(), None);
    h.settle();
    h.click("кот.jpg");
    h.click("Переместить вправо");
    assert!(h.shows("Внутри архива ничего менять нельзя. Скопируйте файлы в обычную папку"));
    assert!(left.join("кот.jpg").exists() && std::fs::read(&zip).unwrap() == before);
    // Программа закрывается: временных файлов не остаётся, даже тех, что только для чтения.
    crate::archive::clean();
    assert!(!opened.exists() && !paths[0].exists());
    let steps = std::mem::take(&mut h.app.binned);
    crate::ops::tests::clean_bin(&crate::ops::Outcome { steps, ..Default::default() });
}

#[test]
fn searches_inside_files() {
    let (folder, left, right) = sample("inside-ui");
    std::fs::write(folder.0.join("слева/Альбом/Лето/план.txt"), "Едем на озеро в июле").unwrap();
    let mut h = Harness::new(&left, &right);
    h.key(Key::G, Modifiers::CTRL);
    assert!(h.shows("Наберите слова, которые есть в файле"), "{:?}", h.texts);
    h.write("ОЗЕРО");
    h.wait("найденный файл", |h| h.names(0) == ["план.txt"]);
    h.settle();
    assert!(h.shows("Найдено: 1. Проверено файлов: 4. Без скрытых файлов"), "{:?}", h.texts);
    // Возвращение в окно поиск не повторяет.
    h.focused = false;
    h.quiet(vec![]);
    h.focused = true;
    h.settle();
    assert_eq!(h.names(0), ["план.txt"]);
    // Действия работают с настоящим путём файла.
    h.key(Key::Enter, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.app.opened, [left.join("Альбом\\Лето\\план.txt")]);
    h.click("Папка");
    assert!(h.path(0) == left && h.shows("Ничего не найдено"));
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.names(0).len(), 5);
}

#[test]
fn space_plays_music() {
    // SAFETY: вызов без условий.
    if unsafe { windows_sys::Win32::Media::Audio::waveOutGetNumDevs() } == 0 {
        // Без звукового устройства, как на серверах GitHub, Windows музыку не играет.
        return println!("нет звукового устройства, проверка пропущена");
    }
    let (_folder, left, right) = sample("music");
    std::fs::write(left.join("а.wav"), crate::player::tests::wav(60)).unwrap();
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
    // Играющий файл можно удалить прямо из просмотра.
    h.key(Key::P, Modifiers::NONE);
    h.wait("играет", |h| state(h).playing);
    h.key(Key::Delete, Modifiers::NONE);
    assert!(!left.join("а.wav").exists());
}

#[test]
fn space_plays_video() {
    let (_folder, left, right) = sample("media");
    std::fs::write(left.join("б.avi"), crate::player::tests::avi(64, 32, 100)).unwrap();
    std::fs::write(left.join("в.mp3"), "не музыка").unwrap();
    std::fs::write(left.join("г.ts"), "let a = 1;").unwrap();
    let frame = ([0, 0, 4, 2], 0, 1, 2);
    std::fs::write(left.join("д.gif"), crate::gif::tests::sample(&[frame, ([0, 0, 1, 1], 1, 1, 2)])).unwrap();
    let mut h = Harness::new(&left, &right);
    let state = |h: &Harness| h.app.preview.as_ref().unwrap().media().unwrap();
    h.click("б.avi");
    h.key(Key::Space, Modifiers::NONE);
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
    (0..3).for_each(|_| h.key(Key::ArrowLeft, Modifiers::NONE));
    assert_eq!(h.selected(0), Some("б.avi"));
    h.wait("играет", |h| state(h).playing);
    h.key(Key::Delete, Modifiers::NONE);
    assert!(!left.join("б.avi").exists());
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
/// где лежат «Отпуск» с файлом «Закат.jpg», «Проекты» и «Копия отпуска».
#[test]
#[ignore = "рисует картинки, а не проверяет"]
fn picture() {
    let out = std::path::absolute(std::env::var("FILER_SHOT").unwrap()).unwrap();
    let (left, right) = (out.join("Отпуск"), out.join("Проекты"));
    // Для английского описания: FILER_ENGLISH=1.
    crate::lang::set_english(std::env::var_os("FILER_ENGLISH").is_some());
    let drive = |letter: &str, free: u64, total: u64| crate::places::Drive {
        root: format!("{letter}:\\").into(),
        title: crate::lang::say!("Диск {letter}", "Drive {letter}"),
        space: Some((free << 30, total << 30)),
    };
    let drives = [drive("C", 212, 476), drive("P", 640, 931)];
    let (dark, light) = (egui::Theme::Dark, egui::Theme::Light);
    for (theme, name, open) in [(dark, "dark", false), (light, "light", false), (dark, "preview", true), (dark, "search", false), (dark, "tiles", false), (light, "erase", false), (dark, "compare", false), (dark, "map", false)] {
        let copy = out.join("Копия отпуска");
        let mut h = Harness::fresh(&left, if name == "compare" { &copy } else { &right });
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
            if i == 52 && name == "tiles" {
                let (key, modifiers) = (Key::Num2, Modifiers::CTRL);
                events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
            }
            if i == 52 && name == "map" {
                // Отдельная папка: в остальных файлы слишком мелкие, чтобы показывать на карте.
                h.app.tool = Some(crate::app::Tool::Map(crate::map::Map::start(&h.ctx, out.join("Диск"))));
            }
            if i == 52 && name == "compare" {
                let (key, modifiers) = (Key::D, Modifiers::CTRL);
                events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
            }
            if i == 52 && name == "erase" {
                events.extend([Event::ModifiersChanged(Modifiers::SHIFT), Event::Cut]);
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
    assert_eq!(h.app.opened, [sea.as_path()]);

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
