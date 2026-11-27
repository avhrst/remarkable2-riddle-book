//! Tom's drawings: an SVG from the oracle, turned into pen strokes that the
//! diary draws exactly like its handwriting — one stroke after another,
//! about a pixel between points.

use usvg::tiny_skia_path::{PathSegment, Point, Transform};

/// Polylines in screen pixels.
pub type Strokes = Vec<Vec<(i32, i32)>>;

/// A laid-out drawing.
pub struct Sketch {
    pub strokes: Strokes,
    /// The lowest pixel row the drawing reaches.
    pub bottom: i32,
}

/// Points per curve segment when flattening Béziers (before densifying).
const CURVE_STEPS: usize = 24;
/// Upper bound on points across the whole drawing, so a busy sketch still
/// draws in a few seconds; strokes are spaced wider beyond it.
const MAX_POINTS: f32 = 12_000.0;

/// Parse `svg` and fit it into the box `left..left+max_w`, `top..top+max_h`,
/// centered horizontally, keeping its proportions. None if the SVG cannot
/// be read or holds nothing drawable.
pub fn layout(svg: &str, left: i32, top: i32, max_w: i32, max_h: i32) -> Option<Sketch> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).ok()?;
    let mut lines: Vec<Vec<Point>> = Vec::new();
    collect(tree.root(), &mut lines);
    lines.retain(|l| l.len() >= 2);

    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in lines.iter().flatten() {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    let (w, h) = (x1 - x0, y1 - y0);
    if !(w.is_finite() && h.is_finite()) || (w < 1e-3 && h < 1e-3) {
        return None;
    }
    let scale = (max_w as f32 / w.max(1e-3)).min(max_h as f32 / h.max(1e-3));
    let off_x = left as f32 + (max_w as f32 - w * scale) / 2.0;
    let to_screen = |p: &Point| ((p.x - x0) * scale + off_x, (p.y - y0) * scale + top as f32);

    // Space points about a pixel apart, wider if the drawing is very long.
    let length: f32 = lines
        .iter()
        .flat_map(|l| l.windows(2))
        .map(|s| {
            let (a, b) = (to_screen(&s[0]), to_screen(&s[1]));
            (b.0 - a.0).hypot(b.1 - a.1)
        })
        .sum();
    let step = (length / MAX_POINTS).max(1.0);

    let mut strokes = Vec::new();
    for line in &lines {
        let mut stroke: Vec<(i32, i32)> = Vec::new();
        let mut push = |x: f32, y: f32| {
            let p = (x.round() as i32, y.round() as i32);
            if stroke.last() != Some(&p) {
                stroke.push(p);
            }
        };
        let first = to_screen(&line[0]);
        push(first.0, first.1);
        for seg in line.windows(2) {
            let (a, b) = (to_screen(&seg[0]), to_screen(&seg[1]));
            let n = ((b.0 - a.0).hypot(b.1 - a.1) / step).ceil().max(1.0) as usize;
            for i in 1..=n {
                let t = i as f32 / n as f32;
                push(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
            }
        }
        if !stroke.is_empty() {
            strokes.push(stroke);
        }
    }
    let bottom = top + (h * scale).ceil() as i32;
    (!strokes.is_empty()).then_some(Sketch { strokes, bottom })
}

/// Every path under `group` as polylines in the drawing's own coordinates.
/// Fills are drawn as their outlines: the diary only has a pen.
fn collect(group: &usvg::Group, lines: &mut Vec<Vec<Point>>) {
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => collect(g, lines),
            usvg::Node::Path(path) => flatten(path.data(), path.abs_transform(), lines),
            _ => {}
        }
    }
}

fn flatten(data: &usvg::tiny_skia_path::Path, ts: Transform, lines: &mut Vec<Vec<Point>>) {
    let map = |mut p: Point| {
        ts.map_point(&mut p);
        p
    };
    let mut current: Vec<Point> = Vec::new();
    let mut start = Point::zero();
    let mut last = Point::zero();
    for seg in data.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                if current.len() >= 2 {
                    lines.push(std::mem::take(&mut current));
                }
                current.clear();
                current.push(map(p));
                start = p;
                last = p;
            }
            PathSegment::LineTo(p) => {
                current.push(map(p));
                last = p;
            }
            PathSegment::QuadTo(c, p) => {
                for i in 1..=CURVE_STEPS {
                    let t = i as f32 / CURVE_STEPS as f32;
                    let u = 1.0 - t;
                    let x = u * u * last.x + 2.0 * u * t * c.x + t * t * p.x;
                    let y = u * u * last.y + 2.0 * u * t * c.y + t * t * p.y;
                    current.push(map(Point::from_xy(x, y)));
                }
                last = p;
            }
            PathSegment::CubicTo(c1, c2, p) => {
                for i in 1..=CURVE_STEPS {
                    let t = i as f32 / CURVE_STEPS as f32;
                    let u = 1.0 - t;
                    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    let x = a * last.x + b * c1.x + c * c2.x + d * p.x;
                    let y = a * last.y + b * c1.y + c * c2.y + d * p.y;
                    current.push(map(Point::from_xy(x, y)));
                }
                last = p;
            }
            PathSegment::Close => {
                current.push(map(start));
                if current.len() >= 2 {
                    lines.push(std::mem::take(&mut current));
                }
                current.clear();
                last = start;
            }
        }
    }
    if current.len() >= 2 {
        lines.push(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUSE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 300">
        <rect x="100" y="140" width="200" height="140" stroke="black" fill="none"/>
        <path d="M90 150 L200 60 L310 150" stroke="black" fill="none"/>
        <circle cx="330" cy="50" r="25" stroke="black" fill="none"/>
        <path d="M20 280 Q200 240 380 280" stroke="black" fill="none"/>
    </svg>"#;

    #[test]
    fn a_drawing_fits_its_box_and_keeps_proportions() {
        let s = layout(HOUSE, 100, 500, 1200, 600).expect("drawable");
        assert!(s.strokes.len() >= 4, "{} strokes", s.strokes.len());
        let pts: Vec<_> = s.strokes.iter().flatten().collect();
        let (x0, x1) = (pts.iter().map(|p| p.0).min().unwrap(), pts.iter().map(|p| p.0).max().unwrap());
        let (y0, y1) = (pts.iter().map(|p| p.1).min().unwrap(), pts.iter().map(|p| p.1).max().unwrap());
        assert!(x0 >= 100 && x1 <= 1300, "x {x0}..{x1}");
        assert!(y0 >= 500 && y1 <= 1100, "y {y0}..{y1}");
        assert!(s.bottom <= 1101 && s.bottom >= y1);
        // Height-limited: the drawing spans x 20..380 and y 25..280 (circle top to
        // rect bottom), so it keeps a 360:255 aspect.
        let aspect = (x1 - x0) as f32 / (y1 - y0) as f32;
        assert!((aspect - 360.0 / 255.0).abs() < 0.05, "aspect {aspect}");
    }

    #[test]
    fn strokes_are_about_a_pixel_apart() {
        let s = layout(HOUSE, 0, 0, 1200, 900).unwrap();
        for stroke in &s.strokes {
            for w in stroke.windows(2) {
                let d = (w[1].0 - w[0].0).abs().max((w[1].1 - w[0].1).abs());
                assert!(d <= 2, "gap of {d} px");
            }
        }
    }

    #[test]
    fn transforms_and_groups_are_followed() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
            <g transform="translate(50 0)"><line x1="0" y1="0" x2="0" y2="100" stroke="black"/></g>
            <line x1="0" y1="50" x2="100" y2="50" stroke="black"/></svg>"#;
        let s = layout(svg, 0, 0, 100, 100).unwrap();
        // The vertical line sits in the middle of the drawing, not at its left.
        let vertical = s.strokes.iter().find(|st| st.first().unwrap().0 == st.last().unwrap().0).unwrap();
        assert!((vertical[0].0 - 50).abs() <= 1, "{:?}", vertical[0]);
    }

    #[test]
    fn nonsense_is_not_drawn() {
        assert!(layout("<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>", 0, 0, 100, 100).is_none());
        assert!(layout("not an svg", 0, 0, 100, 100).is_none());
    }
}
