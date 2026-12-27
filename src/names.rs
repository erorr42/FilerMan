//! Новые имена сразу для многих файлов: что получится, видно до переименования.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;

use egui::{Align, Layout, RichText, ScrollArea, TextEdit, Ui};

use crate::format;
use crate::lang::{say, tr};
use crate::ops::check_name;

/// Что переименовать: имя и папка ли это.
pub type Item = (OsString, bool);

/// Окошко переименования.
pub struct Names {
    folder: PathBuf,
    items: Vec<Item>,
    /// Всё, что лежит в папке, маленькими буквами.
    present: HashSet<String>,
    rule: Rule,
    /// Что получится по нынешнему правилу.
    lines: Vec<Line>,
    /// Поле ввода уже получило фокус.
    focused: bool,
}

#[derive(Clone, PartialEq)]
struct Rule {
    /// `*` — прежнее имя, `#` — номер. Расширение остаётся как было.
    name: String,
    find: String,
    replace: String,
    start: u32,
}

struct Line {
    old: String,
    new: String,
    problem: Option<String>,
}

/// Что нажали в окошке.
pub enum Answer {
    Cancel,
    /// Пути и новые имена, в том порядке, в котором их можно менять.
    Rename(Vec<(PathBuf, OsString)>),
}

impl Rule {
    fn apply(&self, old: &str, is_dir: bool, number: u32) -> String {
        // У «.gitignore» точка в начале — это имя, а не расширение.
        let split = if is_dir { None } else { old.rfind('.').filter(|at| *at > 0) };
        let (stem, extension) = old.split_at(split.unwrap_or(old.len()));
        let stem = replaced(stem, &self.find, &self.replace);
        if self.name.trim().is_empty() {
            return stem + extension;
        }
        let mut result = String::new();
        let mut rest = self.name.trim_start();
        while let Some(letter) = rest.chars().next() {
            let digits = rest.chars().take_while(|c| *c == '#').count();
            match letter {
                '#' => result += &format!("{number:0digits$}"),
                '*' => result += &stem,
                letter => result.push(letter),
            }
            rest = &rest[letter.len_utf8() * digits.max(1)..];
        }
        result + extension
    }
}

/// Замена без учёта регистра.
fn replaced(text: &str, find: &str, with: &str) -> String {
    let find: Vec<char> = find.chars().collect();
    if find.is_empty() {
        return text.to_owned();
    }
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let letters: Vec<char> = text.chars().collect();
    let (mut result, mut at) = (String::new(), 0);
    while at < letters.len() {
        let here = &letters[at..];
        if here.len() >= find.len() && here.iter().zip(&find).all(|(a, b)| same(*a, *b)) {
            result += with;
            at += find.len();
        } else {
            result.push(letters[at]);
            at += 1;
        }
    }
    result
}

impl Names {
    /// `present` — имена всего, что лежит в этой папке.
    pub fn new(folder: PathBuf, items: Vec<Item>, present: impl Iterator<Item = String>) -> Self {
        let rule = Rule { name: "*".into(), find: String::new(), replace: String::new(), start: 1 };
        let present = present.map(|name| name.to_lowercase()).collect();
        let mut names = Self { folder, items, present, rule, lines: Vec::new(), focused: false };
        names.plan();
        names
    }

    fn plan(&mut self) {
        let old: Vec<String> = self.items.iter().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
        let ours: HashSet<String> = old.iter().map(|name| name.to_lowercase()).collect();
        let new: Vec<String> = old
            .iter()
            .zip(&self.items)
            .zip(self.rule.start..)
            .map(|((old, (_, is_dir)), number)| self.rule.apply(old, *is_dir, number))
            .collect();
        let mut times: HashMap<String, usize> = HashMap::new();
        for name in &new {
            *times.entry(name.to_lowercase()).or_default() += 1;
        }
        self.lines = old
            .into_iter()
            .zip(new)
            .map(|(old, new)| {
                let lower = new.to_lowercase();
                let problem = match check_name(&new) {
                    _ if old == new => None,
                    Err(error) => Some(error),
                    // Windows отбросила бы точки и пробелы по краям, и имя вышло бы не то, что показано.
                    Ok(name) if *name != *new => Some(tr("лишние точки или пробелы", "extra dots or spaces").into()),
                    Ok(_) if times[&lower] > 1 => Some(tr("такое же имя у другого", "another one gets the same name").into()),
                    Ok(_) if self.present.contains(&lower) && !ours.contains(&lower) => {
                        Some(tr("имя уже занято", "the name is already taken").into())
                    }
                    Ok(_) => None,
                };
                Line { old, new, problem }
            })
            .collect();
    }

    /// Порядок, в котором каждое новое имя к своей очереди уже свободно. `None` — такого нет:
    /// файлы меняются именами по кругу.
    fn ordered(&self) -> Option<Vec<(PathBuf, OsString)>> {
        let mut left: Vec<&Line> = self.lines.iter().filter(|line| line.old != line.new).collect();
        let mut taken: HashSet<String> = left.iter().map(|line| line.old.to_lowercase()).collect();
        let mut result = Vec::new();
        while !left.is_empty() {
            let before = left.len();
            left.retain(|line| {
                let (old, new) = (line.old.to_lowercase(), line.new.to_lowercase());
                let waits = old != new && taken.contains(&new);
                if !waits {
                    taken.remove(&old);
                    result.push((self.folder.join(&line.old), OsString::from(&line.new)));
                }
                waits
            });
            if left.len() == before {
                return None;
            }
        }
        Some(result)
    }

    /// Готовый список, если переименовать можно, иначе — почему нельзя.
    pub fn ready(&self) -> Result<Vec<(PathBuf, OsString)>, String> {
        let wrong = self.lines.iter().filter(|line| line.problem.is_some()).count();
        if wrong > 0 {
            return Err(say!("Так назвать нельзя: {wrong}", "Cannot be named like this: {wrong}"));
        }
        match self.ordered() {
            None => Err(tr("Файлы меняются именами друг с другом. Сделайте это в два приёма", "The files swap names with each other. Do it in two steps").into()),
            Some(list) if list.is_empty() => Err(tr("Имена пока прежние", "The names are the same so far").into()),
            Some(list) => Ok(list),
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Answer> {
        let mut answer = None;
        let before = self.rule.clone();
        let visuals = ctx.global_style().visuals.clone();
        let line = visuals.window_stroke.color;
        let frame = egui::Frame::new()
            .fill(visuals.window_fill)
            .stroke(egui::Stroke::new(1.0, line))
            .corner_radius(12.0)
            .inner_margin(20.0);
        let modal = egui::Modal::new(egui::Id::unique("names")).frame(frame).show(ctx, |ui| {
            ui.set_width(600.0);
            // Иначе в светлой теме пустые поля сливаются с окошком.
            ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::new(1.0, line);
            let count = format::count(self.items.len(), crate::app::OBJECTS);
            ui.label(RichText::new(say!("Переименовать: {count}", "Rename: {count}")).size(17.0).strong());
            ui.add_space(8.0);
            let field = |ui: &mut Ui, text: &mut String, width: f32| {
                ui.add(TextEdit::singleline(text).desired_width(width).margin(egui::Vec2::new(8.0, 6.0)))
            };
            egui::Grid::new("rule").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.spacing_mut().interact_size.y = 30.0;
                ui.label(tr("Новое имя", "New name"));
                let name = field(ui, &mut self.rule.name, 420.0);
                if !std::mem::replace(&mut self.focused, true) {
                    name.request_focus();
                }
                ui.end_row();
                ui.label("");
                ui.label(RichText::new(tr(
                    "* — прежнее имя, # — номер, ## — номер с нулём: 01, 02. Расширение не меняется.",
                    "* is the old name, # is a number, ## is a number with a zero: 01, 02. The extension stays.",
                )).weak().size(12.5));
                ui.end_row();
                ui.label(tr("Заменить", "Replace"));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    field(ui, &mut self.rule.find, 165.0);
                    ui.label(tr("на", "with"));
                    field(ui, &mut self.rule.replace, 165.0);
                });
                ui.end_row();
                ui.label(tr("Номера с", "Numbers from"));
                ui.add(egui::DragValue::new(&mut self.rule.start).range(0..=999_999));
                ui.end_row();
            });
            ui.add_space(8.0);
            let error = ui.visuals().error_fg_color;
            let area = ScrollArea::vertical().max_height(230.0).auto_shrink([false, true]);
            area.show_rows(ui, 20.0, self.lines.len(), |ui, rows| {
                for line in &self.lines[rows] {
                    let (rect, _) = ui.allocate_exact_size(egui::Vec2::new(ui.available_width(), 20.0), egui::Sense::hover());
                    let (weak, strong) = (ui.visuals().weak_text_color(), ui.visuals().text_color());
                    let middle = rect.center().x;
                    let put = |x: f32, right: f32, text: &str, color| {
                        crate::app::text(ui, egui::Pos2::new(x, rect.center().y), right, text, 13.0, color);
                    };
                    put(rect.left(), middle - 26.0, &line.old, weak);
                    put(middle - 20.0, middle, "→", weak);
                    match &line.problem {
                        Some(why) => put(middle + 4.0, rect.right(), &format!("{} — {why}", line.new), error),
                        None if line.old == line.new => put(middle + 4.0, rect.right(), &line.new, weak),
                        None => put(middle + 4.0, rect.right(), &line.new, strong),
                    }
                }
            });
            ui.add_space(10.0);
            let ready = self.ready();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(tr("Отмена", "Cancel")).clicked() {
                    answer = Some(Answer::Cancel);
                }
                let button = egui::Button::new(tr("Переименовать всё", "Rename all"));
                let clicked = ui.add_enabled(ready.is_ok(), button).clicked();
                match ready {
                    Ok(list) if clicked => answer = Some(Answer::Rename(list)),
                    Err(why) => _ = ui.label(RichText::new(why).weak()),
                    Ok(_) => {}
                }
            });
        });
        if self.rule != before {
            self.plan();
            ctx.request_repaint();
        }
        if modal.should_close() {
            answer.get_or_insert(Answer::Cancel);
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str], others: &[&str], change: impl FnOnce(&mut Rule)) -> Names {
        let list = items.iter().map(|name| (OsString::from(name), false)).collect();
        let present = items.iter().chain(others).map(|name| (*name).to_owned());
        let mut names = Names::new("C:\\x".into(), list, present);
        change(&mut names.rule);
        names.plan();
        names
    }

    fn new(names: &Names) -> Vec<&str> {
        names.lines.iter().map(|line| line.new.as_str()).collect()
    }

    #[test]
    fn rule_makes_names() {
        let rule = |name: &str, find: &str, replace: &str| {
            Rule { name: name.into(), find: find.into(), replace: replace.into(), start: 1 }
        };
        for (rule, old, is_dir, expected) in [
            (rule("*", "", ""), "а.b.txt", false, "а.b.txt"),
            (rule("Отпуск ##", "", ""), "IMG_1.JPG", false, "Отпуск 07.JPG"),
            (rule("#-*", "img_", ""), "IMG_1.jpg", false, "7-1.jpg"),
            (rule("", "ё", "е"), "Ёлка ёжик", true, "елка ежик"),
            // У папки расширения нет, а у скрытого файла точка в начале — часть имени.
            (rule("* new", "", ""), "v1.2", true, "v1.2 new"),
            (rule("* new", "", ""), ".gitignore", false, ".gitignore new"),
            (rule("####", "", ""), "a", false, "0007"),
        ] {
            assert_eq!(rule.apply(old, is_dir, 7), expected);
        }
    }

    #[test]
    fn mistakes_are_shown_before_renaming() {
        let same = names(&["a.txt", "b.txt"], &[], |r| r.name = "x".into());
        assert!(same.lines.iter().all(|line| line.problem.is_some()) && same.ready().is_err());
        let taken = names(&["a.txt"], &["X.TXT"], |r| r.name = "x".into());
        assert_eq!(taken.lines[0].problem.as_deref(), Some("имя уже занято"));
        for bad in ["a?", "a. "] {
            assert!(names(&["a"], &[], |r| r.name = bad.into()).ready().is_err(), "{bad}");
        }
        assert!(names(&["a.txt"], &[], |_| ()).ready().is_err(), "менять нечего");
        // Только регистр букв: это то же самое имя, и оно никем не занято.
        assert!(names(&["a.txt"], &[], |r| r.name = "A".into()).ready().is_ok());
    }

    #[test]
    fn occupied_names_are_freed_first() {
        // 1→2, 2→3, 3→4: начинать нужно с последнего.
        let chain = names(&["1.txt", "2.txt", "3.txt"], &[], |r| (r.name, r.start) = ("#".into(), 2));
        assert_eq!(new(&chain), ["2.txt", "3.txt", "4.txt"]);
        let order: Vec<_> = chain.ready().unwrap().into_iter().map(|(_, name)| name).collect();
        assert_eq!(order, ["4.txt", "3.txt", "2.txt"]);
        // Поменять местами два имени за один раз нельзя.
        let circle = names(&["2.txt", "1.txt"], &[], |r| r.name = "#".into());
        assert!(circle.lines.iter().all(|line| line.problem.is_none()) && circle.ready().is_err());
    }
}
