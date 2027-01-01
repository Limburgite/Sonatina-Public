//! Line icons, drawn from SVG path data on a 24-unit grid.
//!
//! Only the path commands the icons use are understood: M L H V C S A Z and
//! their relative forms.

use eframe::egui::{Color32, Mesh, Painter, Pos2, Shape, Stroke};
use std::f32::consts::{PI, TAU};
use std::sync::OnceLock;

type Path = (Vec<[f32; 2]>, bool);

pub struct Icon {
    d: &'static str,
    paths: OnceLock<Vec<Path>>,
}

impl Icon {
    pub const fn new(d: &'static str) -> Self {
        Icon { d, paths: OnceLock::new() }
    }

    fn paths(&self) -> &Vec<Path> {
        self.paths.get_or_init(|| parse(self.d))
    }

    fn place(points: &[[f32; 2]], centre: Pos2, size: f32) -> Vec<Pos2> {
        points.iter().map(|p| Pos2::new(centre.x + (p[0] - 12.0) / 24.0 * size, centre.y + (p[1] - 12.0) / 24.0 * size)).collect()
    }

    /// Outline only.
    pub fn stroke(&self, painter: &Painter, centre: Pos2, size: f32, colour: Color32, width: f32) {
        for (points, closed) in self.paths() {
            let placed = Self::place(points, centre, size);
            if placed.len() < 2 {
                continue;
            }
            let stroke = Stroke::new(width, colour);
            painter.add(if *closed { Shape::closed_line(placed, stroke) } else { Shape::line(placed, stroke) });
        }
    }

    /// Solid. Each sub-path is filled as a fan around its centroid, which is
    /// right for the convex and heart-like shapes used here.
    pub fn fill(&self, painter: &Painter, centre: Pos2, size: f32, colour: Color32) {
        for (points, _) in self.paths() {
            let placed = Self::place(points, centre, size);
            if placed.len() < 3 {
                continue;
            }
            let n = placed.len() as f32;
            let mid = Pos2::new(placed.iter().map(|p| p.x).sum::<f32>() / n, placed.iter().map(|p| p.y).sum::<f32>() / n);
            let mut mesh = Mesh::default();
            mesh.colored_vertex(mid, colour);
            for p in &placed {
                mesh.colored_vertex(*p, colour);
            }
            let count = placed.len() as u32;
            for i in 0..count {
                mesh.add_triangle(0, 1 + i, 1 + (i + 1) % count);
            }
            painter.add(Shape::mesh(mesh));
            // A thin outline in the same colour softens the corners.
            painter.add(Shape::closed_line(placed, Stroke::new(1.2_f32, colour)));
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn skip(&mut self) {
        while self.at < self.bytes.len() && (self.bytes[self.at].is_ascii_whitespace() || self.bytes[self.at] == b',') {
            self.at += 1;
        }
    }

    fn number(&mut self) -> f32 {
        self.skip();
        let start = self.at;
        if self.at < self.bytes.len() && (self.bytes[self.at] == b'-' || self.bytes[self.at] == b'+') {
            self.at += 1;
        }
        let mut dot = false;
        while self.at < self.bytes.len() {
            match self.bytes[self.at] {
                b'0'..=b'9' => self.at += 1,
                b'.' if !dot => {
                    dot = true;
                    self.at += 1;
                }
                _ => break,
            }
        }
        std::str::from_utf8(&self.bytes[start..self.at]).ok().and_then(|s| s.parse().ok()).unwrap_or(0.0)
    }

    /// An arc flag is a single 0 or 1 and may be written without a separator.
    fn flag(&mut self) -> bool {
        self.skip();
        let set = self.at < self.bytes.len() && self.bytes[self.at] == b'1';
        self.at += 1;
        set
    }
}

fn cubic(out: &mut Vec<[f32; 2]>, p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], p3: [f32; 2]) {
    for k in 1..=12 {
        let t = k as f32 / 12.0;
        let u = 1.0 - t;
        let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        out.push([a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0], a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1]]);
    }
}

/// Endpoint-to-centre conversion from the SVG implementation notes.
#[allow(clippy::too_many_arguments)]
fn arc(out: &mut Vec<[f32; 2]>, from: [f32; 2], rx: f32, ry: f32, rotation_deg: f32, large: bool, sweep: bool, to: [f32; 2]) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx < 1e-6 || ry < 1e-6 || (from[0] - to[0]).hypot(from[1] - to[1]) < 1e-6 {
        out.push(to);
        return;
    }
    let (sin, cos) = rotation_deg.to_radians().sin_cos();
    let (dx, dy) = ((from[0] - to[0]) / 2.0, (from[1] - to[1]) / 2.0);
    let (x1, y1) = (cos * dx + sin * dy, -sin * dx + cos * dy);
    let lambda = x1 * x1 / (rx * rx) + y1 * y1 / (ry * ry);
    if lambda > 1.0 {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut k = (num / den).max(0.0).sqrt();
    if large == sweep {
        k = -k;
    }
    let (cxp, cyp) = (k * rx * y1 / ry, -k * ry * x1 / rx);
    let (cx, cy) = (cos * cxp - sin * cyp + (from[0] + to[0]) / 2.0, sin * cxp + cos * cyp + (from[1] + to[1]) / 2.0);
    let start = ((y1 - cyp) / ry).atan2((x1 - cxp) / rx);
    let end = ((-y1 - cyp) / ry).atan2((-x1 - cxp) / rx);
    let mut delta = end - start;
    if sweep && delta < 0.0 {
        delta += TAU;
    } else if !sweep && delta > 0.0 {
        delta -= TAU;
    }
    let steps = ((delta.abs() / (PI / 12.0)).ceil() as usize).max(1);
    for i in 1..=steps {
        let a = start + delta * i as f32 / steps as f32;
        let (s, c) = a.sin_cos();
        out.push([cx + rx * c * cos - ry * s * sin, cy + rx * c * sin + ry * s * cos]);
    }
}

fn parse(d: &str) -> Vec<Path> {
    let mut r = Reader { bytes: d.as_bytes(), at: 0 };
    let mut out: Vec<Path> = Vec::new();
    let mut cur: Vec<[f32; 2]> = Vec::new();
    let (mut x, mut y, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut cmd = b'M';
    let mut last_ctrl: Option<[f32; 2]> = None;
    loop {
        r.skip();
        if r.at >= r.bytes.len() {
            break;
        }
        if r.bytes[r.at].is_ascii_alphabetic() {
            cmd = r.bytes[r.at];
            r.at += 1;
            if cmd == b'z' || cmd == b'Z' {
                if !cur.is_empty() {
                    out.push((std::mem::take(&mut cur), true));
                }
                x = sx;
                y = sy;
                last_ctrl = None;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        let mut ctrl = None;
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let (nx, ny) = (r.number() + ox, r.number() + oy);
                if !cur.is_empty() {
                    out.push((std::mem::take(&mut cur), false));
                }
                x = nx;
                y = ny;
                sx = x;
                sy = y;
                cur.push([x, y]);
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                x = r.number() + ox;
                y = r.number() + oy;
                cur.push([x, y]);
            }
            b'H' => {
                x = r.number() + ox;
                cur.push([x, y]);
            }
            b'V' => {
                y = r.number() + oy;
                cur.push([x, y]);
            }
            b'C' | b'S' => {
                let p1 = if cmd.to_ascii_uppercase() == b'C' {
                    [r.number() + ox, r.number() + oy]
                } else {
                    last_ctrl.map_or([x, y], |c| [2.0 * x - c[0], 2.0 * y - c[1]])
                };
                let p2 = [r.number() + ox, r.number() + oy];
                let p3 = [r.number() + ox, r.number() + oy];
                cubic(&mut cur, [x, y], p1, p2, p3);
                x = p3[0];
                y = p3[1];
                ctrl = Some(p2);
            }
            b'A' => {
                let (rx, ry, rot) = (r.number(), r.number(), r.number());
                let (large, sweep) = (r.flag(), r.flag());
                let to = [r.number() + ox, r.number() + oy];
                arc(&mut cur, [x, y], rx, ry, rot, large, sweep, to);
                x = to[0];
                y = to[1];
            }
            _ => break,
        }
        last_ctrl = ctrl;
    }
    if !cur.is_empty() {
        out.push((cur, false));
    }
    out
}

pub static PREV: Icon = Icon::new("M11.4 12 20.5 5.8v12.4zM2.5 12l8.9-6.2v12.4z");
pub static NEXT: Icon = Icon::new("M12.6 12 3.5 5.8v12.4zM21.5 12l-8.9-6.2v12.4z");
pub static PLAY: Icon = Icon::new("M8 5.2v13.6L19 12z");
pub static PAUSE: Icon = Icon::new("M7 5h3.6v14H7zM13.4 5H17v14h-3.6z");
pub static STOP: Icon = Icon::new("M7 7h10v10H7z");
pub static DOT: Icon = Icon::new("M12 6.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 0 0 0-11z");
pub static HEAD: Icon = Icon::new("M4 14a8 8 0 0 1 16 0M4 14v4a2 2 0 0 0 2 2h1v-7H6a2 2 0 0 0-2 2M20 14v4a2 2 0 0 1-2 2h-1v-7h1a2 2 0 0 1 2 2");
pub static CONSOLE: Icon = Icon::new("M5 3v9M5 17v4M2.5 12h5v5h-5zM12 3v4M12 12v9M9.5 7h5v5h-5zM19 3v11M19 19v2M16.5 14h5v5h-5z");
pub static SEARCH: Icon = Icon::new("M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-3.8-3.8");
pub static HEART: Icon = Icon::new("M12 20s-7-4.4-7-10a4 4 0 0 1 7-2.6A4 4 0 0 1 19 10c0 5.6-7 10-7 10z");
pub static WAND: Icon = Icon::new("M5 19 15 9M14 4v3M12.5 5.5h3M19 10v3M17.5 11.5h3");
pub static MINUS: Icon = Icon::new("M6 12h12");
pub static PLUS: Icon = Icon::new("M6 12h12M12 6v12");
pub static CLOSE: Icon = Icon::new("M6 6l12 12M18 6 6 18");
pub static MIC: Icon = Icon::new("M12 3a3 3 0 0 0-3 3v5a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zM5 11a7 7 0 0 0 14 0M12 18v3");
pub static PEN: Icon = Icon::new("M4 20l4-1L19 8l-3-3L5 16zM13.5 7.5l3 3");
pub static CUT: Icon = Icon::new("M8.5 6a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM8.5 18a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM8 7.5 20 18M8 16.5 20 6");
pub static LIB: Icon = Icon::new("M5 4v16M10 4v16M14.5 5l4.5 14");
pub static SHARE: Icon = Icon::new("M12 15V4M8 8l4-4 4 4M5 13v5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-5");
pub static EXPAND: Icon = Icon::new("M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5");
pub static COLLAPSE: Icon = Icon::new("M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5");
pub static TRASH: Icon = Icon::new("M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13M10 11v6M14 11v6");
pub static FOLDER: Icon = Icon::new("M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z");
pub static TEXT: Icon = Icon::new("M5 6h14M5 10h14M5 14h9M5 18h11");
pub static FLAG: Icon = Icon::new("M6 21V4M6 4.5h11l-2.6 4 2.6 4H6");
pub static UNDO: Icon = Icon::new("M9 14 4 9l5-5M4 9h10.5a5.5 5.5 0 0 1 0 11H11");
pub static REDO: Icon = Icon::new("M15 14l5-5-5-5M20 9H9.5a5.5 5.5 0 0 0 0 11H13");
pub static BACK: Icon = Icon::new("M14.5 5.5 8 12l6.5 6.5");
pub static SLIDERS: Icon = Icon::new("M4 7h8M16 7h4M14 4.8v4.4M4 12h2M10 12h10M8 9.8v4.4M4 17h10M18 17h2M16 14.8v4.4");
pub static RESTART: Icon = Icon::new("M4 12a8 8 0 1 0 2.6-5.9M4 4v4.5h4.5");
/// One line splitting into three: a song split into its parts (stems).
pub static STEMS: Icon = Icon::new("M2.5 12H8M8 12c4 0 6-6.5 11-6.5M8 12h11M8 12c4 0 6 6.5 11 6.5M19 4v3M19 10.5v3M19 17v3");
pub static CHECK: Icon = Icon::new("M5 12.5l4.5 4.5L19 7.5");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_lines_arcs_and_closed_shapes_parse() {
        let play = parse("M8 5.2v13.6L19 12z");
        assert_eq!(play.len(), 1);
        assert!(play[0].1, "closed");
        assert_eq!(play[0].0, vec![[8.0, 5.2], [8.0, 18.8], [19.0, 12.0]]);

        // A full circle written as two half arcs ends where it began and
        // stays on the radius.
        let dot = parse("M12 6.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 0 0 0-11z");
        let points = &dot[0].0;
        assert!(points.len() > 20);
        for p in points {
            let radius = (p[0] - 12.0).hypot(p[1] - 12.0);
            assert!((radius - 5.5).abs() < 0.01, "{p:?} is {radius} from the centre");
        }
        let last = points.last().unwrap();
        assert!((last[0] - 12.0).abs() < 0.01 && (last[1] - 6.5).abs() < 0.01);

        // Sub-paths: the search glass is a closed-less circle plus a handle.
        let search = parse("M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-3.8-3.8");
        assert_eq!(search.len(), 2);
        assert_eq!(search[1].0, vec![[20.0, 20.0], [16.2, 16.2]]);

        // The smooth curve command mirrors the previous control point.
        let heart = parse("M12 20s-7-4.4-7-10a4 4 0 0 1 7-2.6A4 4 0 0 1 19 10c0 5.6-7 10-7 10z");
        let h = &heart[0].0;
        assert!(h.iter().all(|p| p[0] >= 4.9 && p[0] <= 19.1 && p[1] >= 5.5 && p[1] <= 20.1), "heart stays in its box");
        assert!((h.last().unwrap()[0] - 12.0).abs() < 0.01 && (h.last().unwrap()[1] - 20.0).abs() < 0.01);
    }
}
