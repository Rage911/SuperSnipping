//! Проигрывает запись в фоновом потоке и отдаёт окну кадры нужного размера.

use crate::app::Job;
use crate::clip::{Clip, Reader};
use crate::shot::Shot;
use crate::util::{WM_FRAME, post};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

enum Cmd {
    Size(i32, i32),
    Play(bool),
    Seek(Duration),
    /// Просьба отдать нынешний кадр в полном размере.
    Full(Sender<Shot>),
}

pub struct Shown {
    /// Кадр в размере окна, без рисунка.
    pub view: Shot,
    pub at: Duration,
}

type Slot = Arc<Mutex<Option<Result<Shown, String>>>>;

pub struct Player {
    tx: Sender<Cmd>,
    latest: Slot,
}

impl Player {
    /// Поток завершается сам, когда `Player` исчезает.
    pub fn start(clip: Arc<Clip>, hwnd: isize, size: (i32, i32)) -> Player {
        let (tx, rx) = channel();
        let latest = Slot::default();
        let slot = latest.clone();
        // Программа не должна закрыться раньше, чем исчезнет временный файл записи.
        let job = Job::start();
        std::thread::spawn(move || {
            let show = |r| {
                *slot.lock().unwrap() = Some(r);
                post(hwnd, WM_FRAME, 0, 0);
            };
            if let Err(e) = run(clip, size, &rx, &show) {
                show(Err(e));
            }
            drop(job);
        });
        Player { tx, latest }
    }

    /// Последний готовый кадр, если он ещё не был показан.
    pub fn take(&self) -> Option<Result<Shown, String>> {
        self.latest.lock().unwrap().take()
    }

    pub fn size(&self, w: i32, h: i32) {
        let _ = self.tx.send(Cmd::Size(w, h));
    }

    pub fn play(&self, on: bool) {
        let _ = self.tx.send(Cmd::Play(on));
    }

    pub fn seek(&self, at: Duration) {
        let _ = self.tx.send(Cmd::Seek(at));
    }

    pub fn full(&self) -> Option<Shot> {
        let (tx, rx) = channel();
        self.tx.send(Cmd::Full(tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(1)).ok()
    }
}

fn run(
    clip: Arc<Clip>,
    mut size: (i32, i32),
    rx: &Receiver<Cmd>,
    show: &dyn Fn(Result<Shown, String>),
) -> Result<(), String> {
    let mut reader = Reader::open(clip.clone())?;
    reader.next()?;
    let mut playing = true;
    // Место на записи: пока она идёт, растёт вместе с часами.
    let mut pos = Duration::ZERO;
    let mut since = Instant::now();
    let send = |reader: &Reader, size: (i32, i32), at| {
        let view = reader.frame().resized(size.0, size.1);
        show(Ok(Shown { view, at }));
    };
    send(&reader, size, pos);
    loop {
        let now = |playing, pos: Duration, since: Instant| {
            if playing { pos + since.elapsed() } else { pos }
        };
        let at = now(playing, pos, since);
        let due = reader.next_at().unwrap_or(clip.length).min(clip.length);
        let wait = if playing {
            due.saturating_sub(at)
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) if !playing => {}
            Err(RecvTimeoutError::Timeout) => {
                let at = now(playing, pos, since);
                if at >= clip.length {
                    reader.seek(Duration::ZERO)?;
                    (pos, since) = (Duration::ZERO, Instant::now());
                    send(&reader, size, pos);
                    continue;
                }
                // Если не успеваем, показываем только последний из просроченных кадров.
                while reader.next_at().is_some_and(|t| t <= at) {
                    if reader.next()?.is_none() {
                        break;
                    }
                }
                send(&reader, size, at);
            }
            Ok(Cmd::Size(w, h)) => {
                size = (w, h);
                send(&reader, size, at);
            }
            Ok(Cmd::Play(on)) => {
                (pos, since, playing) = (at, Instant::now(), on);
                send(&reader, size, at);
            }
            Ok(Cmd::Seek(to)) => {
                // Пока человек тянет ползунок, важна только последняя просьба.
                let mut to = to;
                let mut later = Vec::new();
                while let Ok(c) = rx.try_recv() {
                    match c {
                        Cmd::Seek(t) => to = t,
                        c => later.push(c),
                    }
                }
                let to = to.min(clip.length.saturating_sub(Duration::from_millis(1)));
                reader.seek(to)?;
                (pos, since) = (to, Instant::now());
                for c in later {
                    match c {
                        Cmd::Size(w, h) => size = (w, h),
                        Cmd::Play(on) => playing = on,
                        Cmd::Full(tx) => {
                            let _ = tx.send(reader.frame().clone());
                        }
                        Cmd::Seek(_) => {}
                    }
                }
                send(&reader, size, to);
            }
            Ok(Cmd::Full(tx)) => {
                let _ = tx.send(reader.frame().clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::{clip, picture};

    fn wait(p: &Player) -> Shown {
        for _ in 0..200 {
            if let Some(r) = p.take() {
                return r.unwrap();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no frame")
    }

    #[test]
    fn plays_pauses_and_seeks() {
        let c = clip("player.tmp", 10);
        let p = Player::start(c, 0, (240, 160));
        assert!(wait(&p).view.px == picture(0).px);
        std::thread::sleep(Duration::from_millis(330));
        p.play(false);
        std::thread::sleep(Duration::from_millis(60));
        let s = wait(&p);
        assert!(s.at >= Duration::from_millis(250), "{:?}", s.at);
        assert!(s.view.px == picture((s.at.as_millis() / 100) as i32).px);
        std::thread::sleep(Duration::from_millis(200));
        assert!(p.take().is_none(), "paused player must be silent");
        p.seek(Duration::from_millis(750));
        assert!(wait(&p).view.px == picture(7).px);
        assert!(p.full().unwrap().px == picture(7).px);
        p.size(120, 80);
        assert_eq!(wait(&p).view.w, 120);
        // Дальше запись идёт по кругу.
        p.play(true);
        let again = (0..60).any(|_| wait(&p).at < Duration::from_millis(400));
        assert!(again, "the movie must start over");
    }
}
