//! Reads the pointer's path from two recordings of the same picture, one with
//! the pointer and one without.
//!
//! Desktops whose portal reports the pointer separately do not need this.

use crate::media::{Picture, Reader};
use crate::pointer::{Event, Look};
use std::path::{Path, PathBuf};

struct Template {
    look: Look,
    width: usize,
    height: usize,
    hot: [f64; 2],
    luma: Vec<f32>,
    alpha: Vec<f32>,
    corner: [i32; 2],
}

/// Finds the pointer in every picture of `with` that differs from `without`.
///
/// # Errors
///
/// Fails when either file cannot be read or the desktop's pointer theme is missing.
pub fn read(
    without: &Path,
    with: &Path,
    scale: f64,
) -> Result<Vec<Event>, Box<dyn std::error::Error + Send + Sync>> {
    let templates = templates((24. * scale).round() as u32);
    if templates.is_empty() {
        return Err("no pointer theme found".into());
    }
    let mut plain = Reader::open(without)?;
    let mut drawn = Reader::open(with)?;
    // The neighbours of a picture tell which parts of it are moving by themselves.
    let mut window: [Option<Picture>; 3] = [None, plain.advance(), plain.advance()];
    let mut events = Vec::new();
    let mut last: Option<([f64; 2], usize)> = None;
    let mut gone = false;
    while let Some(picture) = drawn.advance() {
        let nearer = |window: &[Option<Picture>; 3]| match (&window[1], &window[2]) {
            (Some(now), Some(next)) => {
                (next.time - picture.time).abs() < (now.time - picture.time).abs()
            }
            _ => false,
        };
        while nearer(&window) {
            window.rotate_left(1);
            window[2] = plain.advance();
        }
        let Some(base) = &window[1] else { break };
        let steady = [&window[0], &window[2]];
        match find(&picture, base, steady, &templates, last) {
            Found::At(place, template) => {
                let moved = last.is_none_or(|(before, look)| look != template || before != place);
                if moved || gone {
                    events.push(Event::Move {
                        t: picture.time,
                        x: place[0],
                        y: place[1],
                        look: templates[template].look,
                    });
                }
                last = Some((place, template));
                gone = false;
            }
            Found::Nothing if !gone && last.is_some() => {
                events.push(Event::Gone { t: picture.time });
                gone = true;
            }
            _ => {}
        }
    }
    if plain.failed() || drawn.failed() {
        return Err("The pointer recording could not be decoded completely.".into());
    }
    Ok(events)
}

enum Found {
    At([f64; 2], usize),
    Nothing,
    Unclear,
}

const CELL: usize = 24;

fn find(
    with: &Picture,
    without: &Picture,
    neighbours: [&Option<Picture>; 2],
    templates: &[Template],
    last: Option<([f64; 2], usize)>,
) -> Found {
    let (width, height) = (with.width as usize, with.height as usize);
    if (without.width, without.height) != (with.width, with.height) {
        return Found::Unclear;
    }
    let [(a, a_stride), _] = with.planes();
    let [(b, b_stride), _] = without.planes();
    let (a_stride, b_stride) = (a_stride as usize, b_stride as usize);
    let around = neighbours.map(|p| {
        p.as_ref().map(|p| {
            let [(data, stride), _] = p.planes();
            (data, stride as usize)
        })
    });
    let differs = |x: usize, y: usize| {
        let now = b[y * b_stride + x];
        a[y * a_stride + x].abs_diff(now) > 30
            && around
                .iter()
                .flatten()
                .all(|(data, stride)| data[y * stride + x].abs_diff(now) < 14)
    };
    let columns = width.div_ceil(CELL);
    let mut cells = vec![0u32; columns * height.div_ceil(CELL)];
    let mut total = 0;
    for y in 0..height {
        for x in 0..width {
            if differs(x, y) {
                cells[y / CELL * columns + x / CELL] += 1;
                total += 1;
            }
        }
    }
    if total < 12 {
        return Found::Nothing;
    }
    // A pointer spreads over a few cells; prefer the place nearest to the last one.
    let rows = cells.len() / columns;
    let mut best = (0., 0, 0);
    for row in 0..rows {
        for column in 0..columns {
            let mut sum = 0;
            for (r, c) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                if row + r < rows && column + c < columns {
                    sum += cells[(row + r) * columns + column + c];
                }
            }
            let away = last.map_or(0., |([x, y], _)| {
                (x - (column * CELL) as f64).hypot(y - (row * CELL) as f64)
            });
            let score = f64::from(sum) / (1. + away / 400.);
            if score > best.0 {
                best = (score, row, column);
            }
        }
    }
    let (top, left) = (best.1 * CELL, best.2 * CELL);
    let (mut x0, mut y0) = (usize::MAX, usize::MAX);
    for y in top.saturating_sub(CELL)..(top + 3 * CELL).min(height) {
        for x in left.saturating_sub(CELL)..(left + 3 * CELL).min(width) {
            if differs(x, y) {
                x0 = x0.min(x);
                y0 = y0.min(y);
            }
        }
    }
    if x0 == usize::MAX {
        return Found::Unclear;
    }

    let error = |template: &Template, ox: i32, oy: i32| {
        let (mut wrong, mut plain) = (0., 0.);
        for y in 0..template.height {
            for x in 0..template.width {
                let alpha = template.alpha[y * template.width + x];
                let (px, py) = (ox + x as i32, oy + y as i32);
                if alpha < 0.05 || px < 0 || py < 0 || px >= width as i32 || py >= height as i32 {
                    continue;
                }
                let (px, py) = (px as usize, py as usize);
                let seen = f32::from(a[py * a_stride + px]);
                let under = f32::from(b[py * b_stride + px]);
                let expected = under * (1. - alpha) + template.luma[y * template.width + x] * alpha;
                wrong += (seen - expected).abs();
                plain += (seen - under).abs();
            }
        }
        // Cost per explained difference, so every size of drawing competes fairly.
        (wrong - plain, wrong / plain.max(1.))
    };
    let mut found: Option<(f32, f32, [f64; 2], usize)> = None;
    for (n, template) in templates.iter().enumerate() {
        let corner = [
            x0 as i32 - template.corner[0],
            y0 as i32 - template.corner[1],
        ];
        for dy in -5..=5 {
            for dx in -5..=5 {
                let (ox, oy) = (corner[0] + dx, corner[1] + dy);
                let (gain, share) = error(template, ox, oy);
                if found.is_none_or(|best| gain < best.0) {
                    let place = [
                        f64::from(ox) + template.hot[0],
                        f64::from(oy) + template.hot[1],
                    ];
                    found = Some((gain, share, place, n));
                }
            }
        }
    }
    match found {
        Some((_, share, place, template)) if share < 0.45 => Found::At(place, template),
        _ => Found::Unclear,
    }
}

fn templates(size: u32) -> Vec<Template> {
    let names = [
        (Look::Arrow, "default"),
        (Look::Hand, "pointer"),
        (Look::Text, "text"),
        (Look::Grab, "grab"),
        (Look::Grabbing, "grabbing"),
        (Look::Across, "ew-resize"),
        (Look::Upright, "ns-resize"),
        (Look::Falling, "nwse-resize"),
        (Look::Rising, "nesw-resize"),
        (Look::Cross, "crosshair"),
        (Look::Barred, "not-allowed"),
    ];
    let wanted = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "Adwaita".into());
    names
        .iter()
        .filter_map(|&(look, name)| {
            let path = theme_file(&wanted, name)?;
            let images = xcursor::parser::parse_xcursor(&std::fs::read(path).ok()?)?;
            let image = images
                .iter()
                .filter(|image| image.size >= size)
                .min_by_key(|image| image.size)
                .or_else(|| images.iter().max_by_key(|image| image.size))?;
            Some(template(look, image, size))
        })
        .collect()
}

fn theme_file(theme: &str, name: &str) -> Option<PathBuf> {
    let host = Path::new("/run/host/share/icons")
        .join(theme)
        .join("cursors")
        .join(name);
    if host.is_file() {
        return Some(host);
    }
    xcursor::CursorTheme::load(theme).load_icon(name)
}

fn template(look: Look, image: &xcursor::parser::Image, size: u32) -> Template {
    let ratio = f64::from(size) / f64::from(image.size);
    let side = |v: u32| (f64::from(v) * ratio).round().max(1.) as u32;
    let (width, height) = (side(image.width), side(image.height));
    let source = image::RgbaImage::from_raw(image.width, image.height, image.pixels_rgba.clone())
        .unwrap_or_default();
    let scaled = image::imageops::resize(
        &source,
        width,
        height,
        image::imageops::FilterType::Triangle,
    );
    let mut corner = [i32::MAX; 2];
    let mut luma = Vec::new();
    let mut alpha = Vec::new();
    for (x, y, pixel) in scaled.enumerate_pixels() {
        let a = f32::from(pixel[3]) / 255.;
        let [r, g, b] = [0, 1, 2].map(|i| f32::from(pixel[i]) / a.max(0.01));
        luma.push(16. + (0.2126 * r + 0.7152 * g + 0.0722 * b).min(255.) * 219. / 255.);
        alpha.push(a);
        if a > 0.5 {
            corner = [corner[0].min(x as i32), corner[1].min(y as i32)];
        }
    }
    Template {
        look,
        width: width as usize,
        height: height as usize,
        hot: [f64::from(image.xhot) * ratio, f64::from(image.yhot) * ratio],
        luma,
        alpha,
        corner,
    }
}
