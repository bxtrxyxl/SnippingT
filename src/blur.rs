use crate::shapes::Point;
use image::RgbaImage;
use std::sync::Arc;
use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Clone, Debug)]
pub enum BlurKind {
    Rect { x: f32, y: f32, w: f32, h: f32 },
    Brush { points: Vec<Point>, width: f32 },
}

#[derive(Clone, Debug)]
pub struct BlurRender {
    pub x: f32,
    pub y: f32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct BlurSpec {
    pub kind: BlurKind,
    pub radius: f32,
    pub render: Option<Arc<BlurRender>>,
    pub slint_image: Option<slint::Image>,
}

impl BlurSpec {
    pub fn new(kind: BlurKind, radius: f32) -> Self {
        Self { kind, radius, render: None, slint_image: None }
    }
}

pub fn blur_image(img: &RgbaImage, sigma: f32) -> RgbaImage {
    let sigma = sigma.max(0.5);
    let (w, h) = img.dimensions();
    let factor = (sigma / 6.0).max(1.0);
    if factor > 1.0 {
        let sw = ((w as f32 / factor).ceil() as u32).max(1);
        let sh = ((h as f32 / factor).ceil() as u32).max(1);
        let small = image::imageops::resize(img, sw, sh, image::imageops::FilterType::Triangle);
        let blurred = image::imageops::blur(&small, sigma / factor);
        image::imageops::resize(&blurred, w, h, image::imageops::FilterType::Triangle)
    } else {
        image::imageops::blur(img, sigma)
    }
}

/// Bounding box (x, y, w, h) of a blur object in image coordinates.
pub fn bbox(kind: &BlurKind) -> (f32, f32, f32, f32) {
    match kind {
        BlurKind::Rect { x, y, w, h } => (*x, *y, *w, *h),
        BlurKind::Brush { points, width } => {
            if points.is_empty() {
                return (0.0, 0.0, 0.0, 0.0);
            }
            let mut minx = f32::MAX;
            let mut miny = f32::MAX;
            let mut maxx = f32::MIN;
            let mut maxy = f32::MIN;
            for p in points {
                minx = minx.min(p.x);
                miny = miny.min(p.y);
                maxx = maxx.max(p.x);
                maxy = maxy.max(p.y);
            }
            let pad = *width * 0.5 + 1.0;
            (minx - pad, miny - pad, (maxx - minx) + pad * 2.0, (maxy - miny) + pad * 2.0)
        }
    }
}

/// Rasterize the brush stroke into an alpha mask of size (w, h) with local coordinates.
fn brush_mask(points: &[Point], width: f32, ox: f32, oy: f32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h) as usize];
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return out;
    };
    let mut pb = PathBuilder::new();
    if points.len() == 1 {
        let p = points[0];
        pb.move_to(p.x - ox, p.y - oy);
        pb.line_to(p.x - ox + 0.01, p.y - oy + 0.01);
    } else {
        pb.move_to(points[0].x - ox, points[0].y - oy);
        for p in &points[1..] {
            pb.line_to(p.x - ox, p.y - oy);
        }
    }
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 255);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: width.max(1.0),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        let data = pixmap.data();
        for (i, px) in data.chunks_exact(4).enumerate() {
            out[i] = px[3];
        }
    }
    out
}

fn crop_padded(src: &[u8], sw: u32, sh: u32, x0: i32, y0: i32, x1: i32, y1: i32, pad: i32) -> Option<(RgbaImage, i32, i32)> {
    let cx0 = (x0 - pad).max(0);
    let cy0 = (y0 - pad).max(0);
    let cx1 = (x1 + pad).min(sw as i32);
    let cy1 = (y1 + pad).min(sh as i32);
    if cx1 <= cx0 || cy1 <= cy0 {
        return None;
    }
    let cw = (cx1 - cx0) as u32;
    let ch = (cy1 - cy0) as u32;
    let mut buf = vec![0u8; (cw * ch * 4) as usize];
    for row in 0..ch as usize {
        let sy = cy0 as usize + row;
        let s = (sy * sw as usize + cx0 as usize) * 4;
        let d = row * cw as usize * 4;
        buf[d..d + cw as usize * 4].copy_from_slice(&src[s..s + cw as usize * 4]);
    }
    let img = RgbaImage::from_raw(cw, ch, buf)?;
    Some((img, cx0, cy0))
}

/// Blur a region of `src` (full image) and write the masked result into `dst` (full image).
/// Coordinates are in the same space as the full image.
fn blur_into(
    src: &[u8],
    sw: u32,
    sh: u32,
    dst: &mut [u8],
    kind: &BlurKind,
    radius: f32,
    offset_x: f32,
    offset_y: f32,
) {
    let (bx, by, bw, bh) = bbox(kind);
    let x0 = ((bx - offset_x).floor() as i32).max(0);
    let y0 = ((by - offset_y).floor() as i32).max(0);
    let x1 = ((bx + bw - offset_x).ceil() as i32).min(sw as i32);
    let y1 = ((by + bh - offset_y).ceil() as i32).min(sh as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let pad = (radius.ceil() as i32 * 2 + 2).max(2);
    let Some((crop, cx0, cy0)) = crop_padded(src, sw, sh, x0, y0, x1, y1, pad) else {
        return;
    };
    let blurred = blur_image(&crop, radius);
    let w = (x1 - x0) as u32;
    let h = (y1 - y0) as u32;
    let mask = match kind {
        BlurKind::Rect { .. } => None,
        BlurKind::Brush { points, width } => {
            Some(brush_mask(points, *width, offset_x + x0 as f32, offset_y + y0 as f32, w, h))
        }
    };
    for row in 0..h as usize {
        for col in 0..w as usize {
            let a = match &mask {
                Some(m) => m[row * w as usize + col] as u32,
                None => 255,
            };
            if a == 0 {
                continue;
            }
            let sx = (x0 as usize + col) - cx0 as usize;
            let sy = (y0 as usize + row) - cy0 as usize;
            let sp = &blurred.as_raw()[(sy * blurred.width() as usize + sx) * 4..][..4];
            let dp = ((y0 as usize + row) * sw as usize + (x0 as usize + col)) * 4;
            if a >= 255 {
                dst[dp..dp + 4].copy_from_slice(sp);
            } else {
                let fa = a as f32 / 255.0;
                for c in 0..3 {
                    dst[dp + c] = (dst[dp + c] as f32 * (1.0 - fa) + sp[c] as f32 * fa).round() as u8;
                }
                dst[dp + 3] = 255;
            }
        }
    }
}

/// Render a single blur object into a cropped RGBA image (transparent outside the brush mask).
pub fn render_blur_object(shot_rgba: &[u8], sw: u32, sh: u32, spec: &BlurSpec) -> Option<BlurRender> {
    let (bx, by, bw, bh) = bbox(&spec.kind);
    let x0 = (bx.floor() as i32).max(0);
    let y0 = (by.floor() as i32).max(0);
    let x1 = ((bx + bw).ceil() as i32).min(sw as i32);
    let y1 = ((by + bh).ceil() as i32).min(sh as i32);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let w = (x1 - x0) as u32;
    let h = (y1 - y0) as u32;
    let pad = (spec.radius.ceil() as i32 * 2 + 2).max(2);
    let (crop, cx0, cy0) = crop_padded(shot_rgba, sw, sh, x0, y0, x1, y1, pad)?;
    let blurred = blur_image(&crop, spec.radius);
    let mask = match &spec.kind {
        BlurKind::Rect { .. } => None,
        BlurKind::Brush { points, width } => Some(brush_mask(points, *width, x0 as f32, y0 as f32, w, h)),
    };
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for row in 0..h as usize {
        for col in 0..w as usize {
            let a = match &mask {
                Some(m) => m[row * w as usize + col],
                None => 255,
            };
            if a == 0 {
                continue;
            }
            let sx = (x0 as usize + col) - cx0 as usize;
            let sy = (y0 as usize + row) - cy0 as usize;
            let sp = &blurred.as_raw()[(sy * blurred.width() as usize + sx) * 4..][..4];
            let dp = (row * w as usize + col) * 4;
            rgba[dp] = sp[0];
            rgba[dp + 1] = sp[1];
            rgba[dp + 2] = sp[2];
            rgba[dp + 3] = a;
        }
    }
    Some(BlurRender { x: x0 as f32, y: y0 as f32, w, h, rgba })
}

/// Apply blur objects directly onto a selection pixmap (for export).
/// `origin` is the selection top-left in screenshot coordinates.
pub fn apply_blur_to_pixmap(data: &mut [u8], w: u32, h: u32, blurs: &[BlurSpec], origin: Point) {
    if blurs.is_empty() {
        return;
    }
    let mut src_buf = vec![0u8; data.len()];
    for b in blurs {
        src_buf.copy_from_slice(data);
        blur_into(&src_buf, w, h, data, &b.kind, b.radius, origin.x, origin.y);
    }
}

/// Precompute blurred preview levels for the blur popup (radii 5..100 step 5).
pub fn make_preview_levels(rgba: &[u8], w: u32, h: u32) -> Vec<Vec<u8>> {
    let Some(img) = RgbaImage::from_raw(w, h, rgba.to_vec()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..20 {
        let radius = 5.0 + i as f32 * 5.0;
        let blurred = blur_image(&img, radius);
        out.push(blurred.into_raw());
    }
    out
}

// ---------------------------------------------------------------------------
// Blur popup preview picture (crab with black background)
// ---------------------------------------------------------------------------

pub const PREVIEW_W: u32 = 260;
pub const PREVIEW_H: u32 = 146;

fn process_white_to_black(img: &RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    let mut out = img.clone();
    // Composite over white first so transparent pixels count as background.
    for px in out.pixels_mut() {
        let a = px[3] as f32 / 255.0;
        for c in 0..3 {
            px[c] = (px[c] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
        }
        px[3] = 255;
    }
    let n = (w * h) as usize;
    let mut bg = vec![false; n];
    let mut stack: Vec<(u32, u32)> = Vec::new();
    let is_white = |p: &image::Rgba<u8>| -> bool {
        let mn = p[0].min(p[1]).min(p[2]);
        let mx = p[0].max(p[1]).max(p[2]);
        mn > 222 && (mx - mn) < 28
    };
    let push = |x: u32, y: u32, bg: &mut Vec<bool>, stack: &mut Vec<(u32, u32)>| {
        let i = (y * w + x) as usize;
        if !bg[i] && is_white(out.get_pixel(x, y)) {
            bg[i] = true;
            stack.push((x, y));
        }
    };
    for x in 0..w {
        push(x, 0, &mut bg, &mut stack);
        push(x, h - 1, &mut bg, &mut stack);
    }
    for y in 0..h {
        push(0, y, &mut bg, &mut stack);
        push(w - 1, y, &mut bg, &mut stack);
    }
    while let Some((x, y)) = stack.pop() {
        if x > 0 {
            push(x - 1, y, &mut bg, &mut stack);
        }
        if x + 1 < w {
            push(x + 1, y, &mut bg, &mut stack);
        }
        if y > 0 {
            push(x, y - 1, &mut bg, &mut stack);
        }
        if y + 1 < h {
            push(x, y + 1, &mut bg, &mut stack);
        }
    }
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if bg[i] {
                out.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }
    }
    // Remove the light halo on anti-aliased edges next to the background.
    let mut edge: Vec<(u32, u32)> = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if bg[i] {
                continue;
            }
            let mut near_bg = false;
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx >= 0 && ny >= 0 && nx < w as i32 && ny < h as i32 {
                        if bg[(ny as u32 * w + nx as u32) as usize] {
                            near_bg = true;
                        }
                    }
                }
            }
            if near_bg {
                edge.push((x, y));
            }
        }
    }
    for (x, y) in edge {
        let p = *out.get_pixel(x, y);
        let mn = p[0].min(p[1]).min(p[2]) as f32 / 255.0;
        if mn > 0.5 {
            let t = ((mn - 0.5) / 0.5).clamp(0.0, 1.0);
            let f = 1.0 - t;
            out.put_pixel(
                x,
                y,
                image::Rgba([
                    (p[0] as f32 * f).round() as u8,
                    (p[1] as f32 * f).round() as u8,
                    (p[2] as f32 * f).round() as u8,
                    255,
                ]),
            );
        }
    }
    out
}

fn fit_on_black(img: &RgbaImage, tw: u32, th: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let scale = (tw as f32 / w as f32).min(th as f32 / h as f32);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    let resized = image::imageops::resize(img, nw, nh, image::imageops::FilterType::Triangle);
    let mut canvas = RgbaImage::from_pixel(tw, th, image::Rgba([0, 0, 0, 255]));
    let ox = ((tw - nw) / 2) as i64;
    let oy = ((th - nh) / 2) as i64;
    image::imageops::overlay(&mut canvas, &resized, ox, oy);
    canvas
}

fn load_crab_source() -> Option<RgbaImage> {
    // Always use the bundled asset so the preview never depends on files in Downloads/Pictures.
    let bytes = include_bytes!("../ui/assets/crab.png");
    image::load_from_memory(bytes).ok().map(|i| i.to_rgba8())
}

/// Load the preview picture (crab if present in Downloads/Pictures, else the bundled fallback),
/// replace the white background with pure black and resize to the preview box.
pub fn load_crab_preview_sized(tw: u32, th: u32) -> Option<(u32, u32, Vec<u8>)> {
    let src = load_crab_source()?;
    let processed = process_white_to_black(&src);
    let fitted = fit_on_black(&processed, tw.max(1), th.max(1));
    Some((tw.max(1), th.max(1), fitted.into_raw()))
}


