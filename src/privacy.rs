//! Finds private data in a frame using the desktop's local OCR service.
//!
//! Nothing leaves the computer and recognised text is never logged or stored:
//! only the category, bounding box and time span are kept as suggestions.

use crate::media::Picture;
use crate::project::{Point, Sign};
use enzui_ai::{Client, Image, OcrPage, Options, PixelFormat, Rect, State, capability};

/// What kind of private data was spotted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Email,
    Number,
    Key,
    Selected,
}

/// One suggested blur area. Holds no recognised text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Suggestion {
    pub kind: Kind,
    /// Top-left corner as fractions of the picture.
    pub from: [f64; 2],
    /// Bottom-right corner as fractions of the picture.
    pub to: [f64; 2],
    /// Recording seconds.
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scan {
    pub suggestions: Vec<Track>,
}

/// Whether the desktop's local OCR service is installed and ready.
/// Never starts a download.
pub async fn available() -> bool {
    let Ok(client) = Client::session().await else {
        return false;
    };
    let Ok(caps) = client.capabilities().await else {
        return false;
    };
    caps.get(capability::OCR)
        .is_some_and(|cap| cap.state == State::Ready)
}

// OCR results stay inside the worker. Only geometry crosses into the UI.
async fn read(picture: &Picture) -> Result<OcrPage, &'static str> {
    let (width, height, rgba) = to_rgba8(picture).ok_or("privacy-failed")?;
    let image = Image::from_pixels(PixelFormat::Rgba8, width, height, width * 4, &rgba)
        .map_err(|_| "privacy-failed")?;
    Client::session()
        .await
        .map_err(|_| "privacy-failed")?
        .ocr(image, Options::new().set("level", "words"))
        .await
        .map_err(|_| "privacy-failed")?
        .result()
        .await
        .map_err(|_| "privacy-failed")
}

fn words_at(page: &OcrPage, [x, y]: [f64; 2]) -> Option<(String, Option<String>)> {
    let x = x * f64::from(page.width);
    let y = y * f64::from(page.height);
    for line in &page.lines {
        for word in &line.words {
            let r = word.rect;
            if (f64::from(r.x) - 4. ..=f64::from(r.x + r.width) + 4.).contains(&x)
                && (f64::from(r.y) - 4. ..=f64::from(r.y + r.height) + 4.).contains(&y)
            {
                let label = line
                    .text
                    .split_once(':')
                    .map(|(key, _)| key.trim().to_lowercase());
                return Some((word.text.to_lowercase(), label));
            }
        }
    }
    None
}

fn boxes(page: &OcrPage, target: Option<&(String, Option<String>)>) -> Vec<Suggestion> {
    let Some((word, label)) = target else {
        return detect_page(page, [page.width, page.height], [0., 1.]);
    };
    let mut found = Vec::new();
    for line in &page.lines {
        let text = line.text.to_lowercase();
        if text.contains(word)
            || label
                .as_ref()
                .is_some_and(|key| text.starts_with(&format!("{key}:")))
        {
            push_rect(
                &mut found,
                Kind::Selected,
                line.rect,
                f64::from(page.width),
                f64::from(page.height),
                [0., 1.],
            );
        }
    }
    found
}

fn runtime() -> Result<tokio::runtime::Runtime, &'static str> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "privacy-failed")
}

// A sparse luminance template. Test exact vertical and horizontal translations
// first (scrolls), then refine a coarser two-dimensional window search.
fn motion(a: &Picture, b: &Picture, sign: Sign) -> Option<[f64; 2]> {
    if (a.width, a.height) != (b.width, b.height) {
        return None;
    }
    let (w, h) = (a.width as i32, a.height as i32);
    let [(old, os), _] = a.planes();
    let [(new, ns), _] = b.planes();
    let [x, y] = [0, 1].map(|i| (sign.from[i].min(sign.to[i]) * f64::from([w, h][i])) as i32);
    let [r, d] = [0, 1].map(|i| (sign.from[i].max(sign.to[i]) * f64::from([w, h][i])) as i32);
    let mut points = Vec::new();
    for j in (y..d).step_by(((d - y) / 12).max(1) as usize) {
        for i in (x..r).step_by(((r - x) / 32).max(1) as usize) {
            points.push((i, j, *old.get(j as usize * os as usize + i as usize)?));
        }
    }
    if points.is_empty() {
        return None;
    }
    let error = |dx: i32, dy: i32| {
        if x + dx < 0 || y + dy < 0 || r + dx > w || d + dy > h {
            return u32::MAX;
        }
        points
            .iter()
            .map(|&(i, j, v)| {
                u32::from(v.abs_diff(new[(j + dy) as usize * ns as usize + (i + dx) as usize]))
            })
            .sum::<u32>()
    };
    let mut best = (error(0, 0), 0, 0);
    let n = points.len() as u32;
    if best.0 > 3 * n {
        let improve = |best: &mut (u32, i32, i32), dx, dy| {
            let e = error(dx, dy).saturating_add((dx.abs_diff(0) + dy.abs_diff(0)) * n / 20);
            if e < best.0 {
                *best = (e, dx, dy)
            }
        };
        for s in 1..=144 {
            for delta in [s, -s] {
                improve(&mut best, 0, delta);
                improve(&mut best, delta, 0);
            }
        }
        if best.0 > 5 * n {
            // Repeated digits can match one group away. Search nearby
            // integer offsets first to disambiguate slow diagonal motion.
            for dy in -18..=18 {
                for dx in -18..=18 {
                    improve(&mut best, dx, dy)
                }
            }
            for dy in (-60..=60).step_by(3) {
                for dx in (-60..=60).step_by(3) {
                    improve(&mut best, dx, dy)
                }
            }
            let (_, u, v) = best;
            for dy in v - 2..=v + 2 {
                for dx in u - 2..=u + 2 {
                    improve(&mut best, dx, dy)
                }
            }
        }
    }
    (best.0 <= 17 * n).then(|| {
        [
            f64::from(best.1) / f64::from(w),
            f64::from(best.2) / f64::from(h),
        ]
    })
}

fn uncertain(mut sign: Sign, before: Option<&Sign>) -> Sign {
    for i in 0..2 {
        let a = sign.from[i].min(sign.to[i]);
        let b = sign.from[i].max(sign.to[i]);
        let (low, high) =
            before.map_or((a, b), |p| (p.from[i].min(p.to[i]), p.from[i].max(p.to[i])));
        let margin = if i == 0 { 0.035 } else { 0.02 };
        // Bound each swept edge even for a cut or a false distant match.
        sign.from[i] = (a.min(low.max(a - 0.12)) - margin).max(0.);
        sign.to[i] = (b.max(high.min(b + 0.12)) + margin).min(1.);
    }
    sign
}

struct Moving {
    region: Sign,
    track: usize,
    lost: bool,
}

impl Moving {
    fn extend(&self, tracks: &mut [Track], mut region: Sign, start: f64, end: f64) {
        let signs = &mut tracks[self.track].signs;
        region.start = start;
        region.end = end;
        if let Some(last) = signs
            .last_mut()
            .filter(|last| last.from == region.from && last.to == region.to)
        {
            last.end = end;
        } else if end > start {
            signs.push(region);
        }
    }
}

pub fn scan(
    project: &crate::project::Project,
    pick: Option<[f64; 3]>,
    manual: Option<Sign>,
    mut progress: impl FnMut(u8) -> bool,
) -> Result<Scan, &'static str> {
    let rt = runtime()?;
    let open = || crate::media::Reader::open(&project.screen()).map_err(|_| "privacy-failed");
    let target = if let Some([at, x, y]) = pick {
        let frame = open()?.at(at).ok_or("privacy-failed")?;
        Some(words_at(&rt.block_on(read(&frame))?, [x, y]).ok_or("privacy-missed")?)
    } else {
        None
    };
    let mut reader = open()?;
    let still = project.recording.source == crate::project::SourceKind::Picture;
    let (start, end) = manual.map_or(
        (
            0.,
            if still {
                1.
            } else {
                project.recording.duration
            },
        ),
        |s| (s.start, s.end),
    );
    let mut picture = if still || manual.is_some() {
        reader.at(start)
    } else {
        reader.advance()
    };
    let mut previous: Option<Picture> = None;
    let mut reference = Vec::new();
    let mut last = -1.;
    let mut last_motion = -1.;
    let mut refreshes = 0usize;
    let mut tracks = Vec::new();
    let mut active: Vec<Moving> = Vec::new();
    while let Some(frame) = picture {
        let t = frame.time.max(start);
        if t >= end && !still {
            break;
        }
        if !progress(((t - start) / (end - start) * 100.).clamp(0., 99.) as u8) {
            return Err("privacy-failed");
        }
        let next = if still { None } else { reader.advance() };
        let until = next.as_ref().map_or(end, |p| p.time.min(end));
        if let Some(old) = &previous {
            for m in &mut active {
                if let Some(delta) = motion(old, &frame, m.region) {
                    for (i, offset) in delta.into_iter().enumerate() {
                        m.region.from[i] = (m.region.from[i] + offset).clamp(0., 1.);
                        m.region.to[i] = (m.region.to[i] + offset).clamp(0., 1.);
                    }
                } else {
                    m.lost = true
                }
            }
        } else if let Some(region) = manual {
            tracks.push(Track {
                kind: Kind::Selected,
                signs: Vec::new(),
            });
            active.push(Moving {
                region,
                track: 0,
                lost: false,
            });
        }
        // Compare with the last recognition, not the previous video frame:
        // gradual changes accumulate. Small codec differences do not count.
        let [(y, _), _] = frame.planes();
        let changed = reference.len() != y.len()
            || reference
                .iter()
                .zip(y)
                .step_by(19)
                .filter(|(a, b)| u8::abs_diff(**a, **b) > 36)
                .take(32)
                .count()
                >= 32;
        // Avoid spending the recognition budget halfway through a scroll.
        // Look again once the picture settles, even after a very brief reveal.
        if let Some(old) = &previous {
            let [(before, _), _] = old.planes();
            if before
                .iter()
                .zip(y)
                .step_by(37)
                .filter(|(a, b)| u8::abs_diff(**a, **b) > 36)
                .take(100)
                .count()
                >= 100
            {
                last_motion = t;
            }
        }
        if manual.is_none()
            && changed
            && (next.is_none() || refreshes < 2 + (2.2 * t) as usize)
            && (next.is_none()
                || t - last >= 0.65
                || (t - last >= 0.16 && t - last_motion >= 0.055))
        {
            refreshes += 1;
            let found = boxes(&rt.block_on(read(&frame))?, target.as_ref());
            last = t;
            reference.clear();
            reference.extend_from_slice(y);
            let mut refreshed = Vec::new();
            for s in found {
                let region = Sign {
                    from: s.from,
                    to: s.to,
                    start: t,
                    end: until,
                    kind: Point::Blur,
                    solid: true,
                    anchor: None,
                };
                let near = active.iter().position(|m| {
                    tracks[m.track].kind == s.kind
                        && (0..2).all(|i| (m.region.from[i] - s.from[i]).abs() < 0.04)
                });
                let track = if let Some(i) = near {
                    active.swap_remove(i).track
                } else {
                    tracks.push(Track {
                        kind: s.kind,
                        signs: Vec::new(),
                    });
                    tracks.len() - 1
                };
                refreshed.push(Moving {
                    region,
                    track,
                    lost: false,
                });
            }
            active = refreshed;
        }
        for m in &active {
            let mut region = m.region;
            // Keep uncertainty local to this field, even on a scene cut.
            if m.lost {
                // Extend across the last measured displacement. Never union
                // unrelated fields when tracking is interrupted.
                let past = &tracks[m.track].signs;
                let before = past.iter().rev().take_while(|s| s.end >= t - 0.1).last();
                region = uncertain(region, before);
            }
            m.extend(
                &mut tracks,
                region,
                (t - 0.012).max(start),
                (until + 0.012).min(end),
            );
        }
        previous = Some(frame);
        picture = next;
    }
    if previous.is_none() || reader.failed() {
        return Err("privacy-failed");
    }
    tracks.retain(|t| !t.signs.is_empty());
    if manual.is_none() {
        for track in &mut tracks {
            let first = &mut track.signs[0];
            // Include the settle delay and one recognition interval so
            // an appearing field is covered before its first stable sample.
            first.start = (first.start - 0.22).max(start);
            let Some(last) = track.signs.last_mut() else {
                continue;
            };
            last.end = (last.end + 0.12).min(end);
        }
    }
    Ok(Scan {
        suggestions: tracks,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub kind: Kind,
    pub signs: Vec<Sign>,
}

// Converts a readable NV12 or NV24 `Picture` into tightly packed RGBA8 pixels.
fn to_rgba8(picture: &Picture) -> Option<(u32, u32, Vec<u8>)> {
    let [(luma, y_stride), (chroma, uv_stride)] = picture.planes();
    let (w, h) = (picture.width as usize, picture.height as usize);
    if w == 0 || h == 0 || luma.is_empty() || chroma.is_empty() {
        return None;
    }
    let fine = picture.fine();
    let mut out = vec![255_u8; w * h * 4];
    for y in 0..h {
        let y_row = luma.get(y * y_stride as usize..y * y_stride as usize + w)?;
        let uv_y = if fine { y } else { y / 2 };
        let uv_row_start = uv_y * uv_stride as usize;
        let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
        for (x, &y_val) in y_row.iter().enumerate() {
            let uv_x = if fine { x * 2 } else { (x / 2) * 2 };
            let u = f32::from(*chroma.get(uv_row_start + uv_x).unwrap_or(&128)) - 128.;
            let v = f32::from(*chroma.get(uv_row_start + uv_x + 1).unwrap_or(&128)) - 128.;
            let yy = (f32::from(y_val) - 16.).max(0.) * 1.164_383;
            let r = (yy + 1.792_741 * v).clamp(0., 255.) as u8;
            let g = (yy - 0.213_249 * u - 0.532_909 * v).clamp(0., 255.) as u8;
            let b = (yy + 2.112_402 * u).clamp(0., 255.) as u8;
            let o = x * 4;
            dst_row[o] = r;
            dst_row[o + 1] = g;
            dst_row[o + 2] = b;
        }
    }
    Some((picture.width, picture.height, out))
}

/// Inspects OCR lines and words for emails, long numbers, and keys/tokens.
/// Never retains or logs any recognised text.
#[must_use]
pub fn detect_page(page: &OcrPage, fallback_size: [u32; 2], span: [f64; 2]) -> Vec<Suggestion> {
    let width = if page.width > 0 {
        f64::from(page.width)
    } else {
        f64::from(fallback_size[0].max(1))
    };
    let height = if page.height > 0 {
        f64::from(page.height)
    } else {
        f64::from(fallback_size[1].max(1))
    };
    let mut found: Vec<Suggestion> = Vec::new();
    for line in &page.lines {
        if !line.words.is_empty() {
            let mut matched_any_word = false;
            // First check individual words.
            for word in &line.words {
                if let Some(kind) = classify_token(&word.text) {
                    push_rect(&mut found, kind, word.rect, width, height, span);
                    matched_any_word = true;
                }
            }
            // Check adjacent digit-group sequences (e.g. "4532 1234 5678 9012" or "+1 555 019 2834").
            let mut i = 0;
            while i < line.words.len() {
                if looks_numeric_part(&line.words[i].text) {
                    let mut j = i;
                    let mut joined = String::new();
                    let mut rect = line.words[i].rect;
                    while j < line.words.len() && looks_numeric_part(&line.words[j].text) {
                        if !joined.is_empty() {
                            joined.push(' ');
                        }
                        joined.push_str(&line.words[j].text);
                        rect = union_rect(rect, line.words[j].rect);
                        j += 1;
                    }
                    if j > i + 1 && is_long_number(&joined) {
                        push_rect(&mut found, Kind::Number, rect, width, height, span);
                        matched_any_word = true;
                    }
                    i = j;
                } else {
                    i += 1;
                }
            }
            if !matched_any_word && let Some(kind) = classify_line(&line.text) {
                push_rect(&mut found, kind, line.rect, width, height, span);
            }
        } else if let Some(kind) = classify_line(&line.text) {
            push_rect(&mut found, kind, line.rect, width, height, span);
        }
    }
    found
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let left = a.x.min(b.x);
    let top = a.y.min(b.y);
    let right = (a.x + a.width).max(b.x + b.width);
    let bottom = (a.y + a.height).max(b.y + b.height);
    Rect {
        x: left,
        y: top,
        width: (right - left).max(0),
        height: (bottom - top).max(0),
    }
}

fn push_rect(
    found: &mut Vec<Suggestion>,
    kind: Kind,
    rect: Rect,
    width: f64,
    height: f64,
    [start, end]: [f64; 2],
) {
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    // Pad slightly so characters at the edges are completely covered by blur.
    let pad_x = 0.008;
    let pad_y = 0.006;
    let from = [
        (f64::from(rect.x) / width - pad_x).clamp(0., 1.),
        (f64::from(rect.y) / height - pad_y).clamp(0., 1.),
    ];
    let to = [
        (f64::from(rect.x + rect.width) / width + pad_x).clamp(0., 1.),
        (f64::from(rect.y + rect.height) / height + pad_y).clamp(0., 1.),
    ];
    if to[0] <= from[0] || to[1] <= from[1] {
        return;
    }
    // Merge heavily overlapping boxes so the same secret is suggested once.
    if let Some(existing) = found.iter_mut().find(|other| overlaps(other, from, to)) {
        existing.from = [existing.from[0].min(from[0]), existing.from[1].min(from[1])];
        existing.to = [existing.to[0].max(to[0]), existing.to[1].max(to[1])];
        return;
    }
    found.push(Suggestion {
        kind,
        from,
        to,
        start,
        end,
    });
}

fn overlaps(existing: &Suggestion, from: [f64; 2], to: [f64; 2]) -> bool {
    let x = (existing.to[0].min(to[0]) - existing.from[0].max(from[0])).max(0.);
    let y = (existing.to[1].min(to[1]) - existing.from[1].max(from[1])).max(0.);
    let inter = x * y;
    let area_a = (existing.to[0] - existing.from[0]) * (existing.to[1] - existing.from[1]);
    let area_b = (to[0] - from[0]) * (to[1] - from[1]);
    inter > 0.35 * area_a.min(area_b)
}

fn classify_line(line: &str) -> Option<Kind> {
    for token in line.split_whitespace() {
        if let Some(kind) = classify_token(token) {
            return Some(kind);
        }
    }
    if is_long_number(line) {
        return Some(Kind::Number);
    }
    None
}

fn strip_edges(token: &str) -> &str {
    token.trim_matches(|c: char| {
        matches!(
            c,
            ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`'
        )
    })
}

fn classify_token(raw: &str) -> Option<Kind> {
    let token = strip_edges(raw);
    if token.len() < 6 {
        return None;
    }
    if is_email(token) {
        return Some(Kind::Email);
    }
    if is_key_or_token(token) {
        return Some(Kind::Key);
    }
    if is_long_number(token) {
        return Some(Kind::Number);
    }
    None
}

fn is_email(token: &str) -> bool {
    let Some((local, domain)) = token.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || domain.len() < 4
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return false;
    }
    let valid_local = local
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._%+-".contains(&b));
    let valid_domain = domain
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b));
    let tld_ok = domain
        .rsplit('.')
        .next()
        .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()));
    valid_local && valid_domain && tld_ok
}

fn looks_numeric_part(raw: &str) -> bool {
    let token = strip_edges(raw);
    if token.is_empty() {
        return false;
    }
    let digits = token.bytes().filter(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    token
        .bytes()
        .all(|b| b.is_ascii_digit() || b" -+().".contains(&b))
}

fn is_long_number(raw: &str) -> bool {
    let token = strip_edges(raw);
    // Reject obvious ISO dates.
    if token.len() == 10
        && token.as_bytes()[4] == b'-'
        && token.as_bytes()[7] == b'-'
        && token.bytes().filter(u8::is_ascii_digit).count() == 8
    {
        return false;
    }
    // Optional 2-letter IBAN country prefix.
    let body = if token.len() >= 15
        && token.as_bytes()[0].is_ascii_uppercase()
        && token.as_bytes()[1].is_ascii_uppercase()
        && token.as_bytes()[2].is_ascii_digit()
    {
        &token[2..]
    } else {
        token
    };
    let digits = body.bytes().filter(u8::is_ascii_digit).count();
    if digits < 8 {
        return false;
    }
    body.bytes()
        .all(|b| b.is_ascii_digit() || b" -+().".contains(&b))
}

fn is_key_or_token(token: &str) -> bool {
    if token.starts_with("http://") || token.starts_with("https://") || token.starts_with('/') {
        return false;
    }
    const PREFIXES: [&str; 13] = [
        "sk-",
        "pk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "AKIA",
        "ASIA",
        "AIza",
        "xoxb-",
        "xoxp-",
    ];
    if PREFIXES.iter().any(|prefix| token.starts_with(prefix)) && token.len() >= 16 {
        return true;
    }
    // JWTs: eyJ...eyJ...
    if token.starts_with("eyJ") && token.len() >= 30 && token.matches('.').count() >= 2 {
        return true;
    }
    // Long hex secrets (32+ hex characters, e.g. SHA/API hex keys).
    if token.len() >= 32 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // Generic high-entropy token: >= 20 chars, token alphabet, at least 3 classes.
    if token.len() >= 20
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-+/=".contains(&b))
    {
        let lower = token.bytes().any(|b| b.is_ascii_lowercase());
        let upper = token.bytes().any(|b| b.is_ascii_uppercase());
        let digit = token.bytes().any(|b| b.is_ascii_digit());
        let sym = token.bytes().any(|b| b"_-+/=".contains(&b));
        let classes =
            usize::from(lower) + usize::from(upper) + usize::from(digit) + usize::from(sym);
        return classes >= 3 && digit;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use enzui_ai::{OcrLine, OcrWord};

    #[test]
    fn lost_field_stays_local_even_after_a_cut() {
        let field = Sign {
            kind: Point::Blur,
            start: 0.,
            end: 1.,
            solid: true,
            anchor: None,
            from: [0.5, 0.5],
            to: [0.7, 0.55],
        };
        let old = Sign {
            from: [0., 0.],
            to: [0.2, 0.05],
            ..field
        };
        let swept = uncertain(field, Some(&old));
        assert!(swept.from[0] > 0.3 && swept.from[1] > 0.3);
        assert!(swept.to[0] < 0.8 && swept.to[1] < 0.6);
        assert!(swept.from[1] < field.from[1] && swept.to[1] > field.to[1]);
    }

    #[test]
    fn detects_private_data_without_storing_text() {
        let word = |text: &str, x, y, w, h| OcrWord {
            text: text.into(),
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            confidence: 0.99,
        };
        let page = OcrPage {
            text: String::new(),
            width: 1000,
            height: 500,
            language: "en".into(),
            model: "test".into(),
            lines: vec![
                OcrLine {
                    text: "Contact demo@example.com on YYYY-MM-DD".into(),
                    rect: Rect {
                        x: 50,
                        y: 50,
                        width: 400,
                        height: 30,
                    },
                    confidence: 0.99,
                    block: 0,
                    words: vec![
                        word("Contact", 50, 50, 80, 30),
                        word("demo@example.com", 140, 50, 180, 30),
                        word("on", 330, 50, 30, 30),
                        word("YYYY-MM-DD", 370, 50, 80, 30),
                    ],
                },
                OcrLine {
                    text: "Card 4532 1234 5678 9012".into(),
                    rect: Rect {
                        x: 50,
                        y: 120,
                        width: 300,
                        height: 30,
                    },
                    confidence: 0.99,
                    block: 1,
                    words: vec![
                        word("Card", 50, 120, 50, 30),
                        word("4532", 110, 120, 50, 30),
                        word("1234", 170, 120, 50, 30),
                        word("5678", 230, 120, 50, 30),
                        word("9012", 290, 120, 50, 30),
                    ],
                },
                OcrLine {
                    text: "Token sk-live-9f8e7d6c5b4a3210xyz".into(),
                    rect: Rect {
                        x: 50,
                        y: 200,
                        width: 380,
                        height: 30,
                    },
                    confidence: 0.99,
                    block: 2,
                    words: vec![
                        word("Token", 50, 200, 60, 30),
                        word("sk-live-9f8e7d6c5b4a3210xyz", 120, 200, 300, 30),
                    ],
                },
            ],
        };
        let found = detect_page(&page, [1000, 500], [1.0, 5.0]);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].kind, Kind::Email);
        assert_eq!(found[1].kind, Kind::Number);
        assert_eq!(found[2].kind, Kind::Key);
        assert_eq!([found[0].start, found[0].end], [1.0, 5.0]);
    }
}
