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

pub fn is_cjk(c: char) -> bool {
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

/// Слово на снимке; у иероглифов это один знак.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

/// Строка и её место в точках снимка.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    /// Ширина первого слова: по ней видно, поместилось бы оно на строке выше.
    pub first: f32,
    pub words: Vec<Word>,
    /// Строка начинает новый пункт: перед ней стоял значок или маркер списка.
    pub item: bool,
}

impl Line {
    /// Собирает строку из слов; без слов строки нет.
    pub fn of(words: Vec<Word>) -> Option<Line> {
        let first = words.first()?;
        let texts: Vec<String> = words.iter().map(|w| w.text.clone()).collect();
        let least = |f: fn(&Word) -> f32| words.iter().map(f).fold(f32::MAX, f32::min);
        let most = |f: fn(&Word) -> f32| words.iter().map(f).fold(0.0, f32::max);
        Some(Line {
            text: join_words(&texts),
            left: least(|w| w.left),
            right: most(|w| w.right),
            top: least(|w| w.top),
            bottom: most(|w| w.bottom),
            first: first.right - first.left,
            item: opens_item(&texts[0], texts.get(1).map_or("", String::as_str)),
            words,
        })
    }
}

/// Начинается ли со знака `sign` новый пункт. С тире и звёздочки может начаться и просто
/// перенесённая строка, поэтому после них нужна большая буква.
pub fn opens_item(sign: &str, next: &str) -> bool {
    let number = sign
        .strip_suffix(['.', ')'])
        .is_some_and(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()));
    sign.starts_with(['•', '●', '○', '▪', '■', '◦'])
        || ((number || sign.starts_with(['-', '–', '—', '*', '·']))
            && next.chars().next().is_some_and(|c| !c.is_lowercase()))
}

/// `k` переводит точки распознанной картинки в точки снимка.
fn lines(r: &OcrResult, k: f32) -> Result<Vec<Line>> {
    let mut out = Vec::new();
    for line in r.Lines()? {
        let mut words = Vec::new();
        for w in line.Words()? {
            let b = w.BoundingRect()?;
            words.push(Word {
                text: w.Text()?.to_string_lossy(),
                left: b.X * k,
                right: (b.X + b.Width) * k,
                top: b.Y * k,
                bottom: (b.Y + b.Height) * k,
            });
        }
        out.extend(Line::of(words));
    }
    Ok(out)
}

fn joined(lines: &[Line]) -> String {
    let v: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    v.join("\n")
}

/// Абзац и строки снимка, из которых он собран.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub text: String,
    pub lines: Vec<Line>,
    /// Начало первой строки, которое остаётся на снимке: канал и имя в чате игры.
    pub head: Option<Line>,
}

/// Насколько буквы текста поднимаются над линией строки и опускаются под неё, в долях кегля.
fn reach(s: &str) -> (f32, f32) {
    let (mut up, mut down) = (0.0f32, 0.0f32);
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        let (u, d) = match c {
            _ if is_cjk(c) => (0.82, 0.1),
            'g' | 'p' | 'q' | 'y' | 'р' | 'у' | 'ц' | 'щ' => (0.5, 0.2),
            'j' | 'ф' | 'Q' | 'Щ' | 'Ц' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => {
                (0.72, 0.2)
            }
            ',' | ';' => (0.1, 0.12),
            '.' | '…' | '_' => (0.1, 0.0),
            '-' | '–' | '—' | '·' | '•' | '~' | '=' => (0.35, 0.0),
            'b' | 'd' | 'f' | 'h' | 'k' | 'l' | 'i' | 't' | 'б' | 'ё' | 'й' | 'і' | 'ї' => {
                (0.72, 0.0)
            }
            _ if c.is_lowercase() => (0.5, 0.0),
            _ => (0.71, 0.0),
        };
        (up, down) = (up.max(u), down.max(d));
    }
    if up + down < 0.3 {
        (0.71, 0.0)
    } else {
        (up, down)
    }
}

impl Line {
    /// Кегль: высота строки зависит ещё и от того, какие в ней буквы.
    pub fn em(&self) -> f32 {
        let (up, down) = reach(&self.text);
        ((self.bottom - self.top) / (up + down)).max(1.0)
    }

    /// Линия, на которой стоят буквы, если кегль равен `em`.
    pub fn base(&self, em: f32) -> f32 {
        self.bottom - reach(&self.text).1 * em
    }
}

/// Вторая строка продолжает столбец первой.
pub fn together(a: &Line, b: &Line) -> bool {
    // В строке «euros.» нет ни высоких букв, ни хвостов, поэтому сравниваем не сами
    // прямоугольники, а место, которое занял бы на их строках любой текст.
    let full = |l: &Line| {
        let em = l.em();
        let base = l.base(em);
        (base - em * 0.72, base + em * 0.2)
    };
    let ((at, ab), (bt, bb)) = (full(a), full(b));
    let (ah, bh) = (ab - at, bb - bt);
    let h = ah.min(bh);
    // Пункты списка стоят реже строк одного абзаца, поэтому лишнего места не прощаем.
    let real = (a.bottom - a.top).min(b.bottom - b.top).max(1.0);
    bt > at + h * 0.5
        && (bt - ab < h * 0.6 || b.top - a.bottom < real * 1.1)
        && ((a.left - b.left).abs() < h * 2.0 || centred(a, b))
        && ah.max(bh) < h * 1.6
}

/// Строки выровнены по середине, а не по левому краю.
fn centred(a: &Line, b: &Line) -> bool {
    let em = a.em().min(b.em());
    (a.left - b.left).abs() > em * 0.5 && (a.left + a.right - b.left - b.right).abs() < em
}

pub fn paragraphs(lines: &[Line]) -> Vec<String> {
    blocks(lines).into_iter().map(|b| b.text).collect()
}

/// Собирает абзацы: предложение, перенесённое на новую строку, нужно переводить целиком,
/// а сообщения чата и пункты меню, наоборот, порознь.
pub fn blocks(lines: &[Line]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start + 1;
        while end < lines.len() && together(&lines[end - 1], &lines[end]) {
            end += 1;
        }
        let block = &lines[start..end];
        let edge = block.iter().map(|l| l.right).fold(0.0, f32::max);
        let left = block.iter().map(|l| l.left).fold(f32::MAX, f32::min);
        let near = edge - (edge - left) * 0.12;
        let full = block.iter().filter(|l| l.right >= near).count() > 1;
        for (i, l) in block.iter().enumerate() {
            let wrapped = i > 0 && wraps(&block[i - 1], l, edge, full);
            match out.last_mut().filter(|_| wrapped) {
                Some(p) => {
                    append(&mut p.text, &l.text);
                    p.lines.push(l.clone());
                }
                None => out.push(Block {
                    text: l.text.clone(),
                    lines: vec![l.clone()],
                    head: None,
                }),
            }
        }
        start = end;
    }
    out.retain(|p| !p.text.trim().is_empty());
    out
}

/// Перенесена ли строка с предыдущей. `edge` это правый край столбца.
/// `full`: до него доходит не одна строка.
fn wraps(above: &Line, l: &Line, edge: f32, full: bool) -> bool {
    // Законченное предложение продолжать нечем, а сообщение чата начинается с имени или времени.
    let ended = above.text.ends_with(['.', '!', '?', '…', '。', '！', '？']);
    if ended || l.item || is_message(&l.text) {
        return false;
    }
    let h = above.em() * 0.92;
    // Перенос вынужденный, только если первое слово не поместилось бы выше.
    // У пункта списка маркер стоит левее текста, и это не выравнивание по середине.
    let middle = !above.item && centred(above, l);
    let sides = if middle { 2.0 } else { 1.0 };
    let no_room = l.first + h * 0.2 > (edge - above.right) * sides;
    // Пункты меню тоже заполняют свой столбец, но они короткие.
    let words = above.text.split_whitespace().count();
    let long = above.text.chars().any(is_cjk) || words >= 3;
    // С большой буквы обычно начинается новое, поэтому нужна ещё одна строка той же ширины.
    let capital = l.text.chars().next().is_some_and(char::is_uppercase);
    let tall = (above.bottom - above.top).max(1.0);
    no_room && long && above.right - above.left >= tall * 8.0 && (!capital || full)
}

/// Начало сообщения: «Анна:», «Анна Б.:», «[12:34]» или «[1. Канал] [Анна]:».
fn is_message(s: &str) -> bool {
    if crate::local::heading(s).is_some() {
        return true;
    }
    let s = s.trim_start_matches(['[', '(']);
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if (1..=2).contains(&digits) && s[digits..].starts_with(':') {
        return true;
    }
    let Some((name, _)) = s.split_once([':', '：']) else {
        return false;
    };
    name.chars().count() <= 24
        && name.split_whitespace().count() <= 3
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_uppercase() || is_cjk(c))
}

fn append(p: &mut String, next: &str) {
    let (last, first) = (p.chars().last(), next.chars().next());
    let glue = match (last, first) {
        (Some(a), Some(b)) => is_cjk(a) && is_cjk(b),
        _ => true,
    };
    // Слово, разорванное переносом.
    if last == Some('-') && first.is_some_and(char::is_lowercase) {
        p.pop();
    } else if !glue {
        p.push(' ');
    }
    p.push_str(next);
}

/// Чего нет в прошлом снимке той же области. Чат мог прокрутиться, поэтому ищем самую длинную
/// общую последовательность, а не сравниваем по местам. Сравниваем строки, а не абзацы: они
/// от снимка к снимку могут складываться по-разному.
pub fn fresh(before: &[Line], now: &[Line]) -> Vec<Line> {
    let key = |l: &Line| -> Vec<char> {
        l.text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let (a, b): (Vec<_>, Vec<_>) = (
        before.iter().map(key).collect(),
        now.iter().map(key).collect(),
    );
    let (n, m) = (a.len(), b.len());
    let mut best = vec![vec![0u32; m + 1]; n + 1];
    let same: Vec<Vec<bool>> = a
        .iter()
        .map(|x| b.iter().map(|y| alike(x, y)).collect())
        .collect();
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            best[i][j] = if same[i][j] {
                best[i + 1][j + 1] + 1
            } else {
                best[i + 1][j].max(best[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while j < m {
        if i < n && same[i][j] {
            (i, j) = (i + 1, j + 1);
        } else if i < n && best[i + 1][j] >= best[i][j + 1] {
            i += 1;
        } else {
            // Строка из одних значков нового не добавляет.
            if !b[j].is_empty() {
                out.push(now[j].clone());
            }
            j += 1;
        }
    }
    out
}

/// Одна и та же строка, даже если пару букв прочитали по-разному.
pub fn same_text(a: &str, b: &str) -> bool {
    let key = |s: &str| -> Vec<char> {
        let s = s.chars().filter(|c| c.is_alphanumeric());
        s.flat_map(char::to_lowercase).collect()
    };
    // Цена или время в похожем сообщении меняют его смысл.
    let digits = |s: &str| -> String { s.chars().filter(char::is_ascii_digit).collect() };
    digits(a) == digits(b) && alike(&key(a), &key(b))
}

/// Числа в тексте: цена, время, проценты. Цифра внутри слова это ошибка чтения, а не число.
pub fn numbers(text: &str) -> Vec<&str> {
    let bare = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()));
    bare.filter(|w| {
        w.contains(|c: char| c.is_ascii_digit()) && !w.contains(|c: char| c.is_alphabetic())
    })
    .collect()
}

/// Сколько слов прочитано с явной ошибкой: чужие буквы среди своих, цифры и знаки внутри слова.
pub fn odd(text: &str) -> usize {
    let russian = |c: char| ('\u{400}'..'\u{530}').contains(&c);
    let latin = |c: char| c.is_alphabetic() && c < '\u{250}';
    let count = |f: &dyn Fn(char) -> bool| text.chars().filter(|c| f(*c)).count();
    let ours = count(&russian) > count(&latin);
    let wrong = |w: &&str| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric());
        let letters = w.chars().any(|c| latin(c) || russian(c));
        letters
            && w.chars().any(|c| {
                let alien = if ours { latin(c) } else { russian(c) };
                alien || c.is_ascii_digit() || "*|^~_<>\\".contains(c)
            })
    };
    text.split_whitespace().filter(wrong).count()
}

/// То же сообщение, в котором распознавание ошиблось буквой. Строже, чем `same_text`: одно
/// лишнее «не» меняет смысл на обратный, поэтому все слова должны быть на месте.
pub fn misread(a: &str, b: &str) -> bool {
    let words = |s: &str| -> Vec<Vec<char>> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| w.chars().flat_map(char::to_lowercase).collect())
            .collect()
    };
    let (a, b) = (words(a), words(b));
    a.len() == b.len()
        && a.iter().zip(&b).all(|(x, y)| {
            let wrong = x.iter().zip(y).filter(|(p, q)| p != q);
            let digit = wrong
                .clone()
                .any(|(p, q)| p.is_ascii_digit() || q.is_ascii_digit());
            // У иероглифов каждый знак это слово.
            let long = x.len() > 4 && !x.iter().copied().any(is_cjk);
            x == y || x.len() == y.len() && long && !digit && wrong.count() == 1
        })
}

/// Распознавание одной и той же строки может отличаться парой букв.
fn alike(a: &[char], b: &[char]) -> bool {
    if a == b {
        return true;
    }
    if a.len().min(b.len()) < 6 {
        return false;
    }
    let pairs = |v: &[char]| {
        let mut p: Vec<(char, char)> = v.windows(2).map(|w| (w[0], w[1])).collect();
        p.sort_unstable();
        p
    };
    let (x, y) = (pairs(a), pairs(b));
    let (mut i, mut j, mut hit) = (0, 0, 0);
    while i < x.len() && j < y.len() {
        match x[i].cmp(&y[j]) {
            std::cmp::Ordering::Equal => (i, j, hit) = (i + 1, j + 1, hit + 1),
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    hit * 200 >= (x.len() + y.len()) * 85
}

fn run(tag: &str, bmp: &SoftwareBitmap, k: f32) -> Result<Vec<Line>> {
    let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(tag))?)?;
    lines(&engine.RecognizeAsync(bmp)?.join()?, k)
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
fn pick(results: &[(u8, String)]) -> usize {
    let best = |want: u8, f: fn(char) -> bool, min: f32| {
        results
            .iter()
            .enumerate()
            .filter(|(_, (s, text))| *s == want && !text.trim().is_empty() && share(text, f) >= min)
            .max_by_key(|(_, (_, text))| text.chars().filter(|c| f(*c)).count())
            .map(|(i, _)| i)
    };
    // Из одних цифр китайский движок делает похожие иероглифы.
    let digits = |t: &str| t.chars().filter(char::is_ascii_digit).count();
    let number = results
        .iter()
        .position(|(s, t)| *s == 2 && digits(t) > 1 && !t.chars().any(char::is_alphabetic));
    let strange = |t: &str| t.chars().filter(|c| is_east_asian(*c)).count();
    let most = results.iter().map(|(_, t)| strange(t)).max().unwrap_or(0);
    number
        .filter(|&i| most <= digits(&results[i].1))
        .or_else(|| best(0, is_east_asian, 0.2))
        .or_else(|| best(1, is_cyrillic, 0.3))
        .or_else(|| best(2, |c| !is_east_asian(c) && !is_cyrillic(c), 0.0))
        .or_else(|| {
            results
                .iter()
                .enumerate()
                .max_by_key(|(_, (_, t))| t.len())
                .map(|(i, _)| i)
        })
        .unwrap_or_default()
}

/// Распознаёт текст одной строкой; переносы такие же, как на снимке.
pub fn recognize(shot: &Shot, tag: Option<&str>) -> Result<Option<String>> {
    let found = read(shot, tag)?;
    Ok(found.map(|l| joined(&l).trim().to_string()))
}

/// Распознаёт строки. `tag` задаёт язык, `None` подбирает его сам.
/// Возвращает `None`, если в Windows нет ни одного языка распознавания.
pub fn read(shot: &Shot, tag: Option<&str>) -> Result<Option<Vec<Line>>> {
    let Some(mut all) = by_all(shot, tag)? else {
        return Ok(None);
    };
    let texts: Vec<_> = all.iter().map(|(s, l)| (*s, joined(l))).collect();
    Ok(Some(all.swap_remove(pick(&texts)).1))
}

/// То же, но язык подбирается каждой строке: в общем чате они бывают на разных языках.
pub fn read_rows(shot: &Shot) -> Result<Option<Vec<Line>>> {
    Ok(by_all(shot, None)?.map(|all| choose_rows(&all)))
}

/// Строка снимка глазами каждого движка.
struct Row {
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
    seen: Vec<Vec<Line>>,
}

fn choose_rows(all: &[(u8, Vec<Line>)]) -> Vec<Line> {
    let mut rows: Vec<Row> = Vec::new();
    for (n, (_, lines)) in all.iter().enumerate() {
        for l in lines {
            // Один движок делит строку на части, другой читает её целиком: тогда это одна строка.
            let (same, rest): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(|r| {
                let both = l.bottom.min(r.bottom) - l.top.max(r.top);
                let less = (l.bottom - l.top).min(r.bottom - r.top);
                both > less * 0.5 && l.left < r.right && l.right > r.left
            });
            let mut row = Row {
                top: l.top,
                bottom: l.bottom,
                left: l.left,
                right: l.right,
                seen: vec![Vec::new(); all.len()],
            };
            for r in same {
                (row.top, row.bottom) = (row.top.min(r.top), row.bottom.max(r.bottom));
                (row.left, row.right) = (row.left.min(r.left), row.right.max(r.right));
                for (to, from) in row.seen.iter_mut().zip(r.seen) {
                    to.extend(from);
                }
            }
            row.seen[n].push(l.clone());
            rows = rest;
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| a.top.total_cmp(&b.top));
    let latin = all.iter().position(|a| a.0 == 2);
    let mut out = Vec::new();
    for mut r in rows {
        // Имя и канал в чате игры пишут латиницей, а чужой движок её портит. Поэтому язык
        // выбираем по самому сообщению, а начало строки берём у латинского.
        let head = latin.and_then(|n| heading(&r.seen[n]));
        let after = head.as_ref().map_or(f32::MIN, |h| h[h.len() - 1].right);
        let words = |lines: &[Line]| -> Vec<Word> {
            let all = lines.iter().flat_map(|l| &l.words);
            let inside = all.filter(|w| (w.left + w.right) / 2.0 > after);
            let mut v: Vec<Word> = inside.cloned().collect();
            v.sort_by(|a, b| a.left.total_cmp(&b.left));
            v
        };
        let texts: Vec<_> = all
            .iter()
            .zip(&r.seen)
            .map(|(a, l)| match &head {
                Some(_) => (a.0, Line::of(words(l)).map_or(String::new(), |l| l.text)),
                None => (a.0, joined(l)),
            })
            .map(|(s, t)| (s, whole_words(s, &t)))
            .collect();
        let best = pick(&texts);
        match head {
            Some(mut h) => {
                h.extend(words(&r.seen[best]));
                out.extend(Line::of(h));
            }
            None => out.append(&mut r.seen[best]),
        }
    }
    out
}

/// На одной строке мало букв, и чужой текст, прочитанный кириллицей, решил бы дело. Его выдают
/// слова, где кириллица смешана с латиницей или цифрами: такие не считаем.
fn whole_words(script: u8, text: &str) -> String {
    if script != 1 {
        return text.to_string();
    }
    // Русский движок читает украинскую «і» как латинскую, и это не чужое слово.
    let foreign = |c: char| c.is_ascii_alphanumeric() && !matches!(c, 'i' | 'I');
    let mixed = |w: &str| w.chars().any(is_cyrillic) && w.chars().any(foreign);
    let words: Vec<&str> = text.split_whitespace().filter(|w| !mixed(w)).collect();
    words.join(" ")
}

/// Начало строки вида «[Канал] [Имя]:», если оно есть.
fn heading(latin: &[Line]) -> Option<Vec<Word>> {
    let all: Vec<&Word> = latin.iter().flat_map(|l| &l.words).collect();
    let end = all.iter().position(|w| w.text.ends_with(':'))?;
    let words: Vec<Word> = all[..=end].iter().map(|w| (*w).clone()).collect();
    let start = Line::of(words.clone())?;
    // Только то начало, которое потом останется на снимке нетронутым. Имя без скобок, например
    // «[18:30] Александр:», должен прочитать движок своего языка.
    let ours = crate::local::heading(&format!("{} …", start.text)).is_some();
    ours.then_some(words)
}

/// Читает снимок каждым из установленных языков.
fn by_all(shot: &Shot, tag: Option<&str>) -> Result<Option<Vec<(u8, Vec<Line>)>>> {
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
    // Языки не ждут друг друга.
    let k = shot.w as f32 / prepared.w as f32;
    let done: Vec<Result<Vec<Line>>> = std::thread::scope(|s| {
        let bmp = &bmp;
        let all: Vec<_> = tags
            .iter()
            .take(6)
            .map(|t| s.spawn(move || run(t, bmp, k)))
            .collect();
        let join = |h: std::thread::ScopedJoinHandle<'_, _>| h.join().expect("recognition");
        all.into_iter().map(join).collect()
    });
    let (mut results, mut error) = (Vec::new(), None);
    for (t, r) in tags.iter().zip(done) {
        match r {
            Ok(l) => results.push((script(t), l)),
            Err(e) => error = Some(e),
        }
    }
    match error {
        Some(e) if results.is_empty() => Err(e),
        _ => Ok(Some(results)),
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
        let r = |zh: &str, ru: &str, en: &str| {
            let all = [(2, en.into()), (1, ru.into()), (0, zh.into())];
            all[pick(&all)].1.clone()
        };
        assert_eq!(r("你好世界", "1ж7", "'hr"), "你好世界");
        assert_eq!(r("npuBeT", "Привет, мир", "npuBeT, Mup"), "Привет, мир");
        assert_eq!(
            r("Hello wor1d", "Hello world", "Hello world!"),
            "Hello world!"
        );
        assert_eq!(r("안녕하세요 여러분", "", "OLHd"), "안녕하세요 여러분");
        assert_eq!(r("48 西", "4827", "4827"), "4827");
        assert_eq!(r("第3页共12页的内容", "%3", "%3 12"), "第3页共12页的内容");
        assert_eq!(r("", "", ""), "");
        assert_eq!(pick(&[]), 0);
    }

    #[test]
    fn every_row_gets_its_own_language() {
        let words = |list: &[(&str, f32, f32)], row: f32| {
            let w = list.iter().map(|(t, l, r)| Word {
                text: t.to_string(),
                left: *l,
                right: *r,
                top: row * 30.0,
                bottom: row * 30.0 + 20.0,
            });
            Line::of(w.collect()).unwrap()
        };
        let head = |row| [("[Party]", 0.0, 60.0), ("[Anna]:", 65.0, 120.0)].map(|w| (w, row));
        let row = |rest: &[(&str, f32, f32)], n: f32| {
            let mut v: Vec<_> = head(n).iter().map(|h| h.0).collect();
            v.extend(rest);
            words(&v, n)
        };
        let latin = vec![
            row(&[("Hola", 125.0, 160.0), ("amigos", 165.0, 210.0)], 0.0),
            row(&[("npuBeT", 125.0, 180.0), ("Bcem", 185.0, 220.0)], 1.0),
            row(&[("1XIlJ", 125.0, 200.0)], 2.0),
        ];
        let cyrillic = vec![
            words(&[("Но1а", 125.0, 160.0), ("amigos", 165.0, 210.0)], 0.0),
            words(&[("привет", 125.0, 180.0), ("всем", 185.0, 220.0)], 1.0),
            words(&[("1Х", 125.0, 200.0)], 2.0),
        ];
        let han = vec![
            words(&[("Hola", 125.0, 160.0), ("amigos", 165.0, 210.0)], 0.0),
            words(&[("npuBeT", 125.0, 180.0)], 1.0),
            words(
                &[
                    ("凶", 70.0, 90.0),
                    ("我", 125.0, 145.0),
                    ("在", 150.0, 170.0),
                    ("等", 175.0, 195.0),
                ],
                2.0,
            ),
        ];
        let got = choose_rows(&[(2, latin), (1, cyrillic), (0, han)]);
        let got: Vec<&str> = got.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            got,
            [
                "[Party] [Anna]: Hola amigos",
                "[Party] [Anna]: привет всем",
                "[Party] [Anna]: 我在等"
            ]
        );
        assert!(misread("Продам хороший меч", "Продам хороший меч!"));
        assert!(misread("Puedo ayudar", "Puedo ayudor") && misread("I'm here", "I’m here"));
        for (a, b) in [
            (
                "Puedo ir a la torre con ustedes ahora",
                "No puedo ir a la torre con ustedes ahora",
            ),
            (
                "I can help you with the quest",
                "I can't help you with the quest",
            ),
            ("Меч за 25 золота", "Меч за 26 золота"),
            ("我在城门口等大家", "我在城门外等大家"),
            ("yes", "yet"),
        ] {
            assert!(!misread(a, b), "{a}");
        }
        assert!(choose_rows(&[(2, vec![])]).is_empty());
        // Короткий ответ после длинного имени и украинская «і» глазами русского движка.
        let latin = vec![
            row(&[("Aa", 125.0, 145.0)], 0.0),
            words(&[("npuBiT", 0.0, 60.0), ("yciM", 65.0, 100.0)], 1.0),
        ];
        let cyrillic = vec![
            words(&[("[Аппа]:", 65.0, 120.0), ("да", 125.0, 145.0)], 0.0),
            words(&[("Привiт", 0.0, 60.0), ("усiм", 65.0, 100.0)], 1.0),
        ];
        let han = vec![words(&[("凶", 70.0, 90.0), ("Aa", 125.0, 145.0)], 0.0)];
        let got = choose_rows(&[(2, latin), (1, cyrillic), (0, han)]);
        let got: Vec<&str> = got.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(got, ["[Party] [Anna]: да", "Привiт усiм"]);
        assert_eq!(
            numbers("Boss 4:35, 25 gold (10%) in 1а"),
            ["4:35", "25", "10"]
        );
        assert_eq!(odd("Perfecto, nos vemos en la puerta"), 0);
        assert_eq!(odd("Perfecto, nos vemos еп 1а риег*а"), 3);
        assert_eq!(odd("Продаю меч за 25 золота, пишите!"), 0);
        // Имя без скобок читает свой движок.
        let time = ("[18:30]", 0.0, 50.0);
        let latin = vec![words(
            &[time, ("AHHa:", 55.0, 100.0), ("npuBeT", 105.0, 160.0)],
            0.0,
        )];
        let whole = [time, ("Анна:", 55.0, 100.0), ("привет", 105.0, 160.0)];
        let got = choose_rows(&[(2, latin), (1, vec![words(&whole, 0.0)])]);
        assert_eq!(got[0].text, "[18:30] Анна: привет");
        // Первый движок разделил строку, второй прочитал целиком: повторов быть не должно.
        let latin = vec![
            words(&[("npuBeT", 0.0, 60.0)], 0.0),
            words(&[("Bcem", 200.0, 260.0)], 0.0),
        ];
        let whole = [("Привет", 0.0, 60.0), ("Всем", 200.0, 260.0)];
        let got = choose_rows(&[(2, latin), (1, vec![words(&whole, 0.0)])]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "Привет Всем");
        assert!(same_text(
            "I'll be there in ten minutes",
            "Ill be tnere in ten minutes!"
        ));
        assert!(
            !same_text("I can help", "I can't help")
                && !same_text("Hello there Anna", "Goodbye my friend")
        );
    }

    fn line(text: &str, left: f32, right: f32, row: f32) -> Line {
        Line {
            text: text.into(),
            left,
            right,
            top: row * 30.0,
            bottom: row * 30.0 + 20.0,
            first: text.split(' ').next().unwrap_or("").chars().count() as f32 * 10.0,
            words: Vec::new(),
            item: false,
        }
    }

    #[test]
    fn wrapped_lines_become_one_paragraph() {
        let l = [
            line("The update improves battery", 10.0, 280.0, 0.0),
            line("life and fixes several cra-", 10.0, 290.0, 1.0),
            line("shes.", 10.0, 60.0, 2.0),
            line("Second paragraph starts", 10.0, 240.0, 3.0),
        ];
        assert_eq!(
            paragraphs(&l),
            [
                "The update improves battery life and fixes several crashes.",
                "Second paragraph starts"
            ]
        );
    }

    /// Как `line`, но с высотой букв, как их видит распознавание.
    fn real(text: &str, left: f32, right: f32, base: f32, em: f32) -> Line {
        let (up, down) = reach(text);
        Line {
            top: base - up * em,
            bottom: base + down * em,
            first: text.split(' ').next().unwrap_or("").chars().count() as f32 * em * 0.52,
            item: opens_item(
                text.split(' ').next().unwrap(),
                text.split(' ').nth(1).unwrap_or(""),
            ),
            ..line(text, left, right, 0.0)
        }
    }

    #[test]
    fn spacing_tells_lists_from_paragraphs() {
        // Последняя строка без высоких букв и хвостов.
        let l = [
            real(
                "Delivery is free for orders over fifty",
                46.0,
                447.0,
                180.0,
                20.0,
            ),
            real("euros.", 46.0, 98.0, 208.0, 20.0),
        ];
        assert_eq!(paragraphs(&l).len(), 1);
        // Задания стоят реже строк абзаца, а хвостов у букв нет.
        let l = [
            real(
                "Find the lost sword in the old mine",
                10.0,
                240.0,
                20.0,
                15.0,
            ),
            real("Talk to the blacksmith about it", 10.0, 214.0, 47.0, 15.0),
            real("Defeat the bandits at the mill", 10.0, 206.0, 74.0, 15.0),
            real("Return to the elder for a reward", 10.0, 220.0, 101.0, 15.0),
        ];
        assert_eq!(paragraphs(&l).len(), 4);
        // Маркер стоит левее текста, но это не выравнивание по середине.
        let l = [
            real(
                "• Fixed a crash that happened when the window",
                20.5,
                351.0,
                20.0,
                16.0,
            ),
            real(
                "was closed while a recording was still active",
                40.0,
                342.0,
                42.0,
                16.0,
            ),
            real(
                "• Added a button that hides every open note at once",
                20.5,
                376.0,
                64.0,
                16.0,
            ),
            real("and shows them again later on", 40.0, 250.0, 86.0, 16.0),
        ];
        assert_eq!(paragraphs(&l).len(), 2);
        // Шаги с номерами и сообщения из разных каналов игры.
        let l = [
            real(
                "1. Download the installer from our website",
                40.0,
                330.0,
                20.0,
                14.0,
            ),
            real("2. Run it and wait", 40.0, 170.0, 41.0, 14.0),
        ];
        assert_eq!(paragraphs(&l).len(), 2);
        let l = [
            real(
                "[1. General] [Anna]: looking for two more players",
                12.0,
                380.0,
                20.0,
                14.0,
            ),
            real("[1. General] [Bob]: me", 12.0, 160.0, 38.0, 14.0),
        ];
        assert_eq!(paragraphs(&l).len(), 2);
        // Перенос перед тире предложения не кончает.
        assert!(!opens_item("—", "it") && opens_item("—", "Yes") && opens_item("•", "it"));
    }

    #[test]
    fn chat_messages_do_not_stick_together() {
        let chat = [
            line("Anna: are we meeting tomorrow at nine", 10.0, 400.0, 0.0),
            line("Bob: yes sure", 10.0, 150.0, 1.0),
            line("[12:40] see you there then", 10.0, 300.0, 2.0),
            line("Great, I will bring the tickets", 10.0, 330.0, 3.0),
        ];
        assert_eq!(paragraphs(&chat).len(), 4);
        // Новый ответ не склеивается со старым вопросом и не теряется.
        let new = fresh(&chat[..1], &chat[..2]);
        assert_eq!(paragraphs(&new), ["Bob: yes sure"]);
        assert!(is_message("Анна Б.: привет") && is_message("12:34 привет"));
        assert!(!is_message("the rules are: first") && !is_message("2026 год"));
    }

    #[test]
    fn menu_items_and_messages_stay_apart() {
        let l = [
            line("File", 10.0, 50.0, 0.0),
            line("Edit", 10.0, 50.0, 1.0),
            line("Preferences", 10.0, 120.0, 2.0),
            line("Exit", 10.0, 50.0, 3.0),
            // Другой столбец и далёкая строка тоже отдельно.
            line("Total", 400.0, 450.0, 3.0),
            line("Footer", 10.0, 70.0, 9.0),
            line("Save the file", 10.0, 140.0, 12.0),
            line("Open", 10.0, 50.0, 13.0),
        ];
        assert_eq!(paragraphs(&l).len(), 8);
        assert!(paragraphs(&[]).is_empty());
    }

    #[test]
    fn only_new_messages_are_taken() {
        let v = |s: &[&str]| {
            let l = |(i, x): (usize, &&str)| line(x, 10.0, 10.0 + 10.0 * x.len() as f32, i as f32);
            s.iter().enumerate().map(l).collect::<Vec<_>>()
        };
        let texts = |v: Vec<Line>| v.into_iter().map(|l| l.text).collect::<Vec<_>>();
        let before = v(&["Anna: hello there", "ok", "Bob: how are you today"]);
        // Чат прокрутился, а одну букву прочитали иначе.
        let now = v(&[
            "ok",
            "Bob: how are you todav",
            "Anna: fine, thanks",
            "ok",
            "* *",
        ]);
        assert_eq!(texts(fresh(&before, &now)), ["Anna: fine, thanks", "ok"]);
        assert!(fresh(&before, &before).is_empty());
        assert_eq!(fresh(&[], &before), before);
        assert_eq!(fresh(&v(&["Yes, I can"]), &v(&["No, I cannot"])).len(), 1);
    }
}
