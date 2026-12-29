//! Turns words into pictures of them.

use crate::project::Look;
use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, fontdb,
};
use resvg::tiny_skia::{
    ColorU8, FillRule, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Transform,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a picture of words depends on. Lengths are pixels of the video.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Words {
    pub text: String,
    /// The size of the letters.
    pub size: u32,
    /// Lines break here.
    pub width: u32,
    pub look: Look,
    pub dark: bool,
    /// Characters written so far.
    pub written: Option<usize>,
    /// The word that is being said; those after it are fainter.
    pub word: Option<usize>,
    /// Shown instead of the words, as high as `size`.
    pub picture: Option<PathBuf>,
}

/// Lays out and draws letters.
pub struct Letters {
    fonts: FontSystem,
    glyphs: SwashCache,
}

impl Default for Letters {
    fn default() -> Self {
        let own = include_bytes!("../assets/fonts/InterVariable.ttf");
        // The system's fonts stand in for letters the app's own lacks.
        let fonts = FontSystem::new_with_fonts([fontdb::Source::Binary(Arc::new(own.as_slice()))]);
        Self {
            fonts,
            glyphs: SwashCache::new(),
        }
    }
}

impl Letters {
    /// Draws words with see-through surroundings.
    pub fn draw(&mut self, words: &Words) -> Option<Pixmap> {
        if let Some(file) = &words.picture {
            return picture(file, [words.width, words.size]);
        }
        let size = words.size as f32;
        let bold = words.look == Look::Title;
        let attrs = Attrs::new()
            .family(Family::Name("Inter Variable"))
            .weight(if bold { Weight::BOLD } else { Weight::SEMIBOLD });
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, (size * 1.25).round()));
        buffer.set_size(Some(words.width as f32), None);
        let text = words.text.trim();
        buffer.set_text(text, &attrs, Shaping::Advanced, Some(Align::Center));
        buffer.shape_until_scroll(&mut self.fonts, false);

        let (mut left, mut right, mut height) = (f32::MAX, 0_f32, 0_f32);
        for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                left = left.min(glyph.x);
                right = right.max(glyph.x + glyph.w);
            }
            height = height.max(run.line_top + run.line_height);
        }
        if right <= left {
            return None;
        }
        let [across, down] = match words.look {
            Look::Box => [0.62, 0.34],
            Look::Plain | Look::Title => [0.5, 0.5],
        }
        .map(|part| (part * size).ceil());
        let wide = (right - left + 2. * across).ceil() as u32;
        let high = (height + 2. * down).ceil() as u32;
        let mut ink = Pixmap::new(wide, high)?;

        let color = if words.dark && words.look != Look::Box {
            Color::rgb(24, 24, 30)
        } else {
            Color::rgb(255, 255, 255)
        };
        let said = words.word.and_then(|n| span(text, n));
        let written = words.written.map(|count| {
            let mut places = text.char_indices().skip(count);
            places.next().map_or(text.len(), |(at, _)| at)
        });
        let lines = line_starts(text);
        for run in buffer.layout_runs() {
            let start = lines.get(run.line_i).copied().unwrap_or(0);
            for glyph in run.glyphs {
                let at = start + glyph.start;
                if written.is_some_and(|end| at >= end) {
                    continue;
                }
                let faint = said.as_ref().is_some_and(|word| at >= word.end);
                let place = glyph.physical((across - left, down + run.line_y), 1.);
                self.glyphs
                    .with_pixels(&mut self.fonts, place.cache_key, color, |x, y, color| {
                        let cover = if faint { color.a() / 2 } else { color.a() };
                        let color = Color::rgba(color.r(), color.g(), color.b(), cover);
                        lay(&mut ink, place.x + x, place.y + y, color);
                    });
            }
        }
        match words.look {
            Look::Title => Some(ink),
            Look::Box => {
                let mut map = Pixmap::new(wide, high)?;
                let radius = (size * 0.42).min(high as f32 / 2.);
                let mut paint = Paint {
                    anti_alias: true,
                    ..Paint::default()
                };
                paint.set_color_rgba8(18, 18, 24, 218);
                map.fill_path(
                    &rounded(wide as f32, high as f32, radius)?,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                over(&mut map, &ink);
                Some(map)
            }
            Look::Plain => {
                let mut map = shade(&ink, size * 0.16, words.dark)?;
                over(&mut map, &ink);
                Some(map)
            }
        }
    }
}

fn picture(file: &Path, [width, height]: [u32; 2]) -> Option<Pixmap> {
    let picture = image::ImageReader::open(file)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?
        .resize(
            width.max(1),
            height.max(1),
            image::imageops::FilterType::Lanczos3,
        )
        .into_rgba8();
    let mut map = Pixmap::new(picture.width(), picture.height())?;
    for (to, from) in map.pixels_mut().iter_mut().zip(picture.pixels()) {
        let [r, g, b, a] = from.0;
        *to = ColorU8::from_rgba(r, g, b, a).premultiply();
    }
    Some(map)
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

fn span(text: &str, n: usize) -> Option<std::ops::Range<usize>> {
    let word = text.split_whitespace().nth(n)?;
    let start = word.as_ptr() as usize - text.as_ptr() as usize;
    Some(start..start + word.len())
}

fn lay(map: &mut Pixmap, x: i32, y: i32, color: Color) {
    let (width, height) = (map.width() as i32, map.height() as i32);
    if x < 0 || y < 0 || x >= width || y >= height || color.a() == 0 {
        return;
    }
    let pixel = &mut map.pixels_mut()[(y * width + x) as usize];
    let alpha = u32::from(color.a());
    let mix =
        |new: u8, old: u8| ((u32::from(new) * alpha + u32::from(old) * (255 - alpha)) / 255) as u8;
    let all = mix(255, pixel.alpha());
    let [r, g, b] = [
        mix(color.r(), pixel.red()),
        mix(color.g(), pixel.green()),
        mix(color.b(), pixel.blue()),
    ]
    .map(|part| part.min(all));
    if let Some(mixed) = PremultipliedColorU8::from_rgba(r, g, b, all) {
        *pixel = mixed;
    }
}

fn over(map: &mut Pixmap, top: &Pixmap) {
    map.draw_pixmap(
        0,
        0,
        top.as_ref(),
        &resvg::tiny_skia::PixmapPaint::default(),
        Transform::identity(),
        None,
    );
}

fn shade(ink: &Pixmap, spread: f32, light: bool) -> Option<Pixmap> {
    let (width, height) = (ink.width(), ink.height());
    let alpha: Vec<u8> = ink.pixels().iter().map(|pixel| pixel.alpha()).collect();
    let alpha = image::GrayImage::from_raw(width, height, alpha)?;
    let soft = image::imageops::fast_blur(&alpha, spread.max(1.));
    let mut map = Pixmap::new(width, height)?;
    let tone: u32 = if light { 255 } else { 0 };
    for (pixel, alpha) in map.pixels_mut().iter_mut().zip(soft.as_raw()) {
        let alpha = (f32::from(*alpha) * 1.7).min(225.) as u8;
        let tone = (tone * u32::from(alpha) / 255) as u8;
        *pixel = PremultipliedColorU8::from_rgba(tone, tone, tone, alpha)?;
    }
    Some(map)
}

fn rounded(width: f32, height: f32, r: f32) -> Option<resvg::tiny_skia::Path> {
    // How far the handles of a curve reach that looks like a quarter circle.
    let k = r * 0.4477;
    let mut path = PathBuilder::new();
    path.move_to(r, 0.);
    path.line_to(width - r, 0.);
    path.cubic_to(width - k, 0., width, k, width, r);
    path.line_to(width, height - r);
    path.cubic_to(width, height - k, width - k, height, width - r, height);
    path.line_to(r, height);
    path.cubic_to(k, height, 0., height - k, 0., height - r);
    path.line_to(0., r);
    path.cubic_to(0., k, k, 0., r, 0.);
    path.close();
    path.finish()
}
