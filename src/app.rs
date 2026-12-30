//! Сердце программы: трей, горячие клавиши и связь между окнами.

use crate::animate::{Scene, Style};
use crate::api::Access;
use crate::clip::{self, Clip, Made};
use crate::config::{Config, Drawing, LAYOUT, Loaded, Service, data_dir};
use crate::countdown::Countdown;
use crate::dialog::{self, Dialog};
use crate::edit::Mark;
use crate::home::Home;
use crate::hotkey::{self, Combo};
use crate::i18n::{self, T, t, tf};
use crate::panel::Panel;
use crate::record::Finished;
use crate::settings::Settings;
use crate::shot::{Format, Shot};
use crate::strip::popup;
use crate::track::Track;
use crate::translate::{self, Order, Placed, Task};
use crate::update::{self, Release, Version};
use crate::util::*;
use crate::win::{self, Handler, Spec};
use crate::{clipboard, overlay};
use std::cell::{Cell, OnceCell, RefCell};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{TDCBF_NO_BUTTON, TDCBF_YES_BUTTON};
use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, Result, w as wide};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Snip,
    Translate,
    Pin,
}

/// Имя для поиска уже запущенной копии. Переменная окружения отделяет проверочный запуск
/// от программы, которой пользуется человек.
pub fn instance_name() -> String {
    let suffix = std::env::var("SUPERSNIPPING_INSTANCE").unwrap_or_default();
    format!("SuperSnippingHost{suffix}")
}

const TRAY_ID: u32 = 1;
const START_TIMER: usize = 1;
const TRAY_TIMER: usize = 2;
/// Программа ждёт, пока прочитают последнее уведомление.
const LINGER_TIMER: usize = 3;
/// Предложить новую версию помешало начатое дело: пробуем ещё раз.
const OFFER_TIMER: usize = 4;
const RUN_KEY: PCWSTR = wide!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = wide!("SuperSnipping");

pub struct App {
    hwnd: Cell<HWND>,
    cfg: RefCell<Rc<Config>>,
    path: PathBuf,
    home: RefCell<Option<Rc<Home>>>,

    /// Какому окну вернуть фокус после снимка.
    return_to: Cell<HWND>,
    /// Сколько открыто окон с переводом, текстом и закреплённой областью.
    panels: Cell<usize>,
    /// Главное окно закрыли: программа завершится вместе с последним окном.
    leaving: Cell<bool>,
    lingering: Cell<bool>,
    chat: RefCell<Option<Rc<Panel>>>,
    /// Окно с текстом перевода того снимка, который открыт в главном окне.
    follower: RefCell<Option<Rc<Panel>>>,
    settings: RefCell<Option<Rc<Settings>>>,
    /// Режим, который начнётся, когда погаснет меню трея.
    pending: Cell<Mode>,
    /// Идёт отсчёт перед отложенным снимком; главное окно на это время спрятано.
    countdown: RefCell<Option<Rc<Countdown>>>,
    /// Вышла новая версия, и о ней ещё не спросили.
    newer: RefCell<Option<Release>>,
    /// После завершения программу нужно запустить снова; `true`, если сразу в трей.
    again: Cell<Option<bool>>,
    taskbar_created: u32,
    /// Файл настроек не удалось прочитать: перед первой записью нужна его копия.
    keep_old: Cell<bool>,
    notes: Receiver<Note>,
    notes_tx: Sender<Note>,
}

/// Готовая анимация рисунка.
#[derive(Clone)]
pub struct Gif {
    pub path: PathBuf,
    /// Лежит в папке снимков. Иначе это временный файл, который нужен только буферу обмена.
    pub kept: bool,
    /// До какой длинной стороны его пришлось уменьшить ради предела размера.
    pub shrunk: Option<i32>,
}

/// Сообщение главному окну из фонового потока.
pub enum Note {
    SaveFailed(String),
    /// Готова анимация рисунка.
    /// Число это номер рисунка, с которого её сделали.
    Animated(u32, std::result::Result<Gif, String>),
    /// Снимок записан туда, куда его попросили сохранить.
    Saved(String),
    /// Запись закончилась. Число это окно, которое её начало: его могли уже закрыть.
    /// Прямоугольник это место на экране.
    Recorded(isize, RECT, std::result::Result<Finished, String>),
    /// Сколько процентов записи собрано; первое число это номер рисунка.
    Progress(u32, u32),
    /// Найден путь элемента, к которому должна прилипнуть пометка.
    Followed(Followed),
    /// Последний выпуск на GitHub.
    Latest(Release),
    /// Новая версия загружается: номер и сколько процентов готово.
    Updating(Version, u32),
    Updated(Version, std::result::Result<(), String>),
    /// Перевод прямо на снимке: чем занят и чем закончился. Число это номер заказа.
    Placing(u32, String),
    Placed(u32, Placed),
}

pub struct Followed {
    pub id: u64,
    pub end: usize,
    pub alone: bool,
    pub now: Duration,
    pub track: std::result::Result<Option<Arc<Track>>, String>,
    /// По этому флагу узнают, что ответ относится к нынешней записи.
    pub cancel: Arc<AtomicBool>,
}

/// Позволяет фоновому потоку сообщить о результате, даже если его окно закрыто.
#[derive(Clone)]
pub struct Reporter(Sender<Note>, isize);

impl Reporter {
    pub fn send(&self, n: Note) {
        if self.0.send(n).is_ok() {
            post(self.1, WM_EVENTS, 0, 0);
        }
    }
}

pub fn reporter() -> Reporter {
    let a = app();
    Reporter(a.notes_tx.clone(), a.hwnd.get().0 as isize)
}

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// Незаконченные сохранения и записи: при выходе их нужно дождаться.
static JOBS: AtomicUsize = AtomicUsize::new(0);

pub struct Job(isize);

impl Job {
    pub fn start() -> Job {
        JOBS.fetch_add(1, SeqCst);
        let host = APP.with(|a| a.get().map_or(0, |a| a.hwnd.get().0 as isize));
        Job(host)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        JOBS.fetch_sub(1, SeqCst);
        // Возможно, программа ждала только этого.
        if self.0 != 0 {
            post(self.0, WM_QUIT_CHECK, 0, 0);
        }
    }
}

pub fn wait_for_jobs() {
    for _ in 0..200 {
        if JOBS.load(SeqCst) == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn app() -> Rc<App> {
    APP.with(|a| a.get().expect("app is started").clone())
}

pub fn cfg() -> Rc<Config> {
    app().cfg.borrow().clone()
}

pub fn hwnd() -> HWND {
    app().hwnd.get()
}

fn home() -> Option<Rc<Home>> {
    app().home.borrow().clone()
}

fn set_cfg(c: Config) -> std::io::Result<()> {
    let a = app();
    if a.keep_old.get() {
        std::fs::copy(&a.path, a.path.with_file_name("config.broken.json"))?;
        a.keep_old.set(false);
    }
    c.save(&a.path)?;
    *a.cfg.borrow_mut() = Rc::new(c);
    Ok(())
}

/// Меняет настройки на ходу, без окна параметров.
pub fn update_cfg(f: impl FnOnce(&mut Config)) {
    let mut c = (*cfg()).clone();
    f(&mut c);
    if let Err(e) = set_cfg(c) {
        notify(&format!("{}\n{e}", t(T::ErrConfigSave)));
    }
}

/// Меняет способ перевода и сообщает об этом остальным окнам.
pub fn choose(f: impl FnOnce(&mut Config)) {
    update_cfg(f);
    win::tell_all(WM_NEW_SETTINGS);
}

pub fn apply_settings(c: Config) -> std::io::Result<()> {
    set_cfg(c)?;

    apply_hotkeys();
    win::tell_all(WM_NEW_SETTINGS);
    if let Some(h) = home() {
        h.buttons();
        h.keep_on_top();
    }
    Ok(())
}

fn apply_hotkeys() {
    let c = cfg();
    let combo = |s: &str| c.hotkeys_enabled.then(|| Combo::parse(s)).flatten();
    hotkey::apply(
        hwnd(),
        [
            combo(&c.hotkey_snip),
            combo(&c.hotkey_translate),
            combo(&c.hotkey_area),
        ],
    );
}

// ---- Запуск ----

pub fn start() -> Result<()> {
    let path = data_dir().join("config.json");
    let (mut first_run, mut keep_old, mut warning) = (false, false, None);
    let cfg = match Config::load(&path) {
        Loaded::Ok(c) => newer(c),
        Loaded::First(c) => {
            first_run = true;
            c
        }
        Loaded::Broken(c) => {
            warning = Some(T::ErrConfig);
            c
        }
        Loaded::Unreadable(c) => {
            warning = Some(T::ErrConfigRead);
            keep_old = true;
            c
        }
    };
    i18n::set(&cfg.language);
    let (notes_tx, notes) = channel();
    let a = Rc::new(App {
        hwnd: Cell::new(HWND::default()),
        cfg: RefCell::new(Rc::new(cfg)),
        path,
        home: RefCell::default(),

        return_to: Cell::new(HWND::default()),
        panels: Cell::new(0),
        leaving: Cell::new(false),
        lingering: Cell::new(false),
        chat: RefCell::default(),
        follower: RefCell::default(),
        settings: RefCell::default(),
        pending: Cell::new(Mode::Snip),
        countdown: RefCell::default(),
        newer: RefCell::default(),
        again: Cell::new(None),
        taskbar_created: unsafe { RegisterWindowMessageW(wide!("TaskbarCreated")) },
        keep_old: Cell::new(keep_old),
        notes,
        notes_tx,
    });
    let hwnd = win::create(
        Spec {
            title: &instance_name(),
            style: WS_POPUP,
            ex: WS_EX_TOOLWINDOW,
            rect: RECT::default(),
            owner: None,
            dialog: false,
        },
        a.clone(),
    )?;
    a.hwnd.set(hwnd);
    APP.with(|c| {
        let _ = c.set(a);
    });
    tray(NIM_ADD, None);
    clean_temp();
    update::sweep();
    apply_hotkeys();
    if first_run {
        // Файл создаём сразу: по нему программа узнаёт, что это уже не первый запуск.
        update_cfg(|_| {});
    }
    if let Some(key) = warning {
        notify(t(key));
    }
    Ok(())
}

/// Переводит настройки прошлой версии на новый вид. Сервисом по умолчанию там был Claude, и без
/// ключа он не работал: теперь на его месте перевод без интернета.
fn newer(mut c: Config) -> Config {
    // В настройках 0.3.0 записан показ поверх оригинала и у тех, кто его не выбирал.
    if c.layout < 2 {
        c.live_in_window = true;
    }
    if c.layout < 1 {
        for s in Service::ALL {
            if let Some(e) = c.endpoint_mut(s) {
                e.remember();
            }
        }
        if !Access::from(&c, c.service).is_some_and(|a| a.ready()) {
            c.service = Service::Local;
        }
    }
    c.layout = LAYOUT;
    c
}

#[cfg(test)]
#[test]
fn older_settings_are_renewed_once() {
    let saved = |layout| Config {
        layout,
        live_in_window: false,
        service: Service::MyMemory,
        ..Default::default()
    };
    let c = newer(saved(1));
    assert!(c.live_in_window && c.layout == LAYOUT && c.service == Service::MyMemory);
    // Выбранное после обновления остаётся.
    assert!(!newer(saved(LAYOUT)).live_in_window);
}

// ---- Трей ----

fn tray(action: NOTIFY_ICON_MESSAGE, balloon: Option<&str>) {
    let mut d = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd(),
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: WM_TRAY,
        hIcon: win::small_icon(),
        ..Default::default()
    };
    let fill = |to: &mut [u16], s: &str| {
        let n = to.len() - 1;
        for (d, c) in to.iter_mut().take(n).zip(s.encode_utf16()) {
            *d = c;
        }
    };
    fill(&mut d.szTip, "SuperSnipping");
    if let Some(s) = balloon {
        d.uFlags |= NIF_INFO;
        fill(&mut d.szInfoTitle, "SuperSnipping");
        fill(&mut d.szInfo, s);
    }
    unsafe {
        let mut ok = Shell_NotifyIconW(action, &d).as_bool();
        if action == NIM_ADD && !ok {
            // Отказ бывает и тогда, когда значок на самом деле уже на месте.
            ok = Shell_NotifyIconW(NIM_MODIFY, &d).as_bool();
        }
        if action == NIM_ADD && ok {
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        } else if action == NIM_ADD {
            // Сразу после входа в Windows панель задач может быть ещё не готова.
            SetTimer(Some(hwnd()), TRAY_TIMER, 2000, None);
        }
    }
}

/// Показывает уведомление Windows.
pub fn notify(s: &str) {
    tray(NIM_MODIFY, Some(s));
}

fn tray_menu(x: i32, y: i32) {
    let a = app();
    let c = cfg();
    let with_key = |label: &str, key: &str| {
        if c.hotkeys_enabled && Combo::parse(key).is_some() {
            format!("{label}\t{key}")
        } else {
            label.to_string()
        }
    };
    let mut items = vec![
        (1, with_key(t(T::Snip), &c.hotkey_snip), false),
        (
            2,
            with_key(t(T::HotkeyTranslate), &c.hotkey_translate),
            false,
        ),
        (3, t(T::PinArea).to_string(), false),
        (6, t(T::OpenWindow).to_string(), false),
        (0, String::new(), false),
    ];
    if c.service.is_ai() {
        for (i, p) in c.prompts.iter().enumerate() {
            items.push((100 + i, p.name.clone(), i == c.prompt));
        }
        items.push((0, String::new(), false));
    }
    items.extend([
        (4, t(T::Settings).to_string(), false),
        (7, t(T::About).to_string(), false),
        (5, t(T::Exit).to_string(), false),
    ]);
    unsafe {
        // Без этого меню трея не закрывается щелчком мимо него.
        let _ = SetForegroundWindow(a.hwnd.get());
    }
    let n = popup(a.hwnd.get(), (x, y), &items);
    match n {
        1 => start_soon(Mode::Snip),
        2 => start_soon(Mode::Translate),
        3 => start_soon(Mode::Pin),
        4 => open_settings(),
        5 => win::destroy(a.hwnd.get()),
        6 => open_current(),
        7 => about(a.hwnd.get()),
        n if n >= 100 => {
            choose(|c| c.prompt = (n - 100).min(c.prompts.len() - 1));
        }
        _ => {}
    }
}

/// Даёт меню и всплывающим окнам трея погаснуть, чтобы они не попали на снимок.
pub fn start_soon(mode: Mode) {
    let a = app();
    a.pending.set(mode);
    unsafe {
        SetTimer(Some(a.hwnd.get()), START_TIMER, 220, None);
    }
}

// ---- Снимки ----

pub fn begin(mode: Mode) {
    begin_from(mode, unsafe { GetForegroundWindow() });
}

/// `back`: окно, которому потом вернуть фокус.
fn begin_from(mode: Mode, back: HWND) {
    if overlay::is_open() {
        return;
    }
    let a = app();
    a.return_to.set(back);
    let countdown = a.countdown.take();
    if let Some(c) = &countdown {
        c.close();
    }
    if let Some(h) = home() {
        win::cloak(h.hwnd(), true);
        if countdown.is_some() {
            // Дальше всё как обычно: окно на месте, но на снимок не попадёт.
            h.unduck();
        }
    }
    if let Some(p) = follower() {
        win::cloak(p.hwnd(), true);
    }
    // Свои окна на снимке не нужны. Ждём, пока они действительно исчезнут с экрана.
    unsafe {
        let _ = DwmFlush();
    }
    if let Err(e) = overlay::open(mode) {
        cancelled(true);
        notify(&format!("{}\n{}", t(T::ErrCapture), e.message()));
    }
}

/// Снимок через несколько секунд. За это время можно открыть меню, которое закрылось бы от
/// нажатия на кнопку: когда отсчёт закончится, экран замрёт вместе с ним.
pub fn snip_in(seconds: u32) {
    let Some(h) = home() else { return };
    match Countdown::start(&win::window_rect(h.hwnd()), seconds) {
        Ok(c) => {
            if let Some(old) = app().countdown.replace(Some(c)) {
                old.close();
            }
            h.duck();
        }
        Err(e) => notify(&format!("{}\n{}", t(T::ErrCapture), e.message())),
    }
}

/// Отсчёт закончился, а если `shoot` не стоит, его отменили.
pub fn counted(shoot: bool) {
    let h = home();
    if shoot {
        // Начали из главного окна, туда и вернёмся.
        begin_from(Mode::Snip, h.map(|h| h.hwnd()).unwrap_or_default());
        return;
    }
    if let Some(c) = app().countdown.take() {
        c.close();
    }
    if let Some(h) = h {
        h.present(true);
        h.ask_later();
    }
}

/// Идёт отсчёт перед отложенным снимком.
pub fn counting() -> bool {
    app().countdown.borrow().is_some()
}

fn follower() -> Option<Rc<Panel>> {
    app().follower.borrow().clone()
}

/// Окно с текстом относится к снимку в главном окне. Когда там появляется другой, без перевода,
/// прежний текст только сбивал бы с толку.
pub fn close_follower() {
    if let Some(p) = follower() {
        p.close();
    }
}

/// Окно с текстом могли свернуть или закрыть другими, а теперь перевод только в нём.
pub fn surface_follower() {
    if let Some(p) = follower() {
        p.surface();
    }
}

/// В окне с текстом попробовали снова: то же делаем и со снимком.
pub fn retry_snip(approved: bool) {
    if let Some(h) = home() {
        h.retry(approved);
    }
}

pub fn has_follower() -> bool {
    app().follower.borrow().is_some()
}

pub fn is_follower(p: &Panel) -> bool {
    follower().is_some_and(|f| std::ptr::eq(&*f, p))
}

/// Возвращает на экран окна, спрятанные на время снимка.
fn uncover() {
    if let Some(h) = home() {
        win::cloak(h.hwnd(), false);
    }
    if let Some(p) = follower() {
        win::cloak(p.hwnd(), false);
    }
}

/// Возвращает фокус окну, в котором человек работал до снимка. `false`, если его не было:
/// например, снимок начали щелчком по значку в трее.
fn give_focus_back() -> bool {
    let a = app();
    let w = a.return_to.replace(HWND::default());
    if w.is_invalid() || w == a.hwnd.get() || !unsafe { IsWindow(Some(w)) }.as_bool() {
        return false;
    }
    let mut class = [0u16; 64];
    unsafe { GetClassNameW(w, &mut class) };
    let class = from_wide(&class);
    if [
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "Progman",
        "WorkerW",
    ]
    .contains(&class.as_str())
        || class.contains("NotifyIcon")
        || class.contains("TopLevelWindowForOverflow")
    {
        return false;
    }
    unsafe { SetForegroundWindow(w) }.as_bool()
}

/// Выделение отменили.
pub fn cancelled(back: bool) {
    uncover();
    if let Some(h) = home() {
        h.ask_later();
    }
    if back {
        let ours = home().filter(|h| h.hwnd() == app().return_to.get());
        if !give_focus_back()
            && let Some(h) = ours
        {
            h.present(false);
        }
    }
    quit_if_done();
}

/// Выделение закончено.
pub fn captured(mode: Mode, at: RECT, shot: Shot) {
    // Если главного окна на экране нет, для одного текста хватит и окна с текстом.
    let seen = home().is_some_and(|h| h.on_screen());
    match mode {
        Mode::Translate if !seen && !cfg().snip_and_translate.on_snip() => {
            cancelled(true);
            translate(at, shot);
        }
        Mode::Snip | Mode::Translate => {
            let copied = copy_image(&shot);
            let saved = autosave(&shot);
            let from_home = home().is_some_and(|h| h.hwnd() == app().return_to.get());
            let h = match need_home(Some(&at)) {
                Ok(h) => h,
                Err(e) => {
                    cancelled(true);
                    return notify(&e.message());
                }
            };
            let translated = mode == Mode::Translate;
            if !translated {
                close_follower();
            }
            h.put(at, shot, saved, copied);
            uncover();
            let elsewhere = !from_home && give_focus_back();
            h.present(!elsewhere);
            if translated {
                h.show_translation(true);
            } else {
                h.forget_approval();
            }
        }
        Mode::Pin => {
            // Главное окно сменится окном области.
            let a = app();
            if home().is_some_and(|h| h.step_aside() && h.hwnd() == a.return_to.get()) {
                a.return_to.set(HWND::default());
            }
            cancelled(true);
            pin(at);
        }
    }
}

// ---- Главное окно ----

/// Главное окно; если его нет, создаёт. Новое окно ставит рядом с `beside`, чтобы не закрыть
/// то, что человек снимал.
fn need_home(beside: Option<&RECT>) -> Result<Rc<Home>> {
    let a = app();
    a.leaving.set(false);
    if let Some(h) = home() {
        return Ok(h);
    }
    let pos = cfg().window.or_else(|| {
        beside.map(|r| {
            let p = place_beside(r, rw(r).max(560), rh(r) + 180, 12);
            (p.left, p.top)
        })
    });
    let h = Home::open(pos)?;
    *a.home.borrow_mut() = Some(h.clone());
    Ok(h)
}

/// Показывает то окно, которое сейчас в деле: закреплённой области или главное.
pub fn open_current() {
    let chat = app().chat.borrow().clone();
    match chat {
        Some(p) => p.raise(),
        None => open_home(),
    }
}

pub fn open_home() {
    match need_home(None) {
        Ok(h) => h.present(true),
        Err(e) => notify(&e.message()),
    }
    offer_later();
}

/// Открывает запись экрана в главном окне.
fn open_clip(at: RECT, f: Finished) {
    match need_home(Some(&at)) {
        Ok(h) => {
            close_follower();
            h.put_clip(at, f.clip, f.limit);
            h.present(true);
        }
        Err(e) => report(&e.message()),
    }
}

/// Убирает закреплённую область и возвращается в главное окно.
pub fn unpin() {
    // Окно, которое уступило место, вернётся само, а открытое могло остаться под игрой.
    let returns = home().is_some_and(|h| h.aside());
    let old = app().chat.borrow().clone();
    if let Some(p) = old {
        p.close();
    }
    if !returns || !home().is_some_and(|h| h.on_screen()) {
        open_home();
    }
}

/// Запоминает место окна и инструменты.
fn remember(pos: (i32, i32), drawing: Drawing) {
    let c = cfg();
    if c.window != Some(pos) || c.drawing != drawing {
        update_cfg(|c| {
            c.window = Some(pos);
            c.drawing = drawing;
        });
    }
}

/// Главное окно спрятали в трей.
pub fn home_hidden(pos: (i32, i32), drawing: Drawing) {
    remember(pos, drawing);
    if !cfg().tray_hint_shown {
        update_cfg(|c| c.tray_hint_shown = true);
        notify(t(T::StillRunning));
    }
    offer_later();
}

/// Главное окно закрыли.
pub fn home_closed(pos: (i32, i32), drawing: Drawing) {
    let a = app();
    let gone = a.home.borrow_mut().take();
    drop(gone);
    remember(pos, drawing);
    a.leaving.set(true);
    // Вопрос о новой версии успевает раньше, чем программа завершится.
    offer_later();
    quit_if_done();
}

/// Завершает программу, если главное окно закрыто и других окон не осталось. Перевод или
/// закреплённую область, которые ещё открыты, у человека не отбираем.
/// Проверяем не сразу, а отдельным сообщением: вместо закрытого окна уже могло открыться новое.
fn quit_if_done() {
    post(hwnd().0 as isize, WM_QUIT_CHECK, 0, 0);
}

/// Можно ли завершиться: окна закрыты, файлы записаны, о результатах сказано.
fn done() -> bool {
    let a = app();
    let busy = a.panels.get() > 0
        || a.settings.borrow().is_some()
        || overlay::is_open()
        || a.lingering.get()
        || JOBS.load(SeqCst) > 0;
    a.leaving.get() && cfg().exit_on_close && !busy
}

/// Уведомление об успехе. Оно исчезает вместе с программой, поэтому перед выходом
/// даём время его прочитать.
fn announce(s: &str) {
    let a = app();
    notify(s);
    if a.leaving.get() {
        a.lingering.set(true);
        unsafe {
            SetTimer(Some(a.hwnd.get()), LINGER_TIMER, 6000, None);
        }
    }
}

/// Сообщает об ошибке. Если программа вот-вот завершится, уведомление исчезло бы вместе
/// с ней, поэтому тогда показывает обычное окно.
fn report(s: &str) {
    if app().leaving.get() {
        let (s, title) = (w(s), w("SuperSnipping"));
        // Пока окно с ошибкой открыто, программа не завершается.
        panel_opened();
        unsafe {
            let flags = MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST;
            MessageBoxW(None, pw(&s), pw(&title), flags);
        }
        let a = app();
        a.panels.set(a.panels.get().saturating_sub(1));
        quit_if_done();
    } else {
        notify(s);
    }
}

pub fn panel_opened() {
    let a = app();
    a.panels.set(a.panels.get() + 1);
}

pub fn translate(at: RECT, shot: Shot) {
    if let Err(e) = Panel::translate(&at, shot) {
        report(&e.message());
    }
}

/// Переводит снимок из главного окна в его окне с текстом; если оно закрыто, открывает.
pub fn translate_next(at: RECT, shot: Shot) {
    if let Some(p) = follower() {
        return p.next(&at, shot);
    }
    match Panel::follow(&at, shot) {
        Ok(p) => *app().follower.borrow_mut() = Some(p),
        Err(e) => report(&e.message()),
    }
}

/// Загрузить модель разрешили для снимка, а окно с его текстом ждёт её же.
pub fn approve_text() {
    if let Some(p) = follower() {
        p.approve();
    }
}

pub fn read_text(at: RECT, shot: Shot) {
    if let Err(e) = Panel::text(&at, shot) {
        report(&e.message());
    }
}

pub fn pin(at: RECT) {
    let old = app().chat.borrow_mut().take();
    if let Some(p) = old {
        p.close();
    }
    match Panel::chat(&at) {
        Ok(p) => *app().chat.borrow_mut() = Some(p),
        Err(e) => report(&e.message()),
    }
    win::tell_all(WM_AREA);
}

/// Где сейчас закреплённая область. Окна с текстом не должны попадать в её снимки.
pub fn pinned_area() -> Option<RECT> {
    app().chat.borrow().as_ref().and_then(|p| p.area())
}

pub fn panel_closed(p: &Panel) {
    let a = app();
    let ours = a
        .chat
        .borrow()
        .as_ref()
        .is_some_and(|c| std::ptr::eq(&**c, p));
    if ours {
        let gone = a.chat.borrow_mut().take();
        drop(gone);
        win::tell_all(WM_AREA);
        // Главное окно уступало место окну области и теперь возвращается вместе со снимком.
        if let Some(h) = home()
            && h.aside()
        {
            h.present(true);
        }
    }
    if is_follower(p) {
        let gone = a.follower.borrow_mut().take();
        drop(gone);
        if let Some(h) = home() {
            h.text_closed();
        }
    }
    a.panels.set(a.panels.get().saturating_sub(1));
    quit_if_done();
}

fn hotkey_pressed(n: usize) {
    match n {
        0 => begin(Mode::Snip),
        1 => begin(Mode::Translate),
        2 => {
            let chat = app().chat.borrow().clone();
            match chat {
                Some(p) => {
                    p.raise();
                    p.shoot();
                }
                None => begin(Mode::Pin),
            }
        }
        _ => {}
    }
}

/// Кладёт в буфер обмена файл анимации или видео.
pub fn copy_gif(p: &Path) -> bool {
    if p.extension().is_some_and(|e| e == "gif") {
        clipboard::put_gif(hwnd(), p).is_ok()
    } else {
        clipboard::put_file(hwnd(), p).is_ok()
    }
}

pub fn clear_clipboard() {
    clipboard::clear(hwnd());
}

/// Человек сейчас выделяет новый снимок.
pub fn snipping() -> bool {
    overlay::is_open()
}

/// Отметка о содержимом буфера обмена, если его положила туда программа.
pub fn clip_stamp() -> Option<u32> {
    clipboard::stamp(hwnd())
}

pub fn copy_image(s: &Shot) -> bool {
    clipboard::put_image(hwnd(), s).is_ok()
}

// ---- Файлы ----

/// Имя нового файла в папке сохранения. К диску здесь не обращаемся.
pub fn new_file(prefix: &str, ext: &'static str) -> NewFile {
    NewFile {
        dir: cfg().save_dir.clone(),
        base: format!("{prefix} {}", file_stamp()),
        ext,
    }
}

/// Куда лёг автосохранённый файл. Становится известно, когда его запишет фоновый поток.
pub type Saved = Arc<OnceLock<PathBuf>>;

pub enum Target {
    New(NewFile, Saved),
    Exact(PathBuf),
    /// Поверх файла, записанного раньше.
    Again(Saved),
}

pub fn autosave(s: &Shot) -> Option<Saved> {
    let c = cfg();
    if !c.autosave {
        return None;
    }
    // WebP не умеет картинки длиннее 16383 точек.
    let format = match c.format {
        Format::Webp if s.w.max(s.h) > 16383 => Format::Png,
        f => f,
    };
    let saved = Saved::default();
    let file = new_file(t(T::FileSnip), format.ext());
    save_in_background(s.clone(), Target::New(file, saved.clone()));
    Some(saved)
}

fn write_shot(shot: &Shot, to: Target, quality: u8) -> std::result::Result<(), String> {
    match to {
        Target::Exact(p) => shot.save(&p, quality),
        Target::Again(saved) => saved.get().map_or(Ok(()), |p| shot.save(p, quality)),
        Target::New(file, saved) => {
            let p = file.create().map_err(|e| e.to_string())?;
            shot.save(&p, quality).inspect_err(|_| {
                let _ = std::fs::remove_file(&p);
            })?;
            let _ = saved.set(p);
            Ok(())
        }
    }
}

type SaveTask = (Shot, Target, u8, Reporter, Job);

/// Сохраняет по очереди в одном потоке, чтобы правки не обогнали исходный снимок.
pub fn save_in_background(s: Shot, to: Target) {
    thread_local! {
        static SAVER: Sender<SaveTask> = {
            let (tx, rx) = channel::<SaveTask>();
            std::thread::spawn(move || {
                for (shot, to, quality, reporter, _job) in rx {
                    let name = match &to {
                        Target::Exact(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()),
                        _ => None,
                    };
                    match (write_shot(&shot, to, quality), name) {
                        (Err(e), _) => reporter.send(Note::SaveFailed(e)),
                        (Ok(()), Some(n)) => reporter.send(Note::Saved(n)),
                        _ => {}
                    }
                }
            });
            tx
        };
    }
    let task = (s, to, cfg().jpeg_quality, reporter(), Job::start());
    SAVER.with(|tx| {
        let _ = tx.send(task);
    });
}

/// Спрашивает, куда сохранить снимок.
pub fn ask_save_path(owner: HWND) -> Option<PathBuf> {
    let format = cfg().format;
    let name = new_file(t(T::FileSnip), format.ext());
    let start = format!("{}.{}", name.base, name.ext);
    let chosen = Format::ALL.iter().position(|f| *f == format);
    let exts = Format::ALL.map(Format::ext);
    ask_path(owner, &start, &exts, chosen.unwrap_or(0))
}

/// Диалог сохранения. `chosen` это номер расширения, которое предлагается сначала.
fn ask_path(owner: HWND, start: &str, exts: &[&str], chosen: usize) -> Option<PathBuf> {
    let mut file = vec![0u16; 2048];
    let start: Vec<u16> = start.encode_utf16().take(1000).collect();
    file[..start.len()].copy_from_slice(&start);
    let dir: Vec<u16> = cfg()
        .save_dir
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let filter: String = exts
        .iter()
        .map(|e| format!("{} (*.{e})\0*.{e}\0", e.to_uppercase()))
        .collect();
    let (filter, ext) = (w(&filter), w(exts[chosen]));
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: chosen as u32 + 1,
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrInitialDir: PCWSTR(dir.as_ptr()),
        lpstrDefExt: PCWSTR(ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut o) }.as_bool() {
        return None;
    }
    let p = PathBuf::from(from_wide(&file));
    let long = exts.contains(&"jpg").then_some("jpeg");
    let known = p.extension().is_some_and(|e| {
        let mut all = exts.iter().copied().chain(long);
        all.any(|x| e.eq_ignore_ascii_case(x))
    });
    // Для незнакомого расширения дописываем то, что выбрано в списке форматов.
    Some(if known {
        p
    } else {
        let i = (o.nFilterIndex.max(1) as usize - 1).min(exts.len() - 1);
        let e = exts[i];
        let mut s = p.into_os_string();
        s.push(format!(".{e}"));
        PathBuf::from(s)
    })
}

/// Открывает параметры Windows, где добавляют языки вместе с распознаванием текста.
pub fn add_language() {
    unsafe {
        ShellExecuteW(
            None,
            wide!("open"),
            wide!("ms-settings:regionlanguage"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn show_in_folder(p: &Path) {
    let arg = w(&format!("/select,\"{}\"", p.display()));
    unsafe {
        ShellExecuteW(
            None,
            wide!("open"),
            wide!("explorer.exe"),
            pw(&arg),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Делает из снимка и пометок анимацию в фоновом потоке; о готовности скажет `Note::Animated`.
/// В папку снимков файл попадает, только если включено автосохранение; тогда новые варианты
/// того же рисунка пишутся поверх файла из `slot`.
pub fn animate(
    shot: Shot,
    marks: Vec<Mark>,
    style: Style,
    version: u32,
    slot: Saved,
    cancel: Arc<AtomicBool>,
) {
    let kept = cfg().autosave;
    let mut name = new_file(t(T::FileAnimation), "gif");
    let slot = if kept {
        slot
    } else {
        // Временный файл каждый раз новый: прежний ещё может быть в буфере обмена.
        name.dir = temp_dir();
        Saved::default()
    };
    let limit = cfg().gif_size();
    let (reporter, job) = (reporter(), Job::start());
    std::thread::spawn(move || {
        let r = crate::animate::write(&shot, &marks, style, name, limit, &slot, &cancel);
        if let Some(r) = r.transpose() {
            let r = r.map(|(path, shrunk)| Gif { path, kept, shrunk });
            reporter.send(Note::Animated(version, r));
        }
        drop(job);
    });
}

/// Собирает запись с рисунком в фоновом потоке; о готовности скажет `Note::Animated`.
pub fn export(clip: Arc<Clip>, scene: Scene, version: u32, slot: Saved, cancel: Arc<AtomicBool>) {
    let kept = cfg().autosave;
    let mut name = new_file(t(T::FileRecording), clip.kind.ext());
    let slot = if kept {
        slot
    } else {
        name.dir = temp_dir();
        Saved::default()
    };
    let limit = cfg().gif_size();
    let (reporter, job) = (reporter(), Job::start());
    std::thread::spawn(move || {
        // Собираем рядом, а на место кладём готовое: прежний файл ещё могут вставлять.
        let part = NewFile {
            dir: temp_dir(),
            base: "export".into(),
            ext: "tmp",
        };
        let last = Cell::new(0);
        let progress = |p: u32| {
            if p >= last.get() + 5 || p < last.get() {
                last.set(p);
                reporter.send(Note::Progress(version, p));
            }
        };
        let r = part.create().map_err(|e| e.to_string()).and_then(|tmp| {
            let made = clip::export(&clip, &scene, limit, &tmp, &cancel, &progress);
            let r = match made {
                Err(e) => Err(e),
                Ok(Made::Cancelled) => Ok(None),
                Ok(Made::Done(shrunk)) => crate::animate::place(name, &slot, &cancel, |to| {
                    std::fs::copy(&tmp, to)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
                .map(|p| p.map(|path| Gif { path, kept, shrunk })),
            };
            let _ = std::fs::remove_file(&tmp);
            r
        });
        drop(clip);
        if let Some(r) = r.transpose() {
            reporter.send(Note::Animated(version, r));
        }
        drop(job);
    });
}

/// Ищет путь элемента в фоновом потоке; ответ придёт в `Note::Followed`.
pub fn follow(
    clip: Arc<Clip>,
    mark: Mark,
    end: usize,
    alone: bool,
    now: Duration,
    cancel: Arc<AtomicBool>,
) {
    let (reporter, job) = (reporter(), Job::start());
    std::thread::spawn(move || {
        let track = crate::track::follow(&clip, &mark, end, now, &cancel);
        drop(clip);
        reporter.send(Note::Followed(Followed {
            id: mark.id,
            end,
            alone,
            now,
            track: track.map(|t| t.map(Arc::new)),
            cancel,
        }));
        drop(job);
    });
}

/// Заменяет текст на снимке переводом в фоновом потоке; ответ придёт в `Note::Placed`.
pub fn translate_in_place(
    shot: Shot,
    job: u32,
    approved: bool,
    cancel: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
) {
    let order = Order {
        cfg: (*cfg()).clone(),
        task: Task::Snip(Arc::new(shot)),
        tag: None,
        approved,
        gone,
    };
    let reporter = reporter();
    std::thread::spawn(move || {
        let mut status = |s| reporter.send(Note::Placing(job, s));
        if let Some(r) = translate::in_place(&order, &cancel, &mut status) {
            reporter.send(Note::Placed(job, r));
        }
    });
}

/// Спрашивает, загрузить ли модель перевода. `None`, если окно закрыли без ответа.
pub fn ask_download(owner: HWND, what: &str) -> Option<bool> {
    let (s, title) = (
        w(&format!("{what}\n\n{}?", t(T::Download))),
        w("SuperSnipping"),
    );
    let flags = MB_YESNO | MB_ICONQUESTION;
    match unsafe { MessageBoxW(Some(owner), pw(&s), pw(&title), flags) } {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

/// Здесь лежат анимации, которые нужны только буферу обмена.
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("SuperSnipping")
}

/// Убирает вчерашние анимации. Свежие не трогаем: файл ещё может ждать вставки, даже если
/// программу с тех пор закрывали.
fn clean_temp() {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    std::thread::spawn(|| {
        for f in std::fs::read_dir(temp_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = f.path();
            let gif = path
                .extension()
                .is_some_and(|e| e == "gif" || e == "mp4" || e == "tmp");
            let age = f.metadata().and_then(|m| m.modified()).ok();
            if gif && age.and_then(|t| t.elapsed().ok()).is_some_and(|a| a > DAY) {
                let _ = std::fs::remove_file(path);
            }
        }
    });
}

/// Спрашивает, куда положить готовую анимацию, и копирует её туда.
pub fn save_gif_as(owner: HWND, from: PathBuf) {
    let start = from.file_name().unwrap_or_default().to_string_lossy();
    let ext = if from.extension().is_some_and(|e| e == "mp4") {
        "mp4"
    } else {
        "gif"
    };
    let Some(to) = ask_path(owner, &start, &[ext], 0) else {
        return;
    };
    let (reporter, job) = (reporter(), Job::start());
    std::thread::spawn(move || {
        reporter.send(match std::fs::copy(&from, &to) {
            Ok(_) => {
                let name = to.file_name().unwrap_or_default();
                Note::Saved(name.to_string_lossy().into_owned())
            }
            Err(e) => Note::SaveFailed(e.to_string()),
        });
        drop(job);
    });
}

// ---- Параметры и автозапуск ----

/// Показывает окно «О программе». Пока оно открыто, программа не завершается.
pub fn about(owner: HWND) {
    while_open(|| crate::about::show(owner));
}

/// Показывает окно, которое ждёт ответа. До тех пор программа не завершается.
fn while_open<R>(show: impl FnOnce() -> R) -> R {
    let a = app();
    panel_opened();
    let r = show();
    a.panels.set(a.panels.get().saturating_sub(1));
    quit_if_done();
    r
}

// ---- Новая версия ----

/// Узнаёт в фоне, не вышла ли новая версия, но не чаще раза в день.
pub fn look_for_update() {
    let c = cfg();
    if !c.check_updates || !update::is_due(c.updates_checked, update::now()) {
        return;
    }
    let reporter = reporter();
    std::thread::spawn(move || {
        if let Some(r) = update::latest() {
            reporter.send(Note::Latest(r));
        }
    });
}

fn update_checked(skip: Option<Version>) {
    update_cfg(|c| {
        c.updates_checked = update::now();
        if let Some(v) = skip {
            c.skipped_version = v.to_string();
        }
    });
}

fn offer_later() {
    if app().newer.borrow().is_some() {
        post(hwnd().0 as isize, WM_OFFER, 0, 0);
    }
}

/// Предлагает новую версию, но не посреди дела: в окне ещё нет снимка, или его уже закрыли.
fn offer_update() {
    let a = app();
    if !cfg().check_updates {
        a.newer.take();
        return;
    }
    let h = home();
    let free = match &h {
        Some(h) => !h.on_screen() || h.is_empty(),
        None => a.leaving.get(),
    };
    if !free || a.newer.borrow().is_none() {
        return;
    }
    // Меню или нажатая кнопка мыши тоже держат мышь.
    let mouse = !unsafe { GetCapture() }.is_invalid();
    if mouse
        || overlay::is_open()
        || counting()
        || a.chat.borrow().is_some()
        || a.settings.borrow().is_some()
    {
        unsafe {
            SetTimer(Some(a.hwnd.get()), OFFER_TIMER, 2000, None);
        }
        return;
    }
    let Some(r) = a.newer.take() else { return };
    let text = format!(
        "{}\n\n<a href=\"{}\">{}</a>",
        t(T::UpdateNote),
        update::NEWS,
        t(T::UpdateNews)
    );
    let owner = h.filter(|h| h.on_screen()).map(|h| h.hwnd());
    let answer = while_open(|| {
        dialog::show(
            owner,
            &Dialog {
                title: "SuperSnipping",
                main: &tf(T::UpdateAsk, &r.version.to_string()),
                text: &text,
                tick: Some(t(T::UpdateSkip)),
                buttons: TDCBF_YES_BUTTON | TDCBF_NO_BUTTON,
            },
        )
    });
    update_checked((!answer.yes && answer.ticked).then_some(r.version));
    if !answer.yes {
        return;
    }
    if !update::is_allowed() {
        // В эту папку писать нельзя: пусть новую версию загрузят сами.
        let page = w(update::NEWS);
        return dialog::open_page(None, pw(&page));
    }
    let (reporter, job) = (reporter(), Job::start());
    std::thread::spawn(move || {
        let v = r.version;
        reporter.send(Note::Updating(v, 0));
        let done = update::install(&r, &mut |p| reporter.send(Note::Updating(v, p)));
        reporter.send(Note::Updated(v, done));
        drop(job);
    });
}

/// Новая версия уже на месте. Перезапускаемся, только если это никому не помешает.
fn updated(v: Version) {
    let a = app();
    if a.leaving.get() {
        // Окно закрыли, пока версия загружалась: открывать его снова незачем.
        return announce(&tf(T::UpdateReady, &v.to_string()));
    }
    let h = home();
    // Снимок с рисунком может ждать и в свёрнутом окне, и в трее.
    let busy = overlay::is_open()
        || counting()
        || a.panels.get() > 0
        || a.settings.borrow().is_some()
        || h.as_ref().is_some_and(|h| !h.is_empty());
    let h = h.filter(|h| h.on_screen());
    if !busy {
        a.again.set(Some(h.is_none()));
        win::destroy(a.hwnd.get());
        return;
    }
    let s = tf(T::UpdateReady, &v.to_string());
    match h {
        Some(h) => h.set_status(&s, false),
        None => notify(&s),
    }
}

/// Нужно ли запустить программу снова и сразу ли в трей.
pub fn again() -> Option<bool> {
    app().again.get()
}

pub fn open_settings() {
    let a = app();
    let open = a.settings.borrow().as_ref().map(|s| s.hwnd());
    if let Some(h) = open {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    match Settings::open() {
        Ok(s) => *a.settings.borrow_mut() = Some(s),
        Err(e) => notify(&e.message()),
    }
}

pub fn settings_closed() {
    let gone = app().settings.borrow_mut().take();
    drop(gone);
    quit_if_done();
}

pub fn settings_hwnd() -> Option<HWND> {
    APP.with(|a| {
        a.get()
            .and_then(|a| a.settings.borrow().as_ref().map(|s| s.hwnd()))
    })
}

/// Закрывает снимок и закреплённую область: правки сохранятся, запись остановится.
fn close_windows() {
    if let Some(h) = home() {
        h.close();
    }
    let chat = app().chat.borrow_mut().take();
    if let Some(p) = chat {
        p.close();
    }
}

fn run_command() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    format!("\"{}\" --tray", exe.display())
}

/// Включён ли автозапуск именно этой копии программы.
pub fn autostart() -> bool {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            Some(b.as_mut_ptr() as *mut _),
            Some(&mut n),
        )
    };
    r.is_ok() && from_wide(&b).eq_ignore_ascii_case(&run_command())
}

pub fn set_autostart(on: bool) -> Result<()> {
    unsafe {
        if on {
            let v = w(&run_command());
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ.0,
                Some(v.as_ptr() as *const _),
                (v.len() * 2) as u32,
            )
            .ok()
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) {
                ERROR_FILE_NOT_FOUND => Ok(()),
                r => r.ok(),
            }
        }
    }
}

impl Handler for App {
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TRAY => match (lp.0 & 0xffff) as u32 {
                NIN_SELECT => start_soon(Mode::Snip),
                WM_CONTEXTMENU => {
                    let (x, y) = lparam_xy(LPARAM(wp.0 as isize));
                    tray_menu(x, y);
                }
                _ => {}
            },
            WM_TIMER if wp.0 == START_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), START_TIMER);
                }
                begin(self.pending.get());
            }
            WM_TIMER if wp.0 == LINGER_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), LINGER_TIMER);
                }
                self.lingering.set(false);
                quit_if_done();
            }
            WM_TIMER if wp.0 == OFFER_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), OFFER_TIMER);
                }
                offer_update();
            }
            WM_OFFER => offer_update(),
            WM_TIMER if wp.0 == TRAY_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TRAY_TIMER);
                }
                tray(NIM_ADD, None);
            }
            WM_HOTKEY | WM_HOOKED => hotkey_pressed(wp.0),
            WM_SECOND_LAUNCH => open_current(),
            WM_QUIT_CHECK => {
                if done() {
                    win::destroy(hwnd);
                }
            }
            WM_FRAME_MOVED => win::tell_all(WM_AREA),
            WM_EVENTS => {
                while let Ok(n) = self.notes.try_recv() {
                    // Если панель, начавшая запись, ещё открыта, результат покажет она сама.
                    let chat = self.chat.borrow().clone();
                    match n {
                        Note::SaveFailed(e) => report(&format!("{}\n{e}", t(T::ErrSave))),
                        Note::Saved(name) => {
                            if let Some(h) = home() {
                                h.saved(&name);
                            }
                            if !counting() && !home().is_some_and(|h| h.on_screen()) {
                                announce(&tf(T::Saved, &name));
                            }
                        }
                        Note::Animated(version, r) => {
                            let h = home();
                            // В спрятанном окне состояние никто не увидит. На время отсчёта оно
                            // спрятано ненадолго, а уведомление попало бы на снимок.
                            let seen = counting() || h.as_ref().is_some_and(|h| h.on_screen());
                            // Пока файл писался, могли сделать новый снимок или дорисовать
                            // этот. Тогда буфер обмена уже занят ими, и трогать его нельзя.
                            let old = h.as_ref().is_some_and(|h| h.version() != version);
                            match (r, h) {
                                (Ok(g), h) => {
                                    let name = g.path.file_name().unwrap_or_default();
                                    let name = name.to_string_lossy();
                                    if old {
                                        if g.kept {
                                            announce(&tf(T::Saved, &name));
                                        } else {
                                            let _ = std::fs::remove_file(&g.path);
                                        }
                                        continue;
                                    }
                                    let s = match h {
                                        Some(h) => {
                                            h.animated(Ok(g.clone()));
                                            h.status()
                                        }
                                        None if !copy_gif(&g.path) => t(T::ErrClipboard).into(),
                                        None if g.kept => tf(T::RecordingSaved, &name),
                                        None if g.path.extension().is_some_and(|e| e == "mp4") => {
                                            t(T::ClipCopied).into()
                                        }
                                        None => t(T::GifCopied).into(),
                                    };
                                    if !seen {
                                        announce(&s);
                                    }
                                }
                                (Err(e), h) => {
                                    if let Some(h) = h.filter(|_| !old) {
                                        h.animated(Err(e.clone()));
                                    }
                                    if !seen || old {
                                        report(&format!("{}\n{e}", t(T::ErrSave)));
                                    }
                                }
                            }
                        }
                        Note::Recorded(owner, at, r) => {
                            let panel = chat.filter(|p| p.hwnd().0 as isize == owner);
                            if let Some(p) = &panel {
                                p.recorded(&r);
                            }
                            match r {
                                Ok(f) => {
                                    open_clip(at, f);
                                    // Рамка и панель лежали бы поверх окна с записью. Ту же
                                    // область вернёт кнопка с булавкой. Перевод не бросаем.
                                    if let Some(p) = panel.filter(|p| !p.has_text()) {
                                        p.close();
                                    }
                                }
                                Err(e) if panel.is_none() => {
                                    report(&format!("{}\n{e}", t(T::ErrRecord)));
                                }
                                Err(_) => {}
                            }
                        }
                        Note::Progress(version, percent) => {
                            if let Some(h) = home() {
                                h.progress(version, percent);
                            }
                        }
                        Note::Placing(job, s) => {
                            if let Some(h) = home() {
                                h.placing(job, &s);
                            }
                        }
                        Note::Placed(job, r) => {
                            if let Some(h) = home() {
                                h.placed(job, r);
                            }
                        }
                        Note::Latest(r) => {
                            let skipped = cfg().skipped_version == r.version.to_string();
                            if r.version > Version::own() && !skipped {
                                *self.newer.borrow_mut() = Some(r);
                                offer_later();
                            } else {
                                update_checked(None);
                            }
                        }
                        Note::Updating(v, percent) => {
                            if let Some(h) = home() {
                                let s = tf(T::UpdateLoading, &v.to_string());
                                h.set_status(&format!("{s}  ·  {percent} %"), false);
                            }
                        }
                        Note::Updated(v, Ok(())) => updated(v),
                        Note::Updated(_, Err(e)) => {
                            // При следующем запуске предложим снова.
                            update_cfg(|c| c.updates_checked = 0);
                            let s = format!("{}\n{e}", t(T::ErrUpdate));
                            match home().filter(|h| h.on_screen()) {
                                Some(h) => h.set_status(&s, true),
                                None => report(&s),
                            }
                        }
                        Note::Followed(f) => {
                            if let Some(h) = home() {
                                h.followed(f);
                            }
                        }
                    }
                }
            }
            WM_ENDSESSION if wp.0 != 0 => {
                self.newer.take();
                close_windows();
                wait_for_jobs();
            }
            WM_DESTROY => {
                self.newer.take();
                close_windows();
                hotkey::apply(hwnd, [None; 3]);
                tray(NIM_DELETE, None);
                unsafe { PostQuitMessage(0) };
            }
            m if m == self.taskbar_created && m != 0 => tray(NIM_ADD, None),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
