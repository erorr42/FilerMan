//! Плавная прокрутка колёсиком: отдельные щелчки колеса сливаются в одно движение.

use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, Vec2};

/// Жёсткость пружины: за 0,2 с проходит почти весь путь щелчка.
const STIFFNESS: f32 = 20.0;

pub struct Wheel {
    /// Точек на один щелчок колеса.
    pub step: f32,
    pub smooth: bool,
    left: Vec2,
    speed: Vec2,
    /// Для egui прокрутка началась и ещё не закончилась.
    moving: bool,
}

impl Wheel {
    pub fn new(step: f32, smooth: bool) -> Self {
        Self { step, smooth, left: Vec2::ZERO, speed: Vec2::ZERO, moving: false }
    }

    /// Заменяет щелчки колеса движением за прошедшее время. Возвращает, нужен ли ещё кадр.
    pub fn apply(&mut self, events: &mut Vec<Event>, dt: f32) -> bool {
        let mut now = Vec2::ZERO;
        events.retain(|event| {
            let Event::MouseWheel { unit: MouseWheelUnit::Line, delta, modifiers, .. } = event else {
                return true;
            };
            if modifiers.ctrl {
                return true;
            }
            let turned = if modifiers.shift { Vec2::new(delta.x + delta.y, 0.0) } else { *delta };
            let way = turned * self.step;
            if !self.smooth || turned.length() < 0.3 {
                // Тачпад и так присылает движение мелкими частями.
                now += way;
            } else {
                for d in 0..2 {
                    // Повернули обратно: прежнее движение сразу забывается.
                    if way[d] * self.left[d] < 0.0 {
                        (self.left[d], self.speed[d]) = (0.0, 0.0);
                    }
                    self.left[d] += way[d];
                }
            }
            false
        });
        for d in 0..2 {
            now[d] += self.advance(d, dt.clamp(0.0, 0.05));
        }
        let going = self.left != Vec2::ZERO;
        let mut send = |phase, delta| {
            events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta,
                phase,
                source: MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            });
        };
        if now != Vec2::ZERO {
            // Внутри начатого движения egui ничего не сглаживает сама.
            if !std::mem::replace(&mut self.moving, true) {
                send(TouchPhase::Start, Vec2::ZERO);
            }
            send(TouchPhase::Move, now);
        } else if self.moving && !going {
            self.moving = false;
            send(TouchPhase::End, Vec2::ZERO);
        }
        self.moving || going
    }

    /// Пружина без колебаний: плавно разгоняется и плавно останавливается точно в конце пути.
    fn advance(&mut self, d: usize, dt: f32) -> f32 {
        let (left, speed) = (self.left[d], self.speed[d]);
        if left == 0.0 {
            return 0.0;
        }
        let bend = speed - STIFFNESS * left;
        let fade = (-STIFFNESS * dt).exp();
        let rest = (left - bend * dt) * fade;
        let rest = if rest * left <= 0.0 || rest.abs() < 0.4 { 0.0 } else { rest };
        self.left[d] = rest;
        self.speed[d] = if rest == 0.0 { 0.0 } else { (speed - STIFFNESS * bend * dt) * fade };
        left - rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notch(y: f32) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, y),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }
    }

    /// Сколько пройдено за каждый кадр; щелчки приходят в указанных кадрах.
    fn run(hertz: f32, notches: &[(usize, f32)], frames: usize) -> Vec<f32> {
        let mut wheel = Wheel::new(84.0, true);
        let step = |frame| {
            let mut events: Vec<_> =
                notches.iter().filter(|(at, _)| *at == frame).map(|(_, y)| notch(*y)).collect();
            wheel.apply(&mut events, 1.0 / hertz);
            let moved = |e: &Event| match e {
                Event::MouseWheel { unit: MouseWheelUnit::Point, delta, .. } => delta.y,
                _ => panic!("{e:?}"),
            };
            events.iter().map(moved).sum()
        };
        (0..frames).map(step).collect()
    }

    #[test]
    fn goes_the_same_way_at_any_refresh_rate() {
        for hertz in [60.0, 75.0, 144.0, 164.0, 240.0, 500.0] {
            let moves = run(hertz, &[(0, -1.0), (3, -1.0)], hertz as usize);
            assert!((moves.iter().sum::<f32>() + 168.0).abs() < 0.01, "{hertz}: {moves:?}");
            assert!(moves.iter().all(|m| *m <= 0.0), "{hertz}: назад не едет");
            let soon = moves[..(hertz * 0.3) as usize].iter().sum::<f32>();
            assert!(soon < -150.0, "{hertz}: за 0,3 с почти всё, а пройдено {soon}");
            assert_eq!(*moves.last().unwrap(), 0.0);
        }
    }

    /// Щелчки 15 раз в секунду должны давать ровное движение, а не 15 толчков.
    #[test]
    fn separate_notches_merge() {
        let notches: Vec<_> = (0..15).map(|i| (i * 11, 1.0)).collect();
        let moves = run(164.0, &notches, 165);
        let steady = &moves[60..150];
        let (least, most) = steady.iter().fold((f32::MAX, 0f32), |(a, b), m| (a.min(*m), b.max(*m)));
        println!("за кадр: от {least} до {most}");
        assert!(most / least < 1.8, "от {least} до {most}");
    }

    #[test]
    fn turning_back_is_instant() {
        let moves = run(164.0, &[(0, -1.0), (1, -1.0), (2, -1.0), (8, 1.0)], 100);
        assert!(moves[7] < 0.0 && moves[8] > 0.0, "{moves:?}");
    }

    #[test]
    fn touchpad_and_zoom_are_left_alone() {
        let mut wheel = Wheel::new(100.0, true);
        let mut events = vec![notch(0.1)];
        assert!(wheel.apply(&mut events, 0.01));
        assert!(events.iter().any(|e| matches!(e, Event::MouseWheel { delta, .. } if delta.y == 10.0)));
        let mut end = vec![];
        assert!(!wheel.apply(&mut end, 0.01));
        assert!(matches!(end[..], [Event::MouseWheel { phase: TouchPhase::End, .. }]));
    }
}
