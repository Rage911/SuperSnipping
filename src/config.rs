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

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Claude,
    OpenAi,
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Endpoint {
    pub url: String,
    pub model: String,
}

const CLAUDE_URL: &str = "https://api.anthropic.com";
const OPENAI_URL: &str = "https://api.openai.com/v1";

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
    /// `auto` значит «как в Windows»; иначе код языка, например `de`.
    pub language: String,
    /// Где главное окно закрыли в прошлый раз.
    pub window: Option<(i32, i32)>,
    /// Во что записывать экран.
    pub record: Kind,
    /// Пределы GIF: длина записи и размер файла. Ноль снимает предел.
    pub gif_seconds: u32,
    pub gif_megabytes: u32,
    pub drawing: Drawing,
    /// Закрытие главного окна завершает программу, а не прячет её в трей.
    pub exit_on_close: bool,
    /// Подсказку про трей уже показывали.
    pub tray_hint_shown: bool,
    pub hotkeys_enabled: bool,
    pub hotkey_snip: String,
    pub hotkey_translate: String,
    pub hotkey_area: String,
    pub autosave: bool,
    pub save_dir: PathBuf,
    pub format: Format,
    pub service: Service,
    pub claude: Endpoint,
    pub openai: Endpoint,
    #[serde(default)]
    pub prompts: Vec<Prompt>,
    pub prompt: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            language: "auto".into(),
            record: Kind::Gif,
            // Telegram проигрывает анимации до 10 МБ прямо из памяти; длину он не ограничивает.
            gif_seconds: 60,
            gif_megabytes: 10,
            window: None,
            drawing: Drawing::default(),
            exit_on_close: true,
            tray_hint_shown: false,
            hotkeys_enabled: false,
            hotkey_snip: "Win+Shift+A".into(),
            hotkey_translate: "Win+Shift+Z".into(),
            hotkey_area: "Win+Shift+X".into(),
            autosave: false,
            save_dir: default_save_dir(),
            format: Format::Webp,
            service: Service::Claude,
            claude: Endpoint {
                url: CLAUDE_URL.into(),
                model: "claude-opus-5-6".into(),
            },
            openai: Endpoint {
                url: OPENAI_URL.into(),
                model: String::new(),
            },
            prompts: default_prompts("auto"),
            prompt: 0,
        }
    }
}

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
    pub fn endpoint(&self) -> &Endpoint {
        match self.service {
            Service::Claude => &self.claude,
            Service::OpenAi => &self.openai,
        }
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
        // Адрес по умолчанию у каждого сервиса свой, иначе ключ ушёл бы не туда.
        for (e, url) in [
            (&mut self.claude, CLAUDE_URL),
            (&mut self.openai, OPENAI_URL),
        ] {
            if e.url.trim().is_empty() {
                e.url = url.into();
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
        std::fs::write(&p, "\u{feff}{\"prompt\": 99, \"prompts\": []}").unwrap();
        let Loaded::Ok(c) = Config::load(&p) else {
            panic!("must load")
        };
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
        assert_eq!(c.claude.url, CLAUDE_URL);
        assert_eq!(c.openai.url, OPENAI_URL);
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
