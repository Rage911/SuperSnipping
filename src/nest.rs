//! Своя папка. Программа хранит настройки и модели рядом с собой, и среди чужих файлов они
//! мешали бы. Поэтому при первом запуске она предлагает создать папку и переезжает в неё.

use crate::dialog::{self, Dialog};
use crate::i18n::{T, t, tf};
use crate::update::{self, NAME, Version};
use std::path::{Path, PathBuf};
use windows::Win32::UI::Controls::{TDCBF_NO_BUTTON, TDCBF_YES_BUTTON};

const FOLDER: &str = "SuperSnipping";

#[derive(PartialEq, Debug)]
enum Step {
    /// Остаёмся на месте.
    Stay,
    /// Папки ещё нет, или она наша, но без программы.
    Move(PathBuf),
    /// В папке лежит прежняя версия.
    Replace(PathBuf, Version),
    /// В папке уже лежит такая же или более новая: открываем её.
    Open(PathBuf),
}

fn step(exe: &Path, own: Version, version: impl Fn(&Path) -> Option<Version>) -> Step {
    let Some(dir) = exe.parent() else {
        return Step::Stay;
    };
    let named = |p: &Path, name: &str| {
        let own = p.file_name().unwrap_or_default();
        own.eq_ignore_ascii_case(name)
    };
    // Здесь программой уже пользовались, или папку для неё создали сами.
    if dir.join("config.json").exists() || named(dir, FOLDER) {
        return Step::Stay;
    }
    let Ok(all) = std::fs::read_dir(dir) else {
        return Step::Stay;
    };
    let foreign = |p: PathBuf| p != exe && !named(&p, "desktop.ini") && !named(&p, "Thumbs.db");
    if !all.flatten().any(|f| foreign(f.path())) {
        return Step::Stay;
    }
    let nest = dir.join(FOLDER);
    let to = nest.join(NAME);
    if to.exists() {
        return match version(&to) {
            Some(v) if v < own => Step::Replace(to, v),
            Some(_) => Step::Open(to),
            None => Step::Stay,
        };
    }
    // Чужую папку с таким же именем не занимаем.
    let ours = match std::fs::read_dir(&nest) {
        Ok(mut files) => files.next().is_none() || nest.join("config.json").exists(),
        Err(_) => !nest.exists(),
    };
    if ours { Step::Move(to) } else { Step::Stay }
}

fn go(exe: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        return update::replace(exe, to);
    }
    let nest = to.parent().unwrap_or(to);
    let fresh = !nest.exists();
    if fresh {
        std::fs::create_dir(nest)?;
    }
    std::fs::rename(exe, to).inspect_err(|_| {
        if fresh {
            let _ = std::fs::remove_dir(nest);
        }
    })
}

/// Переезжает, если человек согласен. Возвращает программу, которую нужно запустить вместо этой.
pub fn settle() -> Option<PathBuf> {
    let exe = update::exe();
    let ask = |main: &str, text| {
        let d = Dialog {
            title: "SuperSnipping",
            main,
            text: t(text),
            tick: None,
            buttons: TDCBF_YES_BUTTON | TDCBF_NO_BUTTON,
        };
        dialog::show(None, &d).yes
    };
    let to = match step(&exe, Version::own(), Version::of) {
        Step::Stay => return None,
        Step::Open(to) => return Some(to),
        // Отсюда не уехать, а ответ негде было бы запомнить.
        _ if !update::is_allowed() => return None,
        Step::Move(to) => ask(t(T::MoveAsk), T::MoveNote).then_some(to)?,
        Step::Replace(to, old) => {
            ask(&tf(T::MoveOver, &old.to_string()), T::MoveOverNote).then_some(to)?
        }
    };
    // Если переехать не дали, работаем там, где лежим.
    go(&exe, &to).ok().map(|()| to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_only_away_from_foreign_files() {
        let root = std::env::temp_dir().join(format!("supersnipping-nest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // Из браузера второй файл приходит с номером.
        let exe = root.join("SuperSnipping (1).exe");
        let put = |p: &Path, s: &str| std::fs::write(p, s).unwrap();
        put(&exe, "new");
        let v = |s| Version::parse(s).unwrap();
        let inside = |s: &'static str| move |_: &Path| Version::parse(s);
        let now = |inner| step(&exe, v("0.5.0"), inside(inner));
        assert_eq!(now(""), Step::Stay);
        put(&root.join("desktop.ini"), "");
        assert_eq!(now(""), Step::Stay);
        // Рядом появились чужие файлы.
        put(&root.join("photo.jpg"), "");
        let (nest, to) = (root.join(FOLDER), root.join(FOLDER).join(NAME));
        assert_eq!(now(""), Step::Move(to.clone()));
        // Чужая папка с таким же именем, а потом пустая и наша без программы.
        std::fs::create_dir(&nest).unwrap();
        assert_eq!(now(""), Step::Move(to.clone()));
        put(&nest.join("letter.txt"), "");
        assert_eq!(now(""), Step::Stay);
        put(&nest.join("config.json"), "{}");
        assert_eq!(now(""), Step::Move(to.clone()));
        // В папке уже есть программа.
        put(&to, "old");
        assert_eq!(now("0.4.0"), Step::Replace(to.clone(), v("0.4.0")));
        assert_eq!(now("0.5.0"), Step::Open(to.clone()));
        assert_eq!(now("0.6.0"), Step::Open(to.clone()));
        assert_eq!(now(""), Step::Stay);
        go(&exe, &to).unwrap();
        assert!(!exe.exists() && nest.join("config.json").exists());
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        // Из своей папки никуда не переезжает, и там, где уже есть настройки, тоже.
        std::fs::remove_file(nest.join("config.json")).unwrap();
        assert_eq!(step(&to, v("0.5.0"), inside("")), Step::Stay);
        put(&exe, "again");
        put(&root.join("config.json"), "{}");
        assert_eq!(now("0.4.0"), Step::Stay);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folder_is_created_with_the_program_inside() {
        let root = std::env::temp_dir().join(format!("supersnipping-nest2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let to = root.join(FOLDER).join(NAME);
        // Перемещать нечего: пустая папка не остаётся.
        assert!(go(&root.join("none.exe"), &to).is_err());
        assert!(!root.join(FOLDER).exists());
        std::fs::write(root.join("a.exe"), "x").unwrap();
        go(&root.join("a.exe"), &to).unwrap();
        assert!(to.exists() && !root.join("a.exe").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
