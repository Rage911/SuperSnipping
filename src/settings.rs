//! Окно параметров на обычных элементах Windows.

use crate::api::{self, Access};
use crate::app;
use crate::config::{Config, Prompt, Service};
use crate::hotkey::{self, Combo};
use crate::i18n::{T, t, tf};
use crate::secrets;
use crate::shot::Format;
use crate::util::*;
use crate::win::{self, Handler, Spec};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::SystemServices::SS_NOPREFIX;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w as wide};

const OK: i32 = 1;
const CANCEL: i32 = 2;
const TABS: i32 = 10;
const GIF_SECONDS: i32 = 11;
const GIF_MEGABYTES: i32 = 23;
const AUTOSTART: i32 = 12;
const HOTKEYS: i32 = 13;
const HOTKEY0: i32 = 14; // и ещё две подряд
const AUTOSAVE: i32 = 18;
const FOLDER: i32 = 19;
const CHANGE: i32 = 20;
const FORMAT: i32 = 21;
const EXIT: i32 = 22;
const ABOUT: i32 = 24;
const SERVICE: i32 = 30;
const URL: i32 = 31;
const MODEL: i32 = 32;
const KEY: i32 = 33;
const CHECK: i32 = 34;
const CHECK_STATUS: i32 = 35;
const PROMPTS: i32 = 36;
const PROMPT_ADD: i32 = 37;
const PROMPT_DELETE: i32 = 38;
const PROMPT_NAME: i32 = 39;
const PROMPT_TEXT: i32 = 40;

const FORMATS: [Format; 2] = [Format::Webp, Format::Png];
const SERVICES: [Service; 2] = [Service::Claude, Service::OpenAi];

/// Черновик: настройки меняются только после «Сохранить».
struct Draft {
    cfg: Config,
    keys: [String; 2],
    combos: [Option<Combo>; 3],
}

pub struct Settings {
    hwnd: Cell<HWND>,
    dpi: u32,
    font: HFONT,
    /// Фон страницы вкладки: подписи должны с ним сливаться.
    page: COLORREF,
    page_brush: HBRUSH,
    /// Элементы двух вкладок.
    pages: RefCell<[Vec<HWND>; 2]>,
    draft: RefCell<Draft>,
    first_keys: [String; 2],
    was_autostart: bool,
    /// Какая из кнопок сочетаний ждёт нажатия.
    listening: Cell<Option<usize>>,
    /// Программа сама меняет поля, реагировать на это не нужно.
    filling: Cell<bool>,
    /// Поле, в котором был курсор, когда окно потеряло фокус.
    focus: Cell<HWND>,
    /// Номер последней проверки ключа: ответы на прежние не нужны.
    check_no: Cell<u32>,
    tx: Sender<Checked>,
    rx: Receiver<Checked>,
}

type Checked = (u32, std::result::Result<Vec<String>, String>);

impl Settings {
    pub fn open() -> Result<Rc<Settings>> {
        let cfg = (*app::cfg()).clone();
        let (cx, cy) = cursor();
        let mon = monitor_at(cx, cy);
        let dpi = dpi_at(&mon);
        let keys = [
            secrets::load(Service::Claude),
            secrets::load(Service::OpenAi),
        ];
        let combos =
            [&cfg.hotkey_snip, &cfg.hotkey_translate, &cfg.hotkey_area].map(|s| Combo::parse(s));
        let (tx, rx) = channel();
        let face: Vec<u16> = w("Segoe UI");
        let font = unsafe {
            CreateFontW(
                -px(12, dpi),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                Default::default(),
                Default::default(),
                CLEARTYPE_QUALITY,
                0,
                pw(&face),
            )
        };
        let page = tab_page_color();
        let s = Rc::new(Settings {
            hwnd: Cell::new(HWND::default()),
            dpi,
            font,
            page,
            page_brush: unsafe { CreateSolidBrush(page) },
            pages: RefCell::default(),
            draft: RefCell::new(Draft {
                cfg,
                keys: keys.clone(),
                combos,
            }),
            first_keys: keys,
            was_autostart: app::autostart(),
            listening: Cell::new(None),
            filling: Cell::new(false),
            focus: Cell::new(HWND::default()),
            check_no: Cell::new(0),
            tx,
            rx,
        });
        let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let mut r = rect(0, 0, px(540, dpi), px(498, dpi));
        unsafe {
            let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(
                &mut r,
                style,
                false,
                WS_EX_CONTROLPARENT,
                dpi,
            );
        }
        let (ww, wh) = (rw(&r), rh(&r));
        let wa = work_area(&mon);
        let hwnd = win::create(
            Spec {
                title: &format!("SuperSnipping: {}", t(T::Settings)),
                style,
                ex: WS_EX_CONTROLPARENT,
                rect: rect(
                    wa.left + (rw(&wa) - ww) / 2,
                    wa.top + ((rh(&wa) - wh) / 2).max(0),
                    ww,
                    wh,
                ),
                owner: None,
                dialog: true,
            },
            s.clone(),
        )?;
        s.hwnd.set(hwnd);
        s.build();
        s.fill();
        s.show_page(0);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(s)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    // ---- Создание элементов ----

    #[allow(clippy::too_many_arguments)]
    fn add(
        &self,
        page: Option<usize>,
        class: PCWSTR,
        text: &str,
        style: u32,
        ex: WINDOW_EX_STYLE,
        id: i32,
        r: (i32, i32, i32, i32),
    ) -> HWND {
        let p = |v| px(v, self.dpi);
        let text = w(text);
        unsafe {
            let h = CreateWindowExW(
                ex,
                class,
                pw(&text),
                WS_CHILD
                    | WINDOW_STYLE(style)
                    | if page.is_none() {
                        WS_VISIBLE
                    } else {
                        WINDOW_STYLE(0)
                    },
                p(r.0),
                p(r.1),
                p(r.2),
                p(r.3),
                Some(self.hwnd.get()),
                Some(HMENU(id as isize as *mut _)),
                Some(win::instance()),
                None,
            )
            .unwrap_or_default();
            SendMessageW(h, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), None);
            if let Some(n) = page {
                self.pages.borrow_mut()[n].push(h);
            }
            h
        }
    }

    fn label(&self, page: usize, text: T, y: i32) {
        self.add(
            Some(page),
            wide!("STATIC"),
            t(text),
            0,
            NONE,
            -1,
            (28, y + 4, 128, 20),
        );
    }

    fn note(&self, page: usize, id: i32, text: &str, y: i32, h: i32) {
        self.add(
            Some(page),
            wide!("STATIC"),
            text,
            SS_NOPREFIX.0,
            NONE,
            id,
            (160, y, 346, h),
        );
    }

    fn check(&self, page: usize, id: i32, text: T, y: i32) {
        let st = WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32;
        self.add(
            Some(page),
            wide!("BUTTON"),
            t(text),
            st,
            NONE,
            id,
            (28, y, 478, 22),
        );
    }

    fn button(&self, page: Option<usize>, id: i32, text: &str, r: (i32, i32, i32, i32)) {
        let kind = if id == OK {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        };
        self.add(
            page,
            wide!("BUTTON"),
            text,
            WS_TABSTOP.0 | kind as u32,
            NONE,
            id,
            r,
        );
    }

    fn combo(&self, page: usize, id: i32, editable: bool, y: i32, cw: i32, items: &[&str]) {
        let kind = if editable {
            CBS_DROPDOWN | CBS_AUTOHSCROLL
        } else {
            CBS_DROPDOWNLIST
        };
        let st = WS_TABSTOP.0 | WS_VSCROLL.0 | kind as u32;
        let h = self.add(
            Some(page),
            wide!("COMBOBOX"),
            "",
            st,
            NONE,
            id,
            (160, y, cw, 260),
        );
        for i in items {
            let s = w(i);
            unsafe {
                SendMessageW(h, CB_ADDSTRING, None, Some(LPARAM(s.as_ptr() as isize)));
            }
        }
    }

    fn edit(&self, page: usize, id: i32, extra: i32, r: (i32, i32, i32, i32)) {
        let st = WS_TABSTOP.0 | extra as u32;
        self.add(Some(page), wide!("EDIT"), "", st, WS_EX_CLIENTEDGE, id, r);
    }

    fn build(&self) {
        let tab = self.add(
            None,
            WC_TABCONTROLW,
            "",
            WS_TABSTOP.0 | WS_CLIPSIBLINGS.0,
            NONE,
            TABS,
            (10, 10, 520, 436),
        );
        for (i, key) in [T::TabGeneral, T::TabTranslate].into_iter().enumerate() {
            let mut s = w(t(key));
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(s.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    tab,
                    TCM_INSERTITEMW,
                    Some(WPARAM(i)),
                    Some(LPARAM(&item as *const _ as isize)),
                );
            }
        }

        self.check(0, EXIT, T::ExitOnClose, 46);
        self.check(0, AUTOSTART, T::Autostart, 72);
        self.check(0, HOTKEYS, T::HotkeysOn, 104);
        for (i, key) in [T::HotkeySnip, T::HotkeyTranslate, T::HotkeyArea]
            .into_iter()
            .enumerate()
        {
            let y = 130 + 29 * i as i32;
            self.add(
                Some(0),
                wide!("STATIC"),
                t(key),
                0,
                NONE,
                -1,
                (46, y + 4, 230, 20),
            );
            self.button(Some(0), HOTKEY0 + i as i32, "", (286, y, 220, 26));
        }
        self.add(
            Some(0),
            wide!("STATIC"),
            t(T::HotkeyHint),
            SS_NOPREFIX.0,
            NONE,
            -1,
            (46, 220, 460, 34),
        );
        self.check(0, AUTOSAVE, T::AutoSave, 266);
        self.label(0, T::FolderLabel, 296);
        self.edit(0, FOLDER, ES_AUTOHSCROLL | ES_READONLY, (160, 296, 246, 24));
        self.button(Some(0), CHANGE, t(T::Change), (414, 295, 92, 26));
        self.label(0, T::FormatLabel, 330);
        self.combo(
            0,
            FORMAT,
            false,
            330,
            346,
            &[t(T::FormatWebp), t(T::FormatPng)],
        );
        self.label(0, T::GifLimitLabel, 372);
        for (id, unit, x) in [
            (GIF_SECONDS, T::Seconds, 160),
            (GIF_MEGABYTES, T::Megabytes, 280),
        ] {
            self.edit(0, id, ES_NUMBER | ES_AUTOHSCROLL, (x, 372, 50, 24));
            let text = wide!("STATIC");
            self.add(Some(0), text, t(unit), 0, NONE, -1, (x + 56, 376, 56, 20));
        }
        self.note(0, -1, t(T::GifLimitNote), 402, 34);

        self.label(1, T::ServiceLabel, 48);
        self.combo(1, SERVICE, false, 48, 346, &["Claude", t(T::ServiceOpenAi)]);
        self.label(1, T::UrlLabel, 80);
        self.edit(1, URL, ES_AUTOHSCROLL, (160, 80, 346, 24));
        self.label(1, T::ModelLabel, 112);
        self.combo(1, MODEL, true, 112, 346, &[]);
        self.label(1, T::KeyLabel, 144);
        self.edit(1, KEY, ES_AUTOHSCROLL | ES_PASSWORD, (160, 144, 246, 24));
        self.button(Some(1), CHECK, t(T::Check), (414, 143, 92, 26));
        self.note(1, CHECK_STATUS, t(T::KeyStored), 174, 34);
        self.label(1, T::PromptLabel, 222);
        self.combo(1, PROMPTS, false, 222, 150, &[]);
        self.button(Some(1), PROMPT_ADD, t(T::PromptAdd), (318, 221, 92, 26));
        self.button(
            Some(1),
            PROMPT_DELETE,
            t(T::PromptDelete),
            (414, 221, 92, 26),
        );
        self.label(1, T::PromptName, 254);
        self.edit(1, PROMPT_NAME, ES_AUTOHSCROLL, (160, 254, 346, 24));
        self.edit(
            1,
            PROMPT_TEXT,
            ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL | WS_VSCROLL.0 as i32,
            (28, 288, 478, 124),
        );

        self.button(None, ABOUT, t(T::About), (10, 458, 130, 28));
        self.button(None, OK, t(T::Save), (324, 458, 100, 28));
        self.button(None, CANCEL, t(T::Cancel), (430, 458, 100, 28));
    }

    // ---- Чтение и запись полей ----

    fn item(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(Some(self.hwnd.get()), id).unwrap_or_default() }
    }

    fn get(&self, id: i32) -> String {
        let h = self.item(id);
        unsafe {
            let n = GetWindowTextLengthW(h);
            let mut b = vec![0u16; n as usize + 1];
            GetWindowTextW(h, &mut b);
            from_wide(&b)
        }
    }

    fn put(&self, id: i32, s: &str) {
        let s = w(s);
        unsafe {
            let _ = SetWindowTextW(self.item(id), pw(&s));
        }
    }

    fn send(&self, id: i32, msg: u32, wp: usize, lp: isize) -> isize {
        unsafe { SendMessageW(self.item(id), msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
    }

    fn selected(&self, id: i32) -> usize {
        self.send(id, CB_GETCURSEL, 0, 0).max(0) as usize
    }

    fn checked(&self, id: i32) -> bool {
        self.send(id, BM_GETCHECK, 0, 0) == 1
    }

    fn fill(&self) {
        self.filling.set(true);
        let (cfg, combos) = {
            let d = self.draft.borrow();
            (d.cfg.clone(), d.combos)
        };
        let index = |i: Option<usize>| i.unwrap_or(0);

        let format = index(FORMATS.iter().position(|f| *f == cfg.format));
        let service = index(SERVICES.iter().position(|s| *s == cfg.service));
        self.put(GIF_SECONDS, &cfg.gif_seconds.to_string());
        self.put(GIF_MEGABYTES, &cfg.gif_megabytes.to_string());
        self.send(GIF_SECONDS, EM_SETLIMITTEXT, 4, 0);
        self.send(GIF_MEGABYTES, EM_SETLIMITTEXT, 3, 0);
        self.send(FORMAT, CB_SETCURSEL, format, 0);
        self.send(SERVICE, CB_SETCURSEL, service, 0);
        self.send(AUTOSTART, BM_SETCHECK, self.was_autostart as usize, 0);
        self.send(EXIT, BM_SETCHECK, cfg.exit_on_close as usize, 0);
        self.send(HOTKEYS, BM_SETCHECK, cfg.hotkeys_enabled as usize, 0);
        self.send(AUTOSAVE, BM_SETCHECK, cfg.autosave as usize, 0);
        self.put(FOLDER, &cfg.save_dir.to_string_lossy());
        for (i, c) in combos.into_iter().enumerate() {
            self.show_combo(i, c);
        }
        self.fill_service();
        self.fill_prompts();
        self.filling.set(false);
        self.enable();
    }

    fn enable(&self) {
        let set = |id, on| unsafe {
            let _ = EnableWindow(self.item(id), on);
        };
        let hot = self.checked(HOTKEYS);
        for i in 0..3 {
            set(HOTKEY0 + i, hot);
        }
        let many = self.draft.borrow().cfg.prompts.len() > 1;
        set(PROMPT_DELETE, many);
    }

    fn show_combo(&self, i: usize, c: Option<Combo>) {
        let s = c.map_or(t(T::HotkeyNone).to_string(), |c| c.to_string());
        self.put(HOTKEY0 + i as i32, &s);
    }

    fn fill_service(&self) {
        let (e, key) = {
            let d = self.draft.borrow();
            (
                d.cfg.endpoint().clone(),
                d.keys[slot(d.cfg.service)].clone(),
            )
        };
        self.filling.set(true);
        self.put(URL, &e.url);
        self.send(MODEL, CB_RESETCONTENT, 0, 0);
        self.put(MODEL, &e.model);
        self.put(KEY, &key);
        self.put(CHECK_STATUS, t(T::KeyStored));
        self.filling.set(false);
        // Проверка прежнего сервиса к новому не относится.
        self.check_no.set(self.check_no.get() + 1);
        unsafe {
            let _ = EnableWindow(self.item(CHECK), true);
        }
    }

    fn read_service(&self) {
        let (url, model, key) = (self.get(URL), self.get(MODEL), self.get(KEY));
        let mut d = self.draft.borrow_mut();
        let i = slot(d.cfg.service);
        d.keys[i] = key.trim().into();
        let e = match d.cfg.service {
            Service::Claude => &mut d.cfg.claude,
            Service::OpenAi => &mut d.cfg.openai,
        };
        e.url = url.trim().into();
        e.model = model.trim().into();
    }

    fn fill_prompts(&self) {
        let (prompts, n) = {
            let d = self.draft.borrow();
            (d.cfg.prompts.clone(), d.cfg.prompt)
        };
        self.filling.set(true);
        self.send(PROMPTS, CB_RESETCONTENT, 0, 0);
        for p in &prompts {
            let s = w(&p.name);
            self.send(PROMPTS, CB_ADDSTRING, 0, s.as_ptr() as isize);
        }
        self.send(PROMPTS, CB_SETCURSEL, n, 0);
        self.put(PROMPT_NAME, &prompts[n].name);
        self.put(
            PROMPT_TEXT,
            &prompts[n].text.replace("\r\n", "\n").replace('\n', "\r\n"),
        );
        self.filling.set(false);
        self.enable();
    }

    fn read_prompt(&self) {
        let (name, text) = (self.get(PROMPT_NAME), self.get(PROMPT_TEXT));
        let mut d = self.draft.borrow_mut();
        let n = d.cfg.prompt;
        d.cfg.prompts[n] = Prompt {
            name: if name.trim().is_empty() {
                t(T::PromptNew).into()
            } else {
                name.trim().into()
            },
            text: text.replace("\r\n", "\n").trim().into(),
        };
    }

    fn show_page(&self, n: usize) {
        let pages = self.pages.borrow().clone();
        for (i, page) in pages.iter().enumerate() {
            for h in page {
                unsafe {
                    let _ = ShowWindow(*h, if i == n { SW_SHOW } else { SW_HIDE });
                    // Элементы вкладки должны лежать выше самой вкладки.
                    let _ = SetWindowPos(
                        *h,
                        Some(HWND_TOP),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    // ---- Действия ----

    fn listen(&self, i: usize) {
        self.stop_listening();
        self.listening.set(Some(i));
        self.put(HOTKEY0 + i as i32, t(T::HotkeyPress));
        hotkey::listen(self.hwnd.get());
    }

    fn stop_listening(&self) {
        if let Some(i) = self.listening.take() {
            hotkey::stop_listening();
            let c = self.draft.borrow().combos[i];
            self.show_combo(i, c);
        }
    }

    fn caught(&self, c: Combo) {
        let Some(i) = self.listening.get() else {
            return;
        };
        const ESC: u32 = 0x1b;
        const DELETE: [u32; 2] = [0x2e, 0x08];
        if c.mods == 0 && DELETE.contains(&c.vk) {
            self.draft.borrow_mut().combos[i] = None;
        } else if c.usable() {
            self.draft.borrow_mut().combos[i] = Some(c);
        } else if c.vk != ESC {
            // Просто буква: ждём дальше настоящее сочетание.
            return hotkey::listen(self.hwnd.get());
        }
        self.stop_listening();
    }

    fn check_key(&self) {
        self.read_service();
        let a = {
            let d = self.draft.borrow();
            let e = d.cfg.endpoint();
            Access {
                service: d.cfg.service,
                url: e.url.clone(),
                model: e.model.clone(),
                key: d.keys[slot(d.cfg.service)].clone(),
            }
        };
        self.put(CHECK_STATUS, t(T::Checking));
        unsafe {
            let _ = EnableWindow(self.item(CHECK), false);
        }
        let (tx, hwnd) = (self.tx.clone(), self.hwnd.get().0 as isize);
        let no = self.check_no.get() + 1;
        self.check_no.set(no);
        std::thread::spawn(move || {
            if tx.send((no, api::models(&a))).is_ok() {
                post(hwnd, WM_EVENTS, 0, 0);
            }
        });
    }

    fn checked_key(&self) {
        while let Ok((no, r)) = self.rx.try_recv() {
            if no != self.check_no.get() {
                continue;
            }
            unsafe {
                let _ = EnableWindow(self.item(CHECK), true);
            }
            match r {
                Ok(list) => {
                    let now = self.get(MODEL);
                    self.send(MODEL, CB_RESETCONTENT, 0, 0);
                    for m in &list {
                        let s = w(m);
                        self.send(MODEL, CB_ADDSTRING, 0, s.as_ptr() as isize);
                    }
                    self.put(MODEL, &now);
                    self.put(CHECK_STATUS, &tf(T::CheckOk, &list.len().to_string()));
                }
                Err(e) => self.put(CHECK_STATUS, &e),
            }
        }
    }

    fn pick_folder(&self) {
        let now = self.get(FOLDER);
        if let Ok(Some(p)) = pick_folder(self.hwnd.get(), &now) {
            self.put(FOLDER, &p.to_string_lossy());
        }
    }

    fn save(&self) {
        self.stop_listening();
        self.read_service();
        self.read_prompt();
        let on = self.checked(HOTKEYS);
        let format = FORMATS[self.selected(FORMAT)];
        // Пустое поле значит то же, что и ноль: предела нет.
        let number = |id| self.get(id).trim().parse::<u32>().unwrap_or(0);
        let (seconds, megabytes) = (number(GIF_SECONDS), number(GIF_MEGABYTES));
        let (autosave, dir) = (self.checked(AUTOSAVE), PathBuf::from(self.get(FOLDER)));
        let exit = self.checked(EXIT);
        let (cfg, keys, same) = {
            let mut d = self.draft.borrow_mut();
            d.cfg.gif_seconds = seconds;
            d.cfg.gif_megabytes = megabytes;
            d.cfg.format = format;
            d.cfg.exit_on_close = exit;
            d.cfg.hotkeys_enabled = on;
            d.cfg.autosave = autosave;
            d.cfg.save_dir = dir;
            let name = |c: Option<Combo>| c.map_or(String::new(), |c| c.to_string());
            d.cfg.hotkey_snip = name(d.combos[0]);
            d.cfg.hotkey_translate = name(d.combos[1]);
            d.cfg.hotkey_area = name(d.combos[2]);
            let c = d.combos;
            let same = [(0, 1), (0, 2), (1, 2)]
                .iter()
                .any(|&(a, b)| c[a].is_some() && c[a] == c[b]);
            (d.cfg.clone(), d.keys.clone(), same)
        };
        if on && same {
            return self.complain(t(T::HotkeySame));
        }
        for (i, s) in SERVICES.into_iter().enumerate() {
            if keys[i] != self.first_keys[i]
                && let Err(e) = secrets::save(s, &keys[i])
            {
                return self.complain(&format!("{}\n{}", t(T::ErrConfigSave), e.message()));
            }
        }
        let auto = self.checked(AUTOSTART);
        if auto != self.was_autostart
            && let Err(e) = app::set_autostart(auto)
        {
            return self.complain(&format!("{}\n{}", t(T::ErrConfigSave), e.message()));
        }
        if let Err(e) = app::apply_settings(cfg) {
            return self.complain(&format!("{}\n{e}", t(T::ErrConfigSave)));
        }
        win::destroy(self.hwnd.get());
    }

    fn complain(&self, s: &str) {
        let (s, title) = (w(s), w("SuperSnipping"));
        unsafe {
            MessageBoxW(Some(self.hwnd.get()), pw(&s), pw(&title), MB_ICONWARNING);
        }
    }

    fn command(&self, id: i32, note: u32) {
        match id {
            OK => self.save(),
            CANCEL => win::destroy(self.hwnd.get()),
            HOTKEYS => {
                self.stop_listening();
                self.enable();
            }
            CHANGE => self.pick_folder(),
            ABOUT => app::about(self.hwnd.get()),
            CHECK => self.check_key(),
            SERVICE if note == CBN_SELCHANGE => {
                self.read_service();
                let s = SERVICES[self.selected(SERVICE)];
                self.draft.borrow_mut().cfg.service = s;
                self.fill_service();
            }
            PROMPTS if note == CBN_SELCHANGE => {
                let n = self.selected(PROMPTS);
                self.read_prompt();
                self.draft.borrow_mut().cfg.prompt = n;
                self.fill_prompts();
            }
            PROMPT_ADD => {
                self.read_prompt();
                {
                    let mut d = self.draft.borrow_mut();
                    d.cfg.prompts.push(Prompt {
                        name: t(T::PromptNew).into(),
                        text: String::new(),
                    });
                    d.cfg.prompt = d.cfg.prompts.len() - 1;
                }
                self.fill_prompts();
                unsafe {
                    let _ = SetFocus(Some(self.item(PROMPT_NAME)));
                }
                self.send(PROMPT_NAME, EM_SETSEL, 0, -1);
            }
            PROMPT_DELETE => {
                {
                    let mut d = self.draft.borrow_mut();
                    if d.cfg.prompts.len() < 2 {
                        return;
                    }
                    let n = d.cfg.prompt;
                    d.cfg.prompts.remove(n);
                    d.cfg.prompt = n.min(d.cfg.prompts.len() - 1);
                }
                self.fill_prompts();
            }
            _ if (HOTKEY0..HOTKEY0 + 3).contains(&id) && note == BN_CLICKED => {
                self.listen((id - HOTKEY0) as usize);
            }
            _ => {}
        }
    }
}

const NONE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(0);

/// Цвет страницы вкладки в текущей теме Windows.
fn tab_page_color() -> COLORREF {
    const BODY: i32 = 10;
    unsafe {
        let theme = OpenThemeData(None, wide!("TAB"));
        if !theme.is_invalid()
            && let Ok(c) = crate::draw::Canvas::new(32, 32)
        {
            let r = rect(0, 0, 32, 32);
            let drawn = DrawThemeBackground(theme, c.dc, BODY, 0, &r, None).is_ok();
            let _ = CloseThemeData(theme);
            if drawn {
                return GetPixel(c.dc, 16, 16);
            }
        }
        COLORREF(GetSysColor(COLOR_3DFACE))
    }
}

fn slot(s: Service) -> usize {
    match s {
        Service::Claude => 0,
        Service::OpenAi => 1,
    }
}

fn pick_folder(owner: HWND, start: &str) -> Result<Option<PathBuf>> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        d.SetOptions(d.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start), None)
        {
            let _ = d.SetFolder(&i);
        }
        if d.Show(Some(owner)).is_err() {
            return Ok(None);
        }
        let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.0 as *const _));
        Ok((!s.is_empty()).then(|| PathBuf::from(s)))
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font.into());
            let _ = DeleteObject(self.page_brush.into());
        }
    }
}

impl Handler for Settings {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_COMMAND => {
                if !self.filling.get() {
                    self.command((wp.0 & 0xffff) as i16 as i32, (wp.0 >> 16) as u32);
                }
            }
            WM_NOTIFY => {
                let n = unsafe { &*(lp.0 as *const NMHDR) };
                if n.idFrom == TABS as usize && n.code == TCN_SELCHANGE {
                    self.stop_listening();
                    self.show_page(self.send(TABS, TCM_GETCURSEL, 0, 0).max(0) as usize);
                }
                return None;
            }
            WM_COMBO => self.caught(Combo::unpack(wp.0 as u32)),
            WM_EVENTS => self.checked_key(),
            // Настоящий диалог сам помнит, где был курсор, а обычному окну нужно помочь.
            WM_ACTIVATE if wp.0 & 0xffff == 0 => {
                self.stop_listening();
                let f = unsafe { GetFocus() };
                if unsafe { IsChild(hwnd, f) }.as_bool() {
                    self.focus.set(f);
                }
            }
            WM_ACTIVATE => {
                let f = self.focus.get();
                let f = if f.is_invalid() { self.item(TABS) } else { f };
                unsafe {
                    let _ = SetFocus(Some(f));
                }
            }
            WM_CTLCOLORSTATIC => unsafe {
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, crate::draw::colorref(0x1b1b1b));
                SetBkColor(dc, self.page);
                return Some(LRESULT(self.page_brush.0 as isize));
            },
            WM_CLOSE => win::destroy(hwnd),
            WM_DESTROY => {
                self.stop_listening();
                app::settings_closed();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
