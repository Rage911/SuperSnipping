//! Главное окно: кнопки, последний снимок и рисование на нём.

use crate::animate::{Scene, Style};
use crate::app::{self, Followed, Gif, Mode, Saved, Target};
use crate::clip::Clip;
use crate::config::{Drawing, Way};
use crate::draw::{Canvas, Color, Fonts, Pix, Theme, colorref};
use crate::edit::{Mark, Tool, compose};
use crate::i18n::{T, t, tf};
use crate::player::Player;
use crate::shot::Shot;
use crate::strip::{Btn, Face, HEIGHT, Strip, popup};
use crate::translate::Placed;
use crate::util::*;
use crate::win::{self, Handler, Spec};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::Dialogs::{
    CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

const NEW: u16 = 1;
const SNIP_TRANSLATE: u16 = 2;
const SNIP_PIN: u16 = 3;
const SETTINGS: u16 = 4;
const TRANSLATE: u16 = 5;
const TEXT: u16 = 6;
const COPY: u16 = 7;
const SAVE: u16 = 8;
const PIN: u16 = 9;
const UNDO: u16 = 10;
const REDO: u16 = 11;
const ANIMATE: u16 = 14;
const FOLDER: u16 = 15;
const SAVE_GIF: u16 = 16;
const STICK: u16 = 17;
const NEON: u16 = 12;
const OWN_COLOR: u16 = 13;
/// Стрелки рядом с кнопками: снимок с задержкой и где показывать перевод.
const NEW_LATER: u16 = 19;
const WAYS: u16 = 20;
const TOOLS: u16 = 30;
const COLORS: u16 = 40;

/// На сколько секунд можно отложить снимок.
const DELAYS: [u32; 3] = [3, 5, 10];

const TOOL_LIST: [(Tool, Face, T); 5] = [
    (Tool::Arrow, Face::Arrow, T::Arrow),
    (Tool::Rect, Face::Frame, T::Rectangle),
    (Tool::Oval, Face::Oval, T::Oval),
    (Tool::Pen, Face::Icon('\u{e70f}'), T::Pen),
    (Tool::Marker, Face::Icon('\u{e7e6}'), T::Highlighter),
];
/// Наборы цветов: обычный, неоновый, маркер.
const SETS: [[Color; 5]; 3] = [
    [0xe8_1123, 0xff_b900, 0x10_893e, 0x00_78d4, 0x1b_1b1b],
    [0xff_2bd6, 0x00_e5ff, 0x39_ff14, 0xff_e600, 0xff_5f1f],
    [0xff_f200, 0x7c_f57c, 0x7c_d8ff, 0xff_a6dc, 0xff_c266],
];

const STATUS: i32 = 28;
/// Полоса времени под записью.
const BAR: i32 = 34;
const PAD: i32 = 12;
const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
/// Повторная попытка положить снимок в занятый буфер обмена.
const RETRY: usize = 1;
/// Кадры анимации, которая проигрывается в окне.
const PLAY: usize = 2;
const PLAY_MS: u32 = 40;
/// Сколько раз показать анимацию.
const LOOPS: u32 = 3;

struct Pic {
    /// Где снимок был на экране.
    at: RECT,
    orig: Shot,
    /// Снимок со всеми готовыми пометками.
    base: Shot,
    saved: Option<Saved>,
    /// Снимок до перевода, пока вместо него показан перевод. У перевода свой файл.
    plain: Option<Shot>,
    saved_in_place: Option<Saved>,
}

impl Pic {
    fn new(at: RECT, orig: Shot, saved: Option<Saved>) -> Pic {
        Pic {
            at,
            base: orig.clone(),
            orig,
            saved,
            plain: None,
            saved_in_place: None,
        }
    }

    /// Файл того, что сейчас показано.
    fn file(&self) -> Option<&Saved> {
        match self.plain {
            Some(_) => self.saved_in_place.as_ref(),
            None => self.saved.as_ref(),
        }
    }
}

/// Снимок в размере окна. Начатая пометка и анимация рисуются только здесь,
/// поэтому скорость не зависит от размера самого снимка.
struct View {
    canvas: Canvas,
    base: Shot,
}

impl View {
    fn paste(&mut self, from: &Shot, r: &RECT) {
        paste(&mut self.canvas, from, r);
    }

    /// Показывает готовый снимок без начатой пометки.
    fn show_base(&mut self, r: &RECT) {
        paste(&mut self.canvas, &self.base, r);
    }
}

fn paste(to: &mut Canvas, from: &Shot, r: &RECT) {
    let w = to.w;
    let dst = to.pixels_mut();
    for y in r.top..r.bottom {
        let a = ((y * w + r.left) * 4) as usize;
        let b = ((y * w + r.right) * 4) as usize;
        dst[a..b].copy_from_slice(&from.px[a..b]);
    }
}

/// Запись экрана, открытая в окне.
struct Movie {
    clip: Arc<Clip>,
    player: Player,
    /// Нынешний кадр в размере вида, без рисунка.
    raw: Option<Shot>,
    /// Место на записи и когда его узнали.
    at: Duration,
    since: Instant,
    paused: bool,
    /// Остановили сами на время рисования или пока окно свёрнуто; потом продолжим.
    held: bool,
}

impl Movie {
    fn now(&self) -> Duration {
        let run = if self.paused || self.held {
            Duration::ZERO
        } else {
            self.since.elapsed()
        };
        (self.at + run).min(self.clip.length)
    }
}

/// Точка на конце пометки: номер пометки, номер конца, место в виде и прилипла ли она.
type Dot = (u64, usize, (f32, f32), bool);

/// Анимация, которая сейчас проигрывается.
struct Playing {
    scene: Scene,
    /// Снимок без пометок.
    clean: Shot,
    style: Style,
    start: Instant,
}

pub struct Home {
    me: Weak<Home>,
    hwnd: Cell<HWND>,
    top: Strip,
    tools: Strip,
    fonts: RefCell<Fonts>,
    theme: Theme,
    dpi: Cell<u32>,
    min_w: Cell<i32>,
    pic: RefCell<Option<Pic>>,
    /// Снимок, уменьшенный под размер окна, и его место в окне.
    view: RefCell<Option<View>>,
    view_at: Cell<RECT>,
    marks: RefCell<Vec<Mark>>,
    undone: RefCell<Vec<Mark>>,
    current: RefCell<Option<Mark>>,
    drawing: RefCell<Drawing>,
    status: RefCell<(String, bool)>,
    /// Есть пометки, которых ещё нет в автосохранённом файле.
    changed: Cell<bool>,
    /// Буфер обмена был занят: в нём ещё нет последних пометок.
    stale: Cell<bool>,
    playing: RefCell<Option<Playing>>,
    /// Номер рисунка: растёт с каждым изменением.
    version: Cell<u32>,
    /// Снимок пришёл в свёрнутое окно: размер подберём, когда оно развернётся.
    refit: Cell<bool>,
    /// Готовый GIF этого рисунка.
    gif: RefCell<Option<Gif>>,
    /// GIF сейчас пишется.
    making: Cell<bool>,
    /// Отменяет запись GIF, начатую последней.
    cancel: RefCell<Arc<AtomicBool>>,
    /// Файл анимации этого снимка в папке, если включено автосохранение.
    slot: RefCell<Saved>,
    movie: RefCell<Option<Movie>>,
    /// Мышь над видом; точка под ней.
    over: Cell<bool>,
    dot: Cell<Option<(u64, usize)>>,
    /// Окно спрятали сами: на его месте открыто окно закреплённой области.
    stepped_aside: Cell<bool>,
    /// Тянут ползунок времени.
    seeking: Cell<bool>,
    /// Сколько элементов сейчас ищется; пока ищутся, запись не собираем.
    searching: Cell<u32>,
    /// Что ещё сказать, когда запись будет готова: предел длины, стрелке не за что держаться.
    remark: Cell<Option<T>>,
    search: RefCell<Arc<AtomicBool>>,
    /// Кнопка «Перевод» зажата: этот снимок показан с переводом.
    translated: Cell<bool>,
    /// На этом снимке перевод не получился.
    failed: Cell<bool>,
    /// На какой язык переводили этот снимок.
    place_to: Cell<&'static str>,
    /// Последний заказ на перевод прямо на снимке и его отмена.
    place_job: Cell<u32>,
    place_cancel: RefCell<Arc<AtomicBool>>,
    /// Окно закрыто: загружать модель больше не для кого.
    gone: Arc<AtomicBool>,
    /// Загрузку модели для нынешнего заказа разрешили.
    place_approved: Cell<bool>,
    /// Вопрос о загрузке на экране или ждёт, пока закончат выделять новый снимок.
    asking: Cell<bool>,
    question: RefCell<Option<String>>,
    /// Вопросы, на которые ответили «нет»: при следующем снимке второй раз не задаём.
    refused: RefCell<Vec<String>>,
    /// Что было в буфере обмена, когда программа последний раз его меняла.
    copied: Cell<Option<u32>>,
    /// Перевод этого снимка попросили кнопкой, и в буфер обмена он попадёт в любом случае.
    wanted: Cell<bool>,
    /// Файл анимации того варианта снимка, который сейчас не показан.
    other_slot: RefCell<Saved>,
}

impl Home {
    /// Создаёт окно, но пока не показывает его.
    pub fn open(pos: Option<(i32, i32)>) -> Result<Rc<Home>> {
        let (cx, cy) = pos.unwrap_or_else(cursor);
        let mon = monitor_at(cx, cy);
        let dpi = dpi_at(&mon);
        let theme = Theme::system();
        let h = Rc::new_cyclic(|me| Home {
            me: me.clone(),
            hwnd: Cell::new(HWND::default()),
            top: Strip::new(),
            tools: Strip::new(),
            fonts: RefCell::new(Fonts::new(dpi)),
            theme,
            dpi: Cell::new(dpi),
            min_w: Cell::new(0),
            pic: RefCell::default(),
            view: RefCell::default(),
            view_at: Cell::default(),
            marks: RefCell::default(),
            undone: RefCell::default(),
            current: RefCell::default(),
            drawing: RefCell::new(app::cfg().drawing.clone()),
            status: RefCell::new((t(T::HomeHint).into(), false)),
            changed: Cell::new(false),
            stale: Cell::new(false),
            playing: RefCell::default(),
            version: Cell::new(0),
            refit: Cell::new(false),
            gif: RefCell::default(),
            making: Cell::new(false),
            cancel: RefCell::default(),
            slot: RefCell::default(),
            movie: RefCell::default(),
            over: Cell::new(false),
            dot: Cell::new(None),
            stepped_aside: Cell::new(false),
            seeking: Cell::new(false),
            searching: Cell::new(0),
            remark: Cell::new(None),
            search: RefCell::default(),
            translated: Cell::new(false),
            failed: Cell::new(false),
            place_to: Cell::new(""),
            place_job: Cell::new(0),
            place_cancel: RefCell::default(),
            gone: Arc::default(),
            place_approved: Cell::new(false),
            asking: Cell::new(false),
            question: RefCell::default(),
            refused: RefCell::default(),
            copied: Cell::new(None),
            wanted: Cell::new(false),
            other_slot: RefCell::default(),
        });
        let hwnd = win::create(
            Spec {
                title: "SuperSnipping",
                style: STYLE,
                ex: WINDOW_EX_STYLE(0),
                rect: rect(mon.left, mon.top, 100, 100),
                owner: None,
                dialog: false,
            },
            h.clone(),
        )?;
        h.hwnd.set(hwnd);
        win::dark_title(hwnd, theme.dark);
        h.buttons();
        let (w, hh) = h.outer(h.min_w.get(), h.header() + px(STATUS, dpi));
        let wa = work_area(&mon);
        let (x, y) = pos.unwrap_or((wa.left + (rw(&wa) - w) / 2, wa.top + (rh(&wa) - hh) / 3));
        h.place(x, y, w, hh);
        Ok(h)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    // ---- Размер и место ----

    fn header(&self) -> i32 {
        let rows = if self.pic.borrow().is_some() { 2 } else { 1 };
        px(HEIGHT * rows, self.dpi.get())
    }

    /// Высота всего, что лежит под снимком.
    fn footer(&self) -> i32 {
        let bar = if self.is_movie() { BAR } else { 0 };
        px(STATUS + bar, self.dpi.get())
    }

    fn is_movie(&self) -> bool {
        self.movie.borrow().is_some()
    }

    /// Размер окна вместе с рамкой и заголовком.
    fn outer(&self, w: i32, h: i32) -> (i32, i32) {
        let mut r = rect(0, 0, w, h);
        unsafe {
            let _ =
                AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), self.dpi.get());
        }
        (rw(&r), rh(&r))
    }

    /// Ставит окно так, чтобы оно целиком помещалось на экране.
    fn place(&self, x: i32, y: i32, w: i32, h: i32) {
        let wa = work_area(&rect(x, y, w, h));
        let (w, h) = (w.min(rw(&wa)), h.min(rh(&wa)));
        let x = x.clamp(wa.left, wa.right - w);
        let y = y.clamp(wa.top, wa.bottom - h);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd.get(),
                None,
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Подгоняет окно под снимок. Развёрнутое на весь экран окно не трогает.
    fn fit(&self) {
        let hwnd = self.hwnd.get();
        if unsafe { IsZoomed(hwnd) }.as_bool() {
            return;
        }
        let Some((iw, ih)) = self.pic.borrow().as_ref().map(|p| (p.orig.w, p.orig.h)) else {
            return;
        };
        let dpi = self.dpi.get();
        let r = normal_rect(hwnd);
        let wa = work_area(&r);
        let (pad, bars) = (2 * px(PAD, dpi), self.header() + self.footer());
        let (fw, fh) = self.outer(0, 0);
        let max_w = (rw(&wa) * 85 / 100 - fw - pad).max(1);
        let max_h = (rh(&wa) * 85 / 100 - fh - pad - bars).max(1);
        let k = (max_w as f64 / iw as f64)
            .min(max_h as f64 / ih as f64)
            .min(1.0);
        let (vw, vh) = ((iw as f64 * k).ceil() as i32, (ih as f64 * k).ceil() as i32);
        let (w, h) = self.outer((vw + pad).max(self.min_w.get()), vh + pad + bars);
        self.place(r.left, r.top, w, h);
    }

    /// Пересчитывает уменьшенную копию снимка под нынешний размер окна.
    fn layout(&self) {
        let dpi = self.dpi.get();
        let (cw, ch) = win::client_size(self.hwnd.get());
        let (top, pad) = (self.header(), px(PAD, dpi));
        let area = RECT {
            left: pad,
            top: top + pad,
            right: cw - pad,
            bottom: ch - self.footer() - pad,
        };
        {
            let pic = self.pic.borrow();
            let mut view = self.view.borrow_mut();
            *view = None;
            self.view_at.set(RECT::default());
            if let Some(p) = &*pic
                && rw(&area) > 0
                && rh(&area) > 0
            {
                let (iw, ih) = (p.base.w as f64, p.base.h as f64);
                let k = (rw(&area) as f64 / iw).min(rh(&area) as f64 / ih).min(1.0);
                let w = ((iw * k).round() as i32).max(1);
                let h = ((ih * k).round() as i32).max(1);
                let x = area.left + (rw(&area) - w) / 2;
                let y = area.top + (rh(&area) - h) / 2;
                if let Ok(canvas) = Canvas::new(w, h) {
                    let base = p.base.resized(w, h);
                    let mut v = View { canvas, base };
                    v.show_base(&rect(0, 0, w, h));
                    *view = Some(v);
                    self.view_at.set(rect(x, y, w, h));
                }
            }
        }
        // Анимация рассчитана на прежний размер.
        let style = self.playing.borrow().as_ref().map(|p| (p.style, p.start));
        if let Some((style, start)) = style {
            self.prepare(style, start);
        }
        let v = self.view_at.get();
        if let Some(m) = self.movie.borrow_mut().as_mut()
            && rw(&v) > 0
        {
            m.raw = None;
            m.player.size(rw(&v), rh(&v));
        }
        win::repaint(self.hwnd.get());
    }

    /// Показывает окно. Без `activate` не отбирает фокус у программы, где человек работает.
    pub fn present(&self, activate: bool) {
        self.stepped_aside.set(false);
        let hwnd = self.hwnd.get();
        unsafe {
            if activate {
                let show = if IsIconic(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                };
                let _ = ShowWindow(hwnd, show);
            } else if !IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            // Фокус не дают, пока в другой программе открыто меню.
            if !activate || !SetForegroundWindow(hwnd).as_bool() {
                // Иначе окно могло бы остаться под другими.
                for z in [HWND_TOPMOST, HWND_NOTOPMOST] {
                    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                    let _ = SetWindowPos(hwnd, Some(z), 0, 0, 0, 0, flags);
                }
            }
        }
        self.keep_on_top();
        if self.refit.replace(false) {
            self.fit();
            self.layout();
        }
        unsafe {
            let _ = UpdateWindow(hwnd);
        }
        self.ask_later();
    }

    /// Держит окно поверх остальных, если так выбрано в параметрах.
    pub fn keep_on_top(&self) {
        let z = if app::cfg().on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = SetWindowPos(self.hwnd.get(), Some(z), 0, 0, 0, 0, flags);
        }
    }

    pub fn close(&self) {
        win::destroy(self.hwnd.get());
    }

    pub fn on_screen(&self) -> bool {
        let hwnd = self.hwnd.get();
        unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
    }

    /// В окне нет ни снимка, ни записи.
    pub fn is_empty(&self) -> bool {
        self.pic.borrow().is_none()
    }

    /// Уступает место окну закреплённой области: пока оно открыто, второе только мешало бы.
    /// `false`, если окна на экране и так не было.
    pub fn step_aside(&self) -> bool {
        let hwnd = self.hwnd.get();
        let shown = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if shown {
            self.stepped_aside.set(true);
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        shown
    }

    /// Прячет окно на время отсчёта: оно закрывало бы то, что хотят снять. Фокус переходит
    /// к программе, которая была под ним.
    pub fn duck(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd.get(), SW_HIDE);
        }
    }

    /// Возвращает спрятанное окно на прежнее место, не трогая ни фокус, ни порядок окон.
    pub fn unduck(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd.get(), SW_SHOWNA);
        }
    }

    pub fn aside(&self) -> bool {
        self.stepped_aside.get()
    }

    /// Место окна и выбранные инструменты, чтобы вспомнить их в следующий раз.
    fn habits(&self) -> ((i32, i32), Drawing) {
        let r = normal_rect(self.hwnd.get());
        ((r.left, r.top), self.drawing.borrow().clone())
    }

    /// Прячет окно в трей вместе со снимком и рисунком.
    fn hide(&self) {
        self.stop_playing();
        self.draw_end(false);
        self.save_all();
        unsafe {
            let _ = ShowWindow(self.hwnd.get(), SW_HIDE);
        }
        let (pos, drawing) = self.habits();
        app::home_hidden(pos, drawing);
    }

    fn save_all(&self) {
        if self.stale.get() && !self.copy() {
            app::notify(t(T::ErrClipboard));
        }
        if self.making.get()
            && !self.is_movie()
            && let Some(s) = self.picture()
        {
            // GIF заменит снимок, когда допишется, но программу могут закрыть раньше.
            app::copy_image(&s);
            self.copied.set(app::clip_stamp());
        }
        self.flush();
    }

    // ---- Снимок ----

    /// Показывает новый снимок. `copied` говорит, удалось ли положить его в буфер обмена.
    pub fn put(&self, at: RECT, shot: Shot, saved: Option<Saved>, copied: bool) {
        let size = format!("{} × {}", shot.w, shot.h);
        self.replace(Pic::new(at, shot, saved), None);
        self.set_stale(!copied);
        if copied {
            self.copied.set(app::clip_stamp());
            self.set_status(&format!("{}  ·  {size}", t(T::CopiedImage)), false);
        } else {
            self.set_status(t(T::ErrClipboard), true);
        }
        self.show_new();
    }

    /// Открывает запись экрана; готовый файл попадёт в буфер обмена, как только соберётся.
    /// `limit` значит, что запись остановилась сама.
    pub fn put_clip(&self, at: RECT, clip: Clip, limit: bool) {
        let clip = Arc::new(clip);
        let pic = Pic::new(at, clip.poster.clone(), None);
        let size = (clip.w, clip.h);
        let player = Player::start(clip.clone(), self.hwnd.get().0 as isize, size);
        // Разрешение загрузить модель относилось к переводу, которого уже не будет.
        self.place_approved.set(false);
        self.replace(
            pic,
            Some(Movie {
                clip,
                player,
                raw: None,
                at: Duration::ZERO,
                since: Instant::now(),
                paused: false,
                held: false,
            }),
        );
        self.remark.set(limit.then_some(T::GifLimit));
        self.make_clip();
        self.show_new();
        unsafe {
            SetTimer(Some(self.hwnd.get()), PLAY, PLAY_MS, None);
        }
    }

    /// Убирает всё, что относилось к прошлому снимку.
    fn replace(&self, pic: Pic, movie: Option<Movie>) {
        self.flush();
        self.stop_placing();
        self.translated.set(false);
        self.wanted.set(false);
        self.question.borrow_mut().take();
        self.stop_playing();
        self.draw_end(true);
        if !app::cfg().autosave {
            // GIF прошлого рисунка нужен был только буферу обмена, а там уже новый снимок.
            self.cancel_gif();
        }
        *self.slot.borrow_mut() = Saved::default();
        *self.other_slot.borrow_mut() = Saved::default();
        self.new_version();
        self.search.borrow().store(true, Relaxed);
        *self.search.borrow_mut() = Arc::default();
        self.searching.set(0);
        self.seeking.set(false);
        self.dot.set(None);
        self.set_stale(false);
        self.marks.borrow_mut().clear();
        self.undone.borrow_mut().clear();
        let old = self.movie.replace(movie);
        drop(old);
        *self.pic.borrow_mut() = Some(pic);
    }

    fn show_new(&self) {
        self.buttons();
        self.refit
            .set(unsafe { IsIconic(self.hwnd.get()) }.as_bool());
        self.fit();
        self.layout();
        unsafe {
            let _ = UpdateWindow(self.hwnd.get());
        }
    }

    /// Автосохранённый файл должен совпадать с тем, что нарисовано на снимке.
    fn flush(&self) {
        if self.changed.replace(false) {
            let task = self
                .pic
                .borrow()
                .as_ref()
                .and_then(|p| p.file().map(|s| (p.base.clone(), s.clone())));
            if let Some((shot, saved)) = task {
                app::save_in_background(shot, Target::Again(saved));
            }
        }
    }

    fn picture(&self) -> Option<Shot> {
        if let Some(m) = &*self.movie.borrow() {
            // Для перевода и копирования текста нужен кадр, который сейчас на экране.
            return m.player.full();
        }
        self.pic.borrow().as_ref().map(|p| p.base.clone())
    }

    fn set_stale(&self, on: bool) {
        self.stale.set(on);
        unsafe {
            if on {
                SetTimer(Some(self.hwnd.get()), RETRY, 250, None);
            } else {
                let _ = KillTimer(Some(self.hwnd.get()), RETRY);
            }
        }
    }

    /// Кладёт в буфер обмена то, что выбрано: анимацию или неподвижный снимок.
    fn copy(&self) -> bool {
        let ok = self.copy_chosen();
        self.copied.set(app::clip_stamp());
        ok
    }

    fn copy_chosen(&self) -> bool {
        if self.making.get() {
            // GIF ещё пишется и попадёт в буфер обмена сам.
            return true;
        }
        if self.searching.get() > 0 {
            // Соберём, когда станет известно, куда двигаются прилипшие стрелки.
            return true;
        }
        let gif = self.gif.borrow().clone();
        if let Some(g) = gif {
            let ok = app::copy_gif(&g.path);
            self.set_stale(!ok);
            let mut s = match (ok, g.kept) {
                (true, true) => {
                    let name = g.path.file_name().unwrap_or_default();
                    tf(T::RecordingSaved, &name.to_string_lossy())
                }
                (true, false) if self.is_movie() => t(T::ClipCopied).to_string(),
                (true, false) => t(T::GifCopied).to_string(),
                (false, _) => t(T::ErrClipboard).to_string(),
            };
            if let Some(side) = g.shrunk.filter(|_| ok) {
                s = format!("{s}\n{}", tf(T::GifShrunk, &side.to_string()));
            }
            if let Some(note) = self.remark.take().filter(|_| ok) {
                s = format!("{s}\n{}", t(note));
            }
            self.set_status(&s, !ok);
            return ok;
        }
        if self.is_movie() {
            return self.make_clip();
        }
        let style = self.drawing.borrow().animation;
        if style.is_some_and(|s| self.make_gif(s)) {
            return true;
        }
        self.copy_still()
    }

    fn copy_still(&self) -> bool {
        let Some(s) = self.picture() else {
            return false;
        };
        let ok = app::copy_image(&s);
        self.copied.set(app::clip_stamp());
        self.set_stale(!ok);
        if ok {
            self.set_status(t(T::CopiedImage), false);
        } else {
            self.set_status(t(T::ErrClipboard), true);
        }
        ok
    }

    pub fn set_status(&self, s: &str, bad: bool) {
        *self.status.borrow_mut() = (s.replace('\n', "  ·  "), bad);
        win::repaint(self.hwnd.get());
    }

    pub fn saved(&self, name: &str) {
        self.set_status(&tf(T::Saved, name), false);
    }

    fn save_as(&self) {
        if self.is_movie() {
            let g = self.gif.borrow().clone();
            if let Some(g) = g {
                app::save_gif_as(self.hwnd.get(), g.path);
            }
            return;
        }
        let Some(s) = self.picture() else { return };
        if let Some(p) = app::ask_save_path(self.hwnd.get()) {
            app::save_in_background(s, Target::Exact(p));
        }
    }

    // ---- Перевод прямо на снимке ----

    /// Начинает заменять текст снимка переводом. `approved`: загрузить модель уже разрешили.
    /// Разрешение действует и на следующие снимки, пока модель загружается.
    pub fn translate_here(&self, approved: bool) {
        let shot = {
            let pic = self.pic.borrow();
            let Some(p) = pic.as_ref().filter(|_| !self.is_movie()) else {
                return;
            };
            p.plain.as_ref().unwrap_or(&p.orig).clone()
        };
        self.stop_placing();
        self.place_to.set(app::cfg().target());
        self.question.borrow_mut().take();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.place_cancel.borrow_mut() = cancel.clone();
        self.set_status(t(T::Translating), false);
        let approved = approved || self.place_approved.get();
        self.place_approved.set(approved);
        let job = self.place_job.get();
        app::translate_in_place(shot, job, approved, cancel, self.gone.clone());
    }

    /// Показывает перевод открытого снимка выбранным способом. `new`: снимок только что сделали,
    /// и в окне с текстом ещё лежит прежний.
    pub fn show_translation(&self, new: bool) {
        self.translated.set(true);
        self.buttons();
        let way = app::cfg().snip_and_translate;
        // Рисунок мешал бы читать, поэтому переводится снимок без него.
        let (shot, shown) = match &*self.pic.borrow() {
            Some(p) => (
                p.plain.as_ref().unwrap_or(&p.orig).clone(),
                p.plain.is_some(),
            ),
            None => return,
        };
        if !way.on_snip() {
            self.stop_placing();
            self.wanted.set(false);
            self.swap(None, self.owns_clip());
        } else if !shown {
            self.translate_here(false);
        }
        if !way.in_window() {
            app::close_follower();
        } else if new || !app::has_follower() {
            app::translate_next(win::window_rect(self.hwnd.get()), shot);
        } else {
            app::surface_follower();
        }
    }

    /// В окне с текстом попробовали снова: снимку, на котором перевод не получился, это тоже
    /// нужно. `approved`: там же разрешили загрузить модель.
    pub fn retry(&self, approved: bool) {
        let plain = self
            .pic
            .borrow()
            .as_ref()
            .is_some_and(|p| p.plain.is_none());
        if plain && self.translated.get() && app::cfg().snip_and_translate.on_snip() {
            self.translate_here(approved);
        }
    }

    /// Возвращает оригинал.
    fn hide_translation(&self) {
        self.translated.set(false);
        self.buttons();
        self.stop_placing();
        self.place_approved.set(false);
        self.wanted.set(false);
        self.question.borrow_mut().take();
        self.set_status("", false);
        // Текст, скопированный из окна с переводом, нужнее оригинала.
        self.swap(None, self.owns_clip());
        app::close_follower();
    }

    /// Окно с текстом закрыли. Если на снимке перевода нет, кнопка больше не зажата.
    pub fn text_closed(&self) {
        if !app::cfg().snip_and_translate.on_snip() || self.failed.get() {
            self.release();
        }
    }

    fn release(&self) {
        if self.translated.replace(false) {
            self.buttons();
        }
    }

    /// Язык перевода сменили в окне с текстом или в параметрах: снимок должен показывать то же
    /// самое. Смена сервиса открытый снимок никуда сама не отправляет.
    fn follow_language(&self) {
        let c = app::cfg();
        let on = self.translated.get() && c.snip_and_translate.on_snip();
        if on && self.place_to.get() != c.target() {
            // Для нового языка нужна другая модель, и о ней спрашивают отдельно.
            self.place_approved.set(false);
            self.translate_here(false);
        }
    }

    /// В буфере обмена всё ещё лежит то, что положило туда это окно.
    fn owns_clip(&self) -> bool {
        let now = app::clip_stamp();
        now.is_some() && now == self.copied.get()
    }

    /// Новый снимок не переводится: разрешение загрузить модель к следующим не относится.
    pub fn forget_approval(&self) {
        self.place_approved.set(false);
    }

    /// Начатый перевод больше не нужен. Счёт общий на всю программу: ответ мог предназначаться
    /// прежнему окну.
    fn stop_placing(&self) {
        static LAST: AtomicU32 = AtomicU32::new(0);
        self.place_cancel.borrow().store(true, Relaxed);
        self.place_job.set(LAST.fetch_add(1, Relaxed) + 1);
        self.failed.set(false);
    }

    pub fn placing(&self, job: u32, s: &str) {
        if self.place_job.get() == job {
            self.set_status(s, false);
        }
    }

    pub fn placed(&self, job: u32, r: Placed) {
        if self.place_job.get() != job {
            return;
        }
        self.place_approved.set(false);
        match r {
            Placed::Picture(s, short) => {
                // Если за это время скопировали что-то другое, это нужнее нового снимка.
                let same = self.owns_clip();
                // Начатая анимация и так заняла бы буфер обмена.
                let soon = self.stale.get() || self.making.get();
                let ours = self.wanted.take() || soon || same;
                self.swap(Some(s), ours);
                if let Some(why) = short {
                    self.set_status(&why, true);
                } else if !ours {
                    self.set_status(t(T::Ready), false);
                }
            }
            // Прежний перевод мог остаться от другого языка: вместо него показываем оригинал.
            Placed::Nothing(why) => {
                self.swap(None, self.owns_clip());
                self.set_status(t(why), false);
            }
            Placed::Fail(s) => {
                self.swap(None, self.owns_clip());
                self.set_status(&s, true);
                self.gave_up();
            }
            Placed::Ask(s) => {
                self.swap(None, self.owns_clip());
                self.set_status(&s, false);
                // Нажали кнопку на самом снимке: значит, передумали.
                if self.wanted.get() || !self.refused.borrow().contains(&s) {
                    *self.question.borrow_mut() = Some(s);
                    self.ask();
                } else {
                    self.gave_up();
                }
            }
        }
    }

    /// На снимке перевода не будет. Если его нет и в окне с текстом, отжимаем кнопку: чтобы
    /// попробовать снова, хватит одного нажатия.
    fn gave_up(&self) {
        self.failed.set(true);
        if !app::cfg().snip_and_translate.in_window() || !app::has_follower() {
            self.release();
        }
    }

    /// Спрашивает о загрузке модели. Окно с вопросом прервало бы начатое выделение, поэтому
    /// во время него вопрос ждёт.
    fn ask(&self) {
        // В спрятанном окне вопрос ждёт, пока оно вернётся: сейчас он был бы ни к чему.
        let hidden = !unsafe { IsWindowVisible(self.hwnd.get()) }.as_bool();
        if self.asking.get() || hidden || app::snipping() || app::counting() {
            return;
        }
        let Some(s) = self.question.borrow_mut().take() else {
            return;
        };
        self.asking.set(true);
        let job = self.place_job.get();
        let answer = app::ask_download(self.hwnd.get(), &s);
        self.asking.set(false);
        // Пока вопрос был на экране, могли сделать новый снимок. Если и ему не хватает модели,
        // ответ относится и к нему.
        let waits = self.question.borrow_mut().take().is_some();
        let way = app::cfg().snip_and_translate;
        match answer {
            Some(true) if self.translated.get() && way.on_snip() => {
                self.translate_here(true);
                if way.in_window() {
                    app::approve_text();
                }
            }
            Some(false) => {
                self.refused.borrow_mut().push(s);
                if waits || self.place_job.get() == job {
                    self.stop_placing();
                    self.gave_up();
                }
            }
            _ => {}
        }
    }

    /// Выделение закончено: отложенный вопрос можно задать, но не раньше, чем закроется его окно.
    pub fn ask_later(&self) {
        if self.question.borrow().is_some() {
            crate::util::post(self.hwnd.get().0 as isize, WM_ASK, 0, 0);
        }
    }

    /// Показывает снимок с переводом, а без него возвращает оригинал. Рисунок остаётся.
    /// `copy`: положить показанное в буфер обмена.
    fn swap(&self, translated: Option<Shot>, copy: bool) {
        let shown = self.pic.borrow().as_ref().map(|p| p.plain.is_some());
        if shown.is_none() || (translated.is_none() && shown == Some(false)) {
            return;
        }
        // Анимация у перевода и у оригинала лежит в разных файлах.
        if translated.is_none() || shown == Some(false) {
            self.slot.swap(&self.other_slot);
        }
        // Последние правки относятся к файлу того, что показано сейчас.
        self.flush();
        self.stop_playing();
        self.cancel_gif();
        let fresh = {
            let mut pic = self.pic.borrow_mut();
            let Some(p) = pic.as_mut() else { return };
            match translated {
                Some(s) => {
                    let old = std::mem::replace(&mut p.orig, s);
                    p.plain.get_or_insert(old);
                }
                None => match p.plain.take() {
                    Some(s) => p.orig = s,
                    None => return,
                },
            }
            p.base = compose(&p.orig, &self.marks.borrow());
            (p.plain.is_some() && p.saved_in_place.is_none()).then(|| p.base.clone())
        };
        match fresh.and_then(|s| app::autosave(&s)) {
            Some(file) => {
                if let Some(p) = self.pic.borrow_mut().as_mut() {
                    p.saved_in_place = Some(file);
                }
            }
            // Пока был показан другой вариант, рисунок мог измениться.
            None => self.changed.set(true),
        }
        self.new_version();
        self.layout();
        if copy {
            self.copy();
        }
        self.buttons();
    }

    /// Меню: через сколько секунд сделать снимок.
    fn choose_delay(&self) {
        let items = DELAYS.map(|s| (s as usize, tf(T::DelayIn, &s.to_string()), false));
        let at = self.top.below(self.hwnd.get(), NEW);
        let n = popup(self.hwnd.get(), at, &items);
        if n > 0 {
            app::snip_in(n as u32);
        }
    }

    /// Меню: где показывать перевод. Уже переведённый снимок сразу показывается по-новому.
    fn choose_way(&self) {
        let now = app::cfg().snip_and_translate;
        let items: Vec<_> = Way::ALL
            .iter()
            .enumerate()
            .map(|(i, (way, name))| (i + 1, t(*name).to_string(), *way == now))
            .collect();
        let at = self.top.below(self.hwnd.get(), SNIP_TRANSLATE);
        let n = popup(self.hwnd.get(), at, &items);
        if n == 0 {
            return;
        }
        let (way, name) = Way::ALL[n - 1];
        app::update_cfg(|c| c.snip_and_translate = way);
        let s = format!("{}: {}", t(T::HotkeyTranslate), t(name));
        self.set_status(&s, false);
        if self.translated.get() {
            self.show_translation(false);
        }
    }

    /// Меню: выделить область или закрепить то место, где сделан открытый снимок.
    fn pin(&self) {
        let here = if self.is_movie() {
            T::PinClip
        } else {
            T::PinSnip
        };
        let items = [
            (1, t(T::PinSelect).to_string(), false),
            (2, t(here).to_string(), false),
        ];
        let at = self.top.below(self.hwnd.get(), PIN);
        match popup(self.hwnd.get(), at, &items) {
            1 => app::start_soon(Mode::Pin),
            2 => {
                let at = self.pic.borrow().as_ref().map(|p| p.at);
                if let Some(at) = at {
                    self.step_aside();
                    app::pin(at);
                }
            }
            _ => {}
        }
    }

    // ---- Анимация ----

    fn animate(&self) {
        let at = self.top.below(self.hwnd.get(), ANIMATE);
        let now = self.drawing.borrow().animation;
        let item = |n, key, style| (n, t(key).to_string(), now == style);
        let items = [
            item(1, T::AnimateAppear, Some(Style::Appear)),
            item(2, T::AnimateFlicker, Some(Style::Flicker)),
            item(3, T::AnimateBoth, Some(Style::Both)),
            (0, String::new(), false),
            item(4, T::AnimateNone, None),
        ];
        let style = match popup(self.hwnd.get(), at, &items) {
            1 => Some(Style::Appear),
            2 => Some(Style::Flicker),
            3 => Some(Style::Both),
            4 if now.is_some() => None,
            _ => return,
        };
        self.stop_playing();
        // Выбор действует и на следующие рисунки, пока его не сменят.
        self.drawing.borrow_mut().animation = style;
        // Выбранный вручную вариант пишется в свой файл, а не поверх прежнего.
        *self.slot.borrow_mut() = Saved::default();
        *self.other_slot.borrow_mut() = Saved::default();
        self.cancel_gif();
        self.new_version();
        match style {
            // На записи эффект виден сразу, показывать его отдельно не нужно.
            _ if self.is_movie() => {
                self.set_stale(true);
                self.show_movie();
            }
            Some(style) if self.make_gif(style) => {
                // Пока файл пишется, показываем то же самое прямо в окне.
                self.prepare(style, Instant::now());
            }
            Some(_) => self.set_status(t(T::AnimateLater), false),
            None => {
                self.copy();
            }
        }
        self.buttons();
    }

    /// Начинает писать GIF нынешнего рисунка; в буфер обмена он попадёт, когда будет готов.
    /// `false`, если на снимке ничего не нарисовано.
    fn make_gif(&self, style: Style) -> bool {
        let marks = self.marks.borrow().clone();
        let shot = self.pic.borrow().as_ref().map(|p| p.orig.clone());
        let Some(shot) = shot.filter(|_| !marks.is_empty()) else {
            return false;
        };
        self.cancel_gif();
        let version = self.new_version();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();
        self.making.set(true);
        // Прежнее содержимое буфера обмена убираем сразу: пока GIF пишется, его не должны
        // вставить по ошибке.
        self.set_stale(false);
        app::clear_clipboard();
        self.copied.set(app::clip_stamp());
        let slot = self.slot.borrow().clone();
        app::animate(shot, marks, style, version, slot, cancel);
        self.set_status(t(T::MakingGif), false);
        self.buttons();
        true
    }

    /// Собирает запись вместе с рисунком в файл для буфера обмена.
    fn make_clip(&self) -> bool {
        let clip = self.movie.borrow().as_ref().map(|m| m.clip.clone());
        let Some(clip) = clip else { return false };
        self.cancel_gif();
        let version = self.new_version();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();
        self.making.set(true);
        self.set_stale(false);
        app::clear_clipboard();
        self.copied.set(app::clip_stamp());
        let scene = self.scene(1.0, 1.0);
        let slot = self.slot.borrow().clone();
        app::export(clip, scene, version, slot, cancel);
        self.progress(version, 0);
        self.buttons();
        true
    }

    /// Сколько процентов записи уже собрано.
    pub fn progress(&self, version: u32, percent: u32) {
        if self.making.get() && self.version.get() == version {
            self.set_status(&tf(T::MakingClip, &format!("{percent} %")), false);
        }
    }

    /// Рисунок на записи в масштабе вида.
    fn scene(&self, kx: f32, ky: f32) -> Scene {
        let marks = self
            .marks
            .borrow()
            .iter()
            .map(|m| m.scaled(kx, ky))
            .collect();
        Scene::new(marks, self.drawing.borrow().animation)
    }

    /// Останавливает запись GIF, который больше не нужен.
    fn cancel_gif(&self) {
        self.cancel.borrow().store(true, Relaxed);
    }

    /// Рисунок изменился: готовый или ещё не записанный GIF к нему больше не относится.
    /// Счёт общий на всю программу, чтобы номера разных окон не совпали.
    fn new_version(&self) -> u32 {
        static LAST: AtomicU32 = AtomicU32::new(0);
        self.making.set(false);
        self.gif.borrow_mut().take();
        self.version.set(LAST.fetch_add(1, Relaxed) + 1);
        self.version.get()
    }

    pub fn version(&self) -> u32 {
        self.version.get()
    }

    /// Готовит анимацию в размере вида: полный размер снимка для показа не нужен.
    fn prepare(&self, style: Style, start: Instant) {
        let new = {
            let (pic, view) = (self.pic.borrow(), self.view.borrow());
            match (&*pic, &*view) {
                (Some(p), Some(v)) => {
                    let (w, h) = (v.canvas.w, v.canvas.h);
                    let (kx, ky) = (w as f32 / p.orig.w as f32, h as f32 / p.orig.h as f32);
                    let marks = self
                        .marks
                        .borrow()
                        .iter()
                        .map(|m| m.scaled(kx, ky))
                        .collect();
                    Some(Playing {
                        scene: Scene::new(marks, Some(style)),
                        clean: p.orig.resized(w, h),
                        style,
                        start,
                    })
                }
                _ => None,
            }
        };
        let ready = new.is_some();
        *self.playing.borrow_mut() = new;
        unsafe {
            if ready {
                SetTimer(Some(self.hwnd.get()), PLAY, PLAY_MS, None);
            } else {
                // Окно сжали до одних кнопок: показывать негде.
                let _ = KillTimer(Some(self.hwnd.get()), PLAY);
            }
        }
    }

    fn play(&self) {
        let dirty = {
            let playing = self.playing.borrow();
            let mut view = self.view.borrow_mut();
            let (Some(p), Some(v)) = (&*playing, view.as_mut()) else {
                return;
            };
            let (at, len) = (p.start.elapsed(), p.scene.length());
            let round = (at.as_secs_f32() / len.as_secs_f32()) as u32;
            (round < LOOPS).then(|| {
                let all = rect(0, 0, v.canvas.w, v.canvas.h);
                let area = intersect(&p.scene.bounds(), &all).unwrap_or_default();
                v.paste(&p.clean, &area);
                p.scene
                    .draw(at.saturating_sub(len * round), &mut v.canvas.pix());
                area
            })
        };
        match dirty {
            Some(r) => self.invalidate(&r),
            None => self.stop_playing(),
        }
    }

    // ---- Запись экрана ----

    /// Проигрыватель прислал новый кадр.
    fn frame_ready(&self) {
        let got = self.movie.borrow().as_ref().and_then(|m| m.player.take());
        match got {
            Some(Ok(s)) => {
                if let Some(m) = self.movie.borrow_mut().as_mut() {
                    m.raw = Some(s.view);
                    m.at = s.at;
                    m.since = Instant::now();
                }
                self.show_movie();
            }
            Some(Err(e)) => self.set_status(&format!("{}\n{e}", t(T::ErrClip)), true),
            None => {}
        }
    }

    /// Рисует нынешний кадр, пометки и точки на их концах.
    fn show_movie(&self) {
        let Some((kx, ky)) = self.ratio() else { return };
        let scene = self.scene(kx, ky);
        let dots = self.dots();
        let part = {
            let (movie, mut view) = (self.movie.borrow(), self.view.borrow_mut());
            let (Some(m), Some(v)) = (&*movie, view.as_mut()) else {
                return;
            };
            let (w, h) = (v.canvas.w, v.canvas.h);
            // Кадр прежнего размера мог прийти сразу после изменения окна.
            let Some(raw) = m.raw.as_ref().filter(|r| (r.w, r.h) == (w, h)) else {
                return;
            };
            v.base.px.copy_from_slice(&raw.px);
            scene.draw(
                m.now(),
                &mut Pix {
                    px: &mut v.base.px,
                    w,
                    h,
                },
            );
            let all = rect(0, 0, w, h);
            v.show_base(&all);
            let k = self.dpi.get() as f32 / 96.0;
            for (id, end, at, stuck) in dots {
                let hot = self.dot.get() == Some((id, end));
                dot(&mut v.canvas.pix(), at, k, stuck, hot, &self.theme);
            }
            if let Some(c) = &*self.current.borrow() {
                c.scaled(kx, ky).draw(&mut v.canvas.pix());
            }
            all
        };
        self.invalidate(&part);
        self.invalidate_bar();
    }

    /// Точки видны, пока мышь над записью или запись остановлена.
    fn dots(&self) -> Vec<Dot> {
        let Some((kx, ky)) = self.ratio() else {
            return Vec::new();
        };
        let now = match &*self.movie.borrow() {
            Some(m) if self.over.get() || m.paused => m.now(),
            _ => return Vec::new(),
        };
        if self.current.borrow().is_some() {
            return Vec::new();
        }
        let marks = self.marks.borrow();
        let mut v = Vec::new();
        for m in marks.iter().filter(|m| m.tool != Tool::Marker) {
            if let Some(m) = m.at(now) {
                for (end, p, stuck) in m.dots() {
                    v.push((m.id, end, (p.0 * kx, p.1 * ky), stuck));
                }
            }
        }
        v
    }

    fn dot_at(&self, x: i32, y: i32) -> Option<Dot> {
        let v = self.view_at.get();
        let (x, y) = ((x - v.left) as f32, (y - v.top) as f32);
        let near = 11.0 * self.dpi.get() as f32 / 96.0;
        // Верхней считается пометка, нарисованная последней.
        self.dots()
            .into_iter()
            .rev()
            .find(|d| (d.2.0 - x).hypot(d.2.1 - y) <= near)
    }

    /// Останавливает запись на время рисования или возвращает её ход.
    fn hold(&self, on: bool) {
        if let Some(m) = self.movie.borrow_mut().as_mut()
            && m.held != on
        {
            m.at = m.now();
            m.since = Instant::now();
            m.held = on;
            if !m.paused {
                m.player.play(!on);
            }
        }
    }

    fn toggle_play(&self) {
        if let Some(m) = self.movie.borrow_mut().as_mut() {
            m.at = m.now();
            m.since = Instant::now();
            m.paused = !m.paused;
            m.player.play(!m.paused && !m.held);
        }
        self.show_movie();
    }

    fn movie_time(&self) -> Duration {
        self.movie
            .borrow()
            .as_ref()
            .map_or(Duration::ZERO, Movie::now)
    }

    /// Щелчок по точке: прилипший конец остаётся на месте, свободный ищет свой элемент.
    fn toggle_dot(&self, id: u64, end: usize) {
        let now = self.movie_time();
        let (stuck, shared) = {
            let mut marks = self.marks.borrow_mut();
            let Some(m) = marks.iter_mut().find(|m| m.id == id) else {
                return;
            };
            let stuck = m.stuck[end].is_some();
            if stuck {
                m.stick(end, now, None);
                (true, false)
            } else {
                // Хвост прилипшей стрелки идёт за тем же элементом, что и остриё:
                // так стрелка движется целиком.
                let same = m.stuck[1].clone().filter(|_| end == 0);
                (false, same.is_some_and(|t| m.stick(0, now, Some(t))))
            }
        };
        if !stuck && !shared {
            return self.look_for(id, end, end == 1, now);
        }
        self.after_change();
        self.show_movie();
    }

    /// Ищет путь элемента под концом пометки. `alone` значит, что прилипнуть должен только
    /// этот конец, а не вся стрелка.
    fn look_for(&self, id: u64, end: usize, alone: bool, now: Duration) {
        let mark = self
            .marks
            .borrow()
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.at(now));
        let clip = self.movie.borrow().as_ref().map(|m| m.clip.clone());
        let (Some(mark), Some(clip)) = (mark, clip) else {
            return;
        };
        self.searching.set(self.searching.get() + 1);
        self.remark.set(None);
        self.cancel_gif();
        self.new_version();
        self.set_status(t(T::StickSearch), false);
        let cancel = self.search.borrow().clone();
        app::follow(clip, mark, end, alone, now, cancel);
    }

    /// Путь элемента найден или искать оказалось нечего.
    pub fn followed(&self, f: Followed) {
        // Ответ мог относиться к прошлой записи.
        if !Arc::ptr_eq(&f.cancel, &self.search.borrow()) {
            return;
        }
        self.searching.set(self.searching.get().saturating_sub(1));
        let (ok, error) = match f.track {
            Ok(Some(t)) => {
                let mut marks = self.marks.borrow_mut();
                let mut undone = self.undone.borrow_mut();
                let m = marks
                    .iter_mut()
                    .chain(undone.iter_mut())
                    .find(|m| m.id == f.id);
                let ok = m.is_some_and(|m| {
                    let mut ok = m.stick(f.end, f.now, Some(t.clone()));
                    if ok && !f.alone {
                        ok = m.stick(1 - f.end, f.now, Some(t));
                    }
                    ok
                });
                (ok, None)
            }
            Ok(None) => (false, None),
            Err(e) => (false, Some(e)),
        };
        self.after_change();
        self.show_movie();
        match (ok, error) {
            (true, _) => self.set_status(t(T::StickOn), false),
            (false, None) => {
                self.remark.set(Some(T::StickFailed));
                self.set_status(t(T::StickFailed), true);
            }
            (false, Some(e)) => self.set_status(&format!("{}\n{e}", t(T::ErrClip)), true),
        }
    }

    // ---- Полоса времени ----

    fn bar(&self) -> RECT {
        let dpi = self.dpi.get();
        let (w, h) = win::client_size(self.hwnd.get());
        rect(0, h - px(STATUS + BAR, dpi), w, px(BAR, dpi))
    }

    /// Дорожка ползунка: слева от неё кнопка, справа время.
    fn track(&self) -> RECT {
        let (b, dpi) = (self.bar(), self.dpi.get());
        let mid = (b.top + b.bottom) / 2;
        RECT {
            left: b.left + px(52, dpi),
            top: mid - px(2, dpi),
            right: (b.right - px(100, dpi)).max(b.left + px(60, dpi)),
            bottom: mid + px(2, dpi),
        }
    }

    fn invalidate_bar(&self) {
        let b = self.bar();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd.get()), Some(&b), false);
        }
    }

    fn seek_to(&self, x: i32) {
        let r = self.track();
        let k = ((x - r.left) as f64 / rw(&r).max(1) as f64).clamp(0.0, 1.0);
        if let Some(m) = self.movie.borrow_mut().as_mut() {
            m.at = m.clip.length.mul_f64(k);
            m.since = Instant::now();
            m.player.seek(m.at);
        }
        self.invalidate_bar();
    }

    fn paint_bar(&self, c: &mut Canvas, fonts: &Fonts) {
        let (dpi, th) = (self.dpi.get(), &self.theme);
        let (b, r) = (self.bar(), self.track());
        let movie = self.movie.borrow();
        let Some(m) = &*movie else { return };
        let all = rect(0, 0, c.w, c.h);
        c.pix().fill(&all, th.panel);
        let icon = if m.paused { "\u{e768}" } else { "\u{e769}" };
        let button = rect(px(8, dpi), 0, px(32, dpi), c.h);
        c.text(icon, &button, fonts.icon, th.text, DT_CENTER);
        let k = m.now().as_secs_f64() / m.clip.length.as_secs_f64().max(0.001);
        let line = RECT {
            top: r.top - b.top,
            bottom: r.bottom - b.top,
            ..r
        };
        let x = line.left + (rw(&line) as f64 * k.min(1.0)) as i32;
        let round = px(2, dpi) as f32;
        c.pix().round_rect(&line, round, th.border);
        c.pix()
            .round_rect(&RECT { right: x, ..line }, round, th.accent);
        let y = (line.top + line.bottom) as f32 / 2.0;
        c.pix().circle(x as f32, y, px(6, dpi) as f32, th.accent);
        let time = |d: Duration| {
            let s = d.as_secs();
            format!("{}:{:02}", s / 60, s % 60)
        };
        let text = format!("{} / {}", time(m.now()), time(m.clip.length));
        let at = rect(line.right + px(10, dpi), 0, px(88, dpi), c.h);
        c.text(&text, &at, fonts.ui, th.dim, DT_LEFT);
    }

    /// Возвращает на экран готовый рисунок.
    fn stop_playing(&self) {
        if self.is_movie() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), PLAY);
        }
        if self.playing.borrow_mut().take().is_none() {
            return;
        }
        if let Some(v) = self.view.borrow_mut().as_mut() {
            let all = rect(0, 0, v.canvas.w, v.canvas.h);
            v.show_base(&all);
        }
        win::repaint(self.hwnd.get());
    }

    /// Файл анимации готов или не получился.
    pub fn animated(&self, result: std::result::Result<Gif, String>) {
        self.making.set(false);
        match result {
            Ok(g) => {
                *self.gif.borrow_mut() = Some(g);
                self.copy();
            }
            Err(e) => {
                // Анимации нет, поэтому возвращаем в буфер обмена неподвижный снимок.
                self.stop_playing();
                self.copy_still();
                self.set_status(&format!("{}\n{e}", t(T::ErrSave)), true);
            }
        }
        self.buttons();
    }

    pub fn status(&self) -> String {
        self.status.borrow().0.clone()
    }

    // ---- Рисование ----

    /// Просит перерисовать часть вида; координаты считаются от угла снимка в окне.
    fn invalidate(&self, r: &RECT) {
        let o = self.view_at.get();
        let r = RECT {
            left: r.left + o.left,
            top: r.top + o.top,
            right: r.right + o.left,
            bottom: r.bottom + o.top,
        };
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd.get()), Some(&r), false);
        }
    }

    /// Готовый снимок изменился внутри `area`: обновляет его вид в окне.
    fn refresh(&self, area: &RECT) {
        if self.is_movie() {
            return self.show_movie();
        }
        let part = {
            let (pic, mut view) = (self.pic.borrow(), self.view.borrow_mut());
            let (Some(p), Some(v)) = (&*pic, view.as_mut()) else {
                return;
            };
            let (w, h) = (v.canvas.w, v.canvas.h);
            let to = |v: i32, n: i32, d: i32| (v as i64 * n as i64 / d as i64) as i32;
            let part = RECT {
                left: to(area.left, w, p.base.w) - 1,
                top: to(area.top, h, p.base.h) - 1,
                right: to(area.right, w, p.base.w) + 2,
                bottom: to(area.bottom, h, p.base.h) + 2,
            };
            let Some(part) = intersect(&part, &rect(0, 0, w, h)) else {
                return;
            };
            p.base.scale_into(&mut v.base.px, w, h, &part);
            v.show_base(&part);
            part
        };
        self.invalidate(&part);
    }

    /// Рисует начатую пометку поверх вида. `before` это место, где она была до этого.
    fn show_current(&self, before: Option<RECT>) {
        let Some((kx, ky)) = self.ratio() else { return };
        let dirty = {
            let (cur, mut view) = (self.current.borrow(), self.view.borrow_mut());
            let (Some(m), Some(v)) = (&*cur, view.as_mut()) else {
                return;
            };
            let m = m.scaled(kx, ky);
            let area = union(&before.unwrap_or_default(), &m.bounds());
            let Some(r) = intersect(&area, &rect(0, 0, v.canvas.w, v.canvas.h)) else {
                return;
            };
            v.show_base(&r);
            m.draw(&mut v.canvas.pix());
            r
        };
        self.invalidate(&dirty);
    }

    /// Во сколько раз вид меньше снимка по ширине и высоте.
    fn ratio(&self) -> Option<(f32, f32)> {
        let v = self.view_at.get();
        let pic = self.pic.borrow();
        let p = pic.as_ref().filter(|_| rw(&v) > 0 && rh(&v) > 0)?;
        Some((
            rw(&v) as f32 / p.orig.w as f32,
            rh(&v) as f32 / p.orig.h as f32,
        ))
    }

    /// Точка окна в координатах снимка.
    fn to_picture(&self, x: i32, y: i32) -> Option<(f32, f32)> {
        let v = self.view_at.get();
        let (kx, ky) = self.ratio()?;
        Some(((x - v.left) as f32 / kx, (y - v.top) as f32 / ky))
    }

    fn draw_start(&self, x: i32, y: i32) {
        self.stop_playing();
        let (Some(at), Some((kx, ky))) = (self.to_picture(x, y), self.ratio()) else {
            return;
        };
        self.hold(true);
        // Толщина на экране одинакова, каким бы мелким ни был вид большого снимка.
        let scale = self.dpi.get() as f32 / 96.0 / kx.max(ky);
        let m = {
            let d = self.drawing.borrow();
            Mark::new(d.tool, color(&d), scale, d.neon, at)
        };
        *self.current.borrow_mut() = Some(m);
        self.show_current(None);
        unsafe { SetCapture(self.hwnd.get()) };
    }

    fn draw_move(&self, x: i32, y: i32) {
        let (Some(to), Some((kx, ky))) = (self.to_picture(x, y), self.ratio()) else {
            return;
        };
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let before = {
            let mut cur = self.current.borrow_mut();
            let Some(m) = cur.as_mut() else { return };
            let old = m.scaled(kx, ky).bounds();
            m.extend(to, shift);
            old
        };
        self.show_current(Some(before));
    }

    /// Закрепляет пометку, а с `cancel` убирает её.
    fn draw_end(&self, cancel: bool) {
        let Some(m) = self.current.borrow_mut().take() else {
            return;
        };
        let b = m.bounds();
        if m.visible() && !cancel {
            self.undone.borrow_mut().clear();
            self.commit(m);
        }
        self.refresh(&b);
        self.hold(false);
        // Иначе мышь осталась бы за снимком, и заголовок окна не отвечал бы на щелчки.
        let hwnd = self.hwnd.get();
        unsafe {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
        }
    }

    fn commit(&self, m: Mark) {
        if self.is_movie() {
            let (id, tool) = (m.id, m.tool);
            let fresh = m.stuck.iter().all(Option::is_none);
            self.marks.borrow_mut().push(m);
            self.after_change();
            if fresh && self.drawing.borrow().stick && tool != Tool::Marker {
                self.look_for(id, 1, false, self.movie_time());
            }
            return;
        }
        if let Some(p) = self.pic.borrow_mut().as_mut() {
            let (w, h) = (p.base.w, p.base.h);
            m.draw(&mut Pix {
                px: &mut p.base.px,
                w,
                h,
            });
        }
        self.marks.borrow_mut().push(m);
        self.after_change();
    }

    fn undo(&self) {
        self.stop_playing();
        let Some(m) = self.marks.borrow_mut().pop() else {
            return;
        };
        if let Some(p) = self.pic.borrow_mut().as_mut()
            && !self.is_movie()
        {
            p.base = compose(&p.orig, &self.marks.borrow());
        }
        let b = m.bounds();
        self.undone.borrow_mut().push(m);
        self.after_change();
        self.refresh(&b);
    }

    fn redo(&self) {
        self.stop_playing();
        let Some(m) = self.undone.borrow_mut().pop() else {
            return;
        };
        let b = m.bounds();
        if self.is_movie() {
            // Возвращённая пометка помнит, прилипла ли она.
            self.marks.borrow_mut().push(m);
            self.after_change();
        } else {
            self.commit(m);
        }
        self.refresh(&b);
    }

    fn after_change(&self) {
        self.changed.set(true);
        self.cancel_gif();
        self.new_version();
        // В буфер кладём чуть погодя: большой снимок сжимается заметное время,
        // и частые правки не должны из-за этого тормозить.
        self.set_stale(true);
        self.buttons();
    }

    // ---- Кнопки ----

    pub fn buttons(&self) {
        let dpi = self.dpi.get();
        let hwnd = self.hwnd.get();
        let icon = |id, c, tip: &str| Btn::new(id, Face::Icon(c), "", tip);
        let settings = icon(SETTINGS, '\u{e713}', t(T::Settings)).gap();
        let mut top = vec![
            Btn::new(NEW, Face::Icon('\u{e8c6}'), t(T::Snip), t(T::NewTip)).primary(),
            Btn::arrow(NEW_LATER, t(T::DelayTip)).primary(),
        ];
        let face = Face::Icon('\u{f2b7}');
        let translate = Btn::new(SNIP_TRANSLATE, face, t(T::HotkeyTranslate), "");
        top.push(translate.gap());
        top.push(Btn::arrow(WAYS, t(T::LiveWhere)));
        let mut tools = Vec::new();
        if self.pic.borrow().is_none() {
            let pin = Face::Icon('\u{e718}');
            top.push(Btn::new(SNIP_PIN, pin, t(T::PinArea), t(T::PinTip)));
            top.push(settings);
        } else {
            let key = |k: T, keys: &str| format!("{} ({keys})", t(k));
            let movie = self.is_movie();
            // Со снимком кнопка зажимается, а из записи переводится один кадр.
            let tip = if movie { "" } else { t(T::TranslateTip) };
            let face = Face::Icon('\u{e8c1}');
            let shown = Btn::new(TRANSLATE, face, t(T::TranslateTitle), tip);
            top.push(shown.on(self.translated.get()).gap());
            top.push(icon(TEXT, '\u{e8d2}', t(T::CopyText)));
            top.push(icon(COPY, '\u{e8c8}', &key(T::Copy, "Ctrl+C")).gap());
            let gif = self.gif.borrow().clone();
            let save = if movie {
                key(T::SaveClip, "Ctrl+S")
            } else {
                key(T::SaveAs, "Ctrl+S")
            };
            top.push(icon(SAVE, '\u{e792}', &save).enabled(!movie || gif.is_some()));
            let pin = Btn::new(PIN, Face::Icon('\u{e718}'), t(T::PinArea), t(T::PinTip));
            top.push(pin.menu().gap());
            let (label, tip) = if movie {
                (t(T::Effect), T::EffectTip)
            } else {
                ("GIF", T::AnimateTip)
            };
            top.push(
                Btn::new(ANIMATE, Face::None, label, t(tip)).menu().on(self
                    .drawing
                    .borrow()
                    .animation
                    .is_some()),
            );
            match gif {
                Some(g) if g.kept => top.push(icon(FOLDER, '\u{e8b7}', t(T::OpenFolder))),
                Some(_) if !movie => top.push(icon(SAVE_GIF, '\u{e896}', t(T::SaveGif))),
                _ => {}
            }
            top.push(settings);

            let d = self.drawing.borrow();
            for (i, (k, face, tip)) in TOOL_LIST.into_iter().enumerate() {
                tools.push(Btn::new(TOOLS + i as u16, face, "", t(tip)).on(k == d.tool));
            }
            let pen = d.tool != Tool::Marker;
            tools.push(
                Btn::new(NEON, Face::None, t(T::Neon), t(T::NeonTip))
                    .on(d.neon && pen)
                    .enabled(pen)
                    .gap(),
            );
            if movie {
                tools.push(
                    Btn::new(STICK, Face::None, t(T::Stick), t(T::StickTip))
                        .on(d.stick && pen)
                        .enabled(pen),
                );
            }
            let n = set_of(&d);
            for (i, c) in SETS[n].into_iter().chain(d.own[n]).enumerate() {
                let on = c == color(&d) && (i == d.chosen[n] || i < SETS[n].len());
                let b = Btn::new(COLORS + i as u16, Face::Dot(c), "", t(T::Color)).on(on);
                tools.push(if i == 0 { b.gap() } else { b });
            }
            tools.push(icon(OWN_COLOR, '\u{e790}', t(T::OwnColor)));
            drop(d);
            let (can_undo, can_redo) = (
                !self.marks.borrow().is_empty(),
                !self.undone.borrow().is_empty(),
            );
            tools.push(
                icon(UNDO, '\u{e7a7}', &key(T::Undo, "Ctrl+Z"))
                    .enabled(can_undo)
                    .gap(),
            );
            tools.push(icon(REDO, '\u{e7a6}', &key(T::Redo, "Ctrl+Y")).enabled(can_redo));
        }
        let fonts = self.fonts.borrow();
        let a = self.top.set(hwnd, &fonts, dpi, 0, top);
        let b = self.tools.set(hwnd, &fonts, dpi, px(HEIGHT, dpi), tools);
        drop(fonts);
        self.min_w.set(a.max(b));
        // Кнопок могло стать больше: окно не должно их обрезать.
        let r = win::window_rect(hwnd);
        let (need, _) = self.outer(self.min_w.get(), 0);
        let normal = unsafe { !IsIconic(hwnd).as_bool() && !IsZoomed(hwnd).as_bool() };
        if normal && rw(&r) < need {
            self.place(r.left, r.top, need, rh(&r));
        }
        win::repaint(hwnd);
    }

    fn click(&self, id: u16) {
        match id {
            NEW => app::begin(Mode::Snip),
            SNIP_TRANSLATE => app::begin(Mode::Translate),
            SNIP_PIN => app::begin(Mode::Pin),
            NEW_LATER => self.choose_delay(),
            WAYS => self.choose_way(),
            SETTINGS => app::open_settings(),
            TRANSLATE if !self.is_movie() => {
                if self.translated.get() {
                    self.hide_translation();
                } else {
                    // Кнопку нажали ради этого снимка: он и должен оказаться в буфере обмена.
                    self.wanted.set(true);
                    self.show_translation(false);
                }
            }
            TRANSLATE | TEXT => {
                if let Some(s) = self.picture() {
                    let at = win::window_rect(self.hwnd.get());
                    if id == TRANSLATE {
                        app::translate(at, s);
                    } else {
                        app::read_text(at, s);
                    }
                }
            }
            COPY => {
                self.copy();
            }
            SAVE => self.save_as(),
            PIN => self.pin(),
            UNDO => self.undo(),
            REDO => self.redo(),
            ANIMATE => self.animate(),
            FOLDER => {
                let g = self.gif.borrow().clone();
                if let Some(g) = g {
                    app::show_in_folder(&g.path);
                }
            }
            SAVE_GIF => {
                let g = self.gif.borrow().clone();
                if let Some(g) = g {
                    app::save_gif_as(self.hwnd.get(), g.path);
                }
            }
            NEON => self.adjust(|d| d.neon = !d.neon),
            STICK => self.adjust(|d| d.stick = !d.stick),
            OWN_COLOR => {
                let now = color(&self.drawing.borrow());
                if let Some(c) = pick_color(self.hwnd.get(), now) {
                    self.adjust(|d| {
                        let n = set_of(d);
                        d.own[n] = Some(c);
                        d.chosen[n] = SETS[n].len();
                    });
                }
            }
            c if c >= COLORS => self.adjust(|d| d.chosen[set_of(d)] = (c - COLORS) as usize),
            c if c >= TOOLS => self.adjust(|d| d.tool = TOOL_LIST[(c - TOOLS) as usize].0),
            _ => {}
        }
    }

    /// Мышь над записью: точки и полоса времени. `true`, если больше ничего делать не нужно.
    fn movie_mouse(&self, hwnd: HWND, msg: u32, x: i32, y: i32) -> bool {
        if self.seeking.get() {
            match msg {
                WM_MOUSEMOVE => self.seek_to(x),
                WM_LBUTTONUP => unsafe {
                    let _ = ReleaseCapture();
                },
                _ => {}
            }
            return true;
        }
        let press = matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK);
        let over = msg != WM_MOUSELEAVE && inside(&self.view_at.get(), x, y);
        let was = (self.over.replace(over), self.dot.get());
        let dot = self.dot_at(x, y).filter(|_| over).map(|d| (d.0, d.1));
        self.dot.set(dot);
        if was != (over, dot) {
            self.show_movie();
            win::repaint(hwnd);
        }
        if press && let Some((id, end)) = dot {
            self.toggle_dot(id, end);
            return true;
        }
        let bar = self.bar();
        if press && inside(&bar, x, y) {
            if x < self.track().left - px(8, self.dpi.get()) {
                self.toggle_play();
            } else {
                self.seeking.set(true);
                self.hold(true);
                unsafe { SetCapture(hwnd) };
                self.seek_to(x);
            }
            return true;
        }
        false
    }

    /// Что произойдёт по щелчку на точке под мышью.
    fn dot_hint(&self) -> Option<&'static str> {
        let (id, end) = self.dot.get()?;
        let marks = self.marks.borrow();
        let m = marks.iter().find(|m| m.id == id)?;
        Some(t(if m.stuck[end].is_some() {
            T::DotFree
        } else {
            T::DotStick
        }))
    }

    fn adjust(&self, f: impl FnOnce(&mut Drawing)) {
        f(&mut self.drawing.borrow_mut());
        self.buttons();
    }

    fn key(&self, vk: u32) -> bool {
        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        if !down(VK_CONTROL) {
            if vk == VK_SPACE.0 as u32 && self.is_movie() {
                self.toggle_play();
                return true;
            }
            if vk == VK_ESCAPE.0 as u32 {
                self.draw_end(true);
                self.stop_playing();
            }
            return vk == VK_ESCAPE.0 as u32;
        }
        match (vk, down(VK_SHIFT)) {
            (0x4e, _) => app::begin(Mode::Snip),
            (0x43, _) => {
                self.copy();
            }
            (0x53, _) => self.save_as(),
            (0x5a, false) => self.undo(),
            (0x5a, true) | (0x59, _) => self.redo(),
            _ => return false,
        }
        true
    }

    fn paint(&self, hwnd: HWND) {
        let dpi = self.dpi.get();
        let (w, h) = win::client_size(hwnd);
        let (top, bottom) = (self.header(), px(STATUS, dpi));
        let fonts = self.fonts.borrow();
        let th = &self.theme;
        // Каждый пиксель рисуется один раз, поэтому при рисовании ничего не мерцает.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let once = |r: &RECT| {
                ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom);
            };
            if ps.rcPaint.top < top
                && let Ok(mut c) = Canvas::new(w, top)
            {
                let all = rect(0, 0, w, top);
                c.pix().fill(&all, th.panel);
                self.top.paint(&mut c, &fonts, th, dpi);
                self.tools.paint(&mut c, &fonts, th, dpi);
                c.blit(dc, 0, 0, &all);
                once(&all);
            }
            let bar = self.bar();
            if self.is_movie()
                && ps.rcPaint.bottom > bar.top
                && let Ok(mut c) = Canvas::new(w, rh(&bar))
            {
                self.paint_bar(&mut c, &fonts);
                c.blit(dc, 0, bar.top, &rect(0, 0, w, rh(&bar)));
                once(&bar);
            }
            if ps.rcPaint.bottom > h - bottom
                && let Ok(mut c) = Canvas::new(w, bottom)
            {
                let all = rect(0, 0, w, bottom);
                c.pix().fill(&all, th.panel);
                let hint = self.dot_hint().map(|s| (s.to_string(), false));
                let status = self.status.borrow();
                let (s, bad) = hint.as_ref().unwrap_or(&status);
                let r = rect(px(10, dpi), 0, w - px(20, dpi), bottom);
                let ink = if *bad { th.bad } else { th.dim };
                c.text(s, &r, fonts.ui, ink, DT_LEFT | DT_END_ELLIPSIS);
                c.blit(dc, 0, h - bottom, &all);
                once(&rect(0, h - bottom, w, bottom));
            }
            if let Some(v) = &*self.view.borrow() {
                let at = self.view_at.get();
                let c = &v.canvas;
                c.blit(dc, at.left, at.top, &rect(0, 0, c.w, c.h));
                once(&at);
            }
            let br = CreateSolidBrush(colorref(th.bg));
            FillRect(dc, &ps.rcPaint, br);
            let _ = DeleteObject(br.into());
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

/// Какой набор цветов сейчас в ходу.
fn set_of(d: &Drawing) -> usize {
    match (d.tool, d.neon) {
        (Tool::Marker, _) => 2,
        (_, true) => 1,
        _ => 0,
    }
}

fn color(d: &Drawing) -> Color {
    let n = set_of(d);
    // Номер мог прийти из файла настроек, поэтому лишний заменяем первым цветом.
    let ready = SETS[n].get(d.chosen[n]).copied();
    ready.or(d.own[n]).unwrap_or(SETS[n][0]) & 0xff_ffff
}

/// Системное окно выбора цвета.
fn pick_color(owner: HWND, now: Color) -> Option<Color> {
    thread_local! {
        static CUSTOM: Cell<[COLORREF; 16]> = const { Cell::new([COLORREF(0xff_ffff); 16]) };
    }
    let mut custom = CUSTOM.get();
    let mut c = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: colorref(now),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR,
        ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut c) }.as_bool();
    CUSTOM.set(custom);
    // Порядок байтов обратный, и обратное преобразование такое же.
    ok.then(|| colorref(c.rgbResult.0).0)
}

/// Точка на конце пометки: закрашенная прилипла, пустая стоит на месте.
fn dot(p: &mut Pix, at: (f32, f32), k: f32, stuck: bool, hot: bool, th: &Theme) {
    let r = if hot { 8.0 } else { 6.5 } * k;
    p.circle(at.0, at.1, r + 1.0 * k, 0x000000);
    p.circle(at.0, at.1, r, 0xffffff);
    let inner = if stuck { th.accent } else { 0x3a3a3a };
    p.circle(at.0, at.1, r - 2.0 * k, inner);
}

/// Место обычного, не свёрнутого и не развёрнутого, окна.
fn normal_rect(hwnd: HWND) -> RECT {
    if !unsafe { IsIconic(hwnd) }.as_bool() {
        return win::window_rect(hwnd);
    }
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetWindowPlacement(hwnd, &mut p);
    }
    p.rcNormalPosition
}

impl Handler for Home {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(hwnd),
            WM_SIZE => {
                let away = wp.0 as u32 == SIZE_MINIMIZED;
                // В свёрнутом окне запись не идёт и процессор не занимает.
                self.hold(away);
                if !away {
                    self.layout();
                }
            }
            WM_FRAME => self.frame_ready(),
            WM_ASK => self.ask(),
            WM_NEW_SETTINGS => self.follow_language(),
            WM_GETMINMAXINFO => {
                let m = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                let (w, h) = self.outer(self.min_w.get(), self.header() + self.footer());
                m.ptMinTrackSize = POINT { x: w, y: h };
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xffff) as u32;
                self.dpi.set(dpi);
                *self.fonts.borrow_mut() = Fonts::new(dpi);
                self.buttons();
                let r = unsafe { *(lp.0 as *const RECT) };
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, rw(&r), rh(&r), flags);
                }
                self.layout();
            }
            WM_SETCURSOR => {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                    let _ = ScreenToClient(hwnd, &mut p);
                }
                let client = (lp.0 & 0xffff) as u32 == HTCLIENT;
                if !client || !inside(&self.view_at.get(), p.x, p.y) {
                    return None;
                }
                let shape = if self.dot.get().is_some() {
                    IDC_HAND
                } else {
                    IDC_CROSS
                };
                unsafe { SetCursor(LoadCursorW(None, shape).ok()) };
                return Some(LRESULT(1));
            }
            WM_TIMER if wp.0 == RETRY => {
                self.copy();
            }
            WM_TIMER if wp.0 == PLAY && self.is_movie() => {
                let running = self
                    .movie
                    .borrow()
                    .as_ref()
                    .is_some_and(|m| !m.paused && !m.held);
                if running && self.drawing.borrow().animation.is_some() {
                    self.show_movie();
                } else if running {
                    self.invalidate_bar();
                }
            }
            WM_TIMER if wp.0 == PLAY => self.play(),
            WM_KEYDOWN => {
                if !self.key(wp.0 as u32) {
                    return None;
                }
            }
            // Если программа остаётся в трее, рисунок не теряется вместе с окном.
            WM_CLOSE if !app::cfg().exit_on_close => self.hide(),
            WM_CLOSE => {
                self.draw_end(false);
                return None;
            }
            // Мышь отпустили или её забрало другое окно.
            WM_CAPTURECHANGED => {
                if self.seeking.replace(false) {
                    self.hold(false);
                }
                self.draw_end(false);
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSELEAVE => {
                let (x, y) = lparam_xy(lp);
                let drawing = self.current.borrow().is_some();
                if drawing {
                    match msg {
                        WM_MOUSEMOVE => self.draw_move(x, y),
                        WM_LBUTTONUP => unsafe {
                            let _ = ReleaseCapture();
                        },
                        _ => {}
                    }
                    return Some(LRESULT(0));
                }
                if self.is_movie() && self.movie_mouse(hwnd, msg, x, y) {
                    return Some(LRESULT(0));
                }
                if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK)
                    && inside(&self.view_at.get(), x, y)
                {
                    self.draw_start(x, y);
                    return Some(LRESULT(0));
                }
                let a = self.top.mouse(hwnd, msg, wp, lp);
                let b = self.tools.mouse(hwnd, msg, wp, lp);
                if let Some(id) = a.or(b)
                    && let Some(me) = self.me.upgrade()
                {
                    me.click(id);
                }
            }
            // Спрятанному в трей окну проигрывать запись незачем.
            WM_SHOWWINDOW => {
                self.hold(wp.0 == 0);
                return None;
            }
            WM_DESTROY => {
                self.stop_placing();
                self.gone.store(true, Relaxed);
                if self.searching.replace(0) > 0 {
                    // Ждать уже некому: собираем запись со стрелкой, которая стоит на месте.
                    self.search.borrow().store(true, Relaxed);
                    self.stale.set(true);
                }
                self.save_all();
                let movie = self.movie.take();
                drop(movie);
                let (pos, drawing) = self.habits();
                app::home_closed(pos, drawing);
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
