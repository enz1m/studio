//! Where the person and the captions stand, so that they cover as little as
//! possible of what matters.

use crate::activity::{Activity, Area};
use crate::pointer::{PointerPath, Track};
use crate::project::{CameraLayout, Caption, Clip, Corner, Look, Place, Project};
use crate::zoom::{CameraPath, Stage};

// Seconds between two looks at the video.
const STEP: f64 = 0.1;
const WALK: f64 = 0.5;

/// Where the person stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stand {
    Corner(Corner),
    Beside,
    Full,
}

const CORNERS: [Corner; 4] = [
    Corner::TopLeft,
    Corner::TopRight,
    Corner::BottomLeft,
    Corner::BottomRight,
];

/// A rectangle in the video, whose shorter side is 1: left, top, right, bottom.
pub type Rect = [f64; 4];

fn shared(a: Rect, b: Rect) -> f64 {
    let along = |axis: usize| (a[axis + 2].min(b[axis + 2]) - a[axis].max(b[axis])).max(0.);
    along(0) * along(1)
}

// Something one looks at, in seconds of the finished video.
struct Sight {
    from: f64,
    to: f64,
    area: Area,
    weight: f64,
}

/// What the places depend on.
pub struct Setting<'a> {
    pub project: &'a Project,
    pub track: &'a Track,
    pub path: &'a PointerPath,
    pub stage: &'a Stage,
    pub camera: &'a CameraPath,
    pub clicks: &'a [f64],
    /// A person was recorded and is shown.
    pub person: bool,
}

/// From a caption to the edge of the video, where nothing else is there.
pub const CAPTION_EDGE: f64 = 0.03;

/// The place of one caption.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// The top or the bottom edge, for a caption at the top or the bottom.
    pub y: f64,
    pub top: bool,
    /// The widest it may be, as a fraction of the video.
    pub width: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Places {
    stands: Vec<(f64, Stand)>,
    pub captions: Vec<Spot>,
}

impl Places {
    #[must_use]
    pub fn new(setting: &Setting<'_>) -> Self {
        let sights = setting.sights();
        let stands = if setting.person {
            setting.stands(&sights)
        } else {
            Vec::new()
        };
        let mut places = Self {
            stands,
            captions: Vec::new(),
        };
        let captions = &setting.project.edit.captions;
        places.captions = captions
            .iter()
            .map(|caption| setting.caption(caption, &places))
            .collect();
        places
    }

    /// The person's place before and after, and how far it is between them.
    #[must_use]
    pub fn person(&self, t: f64) -> Option<(Stand, Stand, f64)> {
        let next = self.stands.partition_point(|(from, _)| *from <= t).max(1);
        let (from, stand) = *self.stands.get(next - 1)?;
        let Some(before) = next.checked_sub(2) else {
            return Some((stand, stand, 1.));
        };
        let x = ((t - from) / WALK).clamp(0., 1.);
        Some((
            self.stands[before].1,
            stand,
            x * x * x * (x * (6. * x - 15.) + 10.),
        ))
    }
}

/// The person's rectangle in a video of this size whose shorter side is 1, and
/// the radius of its corners.
#[must_use]
pub fn person_at(
    project: &Project,
    stand: Stand,
    zoom: f64,
    canvas: [f64; 2],
    pad: f64,
) -> (Rect, f64) {
    const EDGE: f64 = 0.035;
    let style = &project.edit.style.camera;
    let size = f64::from(style.size);
    match stand {
        Stand::Corner(corner) => {
            let room = if style.shrinks {
                1. - 0.3 * ((zoom - 1.) / 0.5).clamp(0., 1.)
            } else {
                1.
            };
            let side = size * room;
            let left = matches!(corner, Corner::TopLeft | Corner::BottomLeft);
            let top = matches!(corner, Corner::TopLeft | Corner::TopRight);
            let x = if left { EDGE } else { canvas[0] - EDGE - side };
            let y = if top { EDGE } else { canvas[1] - EDGE - side };
            let radius = side * if style.round { 0.5 } else { 0.2 };
            ([x, y, x + side, y + side], radius)
        }
        Stand::Beside => {
            let pad = pad.max(0.05);
            let radius = 0.03;
            if canvas[0] > canvas[1] * 1.2 {
                let width = (1.45 * size).min(canvas[0] * 0.45);
                let height = (1.9 * size).min(1. - 2. * pad);
                let (right, top) = (canvas[0] - pad, (canvas[1] - height) / 2.);
                ([right - width, top, right, top + height], radius)
            } else {
                let width = canvas[0] - 2. * pad;
                let height = (1.9 * size).min(canvas[1] * 0.45);
                let bottom = canvas[1] - pad;
                ([pad, bottom - height, pad + width, bottom], radius)
            }
        }
        Stand::Full => ([0., 0., canvas[0], canvas[1]], 0.),
    }
}

/// The middle of the room left beside the person, and how much smaller the
/// recorded picture has to be there.
#[must_use]
pub fn beside(project: &Project, stage: &Stage) -> ([f64; 2], f64) {
    let [left, top, right, bottom] = room(project, stage);
    let [.., width, height] = stage.outer();
    let fit = ((right - left) / width).min((bottom - top) / height);
    ([(left + right) / 2., (top + bottom) / 2.], fit.min(1.))
}

/// The room left beside the person, which the recorded picture never leaves.
#[must_use]
pub fn room(project: &Project, stage: &Stage) -> Rect {
    let canvas = stage.canvas;
    let pad = stage.pad.max(0.05);
    let (person, _) = person_at(project, Stand::Beside, 1., canvas, stage.pad);
    let gap = pad * 0.6;
    if canvas[0] > canvas[1] * 1.2 {
        [pad, pad, person[0] - gap, canvas[1] - pad]
    } else {
        [pad, pad, canvas[0] - pad, person[1] - gap]
    }
}

impl Setting<'_> {
    fn sights(&self) -> Vec<Sight> {
        let edit = &self.project.edit;
        let recording = &self.project.recording;
        let size = [f64::from(recording.width), f64::from(recording.height)];
        let mut sights = Vec::new();
        let kept = |t: f64| edit.clips.iter().any(|c| (c.start..c.end).contains(&t));
        for &click in self.clicks.iter().filter(|t| kept(**t)) {
            let [x, y] = self.path.at(click);
            let [x, y] = [x / size[0], y / size[1]];
            let at = edit.video_time(click);
            sights.push(Sight {
                from: at - 0.6,
                to: at + 0.5,
                area: Area([x - 0.03, y - 0.03, x + 0.03, y + 0.03]),
                weight: 4.,
            });
        }
        for sign in &edit.signs {
            let [[a, b], [c, d]] = [sign.from, sign.to];
            sights.push(Sight {
                from: edit.video_time(sign.start),
                to: edit.video_time(sign.end),
                area: Area([a.min(c), b.min(d), a.max(c), b.max(d)]),
                weight: 3.,
            });
        }
        let Some(activity) = &self.track.activity else {
            return sights;
        };
        for deed in &activity.typing {
            let [left, top, right, bottom] = deed.area.0;
            sights.push(Sight {
                from: edit.video_time(deed.start) - 0.3,
                to: edit.video_time(deed.end) + 0.6,
                area: Area([left - 0.02, top - 0.01, right + 0.02, bottom + 0.01]),
                weight: 4.,
            });
        }
        // The top of a page says where one is.
        let pages = activity
            .pages
            .iter()
            .map(|page| edit.video_time(page.start));
        for from in std::iter::once(0.).chain(pages) {
            sights.push(Sight {
                from,
                to: from + 2.5,
                area: Area([0., 0., 0.4, 0.2]),
                weight: 2.,
            });
        }
        for deed in &activity.opened {
            if deed.area.width() > 0.6 || deed.area.height() > 0.75 || !kept(deed.start) {
                continue;
            }
            // It is read until something else covers the page or time has passed.
            let page = activity.pages.iter().find(|page| page.start > deed.start);
            let from = edit.video_time(deed.start);
            let end = page.map_or(f64::MAX, |page| edit.video_time(page.start));
            sights.push(Sight {
                from: from - 0.2,
                to: end.min(from + 3.5),
                area: deed.area,
                weight: 2.,
            });
        }
        sights
    }

    fn layout(&self, t: f64) -> CameraLayout {
        let edit = &self.project.edit;
        let clip = edit.clip_at(t).or(edit.clips.last());
        let part = clip.and_then(|clip| clip.camera);
        part.unwrap_or(edit.style.camera.layout)
    }

    fn seen(&self, area: &Area, t: f64) -> Rect {
        let view = self.camera.at(t);
        let [left, top] = self.stage.place([area.0[0], area.0[1]]);
        let [right, bottom] = self.stage.place([area.0[2], area.0[3]]);
        let half = self.stage.canvas.map(|side| side / 2.);
        let aside = self.person && self.layout(t) == CameraLayout::Beside;
        let (middle, fit) = if aside {
            beside(self.project, self.stage)
        } else {
            (half, 1.)
        };
        let x = |x: f64| (x - view.x) * view.scale * fit + middle[0];
        let y = |y: f64| (y - view.y) * view.scale * fit + middle[1];
        let seen = [x(left), y(top), x(right), y(bottom)];
        if !aside {
            return seen;
        }
        let room = room(self.project, self.stage);
        [
            seen[0].clamp(room[0], room[2]),
            seen[1].clamp(room[1], room[3]),
            seen[2].clamp(room[0], room[2]),
            seen[3].clamp(room[1], room[3]),
        ]
    }

    fn covered(&self, sights: &[Sight], rect: Rect, t: f64) -> f64 {
        sights
            .iter()
            .filter(|sight| (sight.from..sight.to).contains(&t))
            .map(|sight| {
                let seen = self.seen(&sight.area, t);
                let share = |r: Rect| ((r[2] - r[0]) * (r[3] - r[1])).max(1e-6);
                let part = shared(seen, rect) / share(seen).min(share(rect));
                // Touching it is already half as bad.
                sight.weight * if part > 0.01 { 0.5 + 0.5 * part } else { 0. }
            })
            .sum()
    }

    // The corner for every moment. It stays the same for a whole scene, and
    // covers as little of it as possible.
    fn corners(&self, sights: &[Sight], span: f64) -> Vec<Corner> {
        let edit = &self.project.edit;
        let style = &edit.style.camera;
        let count = (edit.length() / span).ceil() as usize + 1;
        if !style.dodges {
            return vec![style.corner; count];
        }
        let mut found = Vec::with_capacity(count);
        let mut last = None;
        let cuts = self.cuts(span);
        for (n, from) in cuts.iter().enumerate() {
            let to = cuts.get(n + 1).map_or(count, |cut| *cut);
            let cost = |corner: Corner| {
                let wish = if corner == style.corner { 0. } else { 0.08 };
                let stay = if last.is_none_or(|last| last == corner) {
                    0.
                } else {
                    0.15
                };
                let covers = (*from..to).map(|step| self.under(sights, corner, step as f64 * span));
                wish + stay + covers.sum::<f64>() / (to - from).max(1) as f64
            };
            let best = CORNERS
                .into_iter()
                .min_by(|a, b| cost(*a).total_cmp(&cost(*b)))
                .unwrap_or(style.corner);
            last = Some(best);
            found.resize(to, best);
        }
        found
    }

    // The steps at which a scene begins: the start, and wherever a part of the
    // recording was cut out or the person stood somewhere else before.
    fn cuts(&self, span: f64) -> Vec<usize> {
        const JUMP: f64 = 0.5;
        let edit = &self.project.edit;
        let layout = |clip: &Clip| clip.camera.unwrap_or(edit.style.camera.layout);
        let mut at = 0.;
        let mut cuts = vec![0];
        for pair in edit.clips.windows(2) {
            at += pair[0].length();
            if (pair[1].start - pair[0].end).abs() > JUMP || layout(&pair[0]) != layout(&pair[1]) {
                cuts.push((at / span).ceil() as usize);
            }
        }
        cuts.dedup();
        cuts
    }

    fn under(&self, sights: &[Sight], corner: Corner, t: f64) -> f64 {
        if self.layout(t) != CameraLayout::Corner {
            return 0.;
        }
        let (zoom, stand) = (self.camera.at(t).scale, Stand::Corner(corner));
        let (rect, _) = person_at(self.project, stand, zoom, self.stage.canvas, self.stage.pad);
        let activity = self.track.activity.as_deref();
        let words = activity.map_or(0., |activity| self.words(activity, rect, t));
        self.covered(sights, rect, t) + words
    }

    fn stands(&self, sights: &[Sight]) -> Vec<(f64, Stand)> {
        let mut stands: Vec<(f64, Stand)> = Vec::new();
        let work = (self.project.edit.clips.len() + sights.len()).max(1);
        let span = 1.
            / crate::project::sample_rate(
                self.project.edit.length(),
                1. / STEP,
                100_000.min(4_000_000 / work).max(1),
            );
        for (step, corner) in self.corners(sights, span).into_iter().enumerate() {
            let t = step as f64 * span;
            let stand = match self.layout(t) {
                CameraLayout::Corner => Stand::Corner(corner),
                CameraLayout::Beside => Stand::Beside,
                CameraLayout::Full => Stand::Full,
            };
            if stands.last().is_none_or(|(_, last)| *last != stand) {
                // It arrives when it is needed there.
                stands.push(((t - WALK).max(0.), stand));
            }
        }
        if let Some(first) = stands.first_mut() {
            first.0 = 0.;
        }
        stands
    }

    fn caption(&self, caption: &Caption, places: &Places) -> Spot {
        const EDGE: f64 = CAPTION_EDGE;
        let canvas = self.stage.canvas;
        let edit = &self.project.edit;
        let text = &caption.text;
        let [from, to] = [caption.start, caption.end].map(|t| edit.video_time(t));
        let steps = ((to - from) / 0.2).ceil().max(1.) as usize;
        let times: Vec<f64> = (0..=steps)
            .map(|n| from + (to - from) * n as f64 / steps as f64)
            .collect();
        let style = &edit.style.captions;
        let top = style.place == Place::Top;
        let letters = f64::from(style.size) / 1000.;
        let person = |t: f64| {
            let (_, stand, _) = places.person(t)?;
            let zoom = self.camera.at(t).scale;
            Some(person_at(self.project, stand, zoom, canvas, self.stage.pad).0)
        };
        // Between the person and the same space on the other side.
        let mut width: f64 = 0.86;
        let wide = canvas[0] > canvas[1] * 1.2;
        let mut lift: f64 = 0.;
        for rect in times.iter().filter_map(|t| person(*t)) {
            if rect[2] - rect[0] > 0.98 * canvas[0] {
                continue;
            }
            let same = if top {
                rect[1] < 0.2 * canvas[1]
            } else {
                rect[3] > 0.8 * canvas[1]
            };
            if same && wide {
                let left = rect[0].max(canvas[0] - rect[2]);
                width = width.min(1. - 2. * (canvas[0] - left + 0.03) / canvas[0]);
            } else if same {
                lift = lift.max(if top { rect[3] } else { canvas[1] - rect[1] });
            }
        }
        let room = (width.max(0.3) * canvas[0] - letters).max(letters);
        let lines = (text.trim().chars().count() as f64 * 0.54 * letters / room).ceil();
        let high =
            letters * (1.25 * lines.max(1.) + if style.look == Look::Box { 0.68 } else { 1. });
        // The space that stays free beyond the recorded picture all the while.
        let whole = Area([0., 0., 1., 1.]);
        let alone = |t: f64| self.person && self.layout(t) == CameraLayout::Full;
        let free = times.iter().filter(|t| !alone(**t)).map(|t| {
            let seen = self.seen(&whole, *t);
            if top { seen[1] } else { canvas[1] - seen[3] }
        });
        let free = free.fold(f64::MAX, f64::min);
        let edge = if lift > 0. {
            lift + EDGE
        } else if free < f64::MAX && free > high + 0.02 {
            // Close to the picture rather than at the far edge.
            let far = if free > high + 0.14 {
                free - high - 0.05
            } else {
                (free - high) / 2.
            };
            far.max(0.01)
        } else {
            EDGE
        };
        let y = if top { edge } else { canvas[1] - edge };
        Spot {
            y: y.clamp(0., canvas[1]),
            top,
            width: width.clamp(0.3, 0.86),
        }
    }

    fn words(&self, activity: &Activity, rect: Rect, t: f64) -> f64 {
        let seen = self.seen(&Area([0., 0., 1., 1.]), t);
        let part = [0, 1, 2, 3].map(|n| {
            let axis = n % 2;
            ((rect[n] - seen[axis]) / (seen[axis + 2] - seen[axis])).clamp(0., 1.)
        });
        if part[2] - part[0] < 0.01 || part[3] - part[1] < 0.005 {
            return 0.;
        }
        let source = self.project.edit.source_time(t);
        (activity.ink(source).density(&Area(part)) * 4.).min(1.)
    }
}
