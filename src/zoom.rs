//! Automatic zooms and the camera's movement through the finished video.

use crate::activity::{Activity, Area, COLUMNS, Deed, LETTERS};
use crate::pointer::{PointerPath, Rest, Track, sample};
use crate::project::{Background, Edit, Focus, Pace, Recording, Zoom};
use crate::still::Span;

/// Camera positions per second of the finished video.
pub const RATE: f64 = 120.;

// How early a zoom starts before something happens, and how long it stays.
const LEAD: f64 = 0.6;
const TOGETHER: f64 = 3.;
const QUIET: f64 = 0.8;
const SHORT: f64 = 1.3;
const RUSHED: f64 = 1.3;
// The enlargement for a click or typing, for a longer look and for scrolling,
// and the least worth having.
const CLOSEST: f64 = 2.1;
const RESTING: f64 = 1.8;
const SCROLLING: f64 = 1.5;
const LEGIBLE: f64 = 1.5;

/// The place of the video that the camera has in its middle, and how much it is
/// enlarged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
}

/// Where the recorded picture lies in the video. The video's shorter side is 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stage {
    pub canvas: [f64; 2],
    /// Left, top, width and height of the picture before zooming.
    pub frame: [f64; 4],
    /// The sides and the top of what is drawn around the picture, and how much
    /// rounder it makes the picture.
    pub rim: [f64; 3],
    /// The space kept around the picture.
    pub pad: f64,
    /// Shown whole, the picture leaves much of the video empty.
    pub tight: bool,
}

impl Stage {
    #[must_use]
    pub fn of(edit: &Edit, recording: &Recording) -> Self {
        let style = &edit.style;
        let ratio = style.shape.ratio(recording);
        let pad = if style.background == Background::None {
            0.
        } else {
            f64::from(style.padding)
        };
        let picture = [f64::from(recording.width), f64::from(recording.height)];
        Self::new(
            [ratio.max(1.), (1. / ratio).max(1.)],
            picture,
            pad,
            style.frame.rim(recording),
        )
    }

    #[must_use]
    pub fn new(canvas: [f64; 2], picture: [f64; 2], pad: f64, rim: [f64; 3]) -> Self {
        let short = picture[0].min(picture[1]);
        let [side, top, _] = rim.map(|part| part * short);
        let outer = [picture[0] + 2. * side, picture[1] + side + top];
        let room = canvas.map(|side| side - 2. * pad);
        let [x, y] = [room[0] / outer[0], room[1] / outer[1]];
        let whole = x.min(y);
        let [width, height] = picture.map(|side| side * whole);
        Self {
            canvas,
            frame: [
                (canvas[0] - width) / 2.,
                (canvas[1] - height + (top - side) * whole) / 2.,
                width,
                height,
            ],
            rim: rim.map(|part| part * short * whole),
            pad,
            // A tall video of something wide would be mostly empty.
            tight: x < y && y / x > 1.5,
        }
    }

    /// Left, top, width and height of the picture with what is drawn around it.
    #[must_use]
    pub fn outer(&self) -> [f64; 4] {
        let ([left, top, width, height], [side, bar, _]) = (self.frame, self.rim);
        [
            left - side,
            top - bar,
            width + 2. * side,
            height + side + bar,
        ]
    }

    fn filling(&self) -> f64 {
        ((self.canvas[1] - 2. * self.pad) / self.outer()[3]).clamp(1., 3.)
    }

    // Anchor the outside window edge. A title can start well before
    // the pointer, and the query can run right up to the pane boundary.
    fn pane(&self, x: f64, border: f64) -> ([f64; 2], f64) {
        let left = x < border;
        let width = if left { border } else { 1. - border };
        let scale = (self.canvas[0] - self.pad) / (width * self.frame[2] + self.rim[0]);
        (
            [if left { 0. } else { 1. }, 0.5],
            scale.clamp(1., self.filling()),
        )
    }

    fn fit(&self, area: &Area) -> f64 {
        let sides = [area.width(), area.height()].map(|side| side.max(0.01));
        let fit = |axis: usize| FILLED * self.canvas[axis] / (self.frame[axis + 2] * sides[axis]);
        fit(0).min(fit(1))
    }

    fn seen(&self, scale: f64) -> [f64; 2] {
        [0, 1].map(|axis| (self.canvas[axis] / (self.frame[axis + 2] * scale)).min(1.))
    }

    /// The place in the video of a spot given in fractions of the picture.
    #[must_use]
    pub fn place(&self, spot: [f64; 2]) -> [f64; 2] {
        [0, 1].map(|axis| self.frame[axis] + spot[axis] * self.frame[axis + 2])
    }

    /// The nearest middle that shows no more than the usual space beyond the
    /// edges of the picture.
    pub fn hold(&self, middle: [f64; 2], scale: f64) -> [f64; 2] {
        let outer = self.outer();
        [0, 1].map(|axis| {
            let (from, length) = (outer[axis], outer[axis + 2]);
            let inset = (self.canvas[axis] / 2. - self.pad) / scale;
            let (low, high) = (from + inset, from + length - inset);
            if low >= high {
                return from + length / 2.;
            }
            let middle = middle[axis].clamp(low, high);
            // A sliver of the background looks like a fault, so end at the edge.
            let half = self.canvas[axis] / 2. / scale;
            let (first, last) = (from + half, from + length - half);
            let sliver = self.pad / 4. / scale;
            if first > last {
                // Room on both sides, about the same on each if there is little.
                if (first - middle).min(middle - last) < sliver {
                    from + length / 2.
                } else {
                    middle
                }
            } else if (first - sliver..first).contains(&middle) {
                first
            } else if (last..last + sliver).contains(&middle) {
                last
            } else {
                middle
            }
        })
    }
}

/// Makes the automatic zooms again and leaves the others alone.
pub fn renew(
    edit: &mut Edit,
    recording: &Recording,
    track: &Track,
    path: &PointerPath,
    activity: &Activity,
) {
    let presses = clicks(&track.presses, &edit.marks);
    let stage = Stage::of(edit, recording);
    let size = [f64::from(recording.width), f64::from(recording.height)];
    // A background app's title bar can repaint on every keystroke.
    // Prefer a growing line at the last click over a simultaneous thin
    // horizontal strip elsewhere. Also works on cached analyses.
    // A one-pixel highlight moving through a preview is too short to
    // be a row of letters. Measure in source pixels at the desktop scale.
    let stripe = |d: &Deed| d.area.height() * size[1] < 3. * recording.scale;
    let mut filtered;
    let activity = if activity
        .typing
        .iter()
        .any(|d| stripe(d) || (d.area.width() > 0.3 && d.area.height() < 0.025))
    {
        filtered = activity.clone();
        filtered.typing.retain(|d| {
            if stripe(d) {
                return false;
            }
            if d.area.width() <= 0.3 || d.area.height() >= 0.025 {
                return true;
            }
            let Some(&press) = presses.iter().rev().find(|t| **t <= d.start) else {
                return true;
            };
            let [px, py] = path.at(press);
            let near = |line: &Deed| {
                let [x, y] = line.area.middle();
                (px / size[0] - x).abs() < 0.16 && (py / size[1] - y).abs() < 0.15
            };
            near(d)
                || !activity.typing.iter().any(|line| {
                    line.start >= press && line.start < d.end && line.end > d.start && near(line)
                })
        });
        &filtered
    } else {
        activity
    };
    let made = plan(edit, activity, &presses, path, size, &stage);
    edit.zooms.retain(|zoom| !zoom.automatic);
    let free = |new: &Zoom| {
        let mut own = edit.zooms.iter();
        own.all(|old| new.end <= old.start || new.start >= old.end)
    };
    let made: Vec<Zoom> = made.into_iter().filter(free).collect();
    edit.zooms.extend(made);
    edit.zooms.sort_by(|a, b| a.start.total_cmp(&b.start));
}

// Something worth looking at, in seconds of the finished video.
#[derive(Clone, Copy, Debug)]
struct Event {
    start: f64,
    end: f64,
    area: Area,
    scale: f64,
}

// Something that has to be in the picture, in seconds of the finished video.
#[derive(Clone, Copy, Debug)]
struct Must {
    start: f64,
    until: f64,
    area: Area,
    legible: Option<f64>,
}

const READ: f64 = 1.5;
const WROTE: f64 = 0.6;
const TALLEST: f64 = 1.5;
// How long before something is seen the camera sets off for it.
const AHEAD: f64 = 0.35;
// How far one goes in for typing: until a line takes this part of the height.
const LINE: f64 = 0.1;
const TYPING: [f64; 2] = [1.5, 2.65];
const STILL: f64 = 2.8;
const MOVE: f64 = 1.2;
const TEAR: f64 = 4.;
// So soon after its first letter one may still come closer to a line.
const BEGUN: f64 = 1.;
// The camera may also move along a line that is too long to be read in one
// view, where both parts are at least this large.
const PAN: f64 = 0.8;
const CLOSE: f64 = 1.8;
// A longer view is made of several alike, so that long videos take no longer
// to plan for each second.
const LONGEST: f64 = 60.;
const LITTLE: f64 = 1.15;
// The part of the view that what matters may fill.
const FILLED: f64 = 0.92;

fn musts(
    edit: &Edit,
    activity: &Activity,
    clicks: &[f64],
    path: &PointerPath,
    size: [f64; 2],
    stage: &Stage,
) -> Vec<Must> {
    let mut found: Vec<Must> = Vec::new();
    // How far the line of each row will reach.
    let mut lines: Vec<(f64, f64, f64)> = Vec::new();
    let mut reach: Vec<f64> = Vec::new();
    for (row, spot) in activity.rows.iter().zip(&activity.spots).rev() {
        let top = row.area.0[1];
        let same = |(at, start, _): &&mut (f64, f64, f64)| {
            (*at - top).abs() < 0.015 && *start - row.end < 2.5
        };
        let line = lines.iter_mut().rev().take(4).find(same);
        reach.push(match line {
            Some((_, start, right)) => {
                *start = row.start;
                *right = right.max(spot.0[2]);
                *right
            }
            None => {
                lines.push((top, row.start, spot.0[2]));
                spot.0[2]
            }
        });
    }
    let rows = activity.rows.iter().zip(&activity.spots);
    for ((row, spot), reach) in rows.zip(reach.into_iter().rev()) {
        // Nobody types while the pointer moves.
        let [[a, b], [c, d]] = [row.start - 0.15, row.end].map(|t| path.at(t));
        let moves = (a - c).abs().max((b - d).abs()) > 0.004 * size[0];
        let written = spot.width() < LETTERS && spot.height() < 0.12 && !moves;
        let sides = [0, 1].map(|axis| (spot.0[axis + 2] - spot.0[axis]) * size[axis]);
        // A divider or a progress bar.
        if sides[0] > 50. * sides[1] {
            continue;
        }
        let line = row.area.height() * stage.frame[3] / stage.canvas[1];
        let scale = (LINE / line.max(0.001)).clamp(TYPING[0], TYPING[1]);
        let mut area = row.area;
        // Of a line that gets too long only the last words.
        let most = stage.seen(scale)[0] * 0.35;
        let mut whole = area;
        whole.0[2] = whole.0[2].max(reach);
        if written && stage.fit(&whole) < CLOSE && area.width() > most {
            area.0[0] = area.0[0].max(spot.0[2] - most);
            area.0[2] = area.0[2].min(area.0[0] + most);
        }
        if spot.height() > 0.35 && spot.width() < 0.35 {
            // The heading over a page that empties stays as it was.
            area.0[1] = (area.0[1] - 0.12).max(0.);
        }
        if spot.width() > 0.94 && spot.height() < 0.08 {
            // What a bar across the window holds starts at its left.
            area.0[2] = area.0[2].min(area.0[0] + 0.6);
        }
        let start = edit.video_time(row.start);
        let end = edit.video_time(row.end);
        found.push(Must {
            start,
            until: end + if written { WROTE } else { READ },
            area,
            legible: written.then_some(scale),
        });
    }
    if stage.tight {
        // A wide chooser may paint its options before the query changes.
        for panel in activity.pages.iter().chain(&activity.opened) {
            let [width, height] = [panel.area.width(), panel.area.height()];
            if (0.35..0.9).contains(&width) && height > 0.12 {
                // When a result row spans the query and its adjacent
                // previews, fit that row instead of an unrelated sidebar.
                let first = activity.rows.partition_point(|r| r.end < panel.start);
                let result = activity.rows[first..]
                    .iter()
                    .take_while(|r| r.start <= panel.end + 0.25)
                    .find(|r| r.area.width() > 0.4 && r.area.0[1] < 0.12);
                found.push(Must {
                    start: edit.video_time(panel.start),
                    until: edit.video_time(panel.end) + READ,
                    area: result.map_or(panel.area, |r| r.area),
                    legible: None,
                });
            }
        }
    }
    for &click in clicks {
        let [x, y] = path.at(click);
        let at = edit.video_time(click);
        found.push(Must {
            start: at - 0.1,
            until: at + 0.25,
            area: Area::around([x / size[0], y / size[1]]),
            legible: None,
        });
    }
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    // When all has changed, what comes next tells where to look.
    for i in 1..found.len() {
        let (before, next) = found.split_at_mut(i);
        let (all, next) = (&mut before[i - 1], &next[0]);
        if stage.fit(&all.area) < LITTLE && stage.fit(&next.area) >= LITTLE {
            all.until = all.until.min(next.start.max(all.until - READ + 0.3));
        }
    }
    found
}

// Something to be shown: when, what, and how close one wants to be.
#[derive(Clone, Copy, Debug)]
struct Sight {
    start: f64,
    until: f64,
    area: Area,
    close: f64,
    written: bool,
    wide: bool,
}

const RESIZE: f64 = 0.3;
const SMALL: f64 = 0.6;
const READABLE: f64 = 1.6;
const WHOLE: f64 = 1.7;
// Lines written this shortly before stay in view above the one in work.
const LINES: f64 = 45.;

// Everything that happens, in seconds of the finished video.
fn sights(
    edit: &Edit,
    activity: &Activity,
    clicks: &[f64],
    path: &PointerPath,
    size: [f64; 2],
    stage: &Stage,
) -> Vec<Sight> {
    let least = stage.filling().min(TALLEST);
    let room = stage.seen(least)[0] * FILLED;
    let mut found: Vec<Sight> = Vec::new();
    let mut add = |start: f64, until: f64, mut area: Area, close: f64, written: bool| {
        let mut close = if stage.tight { stage.filling() } else { close };
        let [x, y] = area.middle();
        if stage.tight && area.width() < 0.001 && y < 0.07 && (x - 0.5).abs() > 0.44 {
            // The button that closes something needs no look.
            return;
        }
        let wide = stage.tight && area.width() > room;
        if wide {
            // Too wide for a tall video, which then shows the middle of it.
            let [x, _] = area.middle();
            area = Area([x - 0.08, area.0[1], x + 0.08, area.0[3]]);
            close = least;
        }
        found.push(Sight {
            start,
            until,
            area,
            wide,
            close: close.min(stage.fit(&area)).max(1.),
            written,
        });
    };
    let must = musts(edit, activity, clicks, path, size, stage);
    for (n, m) in must.iter().enumerate() {
        let mut area = m.area;
        if let Some(close) = m.legible {
            // What was written just above belongs to it.
            for old in must[..n].iter().rev() {
                if m.start - old.start > LINES || stage.fit(&old.area) < LITTLE {
                    break;
                }
                let beside = old.area.0[0] < area.0[2] && old.area.0[2] > m.area.0[0] - 0.1;
                let above = (area.0[1] - old.area.0[3]).max(0.) < 0.1;
                let mut both = area;
                both.0[1] = both.0[1].min(old.area.0[1]);
                if old.legible.is_some()
                    && beside
                    && above
                    && stage.seen(close)[1] * FILLED * 0.8 > both.height()
                {
                    area = both;
                }
            }
        }
        // A press alone is no reason to go there, what comes of it is.
        let close = m
            .legible
            .unwrap_or(if area.width() < 0.001 { 1. } else { RESTING });
        add(m.start, m.until, area, close, m.legible.is_some());
    }
    for deed in &activity.scrolls {
        // The part that is read, not the whole page.
        let mut area = deed.area;
        if area.width() > 0.75 || area.height() > 0.5 {
            let [x, y] = path.at(deed.start);
            let [x, y] = [x / size[0], y / size[1]];
            let [l, t, r, b] = area.0;
            let over = x > l && x < r && y > t && y < b && !path.points.is_empty();
            let y = if over { y } else { area.middle()[1] };
            area = Area([
                l.max(0.02),
                (y - 0.12).max(t),
                r.min(0.98),
                (y + 0.12).min(b),
            ]);
        }
        let [start, end] = [deed.start, deed.end].map(|t| edit.video_time(t));
        add(start, end + READ, area, SCROLLING, false);
    }
    let known: Vec<f64> = activity
        .typing
        .iter()
        .chain(&activity.scrolls)
        .map(|d| d.start)
        .chain(clicks.iter().copied())
        .map(|t| edit.video_time(t))
        .collect();
    for event in events(edit, path, clicks, activity, size) {
        if known.iter().any(|t| (t - event.start).abs() < 0.001) {
            continue;
        }
        let [x, y] = event.area.middle();
        let near = Area([x - 0.12, y - 0.12, x + 0.12, y + 0.12]);
        let at = edit.source_time(event.start);
        if event.area.width() < 0.001 && activity.ink(at).emptiness(&near) > 0.5 {
            continue;
        }
        add(event.start, event.end + 0.3, event.area, event.scale, false);
    }
    for deed in activity.opened.iter().chain(&activity.pages) {
        let [start, end] = [deed.start, deed.end].map(|t| edit.video_time(t));
        let span = [deed.start - 0.05, deed.end + 0.1];
        let read = activity.reading(span);
        // Windows that change their shade say nothing new.
        let share = deed.area.share();
        if share > 0.25 && activity.words(span) < 20. * share {
            continue;
        }
        add(start, end + READ.max(read), deed.area, RESTING, false);
    }
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    // What only reports at the edge is no reason to go there.
    let mut work: Option<Area> = None;
    found.retain(|s| {
        let point = s.area.width() < 0.001;
        if !s.written && !point {
            let bar = s.area.0[3] < 0.055;
            if bar || work.is_some_and(|work| s.area.aside(&work)) {
                return false;
            }
        }
        if s.close >= LITTLE || point {
            work = Some(s.area);
        }
        true
    });
    // A mark on a chart belongs to all of the chart.
    let whole = found.clone();
    for (i, sight) in found.iter_mut().enumerate() {
        if sight.written || sight.area.width() < 0.001 {
            continue;
        }
        for old in whole[..i].iter().rev() {
            // What was scrolled or turned away is gone.
            if sight.start - old.start > LINES || old.area.height() > 0.7 {
                break;
            }
            let [[a, b, c, d], [e, f, g, h]] = [old.area.0, sight.area.0];
            let inside = a < e + 0.02 && b < f + 0.1 && c > g - 0.02 && d > h - 0.02;
            let area = sight.area.with(&old.area);
            let block = old.area.width() > 0.3 && old.area.height() > 0.1 && !old.written;
            if inside && block && (!stage.tight || area.width() <= room) {
                sight.close = sight.close.min(stage.fit(&area).max(1.));
                sight.area = area;
            }
        }
    }
    if stage.tight {
        // First where it was pressed, then what came of it.
        for i in 1..found.len() {
            let press = found[..i]
                .iter()
                .rev()
                .take(6)
                .find(|p| p.area.width() < 0.001 && found[i].start - p.start < 0.5);
            if let Some(press) = press.copied()
                && press.area.with(&found[i].area).width() > room
            {
                found[i].start = press.until + 0.3;
            }
        }
        found.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    // When all has changed, what comes next tells where to look.
    for i in 1..found.len() {
        let (before, next) = found.split_at_mut(i);
        let (all, next) = (&mut before[i - 1], &next[0]);
        if all.close < LITTLE && all.area.width() > 0.001 && next.close >= LITTLE {
            all.until = all.until.min(next.start.max(all.until - READ + 0.3));
        }
    }
    found
}

// The camera for all that happens: as few steady views as possible, each with
// everything in it that changes meanwhile, and as close as that allows.
fn plan(
    edit: &Edit,
    activity: &Activity,
    clicks: &[f64],
    path: &PointerPath,
    size: [f64; 2],
    stage: &Stage,
) -> Vec<Zoom> {
    let length = edit.length();
    let sights = sights(edit, activity, clicks, path, size, stage);
    let least = if stage.tight {
        stage.filling().min(TALLEST)
    } else {
        1.
    };
    let still = if stage.tight { 0.6 * STILL } else { STILL };
    let count = sights.len();
    // Everything is shown first.
    let opening = if stage.tight {
        0.
    } else {
        length.min(4.) * 0.25
    };
    let begins = |n: usize| match n {
        0 if stage.tight => 0.,
        n if n == count => length,
        n => (sights[n].start - AHEAD).clamp(opening, length),
    };
    let size_of = |area: &Area, close: f64| {
        let scale = close.min(stage.fit(area));
        if stage.tight {
            let across = FILLED * stage.canvas[0] / (stage.frame[2] * area.width().max(0.01));
            close.min(across).max(least)
        } else if scale < LITTLE {
            1.
        } else {
            scale
        }
    };
    // What came shortly before still has to be read.
    let earlier: Vec<Option<(Area, f64)>> = (0..count)
        .map(|from| {
            let begin = begins(from);
            sights[..from]
                .iter()
                .rev()
                .take(40)
                .filter(|s| {
                    // Who writes on elsewhere looks there.
                    let read = s.until > begin + 0.3 && !s.written;
                    let next = &sights[from];
                    read && !(next.written && next.start - s.start > READ)
                })
                .map(|s| (s.area, s.close))
                .reduce(|a, b| (a.0.with(&b.0), a.1.max(b.1)))
        })
        .collect();
    let within = |n: usize| {
        let line = |s: &&Sight| s.written;
        let near = |a: &Sight, b: &Sight| (a.area.0[3] - b.area.0[3]).abs() < 0.015;
        n > 0
            && n < count
            && sights[n].written
            && sights[..n]
                .iter()
                .rev()
                .take(8)
                .filter(line)
                .any(|old| near(old, &sights[n]) && sights[n].start - (old.until - WROTE) < 1.5)
            && sights[..n]
                .iter()
                .rev()
                .take_while(|old| sights[n].start - old.start < 4.)
                .filter(line)
                .any(|old| near(old, &sights[n]) && sights[n].start - old.start > BEGUN)
    };
    let mut best = vec![(f64::MAX, 0, least); count + 1];
    best[0].0 = 0.;
    // Tall videos rather go along than change the size.
    let resizes = if stage.tight { 8. * RESIZE } else { RESIZE };
    for to in 1..=count {
        let mut area: Option<Area> = None;
        let (mut close, mut wish, mut written) = (1_f64, 0., [0.; 2]);
        for from in (0..to).rev() {
            let sight = &sights[from];
            area = Some(area.map_or(sight.area, |a| a.with(&sight.area)));
            close = close.max(sight.close);
            let time = begins(from + 1) - begins(from);
            wish += time * sight.close.ln();
            if sight.written {
                let close = sight.close.min(READABLE);
                written = [written[0] + time, written[1] + time * close.ln()];
            }
            let long = begins(to) - begins(from);
            if best[from].0 == f64::MAX {
                continue;
            }
            let (mut all, mut most) = (area.unwrap_or_default(), close);
            if let Some((old, close)) = earlier[from] {
                all = all.with(&old);
                most = most.max(close);
            }
            let scale = size_of(&all, most);
            if long < still && (from, to) != (0, count) && !(scale <= 1. && from == 0) {
                continue;
            }
            let tear = match within(from) {
                true if scale.min(best[from].2) >= CLOSE => PAN,
                true => TEAR,
                false => 0.,
            };
            let lost = (all.width() / (stage.seen(scale)[0] * FILLED)).ln().max(0.);
            let resize = resizes * (scale / best[from].2).ln().abs();
            let cost = best[from].0
                + MOVE
                + tear
                + resize
                + (wish - long * scale.ln()).max(0.)
                + SMALL * (written[1] - written[0] * scale.ln()).max(0.)
                + 2. * lost * long;
            if cost < best[to].0 {
                best[to] = (cost, from, scale);
            }
            if long > LONGEST {
                break;
            }
        }
    }
    let mut shots: Vec<(Span, f64, Area)> = Vec::new();
    let mut to = count;
    while to > 0 {
        let (_, from, mut scale) = best[to];
        let mut all = sights[from..to]
            .iter()
            .map(|s| s.area)
            .reduce(|a, b| a.with(&b))
            .unwrap_or_default();
        if let Some((old, _)) = earlier[from] {
            all = all.with(&old);
        }
        // Along a line it only moves sideways.
        if let Some(next) = shots.last_mut()
            && scale.min(next.1) >= CLOSE
            && within(to)
        {
            scale = scale.min(next.1);
            next.1 = scale;
        }
        shots.push(([begins(from), begins(to)], scale, all));
        to = from;
    }
    shots.reverse();
    if stage.tight
        && let Some((span, scale, area)) = shots.last_mut()
    {
        // The video ends on all that came out of it.
        let turned = sights.iter().rposition(|s| s.wide);
        let news = turned.map_or(length, begins);
        let apart = news - span[0] > SHORT && length - news > SHORT;
        let mut all = if let Some(n) = turned.filter(|_| apart) {
            sights[n].area
        } else {
            *area
        };
        for sight in sights[turned.unwrap_or(0)..].iter().rev() {
            let both = all.with(&sight.area);
            if sight.start > length - 12.
                && sight.area.width() > 0.001
                && both.width() <= stage.seen(least)[0] * 0.96
            {
                all = both;
            }
        }
        let most = if turned.is_some() {
            least
        } else {
            stage.filling()
        };
        let end = ([news, length], size_of(&all, most), all);
        if apart {
            span[1] = news;
            shots.push(end);
        } else {
            (*scale, *area) = (scale.min(end.1), end.2);
        }
    }
    let mut zooms: Vec<Zoom> = Vec::new();
    let mut last: Option<(f64, Area)> = None;
    for ([start, end], scale, area) in shots {
        if scale <= 1. || end - start < 0.2 {
            continue;
        }
        let (scale, middle, cut) = placed(stage, activity, edit, [start, end], scale, &area);
        // Slightly closer is not worth cutting anything.
        let view = shown(stage, middle, scale);
        let split = |block: &Area| {
            let [left, right] = [block.0[0], block.0[2]];
            (left < view.0[0] - 0.02 && right > view.0[0] + 0.02)
                || (left < view.0[2] - 0.02 && right > view.0[2] + 0.02)
        };
        let split = sights
            .iter()
            .rev()
            .filter(|s| s.start < end && s.start > start - LINES)
            .any(|s| split(&s.area));
        if !stage.tight && scale < 1.4 && (cut > 0.15 || split) {
            continue;
        }
        let zoom = zoom_of(edit, ([start, end], scale, middle));
        last = Some((cut.max(scale - LEGIBLE), shown(stage, middle, scale)));
        if let Some(before) = zooms.last_mut()
            && (before.end - zoom.start).abs() < 0.01
            && alike(stage, before, &zoom)
        {
            before.end = zoom.end;
        } else {
            zooms.push(zoom);
        }
    }
    // It moves on at the same size rather than at almost the same.
    let mut from = 0;
    while from < zooms.len() {
        let mut to = from + 1;
        let mut size = [zooms[from].scale; 2];
        while let Some(next) = zooms.get(to) {
            let both = [size[0].min(next.scale), size[1].max(next.scale)];
            if next.start - zooms[to - 1].end > 0.01 || (both[1] / both[0]).ln() > 0.1 {
                break;
            }
            (size, to) = (both, to + 1);
        }
        for zoom in &mut zooms[from..to] {
            zoom.scale = size[0];
        }
        from = to;
    }
    // The video ends on all that came out of it.
    if !stage.tight
        && let (Some(zoom), Some((cut, view))) = (zooms.last_mut(), last)
        && edit.video_time(zoom.end) > length - 0.1
    {
        let page = sights
            .iter()
            .rposition(|s| s.close <= 1. && s.area.width() > 0.001);
        let result = sights[page.map_or(0, |n| n + 1)..]
            .iter()
            .map(|s| s.area)
            .reduce(|a, b| a.with(&b));
        let inside = result.is_none_or(|r| {
            (0..2).all(|i| r.0[i] > view.0[i] - 0.01 && r.0[i + 2] < view.0[i + 2] + 0.01)
        });
        if !inside || cut > 0.15 {
            if length - WHOLE - edit.video_time(zoom.start) < 1.8 {
                zooms.pop();
            } else {
                zoom.end = edit.source_time(length - WHOLE);
            }
        }
    }
    zooms
}

fn shown(stage: &Stage, middle: [f64; 2], scale: f64) -> Area {
    let held = stage.hold(stage.place(middle), scale);
    let side = |axis: usize, way: f64| {
        let edge = held[axis] + way * stage.canvas[axis] / (2. * scale);
        (edge - stage.frame[axis]) / stage.frame[axis + 2]
    };
    Area([side(0, -1.), side(1, -1.), side(0, 1.), side(1, 1.)])
}

fn alike(stage: &Stage, a: &Zoom, b: &Zoom) -> bool {
    let (Focus::Point { x, y }, Focus::Point { x: u, y: v }) = (a.focus, b.focus) else {
        return false;
    };
    let [a, b] = [([x, y], a.scale), ([u, v], b.scale)]
        .map(|(spot, scale)| (stage.hold(stage.place(spot), scale), scale));
    (a.1 / b.1).ln().abs() < 0.1 && (0..2).all(|i| (a.0[i] - b.0[i]).abs() < 0.03)
}

fn placed(
    stage: &Stage,
    activity: &Activity,
    edit: &Edit,
    [start, end]: Span,
    scale: f64,
    area: &Area,
) -> (f64, [f64; 2], f64) {
    let times = [0.25, 0.6, 0.95].map(|part| edit.source_time(start + (end - start) * part));
    let mut best = (f64::MAX, scale, area.middle(), 0.);
    let least = if stage.tight {
        stage.filling().min(TALLEST)
    } else {
        LITTLE
    };
    let full = if stage.tight { 0.98 } else { FILLED };
    for step in 0..7 {
        let scale = scale * (1. - 0.04 * f64::from(step));
        if step > 0 && scale < least {
            break;
        }
        let seen = stage.seen(scale);
        let free = [0, 1].map(|i| (seen[i] * full - area.0[i + 2] + area.0[i]).max(0.) / 2.);
        let [x, y] = area.middle();
        for n in -20..=20 {
            let aim = [x + free[0] * f64::from(n) / 20., y];
            let view = shown(stage, aim, scale);
            let rows = [view.0[1].max(0.), view.0[3].min(1.)];
            let edge = |at: f64| {
                if !(0.004..0.996).contains(&at) {
                    return 0.;
                }
                // Lines and headings begin at the left.
                let rim = if (0.12..0.95).contains(&at) {
                    0.02
                } else {
                    0.3
                };
                let most = |t: &f64| {
                    if activity.divider(*t).is_some_and(|d| (d - at).abs() < 0.014) {
                        return if rim > 0.1 { rim } else { 0. };
                    }
                    (-2..=2)
                        .map(|d| activity.cut(*t, at + f64::from(d) / COLUMNS as f64, rows))
                        .fold(rim, f64::max)
                };
                times.iter().map(most).fold(0., f64::max)
            };
            let cuts = [edge(view.0[0]), edge(view.0[2])];
            let cost = 2. * cuts[0] + cuts[1] + 0.035 * f64::from(step) + 0.3 * (aim[0] - x).abs();
            if cost < best.0 {
                best = (cost, scale, aim, cuts[0].max(cuts[1]));
            }
        }
    }
    (best.1, best.2.map(|m| m.clamp(0., 1.)), best.3)
}

fn zoom_of(edit: &Edit, ([start, end], scale, [x, y]): (Span, f64, [f64; 2])) -> Zoom {
    Zoom {
        start: edit.source_time(start),
        end: edit.source_time(end),
        scale: (scale * 100.).floor() / 100.,
        focus: Focus::Point { x, y },
        pace: Pace::default(),
        automatic: true,
    }
}

// How long after something was done its result may come.
const ANSWER: f64 = 1.2;

fn events(
    edit: &Edit,
    path: &PointerPath,
    clicks: &[f64],
    activity: &Activity,
    size: [f64; 2],
) -> Vec<Event> {
    let place = |t: f64| {
        let [x, y] = path.at(t);
        [x / size[0], y / size[1]]
    };
    let kept = |t: f64| {
        edit.clips
            .iter()
            .any(|clip| (clip.start..clip.end).contains(&t))
    };
    let all = || {
        activity
            .pages
            .iter()
            .chain(&activity.opened)
            .chain(&activity.typing)
    };
    let typed = |t: f64| activity.typing.iter().any(|d| t > d.start && t < d.end);
    let mut found: Vec<Event> = Vec::new();
    let mut add = |start: f64, mut end: f64, mut area: Area, scale: f64| {
        if !kept(start) {
            return;
        }
        let mut next = None;
        let done = activity.typing.iter().chain(&activity.scrolls);
        let done = done.map(|deed| deed.start).chain(clicks.iter().copied());
        let until = done.filter(|t| *t > start + 0.05).fold(f64::MAX, f64::min);
        // What opens because of it belongs to it.
        for deed in &activity.opened {
            // Unless it belongs to a new page.
            let turned = |page: &Deed| page.start > start - 0.1 && page.start < deed.end;
            if deed.start > start - 0.1
                && deed.start < until
                && !activity.pages.iter().any(turned)
                && edit.video_time(deed.start) < edit.video_time(end) + ANSWER
                && !deed.area.aside(&area)
                && deed.area.width() < 0.55
                && deed.area.height() < 0.7
                // A whole pane refreshing (e.g. cancelling a search) is
                // context, not a dialog to fit around the pointer.
                && !(deed.area.width() > 0.4 && deed.area.height() > 0.48)
            {
                // There is something new to read.
                end = end.max(deed.start + 0.8);
                let both = area.with(&deed.area);
                // What comes late is the answer one has waited for.
                let most = if deed.start > start + ANSWER {
                    0.64
                } else {
                    0.55
                };
                if both.width() < most && both.height() < most {
                    area = both;
                } else if deed.area.width() * deed.area.height() > 0.03 {
                    // What opened far away is what one looks at next.
                    next = next.or(Some(*deed));
                }
            }
        }
        found.push(Event {
            start: edit.video_time(start),
            end: edit.video_time(end),
            area,
            scale,
        });
        if let Some(deed) = next {
            let start = edit.video_time(deed.start) + LEAD + 0.2;
            if edit.video_time(until) - start > RUSHED {
                found.push(Event {
                    start,
                    end: start + 0.8,
                    area: deed.area,
                    scale,
                });
            }
        }
    };
    for deed in &activity.typing {
        add(deed.start, deed.end, deed.area, CLOSEST);
    }
    for deed in &activity.scrolls {
        let mut area = deed.area;
        if area.width() > 0.5 || area.height() > 0.5 {
            // The part that is read, not the whole page.
            let [x, y] = place(deed.start);
            let over = x > area.0[0] && x < area.0[2] && y > area.0[1] && y < area.0[3];
            let [x, y] = if over && !path.points.is_empty() {
                [x, y]
            } else {
                area.middle()
            };
            area = Area([x - 0.12, y - 0.12, x + 0.12, y + 0.12]);
        }
        add(deed.start, deed.end, area, SCROLLING);
    }
    for &t in clicks {
        add(t, t + 0.1, Area::around(place(t)), CLOSEST);
    }
    // Where the pointer stays is worth a look too, unless something else is.
    let deeds = activity.typing.iter().chain(&activity.scrolls);
    let other: Vec<Span> = deeds
        .map(|deed| [deed.start, deed.end])
        .chain(clicks.iter().map(|&t| [t, t]))
        .collect();
    for rest in &path.rests {
        let long = edit.video_time(rest.end) - edit.video_time(rest.start);
        let answered = all().any(|d| d.start > rest.start && d.start < rest.start + 1.4);
        let calm = clicks.is_empty();
        let end = rest.end.min(rest.start + 0.8);
        let near = |deed: &Span| deed[0] < end + QUIET && deed[1] > rest.start - QUIET;
        if clicks
            .last()
            .is_some_and(|t| rest.start > *t && rest.end >= edit.source_time(edit.length()) - 0.3)
            || rest.start < 0.3
            || typed(rest.start)
            || long < 0.3
            || (long < 0.9 && !(answered && calm))
            || (!calm && other.iter().any(near))
        {
            continue;
        }
        let scale = if answered && calm { CLOSEST } else { RESTING };
        add(rest.start, end, Area::around(place(rest.start)), scale);
    }
    // A dimmed background looks like a page change. Look for the smaller
    // rectangle that appeared over it, confirmed by typing or clicking inside.
    for &click in clicks {
        if !kept(click) {
            continue;
        }
        let inside = |area: Area, [x, y]: [f64; 2]| {
            let [l, t, r, b] = area.0;
            (l..=r).contains(&x) && (t..=b).contains(&y)
        };
        let next = clicks.iter().copied().find(|t| *t > click + 0.1);
        let opened = activity
            .opened
            .iter()
            .filter(|d| {
                let a = d.area;
                d.start >= click - 0.08
                    && d.start < click + 0.55
                    && d.end < click + ANSWER
                    && a.width() < 0.56
                    && a.height() < 0.68
                    && a.width() * a.height() > 0.022
                    && next.is_none_or(|t| t > d.start)
            })
            .find(|d| {
                let used = next.is_some_and(|t| t < click + 4. && inside(d.area, place(t)))
                    || activity.typing.iter().any(|line| {
                        line.start > click
                            && line.start < click + 3.
                            && inside(d.area, line.area.middle())
                    });
                let modal = activity
                    .pages
                    .iter()
                    .any(|page| (page.start - d.start).abs() < 0.25);
                let isolated = !activity.opened.iter().any(|other| {
                    (other.start - d.start).abs() < 0.12
                        && other.area.width() * other.area.height() > 0.02
                        && other.area.with(&d.area).width() > 0.6
                });
                // A player repaint below existing artwork is not a dialog.
                let controls = activity.artwork(d.end).is_some_and(|art| {
                    let [x, y] = d.area.middle();
                    (x - art.middle()[0]).abs() < art.width() / 2. && y > art.0[3]
                });
                used && (modal || (!controls && isolated && !inside(d.area, place(click))))
            });
        if let Some(d) = opened {
            let start = edit.video_time(d.end);
            let mut end = start + 0.8;
            found.retain(|e| {
                if e.start >= edit.video_time(click)
                    && e.start <= end + TOGETHER
                    && inside(d.area, e.area.middle())
                {
                    end = end.max(e.end);
                    false
                } else {
                    true
                }
            });
            found.push(Event {
                start,
                end,
                area: d.area,
                scale: CLOSEST,
            });
        }
    }
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    found
}

/// The camera over the whole finished video, worked out in advance so that any
/// moment can be shown without playing up to it.
#[derive(Clone, Debug, Default)]
pub struct CameraPath {
    views: Vec<[f64; 3]>,
    rate: f64,
}

impl CameraPath {
    #[must_use]
    pub fn new(
        edit: &Edit,
        path: &PointerPath,
        size: [f64; 2],
        stage: &Stage,
        activity: Option<&Activity>,
    ) -> Self {
        let whole = stage.canvas.map(|side| side / 2.);
        if edit.zooms.is_empty() {
            let [x, y] = stage.hold(whole, 1.);
            return Self {
                views: vec![[x, y, 1.]],
                rate: RATE,
            };
        }
        let work = (edit.clips.len() + edit.zooms.len()).max(1);
        let rate =
            crate::project::sample_rate(edit.length(), RATE, 1_000_000.min(32_000_000 / work));
        let count = (edit.length() * rate).ceil() as usize + 1;
        let mut aim = whole;
        let mut inside = None;
        let mut begun = false;
        let mut state: Option<[Spring; 3]> = None;
        let mut pace = PACE;
        let mut hurry = 1.;
        // Farther than any speed gets in one step.
        let leap = (17. / rate).max(0.3);
        let mut last = 0.;
        let views: Vec<_> = (0..count)
            .map(|step| {
                let t = edit.source_time(step as f64 / rate);
                let zoom = edit.zooms.iter().position(|z| t >= z.start && t < z.end);
                // A camera on its way to another view would show the next
                // picture from a place that belongs to the one before.
                if begun && inside != zoom && !(0. ..leap).contains(&(t - last)) {
                    state = None;
                }
                last = t;
                let block = zoom.map(|i| edit.zooms[i]);
                let mut scale = block.map_or(1., |zoom| zoom.scale.max(1.));
                if let Some(zoom) = block {
                    hurry = match zoom.pace {
                        Pace::Slow => 0.55,
                        Pace::Normal => 1.,
                        Pace::Fast => 1.8,
                    };
                }
                let entering = !begun || (zoom.is_some() && inside != zoom);
                let wanted = match block.map(|zoom| (zoom.focus, zoom.end)) {
                    Some((Focus::Point { x, y }, _)) => Some([x, y]),
                    Some((Focus::Pointer, end)) => {
                        let mut spot = interest(path, t, entering, end, size);
                        if stage.tight
                            && let Some(activity) = activity
                        {
                            // A search query and its results matter more than
                            // the pointer left by the dismiss button.
                            let typing = activity.typing.partition_point(|d| d.start <= t + 0.35);
                            let opened = activity.opened.partition_point(|d| d.start <= t);
                            let field = typing
                                .checked_sub(1)
                                .map(|i| &activity.typing[i])
                                .filter(|d| d.end + 0.55 >= t);
                            let change =
                                opened
                                    .checked_sub(1)
                                    .map(|i| &activity.opened[i])
                                    .filter(|d| {
                                        d.end + 0.35 >= t
                                            && d.area.width() > 0.12
                                            && d.area.height() < 0.8
                                    });
                            if let Some(deed) = field.or(change) {
                                spot = deed.area.middle();
                            }
                        }
                        if stage.tight
                            && let Some(border) = activity.and_then(|a| a.divider(t))
                        {
                            let (pane, limit) = stage.pane(spot[0], border);
                            scale = scale.min(limit);
                            Some(pane)
                        } else {
                            Some(spot)
                        }
                    }
                    None => None,
                };
                let wanted = stage.hold(wanted.map_or(whole, |spot| stage.place(spot)), scale);
                let held = stage.hold(aim, scale);
                // Small moves inside the view leave the camera alone.
                let near = (0..2).all(|axis| {
                    (wanted[axis] - held[axis]).abs() * scale < 0.24 * stage.canvas[axis]
                });
                let before = aim;
                aim = if entering || !near { wanted } else { held };
                if aim != held {
                    // A long way at the usual pace is only a blur.
                    let way = (0..2)
                        .map(|axis| (aim[axis] - before[axis]).abs() * scale / stage.canvas[axis]);
                    let far = way.fold(0., f64::max);
                    pace = PACE / (1. + 0.4 * (far - 0.5).clamp(0., 1.));
                }
                inside = zoom;
                begun = true;
                let target = [aim[0], aim[1], 1. / scale];
                let springs = state.get_or_insert_with(|| target.map(Spring::at));
                for (spring, target) in springs.iter_mut().zip(target) {
                    spring.step(target, pace * hurry, 1. / rate);
                }
                springs.map(|spring| spring.soft)
            })
            .collect();
        Self { views, rate }
    }

    /// The camera at `t` seconds of the finished video.
    #[must_use]
    pub fn at(&self, t: f64) -> View {
        let [x, y, width] = sample(&self.views, t * self.rate);
        View {
            x,
            y,
            scale: 1. / width.max(0.01),
        }
    }
}

// The place that matters at `t`: where the pointer rests, or already the next
// rest once it is on the way there, so the camera travels along with it.
fn interest(path: &PointerPath, t: f64, entering: bool, end: f64, size: [f64; 2]) -> [f64; 2] {
    let fraction = |p: [f64; 2]| [p[0] / size[0], p[1] / size[1]];
    let long = |rest: &&Rest| rest.end - rest.start > 0.2;
    let ahead = if entering { LEAD + 0.5 } else { 0.9 };
    let rest_after = |from: f64| {
        let next = path.rests.partition_point(|rest| rest.end < from);
        let rest = path.rests[next..].iter().find(long)?;
        (rest.start - t < ahead && rest.start < end).then_some(rest)
    };
    match rest_after(t + SWING).or_else(|| rest_after(t)) {
        Some(rest) => fraction([rest.x, rest.y]),
        // On a long way with no stop in sight, follow the pointer itself.
        _ => fraction(path.at(t + 0.15)),
    }
}

#[derive(Clone, Copy, Debug)]
struct Spring {
    lead: f64,
    lead_speed: f64,
    soft: f64,
    soft_speed: f64,
}

const PACE: f64 = 9.5;
// How far the camera lags behind. It leaves that much early to arrive with a
// pointer that jumps.
const SWING: f64 = 4. / PACE;

impl Spring {
    fn at(value: f64) -> Self {
        Self {
            lead: value,
            lead_speed: 0.,
            soft: value,
            soft_speed: 0.,
        }
    }

    fn step(&mut self, target: f64, pace: f64, dt: f64) {
        follow(&mut self.lead, &mut self.lead_speed, target, pace, dt);
        follow(&mut self.soft, &mut self.soft_speed, self.lead, pace, dt);
    }
}

fn follow(value: &mut f64, speed: &mut f64, target: f64, pace: f64, dt: f64) {
    let offset = *value - target;
    let push = *speed + pace * offset;
    let fade = (-pace * dt).exp();
    *value = target + (offset + push * dt) * fade;
    *speed = (*speed - pace * push * dt) * fade;
}

/// The times at which the finished video shows a click: recorded ones and
/// those added by hand.
#[must_use]
pub fn clicks(presses: &[f64], marks: &[f64]) -> Vec<f64> {
    let mut all: Vec<f64> = presses.iter().chain(marks).copied().collect();
    all.sort_by(f64::total_cmp);
    all.dedup_by(|a, b| (*a - *b).abs() < 0.03);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{Event, Look, Track};
    use crate::project::SourceKind;

    #[test]
    fn phone_shows_the_whole_search_pane_even_at_the_end_of_the_query() {
        let activity: Activity = serde_json::from_value(serde_json::json!({
            "version": crate::activity::VERSION, "typing": [], "scrolls": [],
            "opened": [], "pages": [],
            "layouts": [{"from": 0., "cuts": "", "divider": 0.56}]
        }))
        .unwrap();
        let recording = Recording {
            version: 1,
            created: 0,
            source: SourceKind::Window,
            width: 1200,
            height: 720,
            scale: 1.,
            duration: 4.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &recording);
        edit.style.shape = crate::project::Shape::Tall;
        let stage = Stage::of(&edit, &recording);
        let track = Track::from_events(&[Event::Move {
            t: 0.,
            x: 620.,
            y: 60.,
            look: Look::Arrow,
        }]);
        let path = PointerPath::new(&track, 4., 0.5, 1.);
        edit.zooms = vec![Zoom {
            start: 0.,
            end: 4.,
            focus: Focus::Pointer,
            scale: 3.,
            pace: Pace::default(),
            automatic: false,
        }];
        let follow = CameraPath::new(&edit, &path, [1200., 720.], &stage, Some(&activity)).at(2.);
        let half = stage.canvas[0] / (2. * follow.scale);
        assert!(follow.scale > 1.5 && follow.x - half <= stage.frame[0]);
        assert!(follow.x + half + 1e-6 >= stage.place([0.56, 0.])[0]);
    }

    fn window(duration: f64) -> (Edit, Recording) {
        let recording = Recording {
            version: 1,
            created: 0,
            source: SourceKind::Window,
            width: 1600,
            height: 1200,
            scale: 1.,
            duration,
            media: None,
        };
        (Edit::new(String::new(), &recording), recording)
    }

    #[test]
    fn a_line_too_long_for_one_view_is_followed_at_one_size() {
        let (edit, recording) = window(16.);
        let stage = Stage::of(&edit, &recording);
        let mut activity = Activity::default();
        for letter in 0..70 {
            let n = f64::from(letter);
            let (t, x) = (1. + 0.2 * n, 0.26 + 0.01 * n);
            activity.spots.push(Area([x, 0.06, x + 0.01, 0.09]));
            activity.rows.push(Deed {
                start: t,
                end: t + 0.08,
                area: Area([0.26, 0.06, x + 0.01, 0.09]),
            });
        }
        let path = PointerPath::new(&Track::from_events(&[]), 16., 0.5, 1.);
        let zooms = plan(&edit, &activity, &[], &path, [1600., 1200.], &stage);
        assert!(zooms.len() > 1);
        assert!(
            zooms
                .iter()
                .all(|z| z.scale >= CLOSE && z.scale == zooms[0].scale),
            "{zooms:?}"
        );
    }

    #[test]
    fn typing_is_shown_as_large_as_its_zoom_says_and_stays_in_view() {
        let recording = Recording {
            version: 1,
            created: 0,
            source: SourceKind::Window,
            width: 1600,
            height: 1000,
            scale: 1.,
            duration: 24.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &recording);
        let stage = Stage::of(&edit, &recording);
        let mut activity = Activity::default();
        let mut write = |t: f64, spot: Area, from: f64| {
            activity.spots.push(spot);
            activity.rows.push(Deed {
                start: t,
                end: t + 0.08,
                area: Area([from, spot.0[1], spot.0[2], spot.0[3]]),
            });
        };
        // Three short lines, what they answer across the window, one more line.
        for (line, t) in [(0., 2.), (1., 6.), (2., 10.), (4., 17.)] {
            if line > 3. {
                write(13.5, Area([0.05, 0.25, 0.95, 0.29]), 0.05);
            }
            for letter in 0..14 {
                let (n, y) = (f64::from(letter), 0.1 + 0.05 * line);
                let x = 0.05 + 0.02 * n;
                write(t + 0.2 * n, Area([x, y, x + 0.02, y + 0.04]), 0.05);
            }
        }

        let path = PointerPath::new(&Track::from_events(&[]), 24., 0.5, 1.);
        let size = [1600., 1000.];
        edit.zooms = plan(&edit, &activity, &[], &path, size, &stage);
        assert!(!edit.zooms.is_empty());
        let camera = CameraPath::new(&edit, &path, size, &stage, Some(&activity));
        for zoom in &edit.zooms {
            assert!(zoom.end - zoom.start >= STILL, "{zoom:?}");
            let settled = (zoom.start * 10.) as u32 + 12..(zoom.end * 10.) as u32;
            for t in settled.map(|t| f64::from(t) / 10.) {
                let shown = camera.at(t).scale;
                assert!(
                    (shown / zoom.scale - 1.).abs() < 0.03,
                    "{t} {shown} {zoom:?}"
                );
            }
        }
        let close = |t: f64| camera.at(t).scale > 1.5;
        assert!(close(4.) && close(8.) && close(11.) && close(19.));
        for (row, spot) in activity.rows.iter().zip(&activity.spots) {
            let view = camera.at(row.end + 0.35);
            let end = stage.place([spot.0[2], spot.0[3]]);
            let half = stage.canvas.map(|side| side / (2. * view.scale));
            assert!((end[0] - view.x).abs() <= half[0] && (end[1] - view.y).abs() <= half[1]);
        }
    }

    #[test]
    fn a_click_is_in_view_and_zoomed_when_it_happens() {
        let at = |t, x, y| Event::Move {
            t,
            x,
            y,
            look: Look::Arrow,
        };
        let mut events = vec![at(0., 500., 500.)];
        events.extend((0..30).map(|i| {
            at(
                2. + i as f64 / 60.,
                500. - 14. * i as f64,
                500. - 13. * i as f64,
            )
        }));
        let track = Track::from_events(&events);
        let path = PointerPath::new(&track, 8., 0.5, 1.);
        let recording = Recording {
            version: 1,
            created: 0,
            source: SourceKind::Window,
            width: 1000,
            height: 1000,
            scale: 1.,
            duration: 8.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &recording);
        let stage = Stage::new([1.; 2], [1000.; 2], 0.1, [0.; 3]);
        edit.zooms = vec![Zoom {
            start: 2.2,
            end: 4.,
            focus: Focus::Point { x: 0.1, y: 0.1 },
            scale: 2.1,
            pace: Pace::default(),
            automatic: true,
        }];
        let camera = CameraPath::new(&edit, &path, [1000.; 2], &stage, None);
        assert_eq!(camera.at(1.).scale, 1.);
        let view = camera.at(3.);
        assert!(view.scale > 1.7, "{view:?}");
        let click = stage.place(path.at(2.8).map(|v| v / 1000.));
        let half = 0.5 / view.scale;
        assert!((view.x - click[0]).abs() < half && (view.y - click[1]).abs() < half);
        // No more than the usual space shows beyond the corner.
        assert!(view.x - half > stage.frame[0] - 0.1 / view.scale - 0.01);
        assert!(camera.at(7.9).scale < 1.01);

        // Also after a jump.
        let track = Track::from_events(&[at(0., 900., 900.), at(2.7, 100., 100.)]);
        let path = PointerPath::new(&track, 8., 0.5, 1.);
        let view = CameraPath::new(&edit, &path, [1000.; 2], &stage, None).at(2.8);
        let click = stage.place([0.1; 2]);
        let half = 0.5 / view.scale;
        assert!((view.x - click[0]).abs() < half && (view.y - click[1]).abs() < half);
    }

    #[test]
    fn a_cut_ends_the_zoom_that_lasts_until_it() {
        let path = PointerPath::new(&Track::from_events(&[]), 9., 0.5, 1.);
        let recording = Recording {
            version: 1,
            created: 0,
            source: SourceKind::Screen,
            width: 1000,
            height: 1000,
            scale: 1.,
            duration: 9.,
            media: None,
        };
        let mut edit = Edit::new(String::new(), &recording);
        let zoom = |start, end, x| Zoom {
            start,
            end,
            focus: Focus::Point { x, y: 0.5 },
            scale: 2.,
            pace: Pace::default(),
            automatic: false,
        };
        let stage = Stage::new([1.; 2], [1000.; 2], 0., [0.; 3]);
        assert!(edit.cut(3., 6.));
        let scale = |edit: &Edit, t| {
            CameraPath::new(edit, &path, [1000.; 2], &stage, None)
                .at(t)
                .scale
        };
        edit.zooms = vec![zoom(1., 4., 0.2)];
        assert!(scale(&edit, 2.95) > 1.9);
        assert!(scale(&edit, 3.05) < 1.01);
        // One zoom on both sides goes on.
        edit.zooms = vec![zoom(1., 7., 0.2)];
        assert!(scale(&edit, 3.05) > 1.9);
    }
}
