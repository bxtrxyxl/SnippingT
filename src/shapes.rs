use ab_glyph::{Font, FontArc, ScaleFont};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x <= self.x + self.w && p.y <= self.y + self.h
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            family: "Segoe UI".into(),
            bold: false,
            italic: false,
            underline: false,
            strike: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ShapeKind {
    Brush { points: Vec<Point> },
    Rect { x: f32, y: f32, w: f32, h: f32 },
    Ellipse { x: f32, y: f32, w: f32, h: f32 },
    Arrow { x1: f32, y1: f32, x2: f32, y2: f32, double: bool },
    Text { x: f32, y: f32, text: String, font_size: f32, style: TextStyle },
    Image { x: f32, y: f32, w: f32, h: f32, img: Arc<image::RgbaImage> },
}

#[derive(Clone, Debug)]
pub struct ShapeData {
    pub kind: ShapeKind,
    pub color: [u8; 4],
    pub stroke_width: f32,
    pub dash: f32,
    pub image_handle: Option<slint::Image>,
}

impl ShapeData {
    pub fn kind_id(&self) -> i32 {
        match self.kind {
            ShapeKind::Brush { .. } => 0,
            ShapeKind::Rect { .. } => 1,
            ShapeKind::Ellipse { .. } => 2,
            ShapeKind::Arrow { .. } => 3,
            ShapeKind::Text { .. } => 4,
            ShapeKind::Image { .. } => 5,
        }
    }

    pub fn text_bounds(&self) -> Option<RectF> {
        if let ShapeKind::Text { x, y, text, font_size, style } = &self.kind {
            let w = text_width(text, *font_size, style).max(font_size * 0.4);
            let h = font_size * 1.25;
            Some(RectF { x: *x, y: *y, w, h })
        } else {
            None
        }
    }

    pub fn hit_test(&self, p: Point) -> bool {
        let tol = self.stroke_width * 0.5 + 6.0;
        match &self.kind {
            ShapeKind::Brush { points } => {
                if points.is_empty() {
                    return false;
                }
                if points.len() == 1 {
                    return dist(p, points[0]) <= tol;
                }
                points.windows(2).any(|w| dist_point_segment(p, w[0], w[1]) <= tol)
            }
            ShapeKind::Rect { x, y, w, h } => {
                let r = RectF { x: *x, y: *y, w: *w, h: *h };
                let outer = RectF { x: r.x - tol, y: r.y - tol, w: r.w + tol * 2.0, h: r.h + tol * 2.0 };
                let inner = RectF {
                    x: r.x + tol,
                    y: r.y + tol,
                    w: (r.w - tol * 2.0).max(0.0),
                    h: (r.h - tol * 2.0).max(0.0),
                };
                outer.contains(p) && !inner.contains(p)
            }
            ShapeKind::Ellipse { x, y, w, h } => {
                let pts = ellipse_points(*x, *y, *w, *h, 72);
                pts.windows(2).any(|seg| dist_point_segment(p, seg[0], seg[1]) <= tol)
            }
            ShapeKind::Arrow { x1, y1, x2, y2, double } => {
                let a = Point::new(*x1, *y1);
                let b = Point::new(*x2, *y2);
                if dist_point_segment(p, a, b) <= tol {
                    return true;
                }
                arrow_heads(*x1, *y1, *x2, *y2, self.stroke_width, *double)
                    .iter()
                    .any(|(tip, h1, h2)| dist_point_segment(p, *tip, *h1) <= tol || dist_point_segment(p, *tip, *h2) <= tol)
            }
            ShapeKind::Text { .. } => self.text_bounds().map(|r| r.contains(p)).unwrap_or(false),
            ShapeKind::Image { x, y, w, h, .. } => {
                RectF { x: *x, y: *y, w: *w, h: *h }.contains(p)
            }
        }
    }

    pub fn path_commands(&self, origin: Point) -> String {
        let mut s = String::new();
        match &self.kind {
            ShapeKind::Brush { points } => {
                if points.is_empty() {
                    return s;
                }
                let p0 = points[0];
                s.push_str(&format!("M {:.2} {:.2}", p0.x - origin.x, p0.y - origin.y));
                if points.len() == 1 {
                    s.push_str(&format!(" L {:.2} {:.2}", p0.x - origin.x + 0.1, p0.y - origin.y));
                } else {
                    for p in &points[1..] {
                        s.push_str(&format!(" L {:.2} {:.2}", p.x - origin.x, p.y - origin.y));
                    }
                }
            }
            ShapeKind::Rect { x, y, w, h } => {
                let pts = [
                    Point::new(*x, *y),
                    Point::new(*x + *w, *y),
                    Point::new(*x + *w, *y + *h),
                    Point::new(*x, *y + *h),
                ];
                s.push_str(&polyline_commands(&pts, true, self.dash, origin));
            }
            ShapeKind::Ellipse { x, y, w, h } => {
                let pts = ellipse_points(*x, *y, *w, *h, 96);
                s.push_str(&polyline_commands(&pts, true, self.dash, origin));
            }
            ShapeKind::Arrow { x1, y1, x2, y2, double } => {
                let pts = [Point::new(*x1, *y1), Point::new(*x2, *y2)];
                s.push_str(&polyline_commands(&pts, false, self.dash, origin));
                for (tip, h1, h2) in arrow_heads(*x1, *y1, *x2, *y2, self.stroke_width, *double) {
                    s.push_str(&format!(
                        " M {:.2} {:.2} L {:.2} {:.2} M {:.2} {:.2} L {:.2} {:.2}",
                        tip.x - origin.x, tip.y - origin.y, h1.x - origin.x, h1.y - origin.y,
                        tip.x - origin.x, tip.y - origin.y, h2.x - origin.x, h2.y - origin.y
                    ));
                }
            }
            ShapeKind::Text { .. } | ShapeKind::Image { .. } => {}
        }
        s
    }

    pub fn build_skia_path(&self, origin: Point) -> Option<tiny_skia::Path> {
        let mut pb = PathBuilder::new();
        match &self.kind {
            ShapeKind::Brush { points } => {
                if points.is_empty() {
                    return None;
                }
                let p0 = points[0];
                pb.move_to(p0.x - origin.x, p0.y - origin.y);
                if points.len() == 1 {
                    pb.line_to(p0.x - origin.x + 0.1, p0.y - origin.y);
                } else {
                    for p in &points[1..] {
                        pb.line_to(p.x - origin.x, p.y - origin.y);
                    }
                }
            }
            ShapeKind::Rect { x, y, w, h } => {
                let pts = [
                    Point::new(*x, *y),
                    Point::new(*x + *w, *y),
                    Point::new(*x + *w, *y + *h),
                    Point::new(*x, *y + *h),
                ];
                add_polyline(&mut pb, &pts, true, self.dash, origin);
            }
            ShapeKind::Ellipse { x, y, w, h } => {
                let pts = ellipse_points(*x, *y, *w, *h, 96);
                add_polyline(&mut pb, &pts, true, self.dash, origin);
            }
            ShapeKind::Arrow { x1, y1, x2, y2, double } => {
                let pts = [Point::new(*x1, *y1), Point::new(*x2, *y2)];
                add_polyline(&mut pb, &pts, false, self.dash, origin);
                for (tip, h1, h2) in arrow_heads(*x1, *y1, *x2, *y2, self.stroke_width, *double) {
                    pb.move_to(tip.x - origin.x, tip.y - origin.y);
                    pb.line_to(h1.x - origin.x, h1.y - origin.y);
                    pb.move_to(tip.x - origin.x, tip.y - origin.y);
                    pb.line_to(h2.x - origin.x, h2.y - origin.y);
                }
            }
            ShapeKind::Text { .. } | ShapeKind::Image { .. } => return None,
        }
        pb.finish()
    }
}

pub fn dash_params(dash: f32) -> Option<(f32, f32)> {
    if dash <= 0.5 {
        None
    } else {
        Some((4.0 + dash * 0.16, 3.0 + dash * 0.12))
    }
}

fn dash_polyline(points: &[Point], closed: bool, dash_len: f32, gap_len: f32) -> Vec<Vec<Point>> {
    let mut segs: Vec<Vec<Point>> = Vec::new();
    if points.len() < 2 {
        return segs;
    }
    let mut pts: Vec<Point> = points.to_vec();
    if closed {
        pts.push(points[0]);
    }
    let mut drawing = true;
    let mut rem = dash_len;
    let mut cur: Vec<Point> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let len = dist(a, b);
        if len < 1e-4 {
            continue;
        }
        let mut pos = 0.0_f32;
        while pos < len - 1e-4 {
            let step = rem.min(len - pos);
            let t0 = pos / len;
            let t1 = (pos + step) / len;
            let p0 = Point::new(a.x + (b.x - a.x) * t0, a.y + (b.y - a.y) * t0);
            let p1 = Point::new(a.x + (b.x - a.x) * t1, a.y + (b.y - a.y) * t1);
            if drawing {
                if cur.is_empty() {
                    cur.push(p0);
                }
                cur.push(p1);
            }
            pos += step;
            rem -= step;
            if rem <= 1e-4 {
                if drawing && !cur.is_empty() {
                    segs.push(std::mem::take(&mut cur));
                }
                drawing = !drawing;
                rem = if drawing { dash_len } else { gap_len };
            }
        }
    }
    if drawing && !cur.is_empty() {
        segs.push(cur);
    }
    segs
}

fn polyline_commands(points: &[Point], closed: bool, dash: f32, origin: Point) -> String {
    let mut s = String::new();
    if let Some((dl, gl)) = dash_params(dash) {
        for seg in dash_polyline(points, closed, dl, gl) {
            if seg.len() < 2 {
                continue;
            }
            s.push_str(&format!("M {:.2} {:.2}", seg[0].x - origin.x, seg[0].y - origin.y));
            for p in &seg[1..] {
                s.push_str(&format!(" L {:.2} {:.2}", p.x - origin.x, p.y - origin.y));
            }
            s.push(' ');
        }
        return s;
    }
    if points.is_empty() {
        return s;
    }
    s.push_str(&format!("M {:.2} {:.2}", points[0].x - origin.x, points[0].y - origin.y));
    for p in &points[1..] {
        s.push_str(&format!(" L {:.2} {:.2}", p.x - origin.x, p.y - origin.y));
    }
    if closed {
        s.push_str(" Z");
    }
    s
}

fn add_polyline(pb: &mut PathBuilder, points: &[Point], closed: bool, dash: f32, origin: Point) {
    if let Some((dl, gl)) = dash_params(dash) {
        for seg in dash_polyline(points, closed, dl, gl) {
            if seg.len() < 2 {
                continue;
            }
            pb.move_to(seg[0].x - origin.x, seg[0].y - origin.y);
            for p in &seg[1..] {
                pb.line_to(p.x - origin.x, p.y - origin.y);
            }
        }
        return;
    }
    if points.is_empty() {
        return;
    }
    pb.move_to(points[0].x - origin.x, points[0].y - origin.y);
    for p in &points[1..] {
        pb.line_to(p.x - origin.x, p.y - origin.y);
    }
    if closed {
        pb.close();
    }
}

pub fn ellipse_points(x: f32, y: f32, w: f32, h: f32, n: usize) -> Vec<Point> {
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let rx = w * 0.5;
    let ry = h * 0.5;
    let mut pts = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let a = (i as f32 / n as f32) * std::f32::consts::TAU;
        pts.push(Point::new(cx + rx * a.cos(), cy + ry * a.sin()));
    }
    pts
}

pub fn arrow_heads(x1: f32, y1: f32, x2: f32, y2: f32, stroke: f32, double: bool) -> Vec<(Point, Point, Point)> {
    let len = (stroke * 4.0).max(14.0);
    let spread = 0.52;
    let mut out = Vec::new();
    let make = |tip: Point, from: Point| -> (Point, Point, Point) {
        let angle = (tip.y - from.y).atan2(tip.x - from.x);
        let a1 = angle + std::f32::consts::PI - spread;
        let a2 = angle + std::f32::consts::PI + spread;
        (
            tip,
            Point::new(tip.x + len * a1.cos(), tip.y + len * a1.sin()),
            Point::new(tip.x + len * a2.cos(), tip.y + len * a2.sin()),
        )
    };
    let end = Point::new(x2, y2);
    let start = Point::new(x1, y1);
    out.push(make(end, start));
    if double {
        out.push(make(start, end));
    }
    out
}

pub fn dist(a: Point, b: Point) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

pub fn dist_point_segment(p: Point, a: Point, b: Point) -> f32 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-6 {
        return dist(p, a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    let proj = Point::new(a.x + t * dx, a.y + t * dy);
    dist(p, proj)
}

/// Path commands for the shapes popup preview (local coordinates 0..w, 0..h).
pub fn preview_path_commands(kind: i32, dash: f32, double: bool, w: f32, h: f32) -> String {
    let origin = Point::new(0.0, 0.0);
    match kind {
        2 => {
            let pts = ellipse_points(12.0, 10.0, w - 24.0, h - 20.0, 96);
            polyline_commands(&pts, true, dash, origin)
        }
        3 => {
            let x1 = 16.0;
            let y1 = h - 14.0;
            let x2 = w - 16.0;
            let y2 = 14.0;
            let mut s = polyline_commands(&[Point::new(x1, y1), Point::new(x2, y2)], false, dash, origin);
            for (tip, h1, h2) in arrow_heads(x1, y1, x2, y2, 3.0, double) {
                s.push_str(&format!(
                    " M {:.2} {:.2} L {:.2} {:.2} M {:.2} {:.2} L {:.2} {:.2}",
                    tip.x, tip.y, h1.x, h1.y, tip.x, tip.y, h2.x, h2.y
                ));
            }
            s
        }
        _ => {
            let pts = [
                Point::new(12.0, 10.0),
                Point::new(w - 12.0, 10.0),
                Point::new(w - 12.0, h - 10.0),
                Point::new(12.0, h - 10.0),
            ];
            polyline_commands(&pts, true, dash, origin)
        }
    }
}

// ---------------------------------------------------------------------------
// Fonts & text
// ---------------------------------------------------------------------------

fn font_files(family: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    match family {
        "Arial" => ("arial.ttf", "arialbd.ttf", "ariali.ttf", "arialbi.ttf"),
        "Segoe UI" => ("segoeui.ttf", "segoeuib.ttf", "segoeuii.ttf", "segoeuiz.ttf"),
        "Times New Roman" => ("times.ttf", "timesbd.ttf", "timesi.ttf", "timesbi.ttf"),
        "Courier New" => ("cour.ttf", "courbd.ttf", "couri.ttf", "courbi.ttf"),
        "Georgia" => ("georgia.ttf", "georgiab.ttf", "georgiai.ttf", "georgiaz.ttf"),
        "Verdana" => ("verdana.ttf", "verdanab.ttf", "verdanai.ttf", "verdanaz.ttf"),
        "Impact" => ("impact.ttf", "impact.ttf", "impact.ttf", "impact.ttf"),
        _ => ("segoeui.ttf", "segoeuib.ttf", "segoeuii.ttf", "segoeuiz.ttf"),
    }
}

fn font_cache() -> &'static Mutex<HashMap<String, Option<FontArc>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<FontArc>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_font_file(name: &str) -> Option<FontArc> {
    if let Ok(map) = font_cache().lock() {
        if let Some(v) = map.get(name) {
            return v.clone();
        }
    }
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(windir) = std::env::var("WINDIR") {
        dirs.push(std::path::PathBuf::from(windir).join("Fonts"));
    } else {
        dirs.push(std::path::PathBuf::from(r"C:\Windows\Fonts"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(std::path::PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts"));
    }
    let mut found: Option<FontArc> = None;
    for dir in dirs {
        let path = dir.join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(font) = FontArc::try_from_vec(bytes) {
                found = Some(font);
                break;
            }
        }
    }
    if let Ok(mut map) = font_cache().lock() {
        map.insert(name.to_string(), found.clone());
    }
    found
}

fn font_for(style: &TextStyle) -> Option<(FontArc, bool, bool)> {
    let (reg, bold, italic, bold_italic) = font_files(&style.family);
    let want = match (style.bold, style.italic) {
        (false, false) => reg,
        (true, false) => bold,
        (false, true) => italic,
        (true, true) => bold_italic,
    };
    if let Some(f) = load_font_file(want) {
        let synth_bold = style.bold && bold == reg;
        let synth_italic = style.italic && italic == reg;
        return Some((f, synth_bold, synth_italic));
    }
    if let Some(f) = load_font_file(reg) {
        return Some((f, style.bold, style.italic));
    }
    load_font_file("segoeui.ttf").map(|f| (f, style.bold, style.italic))
}

pub fn text_width(text: &str, font_size: f32, style: &TextStyle) -> f32 {
    let Some((font, synth_bold, _)) = font_for(style) else {
        return text.chars().count() as f32 * font_size * 0.6;
    };
    let scaled = font.as_scaled(font_size);
    let mut w = 0.0_f32;
    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        w += scaled.h_advance(gid);
    }
    if synth_bold {
        w += 0.7;
    }
    w
}

// ---------------------------------------------------------------------------
// Export rendering
// ---------------------------------------------------------------------------

pub fn render_selection(
    screenshot: &crate::capture::Screenshot,
    sel: RectF,
    shapes: &[ShapeData],
    blurs: &[crate::blur::BlurSpec],
) -> Result<image::RgbaImage, String> {
    let sw = screenshot.width as i32;
    let sh = screenshot.height as i32;
    let x0 = (sel.x.round() as i32).clamp(0, sw);
    let y0 = (sel.y.round() as i32).clamp(0, sh);
    let x1 = ((sel.x + sel.w).round() as i32).clamp(0, sw);
    let y1 = ((sel.y + sel.h).round() as i32).clamp(0, sh);
    let w = (x1 - x0).max(1) as u32;
    let h = (y1 - y0).max(1) as u32;

    if x1 <= x0 || y1 <= y0 {
        return Err("empty selection".into());
    }

    let mut out = vec![0u8; (w * h * 4) as usize];
    for row in 0..h {
        let src_y = (y0 + row as i32) as u32;
        if src_y >= screenshot.height {
            continue;
        }
        let src_start = ((src_y * screenshot.width + x0 as u32) * 4) as usize;
        let dst_start = (row * w * 4) as usize;
        let copy_len = (w * 4) as usize;
        if src_start + copy_len <= screenshot.rgba.len() {
            out[dst_start..dst_start + copy_len]
                .copy_from_slice(&screenshot.rgba[src_start..src_start + copy_len]);
        }
    }

    // Fast path: plain area copy without annotations or blur needs no rasterization pass.
    if shapes.is_empty() && blurs.is_empty() {
        return image::RgbaImage::from_raw(w, h, out).ok_or_else(|| "failed to build image".to_string());
    }

    // Blur is applied to the screenshot pixels only; annotations stay sharp on top.
    if !blurs.is_empty() {
        crate::blur::apply_blur_to_pixmap(&mut out, w, h, blurs, Point::new(x0 as f32, y0 as f32));
    }

    let mut pixmap = Pixmap::from_vec(out, tiny_skia::IntSize::from_wh(w, h).unwrap())
        .ok_or_else(|| "failed to create pixmap".to_string())?;

    let origin = Point::new(x0 as f32, y0 as f32);
    for shape in shapes {
        match &shape.kind {
            ShapeKind::Text { x, y, text, font_size, style } => {
                draw_text(
                    pixmap.data_mut(),
                    w,
                    h,
                    *x - origin.x,
                    *y - origin.y,
                    text,
                    *font_size,
                    style,
                    shape.color,
                );
                continue;
            }
            ShapeKind::Image { x, y, w: iw, h: ih, img } => {
                draw_image_shape(
                    pixmap.data_mut(),
                    w,
                    h,
                    img,
                    *x - origin.x,
                    *y - origin.y,
                    *iw,
                    *ih,
                );
                continue;
            }
            _ => {}
        }
        let Some(path) = shape.build_skia_path(origin) else { continue };
        let mut paint = Paint::default();
        paint.set_color_rgba8(shape.color[0], shape.color[1], shape.color[2], shape.color[3]);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: shape.stroke_width.max(1.0),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    let data = pixmap.take();
    image::RgbaImage::from_raw(w, h, data).ok_or_else(|| "failed to build image".to_string())
}

fn draw_image_shape(
    data: &mut [u8],
    w: u32,
    h: u32,
    img: &image::RgbaImage,
    x: f32,
    y: f32,
    tw: f32,
    th: f32,
) {
    let tw = tw.round().max(1.0) as u32;
    let th = th.round().max(1.0) as u32;
    let resized = if img.width() == tw && img.height() == th {
        std::borrow::Cow::Borrowed(img)
    } else {
        std::borrow::Cow::Owned(image::imageops::resize(img, tw, th, image::imageops::FilterType::Triangle))
    };
    let ox = x.round() as i32;
    let oy = y.round() as i32;
    for row in 0..th {
        for col in 0..tw {
            let px = ox + col as i32;
            let py = oy + row as i32;
            if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                continue;
            }
            let sp = resized.get_pixel(col, row);
            let a = sp[3] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let idx = ((py as u32 * w + px as u32) * 4) as usize;
            for c in 0..3 {
                data[idx + c] = (sp[c] as f32 * a + data[idx + c] as f32 * (1.0 - a)).round() as u8;
            }
            data[idx + 3] = 255;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    data: &mut [u8],
    w: u32,
    h: u32,
    x: f32,
    y: f32,
    text: &str,
    font_size: f32,
    style: &TextStyle,
    color: [u8; 4],
) {
    let Some((font, synth_bold, synth_italic)) = font_for(style) else { return };
    let scaled = font.as_scaled(font_size);
    let ascent = scaled.ascent();
    let baseline = y + ascent;
    let mut pen_x = x;
    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        let advance = scaled.h_advance(gid);
        let glyph = gid.with_scale_and_position(font_size, ab_glyph::point(pen_x, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let mut px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if synth_italic {
                    px = (px as f32 + (baseline - py as f32) * 0.2).round() as i32;
                }
                blend_pixel(data, w, h, px, py, color, coverage);
                if synth_bold {
                    blend_pixel(data, w, h, px + 1, py, color, coverage * 0.65);
                }
            });
        }
        pen_x += advance;
    }
    let width = text_width(text, font_size, style);
    let thick = (font_size * 0.06).max(1.0);
    if style.underline {
        let uy = baseline + font_size * 0.1;
        fill_rect(data, w, h, x, uy, width, thick, color);
    }
    if style.strike {
        let sy = baseline - font_size * 0.3;
        fill_rect(data, w, h, x, sy, width, thick, color);
    }
}

fn fill_rect(data: &mut [u8], w: u32, h: u32, x: f32, y: f32, rw: f32, rh: f32, color: [u8; 4]) {
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let x1 = (x + rw).ceil() as i32;
    let y1 = (y + rh).ceil() as i32;
    for py in y0..y1 {
        for px in x0..x1 {
            blend_pixel(data, w, h, px, py, color, 1.0);
        }
    }
}

fn blend_pixel(data: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4], coverage: f32) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let a = (color[3] as f32 / 255.0) * coverage.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let idx = ((y as u32 * w + x as u32) * 4) as usize;
    for c in 0..3 {
        let dst = data[idx + c] as f32;
        data[idx + c] = (color[c] as f32 * a + dst * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
    }
    data[idx + 3] = 255;
}
