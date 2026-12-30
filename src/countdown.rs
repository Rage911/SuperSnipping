//! Отсчёт перед отложенным снимком: маленькое окно в углу экрана. Фокус оно не забирает, иначе
//! закрылось бы меню, ради которого снимок и откладывают. Щелчок по нему отменяет снимок.

use crate::app;
use crate::draw::{Canvas, Fonts, Theme};
use crate::util::{dpi_at, intersect, px, rect, work_area};
use crate::win::{self, Handler, Spec};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

const TICK: usize = 1;

pub struct Countdown {
    hwnd: Cell<HWND>,
    end: Instant,
    /// Какое число сейчас на экране.
    shown: Cell<u64>,
    /// Шрифты крупнее обычных: число должно быть видно краем глаза.
    fonts: Fonts,
    theme: Theme,
    dpi: u32,
}

/// Сколько секунд показать: неполная считается целой, поэтому ноль виден только в самом конце.
fn seconds_left(left: Duration) -> u64 {
    left.as_millis().div_ceil(1000) as u64
}

impl Countdown {
    /// Начинает отсчёт на том мониторе, где лежит `near`. Когда он закончится, об этом узнает
    /// `app::counted`.
    pub fn start(near: &RECT, seconds: u32) -> Result<Rc<Countdown>> {
        let dpi = dpi_at(near);
        let c = Rc::new(Countdown {
            hwnd: Cell::new(HWND::default()),
            end: Instant::now() + Duration::from_secs(seconds as u64),
            shown: Cell::new(seconds as u64),
            fonts: Fonts::new(dpi * 3 / 2),
            theme: Theme::system(),
            dpi,
        });
        let (area, gap) = (work_area(near), px(16, dpi));
        let (w, h) = (px(104, dpi), px(48, dpi));
        let place = rect(area.right - w - gap, area.bottom - h - gap, w, h);
        let hwnd = win::create(
            Spec {
                title: "SuperSnipping",
                style: WS_POPUP,
                ex: WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                rect: place,
                owner: None,
                dialog: false,
            },
            c.clone(),
        )?;
        c.hwnd.set(hwnd);
        win::no_animation(hwnd);
        win::round_corners(hwnd);
        unsafe {
            // Число не должно попасть в перевод и запись закреплённой области.
            if app::pinned_area().is_some_and(|a| intersect(&place, &a).is_some()) {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            SetTimer(Some(hwnd), TICK, 50, None);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(c)
    }

    pub fn close(&self) {
        win::destroy(self.hwnd.replace(HWND::default()));
    }

    fn paint(&self, hwnd: HWND) {
        let (w, h) = win::client_size(hwnd);
        let (th, all) = (&self.theme, rect(0, 0, w, h));
        let side = px(40, self.dpi);
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Ok(mut c) = Canvas::new(w, h) {
                c.pix().fill(&all, th.panel);
                let cut = rect(0, 0, side, h);
                c.text("\u{e8c6}", &cut, self.fonts.icon, th.accent, DT_CENTER);
                let number = rect(side, 0, w - 2 * side, h);
                let s = self.shown.get().to_string();
                c.text(&s, &number, self.fonts.ui, th.text, DT_CENTER);
                let cancel = rect(w - side, 0, side, h);
                c.text("\u{e711}", &cancel, self.fonts.icon, th.dim, DT_CENTER);
                c.blit(dc, 0, 0, &all);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

impl Handler for Countdown {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, _lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(hwnd),
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_TIMER if wp.0 == TICK => {
                let left = seconds_left(self.end.saturating_duration_since(Instant::now()));
                if left == 0 {
                    app::counted(true);
                } else if self.shown.replace(left) != left {
                    win::repaint(hwnd);
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_CLOSE => app::counted(false),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
#[test]
fn part_of_a_second_counts_as_a_whole_one() {
    let left = |ms| seconds_left(Duration::from_millis(ms));
    assert_eq!([left(3000), left(2001), left(1), left(0)], [3, 3, 1, 0]);
}
