//! Пометки на снимке: стрелка, прямоугольник, овал, карандаш, маркер.

use crate::draw::{Color, Pix, arrow_bounds, bounds, neon_pad, oval_points};
use crate::shot::Shot;
use crate::track::Track;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Foundation::RECT;

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Arrow,
    Rect,
    Oval,
    Pen,
    Marker,
}

impl Tool {
    fn freehand(self) -> bool {
        matches!(self, Tool::Pen | Tool::Marker)
    }
}

/// Одна пометка. Для стрелки, прямоугольника и овала нужны первая и последняя точки.
#[derive(Clone)]
pub struct Mark {
    pub tool: Tool,
    pub color: Color,
    pub scale: f32,
    /// Линия светится. На маркер не действует.
    pub neon: bool,
    /// По номеру пометку находят, когда для неё готов путь элемента.
    pub id: u64,
    /// Пути элементов, к которым прилипли начало и конец. У стрелки это хвост и остриё.
    pub stuck: [Option<Arc<Track>>; 2],
    /// Во сколько раз пометка уменьшена вместе со снимком: пути записаны в его точках.
    zoom: (f32, f32),
    pts: Vec<(f32, f32)>,
}

impl Mark {
    pub fn new(tool: Tool, color: Color, scale: f32, neon: bool, at: (f32, f32)) -> Mark {
        static LAST: AtomicU64 = AtomicU64::new(0);
        Mark {
            tool,
            color,
            scale,
            neon: neon && tool != Tool::Marker,
            id: LAST.fetch_add(1, Relaxed),
            stuck: [None, None],
            zoom: (1.0, 1.0),
            pts: vec![at],
        }
    }

    /// Продолжает пометку. С `straight` линии идут ровно, а рамка и овал становятся
    /// квадратом и кругом.
    pub fn extend(&mut self, mut to: (f32, f32), straight: bool) {
        let a = self.pts[0];
        if straight {
            let (dx, dy) = (to.0 - a.0, to.1 - a.1);
            to = match self.tool {
                Tool::Marker | Tool::Pen if dx.abs() >= dy.abs() => (to.0, a.1),
                Tool::Marker | Tool::Pen => (a.0, to.1),
                Tool::Rect | Tool::Oval => {
                    let d = dx.abs().max(dy.abs());
                    (a.0 + d.copysign(dx), a.1 + d.copysign(dy))
                }
                Tool::Arrow => {
                    // Ближайший угол, кратный 45 градусам.
                    let step = std::f32::consts::FRAC_PI_4;
                    let angle = (dy.atan2(dx) / step).round() * step;
                    let len = dx.hypot(dy);
                    (a.0 + len * angle.cos(), a.1 + len * angle.sin())
                }
            };
        }
        if self.tool.freehand() && !straight {
            let last = *self.pts.last().unwrap();
            if (to.0 - last.0).hypot(to.1 - last.1) >= 1.5 {
                self.pts.push(to);
            }
        } else {
            self.pts.truncate(1);
            self.pts.push(to);
        }
    }

    fn width(&self) -> f32 {
        self.scale
            * match self.tool {
                Tool::Arrow => 4.0,
                Tool::Rect | Tool::Oval | Tool::Pen => 3.0,
                Tool::Marker => 20.0,
            }
    }

    fn end(&self) -> (f32, f32) {
        *self.pts.last().unwrap()
    }

    /// Щелчок без движения стрелкой или рамкой ничего не рисует.
    pub fn visible(&self) -> bool {
        let (a, b) = (self.pts[0], self.end());
        self.tool.freehand() || (a.0 - b.0).hypot(a.1 - b.1) >= 4.0
    }

    pub fn bounds(&self) -> RECT {
        if self.neon {
            // У неоновой стрелки «усы» шире, чем у обычной.
            let head = if self.tool == Tool::Arrow { 3.5 } else { 0.0 };
            return bounds(
                &self.pts,
                neon_pad(self.width()) + head * self.width() + 1.0,
            );
        }
        match self.tool {
            Tool::Arrow => arrow_bounds(self.pts[0], self.end(), self.width()),
            _ => bounds(&self.pts, self.width() + 2.0),
        }
    }

    /// Та же пометка на уменьшенном снимке. По ширине и высоте доли чуть разные из-за округления.
    pub fn scaled(&self, kx: f32, ky: f32) -> Mark {
        Mark {
            scale: self.scale * kx.max(ky),
            zoom: (self.zoom.0 * kx, self.zoom.1 * ky),
            pts: self.pts.iter().map(|p| (p.0 * kx, p.1 * ky)).collect(),
            ..self.clone()
        }
    }

    /// Начало и конец.
    pub fn ends(&self) -> ((f32, f32), (f32, f32)) {
        (self.pts[0], self.end())
    }

    /// Прямоугольник, натянутый на все точки, без толщины линий.
    pub fn frame(&self) -> RECT {
        bounds(&self.pts, 0.0)
    }

    /// Пометка в момент `t` записи: прилипшие концы сдвинуты за своими элементами.
    /// `None`, если элемента в этот момент не видно.
    pub fn at(&self, t: Duration) -> Option<Mark> {
        if self.stuck.iter().all(Option::is_none) {
            return Some(self.clone());
        }
        let shift = |s: &Option<Arc<Track>>| match s {
            None => Some((0.0, 0.0)),
            Some(s) => {
                let (x, y) = s.at(t)?;
                Some((x as f32 * self.zoom.0, y as f32 * self.zoom.1))
            }
        };
        let (a, b) = (shift(&self.stuck[0])?, shift(&self.stuck[1])?);
        let mut m = self.clone();
        let last = m.pts.len() - 1;
        for (i, p) in m.pts.iter_mut().enumerate() {
            // Промежуточные точки линии от руки идут за её концом.
            let d = if i == 0 && last > 0 { a } else { b };
            *p = (p.0 + d.0, p.1 + d.1);
        }
        Some(m)
    }

    /// Меняет то, за чем следует конец `end` (0 хвост, 1 остриё), не сдвигая его с места,
    /// где он виден в момент `now`. Другие фигуры прилипают и отлипают целиком.
    /// `false`, если пометки в этот момент не видно.
    pub fn stick(&mut self, end: usize, now: Duration, to: Option<Arc<Track>>) -> bool {
        let Some(seen) = self.at(now) else {
            return false;
        };
        let (x, y) = match &to {
            None => (0, 0),
            Some(t) => match t.at(now) {
                Some(p) => p,
                None => return false,
            },
        };
        let whole = self.tool != Tool::Arrow;
        let last = self.pts.len() - 1;
        for (i, p) in self.pts.iter_mut().enumerate() {
            if whole || i == end * last {
                let s = seen.pts[i];
                *p = (s.0 - x as f32, s.1 - y as f32);
            }
        }
        if whole {
            self.stuck = [to.clone(), to];
        } else {
            self.stuck[end] = to;
        }
        true
    }

    /// Точки, щелчком по которым конец прилипает к элементу или остаётся на месте:
    /// номер конца, место и прилип ли он.
    pub fn dots(&self) -> Vec<(usize, (f32, f32), bool)> {
        if self.tool == Tool::Arrow {
            let (a, b) = self.ends();
            return vec![
                (0, a, self.stuck[0].is_some()),
                (1, b, self.stuck[1].is_some()),
            ];
        }
        let f = self.frame();
        let mid = (
            (f.left + f.right) as f32 / 2.0,
            (f.top + f.bottom) as f32 / 2.0,
        );
        vec![(1, mid, self.stuck[1].is_some())]
    }

    /// Недорисованная пометка: доля `part` от 0 до 1 её длины.
    pub fn partial(&self, part: f32) -> Mark {
        if part >= 1.0 {
            return self.clone();
        }
        let (a, b) = (self.pts[0], self.end());
        let line = match self.tool {
            Tool::Arrow => {
                let to = (a.0 + (b.0 - a.0) * part, a.1 + (b.1 - a.1) * part);
                return Mark {
                    pts: vec![a, to],
                    ..self.clone()
                };
            }
            Tool::Pen | Tool::Marker => return self.along(&self.pts, self.tool, part),
            Tool::Rect => vec![a, (b.0, a.1), b, (a.0, b.1), a],
            Tool::Oval => oval_points(&bounds(&[a, b], 0.0)),
        };
        self.along(&line, Tool::Pen, part)
    }

    /// Начало ломаной длиной `part` от всей её длины.
    fn along(&self, line: &[(f32, f32)], tool: Tool, part: f32) -> Mark {
        let step = |w: &[(f32, f32)]| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        let mut left = line.windows(2).map(step).sum::<f32>() * part;
        let mut pts = vec![line[0]];
        for w in line.windows(2) {
            let d = step(w);
            if d >= left {
                let k = if d > 0.0 { left / d } else { 0.0 };
                pts.push((
                    w[0].0 + (w[1].0 - w[0].0) * k,
                    w[0].1 + (w[1].1 - w[0].1) * k,
                ));
                break;
            }
            left -= d;
            pts.push(w[1]);
        }
        Mark {
            tool,
            pts,
            ..self.clone()
        }
    }

    /// Рисует пометку с яркостью `power` от 0 до 1.
    pub fn draw_lit(&self, p: &mut Pix, power: f32) {
        let all = crate::util::rect(0, 0, p.w, p.h);
        let area = crate::util::intersect(&self.bounds(), &all).filter(|_| power < 1.0);
        let Some(r) = area else {
            return self.draw(p);
        };
        let w = p.w;
        let row = |y: i32| (((y * w + r.left) * 4) as usize)..(((y * w + r.right) * 4) as usize);
        let before: Vec<u8> = (r.top..r.bottom)
            .flat_map(|y| p.px[row(y)].to_vec())
            .collect();
        self.draw(p);
        let n = row(0).len();
        for (y, old) in (r.top..r.bottom).zip(before.chunks_exact(n)) {
            for (new, &old) in p.px[row(y)].iter_mut().zip(old) {
                *new = (old as f32 + (*new as f32 - old as f32) * power + 0.5) as u8;
            }
        }
    }

    pub fn draw(&self, p: &mut Pix) {
        if !self.visible() {
            return;
        }
        let (w, c) = (self.width(), self.color);
        let frame = bounds(&[self.pts[0], self.end()], 0.0);
        if self.neon {
            return match self.tool {
                Tool::Arrow => p.neon_arrow(self.pts[0], self.end(), w, c),
                Tool::Rect => p.neon_frame(&frame, 6.0 * self.scale, w, c),
                Tool::Oval => p.neon_oval(&frame, w, c),
                Tool::Pen | Tool::Marker => p.neon_pen(&self.pts, w, c),
            };
        }
        match self.tool {
            Tool::Arrow => p.arrow(self.pts[0], self.end(), self.width(), self.color),
            Tool::Rect => p.round_frame(
                &bounds(&[self.pts[0], self.end()], 0.0),
                4.0 * self.scale,
                self.width(),
                self.color,
            ),
            Tool::Oval => p.oval(
                &bounds(&[self.pts[0], self.end()], 0.0),
                self.width(),
                self.color,
            ),
            Tool::Pen => p.pen(&self.pts, self.width(), self.color),
            Tool::Marker => p.marker(&self.pts, self.width(), self.color),
        }
    }
}

pub fn compose(shot: &Shot, marks: &[Mark]) -> Shot {
    let mut s = shot.clone();
    let mut p = Pix {
        px: &mut s.px,
        w: s.w,
        h: s.h,
    };
    for m in marks {
        m.draw(&mut p);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_stays_inside_reported_bounds() {
        let blank = Shot::new(200, 150, vec![255; 200 * 150 * 4]);
        let tools = [Tool::Arrow, Tool::Rect, Tool::Oval, Tool::Pen, Tool::Marker];
        for (tool, neon) in tools.into_iter().flat_map(|t| [(t, false), (t, true)]) {
            for to in [(160.0, 110.0), (52.0, 48.0), (60.0, 120.0), (55.0, 41.0)] {
                let mut m = Mark::new(tool, 0x204060, 1.5, neon, (50.0, 40.0));
                m.extend(to, false);
                let b = m.bounds();
                let s = compose(&blank, &[m]);
                let mut painted = 0;
                for y in 0..150 {
                    for x in 0..200 {
                        let i = ((y * 200 + x) * 4) as usize;
                        if s.px[i..i + 3] != [255, 255, 255] {
                            painted += 1;
                            assert!(crate::util::inside(&b, x, y), "{tool:?} {to:?} {x},{y}");
                        }
                    }
                }
                assert!(painted > 0, "{tool:?} {to:?}");
            }
        }
    }

    #[test]
    fn arrow_moves_whole_or_turns_around_its_tail() {
        let ms = Duration::from_millis;
        // Элемент каждые 100 мс уходит на (10, 5).
        let path = |n: i32| {
            Arc::new(Track::line(
                (0..n).map(|i| (ms(100 * i as u64), (i * 10, i * 5))),
            ))
        };
        let mut m = Mark::new(Tool::Arrow, 0, 1.0, false, (10.0, 10.0));
        m.extend((60.0, 40.0), false);
        let t = path(10);
        assert!(m.stick(1, ms(0), Some(t.clone())));
        // Прилипло только остриё: хвост стоит как ось.
        assert_eq!(m.at(ms(300)).unwrap().ends(), ((10.0, 10.0), (90.0, 55.0)));
        // Прилип и хвост: теперь стрелка идёт целиком, а в этот момент не прыгает.
        assert!(m.stick(0, ms(300), Some(t.clone())));
        assert_eq!(m.at(ms(300)).unwrap().ends(), ((10.0, 10.0), (90.0, 55.0)));
        assert_eq!(m.at(ms(500)).unwrap().ends(), ((30.0, 20.0), (110.0, 65.0)));
        // Отлипшее остриё остаётся там, где его видели.
        assert!(m.stick(1, ms(500), None));
        assert_eq!(m.at(ms(0)).unwrap().ends(), ((-20.0, -5.0), (110.0, 65.0)));
    }

    #[test]
    fn shift_makes_shapes_straight() {
        let mut m = Mark::new(Tool::Marker, 0, 1.0, false, (10.0, 10.0));
        m.extend((100.0, 14.0), true);
        assert_eq!(m.end(), (100.0, 10.0));
        let mut r = Mark::new(Tool::Rect, 0, 1.0, false, (10.0, 10.0));
        r.extend((30.0, -5.0), true);
        assert_eq!(r.end(), (30.0, -10.0));
    }

    #[test]
    fn a_click_draws_no_arrow() {
        let mut m = Mark::new(Tool::Arrow, 0, 1.0, false, (10.0, 10.0));
        m.extend((11.0, 10.0), false);
        assert!(!m.visible());
    }
}
