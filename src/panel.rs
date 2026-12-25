//! Окно с текстом: перевод снимка, распознанный текст или закреплённая область.

use crate::api::{self, Access, Event, NOTHING_NEW, Part};
use crate::app::{self, Note};
use crate::capture::grab_shot;
use crate::draw::{Canvas, Fonts, Theme, colorref};
use crate::frame::Frame;
use crate::i18n::{T, t, tf};
use crate::record::{Finished, Kind, Recorder};
use crate::shot::Shot;
use crate::strip::{Btn, Face, HEIGHT, Strip, popup};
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
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w as wide};

const PROMPT: u16 = 1;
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

const TICK: usize = 1;
const STATUS: i32 = 26;
/// Больше этого модели всё равно уменьшают картинку сами.
const API_SIDE: i32 = 2576;
const API_BYTES: usize = 7_000_000;
const QUEUE_MAX: usize = 10;
/// Сколько прошлых ответов показывать модели ради единых имён и терминов.
const HISTORY: usize = 3;

enum Msg {
    Ai(Event),
    Ocr(std::result::Result<Option<String>, String>),
}

enum Source {
    Text(&'static str),
    Image(Arc<Shot>),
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
    history: RefCell<VecDeque<String>>,
    recorder: RefCell<Option<Recorder>>,

    /// Промпт, модель и адрес, с которыми переводили в прошлый раз.
    used: RefCell<Vec<String>>,
}

enum View {
    Translate(Arc<Shot>),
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
    ocr_tag: RefCell<Option<String>>,
}

impl Panel {
    pub fn translate(at: &RECT, shot: Shot) -> Result<Rc<Panel>> {
        let p = Panel::open(at, View::Translate(Arc::new(shot)), T::TranslateTitle)?;
        p.run_translate();
        Ok(p)
    }

    pub fn text(at: &RECT, shot: Shot) -> Result<Rc<Panel>> {
        let p = Panel::open(at, View::Text(Arc::new(shot)), T::TextTitle)?;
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
            history: RefCell::default(),
            recorder: RefCell::default(),

            used: RefCell::default(),
        };
        let res = Panel::open(&inflate(area, 6), View::Chat(chat), T::AreaTitle);
        match &res {
            Ok(p) => p.set_status(t(T::AreaReady), false),
            Err(_) => win::destroy(frame.hwnd.get()),
        }
        res
    }

    fn open(at: &RECT, view: View, title: T) -> Result<Rc<Panel>> {
        let p = Panel::open_window(at, view, title)?;
        app::panel_opened();
        Ok(p)
    }

    fn open_window(at: &RECT, view: View, title: T) -> Result<Rc<Panel>> {
        let dpi = dpi_at(at);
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
            ocr_tag: RefCell::new(None),
        });
        let (w, h) = (px(460, dpi), px(380, dpi));
        let hwnd = win::create(
            Spec {
                title: t(title),
                style: WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                ex: WS_EX_TOPMOST,
                rect: place_beside(at, w, h, px(10, dpi)),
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
        let r = place_beside(at, w.max(p.min_w.get()), h, px(10, dpi));
        unsafe {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, r.left, r.top, rw(&r), rh(&r), flags);
        }
        p.layout();
        p.hide_from_capture();
        unsafe {
            // Закреплённая область не должна отбирать фокус у чата.
            if p.chat_state().is_some() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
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
        *self.status.borrow_mut() = (s.replace('\n', "  ·  "), bad);
        win::repaint(self.hwnd.get());
    }

    // ---- Работа с AI и распознаванием ----

    fn spawn_ai(&self, system: String, parts: Vec<Source>) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(cancel.clone()).store(true, Relaxed);
        let job = self.job.get() + 1;
        self.job.set(job);
        self.busy.set(true);
        let access = Access::from(&app::cfg());
        let (tx, hwnd) = (self.tx.clone(), self.hwnd.get().0 as isize);
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let mut emit = |e| {
                if tx.send((job, Msg::Ai(e))).is_ok() {
                    post(hwnd, WM_EVENTS, 0, 0);
                }
            };
            for p in parts {
                match p {
                    Source::Text(s) => out.push(Part::Text(s.into())),
                    Source::Image(s) => match prepare(&s) {
                        Ok(d) => out.push(Part::Png(d)),
                        Err(e) => return emit(Event::Fail(e, false)),
                    },
                }
            }
            api::ask(&access, &system, &out, &cancel, &mut emit);
        });
    }

    fn begin_reply(&self) {
        self.reply_at.set(self.text.borrow().len());
        *self.held.borrow_mut() = None;
        self.set_status(t(T::Translating), false);
        self.buttons();
    }

    fn run_translate(&self) {
        let View::Translate(shot) = &self.view else {
            return;
        };
        self.set_text("");
        self.begin_reply();
        let system = api::translate_system(&app::cfg().prompt().text);
        self.spawn_ai(system, vec![Source::Image(shot.clone())]);
    }

    fn run_ocr(&self) {
        let View::Text(shot) = &self.view else {
            return;
        };
        self.cancel.borrow().store(true, Relaxed);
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
        self.spawn_ai(api::text_system(), vec![Source::Image(shot.clone())]);
    }

    /// Снимает закреплённую область и отправляет её на перевод.
    pub fn shoot(&self) {
        let Some(c) = self.chat_state() else { return };
        let shot = match grab_shot(&c.frame.area()) {
            Ok(s) => Arc::new(s),
            Err(e) => {
                let s = format!("{}\n{}", t(T::ErrCapture), e.message());
                return self.set_status(&s, true);
            }
        };
        let hash = shot.hash();
        // С другим промптом или моделью ту же картинку нужно перевести заново.
        let changed = *c.used.borrow() != recipe();
        let same = c.last_hash.replace(hash) == hash && !changed;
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
        // Прежние ответы даны по другому промпту или другой моделью: начинаем с чистого листа.
        let now = recipe();
        if *c.used.borrow() != now {
            *c.used.borrow_mut() = now;
            *c.done.borrow_mut() = None;
            c.history.borrow_mut().clear();
        }
        self.begin_reply();
        let cfg = app::cfg();
        let user = &cfg.prompt().text;
        let done = c.done.borrow().clone();
        match done {
            None => self.spawn_ai(api::translate_system(user), vec![Source::Image(shot)]),
            Some(prev) => {
                *self.held.borrow_mut() = Some(String::new());
                let earlier: Vec<String> = c.history.borrow().iter().cloned().collect();
                self.spawn_ai(
                    api::chat_system(user, &earlier),
                    vec![
                        Source::Text("Previous:"),
                        Source::Image(prev),
                        Source::Text("Current:"),
                        Source::Image(shot),
                    ],
                );
            }
        }
    }

    // ---- События из фоновых потоков ----

    fn drain(&self) {
        let mut text = String::new();
        while let Ok((job, msg)) = self.rx.try_recv() {
            match msg {
                _ if job != self.job.get() => {}
                Msg::Ai(Event::Text(s)) => text.push_str(&s),
                Msg::Ai(e) => {
                    self.reply_text(&std::mem::take(&mut text));
                    self.reply_end(e);
                }
                Msg::Ocr(r) => self.ocr_done(r),
            }
        }
        self.reply_text(&text);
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
            Event::Text(_) => return,
            Event::Discard => return self.drop_reply(),
            Event::Fail(s, retry) => {
                again = retry;
                self.set_status(&s, true);
                true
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
                    let s = format!(
                        "{}\n{}",
                        tf(T::Queued, &n.to_string()),
                        self.status.borrow().0
                    );
                    self.set_status(&s, true);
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
            Ok(None) => self.set_status(t(T::ErrNoOcr), true),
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
        let r = Recorder::start(area, kind, app::temp_dir(), longest, move |r| {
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
        !self.text.borrow().is_empty() || self.busy.get()
    }

    /// Запись закончилась; сама она откроется в главном окне.
    pub fn recorded(&self, r: &std::result::Result<Finished, String>) {
        let Some(c) = self.chat_state() else { return };
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), TICK);
        }
        c.recorder.borrow_mut().take();
        c.frame.set_recording(false);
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
        let prompt = Btn::new(
            PROMPT,
            Face::None,
            &short(&cfg.prompt().name),
            &cfg.prompt().text,
        );
        let mut b = Vec::new();
        match &self.view {
            View::Translate(_) => {
                b.push(prompt.menu());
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
                let tag = self.ocr_tag.borrow();
                let name = tag.as_deref().unwrap_or(t(T::Automatically));
                b.push(Btn::new(LANGUAGE, Face::Icon('\u{e8d2}'), name, t(T::TextLanguage)).menu());
                b.push(Btn::new(VIA_AI, Face::Icon('\u{e99a}'), t(T::ViaAi), "").enabled(!busy));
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
                b.push(Btn::new(SHOOT, Face::Icon('\u{f2b7}'), t(T::Translate), "").gap());
                b.push(icon(COPY_IMAGE, '\u{e722}', T::CopySnip));
                let name = cfg.record.ext().to_uppercase();
                if c.recorder.borrow().is_some() {
                    // Кнопка той же ширины и на том же месте: остановить можно, не двигая мышь.
                    let stop = Face::Icon('\u{e71a}');
                    let stop = Btn::new(RECORD, stop, &name, t(T::StopRecording));
                    b.push(stop.danger().gap());
                } else {
                    b.push(Btn::new(RECORD, Face::Icon('\u{e714}'), &name, t(T::Record)).gap());
                    b.push(Btn::new(RECORD_FORMAT, Face::None, "", t(T::RecordFormat)).menu());
                }
                b.push(prompt.menu().gap());
                b.push(icon(COPY, '\u{e8c8}', T::CopyText).enabled(has_text).gap());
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
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// Если окно перекрывает закреплённую область, прячем его от снимков.
    pub fn hide_from_capture(&self) {
        let Some(c) = self.chat_state() else { return };
        let hwnd = self.hwnd.get();
        let over = intersect(&win::window_rect(hwnd), &c.frame.area()).is_some();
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

    pub fn raise(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd.get(), SW_SHOWNOACTIVATE);
        }
        if let Some(c) = self.chat_state() {
            c.frame.raise();
        }
    }

    pub fn refresh_buttons(&self) {
        self.buttons();
    }

    fn choose_prompt(&self) {
        let cfg = app::cfg();
        let items: Vec<_> = cfg
            .prompts
            .iter()
            .enumerate()
            .map(|(i, p)| (i + 1, p.name.clone(), i == cfg.prompt))
            .collect();
        let at = self.strip.below(self.hwnd.get(), PROMPT);
        let n = popup(self.hwnd.get(), at, &items);
        if n == 0 {
            return;
        }
        app::update_cfg(|c| c.prompt = (n - 1).min(c.prompts.len() - 1));
        self.buttons();
        self.run_translate();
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
        let at = self.strip.below(self.hwnd.get(), LANGUAGE);
        let n = popup(self.hwnd.get(), at, &items);
        if n == 0 {
            return;
        }
        *self.ocr_tag.borrow_mut() = (n >= 2).then(|| list[n - 2].0.clone());
        self.run_ocr();
    }

    fn click(&self, id: u16) {
        match id {
            PROMPT => self.choose_prompt(),
            RETRY => self.run_translate(),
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
                    match grab_shot(&c.frame.area()) {
                        Ok(s) => {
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

/// То, от чего зависит перевод, кроме самой картинки.
fn recipe() -> Vec<String> {
    let cfg = app::cfg();
    let e = cfg.endpoint();
    vec![cfg.prompt().text.clone(), e.url.clone(), e.model.clone()]
}

/// Готовит снимок для модели: слишком большой уменьшает, совсем мелкий увеличивает.
fn prepare(s: &Shot) -> std::result::Result<Vec<u8>, String> {
    if s.w.min(s.h) < 200 && s.w.max(s.h) <= API_SIDE / 2 {
        return s.double().png();
    }
    // Фотография почти не сжимается, а сервис принимает картинки до 10 МБ в base64.
    let mut side = API_SIDE;
    loop {
        let png = s.fit(side).png()?;
        if png.len() <= API_BYTES || side < 1000 {
            return Ok(png);
        }
        side = side * 4 / 5;
    }
}

impl Handler for Panel {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_EVENTS => self.drain(),
            WM_FRAME_MOVED => self.hide_from_capture(),
            WM_ESCAPE if self.chat_state().is_none() => self.close(),
            WM_SETFOCUS => unsafe {
                let _ = SetFocus(Some(self.edit.get()));
            },
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(hwnd),
            WM_SIZE => self.layout(),
            WM_MOVE => {
                self.hide_from_capture();
                return None;
            }
            WM_TIMER => self.tick(),
            WM_GETMINMAXINFO => {
                let m = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                m.ptMinTrackSize.x = self.min_w.get();
                m.ptMinTrackSize.y = px(180, self.dpi.get());
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xffff) as u32;
                self.dpi.set(dpi);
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
                    me.click(id);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
