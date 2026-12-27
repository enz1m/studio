//! The recorded pointer: its raw samples and the calm path made from them.

use crate::activity::{self, Activity};
use crate::project::{POINTER, Project};
use crate::still::Span;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead as _};
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Look {
    #[default]
    Arrow,
    Hand,
    Text,
    Grab,
    Grabbing,
    Across,
    Upright,
    Falling,
    Rising,
    Cross,
    Barred,
}

/// One line of the pointer file. Times are recording seconds and places are
/// pixels of the recorded picture.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "e")]
pub enum Event {
    Move {
        t: f64,
        x: f64,
        y: f64,
        look: Look,
    },
    Gone {
        t: f64,
    },
    Press {
        t: f64,
        x: f64,
        y: f64,
        button: u32,
    },
    Scroll {
        t: f64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub moves: Vec<Sample>,
    pub presses: Vec<f64>,
    /// When somebody types, as seen in the picture.
    pub typing: Vec<Span>,
    /// What happens in the picture, once it was looked at.
    pub activity: Option<Arc<Activity>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub look: Look,
    pub visible: bool,
}

impl Track {
    /// What is known about a recording's pointer; one without is still a video.
    #[must_use]
    pub fn of(project: &Project) -> Self {
        let mut track = Self::read(&project.folder.join(POINTER)).unwrap_or_default();
        if let Some(known) = Activity::known(project) {
            track.learn(Arc::new(known));
        }
        track
    }

    pub fn learn(&mut self, activity: Arc<Activity>) {
        self.typing = activity::typing(&activity);
        self.activity = Some(activity);
    }

    /// Whether the pointer goes further than a shaking hand would move it.
    #[must_use]
    pub fn moves_between(&self, from: f64, to: f64) -> bool {
        let first = self.moves.partition_point(|sample| sample.t < from);
        let last = self.moves.partition_point(|sample| sample.t <= to);
        let mut inside = self.moves[first..last.max(first)].iter();
        inside.next().is_some_and(|start| {
            inside.any(|sample| (sample.x - start.x).hypot(sample.y - start.y) > 12.)
        })
    }

    /// Reads a pointer file, keeping everything up to a line that a crash cut short.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read.
    pub fn read(path: &Path) -> io::Result<Self> {
        use std::io::Read as _;
        let input = std::fs::File::open(path)?.take(crate::project::MAX_INDEX);
        let mut events = Vec::new();
        for line in io::BufReader::new(input)
            .lines()
            .take(crate::project::MAX_POINTER_EVENTS)
        {
            match serde_json::from_str(&line?) {
                Ok(event) => events.push(event),
                Err(_) => break,
            }
        }
        Ok(Self::from_events(&events))
    }

    #[must_use]
    pub fn from_events(events: &[Event]) -> Self {
        let mut track = Self::default();
        for event in events {
            match *event {
                Event::Move { t, x, y, look } => track.moves.push(Sample {
                    t,
                    x,
                    y,
                    look,
                    visible: true,
                }),
                Event::Gone { t } => {
                    if let Some(last) = track.moves.last().copied() {
                        track.moves.push(Sample {
                            t,
                            visible: false,
                            ..last
                        });
                    }
                }
                Event::Press { t, .. } => track.presses.push(t),
                Event::Scroll { .. } => {}
            }
        }
        track.moves.sort_by(|a, b| a.t.total_cmp(&b.t));
        track.presses.sort_by(f64::total_cmp);
        track.settle_looks();
        track
    }

    // Passing over a link changes the shape for a moment, which only flickers.
    fn settle_looks(&mut self) {
        const BRIEF: f64 = 0.3;
        let mut start = 0;
        while start < self.moves.len() {
            let run = self.moves[start..]
                .iter()
                .take_while(|sample| sample.look == self.moves[start].look)
                .count();
            let (from, end) = (self.moves[start].t, start + run);
            let brief = self.moves.get(end).is_some_and(|next| {
                next.t - from < BRIEF && !self.presses.iter().any(|t| (from..next.t).contains(t))
            });
            if brief {
                let calm = start.checked_sub(1).unwrap_or(end);
                let look = self.moves[calm].look;
                for sample in &mut self.moves[start..end] {
                    sample.look = look;
                }
            }
            start = end;
        }
    }

    /// The recorded sample in force at `t`.
    #[must_use]
    pub fn at(&self, t: f64) -> Option<Sample> {
        let next = self.moves.partition_point(|sample| sample.t <= t);
        self.moves.get(next.max(1) - 1).copied()
    }
}

/// Replaces a pointer file in one step.
///
/// # Errors
///
/// Fails when the folder cannot be written.
pub fn write(path: &Path, events: &[Event]) -> io::Result<()> {
    use std::io::Write as _;
    let folder = path.parent().unwrap_or(Path::new("."));
    let mut file = io::BufWriter::new(tempfile::NamedTempFile::new_in(folder)?);
    for event in events {
        serde_json::to_writer(&mut file, event)?;
        file.write_all(b"\n")?;
    }
    file.into_inner()?.persist(path)?;
    Ok(())
}

struct Shape<'a> {
    from: [f64; 2],
    size: [f64; 2],
    stride: usize,
    pixels: &'a [u8],
}

impl Shape<'_> {
    fn pixel(&self, at: [f64; 2]) -> [u8; 4] {
        let [x, y] = [0, 1].map(|n| {
            let far = at[n].clamp(0., 1.) * self.size[n];
            (self.from[n] + far.min(self.size[n] - 1.)) as usize
        });
        let start = y * self.stride + x * 4;
        let pixel = self.pixels.get(start..start + 4);
        pixel.map_or([0; 4], |p| [p[0], p[1], p[2], p[3]])
    }

    fn share(&self, at: f64, down: bool) -> f64 {
        let line = (0..48).map(|n| (f64::from(n) + 0.5) / 48.);
        let solid = line.filter(|&v| self.pixel(if down { [at, v] } else { [v, at] })[3] > 180);
        solid.count() as f64 / 48.
    }

    fn near(&self, [x, y]: [f64; 2]) -> impl Iterator<Item = [u8; 4]> {
        let steps = move |v: f64| (0..7).map(move |n| v + (f64::from(n) - 3.) * 0.02);
        steps(x).flat_map(move |x| steps(y).map(move |y| self.pixel([x, y])))
    }

    // What it shows when it points with its middle.
    fn centered(&self) -> Look {
        const EDGE: f64 = 0.06;
        let [wide, high] = self.size;
        let corners = [[0, 0], [1, 0], [0, 1], [1, 1]].map(|corner| {
            let at = corner.map(|end| if end == 0 { EDGE } else { 1. - EDGE });
            self.near(at).any(|pixel| pixel[3] > 180)
        });
        match corners {
            [true, true, ..] if wide < high * 0.75 => return Look::Text,
            [true, false, false, true] => return Look::Falling,
            [false, true, true, false] => return Look::Rising,
            [false, false, false, false] => {}
            _ => return Look::Arrow,
        }
        if wide < high * 0.75 {
            return Look::Upright;
        }
        if high < wide * 0.75 {
            return Look::Across;
        }
        let light = |x, y| {
            let sum: u32 = self
                .near([x, y])
                .flat_map(|p| [p[0], p[1], p[2]])
                .map(u32::from)
                .sum();
            f64::from(sum) / (49. * 3. * 255.)
        };
        match [false, true].map(|down| self.share(0.15, down)) {
            [across, down] if across < 0.25 && down < 0.25 => Look::Cross,
            [across, _] if across < 0.25 => Look::Across,
            [_, down] if down < 0.25 => Look::Upright,
            // Only the bar goes from one corner to the other.
            _ if (light(0.33, 0.33) + light(0.67, 0.67)
                - light(0.67, 0.33)
                - light(0.33, 0.67))
            .abs()
                > 1. =>
            {
                Look::Barred
            }
            _ => Look::Arrow,
        }
    }
}

/// Tells what a pointer picture shows from its outline and the spot that points.
#[must_use]
pub fn recognise(
    [width, height]: [usize; 2],
    stride: usize,
    hot: [usize; 2],
    pixels: &[u8],
) -> Option<Look> {
    let solid = |x: usize, y: usize| pixels.get(y * stride + x * 4 + 3).is_some_and(|a| *a > 100);
    let columns = (0..width).filter(|&x| (0..height).any(|y| solid(x, y)));
    let lines = (0..height).filter(|&y| (0..width).any(|x| solid(x, y)));
    let ends = |mut found: Box<dyn Iterator<Item = usize> + '_>| {
        let first = found.next()?;
        Some((first as f64, found.last().unwrap_or(first) as f64 + 1.))
    };
    let ((left, right), (top, bottom)) = (ends(Box::new(columns))?, ends(Box::new(lines))?);
    let (wide, high) = (right - left, bottom - top);
    // One finger points, a whole hand holds.
    let fingers = (0..width)
        .filter(|&x| (0..height).any(|y| (y as f64) < top + high * 0.2 && solid(x, y)))
        .collect::<Vec<_>>();
    let broad = fingers
        .first()
        .zip(fingers.last())
        .is_some_and(|(first, last)| (last - first) as f64 > wide * 0.45);
    let spot = [(hot[0] as f64 - left) / wide, (hot[1] as f64 - top) / high];
    let middle = |v: f64| (0.3..0.7).contains(&v);
    let shape = Shape {
        from: [left, top],
        size: [wide, high],
        stride,
        pixels,
    };
    Some(if spot.iter().all(|&v| middle(v)) {
        shape.centered()
    } else if (0.2..0.75).contains(&spot[0]) && spot[1] < 0.25 {
        match (broad, wide > high) {
            (false, _) => Look::Hand,
            (true, false) => Look::Grab,
            (true, true) => Look::Grabbing,
        }
    } else {
        Look::Arrow
    })
}

/// A stretch in which the pointer stayed put.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rest {
    pub start: f64,
    pub end: f64,
    pub x: f64,
    pub y: f64,
}

/// Samples per second of the calm path.
pub const RATE: f64 = 240.;

/// The pointer's path on a regular grid.
#[derive(Clone, Debug, Default)]
pub struct PointerPath {
    rate: f64,
    pub points: Vec<[f64; 2]>,
    pub rests: Vec<Rest>,
}

impl PointerPath {
    /// Smooths a track. `smoothing` runs from 0 to 1 and `unit` is one logical
    /// pixel of the recorded desktop in recorded pixels.
    ///
    /// The whole path is known in advance, so the result never trails behind
    /// the hand, and it passes exactly through every rest and click.
    #[must_use]
    pub fn new(track: &Track, duration: f64, smoothing: f64, unit: f64) -> Self {
        let rate = crate::project::sample_rate(duration, RATE, 1_000_000);
        let count = (duration * rate).ceil().max(0.) as usize + 1;
        if track.moves.is_empty() {
            return Self::default();
        }
        let raw = resample(track, count, rate);
        let mut rests = rests(&raw, &track.presses, unit, rate);
        // Where it left the picture it only seems to rest.
        rests.retain(|rest| track.at(rest.end).is_none_or(|sample| sample.visible));
        if smoothing <= 0. {
            return Self {
                points: raw,
                rests,
                rate,
            };
        }
        // Tremor within a rest is not a movement.
        let mut still = raw.clone();
        for rest in &rests {
            for point in &mut still[index(rest.start, count, rate)..=index(rest.end, count, rate)] {
                *point = [rest.x, rest.y];
            }
        }
        let sigma = (0.02 + 0.10 * smoothing) * rate;
        let mut points = blur(&still, sigma);
        pin(&mut points, &rests, &track.presses, sigma, rate);
        Self {
            points,
            rests,
            rate,
        }
    }

    #[must_use]
    pub fn at(&self, t: f64) -> [f64; 2] {
        sample(&self.points, t * self.rate)
    }
}

fn index(t: f64, count: usize, rate: f64) -> usize {
    ((t * rate).round().max(0.) as usize).min(count - 1)
}

pub(crate) fn sample<const N: usize>(table: &[[f64; N]], at: f64) -> [f64; N] {
    let Some(last) = table.len().checked_sub(1) else {
        return [0.; N];
    };
    let at = at.clamp(0., last as f64);
    let low = at.floor() as usize;
    let high = (low + 1).min(last);
    let part = at - low as f64;
    std::array::from_fn(|axis| table[low][axis] * (1. - part) + table[high][axis] * part)
}

fn resample(track: &Track, count: usize, rate: f64) -> Vec<[f64; 2]> {
    let moves = &track.moves;
    let mut next = 0;
    (0..count)
        .map(|step| {
            let t = step as f64 / rate;
            while next < moves.len() && moves[next].t <= t {
                next += 1;
            }
            let Some(before) = next.checked_sub(1).map(|i| moves[i]) else {
                return [moves[0].x, moves[0].y];
            };
            let Some(after) = moves.get(next) else {
                return [before.x, before.y];
            };
            // A sample only arrives when the pointer moves, so a long gap is a
            // pause followed by a movement that began just before the sample.
            let from = before.t.max(after.t - 0.02);
            let part = ((t - from) / (after.t - from).max(1e-6)).clamp(0., 1.);
            [
                before.x + (after.x - before.x) * part,
                before.y + (after.y - before.y) * part,
            ]
        })
        .collect()
}

fn rests(raw: &[[f64; 2]], presses: &[f64], unit: f64, rate: f64) -> Vec<Rest> {
    let near = 3. * unit;
    let shortest = ((0.12 * rate) as usize).max(1);
    let mut found: Vec<Rest> = Vec::new();
    let mut start = 0;
    while start < raw.len() {
        let mut end = start;
        while end + 1 < raw.len() && distance(raw[end + 1], raw[start]) <= near {
            end += 1;
        }
        if end - start >= shortest {
            // Where the pointer settled, not where it was still arriving.
            let settled = raw[start + (end - start) * 3 / 4];
            found.push(Rest {
                start: start as f64 / rate,
                end: end as f64 / rate,
                x: settled[0],
                y: settled[1],
            });
            start = end + 1;
        } else {
            start += 1;
        }
    }
    let mut last = None;
    let mut clicks = Vec::new();
    for &press in presses {
        let next = found.partition_point(|rest| rest.end < press);
        if found.get(next).is_none_or(|rest| press < rest.start) {
            let at = index(press, raw.len(), rate);
            if last == Some(at) {
                continue;
            }
            last = Some(at);
            let t = at as f64 / rate;
            clicks.push(Rest {
                start: t,
                end: t,
                x: raw[at][0],
                y: raw[at][1],
            });
        }
    }
    found.extend(clicks);
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    found
}

pub(crate) fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn blur(points: &[[f64; 2]], sigma: f64) -> Vec<[f64; 2]> {
    // Three running means come close to a normal distribution.
    let radius = ((4. * sigma * sigma + 1.).sqrt() / 2.).round().max(1.) as usize;
    let mut points = points.to_vec();
    for _ in 0..3 {
        let last = points.len() - 1;
        let get = |i: isize| points[i.clamp(0, last as isize) as usize];
        let size = (2 * radius + 1) as f64;
        let mut sum = [0.; 2];
        for i in -(radius as isize)..=radius as isize {
            let p = get(i);
            sum = [sum[0] + p[0], sum[1] + p[1]];
        }
        let mut out = Vec::with_capacity(points.len());
        for i in 0..points.len() as isize {
            out.push([sum[0] / size, sum[1] / size]);
            let (enter, leave) = (get(i + radius as isize + 1), get(i - radius as isize));
            sum = [sum[0] + enter[0] - leave[0], sum[1] + enter[1] - leave[1]];
        }
        points = out;
    }
    points
}

// Moves the smoothed path back onto the rests, spreading each correction over
// the movement around it.
fn pin(points: &mut [[f64; 2]], rests: &[Rest], presses: &[f64], reach: f64, rate: f64) {
    let count = points.len();
    let smooth = points.to_vec();
    let off = |i: usize, rest: &Rest| [rest.x - smooth[i][0], rest.y - smooth[i][1]];
    let ease = |x: f64| x * x * x * (10. - 15. * x + 6. * x * x);
    // The blur has already eased into a rest longer than its reach, but the
    // pointer must have arrived by the time of a click.
    let held: Vec<(usize, usize)> = rests
        .iter()
        .map(|rest| {
            let (first, last) = (index(rest.start, count, rate), index(rest.end, count, rate));
            let inset = (reach * 1.2).min((last - first) as f64 / 2.) as usize;
            let from = presses.partition_point(|press| *press < rest.start);
            let to = presses.partition_point(|press| *press <= rest.end);
            presses[from..to]
                .iter()
                .map(|&press| index(press, count, rate))
                .fold((first + inset, last - inset), |(first, last), press| {
                    (first.min(press), last.max(press))
                })
        })
        .collect();
    for (n, rest) in rests.iter().enumerate() {
        let (first, last) = held[n];
        for point in &mut points[first..=last] {
            *point = [rest.x, rest.y];
        }
        let next = rests.get(n + 1);
        let until = held.get(n + 1).map_or(count - 1, |next| next.0);
        let from = off(last, rest);
        let to = next.map_or([0.; 2], |next| off(until, next));
        let span = (until.saturating_sub(last)).max(1) as f64;
        for (step, point) in points[last..until.max(last)].iter_mut().enumerate().skip(1) {
            let part = ease(step as f64 / span);
            for axis in 0..2 {
                point[axis] += from[axis] * (1. - part) + to[axis] * part;
            }
        }
        if n == 0 {
            let from = off(first, rest);
            for (i, point) in points[..first].iter_mut().enumerate() {
                let part = ease(i as f64 / first.max(1) as f64);
                for axis in 0..2 {
                    point[axis] += from[axis] * part;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_lands_where_it_was_made_and_the_path_is_calm() {
        let mut events = Vec::new();
        for i in 0..=60 {
            let t = i as f64 / 60.;
            let wobble = if i % 2 == 0 { 3. } else { -3. };
            events.push(Event::Move {
                t: 1. + t,
                x: 100. + 800. * t,
                y: 300. + wobble,
                look: Look::Arrow,
            });
        }
        events.push(Event::Press {
            t: 2.05,
            x: 0.,
            y: 0.,
            button: 272,
        });
        let track = Track::from_events(&events);
        let path = PointerPath::new(&track, 4., 0.6, 1.);
        let click = path.at(2.05);
        assert!((click[0] - 900.).abs() < 0.5, "{click:?}");
        let roughness = |at: &dyn Fn(f64) -> [f64; 2]| {
            (0..40)
                .map(|i| at(1.3 + i as f64 / 100.)[1])
                .fold((f64::MAX, f64::MIN), |(l, h), y| (l.min(y), h.max(y)))
        };
        let (low, high) = roughness(&|t| path.at(t));
        assert!(high - low < 1., "{low} {high}");
    }
}
