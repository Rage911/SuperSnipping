//! Анимация рисунка на неподвижном снимке: линии прорисовываются одна за другой и мерцают,
//! как неоновая вывеска.

use crate::clip::{Attempt, Shared, fit_gif, too_big};
use crate::draw::Pix;
use crate::edit::Mark;
use crate::record::GifOut;
use crate::shot::Shot;
use crate::util::{NewFile, rect, union};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::RECT;

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    /// Линии прорисовываются и замирают.
    Appear,
    /// Готовый рисунок мерцает.
    Flicker,
    Both,
}

const FPS: u32 = 20;
/// Сколько прорисовывается одна линия.
const STROKE: f32 = 0.6;
const HOLD: f32 = 1.6;

/// Яркость по шагам в 80 мс: ровный свет с короткими провалами. Начинается и кончается
/// полной яркостью, поэтому повтор не заметен.
const LIGHT: [f32; 30] = [
    1.0, 1.0, 1.0, 0.3, 0.9, 0.2, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.75, 1.0, 1.0, 1.0, 1.0, 0.4, 1.0,
    0.55, 0.15, 0.95, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
];
const LIGHT_STEP: f32 = 0.08;

/// Рисунок во времени: пометки, их движение за элементами и эффект.
pub struct Scene {
    marks: Vec<Mark>,
    /// `None`: линии просто стоят на своих местах.
    style: Option<Style>,
    any_neon: bool,
}

impl Scene {
    #[cfg(test)]
    pub fn steady(marks: Vec<Mark>) -> Scene {
        Scene::new(marks, None)
    }

    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    /// Меняется ли рисунок сам, даже если запись под ним стоит.
    pub fn changes(&self) -> bool {
        self.style.is_some() && !self.is_empty()
    }

    pub fn scaled(&self, kx: f32, ky: f32) -> Scene {
        Scene::new(
            self.marks.iter().map(|m| m.scaled(kx, ky)).collect(),
            self.style,
        )
    }

    pub fn new(marks: Vec<Mark>, style: Option<Style>) -> Scene {
        let any_neon = marks.iter().any(|m| m.neon);
        Scene {
            marks,
            style,
            any_neon,
        }
    }

    fn drawing_time(&self) -> f32 {
        match self.style {
            None | Some(Style::Flicker) => 0.0,
            _ => self.marks.len() as f32 * STROKE,
        }
    }

    pub fn length(&self) -> Duration {
        let rest = if matches!(self.style, None | Some(Style::Appear)) {
            HOLD
        } else {
            LIGHT.len() as f32 * LIGHT_STEP
        };
        Duration::from_secs_f32(self.drawing_time() + rest)
    }

    /// Прямоугольник, за пределами которого кадры не отличаются.
    pub fn bounds(&self) -> RECT {
        self.marks
            .iter()
            .fold(RECT::default(), |r, m| union(&r, &m.bounds()))
    }

    /// Рисует кадр поверх чистого снимка.
    pub fn draw(&self, at: Duration, p: &mut Pix) {
        let t = at.as_secs_f32();
        let after = t - self.drawing_time();
        for (i, m) in self.marks.iter().enumerate() {
            let Some(m) = m.at(at) else {
                continue;
            };
            if after < 0.0 {
                let part = ((t - i as f32 * STROKE) / STROKE).clamp(0.0, 1.0);
                if part > 0.0 {
                    // Начинаем и заканчиваем плавно.
                    m.partial(part * part * (3.0 - 2.0 * part)).draw(p);
                }
                continue;
            }
            // Если неоновых линий нет, мерцают все; иначе только они.
            let steady =
                matches!(self.style, None | Some(Style::Appear)) || (self.any_neon && !m.neon);
            let power = if steady { 1.0 } else { light(i, after) };
            m.draw_lit(p, power);
        }
    }
}

/// Яркость линии номер `i`. Соседние линии мерцают не в такт.
fn light(i: usize, t: f32) -> f32 {
    // Запись может быть длиннее одного круга мерцания.
    let step = (t / LIGHT_STEP) as usize % LIGHT.len();
    let edge = 3;
    if step < edge || step + edge >= LIGHT.len() {
        return 1.0;
    }
    let inner = LIGHT.len() - 2 * edge;
    LIGHT[edge + (step - edge + i * 7) % inner]
}

/// Записывает GIF. Работает в фоновом потоке. Если в `slot` уже есть файл этого рисунка,
/// пишет поверх него. `None` значит, что рисунок успели изменить и файл больше не нужен.
pub fn write(
    shot: &Shot,
    marks: &[Mark],
    style: Style,
    name: NewFile,
    limit: Option<usize>,
    slot: &OnceLock<PathBuf>,
    cancel: &AtomicBool,
) -> Result<Option<(PathBuf, Option<i32>)>, String> {
    let scene = Scene::new(marks.to_vec(), Some(style));
    // Готовим файл в памяти: прерванная работа не оставит на диске обрывок.
    let encode = |side, limit| {
        let small = shot.fit(side);
        let (kx, ky) = (
            small.w as f32 / shot.w as f32,
            small.h as f32 / shot.h as f32,
        );
        encode(&small, &scene.scaled(kx, ky), limit, cancel)
    };
    let Some((data, side)) = fit_gif(shot.w.max(shot.h), limit, encode)? else {
        return Ok(None);
    };
    let path = place(name, slot, cancel, |path| {
        std::fs::write(path, &data).map_err(|e| e.to_string())
    })?;
    Ok(path.map(|p| (p, side)))
}

/// Пишет готовый файл: поверх прежнего варианта из `slot` или под новым именем.
pub fn place(
    name: NewFile,
    slot: &OnceLock<PathBuf>,
    cancel: &AtomicBool,
    write: impl Fn(&Path) -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    // Старый и новый вариант одного рисунка не должны писаться одновременно.
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = WRITING.lock().unwrap();
    if cancel.load(Relaxed) {
        return Ok(None);
    }
    if let Some(path) = slot.get() {
        write(path)?;
        return Ok(Some(path.clone()));
    }
    let path = name.create().map_err(|e| e.to_string())?;
    write(&path).inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })?;
    let _ = slot.set(path.clone());
    Ok(Some(path))
}

fn encode(
    clean: &Shot,
    scene: &Scene,
    limit: Option<usize>,
    cancel: &AtomicBool,
) -> Result<Attempt, String> {
    let buf = Shared::default();
    let mut out = GifOut::new(buf.clone(), clean.w, clean.h)?;
    let frames = (scene.length().as_secs_f32() * FPS as f32).round() as u32;
    let mut frame = clean.clone();
    let area = crate::util::intersect(&scene.bounds(), &rect(0, 0, clean.w, clean.h));
    for i in 0..frames {
        if cancel.load(Relaxed) {
            return Ok(Attempt::Cancelled);
        }
        let at = Duration::from_secs(1) * i / FPS;
        if let Some(a) = &area {
            frame.copy_part(clean, a);
        }
        let (w, h) = (frame.w, frame.h);
        scene.draw(
            at,
            &mut Pix {
                px: &mut frame.px,
                w,
                h,
            },
        );
        out.add(frame.clone(), at)?;
        let done = (i + 1) as f64 / frames as f64;
        if let Some(size) = too_big(buf.len(), done, limit) {
            return Ok(Attempt::TooBig(size));
        }
    }
    out.flush(Duration::from_secs(1) * frames / FPS)?;
    drop(out);
    Ok(match limit {
        Some(l) if buf.len() > l => Attempt::TooBig(buf.len()),
        _ => Attempt::Fits(buf.take()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Tool;

    fn scene(style: Style) -> Scene {
        let mut a = Mark::new(Tool::Arrow, 0x00e5ff, 1.0, true, (20.0, 80.0));
        a.extend((140.0, 30.0), false);
        let mut b = Mark::new(Tool::Oval, 0xe81123, 1.0, false, (90.0, 20.0));
        b.extend((180.0, 100.0), false);
        Scene::new(vec![a, b], Some(style))
    }

    fn frame(s: &Scene, ms: u64) -> Shot {
        let mut f = Shot::new(200, 120, [40, 40, 40, 255].repeat(200 * 120));
        s.draw(
            Duration::from_millis(ms),
            &mut Pix {
                px: &mut f.px,
                w: 200,
                h: 120,
            },
        );
        f
    }

    #[test]
    fn lines_appear_one_after_another() {
        let s = scene(Style::Appear);
        let blank = Shot::new(200, 120, [40, 40, 40, 255].repeat(200 * 120));
        assert!(frame(&s, 0).px == blank.px);
        let painted = |f: &Shot| f.px.iter().zip(&blank.px).filter(|(a, b)| a != b).count();
        let n = [150, 300, 550, 900, 1150].map(|ms| painted(&frame(&s, ms)));
        assert!(n.windows(2).all(|w| w[0] < w[1]), "{n:?}");
        // После прорисовки картинка неподвижна.
        assert!(frame(&s, 1300).px == frame(&s, 2700).px);
    }

    #[test]
    fn flicker_starts_and_ends_at_full_brightness() {
        let s = scene(Style::Flicker);
        let end = s.length().as_millis() as u64 - 50;
        let full = frame(&s, 0);
        assert!(full.px == frame(&s, end).px);
        let dips = (0..end / 50)
            .filter(|i| frame(&s, i * 50).px != full.px)
            .count();
        assert!(dips >= 5, "{dips}");
        // Обычный овал рядом с неоновой стрелкой не мерцает.
        let i = ((60 * 200 + 180) * 4) as usize;
        for ms in (0..end).step_by(50) {
            assert_eq!(frame(&s, ms).px[i..i + 3], full.px[i..i + 3]);
        }
    }

    #[test]
    fn a_changed_drawing_replaces_its_file_and_cancelled_work_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("supersnipping-gif-{}", std::process::id()));
        let shot = Shot::new(200, 120, [40, 40, 40, 255].repeat(200 * 120));
        let marks = scene(Style::Appear).marks;
        let slot = OnceLock::new();
        let run = |n: usize, stop: bool| {
            let name = NewFile {
                dir: dir.clone(),
                base: "Анимация".into(),
                ext: "gif",
            };
            let cancel = AtomicBool::new(stop);
            write(
                &shot,
                &marks[..n],
                Style::Appear,
                name,
                None,
                &slot,
                &cancel,
            )
            .unwrap()
            .map(|r| r.0)
        };
        assert_eq!(run(1, true), None);
        assert!(!dir.exists());
        let first = run(1, false).unwrap();
        let before = std::fs::read(&first).unwrap();
        assert_eq!(run(2, false).as_ref(), Some(&first));
        assert!(std::fs::read(&first).unwrap() != before);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gif_opens_and_lasts_as_long_as_the_scene() {
        let clean = Shot::new(200, 120, [40, 40, 40, 255].repeat(200 * 120));
        for style in [Style::Appear, Style::Flicker, Style::Both] {
            let s = scene(style);
            let made = encode(&clean, &s, None, &AtomicBool::new(false)).unwrap();
            let Attempt::Fits(buf) = made else {
                panic!("no limit was set")
            };
            let mut d = gif::DecodeOptions::new().read_info(&buf[..]).unwrap();
            let (mut total, mut frames) = (0u32, 0);
            while let Some(f) = d.read_next_frame().unwrap() {
                total += f.delay as u32;
                frames += 1;
            }
            let want = s.length().as_millis() as i64 / 10;
            assert!(
                (total as i64 - want).abs() <= 5,
                "{style:?}: {total} vs {want}"
            );
            assert!(frames > 5, "{style:?}: {frames}");
        }
    }
}
