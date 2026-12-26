//! Определяет язык текста: письменность видно по буквам, а языки с латиницей различает Windows.

use windows::Win32::Globalization::*;

/// Языки с латиницей, между которыми выбираем.
const LATIN: [&str; 7] = ["en", "de", "es", "fr", "it", "pl", "pt"];

/// Буквы, которые встречаются только в одном из этих языков.
const MARKS: [(&str, &str); 5] = [
    ("pl", "ąćęłńśźż"),
    ("de", "ßäöü"),
    ("es", "ñ¿¡"),
    ("pt", "ãõ"),
    ("fr", "œëîïû"),
];

/// Частые короткие слова. Нужны, когда текста мало или в Windows нет службы определения языка.
const WORDS: [(&str, &str); 7] = [
    (
        "en",
        "the and is are you to of in it this that for with not have was on be your can will what we i do \
         as so me my he she they but if from at or by how when where all",
    ),
    (
        "de",
        "der die das und ist nicht ich du sie wir ein eine mit auf für zu den dem es im von auch wie so",
    ),
    (
        "es",
        "el la los las que de en un una es no por para con se del está como más pero su al lo y me he",
    ),
    (
        "fr",
        "le la les des est et que un une dans pour pas vous nous je il elle avec sur ce qui au du de me on",
    ),
    (
        "it",
        "il lo gli che di un una è non per con sono ho come ma se del della più questo ci si e la i me",
    ),
    (
        "pl",
        "i w na z się nie do to jest że jak co po ale czy tak za od dla przez być mam jestem o my on",
    ),
    (
        "pt",
        "o os as que de em um uma é não por para com se do da está como mais mas seu ao você e no me",
    ),
];

/// Слова с кнопок и из меню: на снимках программ других часто и нет.
const BUTTONS: [(&str, &str); 7] = [
    (
        "en",
        "open save cancel edit close send folder settings search delete browser recycle bin",
    ),
    (
        "de",
        "öffnen speichern datei abbrechen bearbeiten schließen senden ordner einstellungen suchen löschen",
    ),
    (
        "es",
        "abrir guardar archivo cancelar editar cerrar enviar carpeta configuración buscar eliminar",
    ),
    (
        "fr",
        "ouvrir enregistrer fichier annuler modifier fermer envoyer dossier paramètres rechercher supprimer",
    ),
    (
        "it",
        "apri salva file annulla modifica chiudi invia cartella impostazioni cerca elimina",
    ),
    (
        "pl",
        "otwórz zapisz plik anuluj edytuj zamknij wyślij ustawienia szukaj usuń",
    ),
    (
        "pt",
        "abrir salvar arquivo cancelar editar fechar enviar pasta configurações pesquisar excluir navegador",
    ),
];

/// Каким письмом написан текст.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Script {
    Latin,
    Cyrillic,
    Han,
    /// Письменность, которой нет ни у одного из наших языков.
    Other,
}

impl Script {
    pub fn of(language: &str) -> Script {
        match language {
            "zh" => Script::Han,
            "ru" | "uk" => Script::Cyrillic,
            _ => Script::Latin,
        }
    }
}

/// Текст без ссылок и адресов: их буквы ничего не говорят о языке.
pub fn without_links(text: &str) -> String {
    let link = |w: &str| w.contains("://") || w.contains("www.") || w.contains('@');
    let words: Vec<&str> = text.split_whitespace().filter(|w| !link(w)).collect();
    words.join(" ")
}

/// Письмо, на которое приходится больше всего букв. `None`, если букв нет.
pub fn script(text: &str) -> Option<Script> {
    let (mut latin, mut cyrillic, mut han, mut eastern, mut other) = (0, 0, 0, 0, 0);
    for c in without_links(text).chars().filter(|c| c.is_alphabetic()) {
        match c as u32 {
            0..=0x24f => latin += 1,
            0x400..=0x52f => cyrillic += 1,
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0x20000..=0x2ffff => han += 1,
            // Японская азбука и корейские слоги.
            0x3041..=0x30ff | 0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af => eastern += 1,
            _ => other += 1,
        }
    }
    // Иероглиф это целое слово, а буква нет, поэтому весит он больше.
    let signs = (han + eastern) * 3;
    let most = latin.max(cyrillic).max(signs).max(other);
    match most {
        0 => None,
        n if n == signs && eastern * 5 > han => Some(Script::Other),
        n if n == signs => Some(Script::Han),
        n if n == cyrillic => Some(Script::Cyrillic),
        n if n == latin => Some(Script::Latin),
        _ => Some(Script::Other),
    }
}

/// Доля букв этого письма. Иероглиф считается за три буквы.
pub fn share(text: &str, script: Script) -> f32 {
    let (mut own, mut all) = (0, 0);
    for c in without_links(text).chars().filter(|c| c.is_alphabetic()) {
        let (kind, weight) = match c as u32 {
            0..=0x24f => (Script::Latin, 1),
            0x400..=0x52f => (Script::Cyrillic, 1),
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0x20000..=0x2ffff => (Script::Han, 3),
            _ => (Script::Other, 1),
        };
        all += weight;
        if kind == script {
            own += weight;
        }
    }
    own as f32 / all.max(1) as f32
}

/// Та часть текста, по которой видно, с какого языка его переводить на `to`. Обычно это весь
/// текст, но и в латинском бывают заметны чужие слова: «Microsoft 账户», «Вход в Google Chrome».
/// Китайская модель понимает и английские слова, а английская иероглифы только портит.
pub fn telling(text: &str, to: &str) -> String {
    let han = |c: &char| matches!(*c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0x20000..=0x2ffff);
    let home = Script::of(to);
    // Одно русское имя в чужом тексте не в счёт.
    let mixed = home != Script::Han && text.chars().filter(han).count() > 1
        || home == Script::Latin && share(text, Script::Cyrillic) >= 0.25;
    let foreign = |l| l != "en";
    if script(text) != Some(Script::Latin)
        || !mixed
        // Немецкую фразу с парой иероглифов китайская модель оставила бы немецкой.
        || sure(&text.replace(|c| han(&c), "")).is_some_and(foreign)
    {
        return text.into();
    }
    let own = |c: &char| *c as u32 >= 0x250 || c.is_whitespace();
    text.chars().filter(own).collect()
}

/// Код языка или `None`, если букв нет или письменность незнакома.
pub fn guess(text: &str) -> Option<&'static str> {
    let text = &without_links(text);
    match script(text)? {
        Script::Han => Some("zh"),
        Script::Cyrillic => Some(slavic(text).0),
        Script::Latin => Some(roman(text, &[]).0),
        Script::Other => None,
    }
}

/// Большую «I» и маленькую «l» во многих шрифтах не различить. В романских языках в середине
/// слова и перед гласной внутри предложения стоит почти всегда «l»: «eI mercader ha Ilegado».
/// В английском и немецком это правило портило бы «LinkedIn», «Iowa» и «KollegInnen».
pub fn fix_letters(text: &str, language: &str) -> String {
    if !["es", "it", "pt", "fr"].contains(&language) {
        return text.to_string();
    }
    let v: Vec<char> = text.chars().collect();
    let small = |i: usize| {
        v.get(i)
            .is_some_and(|c| c.is_lowercase() && (*c as u32) < 0x250)
    };
    // Слово в начале текста или предложения пишется с большой буквы и само.
    let inner = |i: usize| {
        let before = v[..i].iter().rev().find(|c| !c.is_whitespace());
        i > 0 && v[i - 1].is_whitespace() && before.is_some_and(|c| c.is_lowercase() || *c == ',')
    };
    let fix = |(i, c): (usize, &char)| {
        let next = v.get(i + 1).copied().unwrap_or(' ');
        // «LinkedIn» и «Napoléon Ier» написаны верно.
        let first = next == 'e' && v.get(i + 2) == Some(&'r');
        let wrong = *c == 'I'
            && (i > 0 && small(i - 1) && !next.is_uppercase() && next != 'n'
                || inner(i) && small(i + 1) && "aeiouáéíóúl".contains(next) && !first);
        if wrong { 'l' } else { *c }
    };
    v.iter().enumerate().map(fix).collect()
}

/// Язык короткой реплики, если его можно назвать уверенно. По «ок» или «gg» его не узнать,
/// а ошибка стоила бы загрузки ненужной модели.
pub fn sure(text: &str) -> Option<&'static str> {
    let text = &without_links(text);
    match script(text)? {
        Script::Cyrillic => Some(slavic(text)).filter(|s| s.1).map(|s| s.0),
        Script::Latin => {
            // Для обычного снимка эти слова слишком коротки: «Sign in» стал бы немецким.
            let (code, lead) = roman(text, &[("de", "in bin da"), ("it", "in")]);
            let words = text.split_whitespace().count();
            (lead >= 1.0 && words > 1).then_some(code)
        }
        _ => guess(text),
    }
}

/// Русский или украинский и видно ли это по самому тексту.
fn slavic(text: &str) -> (&'static str, bool) {
    let has = |set: &str| {
        text.chars()
            .flat_map(char::to_lowercase)
            .filter(|c| set.contains(*c))
            .count()
    };
    // Если в Windows нет украинского распознавания, вместо «і» приходит латинская i.
    let v: Vec<char> = text.to_lowercase().chars().collect();
    let near = |c: Option<&char>| c.is_some_and(|c| matches!(*c as u32, 0x400..=0x52f));
    let latin_i = (0..v.len())
        .filter(|&i| matches!(v[i], 'i' | 'ï'))
        .filter(|&i| near(i.checked_sub(1).and_then(|p| v.get(p))) || near(v.get(i + 1)))
        .count();
    let (uk, ru) = (has("іїєґ") + latin_i, has("ыэъё"));
    if uk != ru {
        return (if uk > ru { "uk" } else { "ru" }, true);
    }
    // Особых букв не нашлось: решают слова, их окончания и Windows.
    let lower = text.to_lowercase();
    let words = |list: &str, ends: &[&str]| {
        lower
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| list.split(' ').any(|x| x == *w) || ends.iter().any(|e| w.ends_with(e)))
            .count()
    };
    let uk = words(
        "та що як це ви ми від до але чи був буде має й у вас щоб якщо вже ще тут де вони вона мене \
         мені тебе тобі зараз тільки дуже добре завтра так",
        &[
            "лося",
            "вати",
            "ити",
            "ати",
            "ння",
            "ський",
            "уть",
            "ють",
            "ять",
        ],
    );
    let ru = words(
        "и что как это вы мы от до но или был будет есть же в у вас чтобы если уже еще тут где они \
         она меня мне тебя тебе сейчас только очень хорошо завтра так нас",
        &["лось", "ть", "ние", "ния", "ский", "ая", "ое"],
    );
    match uk.cmp(&ru) {
        std::cmp::Ordering::Greater => ("uk", true),
        std::cmp::Ordering::Less => ("ru", true),
        std::cmp::Ordering::Equal => (by_windows(text, &["ru", "uk"]).unwrap_or("ru"), false),
    }
}

/// Самый похожий язык и насколько он опередил следующий.
fn roman(text: &str, more: &[(&str, &str)]) -> (&'static str, f32) {
    let lower = text.to_lowercase();
    let mut score = [0.0f32; LATIN.len()];
    let at = |code: &str| LATIN.iter().position(|l| *l == code).unwrap_or(0);
    let mut words = 0;
    for w in lower
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
    {
        words += 1;
        for (code, list) in WORDS.iter().chain(&BUTTONS).chain(more).copied() {
            if list.split(' ').any(|x| x == w) {
                score[at(code)] += 1.0;
            }
        }
        // «ç» бывает и во французском, но на конце слова так пишут только по-португальски.
        if ["nça", "nças", "ço", "ços"].iter().any(|e| w.ends_with(e)) {
            score[at("pt")] += 1.5;
        }
    }
    for (code, set) in MARKS {
        let n = lower.chars().filter(|c| set.contains(*c)).count();
        score[at(code)] += (n as f32 * 1.5).min(4.0);
    }
    // Эти буквы общие для французского и португальского.
    let shared = lower.chars().filter(|c| "çêâ".contains(*c)).count();
    for code in ["fr", "pt"] {
        score[at(code)] += (shared as f32).min(3.0);
    }
    // Чем длиннее текст, тем надёжнее ответ Windows.
    if let Some(code) = by_windows(text, &LATIN) {
        score[at(code)] += if words > 8 { 4.0 } else { 1.25 };
    }
    // Английский встречается чаще всего, поэтому он побеждает при равенстве.
    score[0] += 0.5;
    let mut best = 0;
    for i in 1..LATIN.len() {
        if score[i] > score[best] {
            best = i;
        }
    }
    let rest = (0..LATIN.len()).filter(|i| *i != best);
    let second = rest.map(|i| score[i]).fold(0.0, f32::max);
    (LATIN[best], score[best] - second)
}

/// Спрашивает службу Windows. Она отвечает списком кодов, самый вероятный первым.
fn by_windows(text: &str, among: &[&'static str]) -> Option<&'static str> {
    let text: Vec<u16> = text.encode_utf16().take(4000).collect();
    let mut guid = ELS_GUID_LANGUAGE_DETECTION;
    let options = MAPPING_ENUM_OPTIONS {
        Size: size_of::<MAPPING_ENUM_OPTIONS>(),
        pGuid: &mut guid,
        ..Default::default()
    };
    unsafe {
        let (mut services, mut n) = (std::ptr::null_mut(), 0);
        MappingGetServices(Some(&options), &mut services, &mut n).ok()?;
        if services.is_null() || n == 0 {
            return None;
        }
        let mut bag = MAPPING_PROPERTY_BAG {
            Size: size_of::<MAPPING_PROPERTY_BAG>(),
            ..Default::default()
        };
        let mut found = None;
        if MappingRecognizeText(services, &text, 0, None, &mut bag).is_ok() {
            if bag.dwRangesCount > 0 && !bag.prgResultRanges.is_null() {
                let r = &*bag.prgResultRanges;
                if !r.pData.is_null() {
                    let list = std::slice::from_raw_parts(
                        r.pData as *const u16,
                        r.dwDataSize as usize / 2,
                    );
                    let list = String::from_utf16_lossy(list);
                    found = list.split('\0').find_map(|c| {
                        let c = c.split('-').next().unwrap_or("");
                        among.iter().copied().find(|l| *l == c)
                    });
                }
            }
            let _ = MappingFreePropertyBag(&bag);
        }
        let _ = MappingFreeServices(services);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confused_letters_are_fixed() {
        for (from, to) in [
            (
                "eI mercader ha Ilegado a Ia ciudad",
                "el mercader ha llegado a la ciudad",
            ),
            ("estän Iejos y hay amenazas", "estän lejos y hay amenazas"),
            (
                "la época de Napoléon Ier en LinkedIn",
                "la época de Napoléon Ier en LinkedIn",
            ),
            (
                "If I am late, I will call. Is it ok?",
                "If I am late, I will call. Is it ok?",
            ),
            ("Ich komme, wenn Ich kann", "Ich komme, wenn Ich kann"),
            (
                "WiFi, iPhone, MIT, IDE and AI",
                "WiFi, iPhone, MIT, IDE and AI",
            ),
            ("Ilegado", "Ilegado"),
            ("Привет, I", "Привет, I"),
        ] {
            assert_eq!(fix_letters(from, "es"), to);
        }
    }

    #[test]
    fn short_phrases_are_not_guessed() {
        for s in ["gg", "ok", "gg wp", "Lunaria", "12:45", "Продам золото"] {
            assert_eq!(sure(s), None, "{s}");
        }
        for (want, s) in [
            ("es", "Buscamos un sanador para la torre"),
            ("de", "Ich bin in zehn Minuten da"),
            ("en", "We are looking for a healer"),
            ("ru", "Возьмите меня с собой, пожалуйста"),
            ("uk", "Хтось іде у вежу?"),
            ("zh", "我在城门口等大家"),
        ] {
            assert_eq!(sure(s), Some(want), "{s}");
        }
    }

    #[test]
    fn languages_are_told_apart() {
        for (want, text) in [
            (
                "en",
                "The meeting has been moved to Thursday, please confirm.",
            ),
            ("en", "Settings"),
            ("en", "Save as"),
            ("en", "gg wp, that was close! Let's queue again"),
            ("en", "As soon as possible"),
            ("en", "Yes, I do"),
            ("en", "Open file"),
            ("en", "Sign in"),
            ("en", "Log in"),
            ("en", "Recycle Bin"),
            ("de", "Einstellungen öffnen"),
            ("fr", "Ouvrir le dossier"),
            ("pl", "Zapisz plik"),
            ("es", "Guardar archivo"),
            ("en", "What do I do now?"),
            ("en", "Do I need to do it?"),
            ("en", "How do I get there?"),
            ("en", "No problem, see you later"),
            ("pt", "Abrir no navegador"),
            ("it", "Salva i file"),
            ("es", "Me gusta mucho"),
            ("es", "He terminado el trabajo"),
            ("ru", "Смотри https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            ("de", "Klicken Sie oben rechts auf das Symbol."),
            ("de", "Datei speichern unter"),
            ("de", "Wie geht es dir heute?"),
            ("es", "¿Cómo estás hoy? Nos vemos mañana"),
            ("es", "No se pudo guardar el archivo en el disco"),
            ("fr", "Impossible d'enregistrer le fichier sur le disque"),
            ("fr", "Bonjour, comment allez-vous aujourd'hui ?"),
            ("it", "Non è stato possibile salvare il file sul disco"),
            ("it", "Ciao, come stai oggi?"),
            ("pl", "Nie udało się zapisać pliku na dysku"),
            ("pl", "Jak się masz? Do zobaczenia jutro"),
            ("pt", "Não foi possível salvar o arquivo no disco"),
            ("pt", "Você pode confirmar a reunião de amanhã?"),
            ("ru", "Привет, как дела?"),
            ("ru", "Не удалось сохранить файл"),
            ("uk", "Привіт, як справи?"),
            ("uk", "Не вдалося зберегти файл"),
            // Так украинский текст читает русское распознавание.
            ("uk", "Привiт, як справи?"),
            ("ru", "Файл и папка"),
            ("ru", "У меня все хорошо"),
            ("ru", "У нас завтра встреча"),
            ("ru", "Буду у тебя через час"),
            ("uk", "Вони працюють"),
            ("uk", "Вони кажуть правду"),
            ("pt", "Segurança"),
            ("fr", "Le garçon a commencé la leçon"),
            ("pt", "Alterar endereço"),
            ("pt", "Oi, tudo bem? Começa às oito"),
            ("es", "Vamos a comer"),
            ("es", "Enviar mensaje a todos"),
            ("it", "Buongiorno a tutti"),
            ("zh", "你好！今天过得怎么样？"),
            ("zh", "版本 Windows 11 已发布"),
        ] {
            assert_eq!(guess(text), Some(want), "{text}");
        }
        for text in [
            "https://github.com/some/page",
            "",
            "123 45:67",
            "こんにちは、元気ですか",
            "안녕하세요 여러분",
            "مرحبا",
        ] {
            assert_eq!(guess(text), None, "{text}");
        }
    }
}
