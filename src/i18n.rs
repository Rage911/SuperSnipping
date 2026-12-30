//! Тексты интерфейса. Язык берётся из Windows; тексты каждого языка лежат в `lang/*.txt`.
//! Общие слова совпадают с системным приложением «Ножницы».

use std::sync::atomic::AtomicPtr;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

/// Код основного языка Windows (младшие 10 бит LANGID), код для настройки и тексты.
const LANGUAGES: [(u16, &str, &str); 10] = [
    // Английский первый: он же запасной.
    (0x09, "en", include_str!("../lang/en.txt")),
    (0x19, "ru", include_str!("../lang/ru.txt")),
    (0x22, "uk", include_str!("../lang/uk.txt")),
    (0x07, "de", include_str!("../lang/de.txt")),
    (0x0a, "es", include_str!("../lang/es.txt")),
    (0x0c, "fr", include_str!("../lang/fr.txt")),
    (0x10, "it", include_str!("../lang/it.txt")),
    (0x15, "pl", include_str!("../lang/pl.txt")),
    (0x16, "pt", include_str!("../lang/pt.txt")),
    (0x04, "zh", include_str!("../lang/zh.txt")),
];

/// Языки приложения и перевода: код и название на самом языке.
pub const NAMES: [(&str, &str); 10] = [
    ("en", "English"),
    ("uk", "Українська"),
    ("ru", "Русский"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
    ("it", "Italiano"),
    ("pl", "Polski"),
    ("pt", "Português"),
    ("zh", "中文"),
];

pub struct Table {
    pub code: &'static str,
    texts: Vec<&'static str>,
}

impl Table {
    pub fn get(&self, key: T) -> &'static str {
        self.texts[key as usize]
    }
}

/// Тексты языка из настроек, даже если приложение сейчас показывает другой.
/// Пустая строка и `auto` значат «как в Windows».
pub fn texts(language: &str) -> Table {
    table(match language {
        "" | "auto" => system(),
        code => code,
    })
}

/// Нынешние тексты. Таблица живёт до конца работы, потому что ссылки на тексты уже розданы.
static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());

/// Разбирает строки вида `Ключ = текст`. Чего нет, остаётся пустым.
fn parse(file: &'static str) -> Vec<&'static str> {
    let mut v = vec![""; T::NAMES.len()];
    for (key, text) in file.lines().filter_map(|l| l.split_once(" = ")) {
        if let Some(i) = T::NAMES.iter().position(|n| *n == key) {
            v[i] = text.trim();
        }
    }
    v
}

fn table(code: &str) -> Table {
    let (_, code, file) = LANGUAGES
        .iter()
        .find(|l| l.1 == code)
        .unwrap_or(&LANGUAGES[0]);
    let mut texts = parse(file);
    for (t, en) in texts.iter_mut().zip(parse(LANGUAGES[0].2)) {
        if t.is_empty() {
            *t = en;
        }
    }
    Table { code, texts }
}

fn system() -> &'static str {
    let id = unsafe { GetUserDefaultUILanguage() } & 0x3ff;
    LANGUAGES.iter().find(|l| l.0 == id).map_or("en", |l| l.1)
}

/// Выбирает язык приложения. Вызывается при запуске, когда прочитаны настройки.
/// Язык не как в Windows можно задать только в файле настроек, кодом вроде `de`.
pub fn set(language: &str) {
    let new = texts(language);
    if current().code != new.code {
        TABLE.store(Box::leak(Box::new(new)), Release);
    }
}

fn current() -> &'static Table {
    let now = TABLE.load(Acquire);
    if !now.is_null() {
        return unsafe { &*now };
    }
    // Тексты могут понадобиться раньше настроек; тогда берём язык Windows.
    let new = Box::into_raw(Box::new(table(system())));
    match TABLE.compare_exchange(std::ptr::null_mut(), new, AcqRel, Acquire) {
        Ok(_) => unsafe { &*new },
        // Другой поток успел раньше.
        Err(first) => unsafe {
            drop(Box::from_raw(new));
            &*first
        },
    }
}

macro_rules! keys {
    ($($key:ident,)*) => {
        #[derive(Clone, Copy, Debug)]
        pub enum T { $($key),* }

        impl T {
            const NAMES: &'static [&'static str] = &[$(stringify!($key)),*];
        }
    };
}

pub fn t(key: T) -> &'static str {
    current().texts[key as usize]
}

/// Подставляет значение вместо `{}`.
pub fn tf(key: T, value: &str) -> String {
    t(key).replacen("{}", value, 1)
}

keys! {
    NewTip,
    DelayTip,
    DelayIn,
    PinTip,
    OpenWindow,
    Snip,
    Translate,
    PinArea,
    PinSelect,
    PinSnip,
    PinClip,
    CopyText,
    Copy,
    CopySnip,
    SaveAs,
    Cancel,
    Undo,
    Redo,
    Retry,
    Arrow,
    Rectangle,
    Oval,
    Pen,
    Neon,
    NeonTip,
    AnimateTip,
    AnimateNone,
    AnimateAppear,
    AnimateFlicker,
    AnimateBoth,
    AnimateLater,
    GifCopied,
    SaveGif,
    MakingGif,
    OwnColor,
    Highlighter,
    Color,
    Settings,
    Exit,
    KeepOnTop,
    Record,
    RecordVideo,
    RecordGif,
    StopRecording,
    OpenFolder,
    ViaAi,
    TextLanguage,
    Automatically,
    HintSnip,
    HintTranslate,
    HintPin,
    HomeHint,
    Saved,
    Translating,
    Recognizing,
    Ready,
    Truncated,
    CopiedText,
    CopiedImage,
    NothingNew,
    AreaSame,
    Queued,
    AreaReady,
    AreaTitle,
    TranslateTitle,
    TextTitle,
    NoText,
    Recording,
    RecordingSaved,
    RecordingPreparing,
    RecordingFinishing,
    StillRunning,
    ErrNoKey,
    ErrNoModel,
    ErrUrl,
    ErrInsecure,
    ErrKey,
    ErrNotFound,
    ErrLimit,
    ErrServer,
    ErrRequest,
    ErrNetwork,
    ErrTimeout,
    ErrTls,
    ErrRefused,
    ErrBroken,
    ErrCapture,
    ErrClipboard,
    ErrSave,
    ErrRecord,
    ErrNoMedia,
    ErrOcr,
    ErrNoOcr,
    ErrConfig,
    ErrConfigRead,
    ErrConfigSave,
    TabGeneral,
    TabTranslate,
    Autostart,
    ExitOnClose,
    HotkeysOn,
    HotkeySnip,
    HotkeyTranslate,
    HotkeyArea,
    HotkeyNone,
    HotkeyPress,
    HotkeyHint,
    HotkeySame,
    FolderLabel,
    Change,
    FormatLabel,
    FormatWebp,
    FormatPng,
    FormatJpeg,
    JpegQuality,
    ServiceLabel,
    ServiceOpenAi,
    UrlLabel,
    ModelLabel,
    KeyLabel,
    KeyStored,
    Check,
    Checking,
    CheckOk,
    PromptLabel,
    PromptName,
    PromptAdd,
    PromptDelete,
    PromptNew,
    PromptNotesName,
    PromptNotesText,
    PromptPlainName,
    PromptPlainText,
    PromptExtraName,
    PromptExtraText,
    FileSnip,
    FileAnimation,
    FileRecording,
    Unpin,
    UnpinTip,
    RecordFormat,
    Effect,
    EffectTip,
    Stick,
    StickTip,
    StickSearch,
    StickOn,
    StickFailed,
    MakingClip,
    ClipCopied,
    SaveClip,
    GifLimit,
    GifShrunk,
    AutoSave,
    GifLimitLabel,
    Seconds,
    Megabytes,
    GifLimitNote,
    ErrClip,
    DotStick,
    DotFree,
    About,
    AboutVersion,
    AboutWhat,
    AboutPage,
    Ok,
    Apply,
    ServiceLocal,
    TargetLabel,
    TargetAuto,
    AutoDownload,
    LocalNote,
    LocalModels,
    LocalNone,
    MyMemoryNote,
    ReaderLabel,
    ReaderModel,
    ReaderWindows,
    KeyOptional,
    CheckSees,
    CheckBlind,
    CheckUseWindows,
    CheckUseModel,
    AskModel,
    Download,
    LoadingModel,
    ErrModel,
    ErrDamaged,
    ErrCpu,
    ErrLanguage,
    SameLanguage,
    SetUpAi,
    ErrDayLimit,
    AddLanguage,
    AboutSupport,
    TranslateTip,
    WaySnip,
    WayWindow,
    WayBoth,
    Live,
    LiveTip,
    LiveWhere,
    LiveOver,
    LiveInWindow,
    MainOnTop,
    RememberPlace,
    MoveAsk,
    MoveNote,
    MoveOver,
    MoveOverNote,
    UpdateAsk,
    UpdateNote,
    UpdateNews,
    UpdateSkip,
    UpdateLoading,
    UpdateReady,
    ErrUpdate,
    CheckUpdates,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_is_complete() {
        let en = parse(LANGUAGES[0].2);
        for (_, code, file) in LANGUAGES {
            assert_eq!(file.lines().count(), T::NAMES.len(), "{code}: lines");
            for ((name, text), en) in T::NAMES.iter().zip(parse(file)).zip(&en) {
                assert!(!text.is_empty(), "{code}: {name} is missing");
                assert_eq!(text.contains("{}"), en.contains("{}"), "{code}: {name}");
            }
        }
    }
}
