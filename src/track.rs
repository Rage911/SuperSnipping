//! Слежение за элементом на записи экрана, чтобы стрелка двигалась вместе с ним.
//!
//! На экране один и тот же элемент из кадра в кадр выглядит одинаково, поэтому достаточно
//! запомнить небольшой узор под стрелкой и искать его: сначала рядом с прежним местом,
//! а если там нет, то по всему кадру.

use crate::clip::{Clip, Reader};
use crate::edit::{Mark, Tool};
use crate::shot::Shot;
use crate::util::{intersect, rect, rh, rw};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Foundation::RECT;

/// Сторона узора и как далеко элемент успевает уйти за один кадр.
const SIDE: i32 = 32;
const NEAR: i32 = 48;
/// Средняя разница яркости, при которой это ещё тот же элемент.
const SAME: f32 = 14.0;

/// Сдвиги элемента относительно места, где его отметили. `None`, если его не видно.
pub struct Track(Vec<(Duration, Option<(i32, i32)>)>);

impl Track {
    pub fn at(&self, t: Duration) -> Option<(i32, i32)> {
        let i = self.0.partition_point(|p| p.0 <= t);
        self.0.get(i.saturating_sub(1)).and_then(|p| p.1)
    }

    #[cfg(test)]
    pub fn line(points: impl Iterator<Item = (Duration, (i32, i32))>) -> Track {
        Track(points.map(|(t, p)| (t, Some(p))).collect())
    }

    fn seen(&self) -> usize {
        self.0.iter().filter(|p| p.1.is_some()).count()
    }
}

struct Gray {
    w: i32,
    h: i32,
    px: Vec<u8>,
}

impl Gray {
    fn new(s: &Shot) -> Gray {
        let px =
            s.px.chunks_exact(4)
                .map(|p| ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8)
                .collect();
        Gray { w: s.w, h: s.h, px }
    }

    fn at(&self, x: i32, y: i32) -> i32 {
        self.px[(y * self.w + x) as usize] as i32
    }

    /// Насколько хорошо за это место можно зацепиться: нужны перепады и по ширине, и по высоте,
    /// иначе узор «скользит» вдоль ровной линии.
    fn grip(&self, r: &RECT) -> f32 {
        let (mut gx, mut gy) = (0, 0);
        for y in r.top..r.bottom - 1 {
            for x in r.left..r.right - 1 {
                gx += (self.at(x + 1, y) - self.at(x, y)).abs();
                gy += (self.at(x, y + 1) - self.at(x, y)).abs();
            }
        }
        gx.min(gy) as f32 / (rw(r) * rh(r)) as f32
    }
}

/// Узор элемента.
struct Pattern {
    w: i32,
    h: i32,
    px: Vec<u8>,
    /// Точки, по которым несовпадение видно быстрее всего.
    probes: Vec<(i32, i32, u8)>,
}

impl Pattern {
    fn cut(g: &Gray, r: &RECT) -> Pattern {
        let (w, h) = (rw(r), rh(r));
        let mut px = Vec::with_capacity((w * h) as usize);
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                px.push(g.at(x, y) as u8);
            }
        }
        let mean = px.iter().map(|&v| v as i32).sum::<i32>() / px.len() as i32;
        // Берём самые заметные точки, но не соседние: по одной из каждой клетки 4 на 4.
        let mut probes = Vec::new();
        for cy in 0..h / 4 {
            for cx in 0..w / 4 {
                let best = (0..16)
                    .map(|i| (cx * 4 + i % 4, cy * 4 + i / 4))
                    .max_by_key(|&(x, y)| (px[(y * w + x) as usize] as i32 - mean).abs());
                if let Some((x, y)) = best {
                    probes.push((x, y, px[(y * w + x) as usize]));
                }
            }
        }
        probes.sort_by_key(|p| -(p.2 as i32 - mean).abs());
        probes.truncate(16);
        Pattern { w, h, px, probes }
    }

    /// Средняя разница с местом кадра. `None`, если уже ясно, что хуже `best`.
    fn differs(&self, g: &Gray, x: i32, y: i32, best: f32) -> Option<f32> {
        let mut quick = 0;
        for (i, &(px, py, v)) in self.probes.iter().enumerate() {
            quick += (g.at(x + px, y + py) - v as i32).abs();
            if i == 3 && quick > 4 * 60 {
                return None;
            }
        }
        if quick as f32 > self.probes.len() as f32 * SAME * 3.0 {
            return None;
        }
        let cap = (best * self.px.len() as f32) as i32;
        let mut sum = 0;
        for (row, line) in self.px.chunks_exact(self.w as usize).enumerate() {
            let a = ((y + row as i32) * g.w + x) as usize;
            let there = &g.px[a..a + self.w as usize];
            sum += line
                .iter()
                .zip(there)
                .map(|(a, b)| a.abs_diff(*b) as i32)
                .sum::<i32>();
            if sum > cap {
                return None;
            }
        }
        Some(sum as f32 / self.px.len() as f32)
    }

    /// Лучшее место внутри `area`; из одинаковых ближайшее к `from`.
    fn find(&self, g: &Gray, area: &RECT, from: (i32, i32)) -> Option<((i32, i32), f32)> {
        let free = rect(0, 0, g.w - self.w + 1, g.h - self.h + 1);
        let r = intersect(area, &free)?;
        let mut best: Option<((i32, i32), f32)> = None;
        let far = |p: (i32, i32)| (p.0 - from.0).pow(2) + (p.1 - from.1).pow(2);
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let now = best.map_or(SAME, |b| b.1);
                let Some(d) = self.differs(g, x, y, now) else {
                    continue;
                };
                let closer = best.is_none_or(|(p, e)| d < e - 0.5 || far((x, y)) < far(p));
                if closer {
                    best = Some(((x, y), d));
                }
            }
        }
        best
    }
}

/// Выбирает под пометкой место, за которое можно зацепиться. У стрелки `end` это конец:
/// 0 хвост, 1 остриё.
fn choose(g: &Gray, m: &Mark, end: usize) -> Option<RECT> {
    let all = rect(0, 0, g.w, g.h);
    let (a, b) = m.ends();
    let side = SIDE.min(g.w).min(g.h);
    // Стрелка указывает на элемент остриём, поэтому смотрим на острие и чуть дальше по её ходу.
    // У остальных фигур элемент внутри.
    let (cx, cy, reach) = if m.tool == Tool::Arrow && end == 0 {
        (a.0, a.1, side * 3 / 4)
    } else if m.tool == Tool::Arrow {
        let len = (b.0 - a.0).hypot(b.1 - a.1).max(1.0);
        let k = side as f32 * 0.35 / len;
        (b.0 + (b.0 - a.0) * k, b.1 + (b.1 - a.1) * k, side * 3 / 4)
    } else {
        let r = m.frame();
        let c = (
            (r.left + r.right) as f32 / 2.0,
            (r.top + r.bottom) as f32 / 2.0,
        );
        (c.0, c.1, (rw(&r).max(rh(&r)) / 2).max(side / 2))
    };
    let mut best: Option<(RECT, f32)> = None;
    for dy in (-reach..=reach).step_by(6) {
        for dx in (-reach..=reach).step_by(6) {
            let r = rect(
                cx as i32 + dx - side / 2,
                cy as i32 + dy - side / 2,
                side,
                side,
            );
            if intersect(&r, &all) != Some(r) {
                continue;
            }
            // Чем дальше от указанного места, тем заметнее должен быть узор.
            let away = (dx as f32).hypot(dy as f32) / reach.max(1) as f32;
            let score = g.grip(&r) * (1.0 - away * 0.6);
            if g.grip(&r) >= 1.5 && best.as_ref().is_none_or(|b| score > b.1) {
                best = Some((r, score));
            }
        }
    }
    best.map(|b| b.0)
}

/// Находит путь элемента под концом `end` пометки, как она видна в момент `at`.
/// `None`, если зацепиться не за что или работу отменили.
pub fn follow(
    clip: &Arc<Clip>,
    mark: &Mark,
    end: usize,
    at: Duration,
    cancel: &AtomicBool,
) -> Result<Option<Track>, String> {
    let mut reader = Reader::open(clip.clone())?;
    reader.seek(at)?;
    let g = Gray::new(reader.frame());
    let Some(home) = choose(&g, mark, end) else {
        return Ok(None);
    };
    let first = Pattern::cut(&g, &home);
    // Вид элемента может немного меняться, поэтому помним и то, как он выглядел недавно.
    let mut recent: Option<Pattern> = None;
    let mut last = (home.left, home.top);
    let mut lost = 0u32;
    let mut path = Vec::new();
    drop(reader);
    let mut reader = Reader::open(clip.clone())?;
    while let Some(t) = reader.next()? {
        if cancel.load(Relaxed) {
            return Ok(None);
        }
        let g = Gray::new(reader.frame());
        let near = rect(last.0 - NEAR, last.1 - NEAR, 2 * NEAR + 1, 2 * NEAR + 1);
        let mut hit = first.find(&g, &near, last);
        if hit.is_none() && lost == 0 {
            hit = recent.as_ref().and_then(|p| p.find(&g, &near, last));
        }
        // Поиск по всему кадру дороже, поэтому пока элемента нет, ищем через раз.
        if hit.is_none() && lost.is_multiple_of(3) {
            hit = first.find(&g, &rect(0, 0, g.w, g.h), last);
        }
        match hit {
            Some((p, _)) => {
                last = p;
                lost = 0;
                recent = Some(Pattern::cut(&g, &rect(p.0, p.1, first.w, first.h)));
            }
            None => lost += 1,
        }
        path.push((t, hit.map(|(p, _)| (p.0 - home.left, p.1 - home.top))));
    }
    let track = Track(path);
    Ok((track.seen() > 0).then_some(track))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::{clip, picture};

    fn arrow_to(x: f32, y: f32) -> Mark {
        let mut m = Mark::new(Tool::Arrow, 0, 1.0, false, (x + 60.0, y - 30.0));
        m.extend((x, y), false);
        m
    }

    #[test]
    fn follows_a_moving_element_both_ways() {
        let c = clip("track.tmp", 30);
        // Отмечаем элемент на 15-м кадре: он в точке (80, 70), середина на 15 дальше.
        let at = Duration::from_millis(1500);
        let m = arrow_to(100.0, 80.0);
        let t = follow(&c, &m, 1, at, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        for i in 0..30i32 {
            let want = ((i - 15) * 4, (i - 15) * 2);
            let got = t.at(Duration::from_millis(100 * i as u64 + 10));
            assert_eq!(got, Some(want), "frame {i}");
        }
    }

    #[test]
    fn flat_background_gives_nothing_to_hold() {
        let c = clip("flat.tmp", 4);
        let m = arrow_to(200.0, 20.0);
        let got = follow(&c, &m, 1, Duration::ZERO, &AtomicBool::new(false)).unwrap();
        assert!(got.is_none());
    }

    #[test]
    fn hides_when_the_element_disappears() {
        let path = crate::clip::tests::temp("lost.tmp");
        let mut s = crate::clip::StoreWriter::new(path, 240, 160).unwrap();
        for i in 0..12i32 {
            // В середине элемент закрыт.
            let mut p = picture(i);
            if (4..8).contains(&i) {
                p = Shot::new(240, 160, [60, 62, 50, 255].repeat(240 * 160));
            }
            s.add(p, Duration::from_millis(100) * i as u32).unwrap();
        }
        let len = Duration::from_millis(1200);
        let c = Arc::new(Clip::frames(s.finish().unwrap(), len, picture(0)));
        let m = arrow_to(35.0, 55.0);
        let t = follow(&c, &m, 1, Duration::ZERO, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        assert_eq!(t.at(Duration::from_millis(310)), Some((12, 6)));
        assert_eq!(t.at(Duration::from_millis(610)), None);
        assert_eq!(t.at(Duration::from_millis(1110)), Some((44, 22)));
    }
}
