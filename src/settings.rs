//! Окно параметров на обычных элементах Windows.

use crate::api::{self, Access};
use crate::app;
use crate::config::{Config, JPEG_QUALITY, Prompt, Reader, Service};
use crate::hotkey::{self, Combo};
use crate::i18n::{NAMES, T, t, tf};
use crate::secrets;
use crate::shot::Format;
use crate::translate;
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
const APPLY: i32 = 3;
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
const READER: i32 = 41;
const TARGET: i32 = 42;
const PLAIN_NOTE: i32 = 43;
const AUTO_DOWNLOAD: i32 = 44;
const LOCAL_LIST: i32 = 45;
const LOCAL_DELETE: i32 = 46;
const REMEMBER: i32 = 47;
const ON_TOP: i32 = 48;
const UPDATES: i32 = 49;
const QUALITY: i32 = 50;
const QUALITY_VALUE: i32 = 51;
/// Этого сообщения ползунка в библиотеке нет.
const TBM_GETPOS: u32 = WM_USER;

const READERS: [Reader; 2] = [Reader::Model, Reader::Windows];

/// Черновик: настройки меняются только после «Применить» или «ОК».
struct Draft {
    cfg: Config,
    /// Ключи всех сервисов в порядке `Service::ALL`.
    keys: Vec<String>,
    combos: [Option<Combo>; 3],
}

/// При каком сервисе элемент вкладки нужен.
#[derive(Clone, Copy, PartialEq)]
enum Group {
    Always,
    Ai,
    /// Переводчики без промпта.
    Plain,
    Local,
}

impl Group {
    fn fits(self, s: Service) -> bool {
        match self {
            Group::Always => true,
            Group::Ai => s.is_ai(),
            Group::Plain => !s.is_ai(),
            Group::Local => s == Service::Local,
        }
    }
}

pub struct Settings {
    hwnd: Cell<HWND>,
    dpi: u32,
    font: HFONT,
    /// Фон страницы вкладки: подписи должны с ним сливаться.
    page: COLORREF,
    page_brush: HBRUSH,
    /// Элементы вкладок: номер вкладки, группа и окно.
    parts: RefCell<Vec<(usize, Group, HWND)>>,
    /// Группа, в которую сейчас добавляются элементы.
    group: Cell<Group>,
    page_no: Cell<usize>,
    draft: RefCell<Draft>,
    /// Ключи и автозапуск, как они сохранены сейчас.
    saved_keys: RefCell<Vec<String>>,
    was_autostart: Cell<bool>,
    /// Какая из кнопок сочетаний ждёт нажатия.
    listening: Cell<Option<usize>>,
    /// Программа сама меняет поля, реагировать на это не нужно.
    filling: Cell<bool>,
    /// Поле, в котором был курсор, когда окно потеряло фокус.
    focus: Cell<HWND>,
    /// Номер последней проверки ключа: ответы на прежние не нужны.
    check_no: Cell<u32>,
    checking: Cell<bool>,
    /// Сервис, язык и промпт, как они были в настройках в последний раз. Их меняют и в окне
    /// перевода, пока параметры открыты.
    seen: RefCell<(Service, String, usize)>,
    /// Видит ли проверенная модель картинки.
    sight: Cell<Option<bool>>,
    /// Состояние проверки это предупреждение: его выделяем цветом.
    alarm: Cell<bool>,
    tx: Sender<Checked>,
    rx: Receiver<Checked>,
}

type Checked = (u32, Found);

/// Что выяснила проверка.
enum Found {
    /// `true`, если модель не выбрана и проверять больше нечего.
    List(std::result::Result<Vec<String>, String>, bool),
    Sight(std::result::Result<bool, String>),
}

impl Settings {
    pub fn open() -> Result<Rc<Settings>> {
        let cfg = (*app::cfg()).clone();
        let (cx, cy) = cursor();
        let mon = monitor_at(cx, cy);
        // Размер у окна постоянный. На низком экране с крупным масштабом делаем его мельче,
        // иначе нижние кнопки ушли бы под панель задач.
        let dpi = dpi_at(&mon).min((rh(&work_area(&mon)) * 96 / 628) as u32);
        let keys = Service::ALL.map(secrets::load).to_vec();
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
        let seen = (cfg.service, cfg.target.clone(), cfg.prompt);
        let s = Rc::new(Settings {
            hwnd: Cell::new(HWND::default()),
            dpi,
            font,
            page,
            page_brush: unsafe { CreateSolidBrush(page) },
            parts: RefCell::default(),
            group: Cell::new(Group::Always),
            page_no: Cell::new(0),
            draft: RefCell::new(Draft {
                cfg,
                keys: keys.clone(),
                combos,
            }),
            saved_keys: RefCell::new(keys),
            was_autostart: Cell::new(app::autostart()),
            listening: Cell::new(None),
            filling: Cell::new(false),
            focus: Cell::new(HWND::default()),
            check_no: Cell::new(0),
            checking: Cell::new(false),
            seen: RefCell::new(seen),
            sight: Cell::new(None),
            alarm: Cell::new(false),
            tx,
            rx,
        });
        let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let mut r = rect(0, 0, px(540, dpi), px(584, dpi));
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
                // Иначе параметры открылись бы под главным окном, которое держится поверх всех.
                ex: if app::cfg().on_top {
                    WS_EX_CONTROLPARENT | WS_EX_TOPMOST
                } else {
                    WS_EX_CONTROLPARENT
                },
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
                self.parts.borrow_mut().push((n, self.group.get(), h));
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
            (10, 10, 520, 522),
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
        self.check(0, HOTKEYS, T::HotkeysOn, 98);
        for (i, key) in [T::HotkeySnip, T::HotkeyTranslate, T::HotkeyArea]
            .into_iter()
            .enumerate()
        {
            let y = 124 + 29 * i as i32;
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
            (46, 214, 460, 34),
        );
        self.check(0, AUTOSAVE, T::AutoSave, 252);
        self.label(0, T::FolderLabel, 282);
        self.edit(0, FOLDER, ES_AUTOHSCROLL | ES_READONLY, (160, 282, 246, 24));
        self.button(Some(0), CHANGE, t(T::Change), (414, 281, 92, 26));
        self.label(0, T::FormatLabel, 316);
        self.combo(
            0,
            FORMAT,
            false,
            316,
            346,
            &Format::ALL.map(|f| {
                t(match f {
                    Format::Webp => T::FormatWebp,
                    Format::Png => T::FormatPng,
                    Format::Jpeg => T::FormatJpeg,
                })
            }),
        );
        self.label(0, T::JpegQuality, 346);
        self.add(
            Some(0),
            TRACKBAR_CLASSW,
            "",
            WS_TABSTOP.0 | TBS_NOTICKS,
            NONE,
            QUALITY,
            (152, 346, 290, 26),
        );
        let (value, at) = (wide!("STATIC"), (450, 350, 56, 20));
        self.add(Some(0), value, "", 0, NONE, QUALITY_VALUE, at);
        self.label(0, T::GifLimitLabel, 380);
        for (id, unit, x) in [
            (GIF_SECONDS, T::Seconds, 160),
            (GIF_MEGABYTES, T::Megabytes, 280),
        ] {
            self.edit(0, id, ES_NUMBER | ES_AUTOHSCROLL, (x, 380, 50, 24));
            let text = wide!("STATIC");
            self.add(Some(0), text, t(unit), 0, NONE, -1, (x + 56, 384, 56, 20));
        }
        self.note(0, -1, t(T::GifLimitNote), 408, 34);
        self.check(0, REMEMBER, T::RememberPlace, 448);
        self.check(0, ON_TOP, T::MainOnTop, 474);
        self.check(0, UPDATES, T::CheckUpdates, 500);

        self.label(1, T::ServiceLabel, 48);
        self.combo(
            1,
            SERVICE,
            false,
            48,
            346,
            &Service::ALL.map(translate::title),
        );

        self.group.set(Group::Ai);
        self.label(1, T::UrlLabel, 80);
        self.edit(1, URL, ES_AUTOHSCROLL, (160, 80, 346, 24));
        self.label(1, T::ModelLabel, 112);
        self.combo(1, MODEL, true, 112, 346, &[]);
        self.label(1, T::KeyLabel, 144);
        self.edit(1, KEY, ES_AUTOHSCROLL | ES_PASSWORD, (160, 144, 246, 24));
        self.button(Some(1), CHECK, t(T::Check), (414, 143, 92, 26));
        self.note(1, CHECK_STATUS, "", 174, 50);
        self.label(1, T::ReaderLabel, 232);
        self.combo(
            1,
            READER,
            false,
            232,
            346,
            &[t(T::ReaderModel), t(T::ReaderWindows)],
        );
        self.label(1, T::PromptLabel, 270);
        self.combo(1, PROMPTS, false, 270, 150, &[]);
        self.button(Some(1), PROMPT_ADD, t(T::PromptAdd), (318, 269, 92, 26));
        self.button(
            Some(1),
            PROMPT_DELETE,
            t(T::PromptDelete),
            (414, 269, 92, 26),
        );
        self.label(1, T::PromptName, 302);
        self.edit(1, PROMPT_NAME, ES_AUTOHSCROLL, (160, 302, 346, 24));
        self.edit(
            1,
            PROMPT_TEXT,
            ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL | WS_VSCROLL.0 as i32,
            (28, 336, 478, 124),
        );

        self.group.set(Group::Plain);
        self.label(1, T::TargetLabel, 80);
        let auto = tf(
            T::TargetAuto,
            translate::name(crate::i18n::texts(&self.draft.borrow().cfg.language).code),
        );
        let mut names = vec![auto.as_str()];
        names.extend(NAMES.map(|n| n.1));
        self.combo(1, TARGET, false, 80, 346, &names);
        self.note(1, PLAIN_NOTE, "", 114, 66);

        self.group.set(Group::Local);
        self.check(1, AUTO_DOWNLOAD, T::AutoDownload, 188);
        self.label(1, T::LocalModels, 220);
        self.add(
            Some(1),
            wide!("STATIC"),
            "",
            SS_NOPREFIX.0,
            NONE,
            LOCAL_LIST,
            (160, 224, 246, 140),
        );
        self.button(
            Some(1),
            LOCAL_DELETE,
            t(T::PromptDelete),
            (414, 219, 92, 26),
        );
        self.group.set(Group::Always);

        self.button(None, ABOUT, t(T::About), (10, 544, 130, 28));
        self.button(None, OK, t(T::Ok), (218, 544, 100, 28));
        self.button(None, CANCEL, t(T::Cancel), (324, 544, 100, 28));
        self.button(None, APPLY, t(T::Apply), (430, 544, 100, 28));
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

        let format = index(Format::ALL.iter().position(|f| *f == cfg.format));
        // Первым в списке стоит «как у приложения».
        let target = index(NAMES.iter().position(|n| n.0 == cfg.target).map(|i| i + 1));
        self.put(GIF_SECONDS, &cfg.gif_seconds.to_string());
        self.put(GIF_MEGABYTES, &cfg.gif_megabytes.to_string());
        self.send(GIF_SECONDS, EM_SETLIMITTEXT, 4, 0);
        self.send(GIF_MEGABYTES, EM_SETLIMITTEXT, 3, 0);
        self.send(FORMAT, CB_SETCURSEL, format, 0);
        let (low, high) = (*JPEG_QUALITY.start(), *JPEG_QUALITY.end());
        self.send(QUALITY, TBM_SETRANGEMIN, 0, low as isize);
        self.send(QUALITY, TBM_SETRANGEMAX, 0, high as isize);
        self.send(QUALITY, TBM_SETPAGESIZE, 0, 5);
        self.send(QUALITY, TBM_SETPOS, 1, cfg.jpeg_quality as isize);
        self.show_quality();
        self.send(SERVICE, CB_SETCURSEL, slot(cfg.service), 0);
        self.send(TARGET, CB_SETCURSEL, target, 0);
        self.send(AUTO_DOWNLOAD, BM_SETCHECK, cfg.auto_download as usize, 0);
        self.send(AUTOSTART, BM_SETCHECK, self.was_autostart.get() as usize, 0);
        self.send(EXIT, BM_SETCHECK, cfg.exit_on_close as usize, 0);
        self.send(REMEMBER, BM_SETCHECK, cfg.remember_place as usize, 0);
        self.send(ON_TOP, BM_SETCHECK, cfg.on_top as usize, 0);
        self.send(UPDATES, BM_SETCHECK, cfg.check_updates as usize, 0);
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
        self.touch(false);
    }

    /// Насколько сжимать JPEG. Ползунок нужен и при другом формате: в JPEG можно сохранить и
    /// отдельный снимок.
    fn quality(&self) -> u8 {
        self.send(QUALITY, TBM_GETPOS, 0, 0) as u8
    }

    fn show_quality(&self) {
        self.put(QUALITY_VALUE, &format!("{} %", self.quality()));
    }

    fn enable(&self) {
        let hot = self.checked(HOTKEYS);
        for i in 0..3 {
            self.allow(HOTKEY0 + i, hot, HOTKEYS);
        }
        let many = self.draft.borrow().cfg.prompts.len() > 1;
        self.allow(PROMPT_DELETE, many, PROMPTS);
    }

    /// Включает или гасит элемент. С погасшего курсор переходит на `next`, иначе окно перестало
    /// бы слышать клавиатуру.
    fn allow(&self, id: i32, on: bool, next: i32) {
        let h = self.item(id);
        unsafe {
            if !on && GetFocus() == h {
                let _ = SetFocus(Some(self.item(next)));
            }
            let _ = EnableWindow(h, on);
        }
    }

    /// Есть ли что применять.
    fn touch(&self, changed: bool) {
        self.allow(APPLY, changed, OK);
    }

    fn show_combo(&self, i: usize, c: Option<Combo>) {
        let s = c.map_or(t(T::HotkeyNone).to_string(), |c| c.to_string());
        self.put(HOTKEY0 + i as i32, &s);
    }

    fn fill_service(&self) {
        let (s, e, key) = {
            let d = self.draft.borrow();
            let s = d.cfg.service;
            (s, d.cfg.endpoint(s).cloned(), d.keys[slot(s)].clone())
        };
        self.filling.set(true);
        self.sight.set(None);
        if let Some(e) = e {
            self.put(URL, &e.url);
            self.fill_models(&e.model, &e.recent, &[]);
            self.put(KEY, &key);
            let reader = READERS.iter().position(|r| *r == e.reader).unwrap_or(0);
            self.send(READER, CB_SETCURSEL, reader, 0);
            let note = if s == Service::LmStudio {
                T::KeyOptional
            } else {
                T::KeyStored
            };
            self.check_status(t(note), false);
        } else if s == Service::Local {
            self.put(PLAIN_NOTE, t(T::LocalNote));
            self.fill_local();
        } else {
            self.put(PLAIN_NOTE, t(T::MyMemoryNote));
        }
        self.filling.set(false);
        // Проверка прежнего сервиса к новому не относится.
        self.check_no.set(self.check_no.get() + 1);
        self.checking.set(false);
        self.allow(URL, !s.fixed_url(), SERVICE);
        self.allow(CHECK, true, KEY);
        self.show_page(self.page_no.get());
    }

    /// Список моделей: сверху те, которыми уже пользовались.
    fn fill_models(&self, now: &str, recent: &[String], all: &[String]) {
        let filling = self.filling.replace(true);
        self.send(MODEL, CB_RESETCONTENT, 0, 0);
        let rest = all.iter().filter(|m| !recent.contains(m));
        for m in recent.iter().chain(rest) {
            let s = w(m);
            self.send(MODEL, CB_ADDSTRING, 0, s.as_ptr() as isize);
        }
        self.put(MODEL, now);
        self.filling.set(filling);
    }

    /// После сохранения нынешняя модель попадает в начало списка.
    fn fill_recent(&self) {
        let e = {
            let d = self.draft.borrow();
            d.cfg.endpoint(d.cfg.service).cloned()
        };
        if let Some(e) = e {
            let n = self.send(MODEL, CB_GETCOUNT, 0, 0).max(0) as usize;
            let all: Vec<String> = (0..n).map(|i| self.list_item(MODEL, i)).collect();
            self.fill_models(&e.model, &e.recent, &all);
        }
    }

    fn list_item(&self, id: i32, i: usize) -> String {
        let n = self.send(id, CB_GETLBTEXTLEN, i, 0).max(0) as usize;
        let mut b = vec![0u16; n + 1];
        self.send(id, CB_GETLBTEXT, i, b.as_mut_ptr() as isize);
        from_wide(&b)
    }

    fn fill_local(&self) {
        let (have, mb) = crate::local::installed();
        let list: Vec<String> = have.iter().map(|(a, b)| format!("{a} → {b}")).collect();
        let text = if have.is_empty() {
            t(T::LocalNone).to_string()
        } else {
            format!("{}\r\n{mb} {}", list.join(",  "), t(T::Megabytes))
        };
        self.put(LOCAL_LIST, &text);
        self.allow(LOCAL_DELETE, !have.is_empty(), SERVICE);
    }

    fn read_service(&self) {
        let reader = READERS[self.selected(READER)];
        let (url, model, key) = (self.get(URL), self.get(MODEL), self.get(KEY));
        let mut d = self.draft.borrow_mut();
        let s = d.cfg.service;
        let Some(e) = d.cfg.endpoint_mut(s) else {
            return;
        };
        e.url = url.trim().into();
        e.model = model.trim().into();
        e.reader = reader;
        d.keys[slot(s)] = key.trim().into();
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
        self.page_no.set(n);
        let service = self.draft.borrow().cfg.service;
        let parts = self.parts.borrow().clone();
        // С конца: тогда первый элемент окажется выше всех, и Tab пойдёт сверху вниз.
        for (page, group, h) in parts.into_iter().rev() {
            let on = page == n && group.fits(service);
            unsafe {
                let _ = ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
                // Элементы вкладки должны лежать выше самой вкладки.
                let _ = SetWindowPos(
                    h,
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
            self.touch(true);
        } else if c.usable() {
            self.draft.borrow_mut().combos[i] = Some(c);
            self.touch(true);
        } else if c.vk != ESC {
            // Просто буква: ждём дальше настоящее сочетание.
            return hotkey::listen(self.hwnd.get());
        }
        self.stop_listening();
    }

    fn check_status(&self, s: &str, alarm: bool) {
        self.alarm.set(alarm);
        self.put(CHECK_STATUS, s);
    }

    /// Спрашивает список моделей, а если модель выбрана, то проверяет и её саму: отвечает ли
    /// она и видит ли картинки.
    fn check_key(&self) {
        self.read_service();
        let a = {
            let d = self.draft.borrow();
            let s = d.cfg.service;
            let Some(e) = d.cfg.endpoint(s) else { return };
            Access {
                service: s,
                url: e.url.clone(),
                model: e.model.clone(),
                key: d.keys[slot(s)].clone(),
            }
        };
        self.sight.set(None);
        self.check_status(t(T::Checking), false);
        self.checking.set(true);
        self.allow(CHECK, false, KEY);
        let number = (1000 + random_number() % 9000).to_string();
        let picture = number_picture(&number);
        let (tx, hwnd) = (self.tx.clone(), self.hwnd.get().0 as isize);
        let no = self.check_no.get() + 1;
        self.check_no.set(no);
        std::thread::spawn(move || {
            let send = |f| {
                if tx.send((no, f)).is_ok() {
                    post(hwnd, WM_EVENTS, 0, 0);
                }
            };
            send(Found::List(api::models(&a), a.model.is_empty()));
            if !a.model.is_empty() {
                send(Found::Sight(
                    picture.and_then(|p| api::sees(&a, p, &number)),
                ));
            }
        });
    }

    fn checked_key(&self) {
        while let Ok((no, found)) = self.rx.try_recv() {
            if no != self.check_no.get() {
                continue;
            }
            let model = self.get(MODEL);
            let last = matches!(found, Found::Sight(_) | Found::List(_, true));
            if last {
                self.checking.set(false);
                self.allow(CHECK, true, KEY);
            }
            match found {
                Found::List(Ok(list), _) => {
                    let recent = {
                        let d = self.draft.borrow();
                        let e = d.cfg.endpoint(d.cfg.service);
                        e.map(|e| e.recent.clone()).unwrap_or_default()
                    };
                    self.fill_models(&model, &recent, &list);
                    if last {
                        self.check_status(&tf(T::CheckOk, &list.len().to_string()), false);
                    }
                }
                Found::List(Err(e), true) => self.check_status(&e, true),
                // Не у всех серверов есть список моделей: решит ответ самой модели.
                Found::List(Err(_), false) => {}
                Found::Sight(Ok(sees)) => {
                    {
                        let mut d = self.draft.borrow_mut();
                        let s = d.cfg.service;
                        if let Some(e) = d.cfg.endpoint_mut(s) {
                            e.remember();
                        }
                    }
                    self.sight.set(Some(sees));
                    self.show_sight();
                    self.touch(true);
                }
                Found::Sight(Err(e)) => self.check_status(&e, true),
            }
        }
    }

    /// Говорит, что умеет модель, и предупреждает, если это расходится с выбором ниже.
    fn show_sight(&self) {
        let Some(sees) = self.sight.get() else { return };
        let reader = READERS[self.selected(READER)];
        let (can, advice) = match (sees, reader) {
            (true, Reader::Model) => (T::CheckSees, None),
            (true, Reader::Windows) => (T::CheckSees, Some(T::CheckUseModel)),
            (false, Reader::Windows) => (T::CheckBlind, None),
            (false, Reader::Model) => (T::CheckBlind, Some(T::CheckUseWindows)),
        };
        let mut s = t(can).to_string();
        if let Some(a) = advice {
            s.push(' ');
            s.push_str(t(a));
        }
        self.check_status(&s, advice.is_some());
    }

    fn delete_models(&self) {
        if let Err(e) = crate::local::remove_all() {
            self.complain(&e.to_string());
        }
        self.fill_local();
    }

    fn pick_folder(&self) {
        let now = self.get(FOLDER);
        if let Ok(Some(p)) = pick_folder(self.hwnd.get(), &now) {
            self.put(FOLDER, &p.to_string_lossy());
        }
    }

    /// Сохраняет настройки. `false`, если что-то помешало.
    fn save(&self) -> bool {
        self.stop_listening();
        self.read_service();
        self.read_prompt();
        let on = self.checked(HOTKEYS);
        let combos = self.draft.borrow().combos;
        let same = [(0, 1), (0, 2), (1, 2)]
            .iter()
            .any(|&(a, b)| combos[a].is_some() && combos[a] == combos[b]);
        if on && same {
            self.complain(t(T::HotkeySame));
            return false;
        }
        // Пока окно открыто, программа могла запомнить своё: место окна, инструмент, формат записи.
        // Поэтому берём нынешние настройки и меняем в них только то, что есть в этом окне.
        let mut cfg = (*app::cfg()).clone();
        // Пустое поле значит то же, что и ноль: предела нет.
        let number = |id| self.get(id).trim().parse::<u32>().unwrap_or(0);
        let name = |c: Option<Combo>| c.map_or(String::new(), |c| c.to_string());
        cfg.gif_seconds = number(GIF_SECONDS);
        cfg.gif_megabytes = number(GIF_MEGABYTES);
        cfg.format = Format::ALL[self.selected(FORMAT)];
        cfg.jpeg_quality = self.quality();
        cfg.exit_on_close = self.checked(EXIT);
        cfg.hotkeys_enabled = on;
        cfg.autosave = self.checked(AUTOSAVE);
        cfg.save_dir = PathBuf::from(self.get(FOLDER));
        cfg.hotkey_snip = name(combos[0]);
        cfg.hotkey_translate = name(combos[1]);
        cfg.hotkey_area = name(combos[2]);
        cfg.remember_place = self.checked(REMEMBER);
        cfg.on_top = self.checked(ON_TOP);
        cfg.check_updates = self.checked(UPDATES);
        cfg.auto_download = self.checked(AUTO_DOWNLOAD);
        cfg.target = match self.selected(TARGET) {
            0 => "auto".into(),
            n => NAMES[n - 1].0.into(),
        };
        let keys = {
            let mut d = self.draft.borrow_mut();
            let s = d.cfg.service;
            if let Some(e) = d.cfg.endpoint_mut(s) {
                e.remember();
            }
            cfg.service = s;
            cfg.claude = d.cfg.claude.clone();
            cfg.openrouter = d.cfg.openrouter.clone();
            cfg.lmstudio = d.cfg.lmstudio.clone();
            cfg.openai = d.cfg.openai.clone();
            cfg.prompts = d.cfg.prompts.clone();
            cfg.prompt = d.cfg.prompt;
            d.keys.clone()
        };
        let before = self.saved_keys.borrow().clone();
        let done = self.save_keys(&keys).and_then(|()| {
            let auto = self.checked(AUTOSTART);
            if auto != self.was_autostart.get() {
                app::set_autostart(auto).map_err(|e| e.message())?;
                self.was_autostart.set(auto);
            }
            app::apply_settings(cfg.clone()).map_err(|e| e.to_string())
        });
        if let Err(e) = done {
            // Новый ключ не должен остаться при старом адресе.
            let _ = self.save_keys(&before);
            self.complain(&format!("{}\n{e}", t(T::ErrConfigSave)));
            return false;
        }
        *self.seen.borrow_mut() = (cfg.service, cfg.target, cfg.prompt);
        self.touch(false);
        // Главное окно могло только что встать поверх всех, и параметры остались бы под ним.
        let place = if cfg.on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe {
            let _ = SetWindowPos(self.hwnd.get(), Some(place), 0, 0, 0, 0, flags);
        }
        true
    }

    fn save_keys(&self, keys: &[String]) -> std::result::Result<(), String> {
        for (i, s) in Service::ALL.into_iter().enumerate() {
            let changed = keys[i] != self.saved_keys.borrow()[i];
            if changed {
                secrets::save(s, &keys[i]).map_err(|e| e.message())?;
                self.saved_keys.borrow_mut()[i] = keys[i].clone();
            }
        }
        Ok(())
    }

    /// Сервис, язык или промпт сменили в окне перевода: показываем то же и здесь, иначе «ОК»
    /// вернул бы прежний выбор.
    fn follow_choice(&self) {
        let c = app::cfg();
        let now = (c.service, c.target.clone(), c.prompt);
        let old = self.seen.replace(now.clone());
        if now.0 != old.0 {
            self.read_service();
            self.draft.borrow_mut().cfg.service = now.0;
            self.send(SERVICE, CB_SETCURSEL, slot(now.0), 0);
            self.fill_service();
        }
        if now.1 != old.1 {
            let n = NAMES.iter().position(|n| n.0 == now.1);
            self.send(TARGET, CB_SETCURSEL, n.map_or(0, |i| i + 1), 0);
        }
        let same_list = self.draft.borrow().cfg.prompts.len() == c.prompts.len();
        if now.2 != old.2 && same_list {
            self.read_prompt();
            self.draft.borrow_mut().cfg.prompt = now.2;
            self.fill_prompts();
        }
    }

    fn complain(&self, s: &str) {
        let (s, title) = (w(s), w("SuperSnipping"));
        unsafe {
            MessageBoxW(Some(self.hwnd.get()), pw(&s), pw(&title), MB_ICONWARNING);
        }
    }

    fn command(&self, id: i32, note: u32) {
        let edited = match id {
            EXIT | AUTOSTART | HOTKEYS | AUTOSAVE | AUTO_DOWNLOAD | REMEMBER | ON_TOP | UPDATES => {
                note == BN_CLICKED
            }
            SERVICE | FORMAT | READER | TARGET | PROMPTS => note == CBN_SELCHANGE,
            MODEL => note == CBN_SELCHANGE || note == CBN_EDITCHANGE,
            URL | KEY | PROMPT_NAME | PROMPT_TEXT | GIF_SECONDS | GIF_MEGABYTES | FOLDER => {
                note == EN_CHANGE
            }
            PROMPT_ADD | PROMPT_DELETE => true,
            _ => false,
        };
        if edited {
            self.touch(true);
        }
        match id {
            OK => {
                if self.save() {
                    win::destroy(self.hwnd.get());
                }
            }
            APPLY => {
                if self.save() {
                    self.fill_recent();
                }
            }
            LOCAL_DELETE => self.delete_models(),
            READER if edited => self.show_sight(),
            // Прежняя проверка относилась к другой модели, адресу или ключу.
            MODEL | URL | KEY if edited => {
                if self.sight.take().is_some() || self.checking.replace(false) {
                    self.check_no.set(self.check_no.get() + 1);
                    self.allow(CHECK, true, KEY);
                    self.check_status("", false);
                }
            }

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
                let s = Service::ALL[self.selected(SERVICE)];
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
    Service::ALL.iter().position(|x| *x == s).unwrap_or(0)
}

/// Число для проверки модели, каждый раз другое.
fn random_number() -> u32 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.subsec_nanos() / 1000)
}

/// Картинка с числом: по ответу видно, смотрит ли модель на картинки.
pub fn number_picture(number: &str) -> std::result::Result<Vec<u8>, String> {
    let mut c = crate::draw::Canvas::new(360, 160).map_err(|e| e.message())?;
    let all = rect(0, 0, 360, 160);
    c.pix().fill(&all, 0xffffff);
    let fonts = crate::draw::Fonts::new(480);
    c.text(number, &all, fonts.ui, 0x101010, DT_CENTER);
    c.crop(&all).ok_or("no picture")?.png()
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
            WM_NEW_SETTINGS => self.follow_choice(),
            // Настоящий диалог сам помнит, где был курсор, а обычному окну нужно помочь.
            WM_ACTIVATE if wp.0 & 0xffff == 0 => {
                self.stop_listening();
                let f = unsafe { GetFocus() };
                if unsafe { IsChild(hwnd, f) }.as_bool() {
                    self.focus.set(f);
                }
            }
            WM_ACTIVATE => {
                // Пока окно было в стороне, перевод мог загрузить новую модель.
                let local = self.draft.borrow().cfg.service == Service::Local;
                if local && !self.item(LOCAL_LIST).is_invalid() {
                    self.fill_local();
                }
                let f = self.focus.get();
                let f = if f.is_invalid() { self.item(TABS) } else { f };
                unsafe {
                    let _ = SetFocus(Some(f));
                }
            }
            WM_HSCROLL if lp.0 == self.item(QUALITY).0 as isize => {
                self.show_quality();
                self.touch(true);
            }
            WM_CTLCOLORSTATIC => unsafe {
                let dc = HDC(wp.0 as *mut _);
                let alarm = self.alarm.get() && lp.0 == self.item(CHECK_STATUS).0 as isize;
                let ink = if alarm { 0xc42b1c } else { 0x1b1b1b };
                SetTextColor(dc, crate::draw::colorref(ink));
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
