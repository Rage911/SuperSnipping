//! Экран выделения: показывает замороженный снимок всех мониторов и ждёт, пока выделят область.

use crate::app::Mode;
use crate::capture::{grab, virtual_screen};
use crate::draw::{Canvas, Fonts, Theme, colorref, text_width};
use crate::i18n::{T, t};
use crate::shot::Shot;
use crate::util::*;
use crate::win::{self, Handler, Spec};
use std::cell::Cell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

const ESC_HOTKEY: i32 = 1;
const ENTER_HOTKEY: i32 = 2;

struct Overlay {
    mode: Mode,
    /// Левый верхний угол виртуального экрана.
    origin: (i32, i32),
    bright: Canvas,
    dim: Canvas,
    hint: Canvas,
    hint_rect: RECT,
    fonts: Fonts,
    dpi: u32,
    start: Cell<Option<(i32, i32)>>,
    sel: Cell<RECT>,
    was_active: Cell<bool>,
    closed: Cell<bool>,
}

thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
}

pub fn is_open() -> bool {
    OPEN.get()
}

/// Снимает экран и открывает выделение. Результат уходит в `app::captured`.
pub fn open(mode: Mode) -> Result<()> {
    if OPEN.replace(true) {
        return Ok(());
    }
    let res = open_inner(mode);
    if res.is_err() {
        OPEN.set(false);
    }
    res
}

fn open_inner(mode: Mode) -> Result<()> {
    let vs = virtual_screen();
    let bright = grab(&vs)?;
    let dim = bright.dimmed()?;
    let (cx, cy) = cursor();
    let mon = monitor_at(cx, cy);
    let dpi = dpi_at(&mon);
    let fonts = Fonts::new(dpi);
    let (hint, hint_rect) = make_hint(mode, &fonts, dpi, &mon, &vs)?;
    let o = Rc::new(Overlay {
        mode,
        origin: (vs.left, vs.top),
        bright,
        dim,
        hint,
        hint_rect,
        fonts,
        dpi,
        start: Cell::new(None),
        sel: Cell::new(RECT::default()),
        was_active: Cell::new(false),
        closed: Cell::new(false),
    });
    let hwnd = win::create(
        Spec {
            title: "SuperSnipping",
            style: WS_POPUP,
            ex: WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            rect: vs,
            owner: None,
            dialog: false,
        },
        o,
    )?;
    win::no_animation(hwnd);
    unsafe {
        // Клавиши должны работать, даже если Windows не отдаст нам фокус: пока в другой программе
        // открыто меню, она его не отдаёт, и Enter выполнил бы команду из этого меню.
        for (id, key) in [(ESC_HOTKEY, VK_ESCAPE), (ENTER_HOTKEY, VK_RETURN)] {
            let _ = RegisterHotKey(Some(hwnd), id, MOD_NOREPEAT, key.0 as u32);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        // Пустое движение мыши даёт право вывести своё окно вперёд.
        let nudge = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_MOVE,
                    ..Default::default()
                },
            },
        };
        SendInput(&[nudge], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
    }
    Ok(())
}

fn make_hint(mode: Mode, fonts: &Fonts, dpi: u32, mon: &RECT, vs: &RECT) -> Result<(Canvas, RECT)> {
    let text = t(match mode {
        Mode::Snip => T::HintSnip,
        Mode::Translate => T::HintTranslate,
        Mode::Pin => T::HintPin,
    });
    let th = Theme::system();
    let (w, h) = (text_width(text, fonts.ui) + px(28, dpi), px(34, dpi));
    let mut c = Canvas::new(w, h)?;
    c.pix().fill(&rect(0, 0, w, h), th.panel);
    c.text(text, &rect(0, 0, w, h), fonts.ui, th.text, DT_CENTER);
    let x = mon.left - vs.left + (rw(mon) - w) / 2;
    let y = mon.top - vs.top + px(16, dpi);
    Ok((c, rect(x, y, w, h)))
}

impl Overlay {
    fn selection(&self, x: i32, y: i32) -> RECT {
        let (sx, sy) = self.start.get().unwrap_or((x, y));
        RECT {
            left: sx.min(x),
            top: sy.min(y),
            right: sx.max(x) + 1,
            bottom: sy.max(y) + 1,
        }
    }

    /// Подпись с размером области.
    fn label_rect(&self, sel: &RECT) -> RECT {
        let (w, h) = (px(92, self.dpi), px(22, self.dpi));
        let y = if sel.top >= h + px(8, self.dpi) {
            sel.top - h - px(4, self.dpi)
        } else {
            sel.top + px(4, self.dpi)
        };
        rect(sel.left.min(self.bright.w - w).max(0), y, w, h)
    }

    fn dirty(&self, sel: &RECT) -> RECT {
        union(&inflate(sel, 3), &inflate(&self.label_rect(sel), 1))
    }

    fn paint(&self, hwnd: HWND) {
        // Каждый пиксель рисуется ровно один раз, поэтому мерцания нет.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let once = |r: &RECT| {
                ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom);
            };
            if self.start.get().is_none() {
                let r = &self.hint_rect;
                self.hint.blit(dc, r.left, r.top, &rect(0, 0, rw(r), rh(r)));
                once(r);
            } else {
                let sel = self.sel.get();
                let l = self.label_rect(&sel);
                if let Ok(mut c) = Canvas::new(rw(&l), rh(&l)) {
                    let all = rect(0, 0, c.w, c.h);
                    c.pix().fill(&all, 0x202020);
                    let s = format!("{} × {}", rw(&sel), rh(&sel));
                    c.text(&s, &all, self.fonts.ui, 0xffffff, DT_CENTER);
                    c.blit(dc, l.left, l.top, &all);
                    once(&l);
                }
                let br = CreateSolidBrush(colorref(0xffffff));
                let o = inflate(&sel, 1);
                for side in [
                    rect(o.left, o.top, rw(&o), 1),
                    rect(o.left, o.bottom - 1, rw(&o), 1),
                    rect(o.left, o.top, 1, rh(&o)),
                    rect(o.right - 1, o.top, 1, rh(&o)),
                ] {
                    FillRect(dc, &side, br);
                    once(&side);
                }
                let _ = DeleteObject(br.into());
                self.bright.blit(dc, sel.left, sel.top, &sel);
                once(&sel);
            }
            let p = ps.rcPaint;
            self.dim.blit(dc, p.left, p.top, &p);
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn track(&self, hwnd: HWND, x: i32, y: i32) {
        if self.start.get().is_none() {
            return;
        }
        let new = self.selection(x, y);
        let old = self.sel.replace(new);
        if new != old {
            let d = union(&self.dirty(&old), &self.dirty(&new));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), Some(&d), false);
                let _ = UpdateWindow(hwnd);
            }
        }
    }

    /// Отменяет выделение. `back` возвращает фокус туда, где он был до снимка.
    fn cancel(&self, hwnd: HWND, back: bool) {
        if !self.closed.get() {
            self.close(hwnd);
            crate::app::cancelled(back);
        }
    }

    fn close(&self, hwnd: HWND) {
        if self.closed.replace(true) {
            return;
        }
        unsafe {
            for id in [ESC_HOTKEY, ENTER_HOTKEY] {
                let _ = UnregisterHotKey(Some(hwnd), id);
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        OPEN.set(false);
        win::destroy(hwnd);
    }

    /// Снимает целиком монитор, на котором мышь.
    fn finish_all(&self, hwnd: HWND) {
        let (cx, cy) = cursor();
        let mut m = monitor_at(cx, cy);
        m.left -= self.origin.0;
        m.right -= self.origin.0;
        m.top -= self.origin.1;
        m.bottom -= self.origin.1;
        self.finish(hwnd, &m);
    }

    fn finish(&self, hwnd: HWND, sel: &RECT) {
        let shot: Option<Shot> = self.bright.crop(sel);
        let mode = self.mode;
        let (ox, oy) = self.origin;
        self.close(hwnd);
        if let Some(shot) = shot {
            let at = rect(sel.left + ox, sel.top + oy, shot.w, shot.h);
            crate::app::captured(mode, at, shot);
        } else {
            crate::app::cancelled(true);
        }
    }
}

impl Handler for Overlay {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = lparam_xy(lp);
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(hwnd),
            WM_SETCURSOR => unsafe {
                SetCursor(LoadCursorW(None, IDC_CROSS).ok());
                return Some(LRESULT(1));
            },
            // Второе нажатие подряд Windows присылает как двойной щелчок.
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.start.set(Some((x, y)));
                self.sel.set(self.selection(x, y));
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), Some(&self.hint_rect), false);
                    let _ = InvalidateRect(Some(hwnd), Some(&self.dirty(&self.sel.get())), false);
                }
            }
            WM_MOUSEMOVE => self.track(hwnd, x, y),
            WM_LBUTTONUP if self.start.get().is_some() => {
                let sel = self.selection(x, y);
                unsafe {
                    let _ = ReleaseCapture();
                }
                // Случайный щелчок без движения не считаем выделением.
                if rw(&sel) < 5 && rh(&sel) < 5 {
                    self.start.set(None);
                    win::repaint(hwnd);
                } else {
                    self.finish(hwnd, &sel);
                }
            }
            WM_HOTKEY if wp.0 == ENTER_HOTKEY as usize => self.finish_all(hwnd),
            WM_RBUTTONUP | WM_HOTKEY | WM_CLOSE => self.cancel(hwnd, true),
            WM_DESTROY => {
                OPEN.set(false);
                // Окно закрыли в обход нас: главное окно не должно остаться спрятанным.
                if !self.closed.replace(true) {
                    crate::app::cancelled(false);
                }
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => self.cancel(hwnd, true),
            WM_KEYDOWN if wp.0 == VK_RETURN.0 as usize => self.finish_all(hwnd),
            WM_ACTIVATE => {
                if wp.0 & 0xffff != 0 {
                    self.was_active.set(true);
                } else if self.was_active.get() {
                    // Поверх открылось другое окно: не оставляем экран замороженным.
                    self.cancel(hwnd, false);
                }
            }
            // Подключили или отключили монитор.
            WM_DISPLAYCHANGE => self.cancel(hwnd, true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
