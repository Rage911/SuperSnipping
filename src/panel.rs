//! Окно с текстом: перевод снимка, распознанный текст или закреплённая область.

use crate::api::{Access, Event, NOTHING_NEW, Offer};
use crate::app::{self, Note};
use crate::capture::grab_shot;
use crate::config::{Reader, Service};
use crate::draw::{Canvas, Fonts, Theme, colorref};
use crate::frame::Frame;
use crate::i18n::{T, t, tf};
use crate::layer::{self, Layer};
use crate::live::{self, Live, News, View as LiveView};
use crate::record::{Finished, Kind, Recorder};
use crate::shot::Shot;
use crate::strip::{Btn, Face, HEIGHT, Strip, popup};
use crate::translate::{self, Order, Task};
use crate::util::*;
use crate::win::{self, Handler, Spec};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{EM_REPLACESEL, EM_SETRECT, SetWindowTheme, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w as wide};

/// Меню способа перевода: промпт или язык, а ниже сервисы.
const WAY: u16 = 1;
const RETRY: u16 = 2;
const COPY: u16 = 3;
const TOP: u16 = 4;
const SHOOT: u16 = 5;
const COPY_IMAGE: u16 = 6;
const RECORD: u16 = 7;
const LANGUAGE: u16 = 8;
const VIA_AI: u16 = 9;
const UNPIN: u16 = 10;
const RECORD_FORMAT: u16 = 12;
const SETTINGS: u16 = 11;
// Кнопки, которые появляются, когда нынешний способ не сработал.
const DOWNLOAD: u16 = 13;
const USE_LOCAL: u16 = 14;
const USE_MYMEMORY: u16 = 15;
const ADD_LANGUAGE: u16 = 16;
/// Живой перевод, где его показывать и на какой язык.
const LIVE: u16 = 17;
const LIVE_WHERE: u16 = 18;
const LIVE_TO: u16 = 19;

const TICK: usize = 1;
/// Пока перевод лежит поверх чата, окно и рамка видны, только если мышь рядом.
const HOVER: usize = 2;
const COME: Duration = Duration::from_millis(250);
const LEAVE: Duration = Duration::from_millis(1200);
const STATUS: i32 = 26;
const QUEUE_MAX: usize = 10;
/// Сколько прошлых ответов показывать модели ради единых имён и терминов.
const HISTORY: usize = 3;

enum Msg {
    /// Весть от живого перевода с таким номером.
    Live(u32, News),
    Ai(Event),
    Ocr(std::result::Result<Option<String>, String>),
}

/// Снимок и сколько раз его уже не удалось перевести.
type Waiting = (Arc<Shot>, u8);

struct Chat {
    frame: Rc<Frame>,
    queue: RefCell<VecDeque<Waiting>>,
    /// Последний снимок, который модель успешно обработала.
    done: RefCell<Option<Arc<Shot>>>,
    running: RefCell<Option<Waiting>>,
    last_hash: Cell<u64>,
    /// Снимок, язык которого не определился: его переведут, когда выберут язык или сервис.
    puzzled: RefCell<Option<Waiting>>,
    history: RefCell<VecDeque<String>>,
    recorder: RefCell<Option<Recorder>>,

    /// Промпт, модель и адрес, с которыми переводили в прошлый раз.
    used: RefCell<Vec<String>>,
    live: Lively,
}

/// Всё, что относится к живому переводу.
struct Lively {
    engine: RefCell<Option<Live>>,
    /// Номер нынешнего запуска: вести от прежних не нужны.
    number: Cell<u32>,
    layer: RefCell<Option<Rc<Layer>>>,
    view: RefCell<Option<Arc<LiveView>>>,
    /// Нынешний движок для записи экрана: за время записи он может смениться.
    slot: live::Slot,
    /// Языки, для которых нужно согласие на загрузку модели, и что именно загружать.
    need: RefCell<Vec<(&'static str, String)>>,
    /// Последняя ошибка: при каждой новой попытке она приходит снова.
    error: RefCell<String>,
    /// Окно позвали нарочно: оно ждёт, пока к нему подведут мышь.
    called: Cell<bool>,
    /// Место окна до того, как оно сжалось до одних кнопок.
    full: Cell<Option<RECT>>,
    /// Рядом ли мышь и с какого времени.
    near: Cell<(bool, Instant)>,
    hidden: Cell<bool>,
    /// Открыто меню одной из кнопок.
    menu: Cell<bool>,
}

impl Default for Lively {
    fn default() -> Lively {
        Lively {
            engine: RefCell::default(),
            number: Cell::new(0),
            layer: RefCell::default(),
            view: RefCell::default(),
            slot: live::Slot::default(),
            need: RefCell::default(),
            error: RefCell::default(),
            called: Cell::new(false),
            full: Cell::new(None),
            near: Cell::new((true, Instant::now())),
            hidden: Cell::new(false),
            menu: Cell::new(false),
        }
    }
}

enum View {
    /// Снимок меняется, когда окно показывает переводы всех новых снимков подряд.
    Translate(RefCell<Arc<Shot>>),
    Text(Arc<Shot>),
    Chat(Chat),
}

pub struct Panel {
    me: Weak<Panel>,
    hwnd: Cell<HWND>,
    edit: Cell<HWND>,
    strip: Strip,
    fonts: RefCell<Fonts>,
    theme: Theme,
    dpi: Cell<u32>,
    min_w: Cell<i32>,
    view: View,
    tx: Sender<(u32, Msg)>,
    rx: Receiver<(u32, Msg)>,
    cancel: RefCell<Arc<AtomicBool>>,
    job: Cell<u32>,
    /// Весь показанный текст и место, с которого начался текущий ответ.
    text: RefCell<String>,
    reply_at: Cell<usize>,
    /// Начало ответа придержано: возможно, это метка «ничего нового».
    held: RefCell<Option<String>>,
    status: RefCell<(String, bool)>,
    /// Сколько ещё не заменять состояние счётчиком записи.
    status_until: Cell<Option<Instant>>,
    busy: Cell<bool>,
    on_top: Cell<bool>,
    /// Окно двигали или растягивали руками.
    moved: Cell<bool>,
    ocr_tag: RefCell<Option<String>>,
    /// На какой язык переводили в прошлый раз.
    ran_to: Cell<&'static str>,
    /// Что предложить вместо способа, который не сработал.
    offer: Cell<Option<Offer>>,
    /// Человек разрешил загрузить модель для следующего перевода.
    approved: Cell<bool>,
    /// Нынешний перевод начат с таким разрешением.
    granted: Cell<bool>,
    /// Окно закрыто.
    gone: Arc<AtomicBool>,
    /// Каким окно открылось: если его не трогали, запоминать нечего.
    opened: Cell<RECT>,
}

impl Panel {
    pub fn translate(at: &RECT, shot: Shot) -> Result<Rc<Panel>> {
        let view = View::Translate(RefCell::new(Arc::new(shot)));
        let p = Panel::open(at, view, T::TranslateTitle, true)?;
        p.run_translate();
        Ok(p)
    }

    /// Окно для переводов подряд. Фокус не отбирает: человек продолжает делать снимки.
    pub fn follow(at: &RECT, shot: Shot) -> Result<Rc<Panel>> {
        let view = View::Translate(RefCell::new(Arc::new(shot)));
        let p = Panel::open(at, view, T::TranslateTitle, false)?;
        p.run_translate();
        Ok(p)
    }

    /// Переводит в этом же окне следующий снимок. Пока окно не двигали руками, оно держится
    /// рядом с `at`.
    pub fn next(&self, at: &RECT, shot: Shot) {
        let View::Translate(now) = &self.view else {
            return;
        };
        now.replace(Arc::new(shot));
        // Модель уже разрешили загрузить: из-за нового снимка второй раз не спрашиваем.
        if self.busy.get() && self.granted.get() {
            self.approved.set(true);
        }
        let hwnd = self.hwnd.get();
        self.surface();
        unsafe {
            let own = self.moved.get() || app::cfg().remember_place;
            if !own && !IsZoomed(hwnd).as_bool() {
                // На мониторе с другим масштабом окно сразу меняет размер, и место ищем снова.
                for _ in 0..2 {
                    let dpi = self.dpi.get();
                    let w = px(460, dpi).max(self.min_w.get());
                    let r = place_beside(at, w, px(380, dpi), px(10, dpi));
                    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, rw(&r), rh(&r), flags);
                    if self.dpi.get() == dpi {
                        break;
                    }
                }
            }
        }
        self.run_translate();
    }

    /// Показывает окно поверх других, не забирая фокус.
    pub fn surface(&self) {
        let hwnd = self.hwnd.get();
        unsafe {
            // Развёрнутое окно этот вызов вернул бы к обычному размеру.
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            if !self.on_top.get() {
                let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            }
        }
    }

    pub fn text(at: &RECT, shot: Shot) -> Result<Rc<Panel>> {
        let p = Panel::open(at, View::Text(Arc::new(shot)), T::TextTitle, true)?;
        p.run_ocr();
        Ok(p)
    }

    pub fn chat(area: &RECT) -> Result<Rc<Panel>> {
        // О движении рамки узнаёт главное окно программы и передаёт это панели.
        let frame = Frame::new(area, app::hwnd())?;
        let chat = Chat {
            frame: frame.clone(),
            queue: RefCell::default(),
            done: RefCell::default(),
            running: RefCell::default(),
            last_hash: Cell::new(0),
            puzzled: RefCell::default(),
            history: RefCell::default(),
            recorder: RefCell::default(),

            used: RefCell::default(),
            live: Lively::default(),
        };
        let res = Panel::open(&inflate(area, 6), View::Chat(chat), T::AreaTitle, false);
        match &res {
            Ok(p) if app::cfg().live => p.start_live(),
            Ok(p) => p.set_status(t(T::AreaReady), false),
            Err(_) => win::destroy(frame.hwnd.get()),
        }
        res
    }

    // ---- Живой перевод ----

    pub fn is_live(&self) -> bool {
        self.chat_state()
            .is_some_and(|c| c.live.engine.borrow().is_some())
    }

    /// Перевод лежит поверх области, а не в этом окне.
    fn is_over(&self) -> bool {
        self.is_live() && !app::cfg().live_in_window
    }

    fn toggle_live(&self) {
        let on = !self.is_live();
        app::update_cfg(|c| c.live = on);
        if on {
            self.start_live();
        } else {
            self.stop_live();
        }
    }

    /// Возвращает развёрнутому окну обычный размер: иначе он смешался бы с размером полоски кнопок.
    fn unzoom(&self) {
        let hwnd = self.hwnd.get();
        unsafe {
            if IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    fn start_live(&self) {
        let Some(c) = self.chat_state() else { return };
        self.unzoom();
        // Начатый перевод текстом больше не нужен.
        self.cancel.borrow().store(true, Relaxed);
        self.job.set(self.job.get() + 1);
        self.busy.set(false);
        let running = c.running.borrow_mut().take();
        if running.is_some() {
            // Недоделанный снимок потом можно будет перевести снова.
            c.last_hash.set(0);
            self.drop_reply();
        }
        if !app::cfg().live_in_window && c.live.layer.borrow().is_none() {
            match Layer::new() {
                Ok(l) => *c.live.layer.borrow_mut() = Some(l),
                Err(e) => {
                    // Окно должно остаться рабочим, а не застрять на полпути.
                    app::update_cfg(|c| c.live = false);
                    self.stop_live();
                    let s = format!("{}\n{}", t(T::ErrCapture), e.message());
                    return self.set_status(&s, true);
                }
            }
        }
        self.run_live();
        c.live.near.set((true, Instant::now()));
        // Ширина окна зависит от того, какие кнопки остались.
        self.buttons();
        self.shape_live();
        unsafe {
            SetTimer(Some(self.hwnd.get()), HOVER, 100, None);
        }
    }

    /// Запускает движок с нынешними настройками вместо прежнего.
    fn run_live(&self) {
        let Some(c) = self.chat_state() else { return };
        let number = c.live.number.get() + 1;
        c.live.number.set(number);
        c.live.need.borrow_mut().clear();
        c.live.error.borrow_mut().clear();
        let (tx, hwnd) = (self.tx.clone(), self.hwnd.get().0 as isize);
        let tell = move |n| {
            if tx.send((0, Msg::Live(number, n))).is_ok() {
                post(hwnd, WM_EVENTS, 0, 0);
            }
        };
        let old = c.live.engine.borrow_mut().take();
        drop(old);
        let new = Live::start(c.frame.area(), (*app::cfg()).clone(), tell);
        live::put(&c.live.slot, Some(new.shared()));
        *c.live.engine.borrow_mut() = Some(new);
        self.set_status(t(T::Recognizing), false);
        // Прежний перевод больше не нужен, а новому может оказаться нечего показать.
        self.show_view();
    }

    fn stop_live(&self) {
        let Some(c) = self.chat_state() else { return };
        self.end_live();
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), HOVER);
        }
        self.reveal();
        self.unzoom();
        self.shape_live();
        if c.recorder.borrow().is_none() {
            self.set_status(t(T::AreaReady), false);
        }
        self.buttons();
    }

    /// Останавливает движок и убирает слой; само окно не трогает.
    fn end_live(&self) {
        let Some(c) = self.chat_state() else { return };
        c.live.number.set(c.live.number.get() + 1);
        c.live.need.borrow_mut().clear();
        live::put(&c.live.slot, None);
        let engine = c.live.engine.borrow_mut().take();
        let layer = c.live.layer.borrow_mut().take();
        let view = c.live.view.borrow_mut().take();
        drop((engine, view));
        if let Some(l) = layer {
            l.close();
        }
    }

    /// Поверх чата от окна остаются одни кнопки, а перевод в окне получает размер области.
    fn shape_live(&self) {
        let Some(c) = self.chat_state() else { return };
        let hwnd = self.hwnd.get();
        let live = self.is_live();
        unsafe {
            let _ = ShowWindow(self.edit.get(), if live { SW_HIDE } else { SW_SHOWNA });
        }
        let r = win::window_rect(hwnd);
        let full = c.live.full.get().unwrap_or(r);
        let (w, h) = if live {
            c.live.full.set(Some(full));
            let (cw, ch) = win::client_size(hwnd);
            let bars = px(HEIGHT + STATUS, self.dpi.get()) + rh(&r) - ch;
            if self.is_over() {
                (self.min_w.get(), bars)
            } else {
                let a = c.frame.area();
                ((rw(&a) + rw(&r) - cw).max(self.min_w.get()), rh(&a) + bars)
            }
        } else {
            c.live.full.set(None);
            (rw(&full), rh(&full))
        };
        let wa = work_area(&r);
        let (w, h) = (w.min(rw(&wa)), h.min(rh(&wa)));
        let x = r.left.min(wa.right - w).max(wa.left);
        let y = r.top.min(wa.bottom - h).max(wa.top);
        let mut to = rect(x, y, w, h);
        // Выросшее окно не должно само наехать на оригинал.
        let area = inflate(&c.frame.area(), 6);
        if live && intersect(&r, &area).is_none() && intersect(&to, &area).is_some() {
            to = place_beside(&area, w, h, px(10, self.dpi.get()));
        }
        unsafe {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, to.left, to.top, rw(&to), rh(&to), flags);
        }
        self.layout();
    }

    fn live_news(&self, n: News) {
        let Some(c) = self.chat_state() else { return };
        match n {
            News::Frame => {}
            News::Read => self.reading_done(),
            News::Status(s, bad) => {
                let asked = !c.live.need.borrow().is_empty();
                // Та же ошибка повторяется при каждой попытке: показывать ради неё окно снова
                // не нужно.
                let again = bad && *c.live.error.borrow() == s;
                if bad || s.is_empty() {
                    c.live.error.replace(s.clone());
                }
                if s.is_empty() && asked {
                    // Одна модель загрузилась, а о другой ещё не ответили.
                    self.ask_model();
                } else if s.is_empty() {
                    // Прежнее сообщение устарело.
                    self.show_status("", false);
                } else if again {
                    // Её могло сменить сообщение о загрузке.
                    if *self.status.borrow() != (one_line(&s), true) {
                        self.status_until.set(None);
                        self.show_status(&s, true);
                    }
                } else {
                    self.set_status(&s, bad);
                }
            }
            News::Need(language, what) => {
                c.live.need.borrow_mut().push((language, what));
                self.ask_model();
            }
        }
    }

    /// Показывает, какую модель нужно загрузить. Языков может быть несколько: они идут по одному.
    fn ask_model(&self) {
        let Some(c) = self.chat_state() else { return };
        let what = c.live.need.borrow().first().map(|n| n.1.clone());
        if let Some(what) = what {
            self.set_status(&tf(T::AskModel, &what), false);
            // Вопрос должен успеть попасться на глаза, но отвечать на него не обязательно.
            let until = Instant::now() + Duration::from_secs(12);
            self.status_until.set(Some(until));
            if app::snipping() {
                c.live.called.set(true);
            } else {
                self.reveal();
            }
        }
        self.buttons();
    }

    fn reading_done(&self) {
        if self.status.borrow().0 == t(T::Recognizing) {
            self.show_status("", false);
        }
    }

    /// Показывает последний кадр живого перевода.
    fn show_view(&self) {
        let Some(c) = self.chat_state() else { return };
        let view = c.live.engine.borrow().as_ref().and_then(Live::view);
        // Пока область двигали, мог прийти кадр с прежнего места.
        let area = c.frame.area();
        let same = |v: &Arc<LiveView>| {
            (v.area.left, v.area.top) == (area.left, area.top)
                && (rw(&v.area), rh(&v.area)) == (rw(&area), rh(&area))
        };
        // Затемнённый экран, на котором выделяют снимок, переводить не нужно.
        let view = view.filter(|v| same(v) && !app::snipping());
        let layer = c.live.layer.borrow().clone();
        if let Some(l) = layer {
            match &view {
                Some(v) => l.show(v, self.hwnd.get()),
                None => l.hide(),
            }
        }
        *c.live.view.borrow_mut() = view;
        if !self.is_over() {
            let (w, h) = win::client_size(self.hwnd.get());
            let dpi = self.dpi.get();
            let body = rect(0, px(HEIGHT, dpi), w, h - px(HEIGHT + STATUS, dpi));
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd.get()), Some(&body), false);
            }
        }
    }

    /// Показывает окно и рамку, когда мышь рядом, и прячет, когда она ушла.
    fn hover(&self) {
        let Some(c) = self.chat_state() else { return };
        // Пока выделяют снимок, окно и рамка только мешали бы.
        if !self.is_over() || app::snipping() {
            return;
        }
        let layer = c.live.layer.borrow().clone();
        if let Some(l) = layer.filter(|_| !c.live.menu.get()) {
            l.keep_above(&c.frame.area(), &[c.frame.hwnd.get(), self.hwnd.get()]);
        }
        let (x, y) = cursor();
        let own = win::window_rect(self.hwnd.get());
        let hidden = c.live.hidden.get();
        let over = inside(&inflate(&c.frame.bounds(), 6), x, y)
            || !hidden && inside(&inflate(&own, 6), x, y);
        if over {
            c.live.called.set(false);
        }
        let held = unsafe { GetCapture() };
        // Ошибку и вопрос нужно успеть прочитать, но висеть вечно они не должны.
        let read = self.status_until.get().is_none_or(|t| Instant::now() >= t);
        let asked = !c.live.need.borrow().is_empty();
        let needed = c.live.menu.get()
            || c.live.called.get()
            || (asked || self.status.borrow().1) && !read
            || held == self.hwnd.get()
            || held == c.frame.hwnd.get();
        let near = needed || over;
        let (was, since) = c.live.near.get();
        if was != near {
            return c.live.near.set((near, Instant::now()));
        }
        if near && hidden && (needed || since.elapsed() >= COME) {
            self.reveal();
        } else if !near && !hidden && since.elapsed() >= LEAVE {
            c.live.hidden.set(true);
            // Красная рамка напоминает, что идёт запись.
            c.frame.show(c.recorder.borrow().is_some());
            unsafe {
                let _ = ShowWindow(self.hwnd.get(), SW_HIDE);
            }
        }
    }

    fn reveal(&self) {
        let Some(c) = self.chat_state() else { return };
        if c.live.hidden.replace(false) {
            c.frame.show(true);
            unsafe {
                let _ = ShowWindow(self.hwnd.get(), SW_SHOWNOACTIVATE);
            }
            win::raise(c.frame.hwnd.get());
            win::raise(self.hwnd.get());
        }
        c.live.near.set((true, Instant::now()));
    }

    /// Меню: в этом окне или поверх оригинала.
    fn choose_where(&self) {
        let own = app::cfg().live_in_window;
        let items = [
            (2, t(T::LiveInWindow).to_string(), own),
            (1, t(T::LiveOver).to_string(), !own),
        ];
        let at = self.strip.below(self.hwnd.get(), LIVE_WHERE);
        let own = match popup(self.hwnd.get(), at, &items) {
            1 => false,
            2 => true,
            _ => return,
        };
        app::update_cfg(|c| (c.live, c.live_in_window) = (true, own));
        if self.is_live() {
            self.end_live();
            self.reveal();
        }
        self.start_live();
    }

    fn choose_live_language(&self) {
        let now = app::cfg().target();
        let names = crate::i18n::NAMES.iter().enumerate();
        let items: Vec<_> = names
            .map(|(i, (code, name))| (i + 1, name.to_string(), *code == now))
            .collect();
        let at = self.strip.below(self.hwnd.get(), LIVE_TO);
        let n = popup(self.hwnd.get(), at, &items);
        if n > 0 {
            // О новом языке узнают все окна, и это тоже.
            app::choose(|c| c.target = crate::i18n::NAMES[n - 1].0.into());
        }
    }

    /// Рисует живой перевод внутри окна.
    fn paint_view(&self, dc: HDC, body: &RECT) {
        let Ok(mut c) = Canvas::new(rw(body), rh(body)) else {
            return;
        };
        let all = rect(0, 0, c.w, c.h);
        c.pix().fill(&all, self.theme.bg);
        let view = self.chat_state().and_then(|c| c.live.view.borrow().clone());
        if let Some(v) = view {
            let p = &v.picture;
            let k = (c.w as f64 / p.w as f64).min(c.h as f64 / p.h as f64);
            let (w, h) = ((p.w as f64 * k) as i32, (p.h as f64 * k) as i32);
            if let Ok(mut from) = Canvas::new(p.w, p.h) {
                from.pixels_mut().copy_from_slice(&p.px);
                unsafe {
                    SetStretchBltMode(c.dc, HALFTONE);
                    let (x, y) = ((c.w - w) / 2, (c.h - h) / 2);
                    let src = Some(from.dc);
                    let _ = StretchBlt(c.dc, x, y, w, h, src, 0, 0, p.w, p.h, SRCCOPY);
                }
            }
        }
        c.blit(dc, body.left, body.top, &all);
    }

    /// `active`: окно забирает фокус.
    fn open(at: &RECT, view: View, title: T, active: bool) -> Result<Rc<Panel>> {
        let p = Panel::open_window(at, view, title, active)?;
        app::panel_opened();
        Ok(p)
    }

    fn open_window(at: &RECT, view: View, title: T, active: bool) -> Result<Rc<Panel>> {
        // Окно перевода может открываться там, где его оставили.
        let cfg = app::cfg();
        let kept = matches!(view, View::Translate(_))
            .then_some(cfg.translation_window)
            .flatten()
            .filter(|_| cfg.remember_place)
            .map(fit_place);
        let dpi = dpi_at(kept.as_ref().unwrap_or(at));
        let theme = Theme::system();
        let (tx, rx) = channel();
        let p = Rc::new_cyclic(|me| Panel {
            me: me.clone(),
            hwnd: Cell::new(HWND::default()),
            edit: Cell::new(HWND::default()),
            strip: Strip::new(),
            fonts: RefCell::new(Fonts::new(dpi)),
            theme,
            dpi: Cell::new(dpi),
            min_w: Cell::new(0),
            view,
            tx,
            rx,
            cancel: RefCell::default(),
            job: Cell::new(0),
            text: RefCell::default(),
            reply_at: Cell::new(0),
            held: RefCell::new(None),
            status: RefCell::default(),
            status_until: Cell::new(None),
            busy: Cell::new(false),
            on_top: Cell::new(true),
            moved: Cell::new(false),
            ocr_tag: RefCell::new(None),
            ran_to: Cell::new(""),
            offer: Cell::new(None),
            approved: Cell::new(false),
            granted: Cell::new(false),
            gone: Arc::default(),
            opened: Cell::new(RECT::default()),
        });
        let (w, h) = (px(460, dpi), px(380, dpi));
        let hwnd = win::create(
            Spec {
                title: t(title),
                style: WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                ex: WS_EX_TOPMOST,
                rect: kept.unwrap_or_else(|| place_beside(at, w, h, px(10, dpi))),
                owner: None,
                dialog: false,
            },
            p.clone(),
        )?;
        p.hwnd.set(hwnd);
        win::dark_title(hwnd, theme.dark);
        p.create_edit(hwnd)?;
        p.buttons();
        // Под кнопки окно могло стать шире, чем задумано: тогда ищем ему место заново.
        let r = match kept {
            Some(k) => free_place(k, hwnd, px(28, dpi)),
            None => place_beside(at, w.max(p.min_w.get()), h, px(10, dpi)),
        };
        unsafe {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, r.left, r.top, rw(&r), rh(&r), flags);
        }
        p.layout();
        p.opened.set(win::window_rect(hwnd));
        p.hide_from_capture();
        unsafe {
            // Закреплённая область не должна отбирать фокус у чата.
            if active {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        Ok(p)
    }

    fn chat_state(&self) -> Option<&Chat> {
        match &self.view {
            View::Chat(c) => Some(c),
            _ => None,
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    pub fn close(&self) {
        win::destroy(self.hwnd.get());
    }

    // ---- Текстовое поле ----

    fn create_edit(&self, parent: HWND) -> Result<()> {
        unsafe {
            LoadLibraryW(wide!("Msftedit.dll"))?;
            let style = WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_NOHIDESEL) as u32);
            let e = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                MSFTEDIT_CLASS,
                PCWSTR::null(),
                style,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                Some(win::instance()),
                None,
            )?;
            self.edit.set(e);
            if self.theme.dark {
                let _ = SetWindowTheme(e, wide!("DarkMode_Explorer"), PCWSTR::null());
            }
            self.send(EM_SETBKGNDCOLOR, 0, colorref(self.theme.bg).0 as isize);
            self.send(EM_EXLIMITTEXT, 0, 16 << 20);
        }
        self.edit_format();
        Ok(())
    }

    fn send(&self, msg: u32, wp: usize, lp: isize) -> isize {
        unsafe { SendMessageW(self.edit.get(), msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
    }

    fn edit_format(&self) {
        let mut cf = CHARFORMAT2W::default();
        cf.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
        cf.Base.dwMask = CFM_COLOR | CFM_FACE | CFM_SIZE;
        cf.Base.crTextColor = colorref(self.theme.text);
        // Размер задаётся в двадцатых долях пункта: 11 пунктов.
        cf.Base.yHeight = 220;
        for (d, s) in cf.Base.szFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
            *d = s;
        }
        let p = &cf as *const _ as isize;
        self.send(EM_SETCHARFORMAT, SCF_DEFAULT as usize, p);
        self.send(EM_SETCHARFORMAT, SCF_ALL as usize, p);
    }

    fn append(&self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.text.borrow_mut().push_str(s);
        let s = w(&s.replace("\r\n", "\n").replace('\n', "\r"));
        let chat = self.chat_state().is_some();
        let mut sel = CHARRANGE::default();
        let mut scroll = POINT::default();
        self.send(EM_EXGETSEL, 0, &mut sel as *mut _ as isize);
        self.send(EM_GETSCROLLPOS, 0, &mut scroll as *mut _ as isize);
        self.send(WM_SETREDRAW, 0, 0);
        let end = CHARRANGE {
            cpMin: i32::MAX,
            cpMax: i32::MAX,
        };
        self.send(EM_EXSETSEL, 0, &end as *const _ as isize);
        self.send(EM_REPLACESEL, 0, s.as_ptr() as isize);
        if sel.cpMin != sel.cpMax {
            // Не сбиваем выделение, которое человек сделал во время ответа.
            self.send(EM_EXSETSEL, 0, &sel as *const _ as isize);
            self.send(EM_SETSCROLLPOS, 0, &scroll as *const _ as isize);
        } else if chat {
            self.send(WM_VSCROLL, SB_BOTTOM.0 as usize, 0);
        } else {
            self.send(EM_SETSCROLLPOS, 0, &scroll as *const _ as isize);
        }
        self.send(WM_SETREDRAW, 1, 0);
        win::repaint(self.edit.get());
    }

    fn set_text(&self, s: &str) {
        self.text.borrow_mut().clear();
        self.send(WM_SETTEXT, 0, w("").as_ptr() as isize);
        self.append(s);
    }

    /// Убирает неудавшийся ответ, оставляя прежний текст.
    fn drop_reply(&self) {
        let keep = {
            let s = self.text.borrow();
            s[..self.reply_at.get().min(s.len())].to_string()
        };
        self.set_text(&keep);
    }

    fn set_status(&self, s: &str, bad: bool) {
        // Во время записи сообщение должно успеть попасться на глаза, особенно ошибка.
        let hold = Duration::from_secs(if bad { 8 } else { 3 });
        self.status_until.set(Some(Instant::now() + hold));
        self.show_status(s, bad);
    }

    fn show_status(&self, s: &str, bad: bool) {
        *self.status.borrow_mut() = (one_line(s), bad);
        win::repaint(self.hwnd.get());
    }

    // ---- Работа с AI и распознаванием ----

    fn spawn(&self, task: Task) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(cancel.clone()).store(true, Relaxed);
        let job = self.job.get() + 1;
        self.job.set(job);
        self.busy.set(true);
        let order = Order {
            cfg: (*app::cfg()).clone(),
            task,
            tag: self.ocr_tag.borrow().clone(),
            approved: self.approved.take(),
            gone: self.gone.clone(),
        };
        self.granted.set(order.approved);
        let (tx, hwnd) = (self.tx.clone(), self.hwnd.get().0 as isize);
        std::thread::spawn(move || {
            translate::run(&order, &cancel, &mut |e| {
                if tx.send((job, Msg::Ai(e))).is_ok() {
                    post(hwnd, WM_EVENTS, 0, 0);
                }
            });
        });
    }

    fn begin_reply(&self) {
        self.reply_at.set(self.text.borrow().len());
        *self.held.borrow_mut() = None;
        self.offer.set(None);
        self.set_status(t(T::Translating), false);
    }

    fn run_translate(&self) {
        let View::Translate(shot) = &self.view else {
            return;
        };
        let shot = shot.borrow().clone();
        self.ran_to.set(app::cfg().target());
        self.set_text("");
        self.begin_reply();
        self.spawn(Task::Snip(shot));
        self.buttons();
    }

    fn run_ocr(&self) {
        let View::Text(shot) = &self.view else {
            return;
        };
        self.cancel.borrow().store(true, Relaxed);
        self.offer.set(None);
        self.set_text("");
        self.set_status(t(T::Recognizing), false);
        let job = self.job.get() + 1;
        self.job.set(job);
        self.busy.set(true);
        self.buttons();
        let (shot, tag) = (shot.clone(), self.ocr_tag.borrow().clone());
        let (tx, hwnd) = (self.tx.clone(), self.hwnd.get().0 as isize);
        std::thread::spawn(move || {
            let r = crate::ocr::recognize(&shot, tag.as_deref()).map_err(|e| e.message());
            if tx.send((job, Msg::Ocr(r))).is_ok() {
                post(hwnd, WM_EVENTS, 0, 0);
            }
        });
    }

    fn run_ai_text(&self) {
        let View::Text(shot) = &self.view else {
            return;
        };
        self.set_text("");
        self.begin_reply();
        self.set_status(t(T::Recognizing), false);
        self.spawn(Task::Text(shot.clone()));
        self.buttons();
    }

    /// Снимает закреплённую область и отправляет её на перевод.
    pub fn shoot(&self) {
        let Some(c) = self.chat_state() else { return };
        // Живой перевод и так всё показывает.
        if self.is_live() {
            return;
        }
        let shot = match grab_shot(&c.frame.area()) {
            Ok(s) => Arc::new(s),
            Err(e) => {
                let s = format!("{}\n{}", t(T::ErrCapture), e.message());
                return self.set_status(&s, true);
            }
        };
        let hash = shot.hash();
        // С другим промптом или моделью ту же картинку нужно перевести заново.
        let changed = *c.used.borrow() != self.recipe();
        let same = c.last_hash.replace(hash) == hash && !changed;
        // Способ перевода сменили в параметрах: снимок, с которым не справился прежний, первый.
        if changed && let Some(p) = c.puzzled.borrow_mut().take() {
            c.queue.borrow_mut().push_front(p);
        }
        let waiting = {
            let mut q = c.queue.borrow_mut();
            let queued = q.back().is_some_and(|(s, _)| s.hash() == hash);
            if !same && !queued {
                if q.len() >= QUEUE_MAX {
                    q.pop_front();
                }
                q.push_back((shot, 0));
            }
            q.len()
        };
        if self.busy.get() {
            if !same {
                self.set_status(&tf(T::Queued, &waiting.to_string()), false);
            }
            return;
        }
        // В очереди могли остаться снимки после ошибки: начинаем с самого старого.
        let next = c.queue.borrow_mut().pop_front();
        match next {
            Some(s) => self.run_chat(s),
            None => self.set_status(t(T::AreaSame), false),
        }
    }

    fn run_chat(&self, next: Waiting) {
        let Some(c) = self.chat_state() else { return };
        let shot = next.0.clone();
        *c.running.borrow_mut() = Some(next);
        *c.puzzled.borrow_mut() = None;
        // Прежние ответы даны по другому промпту или другой моделью: начинаем с чистого листа.
        let now = self.recipe();
        if *c.used.borrow() != now {
            *c.used.borrow_mut() = now;
            *c.done.borrow_mut() = None;
            c.history.borrow_mut().clear();
        }
        self.begin_reply();
        let before = c.done.borrow().clone();
        // Меткой «ничего нового» отвечают только модели AI.
        if before.is_some() && app::cfg().service.is_ai() {
            *self.held.borrow_mut() = Some(String::new());
        }
        let earlier = c.history.borrow().iter().cloned().collect();
        self.spawn(Task::Area(before, shot, earlier));
        self.buttons();
    }

    /// Повторяет перевод другим способом.
    /// Загружает модель, которой не хватило, и переводит снова.
    pub fn approve(&self) {
        if self.offer.get() == Some(Offer::Download) {
            self.approved.set(true);
            self.again();
        }
    }

    fn again(&self) {
        match &self.view {
            View::Translate(_) => self.run_translate(),
            View::Text(_) => self.buttons(),
            View::Chat(c) => {
                // Идёт перевод: очередь дождётся его конца.
                if self.busy.get() {
                    return self.buttons();
                }
                let next = c.puzzled.borrow_mut().take();
                let next = next.or_else(|| c.queue.borrow_mut().pop_front());
                match next {
                    Some(s) => self.run_chat(s),
                    None => self.buttons(),
                }
            }
        }
    }

    /// То, от чего зависит перевод, кроме самой картинки.
    fn recipe(&self) -> Vec<String> {
        let cfg = app::cfg();
        let mut v = vec![
            format!("{:?} {:?}", cfg.service, cfg.reader()),
            self.ocr_tag.borrow().clone().unwrap_or_default(),
        ];
        match cfg.endpoint(cfg.service) {
            Some(e) => v.extend([cfg.prompt().text.clone(), e.url.clone(), e.model.clone()]),
            None => v.push(cfg.target().into()),
        }
        v
    }

    // ---- События из фоновых потоков ----

    fn drain(&self) {
        let mut text = String::new();
        let mut frame = false;
        while let Ok((job, msg)) = self.rx.try_recv() {
            match msg {
                Msg::Live(n, news) => {
                    if self.chat_state().is_some_and(|c| c.live.number.get() == n) {
                        frame |= matches!(news, News::Frame);
                        self.live_news(news);
                    }
                }
                _ if job != self.job.get() => {}
                Msg::Ai(Event::Text(s)) => text.push_str(&s),
                Msg::Ai(Event::Status(s)) => self.set_status(&s, false),
                Msg::Ai(Event::Offer(o)) => self.offer.set(Some(o)),
                Msg::Ai(e) => {
                    self.reply_text(&std::mem::take(&mut text));
                    self.reply_end(e);
                }
                Msg::Ocr(r) => self.ocr_done(r),
            }
        }
        self.reply_text(&text);
        if frame {
            self.show_view();
        }
    }

    fn reply_text(&self, s: &str) {
        if s.is_empty() {
            return;
        }
        let ready = {
            let mut held = self.held.borrow_mut();
            match held.as_mut() {
                None => s.to_string(),
                Some(h) => {
                    h.push_str(s);
                    if NOTHING_NEW.starts_with(h.trim()) {
                        return;
                    }
                    held.take().unwrap_or_default()
                }
            }
        };
        let first = self.text.borrow().len() == self.reply_at.get();
        if first && self.chat_state().is_some() {
            let gap = if self.reply_at.get() == 0 { "" } else { "\n\n" };
            self.append(&format!("{gap}[{}]\n{}", clock(), ready.trim_start()));
        } else {
            self.append(if first { ready.trim_start() } else { &ready });
        }
    }

    fn reply_end(&self, e: Event) {
        let mut again = false;
        let failed = match e {
            Event::Text(_) | Event::Part(..) | Event::Status(_) | Event::Offer(_) => return,
            Event::Discard => return self.drop_reply(),
            Event::Fail(s, retry) => {
                again = retry;
                // Вопрос о загрузке это ещё не ошибка.
                self.set_status(&s, self.offer.get() != Some(Offer::Download));
                true
            }
            Event::Same => {
                self.set_status(t(T::SameLanguage), false);
                false
            }
            Event::Done(cut) => {
                let empty = self.text.borrow().len() == self.reply_at.get();
                if cut {
                    self.set_status(t(T::Truncated), true);
                } else if empty && self.chat_state().is_some() {
                    self.set_status(t(T::NothingNew), false);
                } else if empty {
                    self.set_status(t(T::NoText), false);
                } else {
                    self.set_status(t(T::Ready), false);
                }
                false
            }
        };
        self.busy.set(false);
        *self.held.borrow_mut() = None;
        if let Some(c) = self.chat_state() {
            let shot = c.running.borrow_mut().take();
            if failed {
                // Снимки не теряем: чат уже прокрутился, и снять его заново нельзя.
                // Следующее нажатие начнёт с них.
                if self.offer.get() == Some(Offer::Unknown) {
                    *c.puzzled.borrow_mut() = shot.clone();
                }
                let n = {
                    let mut q = c.queue.borrow_mut();
                    match shot.filter(|_| again) {
                        // Снимок, который не проходит раз за разом, пропускает остальные вперёд.
                        Some((s, tries)) if tries >= 2 => q.push_back((s, 0)),
                        Some((s, tries)) => q.push_front((s, tries + 1)),
                        None => {}
                    }
                    q.len()
                };
                if n > 0 {
                    let (s, bad) = self.status.borrow().clone();
                    let s = format!("{}\n{s}", tf(T::Queued, &n.to_string()));
                    self.set_status(&s, bad);
                }
                // Начатый и оборванный ответ при повторе придёт целиком.
                if again {
                    self.drop_reply();
                } else {
                    c.last_hash.set(0);
                }
            } else {
                *c.done.borrow_mut() = shot.map(|s| s.0);
                let reply = self.text.borrow()[self.reply_at.get()..].trim().to_string();
                if !reply.is_empty() {
                    let mut h = c.history.borrow_mut();
                    h.push_back(reply);
                    if h.len() > HISTORY {
                        h.pop_front();
                    }
                }
                let next = c.queue.borrow_mut().pop_front();
                if let Some(s) = next {
                    return self.run_chat(s);
                }
            }
        }
        self.buttons();
    }

    fn ocr_done(&self, r: std::result::Result<Option<String>, String>) {
        self.busy.set(false);
        match r {
            Ok(Some(s)) if s.is_empty() => self.set_status(t(T::NoText), false),
            Ok(Some(s)) => {
                self.set_text(&s);
                self.copy_all();
            }
            Ok(None) => {
                self.offer.set(Some(Offer::Language));
                self.set_status(t(T::ErrNoOcr), true);
            }
            Err(e) => self.set_status(&format!("{}\n{e}", t(T::ErrOcr)), true),
        }
        self.buttons();
    }

    fn copy_all(&self) {
        let s = self.text.borrow().trim().to_string();
        if s.is_empty() {
            return;
        }
        match crate::clipboard::put_text(app::hwnd(), &s) {
            Ok(()) => self.set_status(t(T::CopiedText), false),
            Err(_) => self.set_status(t(T::ErrClipboard), true),
        }
    }

    /// Копирует выделенное, а если ничего не выделено, то весь текст.
    fn copy(&self) {
        let mut sel = CHARRANGE::default();
        self.send(EM_EXGETSEL, 0, &mut sel as *mut _ as isize);
        if sel.cpMin != sel.cpMax {
            self.send(WM_COPY, 0, 0);
            self.set_status(t(T::CopiedText), false);
        } else {
            self.copy_all();
        }
    }

    // ---- Запись видео ----

    fn toggle_record(&self) {
        let Some(c) = self.chat_state() else { return };
        if let Some(r) = &*c.recorder.borrow() {
            r.stop();
            self.set_status(t(T::RecordingFinishing), false);
            return;
        }
        let cfg = app::cfg();
        let kind = cfg.record;
        let longest = cfg.gif_length().filter(|_| kind == Kind::Gif);
        // Результат получит главное окно программы: оно откроет запись, даже если эту панель
        // уже закрыли.
        let (reporter, hwnd) = (app::reporter(), self.hwnd.get().0 as isize);
        let area = c.frame.area();
        c.frame.set_recording(true);
        let live = c.live.slot.clone();
        let r = Recorder::start(area, kind, app::temp_dir(), longest, live, move |r| {
            reporter.send(Note::Recorded(hwnd, area, r));
        });
        *c.recorder.borrow_mut() = Some(r);
        unsafe {
            SetTimer(Some(self.hwnd.get()), TICK, 500, None);
        }
        self.status_until.set(None);
        self.tick();
        self.buttons();
    }

    /// Формат записи запоминается, поэтому дальше хватает одного щелчка.
    fn choose_format(&self) {
        let now = app::cfg().record;
        let at = self.strip.below(self.hwnd.get(), RECORD_FORMAT);
        let items = [
            (1, t(T::RecordGif).to_string(), now == Kind::Gif),
            (2, t(T::RecordVideo).to_string(), now == Kind::Mp4),
        ];
        let kind = match popup(self.hwnd.get(), at, &items) {
            1 => Kind::Gif,
            2 => Kind::Mp4,
            _ => return,
        };
        app::update_cfg(|c| c.record = kind);
        self.buttons();
    }

    fn tick(&self) {
        let Some(c) = self.chat_state() else { return };
        let time = c
            .recorder
            .borrow()
            .as_ref()
            .filter(|r| r.active())
            .map(|r| r.started.get().map(|s| s.elapsed().as_secs()));
        let held = self.status_until.get().is_some_and(|t| Instant::now() < t);
        match time.filter(|_| !held) {
            Some(Some(s)) => {
                let s = tf(T::Recording, &format!("{:02}:{:02}", s / 60, s % 60));
                self.show_status(&s, false);
            }
            Some(None) => self.show_status(t(T::RecordingPreparing), false),
            None => {}
        }
    }

    pub fn has_text(&self) -> bool {
        !self.text.borrow().is_empty() || self.busy.get() || self.is_live()
    }

    /// Запись закончилась; сама она откроется в главном окне.
    pub fn recorded(&self, r: &std::result::Result<Finished, String>) {
        let Some(c) = self.chat_state() else { return };
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), TICK);
        }
        c.recorder.borrow_mut().take();
        c.frame.set_recording(false);
        if c.live.hidden.get() {
            c.frame.show(false);
        }
        match r {
            Ok(f) if f.limit => self.set_status(t(T::GifLimit), false),
            Ok(_) => self.set_status(t(T::Ready), false),
            Err(e) => self.set_status(&format!("{}\n{e}", t(T::ErrRecord)), true),
        }
        self.buttons();
    }

    // ---- Кнопки и внешний вид ----

    fn buttons(&self) {
        let cfg = app::cfg();
        let busy = self.busy.get();
        let icon = |id, c, tip| Btn::new(id, Face::Icon(c), "", t(tip));
        let has_text = !self.text.borrow().is_empty();
        let short = |s: &str| {
            let mut v: String = s.chars().take(26).collect();
            if v.len() < s.len() {
                v.push('…');
            }
            v
        };
        let way = if cfg.service.is_ai() {
            Btn::new(
                WAY,
                Face::None,
                &short(&cfg.prompt().name),
                &cfg.prompt().text,
            )
        } else {
            let tip = format!("{}: {}", t(T::ServiceLabel), translate::title(cfg.service));
            Btn::new(WAY, Face::None, translate::name(cfg.target()), &tip)
        };
        let live = self.is_live();
        let mut ways = vec![way.menu()];
        if live {
            // Живой перевод всегда идёт без интернета, поэтому выбирать нужно только язык.
            let name = translate::name(cfg.target());
            ways = vec![Btn::new(LIVE_TO, Face::Icon('\u{f2b7}'), name, t(T::TargetLabel)).menu()];
        }
        // Язык текста важен, только когда его читает Windows.
        let tag = self.ocr_tag.borrow().clone();
        if cfg.reader() == Reader::Windows && !live {
            let name = tag.as_deref().unwrap_or("");
            ways.push(Btn::new(LANGUAGE, Face::Icon('\u{e8d2}'), name, t(T::TextLanguage)).menu());
        }
        let add = Btn::new(ADD_LANGUAGE, Face::Icon('\u{e774}'), t(T::AddLanguage), "");
        let need = self
            .chat_state()
            .is_some_and(|c| !c.live.need.borrow().is_empty());
        match self.offer.get().filter(|_| !live) {
            _ if need => {
                let load = Face::Icon('\u{e896}');
                ways.insert(0, Btn::new(DOWNLOAD, load, t(T::Download), "").primary());
            }
            Some(Offer::Download) => {
                let load = Face::Icon('\u{e896}');
                ways.insert(0, Btn::new(DOWNLOAD, load, t(T::Download), "").primary());
            }
            Some(Offer::Service) => {
                ways.clear();
                if cfg.service != Service::Local {
                    let b = Btn::new(USE_LOCAL, Face::None, t(T::ServiceLocal), t(T::LocalNote));
                    ways.push(b);
                }
                if cfg.service != Service::MyMemory {
                    let name = translate::title(Service::MyMemory);
                    ways.push(Btn::new(USE_MYMEMORY, Face::None, name, t(T::MyMemoryNote)));
                }
                ways.push(Btn::new(SETTINGS, Face::None, t(T::SetUpAi), ""));
                ways[0] = ways[0].clone().primary();
            }
            Some(Offer::Language) => ways.insert(0, add.clone()),
            Some(Offer::Unknown) => {
                ways.push(Btn::new(SETTINGS, Face::None, t(T::SetUpAi), ""));
            }
            None => {}
        }
        let mut b = Vec::new();
        match &self.view {
            View::Translate(_) => {
                b.extend(ways);
                b.push(icon(RETRY, '\u{e72c}', T::Retry).enabled(!busy));
                b.push(icon(COPY, '\u{e8c8}', T::Copy).enabled(has_text));
                b.push(
                    icon(TOP, '\u{e718}', T::KeepOnTop)
                        .on(self.on_top.get())
                        .gap(),
                );
                b.push(icon(SETTINGS, '\u{e713}', T::Settings));
            }
            View::Text(_) => {
                // Прочитать снимок может только модель, которая получает картинку.
                let sees = cfg.service.is_ai() && cfg.reader() == Reader::Model;
                if self.offer.get() == Some(Offer::Language) {
                    b.push(add);
                }
                let name = tag.as_deref().unwrap_or(t(T::Automatically));
                b.push(Btn::new(LANGUAGE, Face::Icon('\u{e8d2}'), name, t(T::TextLanguage)).menu());
                b.push(
                    Btn::new(VIA_AI, Face::Icon('\u{e99a}'), t(T::ViaAi), "")
                        .enabled(!busy && sees),
                );
                b.push(icon(COPY, '\u{e8c8}', T::Copy).enabled(has_text));
                b.push(
                    icon(TOP, '\u{e718}', T::KeepOnTop)
                        .on(self.on_top.get())
                        .gap(),
                );
            }
            View::Chat(c) => {
                let unpin = Face::Icon('\u{e72b}');
                b.push(Btn::new(UNPIN, unpin, t(T::Unpin), t(T::UnpinTip)));
                let face = Face::Icon('\u{e8c1}');
                let button = Btn::new(LIVE, face, t(T::Live), t(T::LiveTip));
                b.push(button.on(live).gap());
                b.push(Btn::arrow(LIVE_WHERE, t(T::LiveWhere)));
                if !live {
                    b.push(Btn::new(SHOOT, Face::Icon('\u{f2b7}'), t(T::Translate), ""));
                }
                b.push(icon(COPY_IMAGE, '\u{e722}', T::CopySnip));
                let name = cfg.record.ext().to_uppercase();
                if c.recorder.borrow().is_some() {
                    // Кнопка той же ширины и на том же месте: остановить можно, не двигая мышь.
                    let stop = Face::Icon('\u{e71a}');
                    let stop = Btn::new(RECORD, stop, &name, t(T::StopRecording));
                    b.push(stop.danger().gap());
                } else {
                    b.push(Btn::new(RECORD, Face::Icon('\u{e714}'), &name, t(T::Record)).gap());
                    b.push(Btn::arrow(RECORD_FORMAT, t(T::RecordFormat)));
                }
                ways[0] = ways[0].clone().gap();
                b.extend(ways);
                if !live {
                    b.push(icon(COPY, '\u{e8c8}', T::CopyText).enabled(has_text).gap());
                }
                b.push(icon(SETTINGS, '\u{e713}', T::Settings));
            }
        }
        let hwnd = self.hwnd.get();
        let w = self
            .strip
            .set(hwnd, &self.fonts.borrow(), self.dpi.get(), 0, b);
        self.min_w.set(w + px(24, self.dpi.get()));
        // Кнопок могло стать больше: окно не должно их обрезать.
        let r = win::window_rect(hwnd);
        if rw(&r) < self.min_w.get() && !unsafe { IsIconic(hwnd) }.as_bool() {
            let (w, wa) = (self.min_w.get(), work_area(&r));
            let x = r.left.min(wa.right - w).max(wa.left);
            unsafe {
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                let _ = SetWindowPos(hwnd, None, x, r.top, w, rh(&r), flags);
            }
        }
        win::repaint(hwnd);
    }

    fn layout(&self) {
        let dpi = self.dpi.get();
        let (w, h) = win::client_size(self.hwnd.get());
        let (top, bottom, pad) = (px(HEIGHT, dpi), px(STATUS, dpi), px(10, dpi));
        unsafe {
            let _ = MoveWindow(self.edit.get(), 0, top, w, (h - top - bottom).max(0), true);
            let r = rect(
                pad,
                px(8, dpi),
                (w - 2 * pad).max(1),
                (h - top - bottom - px(8, dpi)).max(1),
            );
            self.send(EM_SETRECT, 0, &r as *const _ as isize);
        }
        win::repaint(self.hwnd.get());
    }

    fn paint(&self, hwnd: HWND) {
        let dpi = self.dpi.get();
        let (w, h) = win::client_size(hwnd);
        let (top, bottom) = (px(HEIGHT, dpi), px(STATUS, dpi));
        let fonts = self.fonts.borrow();
        let th = &self.theme;
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Ok(mut c) = Canvas::new(w, top) {
                let all = rect(0, 0, w, top);
                c.pix().fill(&all, th.panel);
                self.strip.paint(&mut c, &fonts, th, dpi);
                c.blit(dc, 0, 0, &all);
            }
            if let Ok(mut c) = Canvas::new(w, bottom) {
                let all = rect(0, 0, w, bottom);
                c.pix().fill(&all, th.panel);
                let (s, bad) = &*self.status.borrow();
                let r = rect(px(10, dpi), 0, w - px(20, dpi), bottom);
                let ink = if *bad { th.bad } else { th.dim };
                c.text(s, &r, fonts.ui, ink, DT_LEFT | DT_END_ELLIPSIS);
                c.blit(dc, 0, h - bottom, &all);
            }
            if self.is_live() && h > top + bottom {
                self.paint_view(dc, &rect(0, top, w, h - top - bottom));
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// Окно передвинули или растянули руками: запоминаем, где оно теперь.
    fn keep_place(&self) {
        self.moved.set(true);
        let hwnd = self.hwnd.get();
        let whole = unsafe { IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() };
        if matches!(self.view, View::Translate(_)) && !whole {
            let r = win::window_rect(hwnd);
            let now = Some((r.left, r.top, rw(&r), rh(&r)));
            if app::cfg().translation_window != now {
                app::update_cfg(|c| c.translation_window = now);
            }
        }
    }

    /// Если окно перекрывает закреплённую область, прячем его от снимков.
    pub fn hide_from_capture(&self) {
        let hwnd = self.hwnd.get();
        let area = self.area().or_else(app::pinned_area);
        let over = area.is_some_and(|a| intersect(&win::window_rect(hwnd), &a).is_some());
        unsafe {
            let _ = SetWindowDisplayAffinity(
                hwnd,
                if over {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            );
        }
    }

    /// Закреплённая область этого окна.
    pub fn area(&self) -> Option<RECT> {
        self.chat_state().map(|c| c.frame.area())
    }

    pub fn raise(&self) {
        self.reveal();
        if let Some(c) = self.chat_state() {
            c.live.called.set(self.is_over());
        }
        unsafe {
            let _ = ShowWindow(self.hwnd.get(), SW_SHOWNOACTIVATE);
        }
        if let Some(c) = self.chat_state() {
            c.frame.raise();
        }
    }

    /// Меню способа перевода. Номера: промпты с 1, языки со 100, сервисы с 200.
    fn choose_way(&self) {
        let cfg = app::cfg();
        let mut items: Vec<(usize, String, bool)> = Vec::new();
        if cfg.service.is_ai() {
            for (i, p) in cfg.prompts.iter().enumerate() {
                items.push((i + 1, p.name.clone(), i == cfg.prompt));
            }
        } else {
            for (i, (code, name)) in crate::i18n::NAMES.iter().enumerate() {
                items.push((100 + i, name.to_string(), *code == cfg.target()));
            }
        }
        items.push((0, String::new(), false));
        for (i, s) in Service::ALL.into_iter().enumerate() {
            let mut name = translate::title(s).to_string();
            if s.is_ai() {
                // Сервисы, которые не настроены, только мешали бы.
                match Access::from(&cfg, s).filter(|a| a.ready()) {
                    Some(a) => name = format!("{name}: {}", a.model),
                    None if s != cfg.service => continue,
                    None => {}
                }
            }
            items.push((200 + i, name, s == cfg.service));
        }
        items.push((300, format!("{}…", t(T::SetUpAi)), false));
        let at = self.strip.below(self.hwnd.get(), WAY);
        match popup(self.hwnd.get(), at, &items) {
            0 => return,
            300 => return app::open_settings(),
            n if n >= 200 => return self.use_service(Service::ALL[n - 200]),
            n if n >= 100 => {
                app::choose(|c| c.target = crate::i18n::NAMES[n - 100].0.into());
            }
            n => app::choose(|c| c.prompt = (n - 1).min(c.prompts.len() - 1)),
        }
        self.again();
    }

    fn use_service(&self, s: Service) {
        app::choose(|c| c.service = s);
        self.again();
    }

    fn choose_language(&self) {
        let list = crate::ocr::languages();
        let tag = self.ocr_tag.borrow().clone();
        let mut items = vec![
            (1, t(T::Automatically).to_string(), tag.is_none()),
            (0, String::new(), false),
        ];
        for (i, (code, name)) in list.iter().enumerate() {
            items.push((i + 2, name.clone(), tag.as_deref() == Some(code)));
        }
        items.push((0, String::new(), false));
        items.push((list.len() + 2, format!("{}…", t(T::AddLanguage)), false));
        let at = self.strip.below(self.hwnd.get(), LANGUAGE);
        let n = popup(self.hwnd.get(), at, &items);
        if n == 0 {
            return;
        }
        if n == list.len() + 2 {
            return app::add_language();
        }
        *self.ocr_tag.borrow_mut() = (n >= 2).then(|| list[n - 2].0.clone());
        if matches!(self.view, View::Text(_)) {
            self.run_ocr();
        } else {
            self.again();
        }
    }

    fn click(&self, id: u16) {
        match id {
            WAY => self.choose_way(),
            LIVE => self.toggle_live(),
            LIVE_WHERE => self.choose_where(),
            LIVE_TO => self.choose_live_language(),
            DOWNLOAD if self.is_live() => {
                if let Some(c) = self.chat_state() {
                    let first = {
                        let mut v = c.live.need.borrow_mut();
                        (!v.is_empty()).then(|| v.remove(0))
                    };
                    if let (Some((l, _)), Some(e)) = (first, &*c.live.engine.borrow()) {
                        e.approve(l);
                    }
                }
                self.show_status("", false);
                self.ask_model();
            }
            DOWNLOAD => {
                self.approve();
                if app::is_follower(self) {
                    app::retry_snip(true);
                }
            }
            USE_LOCAL => self.use_service(Service::Local),
            USE_MYMEMORY => self.use_service(Service::MyMemory),
            ADD_LANGUAGE => app::add_language(),
            RETRY => {
                self.run_translate();
                if app::is_follower(self) {
                    app::retry_snip(false);
                }
            }
            COPY => self.copy(),
            TOP => {
                let on = !self.on_top.get();
                self.on_top.set(on);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd.get(),
                        Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                self.buttons();
            }
            SHOOT => self.shoot(),
            COPY_IMAGE => {
                if let Some(c) = self.chat_state() {
                    let area = c.frame.area();
                    match grab_shot(&area) {
                        Ok(mut s) => {
                            // Живой перевод на снимки экрана не попадает, а в этом он нужен.
                            let view = c.live.engine.borrow().as_ref().and_then(Live::view);
                            if let Some(v) = view {
                                layer::cover(&mut s.px, &area, &v);
                            }
                            app::autosave(&s);
                            let (key, bad) = if app::copy_image(&s) {
                                (T::CopiedImage, false)
                            } else {
                                (T::ErrClipboard, true)
                            };
                            self.set_status(t(key), bad);
                        }
                        Err(_) => self.set_status(t(T::ErrCapture), true),
                    }
                }
            }
            RECORD => self.toggle_record(),
            LANGUAGE => self.choose_language(),
            VIA_AI => self.run_ai_text(),
            UNPIN => app::unpin(),
            RECORD_FORMAT => self.choose_format(),
            SETTINGS => app::open_settings(),
            _ => {}
        }
    }
}

/// Сообщение в одну строку для полоски внизу.
fn one_line(s: &str) -> String {
    s.replace('\n', "  ·  ")
}

/// Сдвигает место окна, если на нём уже лежит другое окно программы: иначе новый перевод
/// закрыл бы прежний.
fn free_place(mut r: RECT, own: HWND, step: i32) -> RECT {
    let taken = win::places(own);
    for _ in 0..8 {
        if !taken.iter().any(|t| (t.left, t.top) == (r.left, r.top)) {
            break;
        }
        r = fit_place((r.left + step, r.top + step, rw(&r), rh(&r)));
    }
    r
}

impl Handler for Panel {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_EVENTS => self.drain(),
            WM_EXITSIZEMOVE => self.keep_place(),
            WM_NEW_SETTINGS => {
                // Способ могли настроить: прежнее предложение больше не нужно.
                self.offer.set(None);
                if self.is_live() {
                    self.run_live();
                }
                self.buttons();
                // Язык сменили в параметрах: снимок уже переводится заново, и текст тоже должен.
                // Модели AI за это берут деньги, поэтому их ответ остаётся.
                let c = app::cfg();
                let other = self.ran_to.get() != c.target();
                if app::is_follower(self) && !c.service.is_ai() && other {
                    self.run_translate();
                }
            }
            WM_AREA => {
                self.hide_from_capture();
                if let Some(c) = self.chat_state()
                    && let Some(e) = &*c.live.engine.borrow()
                {
                    e.move_to(c.frame.area());
                }
                if self.is_live() {
                    self.show_view();
                }
            }
            WM_ESCAPE if self.chat_state().is_none() => self.close(),
            WM_SETFOCUS => unsafe {
                let _ = SetFocus(Some(self.edit.get()));
            },
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(hwnd),
            WM_SIZE => {
                self.layout();
                // Окно растёт и само, когда прибавляются кнопки, и может закрыть область.
                self.hide_from_capture();
            }
            WM_MOVE => {
                self.hide_from_capture();
                return None;
            }
            WM_TIMER if wp.0 == HOVER => self.hover(),
            WM_TIMER => self.tick(),
            WM_GETMINMAXINFO => {
                let m = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                m.ptMinTrackSize.x = self.min_w.get();
                let least = if self.is_over() { 90 } else { 180 };
                m.ptMinTrackSize.y = px(least, self.dpi.get());
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xffff) as u32;
                let old = self.dpi.replace(dpi) as i32;
                if let Some(c) = self.chat_state()
                    && let Some(f) = c.live.full.get()
                {
                    let k = |v: i32| v * dpi as i32 / old.max(1);
                    c.live
                        .full
                        .set(Some(rect(f.left, f.top, k(rw(&f)), k(rh(&f)))));
                }
                *self.fonts.borrow_mut() = Fonts::new(dpi);
                self.buttons();
                let r = unsafe { *(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        rw(&r),
                        rh(&r),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            WM_MOUSEACTIVATE if self.chat_state().is_some() => {
                // Кнопки не должны отбирать фокус у чата или игры.
                let (x, y) = cursor();
                let mut p = POINT { x, y };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut p);
                }
                if p.y >= 0 && p.y < px(HEIGHT, self.dpi.get()) {
                    return Some(LRESULT(MA_NOACTIVATE as isize));
                }
                return None;
            }
            WM_DESTROY => {
                self.cancel.borrow().store(true, Relaxed);
                self.gone.store(true, Relaxed);
                // Окно двигают и клавишами, а о них отдельного сообщения нет.
                let cfg = app::cfg();
                let still = self.opened.get() == win::window_rect(hwnd);
                if cfg.remember_place && (cfg.translation_window.is_none() || !still) {
                    self.keep_place();
                }
                self.end_live();
                if let Some(c) = self.chat_state() {
                    if let Some(r) = &*c.recorder.borrow() {
                        r.stop();
                    }
                    win::destroy(c.frame.hwnd.get());
                }

                app::panel_closed(self);
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSELEAVE => {
                if let Some(id) = self.strip.mouse(hwnd, msg, wp, lp)
                    && let Some(me) = self.me.upgrade()
                {
                    let menu = |on| {
                        if let Some(c) = me.chat_state() {
                            c.live.menu.set(on);
                        }
                    };
                    menu(true);
                    me.click(id);
                    menu(false);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
