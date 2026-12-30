//! Настройки: файл `config.json` рядом с программой. Ключи API в нём не хранятся.

use crate::animate::Style;
use crate::edit::Tool;
use crate::i18n::T;
use crate::record::Kind;
use crate::shot::Format;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_RoamingAppData, SHGetKnownFolderPath};
use windows::core::GUID;

/// Чем переводить.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    /// Модели на этом компьютере, без интернета.
    Local,
    MyMemory,
    Claude,
    OpenRouter,
    LmStudio,
    OpenAi,
}

impl Service {
    pub const ALL: [Service; 6] = [
        Service::Local,
        Service::MyMemory,
        Service::Claude,
        Service::OpenRouter,
        Service::LmStudio,
        Service::OpenAi,
    ];

    /// Отвечает ли языковая модель: у неё есть адрес, промпт и обычно ключ.
    pub fn is_ai(self) -> bool {
        !matches!(self, Service::Local | Service::MyMemory)
    }

    /// Адрес, который подставляется сам.
    fn home(self) -> &'static str {
        match self {
            Service::Local | Service::MyMemory => "",
            Service::Claude => "https://api.anthropic.com",
            Service::OpenRouter => "https://openrouter.ai/api/v1",
            Service::LmStudio => "http://localhost:1234/v1",
            Service::OpenAi => "https://api.openai.com/v1",
        }
    }

    /// У OpenRouter адрес всегда один и тот же.
    pub fn fixed_url(self) -> bool {
        self == Service::OpenRouter
    }
}

/// Кто читает текст на снимке.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reader {
    /// Модель получает картинку.
    #[default]
    Model,
    /// Модель получает текст, который распознала Windows.
    Windows,
}

/// Где показывать перевод, когда нажимают «Снимок с переводом».
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Way {
    /// Поверх снимка, в главном окне.
    Snip,
    /// Текстом в отдельном окне.
    Window,
    /// Сначала показываем оба: так видно, что вообще есть, а лишнее потом отключат.
    #[default]
    Both,
}

impl Way {
    pub const ALL: [(Way, T); 3] = [
        (Way::Snip, T::WaySnip),
        (Way::Window, T::WayWindow),
        (Way::Both, T::WayBoth),
    ];

    pub fn on_snip(self) -> bool {
        self != Way::Window
    }

    pub fn in_window(self) -> bool {
        self != Way::Snip
    }
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Endpoint {
    pub url: String,
    pub model: String,
    pub reader: Reader,
    /// Модели, которыми уже пользовались: последняя первой.
    pub recent: Vec<String>,
}

impl Endpoint {
    fn at(service: Service) -> Endpoint {
        Endpoint {
            url: service.home().into(),
            ..Default::default()
        }
    }

    /// Запоминает нынешнюю модель в списке использованных.
    pub fn remember(&mut self) {
        const MOST: usize = 12;
        let now = self.model.trim().to_string();
        if !now.is_empty() {
            self.recent.retain(|m| *m != now);
            self.recent.insert(0, now);
            self.recent.truncate(MOST);
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Prompt {
    pub name: String,
    pub text: String,
}

/// Чем и каким цветом рисовали в прошлый раз. Три набора цветов: обычный, неоновый, маркер.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Drawing {
    pub tool: Tool,
    pub neon: bool,
    /// Номер цвета в наборе; за последним готовым идёт свой.
    pub chosen: [usize; 3],
    /// Свои цвета, 0xRRGGBB.
    pub own: [Option<u32>; 3],
    /// Анимация, которая применяется к каждому рисунку.
    pub animation: Option<Style>,
    /// Новые пометки на записи сразу прилипают к элементам.
    pub stick: bool,
}

impl Default for Drawing {
    fn default() -> Self {
        Drawing {
            tool: Tool::Arrow,
            neon: false,
            chosen: [0; 3],
            own: [None; 3],
            animation: None,
            stick: false,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Каким по счёту видом файла настроек он записан. В первой версии поля не было.
    #[serde(default)]
    pub layout: u32,
    /// `auto` значит «как в Windows»; иначе код языка, например `de`.
    pub language: String,
    /// Где главное окно закрыли в прошлый раз.
    pub window: Option<(i32, i32)>,
    /// Где человек оставил окно перевода: левый верхний угол, ширина и высота.
    pub translation_window: Option<(i32, i32, i32, i32)>,
    /// Открывать окно перевода на этом месте, а не рядом со снимком.
    pub remember_place: bool,
    /// Во что записывать экран.
    pub record: Kind,
    /// Пределы GIF: длина записи и размер файла. Ноль снимает предел.
    pub gif_seconds: u32,
    pub gif_megabytes: u32,
    pub drawing: Drawing,
    /// Закрытие главного окна завершает программу, а не прячет её в трей.
    pub exit_on_close: bool,
    /// Узнавать при запуске, не вышла ли новая версия.
    pub check_updates: bool,
    /// Когда узнавали в прошлый раз, в секундах с 1970 года.
    pub updates_checked: u64,
    /// О какой версии просили не напоминать.
    pub skipped_version: String,
    /// Подсказку про трей уже показывали.
    pub tray_hint_shown: bool,
    pub hotkeys_enabled: bool,
    pub hotkey_snip: String,
    pub hotkey_translate: String,
    pub hotkey_area: String,
    pub autosave: bool,
    pub save_dir: PathBuf,
    pub format: Format,
    /// Чем меньше, тем сильнее сжатие и меньше файл.
    pub jpeg_quality: u8,
    pub service: Service,
    pub snip_and_translate: Way,
    /// Закреплённая область переводится сама, а перевод показывается в её окне, а не поверх чата.
    pub live: bool,
    pub live_in_window: bool,
    /// Главное окно не прячется за другими.
    pub on_top: bool,
    /// Язык перевода для сервисов без промпта; `auto` значит «как у приложения».
    pub target: String,
    /// Загружать модели перевода, не спрашивая.
    pub auto_download: bool,
    pub claude: Endpoint,
    pub openrouter: Endpoint,
    pub lmstudio: Endpoint,
    pub openai: Endpoint,
    #[serde(default)]
    pub prompts: Vec<Prompt>,
    pub prompt: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            layout: LAYOUT,
            language: "auto".into(),
            record: Kind::Gif,
            // Telegram проигрывает анимации до 10 МБ прямо из памяти; длину он не ограничивает.
            gif_seconds: 60,
            gif_megabytes: 10,
            window: None,
            translation_window: None,
            remember_place: false,
            drawing: Drawing::default(),
            exit_on_close: true,
            check_updates: true,
            updates_checked: 0,
            skipped_version: String::new(),
            tray_hint_shown: false,
            hotkeys_enabled: false,
            hotkey_snip: "Win+Shift+A".into(),
            hotkey_translate: "Win+Shift+Z".into(),
            hotkey_area: "Win+Shift+X".into(),
            autosave: false,
            save_dir: default_save_dir(),
            format: Format::Webp,
            jpeg_quality: 92,
            service: Service::Local,
            snip_and_translate: Way::Both,
            live: false,
            live_in_window: true,
            on_top: false,
            target: "auto".into(),
            auto_download: true,
            claude: Endpoint {
                model: "claude-opus-5-6".into(),
                ..Endpoint::at(Service::Claude)
            },
            openrouter: Endpoint::at(Service::OpenRouter),
            lmstudio: Endpoint::at(Service::LmStudio),
            openai: Endpoint::at(Service::OpenAi),
            prompts: default_prompts("auto"),
            prompt: 0,
        }
    }
}

/// Качество JPEG в процентах. Ниже этого текст на снимке уже не прочитать.
pub const JPEG_QUALITY: std::ops::RangeInclusive<u8> = 30..=100;

/// Нынешний вид файла настроек.
pub const LAYOUT: u32 = 2;

/// Начальные промпты на языке приложения: просят переводить на этот же язык.
fn default_prompts(language: &str) -> Vec<Prompt> {
    let texts = crate::i18n::texts(language);
    let p = |name, text| Prompt {
        name: texts.get(name).into(),
        text: texts.get(text).into(),
    };
    let mut v = vec![
        p(T::PromptNotesName, T::PromptNotesText),
        p(T::PromptPlainName, T::PromptPlainText),
    ];
    // На украинском в списке есть и перевод на русский.
    if texts.code == "uk" {
        v.push(p(T::PromptExtraName, T::PromptExtraText));
    }
    v
}

/// Начальный список прошлых версий для украинской Windows: там первым шёл перевод на русский.
/// Если его не меняли, он заменяется новым.
fn is_old_default(prompts: &[Prompt]) -> bool {
    let old = [
        (
            "Російською з поясненнями",
            "Переведи на русский с небольшими пояснениями.",
        ),
        (
            "Російською, лише переклад",
            "Переведи на русский. Выведи только перевод.",
        ),
        (
            "Українською з поясненнями",
            "Переклади українською з невеликими поясненнями.",
        ),
    ];
    prompts
        .iter()
        .map(|p| (p.name.as_str(), p.text.as_str()))
        .eq(old)
}

pub enum Loaded {
    First(Config),
    Ok(Config),
    Broken(Config),
    /// Файл есть, но прочитать его не дали: перезаписывать его без копии нельзя.
    Unreadable(Config),
}

impl Config {
    /// Настройки сервиса AI; у остальных их нет.
    pub fn endpoint(&self, s: Service) -> Option<&Endpoint> {
        match s {
            Service::Local | Service::MyMemory => None,
            Service::Claude => Some(&self.claude),
            Service::OpenRouter => Some(&self.openrouter),
            Service::LmStudio => Some(&self.lmstudio),
            Service::OpenAi => Some(&self.openai),
        }
    }

    pub fn endpoint_mut(&mut self, s: Service) -> Option<&mut Endpoint> {
        match s {
            Service::Local | Service::MyMemory => None,
            Service::Claude => Some(&mut self.claude),
            Service::OpenRouter => Some(&mut self.openrouter),
            Service::LmStudio => Some(&mut self.lmstudio),
            Service::OpenAi => Some(&mut self.openai),
        }
    }

    /// Кто читает снимок при нынешнем сервисе. Без AI это всегда Windows.
    pub fn reader(&self) -> Reader {
        self.endpoint(self.service)
            .map_or(Reader::Windows, |e| e.reader)
    }

    /// Код языка, на который переводят сервисы без промпта.
    pub fn target(&self) -> &'static str {
        // Незнакомый код, вписанный в файл руками, значит то же, что и `auto`.
        let own = crate::i18n::NAMES.iter().find(|n| n.0 == self.target);
        own.map_or_else(|| crate::i18n::texts(&self.language).code, |n| n.0)
    }

    /// Предел размера GIF в байтах.
    pub fn gif_size(&self) -> Option<usize> {
        (self.gif_megabytes > 0).then_some(self.gif_megabytes as usize * 1024 * 1024)
    }

    pub fn gif_length(&self) -> Option<Duration> {
        (self.gif_seconds > 0).then_some(Duration::from_secs(self.gif_seconds as u64))
    }

    pub fn prompt(&self) -> &Prompt {
        &self.prompts[self.prompt]
    }

    /// Приводит в порядок файл, который могли править руками.
    fn repair(mut self) -> Config {
        if is_old_default(&self.prompts) {
            self.prompts.clear();
            self.prompt = 0;
        }
        // Список без изменений в файл не пишется, а значит, должен быть на языке из настроек.
        if self.prompts.is_empty() {
            self.prompts = default_prompts(&self.language);
        }
        self.prompt = self.prompt.min(self.prompts.len() - 1);
        self.jpeg_quality = self
            .jpeg_quality
            .clamp(*JPEG_QUALITY.start(), *JPEG_QUALITY.end());
        // Адрес по умолчанию у каждого сервиса свой, иначе ключ ушёл бы не туда.
        for s in Service::ALL {
            if let Some(e) = self.endpoint_mut(s)
                && (e.url.trim().is_empty() || s.fixed_url())
            {
                e.url = s.home().into();
            }
        }

        if self.save_dir.as_os_str().is_empty() {
            self.save_dir = default_save_dir();
        }
        self
    }

    pub fn load(path: &Path) -> Loaded {
        // Файл может ненадолго держать антивирус или программа синхронизации.
        let mut tries = 0;
        let read = loop {
            match std::fs::read_to_string(path) {
                Err(e) if tries < 10 && is_busy(&e) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                r => break r,
            }
        };
        let text = match read {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Loaded::First(Config::default());
            }
            // Файл сохранили в другой кодировке: дальше он попадёт в «повреждённые».
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => String::new(),
            Err(_) => return Loaded::Unreadable(Config::default()),
        };
        // Блокнот может добавить в начало файла метку BOM.
        match serde_json::from_str::<Config>(text.trim_start_matches('\u{feff}')) {
            Ok(c) => Loaded::Ok(c.repair()),
            Err(_) => {
                let _ = std::fs::rename(path, path.with_file_name("config.broken.json"));
                Loaded::Broken(Config::default())
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        // Нетронутый начальный список не записываем: он должен меняться вместе с языком Windows.
        if !self.prompts.is_empty() && self.prompts == default_prompts(&self.language) {
            let mut c = self.clone();
            c.prompts.clear();
            return c.save(path);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Пишем во временный файл, чтобы сбой не оставил половину настроек.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }
}

fn is_busy(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{InvalidData, NotFound};
    !matches!(e.kind(), NotFound | InvalidData)
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, Default::default(), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn default_save_dir() -> PathBuf {
    known_folder(&FOLDERID_Pictures)
        .unwrap_or_else(|| PathBuf::from("C:\\"))
        .join("SuperSnipping")
}

/// Папка с настройками: рядом с программой, а если туда нельзя писать, то в AppData.
pub fn data_dir() -> PathBuf {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    if let Some(dir) = beside {
        let probe = dir.join("SuperSnipping.write-test");
        if dir.join("config.json").exists() || std::fs::write(&probe, b"").is_ok() {
            let _ = std::fs::remove_file(&probe);
            return dir;
        }
    }
    known_folder(&FOLDERID_RoamingAppData)
        .unwrap_or_default()
        .join("SuperSnipping")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("supersnipping-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("config.json")
    }

    #[test]
    fn older_settings_get_the_new_defaults() {
        let p = temp("older");
        std::fs::write(&p, r#"{"language": "ru", "autosave": true}"#).unwrap();
        assert!(matches!(Config::load(&p), Loaded::Ok(c) if c.exit_on_close && c.autosave));
        // Живой перевод показывается в окне, пока не выбрали другое.
        assert!(matches!(Config::load(&p), Loaded::Ok(c) if c.live_in_window));
        std::fs::write(&p, r#"{"live_in_window": false}"#).unwrap();
        assert!(matches!(Config::load(&p), Loaded::Ok(c) if !c.live_in_window));
    }

    #[test]
    fn translation_is_shown_both_ways_until_chosen() {
        let p = temp("ways");
        std::fs::write(&p, "{}").unwrap();
        let load = || match Config::load(&p) {
            Loaded::Ok(c) => c,
            _ => panic!("must load"),
        };
        let shown = |c: &Config| {
            let way = c.snip_and_translate;
            (way.on_snip(), way.in_window())
        };
        assert_eq!(shown(&load()), (true, true));
        for (way, expected) in [(Way::Snip, (true, false)), (Way::Window, (false, true))] {
            let mut c = load();
            c.snip_and_translate = way;
            c.save(&p).unwrap();
            assert_eq!(shown(&load()), expected);
        }
    }

    #[test]
    fn hotkeys_are_off_by_default() {
        assert!(!Config::default().hotkeys_enabled);
        assert!(!Config::default().autosave);
    }

    #[test]
    fn saves_and_loads_the_same_settings() {
        let p = temp("roundtrip");
        let c = Config {
            autosave: true,
            language: "uk".into(),
            prompt: 1,
            ..Default::default()
        };
        c.save(&p).unwrap();
        assert!(matches!(Config::load(&p), Loaded::Ok(x) if x == c));
    }

    #[test]
    fn untouched_prompts_follow_the_language() {
        let p = temp("prompts");
        Config::default().save(&p).unwrap();
        assert!(
            std::fs::read_to_string(&p)
                .unwrap()
                .contains("\"prompts\": []")
        );
        assert!(matches!(Config::load(&p), Loaded::Ok(c) if c.prompts == default_prompts("auto")));
        // Язык из настроек важнее языка Windows, а список без изменений всегда на нём.
        std::fs::write(&p, r#"{"language": "de"}"#).unwrap();
        let Loaded::Ok(c) = Config::load(&p) else {
            panic!("must load")
        };
        assert_eq!(c.prompts, default_prompts("de"));
        assert!(c.prompts[0].text.contains("ins Deutsche"));
        assert!(
            default_prompts("uk")[0]
                .name
                .contains("на українську з поясненнями")
        );
        // Список прошлой версии заменяется, а изменённый человеком остаётся.
        let old = r#"{"prompt": 2, "prompts": [
            {"name": "Російською з поясненнями", "text": "Переведи на русский с небольшими пояснениями."},
            {"name": "Російською, лише переклад", "text": "Переведи на русский. Выведи только перевод."},
            {"name": "Українською з поясненнями", "text": "Переклади українською з невеликими поясненнями."}]}"#;
        std::fs::write(&p, old).unwrap();
        let Loaded::Ok(c) = Config::load(&p) else {
            panic!("must load")
        };
        assert_eq!((c.prompt, &c.prompts), (0, &default_prompts("auto")));
        std::fs::write(&p, old.replace("небольшими", "подробными")).unwrap();
        let Loaded::Ok(c) = Config::load(&p) else {
            panic!("must load")
        };
        assert_eq!(c.prompt, 2);
        assert!(c.prompts[0].text.contains("подробными"));
    }

    #[test]
    fn missing_fields_and_bad_index_are_repaired() {
        let p = temp("partial");
        std::fs::write(
            &p,
            "\u{feff}{\"prompt\": 99, \"prompts\": [], \"jpeg_quality\": 3}",
        )
        .unwrap();
        let Loaded::Ok(c) = Config::load(&p) else {
            panic!("must load")
        };
        assert_eq!(c.jpeg_quality, 30);
        assert_eq!(c.prompt, c.prompts.len() - 1);
        assert!(!c.prompts.is_empty());
        assert!(!c.prompt().text.is_empty());
    }

    #[test]
    fn file_in_another_encoding_is_kept_aside() {
        let p = temp("ansi");
        std::fs::write(&p, b"{\"language\": \"\xcf\xf0\"}").unwrap();
        assert!(matches!(Config::load(&p), Loaded::Broken(_)));
        assert!(p.with_file_name("config.broken.json").exists());
    }

    #[test]
    fn missing_address_is_filled_for_the_right_service() {
        let p = temp("address");
        std::fs::write(&p, r#"{"claude": {"model": "m"}, "openai": {}}"#).unwrap();
        let Loaded::Ok(c) = Config::load(&p) else {
            panic!("must load")
        };
        assert_eq!(c.claude.url, Service::Claude.home());
        assert_eq!(c.openai.url, Service::OpenAi.home());
        // Файл первой версии: новых полей в нём нет.
        assert_eq!(c.layout, 0);
        assert_eq!(c.openrouter.url, Service::OpenRouter.home());
        assert!(c.auto_download && c.claude.reader == Reader::Model);
    }

    #[test]
    fn used_models_are_remembered_once() {
        let mut e = Endpoint::default();
        for m in ["a", "b", " a ", "", "c"] {
            e.model = m.into();
            e.remember();
        }
        assert_eq!(e.recent, ["c", "a", "b"]);
        for i in 0..30 {
            e.model = i.to_string();
            e.remember();
        }
        assert_eq!((e.recent.len(), e.recent[0].as_str()), (12, "29"));
    }

    #[test]
    fn target_language_follows_the_app_unless_chosen() {
        let mut c = Config {
            language: "uk".into(),
            ..Default::default()
        };
        assert_eq!(c.target(), "uk");
        c.target = "pl".into();
        assert_eq!(c.target(), "pl");
        c.target = "uk-UA".into();
        assert_eq!(c.target(), "uk");
        assert_eq!(c.reader(), Reader::Windows);
        c.service = Service::OpenRouter;
        assert_eq!(c.reader(), Reader::Model);
    }

    #[test]
    fn locked_file_is_not_called_broken() {
        use std::os::windows::fs::OpenOptionsExt;
        let p = temp("locked");
        std::fs::write(&p, "{}").unwrap();
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&p)
            .unwrap();
        assert!(matches!(Config::load(&p), Loaded::Unreadable(_)));
    }

    #[test]
    fn broken_file_is_kept_aside() {
        let p = temp("broken");
        std::fs::write(&p, "{oops").unwrap();
        assert!(matches!(Config::load(&p), Loaded::Broken(_)));
        assert!(p.with_file_name("config.broken.json").exists());
        assert!(!p.exists());
    }
}
