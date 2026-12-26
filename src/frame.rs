//! Рамка закреплённой области: висит поверх окон, середина прозрачна для мыши.
//! Рамку можно тянуть за края, а двигать за «ручку» сверху.

use crate::draw::{Theme, colorref};
use crate::util::{WM_FRAME_MOVED, inflate, lparam_xy, post, px, rect, rh, rw};
use crate::win::{self, Handler, Spec};
use std::cell::Cell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

pub struct Frame {
    pub hwnd: Cell<HWND>,
    owner: isize,
    border: i32,
    tab: i32,
    dpi: u32,
    /// Во время записи область нельзя менять.
    recording: Cell<bool>,
    accent: u32,
}

const MIN_SIDE: i32 = 24;

impl Frame {
    pub fn new(area: &RECT, owner: HWND) -> Result<Rc<Frame>> {
        let dpi = crate::util::dpi_at(area);
        let f = Rc::new(Frame {
            hwnd: Cell::new(HWND::default()),
            owner: owner.0 as isize,
            border: px(4, dpi),
            tab: px(14, dpi),
            dpi,
            recording: Cell::new(false),
            accent: Theme::system().accent,
        });
        let hwnd = win::create(
            Spec {
                title: "SuperSnipping",
                style: WS_POPUP,
                ex: WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                rect: f.outer(area),
                owner: None,
                dialog: false,
            },
            f.clone(),
        )?;
        f.hwnd.set(hwnd);
        f.shape(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(f)
    }

    fn outer(&self, area: &RECT) -> RECT {
        let mut r = inflate(area, self.border);
        r.top -= self.tab;
        r
    }

    /// Всё, что занимает рамка вместе с ручкой.
    pub fn bounds(&self) -> RECT {
        win::window_rect(self.hwnd.get())
    }

    /// Прямоугольник экрана внутри рамки.
    pub fn area(&self) -> RECT {
        let mut r = win::window_rect(self.hwnd.get());
        r.top += self.tab;
        inflate(&r, -self.border)
    }

    pub fn set_recording(&self, on: bool) {
        self.recording.set(on);
        win::repaint(self.hwnd.get());
    }

    pub fn show(&self, on: bool) {
        unsafe {
            let _ = ShowWindow(
                self.hwnd.get(),
                if on { SW_SHOWNOACTIVATE } else { SW_HIDE },
            );
        }
    }

    pub fn raise(&self) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd.get(),
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    fn handle(&self, w: i32) -> RECT {
        let hw = px(56, self.dpi).min(w);
        rect((w - hw) / 2, 0, hw, self.tab)
    }

    /// Вырезает из окна середину, чтобы мышь и снимок её не замечали.
    fn shape(&self, hwnd: HWND) {
        let r = win::window_rect(hwnd);
        let (w, h) = (rw(&r), rh(&r));
        let b = self.border;
        let t = self.handle(w);
        unsafe {
            let rgn = CreateRectRgn(0, self.tab, w, h);
            let hole = CreateRectRgn(b, self.tab + b, w - b, h - b);
            let tab = CreateRectRgn(t.left, t.top, t.right, t.bottom);
            CombineRgn(Some(rgn), Some(rgn), Some(hole), RGN_DIFF);
            CombineRgn(Some(rgn), Some(rgn), Some(tab), RGN_OR);
            let _ = DeleteObject(hole.into());
            let _ = DeleteObject(tab.into());
            // Дальше регионом владеет Windows.
            SetWindowRgn(hwnd, Some(rgn), true);
        }
    }

    fn hit(&self, hwnd: HWND, x: i32, y: i32) -> u32 {
        if self.recording.get() {
            return HTCLIENT;
        }
        let r = win::window_rect(hwnd);
        let (x, y) = (x - r.left, y - r.top);
        if y < self.tab {
            return HTCAPTION;
        }
        let near = px(14, self.dpi);
        let (l, rgt) = (x < near, x >= rw(&r) - near);
        let (t, b) = (y < self.tab + near, y >= rh(&r) - near);
        match (l, rgt, t, b) {
            (true, _, true, _) => HTTOPLEFT,
            (_, true, true, _) => HTTOPRIGHT,
            (true, _, _, true) => HTBOTTOMLEFT,
            (_, true, _, true) => HTBOTTOMRIGHT,
            (true, ..) => HTLEFT,
            (_, true, ..) => HTRIGHT,
            (_, _, true, _) => HTTOP,
            _ => HTBOTTOM,
        }
    }
}

impl Handler for Frame {
    fn on(&self, hwnd: HWND, msg: u32, _wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCHITTEST => {
                let (x, y) = lparam_xy(lp);
                Some(LRESULT(self.hit(hwnd, x, y) as isize))
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            // Рамка живёт, пока открыто её окно.
            WM_CLOSE => Some(LRESULT(0)),
            WM_GETMINMAXINFO => {
                let m = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                m.ptMinTrackSize.x = MIN_SIDE + 2 * self.border;
                m.ptMinTrackSize.y = MIN_SIDE + 2 * self.border + self.tab;
                Some(LRESULT(0))
            }
            WM_SIZE => {
                self.shape(hwnd);
                win::repaint(hwnd);
                Some(LRESULT(0))
            }
            WM_WINDOWPOSCHANGED => {
                post(self.owner, WM_FRAME_MOVED, 0, 0);
                None
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                let color = if self.recording.get() {
                    0xe0_2020
                } else {
                    self.accent
                };
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut ps);
                    let br = CreateSolidBrush(colorref(color));
                    FillRect(dc, &ps.rcPaint, br);
                    let _ = DeleteObject(br.into());
                    let _ = EndPaint(hwnd, &ps);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}
