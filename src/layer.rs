//! Прозрачный слой с переводом поверх закреплённой области. Виден человеку, но не снимкам:
//! иначе программа читала бы собственный перевод. Щелчки проходят сквозь него.

use crate::draw::Canvas;
use crate::live::View;
use crate::util::{inside, rect, rh, rw};
use crate::win::{self, Handler, Spec};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

pub struct Layer {
    hwnd: Cell<HWND>,
    canvas: RefCell<Option<Canvas>>,
    shown: Cell<bool>,
}

impl Layer {
    pub fn new() -> Result<Rc<Layer>> {
        let l = Rc::new(Layer {
            hwnd: Cell::new(HWND::default()),
            canvas: RefCell::default(),
            shown: Cell::new(false),
        });
        let hwnd = win::create(
            Spec {
                title: "SuperSnipping",
                style: WS_POPUP,
                ex: WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                rect: rect(0, 0, 1, 1),
                owner: None,
                dialog: false,
            },
            l.clone(),
        )?;
        l.hwnd.set(hwnd);
        unsafe {
            // Без этого слой попадал бы в собственные снимки, и показывать его нельзя.
            if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                win::destroy(hwnd);
                return Err(e);
            }
        }
        Ok(l)
    }

    /// Показывает кадр на его месте экрана. Слой лежит под окном `under`, иначе перевод закрыл бы
    /// его кнопки.
    pub fn show(&self, v: &View, under: HWND) {
        let (w, h) = (rw(&v.area), rh(&v.area));
        let mut slot = self.canvas.borrow_mut();
        if slot.as_ref().is_none_or(|c| (c.w, c.h) != (w, h)) {
            *slot = Canvas::new(w, h).ok();
        }
        let Some(c) = slot.as_mut() else { return };
        // Windows ждёт цвета, уже умноженные на непрозрачность.
        let px = c.pixels_mut().chunks_exact_mut(4);
        for ((d, s), a) in px.zip(v.picture.px.chunks_exact(4)).zip(&*v.mask) {
            let a = *a as u32;
            for k in 0..3 {
                d[k] = (s[k] as u32 * a / 255) as u8;
            }
            d[3] = a as u8;
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let hwnd = self.hwnd.get();
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT {
                    x: v.area.left,
                    y: v.area.top,
                }),
                Some(&SIZE { cx: w, cy: h }),
                Some(c.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !self.shown.replace(true) {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                win::raise(hwnd);
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                let _ = SetWindowPos(hwnd, Some(under), 0, 0, 0, 0, flags);
            }
        }
    }

    /// Игра на весь экран бывает и сама поверх всех окон. Если она накрыла слой, поднимает его,
    /// а следом свои окна `own`.
    pub fn keep_above(&self, area: &RECT, own: &[HWND]) {
        if !self.shown.get() {
            return;
        }
        let (x, y) = ((area.left + area.right) / 2, (area.top + area.bottom) / 2);
        let mut h = self.hwnd.get();
        let mut covered = false;
        // Окон выше обычно единицы; предел нужен, если порядок меняется прямо сейчас.
        for _ in 0..300 {
            let Ok(next) = (unsafe { GetWindow(h, GW_HWNDPREV) }) else {
                break;
            };
            h = next;
            let through = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_TRANSPARENT.0;
            // Другие окна самой программы вправе лежать над переводом.
            if through == 0
                && !win::is_ours(h)
                && win::is_seen(h)
                && inside(&win::window_rect(h), x, y)
            {
                covered = true;
                break;
            }
        }
        if covered {
            win::raise(self.hwnd.get());
            own.iter()
                .filter(|h| win::is_seen(**h))
                .for_each(|h| win::raise(*h));
        }
    }

    pub fn hide(&self) {
        if self.shown.replace(false) {
            unsafe {
                let _ = ShowWindow(self.hwnd.get(), SW_HIDE);
            }
        }
    }

    pub fn close(&self) {
        win::destroy(self.hwnd.get());
    }
}

impl Handler for Layer {
    fn on(&self, _hwnd: HWND, msg: u32, _wp: WPARAM, _lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_CLOSE | WM_ERASEBKGND => Some(LRESULT(0)),
            // Проверочная сборка умеет показать слой снимку экрана, иначе его не увидеть со стороны.
            #[cfg(debug_assertions)]
            0x8060 => {
                let _ = unsafe {
                    SetWindowDisplayAffinity(_hwnd, WINDOW_DISPLAY_AFFINITY(_wp.0 as u32))
                };
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

/// Кладёт перевод поверх снятого кадра: сам слой в запись и снимки не попадает.
pub fn cover(px: &mut [u8], area: &RECT, v: &View) {
    // Область успели передвинуть: перевод относится к другому месту.
    if (area.left, area.top, area.right, area.bottom)
        != (v.area.left, v.area.top, v.area.right, v.area.bottom)
    {
        return;
    }
    for ((d, s), a) in px
        .chunks_exact_mut(4)
        .zip(v.picture.px.chunks_exact(4))
        .zip(&*v.mask)
        .filter(|p| *p.1 > 0)
    {
        let a = *a as u32;
        for k in 0..3 {
            d[k] = ((s[k] as u32 * a + d[k] as u32 * (255 - a) + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shot::Shot;
    use std::sync::Arc;

    #[test]
    fn translation_is_put_over_the_recorded_frame() {
        let v = View {
            area: rect(5, 5, 3, 1),
            picture: Shot::new(3, 1, vec![200; 12]),
            mask: Arc::new(vec![0, 255, 51]),
        };
        let mut px = vec![100u8; 12];
        cover(&mut px, &rect(5, 5, 3, 1), &v);
        assert_eq!((px[0], px[4], px[8]), (100, 200, 120));
        let mut px = vec![100u8; 12];
        cover(&mut px, &rect(6, 5, 3, 1), &v);
        assert_eq!(px, vec![100; 12]);
    }
}
