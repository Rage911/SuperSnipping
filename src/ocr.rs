//! Распознавание текста средствами Windows: работает без интернета и без ключа.

use crate::shot::Shot;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::core::{HSTRING, Result};

/// Установленные языки распознавания: код и название.
pub fn languages() -> Vec<(String, String)> {
    let mut v = Vec::new();
    if let Ok(list) = OcrEngine::AvailableRecognizerLanguages() {
        for l in list {
            if let (Ok(tag), Ok(name)) = (l.LanguageTag(), l.NativeName()) {
                v.push((tag.to_string_lossy(), name.to_string_lossy()));
            }
        }
    }
    v
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2e80..=0x2fdf | 0x3000..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff
        | 0xf900..=0xfaff | 0xff00..=0xffef | 0x20000..=0x2ffff)
}

/// Корейские слова разделяются пробелами, поэтому в `is_cjk` хангыль не входит.
fn is_east_asian(c: char) -> bool {
    is_cjk(c) || matches!(c as u32, 0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af)
}

fn is_cyrillic(c: char) -> bool {
    matches!(c as u32, 0x400..=0x52f)
}

/// Движок ставит пробел после каждого «слова», а у иероглифов слово это один знак.
fn join_words(words: &[String]) -> String {
    let mut s = String::new();
    for w in words {
        let glue = match (s.chars().last(), w.chars().next()) {
            (Some(a), Some(b)) => is_cjk(a) && is_cjk(b),
            _ => true,
        };
        if !glue {
            s.push(' ');
        }
        s.push_str(w);
    }
    s
}

fn lines(r: &OcrResult) -> Result<String> {
    let mut out = Vec::new();
    for line in r.Lines()? {
        let mut words = Vec::new();
        for w in line.Words()? {
            words.push(w.Text()?.to_string_lossy());
        }
        out.push(join_words(&words));
    }
    Ok(out.join("\n"))
}

fn run(tag: &str, bmp: &SoftwareBitmap) -> Result<String> {
    let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(tag))?)?;
    lines(&engine.RecognizeAsync(bmp)?.join()?)
}

/// Доля символов, подходящих под условие, среди букв и иероглифов.
fn share(s: &str, f: fn(char) -> bool) -> f32 {
    let all = s.chars().filter(|c| c.is_alphabetic()).count();
    let hit = s.chars().filter(|c| c.is_alphabetic() && f(*c)).count();
    if all == 0 {
        0.0
    } else {
        hit as f32 / all as f32
    }
}

fn script(tag: &str) -> u8 {
    let t = tag.to_ascii_lowercase();
    let starts = |list: &[&str]| list.iter().any(|p| t.starts_with(p));
    if starts(&["zh", "ja", "ko"]) {
        0
    } else if starts(&["ru", "uk", "be", "bg", "sr-cyrl", "mk"]) {
        1
    } else {
        2
    }
}

/// Движок знает только свой язык и на чужом выдаёт похожие буквы, поэтому пробуем
/// установленные языки по очереди: иероглифы, кириллица, латиница.
fn pick(results: &[(u8, String)]) -> String {
    let best = |want: u8, f: fn(char) -> bool, min: f32| {
        results
            .iter()
            .filter(|(s, text)| *s == want && !text.trim().is_empty() && share(text, f) >= min)
            .max_by_key(|(_, text)| text.chars().filter(|c| f(*c)).count())
            .map(|(_, text)| text.clone())
    };
    best(0, is_east_asian, 0.2)
        .or_else(|| best(1, is_cyrillic, 0.3))
        .or_else(|| best(2, |c| !is_east_asian(c) && !is_cyrillic(c), 0.0))
        .or_else(|| {
            results
                .iter()
                .map(|(_, t)| t.clone())
                .max_by_key(|t| t.len())
        })
        .unwrap_or_default()
}

/// Распознаёт текст. `tag` задаёт язык, `None` подбирает его сам.
/// Возвращает `None`, если в Windows нет ни одного языка распознавания.
pub fn recognize(shot: &Shot, tag: Option<&str>) -> Result<Option<String>> {
    let tags: Vec<String> = match tag {
        Some(t) => vec![t.into()],
        None => languages().into_iter().map(|l| l.0).collect(),
    };
    if tags.is_empty() {
        return Ok(None);
    }
    let max = OcrEngine::MaxImageDimension().unwrap_or(2600) as i32;
    let long = shot.w.max(shot.h);
    let prepared = if long * 2 <= max.min(4000) {
        shot.double()
    } else {
        shot.fit(max)
    };
    let writer = DataWriter::new()?;
    writer.WriteBytes(&prepared.px)?;
    let bmp = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Bgra8,
        prepared.w,
        prepared.h,
    )?;
    let mut results = Vec::new();
    let mut error = None;
    for t in tags.iter().take(6) {
        match run(t, &bmp) {
            Ok(s) => results.push((script(t), s)),
            Err(e) => error = Some(e),
        }
    }
    match error {
        Some(e) if results.is_empty() => Err(e),
        _ => Ok(Some(pick(&results).trim().to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hieroglyphs_are_joined_without_spaces() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(join_words(&w("你 好 ， 世 界")), "你好，世界");
        assert_eq!(join_words(&w("Hello big world")), "Hello big world");
        assert_eq!(join_words(&w("版 本 Windows 11")), "版本 Windows 11");
        assert_eq!(join_words(&[]), "");
    }

    #[test]
    fn picks_the_engine_that_knows_the_script() {
        let r =
            |zh: &str, ru: &str, en: &str| pick(&[(2, en.into()), (1, ru.into()), (0, zh.into())]);
        assert_eq!(r("你好世界", "1ж7", "'hr"), "你好世界");
        assert_eq!(r("npuBeT", "Привет, мир", "npuBeT, Mup"), "Привет, мир");
        assert_eq!(
            r("Hello wor1d", "Hello world", "Hello world!"),
            "Hello world!"
        );
        assert_eq!(r("안녕하세요 여러분", "", "OLHd"), "안녕하세요 여러분");
        assert_eq!(r("", "", ""), "");
        assert_eq!(pick(&[]), "");
    }
}
