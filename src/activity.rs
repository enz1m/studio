//! What happens in a recorded picture, and where: typing, scrolling, things
//! that open and pages that change. It is read from the picture alone.

use crate::pointer::Track;
use crate::project::{POINTER, Project};
use crate::still::Span;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const RATE: u32 = 12;
const WIDTH: usize = 640;
const CELL: usize = 8;
/// Places across at which a view may begin, and the bands they are judged in.
pub const COLUMNS: usize = 320;
pub const BANDS: usize = 10;

/// Raised when the same recording would be read differently.
pub const VERSION: u32 = 24;

/// Left, top, right and bottom as fractions of the recorded picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Area(pub [f64; 4]);

impl Area {
    #[must_use]
    pub fn around(spot: [f64; 2]) -> Self {
        Self([spot[0], spot[1], spot[0], spot[1]])
    }

    #[must_use]
    pub fn width(&self) -> f64 {
        self.0[2] - self.0[0]
    }

    #[must_use]
    pub fn height(&self) -> f64 {
        self.0[3] - self.0[1]
    }

    #[must_use]
    pub fn middle(&self) -> [f64; 2] {
        [0, 1].map(|axis| f64::midpoint(self.0[axis], self.0[axis + 2]))
    }

    #[must_use]
    pub fn with(&self, other: &Self) -> Self {
        let ([a, b, c, d], [e, f, g, h]) = (self.0, other.0);
        Self([a.min(e), b.min(f), c.max(g), d.max(h)])
    }

    /// Whether this is only a line that reports at the edge, away from `work`.
    #[must_use]
    pub fn aside(&self, work: &Self) -> bool {
        let [_, top, _, bottom] = self.0;
        bottom - top < 0.12
            && (top > 0.85 || bottom < 0.15)
            && (self.middle()[1] - work.middle()[1]).abs() > 0.3
    }

    #[must_use]
    pub fn share(&self) -> f64 {
        self.width() * self.height()
    }
}

/// Something that happens in one place for a while.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deed {
    pub start: f64,
    pub end: f64,
    pub area: Area,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Layout {
    #[serde(default)]
    divider: Option<f64>,
    #[serde(default)]
    artwork: Option<Area>,
    from: f64,
    // For each band and place across, how much text a cut there would split:
    // two hexadecimal digits each.
    cuts: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    version: u32,
    #[serde(default)]
    strip: Vec<f64>,
    /// Picture changes before classifying them as typing, scrolling, etc.
    #[serde(default)]
    pub changed: Vec<Span>,
    /// Where nothing but a cursor blinks.
    #[serde(default)]
    pub blinks: Vec<Span>,
    /// Newly drawn rows and panels, even away from the last click.
    #[serde(default)]
    pub rows: Vec<Deed>,
    /// What changed itself in each of them.
    #[serde(default)]
    pub spots: Vec<Area>,
    pub typing: Vec<Deed>,
    pub scrolls: Vec<Deed>,
    /// Something of limited size appears or changes: a menu, a dialog, a list.
    pub opened: Vec<Deed>,
    /// Most of the picture becomes something else, until it stays the same.
    pub pages: Vec<Deed>,
    layouts: Vec<Layout>,
    // When text appears that nobody types, and how much.
    #[serde(default)]
    texts: Vec<(f64, u32)>,
}

const READING: [f64; 2] = [2.5, 3.5];

impl Activity {
    /// How long one looks at what has appeared between `start` and `end`.
    pub fn reading(&self, [start, end]: Span) -> f64 {
        let words = self.words([start, end]);
        if words < 1. {
            0.
        } else {
            (READING[0] + (words - 8.) / 15.).clamp(READING[0], READING[1])
        }
    }

    /// About how many words have appeared between `start` and `end`.
    #[must_use]
    pub fn words(&self, [start, end]: Span) -> f64 {
        let first = self.texts.partition_point(|(t, _)| *t < start);
        let new = self.texts[first..].iter().take_while(|(t, _)| *t <= end);
        // A word fills about four squares.
        f64::from(new.map(|(_, squares)| squares).sum::<u32>()) / 4.
    }

    fn file(project: &Project) -> PathBuf {
        project.folder.join("activity.json")
    }

    /// What an earlier look at this recording found.
    #[must_use]
    pub fn known(project: &Project) -> Option<Self> {
        let file = Self::file(project);
        let saved = file.metadata().ok()?.modified().ok()?;
        for input in [project.screen(), project.folder.join(POINTER)] {
            if input.exists() && input.metadata().ok()?.modified().ok()? > saved {
                return None;
            }
        }
        let bytes = crate::project::read_index(&file).ok()?;
        let known: Self = serde_json::from_slice(&bytes).ok()?;
        (known.version == VERSION).then_some(known)
    }

    /// A persistent boundary is a better place to end a crop than the
    /// nearest gap between letters.
    pub fn divider(&self, t: f64) -> Option<f64> {
        let next = self.layouts.partition_point(|layout| layout.from <= t);
        self.layouts.get(next.saturating_sub(1))?.divider
    }

    /// A large square illustration above the controls of a pane.
    pub fn artwork(&self, t: f64) -> Option<Area> {
        let next = self.layouts.partition_point(|layout| layout.from <= t);
        self.layouts.get(next.saturating_sub(1))?.artwork
    }

    /// Where words lie at `t`.
    #[must_use]
    pub fn ink(&self, t: f64) -> Ink {
        let next = self.layouts.partition_point(|layout| layout.from <= t);
        let cuts = self.layouts.get(next.max(1) - 1);
        let cuts = cuts.map_or("", |layout| layout.cuts.as_str());
        let mut sums = vec![0.; (BANDS + 1) * (COLUMNS + 1)];
        for band in 0..BANDS {
            let mut line = 0.;
            for column in 0..COLUMNS {
                let at = (band * COLUMNS + column) * 2;
                let digits = cuts.get(at..at + 2).unwrap_or("00");
                line += f64::from(u8::from_str_radix(digits, 16).unwrap_or(0)) / 255.;
                let here = (band + 1) * (COLUMNS + 1) + column + 1;
                sums[here] = sums[here - COLUMNS - 1] + line;
            }
        }
        Ink { sums }
    }

    /// How much text a view's edge at `x` splits between `top` and `bottom`.
    #[must_use]
    pub fn cut(&self, t: f64, x: f64, [top, bottom]: [f64; 2]) -> f64 {
        // A view may end anywhere outside the picture.
        if !(0.004..=0.996).contains(&x) {
            return 0.;
        }
        let next = self.layouts.partition_point(|layout| layout.from <= t);
        let Some(layout) = self.layouts.get(next.max(1) - 1) else {
            return 0.;
        };
        let column = ((x * COLUMNS as f64) as usize).min(COLUMNS - 1);
        let band = |y: f64| ((y.clamp(0., 1.) * BANDS as f64) as usize).min(BANDS - 1);
        let bands = band(top)..=band(bottom - 1e-6);
        let count = bands.clone().count() as f64;
        bands
            .map(|band| {
                let at = (band * COLUMNS + column) * 2;
                let digits = layout.cuts.get(at..at + 2).unwrap_or("00");
                f64::from(u8::from_str_radix(digits, 16).unwrap_or(0)) / 255.
            })
            .sum::<f64>()
            / count
    }
}

/// How words are spread over the picture at one moment.
pub struct Ink {
    sums: Vec<f64>,
}

impl Ink {
    /// How full of words `area` is.
    #[must_use]
    pub fn density(&self, area: &Area) -> f64 {
        let place = |part: f64, count: usize| (part.clamp(0., 1.) * count as f64).round() as usize;
        let [left, right] = [area.0[0], area.0[2]].map(|x| place(x, COLUMNS));
        let [top, bottom] = [area.0[1], area.0[3]].map(|y| place(y, BANDS));
        let (right, bottom) = (right.max(left + 1), bottom.max(top + 1));
        if right > COLUMNS || bottom > BANDS {
            return 0.;
        }
        let sum = |x: usize, y: usize| self.sums[y * (COLUMNS + 1) + x];
        (sum(right, bottom) - sum(left, bottom) - sum(right, top) + sum(left, top))
            / ((right - left) * (bottom - top)) as f64
    }

    /// 1 when `area` shows nothing although there is something elsewhere.
    #[must_use]
    pub fn emptiness(&self, area: &Area) -> f64 {
        const ENOUGH: f64 = 0.4;
        let usual = self.density(&Area([0., 0., 1., 1.]));
        if usual < 0.002 {
            return 0.;
        }
        (1. - self.density(area) / usual / ENOUGH).clamp(0., 1.)
    }
}

/// A small picture of one moment, for the timeline.
#[derive(Clone, Debug)]
pub struct Thumb {
    pub t: f64,
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
}

const TALL: usize = 84;
const CHANGE: u8 = 22;
const REDRAWN: u8 = 48;
const MOST: f64 = 120.;

struct Sample {
    start: f64,
    t: f64,
    boxes: Vec<Area>,
    texts: Vec<u32>,
    slid: bool,
}

// Store the small timeline pictures as a single lossless strip. A stale,
// interrupted or missing cache simply falls back to decoding the source.
pub(crate) const STRIP: &str = "timeline.png";

fn save_strip(project: &Project, thumbs: &[Thumb]) -> Option<Vec<f64>> {
    let [width, height] = thumbs.first()?.size;
    if thumbs.iter().any(|thumb| thumb.size != [width, height]) {
        return None;
    }
    let _lock = project.lock_pictures().ok()?;
    if !project.cache_allowed() {
        return None;
    }
    let mut file = tempfile::NamedTempFile::new_in(&project.folder).ok()?;
    let pixels: Vec<_> = thumbs
        .iter()
        .flat_map(|thumb| thumb.rgba.iter().copied())
        .collect();
    image::write_buffer_with_format(
        file.as_file_mut(),
        &pixels,
        width,
        height * thumbs.len() as u32,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .ok()?;
    file.persist(project.folder.join(STRIP)).ok()?;
    Some(thumbs.iter().map(|thumb| thumb.t).collect())
}

fn cached(project: &Project) -> Option<(Activity, Vec<Thumb>)> {
    let activity = Activity::known(project)?;
    if project.edit.private() {
        return Some((activity, Vec::new()));
    }
    let count = activity.strip.len();
    if count == 0 || count > MOST as usize + 1 {
        return None;
    }
    let path = project.folder.join(STRIP);
    let modified = path.metadata().ok()?.modified().ok()?;
    if modified > Activity::file(project).metadata().ok()?.modified().ok()?
        || modified < project.screen().metadata().ok()?.modified().ok()?
    {
        return None;
    }
    let reader = image::ImageReader::open(path).ok()?;
    let (width, rows) = reader.into_dimensions().ok()?;
    let height = rows / count as u32;
    if width == 0
        || width > WIDTH as u32
        || height == 0
        || height > TALL as u32
        || rows != height * count as u32
    {
        return None;
    }
    let pixels = image::open(project.folder.join(STRIP))
        .ok()?
        .into_rgba8()
        .into_raw();
    let thumbs = activity
        .strip
        .iter()
        .zip(pixels.chunks_exact((width * height * 4) as usize))
        .map(|(&t, rgba)| Thumb {
            t,
            size: [width, height],
            rgba: rgba.to_vec(),
        })
        .collect();
    Some((activity, thumbs))
}

/// Reads or computes the timeline pictures and activity.
#[must_use]
pub fn look(project: &Project) -> (Activity, Vec<Thumb>) {
    look_with_progress(project, |_| {}, |_| {})
}

pub(crate) fn look_with_progress(
    project: &Project,
    mut progress: impl FnMut(u8),
    preview: impl FnOnce(Vec<Thumb>),
) -> (Activity, Vec<Thumb>) {
    if let Some(pair) = cached(project) {
        return pair;
    }
    let duration = project.recording.duration;
    if duration >= 60. {
        // Read a small, evenly spaced set of independently decodable frames
        // first. The timeline can be used while the finer pass runs.
        let mut strip = Vec::new();
        each(project, Some(duration / 48.), |t, frame| {
            strip.push(thumb(t, frame, &Shade::of(frame)));
        });
        if !strip.is_empty() {
            preview(strip);
        }
    }
    let mut rows = Vec::new();
    let mut before: Option<Shade> = None;
    let mut samples: Vec<Sample> = Vec::new();
    let mut layouts: Vec<Layout> = Vec::new();
    let mut thumbs: Vec<Thumb> = Vec::new();
    let every = (duration / MOST).max(0.2);
    let reach = (7. * project.recording.scale * WIDTH as f64
        / f64::from(project.recording.width.max(1)))
    .round()
    .max(2.) as usize;
    // Text is only measured once it stands still and enough of it is new.
    let mut unread = 1.;

    let complete = crate::still::complete(&project.screen());
    let (mut redrawn, mut seen) = (false, 0.);
    let mut percent = 0;
    each(project, None, |t, frame| {
        let start = (t - 1. / f64::from(RATE)).max(0.);
        let done = (t / duration * 98.) as u8;
        if done > percent {
            percent = done.min(98);
            progress(percent);
        }
        let shade = Shade::of(frame);
        if thumbs.last().is_none_or(|last| t - last.t >= every) {
            thumbs.push(thumb(t, frame, &shade));
        }
        let last = std::mem::replace(&mut seen, t);
        let anew = complete.partition_point(|at| *at <= last + 0.001)
            < complete.partition_point(|at| *at <= t + 0.001);
        let limit = if anew || redrawn { REDRAWN } else { CHANGE };
        redrawn = anew;
        let boxes = before
            .as_ref()
            .map_or(Vec::new(), |old| shade.boxes(old, limit));
        let quiet = boxes.is_empty() && before.is_some();
        if boxes.is_empty() {
            if unread > 0.02 {
                // It has looked like this since the last change.
                let from = samples.last().map_or(0., |sample: &Sample| sample.t);
                let divider = shade.divider();
                layouts.push(Layout {
                    from,
                    cuts: shade.cuts(reach),
                    divider,
                    artwork: divider.and_then(|x| shade.artwork(x)),
                });
                unread = 0.;
            }
        } else {
            unread += boxes.iter().map(Area::share).sum::<f64>();
            let slid = before
                .as_ref()
                .is_some_and(|old| boxes[0].share() > 0.04 && shade.slid(old, &boxes[0]));
            if !slid {
                let mut drawn = boxes.clone();
                if let Some(old) = &before {
                    drawn.retain(|area| !shade.emptied(old, area));
                }
                let drawn = if drawn.is_empty() { &boxes } else { &drawn };
                rows.push((start, t, shade.new_rows(drawn)));
            }
            let texts = before
                .as_ref()
                .map_or(Vec::new(), |old| shade.fresh(old, &boxes));
            samples.push(Sample {
                start,
                t,
                texts,
                boxes,
                slid,
            });
        }
        // What is too faint to tell from that shows in the next picture.
        if !(anew && quiet) {
            before = Some(shade);
        }
    });
    progress(99);
    if let Some(first) = layouts.first_mut() {
        first.from = 0.;
    }
    let mut activity = sort(&samples);
    activity.version = VERSION;
    let blinks = blinking(&samples);
    let spans = |blink| {
        let kept = samples
            .iter()
            .zip(&blinks)
            .filter(move |(_, b)| **b == blink);
        kept.map(|(s, _)| [s.start, s.t]).collect()
    };
    activity.changed = crate::still::merge(spans(false));
    activity.blinks = spans(true);
    // Nobody moves the pointer while typing.
    let track = Track::read(&project.folder.join(POINTER)).unwrap_or_default();
    activity
        .typing
        .retain(|deed| !track.moves_between(deed.start + 0.35, deed.end - 0.35));
    let recording = &project.recording;
    let side = [recording.width, recording.height].map(|side| f64::from(side.max(1)));
    let presses = track.presses.iter();
    let pressed: Vec<(f64, [f64; 2])> = presses
        .filter_map(|&t| track.at(t).map(|p| (t, [p.x / side[0], p.y / side[1]])))
        .collect();
    (activity.rows, activity.spots) = news(&rows, &activity.typing, &pressed);
    activity.layouts = layouts;
    activity.texts = texts(&samples, &activity.typing);
    if duration >= 30. {
        activity.strip = save_strip(project, &thumbs).unwrap_or_default();
    }
    let _ = crate::project::write(&Activity::file(project), &activity);
    (activity, thumbs)
}

// What is drawn at one time, without the counters that follow somebody's typing.
fn news(
    rows: &[(f64, f64, Vec<[Area; 2]>)],
    typing: &[Deed],
    presses: &[(f64, [f64; 2])],
) -> (Vec<Deed>, Vec<Area>) {
    let same = |a: &Area, b: &Area| {
        [1, 3].iter().all(|&i| (a.0[i] - b.0[i]).abs() < 0.01)
            && a.0[0] < b.0[2] + 0.02
            && a.0[2] > b.0[0] - 0.02
    };
    // Places away from the line that change again and again meanwhile.
    let mut counters: Vec<Area> = Vec::new();
    for line in typing {
        let mut places: Vec<(Area, usize)> = Vec::new();
        let [left, top, _, bottom] = line.area.0;
        let first = rows.partition_point(|row| row.1 < line.start);
        let during = rows[first..].iter().take_while(|row| row.0 < line.end);
        for [area, _] in during.flat_map(|row| &row.2) {
            let level = area.0[1] < bottom + 0.02 && area.0[3] > top - 0.02;
            if area.height() > 0.05 || (level && area.0[2] > left - 0.05) {
                continue;
            }
            match places.iter_mut().find(|(old, _)| same(old, area)) {
                Some((_, times)) => *times += 1,
                None => places.push((*area, 1)),
            }
        }
        counters.extend(places.iter().filter(|(_, n)| *n > 3).map(|(area, _)| *area));
    }
    // The clock and the title at the very top change by themselves.
    let bar = |area: &Area| {
        let level = |line: &Deed| line.area.0[1] < area.0[3] && line.area.0[3] > area.0[1];
        area.0[3] < 0.055 && !typing.iter().any(level)
    };
    let mut found = (Vec::new(), Vec::new());
    for (start, end, areas) in rows {
        // The window that loses the keyboard redraws its cursor and corners.
        let next = presses.partition_point(|(t, _)| t < end);
        let press = next.checked_sub(1).map(|i| presses[i]);
        let left = |spot: &Area| {
            press.is_some_and(|(t, [x, y])| {
                let [u, v] = spot.middle();
                start - t < 0.5
                    && spot.width() < 0.03
                    && ((x - u).abs() > 0.2 || (y - v).abs() > 0.3)
            })
        };
        let new = areas.iter().copied().filter(|[area, spot]| {
            !bar(area) && !left(spot) && !counters.iter().any(|old| same(old, area))
        });
        let mut new: Vec<[Area; 2]> = new.collect();
        let largest = new.iter().map(|[_, spot]| *spot);
        if let Some(main) = largest.max_by(|a, b| a.share().total_cmp(&b.share())) {
            new.retain(|[_, spot]| !spot.aside(&main));
        }
        if let Some([area, spot]) = new
            .into_iter()
            .reduce(|a, b| [a[0].with(&b[0]), a[1].with(&b[1])])
        {
            found.0.push(Deed {
                start: *start,
                end: *end,
                area,
            });
            found.1.push(spot);
        }
    }
    found
}

// How much there is to read anew, without what is typed or counts along.
fn texts(samples: &[Sample], typing: &[Deed]) -> Vec<(f64, u32)> {
    let mut found = Vec::new();
    for sample in samples {
        let typed = typing
            .iter()
            .any(|line| line.start <= sample.t && sample.start <= line.end + 0.3);
        let new = sample.boxes.iter().zip(&sample.texts);
        let new = new.filter(|(area, _)| {
            !(typed && area.height() < 0.05) && area.0[3] > 0.055 && area.width() > 0.015
        });
        let squares: u32 = new.map(|(_, squares)| squares).sum();
        if squares > 0 {
            found.push((sample.t, squares));
        }
    }
    found
}

// Which changes are only a cursor that comes and goes in one place.
fn blinking(samples: &[Sample]) -> Vec<bool> {
    let near = |i: usize, area: &Area, later: bool| {
        let same = |b: &Area| (0..4).all(|side| (b.0[side] - area.0[side]).abs() < 0.004);
        let there = |j: &usize| {
            (0.35..0.75).contains(&(samples[*j].t - samples[i].t).abs())
                && samples[*j].boxes.iter().any(same)
        };
        if later {
            (i + 1..samples.len()).take(40).find(there)
        } else {
            (0..i).rev().take(40).find(there)
        }
    };
    let blink = |i: usize| {
        let [area] = samples[i].boxes[..] else {
            return false;
        };
        area.width() < 0.03
            && area.height() < 0.09
            && near(i, &area, false).is_some_and(|before| {
                near(before, &area, false).is_some() || near(i, &area, true).is_some()
            })
    };
    (0..samples.len()).map(blink).collect()
}

/// The most that somebody writes between two pictures.
pub const LETTERS: f64 = 0.07;

fn sort(samples: &[Sample]) -> Activity {
    let mut found = Activity::default();
    let add = |list: &mut Vec<Deed>, start: f64, t: f64, area: Area, gap: f64| match list.last_mut()
    {
        Some(last) if t - last.end < gap => {
            last.end = t;
            last.area = last.area.with(&area);
        }
        _ => list.push(Deed {
            start,
            end: t,
            area,
        }),
    };
    // Lines in which something small changes, how far it got and the letters seen.
    let mut lines: Vec<(Deed, f64, i32)> = Vec::new();
    for sample in samples {
        let all = sample
            .boxes
            .iter()
            .skip(1)
            .fold(sample.boxes[0], |all, area| all.with(area));
        let changed: f64 = sample.boxes.iter().map(Area::share).sum();
        if sample.slid {
            add(
                &mut found.scrolls,
                sample.start,
                sample.t,
                sample.boxes[0],
                0.6,
            );
            continue;
        }
        if changed > 0.3 && all.width() > 0.6 {
            add(&mut found.pages, sample.start, sample.t, all, 0.5);
            continue;
        }
        for area in &sample.boxes {
            if area.height() < 0.05 && area.width() < 0.2 {
                let line = lines.iter_mut().rev().take(12).find(|(line, ..)| {
                    let near = line.area.middle()[1] - area.middle()[1];
                    sample.t - line.end < 0.9
                        && near.abs() < 0.03
                        && area.0[0] < line.area.0[2] + 0.12
                        && area.0[2] > line.area.0[0] - 0.05
                });
                match line {
                    Some((line, reached, letters)) => {
                        let further = area.0[2] - *reached;
                        // A blinking caret stays where it is.
                        if further.abs() > 0.002 {
                            // Writing goes on to the right, what fades in goes anywhere.
                            let wrote = further > 0. && area.width() < LETTERS;
                            *letters = (*letters + if wrote { 1 } else { -1 }).max(0);
                            *reached = area.0[2];
                            line.end = sample.t;
                            if *letters == 0 {
                                line.start = sample.start;
                                line.area = *area;
                            }
                        }
                        line.area = line.area.with(area);
                    }
                    None => lines.push((
                        Deed {
                            start: sample.start,
                            end: sample.t,
                            area: *area,
                        },
                        area.0[2],
                        0,
                    )),
                }
            } else if area.share() > 0.004 {
                match found.opened.last_mut() {
                    Some(last)
                        if sample.t - last.end < 0.35
                            && last.area.with(area).share()
                                < 1.6 * (last.area.share().max(area.share())) =>
                    {
                        last.end = sample.t;
                        last.area = last.area.with(area);
                    }
                    _ => found.opened.push(Deed {
                        start: sample.start,
                        end: sample.t,
                        area: *area,
                    }),
                }
            }
        }
    }
    found.typing = lines
        .into_iter()
        .filter(|(line, _, letters)| *letters >= 3 && line.end - line.start > 0.25)
        .map(|(line, ..)| line)
        .collect();
    found.typing.sort_by(|a, b| a.start.total_cmp(&b.start));
    // One types in one place; several at once are something fading in.
    let lines = found.typing.clone();
    found.typing.retain(|deed| {
        let at_once = |other: &&Deed| other.start < deed.end && other.end > deed.start;
        lines.iter().filter(at_once).count() < 3
    });
    found
}

/// When somebody types, with the short breaks between words.
#[must_use]
pub fn typing(activity: &Activity) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for deed in &activity.typing {
        match spans.last_mut() {
            Some(last) if deed.start - last[1] < 1.2 => last[1] = last[1].max(deed.end),
            _ => spans.push([deed.start, deed.end]),
        }
    }
    spans
}

type Frame<'a> = gst_video::VideoFrameRef<&'a gst::BufferRef>;

// Hands out small pictures of the whole recording, or only complete ones
// that are `apart` seconds apart.
fn each(project: &Project, apart: Option<f64>, mut see: impl FnMut(f64, &Frame<'_>)) {
    let height = WIDTH as f64 * f64::from(project.recording.height)
        / f64::from(project.recording.width.max(1));
    let height = ((height / 2.).round() as usize * 2).max(2);
    if gst::init().is_err() {
        return;
    }
    let filter = if apart.is_some() {
        "matroskademux ! identity name=select !"
    } else {
        ""
    };
    let pipeline = gst::parse::launch(&format!(
        "filesrc name=file ! {filter} decodebin ! videorate drop-only=true max-rate={RATE} ! \
         videoconvertscale n-threads=4 ! appsink name=out sync=false max-buffers=8 \
         caps=video/x-raw,format=NV12,width={WIDTH},height={height},pixel-aspect-ratio=1/1"
    ));
    let Some(pipeline) = pipeline
        .ok()
        .and_then(|p| p.downcast::<gst::Pipeline>().ok())
    else {
        return;
    };
    if let Some(apart) = apart
        && let Some(pad) = pipeline.by_name("select").and_then(|e| e.static_pad("src"))
    {
        let next = std::sync::Mutex::new(0.);
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if let Some(buffer) = info.buffer()
                && let Some(time) = buffer.pts()
            {
                let t = time.nseconds() as f64 / 1e9;
                let mut next = next
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if t < *next || buffer.flags().contains(gst::BufferFlags::DELTA_UNIT) {
                    return gst::PadProbeReturn::Drop;
                }
                *next = t + apart;
            }
            gst::PadProbeReturn::Ok
        });
    }
    let sink = pipeline
        .by_name("out")
        .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok());
    if let (Some(file), Some(sink)) = (pipeline.by_name("file"), sink) {
        file.set_property("location", project.screen());
        if pipeline.set_state(gst::State::Playing).is_ok() {
            while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_seconds(10)) {
                let info = sample
                    .caps()
                    .and_then(|caps| gst_video::VideoInfo::from_caps(caps).ok());
                if let (Some(info), Some(buffer)) = (info, sample.buffer())
                    && let Some(at) = buffer.pts()
                    && let Ok(frame) =
                        gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
                {
                    see(at.nseconds() as f64 / 1e9, &frame);
                }
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
}

struct Shade {
    width: usize,
    height: usize,
    light: Vec<u8>,
}

impl Shade {
    fn of(frame: &Frame<'_>) -> Self {
        let (width, height) = (frame.width() as usize, frame.height() as usize);
        let stride = frame.plane_stride()[0].unsigned_abs() as usize;
        let plane = frame.plane_data(0).unwrap_or_default();
        let light = plane
            .chunks(stride.max(1))
            .take(height)
            .flat_map(|row| row.iter().take(width).copied())
            .collect();
        Self {
            width,
            height,
            light,
        }
    }

    fn row(&self, y: usize) -> &[u8] {
        &self.light[y * self.width..(y + 1) * self.width]
    }

    // A changed glyph may be the last letter of a much longer line. Walk
    // both ways over neighbouring strokes, stopping at a gutter. Use the
    // union when several disconnected words arrive in the same picture.
    fn new_rows(&self, boxes: &[Area]) -> Vec<[Area; 2]> {
        boxes
            .iter()
            .filter_map(|&area| {
                let [l, t, r, b] = area.0;
                let h = area.height() * self.height as f64;
                if h < 2. || area.height() > 0.18 || area.width() < 0.003 {
                    return None;
                }
                let top = (t * self.height as f64) as usize;
                let bottom = ((b * self.height as f64).ceil() as usize).min(self.height);
                let mut left = (l * self.width as f64) as usize;
                let mut right = (r * self.width as f64).ceil() as usize;
                let gap = (h as usize).clamp(10, 32);
                let ink = |x: usize| {
                    (top..bottom).any(|y| {
                        let row = self.row(y);
                        row[x].abs_diff(row[x - 1]) > CHANGE
                    })
                };
                // Another window beside it has another shade.
                let mut shades: Vec<u8> = Vec::new();
                let mut shade = |from: usize, to: usize| {
                    shades.clear();
                    shades.extend((top..bottom).flat_map(|y| &self.row(y)[from..to]));
                    let middle = shades.len() / 2;
                    *shades.select_nth_unstable(middle).1
                };
                let own = shade(left, right);
                let mut beside = |x: usize| shade(x, x + 1).abs_diff(own) > 60;
                for x in (1..left).rev() {
                    if left - x > gap {
                        break;
                    }
                    if ink(x) && !beside(x) {
                        left = x - 1;
                    }
                }
                let start = right;
                for x in start..self.width {
                    if x - right > gap {
                        break;
                    }
                    if ink(x) && !beside(x) {
                        right = x + 1;
                    }
                }
                // Ignore isolated caret blinks with no neighbouring text.
                (right - left >= 7).then_some([
                    Area([
                        left as f64 / self.width as f64,
                        t,
                        right as f64 / self.width as f64,
                        b,
                    ]),
                    area,
                ])
            })
            .collect()
    }

    // Where the picture differs from the one before, largest first.
    fn boxes(&self, old: &Self, limit: u8) -> Vec<Area> {
        let (across, down) = (self.width / CELL, self.height.div_ceil(CELL));
        let mut changed = vec![false; across * down];
        for y in 0..self.height {
            let rows = self.row(y).as_chunks::<CELL>().0.iter();
            for (x, (new, old)) in rows.zip(old.row(y).as_chunks::<CELL>().0).enumerate() {
                let most = new.iter().zip(old).map(|(a, b)| a.abs_diff(*b)).max();
                changed[y / CELL * across + x] |= most > Some(limit);
            }
        }
        let mut boxes = Vec::new();
        for start in 0..changed.len() {
            if !changed[start] {
                continue;
            }
            let mut open = vec![start];
            changed[start] = false;
            let mut area = [across, down, 0, 0];
            while let Some(cell) = open.pop() {
                let (x, y) = (cell % across, cell / across);
                area = [
                    area[0].min(x),
                    area[1].min(y),
                    area[2].max(x + 1),
                    area[3].max(y + 1),
                ];
                for y in y.saturating_sub(2)..(y + 3).min(down) {
                    for x in x.saturating_sub(2)..(x + 3).min(across) {
                        if std::mem::take(&mut changed[y * across + x]) {
                            open.push(y * across + x);
                        }
                    }
                }
            }
            let part = |place: usize, whole: usize| (place as f64 / whole as f64).min(1.);
            let mut area = area.map(|cells| cells * CELL);
            area[2] = area[2].min(self.width);
            area[3] = area[3].min(self.height);
            if area[3] - area[1] <= 3 * CELL {
                // A letter is smaller than a cell.
                let mut exact = [usize::MAX, usize::MAX, 0, 0];
                for y in area[1]..area[3] {
                    for x in area[0]..area[2] {
                        if self.row(y)[x].abs_diff(old.row(y)[x]) > limit {
                            exact = [
                                exact[0].min(x),
                                exact[1].min(y),
                                exact[2].max(x + 1),
                                exact[3].max(y + 1),
                            ];
                        }
                    }
                }
                // The rounded edges of windows shimmer in lines this thin.
                if exact[3] - exact[1] < 2 {
                    continue;
                }
                area = exact;
            }
            boxes.push(Area([
                part(area[0], self.width),
                part(area[1], self.height),
                part(area[2], self.width),
                part(area[3], self.height),
            ]));
        }
        boxes.sort_by(|a, b| b.share().total_cmp(&a.share()));
        boxes.truncate(8);
        boxes
    }

    // Whether letters only went away there, as where a word was that did not
    // fit into its line.
    fn emptied(&self, old: &Self, area: &Area) -> bool {
        let [left, top, right, bottom] = area.0;
        let across = [left, right].map(|x| (x * self.width as f64) as usize);
        let down = [top, bottom].map(|y| (y * self.height as f64) as usize);
        let strokes = |shade: &Self| {
            let rows = (down[0]..down[1]).map(|y| {
                let row = &shade.row(y)[across[0]..across[1]];
                row.windows(2).filter(|p| p[0].abs_diff(p[1]) > 20).count()
            });
            rows.sum::<usize>()
        };
        area.height() < 0.05 && strokes(self) * 4 < strokes(old)
    }

    // In how many squares of each area there are other letters than before.
    fn fresh(&self, old: &Self, areas: &[Area]) -> Vec<u32> {
        let stroke = |shade: &Self, x: usize, y: usize| {
            let row = shade.row(y);
            row[x].abs_diff(row[x - 1]) > 20
        };
        let squares = |area: &Area| {
            let [left, top, right, bottom] = area.0;
            let across = [left, right].map(|x| (x * self.width as f64) as usize);
            let down = [top, bottom].map(|y| (y * self.height as f64) as usize);
            let mut count = 0;
            for y in (down[0]..down[1]).step_by(CELL) {
                for x in (across[0].max(1)..across[1]).step_by(CELL) {
                    let (mut all, mut new) = (0, 0);
                    for y in y..(y + CELL).min(down[1]) {
                        for x in x..(x + CELL).min(across[1]) {
                            if stroke(self, x, y) {
                                all += 1;
                                new += u32::from(!stroke(old, x, y));
                            }
                        }
                    }
                    count += u32::from(all > 3 && new * 2 > all);
                }
            }
            count
        };
        areas.iter().map(squares).collect()
    }

    fn slid(&self, old: &Self, area: &Area) -> bool {
        let pixels = |v: f64, whole: usize| (v * whole as f64) as usize;
        let (left, right) = (pixels(area.0[0], self.width), pixels(area.0[2], self.width));
        let (top, bottom) = (
            pixels(area.0[1], self.height),
            pixels(area.0[3], self.height),
        );
        let reach = ((bottom - top) / 2).min(160) as isize;
        let off = |by: isize| -> f64 {
            let (mut sum, mut count) = (0_u64, 0_u64);
            for y in (top..bottom).step_by(3) {
                let from = y as isize + by;
                if from < top as isize || from >= bottom as isize {
                    continue;
                }
                let (new, old) = (self.row(y), old.row(from as usize));
                for x in (left..right).step_by(3) {
                    sum += u64::from(new[x].abs_diff(old[x]));
                    count += 1;
                }
            }
            sum as f64 / count.max(1) as f64
        };
        let still = off(0);
        let best = (-reach..=reach)
            .filter(|by| *by != 0)
            .map(off)
            .fold(f64::MAX, f64::min);
        still > 1.5 && best < still * 0.45
    }

    // Paired vertical edges of a large, centred square above a control row.
    // The surrounding tint may change with the artwork, so compare locally.
    fn artwork(&self, divider: f64) -> Option<Area> {
        if !(0.32..=0.68).contains(&divider) || self.height < 80 {
            return None;
        }
        let w = self.width as f64;
        let h = self.height as f64;
        for (left, right) in [(divider, 1.), (0., divider)] {
            let middle = ((left + right) * w / 2.).round() as usize;
            let limit = ((right - left) * w * 0.46).min(h * 0.29) as usize;
            for radius in ((h * 0.15) as usize..=limit).rev() {
                let (a, b) = (middle - radius, middle + radius);
                if a < 3 || b + 3 >= self.width {
                    continue;
                }
                let mut top = None;
                let mut bottom = 0;
                let mut votes = 0;
                for y in (self.height / 24..self.height * 2 / 3).step_by(2) {
                    let row = self.row(y);
                    if row[a - 3].abs_diff(row[a + 3]) > 7 && row[b - 3].abs_diff(row[b + 3]) > 7 {
                        top.get_or_insert(y);
                        bottom = y;
                        votes += 1;
                    }
                }
                if let Some(y) = top
                    && y < self.height / 4
                    && votes * 3 >= radius * 2
                    && (bottom - y).abs_diff(2 * radius) < radius / 3
                {
                    return Some(Area([
                        a as f64 / w,
                        y as f64 / h,
                        b as f64 / w,
                        bottom as f64 / h,
                    ]));
                }
            }
        }
        None
    }

    fn divider(&self) -> Option<f64> {
        // Compare narrow strips at the same column down the picture.
        // Count agreement in direction so a busy photo cannot win on detail.
        let step = (self.height / 80).max(1);
        let rows = (self.height / 12..self.height * 11 / 12).step_by(step);
        let minimum = rows.clone().count() * 2 / 3;
        (self.width / 7..self.width * 6 / 7)
            .map(|x| {
                let mut votes = 0_i32;
                for y in rows.clone() {
                    let row = self.row(y);
                    let difference = i32::from(row[x + 2]) - i32::from(row[x - 2]);
                    if difference.abs() >= 5 {
                        votes += difference.signum();
                    }
                }
                (votes.unsigned_abs() as usize, x)
            })
            .max()
            .filter(|(votes, _)| *votes > minimum)
            .map(|(_, x)| x as f64 / self.width as f64)
    }

    fn cuts(&self, reach: usize) -> String {
        use std::fmt::Write as _;
        let mut split = vec![0_u32; COLUMNS * BANDS];
        let mut rows = [0_u32; BANDS];
        // How many strokes lie to the left of each place in a row.
        let mut strokes = vec![0_u32; self.width + 1];
        for y in 0..self.height {
            let row = self.row(y);
            for x in 0..self.width {
                // Horizontal edges also count inside grid thumbnails.
                let stroke = (x > 0 && row[x].abs_diff(row[x - 1]) > 20)
                    || (y > 0 && row[x].abs_diff(self.row(y - 1)[x]) > 20);
                strokes[x + 1] = strokes[x] + u32::from(stroke);
            }
            let band = y * BANDS / self.height;
            rows[band] += 1;
            for column in 0..COLUMNS {
                let x = (column * self.width + self.width / 2) / COLUMNS;
                let (low, high) = (x.saturating_sub(reach), (x + reach).min(self.width));
                let (before, after) = (strokes[x] - strokes[low], strokes[high] - strokes[x]);
                split[band * COLUMNS + column] += u32::from(before > 0 && after > 0);
            }
        }
        let mut text = String::with_capacity(COLUMNS * BANDS * 2);
        for (at, split) in split.iter().enumerate() {
            // A third of all rows is as full as text gets.
            let part = split * 255 * 3 / rows[at / COLUMNS].max(1);
            let _ = write!(text, "{:02x}", part.min(255));
        }
        text
    }
}

fn thumb(t: f64, frame: &Frame<'_>, shade: &Shade) -> Thumb {
    let height = TALL.min(shade.height);
    let width = (shade.width * height / shade.height).max(1);
    let stride = frame.plane_stride()[1].unsigned_abs() as usize;
    let colours = frame.plane_data(1).unwrap_or_default();
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        let (top, bottom) = (
            row * shade.height / height,
            ((row + 1) * shade.height / height).min(shade.height),
        );
        for column in 0..width {
            let (left, right) = (
                column * shade.width / width,
                ((column + 1) * shade.width / width).min(shade.width),
            );
            let (mut light, mut count) = (0_u32, 0_u32);
            for y in top..bottom.max(top + 1) {
                for value in &shade.row(y)[left..right.max(left + 1)] {
                    light += u32::from(*value);
                    count += 1;
                }
            }
            let at = top / 2 * stride + left / 2 * 2;
            let colour = |n: usize| f32::from(colours.get(at + n).copied().unwrap_or(128)) - 128.;
            let (y, u, v) = (
                (light as f32 / count as f32 - 16.) * 1.164,
                colour(0),
                colour(1),
            );
            for value in [y + 1.793 * v, y - 0.213 * u - 0.533 * v, y + 2.112 * u] {
                rgba.push(value.clamp(0., 255.) as u8);
            }
            rgba.push(255);
        }
    }
    Thumb {
        t,
        size: [width as u32, height as u32],
        rgba,
    }
}

#[test]
fn more_text_takes_longer_to_read() {
    let activity = Activity {
        texts: vec![(1., 12), (4., 300)],
        ..Activity::default()
    };
    assert_eq!(activity.reading([0., 0.5]), 0.);
    assert_eq!(activity.reading([0.5, 2.]), READING[0]);
    assert_eq!(activity.reading([3., 5.]), READING[1]);
}
