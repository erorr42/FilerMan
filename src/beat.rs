//! Такт монитора: кадр начинается сразу после обновления экрана, на любой частоте.

use std::ptr::null;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMHDC, D3DKMT_WAITFORVERTICALBLANKEVENT,
    D3DKMTCloseAdapter, D3DKMTOpenAdapterFromHdc, D3DKMTWaitForVerticalBlankEvent,
};
use windows_sys::Win32::Graphics::Gdi::{CreateDCW, DeleteDC};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};

struct State {
    wanted: bool,
    /// Имя экрана вида `\\.\DISPLAY1`; `Some` — экран сменился.
    screen: Option<String>,
    frame: Duration,
}

pub struct Beat(Arc<(Mutex<State>, Condvar)>);

impl Beat {
    /// `tick` вызывается из отдельного потока один раз на каждую просьбу.
    pub fn start(tick: impl Fn() + Send + 'static) -> Self {
        let state = State { wanted: false, screen: None, frame: frame_time(None) };
        let shared = Arc::new((Mutex::new(state), Condvar::new()));
        let inner = Arc::clone(&shared);
        std::thread::spawn(move || {
            // SAFETY: псевдодескриптор своего потока действителен всегда. Поток почти всё время
            // спит, но проснуться должен вовремя.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            let mut screen = None;
            let mut last = Instant::now();
            loop {
                let (changed, frame) = {
                    let Ok(state) = inner.0.lock() else { return };
                    let Ok(mut state) = inner.1.wait_while(state, |s| !s.wanted) else { return };
                    state.wanted = false;
                    (state.screen.take(), state.frame)
                };
                if let Some(name) = changed {
                    screen = Screen::open(&name);
                }
                // Экран может быть выключен или недоступен (удалённый рабочий стол): тогда по часам.
                if !screen.as_ref().is_some_and(Screen::wait) || last.elapsed() < frame / 4 {
                    std::thread::sleep(frame.saturating_sub(last.elapsed()));
                }
                last = Instant::now();
                tick();
            }
        });
        Self(shared)
    }

    pub fn ask(&self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.wanted = true;
            self.0.1.notify_one();
        }
    }

    pub fn follow(&self, screen: Option<String>, refresh_millihertz: Option<u32>) {
        if let Ok(mut state) = self.0.0.lock() {
            state.frame = frame_time(refresh_millihertz);
            state.screen = screen;
        }
    }
}

pub fn frame_time(refresh_millihertz: Option<u32>) -> Duration {
    let refresh = refresh_millihertz.filter(|r| *r > 1000).unwrap_or(60_000);
    Duration::from_secs_f64(1000.0 / f64::from(refresh))
}

struct Screen(D3DKMT_WAITFORVERTICALBLANKEVENT);

impl Screen {
    fn open(name: &str) -> Option<Self> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: имя завершено нулём, контекст удаляется здесь же, структура верного вида.
        unsafe {
            let dc = CreateDCW(name.as_ptr(), name.as_ptr(), null(), null());
            if dc.is_null() {
                return None;
            }
            let mut open = D3DKMT_OPENADAPTERFROMHDC { hDc: dc, ..Default::default() };
            let status = D3DKMTOpenAdapterFromHdc(&mut open);
            DeleteDC(dc);
            (status >= 0).then_some(Self(D3DKMT_WAITFORVERTICALBLANKEVENT {
                hAdapter: open.hAdapter,
                hDevice: 0,
                VidPnSourceId: open.VidPnSourceId,
            }))
        }
    }

    /// Ждёт начала следующего обновления экрана.
    fn wait(&self) -> bool {
        // SAFETY: видеокарта открыта, пока живёт структура.
        unsafe { D3DKMTWaitForVerticalBlankEvent(&self.0) >= 0 }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: закрываем то, что открыли.
        unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.0.hAdapter }) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn frame_lasts_as_long_as_the_screen_shows_it() {
        for hertz in [60, 75, 120, 144, 164, 165, 240, 360, 500] {
            let time = frame_time(Some(hertz * 1000)).as_secs_f64();
            assert!((time * f64::from(hertz) - 1.0).abs() < 1e-6);
        }
        assert_eq!(frame_time(None), frame_time(Some(60_000)));
        assert_eq!(frame_time(Some(0)), frame_time(None));
    }

    /// Без экрана такт идёт по часам и не останавливается.
    #[test]
    fn beats_without_a_screen() {
        let (send, receive) = channel();
        let beat = Beat::start(move || _ = send.send(()));
        beat.follow(Some("нет такого экрана".into()), Some(200_000));
        for _ in 0..5 {
            beat.ask();
            receive.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(receive.recv_timeout(Duration::from_millis(50)).is_err(), "такт без просьбы");
    }
}
