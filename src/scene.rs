//! What one frame of the finished video contains.
//!
//! The preview and the export both draw exactly what [`Plan::frame`] returns.

use crate::letters::Words;
use crate::places::{self, Places, Setting, Stand};
use crate::pointer::{Look, PointerPath, Track};
use crate::project::{
    self, Background, ClickEffect, Clip, HOLDS, Motion, Point, Project, SIGNS, SourceKind, Text,
};
use crate::zoom::{self, CameraPath, Stage};
use bytemuck::{Pod, Zeroable};
use std::path::PathBuf;

/// The shader's input. Lengths are pixels of the video.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct Uniforms {
    /// Where the video starts on the target, and its size there.
    pub target: [f32; 4],
    /// Video width and height, samples for motion blur, corner radius.
    pub canvas: [f32; 4],
    /// The picture before zooming: x, y, width, height.
    pub frame: [f32; 4],
    /// Centre and scale at shutter open and close. The renderer fills the
    /// fourth components with the source colour matrix and full-range flag.
    pub view: [[f32; 4]; 2],
    /// Pointer x, y, size and opacity as the shutter opens and closes.
    pub pointer: [[f32; 4]; 2],
    /// Click ring x, y, radius, opacity.
    pub ring: [f32; 4],
    /// Shadow strength, background kind, gradient angle, pointer look.
    pub options: [f32; 4],
    pub colors: [[f32; 4]; 3],
    /// The person in the video: x, y, width, height.
    pub person: [f32; 4],
    /// Corner radius, opacity and mirroring of the person, and how far the
    /// background covers the picture.
    pub over: [f32; 4],
    /// Marks: two corners or tail and tip, then kind, strength and how much
    /// of it has been drawn.
    pub signs: [[f32; 4]; 2 * SIGNS],
    /// The part of the video the picture stays in: left, top, right, bottom.
    pub room: [f32; 4],
    /// What is drawn around the picture: the width of its sides and of its top,
    /// its kind, and the corner radius of the picture in it.
    pub rim: [f32; 4],
}

impl Uniforms {
    /// Whole video pixels around the pointer and the ring: left, top, right,
    /// bottom.
    #[must_use]
    pub fn pointed(&self) -> Option<[f32; 4]> {
        let [from, to] = &self.pointer;
        // A pointer drawing covers three pointer sizes.
        let reach = 1.5 * from[2].max(to[2]);
        let seen = from[3].max(to[3]);
        let [x, y, scale, _] = self.view[0];
        let mut area = [f32::INFINITY, f32::INFINITY, 0., 0.];
        for (spot, reach, seen) in [
            (from, reach, seen),
            (to, reach, seen),
            (&self.ring, 1.1 * self.ring[2], self.ring[3]),
        ] {
            if seen <= 0. {
                continue;
            }
            let reach = reach * scale + 2.;
            for (axis, middle) in [(0, x), (1, y)] {
                let side = self.canvas[axis];
                let at = (spot[axis] - middle) * scale + side / 2.;
                area[axis] = area[axis].min((at - reach).floor().clamp(0., side));
                area[axis + 2] = area[axis + 2].max((at + reach).ceil().clamp(0., side));
            }
        }
        (area[2] > area[0] && area[3] > area[1]).then_some(area)
    }

    // Whole video pixels that some pixels of the recorded picture reach.
    fn shown(&self, pixels: [u32; 4], size: [u32; 2]) -> Option<[f32; 4]> {
        // How far a pixel spreads when the picture is enlarged.
        const SPREAD: f32 = 4.;
        let [x, y, scale, _] = self.view[0];
        let place = |axis: usize, at: f32| {
            let at = self.frame[axis] + at / size[axis] as f32 * self.frame[axis + 2];
            (at - [x, y][axis]) * scale + self.canvas[axis] / 2.
        };
        let [left, top, right, bottom] = pixels.map(|at| at as f32);
        let within = |axis: usize, at: f32| at.clamp(0., self.canvas[axis]);
        let area = [
            within(0, (place(0, left - SPREAD) - 2.).floor()),
            within(1, (place(1, top - SPREAD) - 2.).floor()),
            within(0, (place(0, right + SPREAD) + 2.).ceil()),
            within(1, (place(1, bottom + SPREAD) + 2.).ceil()),
        ];
        (area[2] > area[0] && area[3] > area[1]).then_some(area)
    }

    /// Whole video pixels in which only the recorded picture shows, apart from
    /// the pointer and the ring: left, top, right, bottom.
    #[must_use]
    pub fn plain(&self) -> Option<[f32; 4]> {
        let [open, close] = self.view;
        let marked = self.signs[1][0] > 0. || self.over[1] > 0. || self.over[3] > 0.;
        if marked || open != close || self.options[1] < 0. {
            return None;
        }
        // Inside of the rounded corners.
        let inset = 0.3 * self.canvas[3].max(self.rim[3]) * open[2] + 2.;
        let edge = |axis: usize, at: f32| (at - open[axis]) * open[2] + self.canvas[axis] / 2.;
        let [x, y, width, height] = self.frame;
        let area = [
            (edge(0, x).max(self.room[0]) + inset).ceil().max(0.),
            (edge(1, y).max(self.room[1]) + inset).ceil().max(0.),
            (edge(0, x + width).min(self.room[2]) - inset)
                .floor()
                .min(self.canvas[0]),
            (edge(1, y + height).min(self.room[3]) - inset)
                .floor()
                .min(self.canvas[1]),
        ];
        (area[2] > area[0] && area[3] > area[1]).then_some(area)
    }
}

/// Words laid over the video.
#[derive(Clone, Debug, PartialEq)]
pub struct Plate {
    pub words: Words,
    /// Where the middle of the words is, and the part of their height that is
    /// above it.
    pub at: [f32; 2],
    pub above: f32,
    pub scale: f32,
    pub opacity: f32,
}

/// A picture behind the recording.
#[derive(Clone, Debug, PartialEq)]
pub struct Backdrop {
    pub file: PathBuf,
    /// 0 to 1.
    pub blur: f32,
}

/// One frame of the finished video.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub uniforms: Uniforms,
    pub plates: Vec<Plate>,
    pub backdrop: Option<Backdrop>,
}

impl Scene {
    /// Whether nobody could tell the two apart.
    #[must_use]
    pub fn looks_like(&self, other: &Self) -> bool {
        let numbers = |scene: &Self| -> Vec<f32> {
            bytemuck::cast_slice(bytemuck::bytes_of(&scene.uniforms)).to_vec()
        };
        let near = |(a, b): (&f32, &f32)| (a - b).abs() <= 1e-5 * a.abs().max(1.);
        self.plates == other.plates
            && self.backdrop == other.backdrop
            && numbers(self).iter().zip(&numbers(other)).all(near)
    }

    /// Which part of the video (left, top, right, bottom) no longer looks like
    /// `old`, when `changed` pixels of a picture of `size` are new.
    #[must_use]
    pub fn changed(
        &self,
        old: &Self,
        changed: Option<[u32; 4]>,
        size: [u32; 2],
    ) -> Option<[u32; 4]> {
        if changed.is_none() && self.looks_like(old) {
            return None;
        }
        let [width, height, ..] = self.uniforms.canvas;
        let whole = Some([0, 0, width as u32, height as u32]);
        let unpointed = |scene: &Self| {
            let mut scene = scene.clone();
            let uniforms = &mut scene.uniforms;
            uniforms.canvas[2] = 0.;
            uniforms.options[3] = 0.;
            uniforms.pointer = Default::default();
            uniforms.ring = Default::default();
            scene
        };
        if self.uniforms.plain().is_none() || unpointed(self) != unpointed(old) {
            return whole;
        }
        let areas = [
            self.uniforms.pointed(),
            old.uniforms.pointed(),
            changed.and_then(|pixels| self.uniforms.shown(pixels, size)),
        ];
        let area = areas.into_iter().flatten().reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })?;
        Some(area.map(|side| side as u32))
    }
}

/// Everything worked out in advance for one state of the edit.
#[derive(Clone, Debug)]
pub struct Plan {
    project: Project,
    track: Track,
    path: PointerPath,
    stage: Stage,
    camera: CameraPath,
    clicks: Vec<f64>,
    redraws: Vec<[f64; 2]>,
    places: Places,
    beside: ([f64; 2], f64),
    person: bool,
}

impl Plan {
    #[must_use]
    pub fn new(project: Project, track: Track) -> Self {
        let recording = &project.recording;
        let style = &project.edit.style;
        let path = PointerPath::new(
            &track,
            recording.duration,
            f64::from(style.cursor_smoothing),
            recording.scale,
        );
        let size = [f64::from(recording.width), f64::from(recording.height)];
        let stage = Stage::of(&project.edit, recording);
        let camera = CameraPath::new(
            &project.edit,
            &path,
            size,
            &stage,
            track.activity.as_deref(),
        );
        let clicks = zoom::clicks(&track.presses, &project.edit.marks);
        let person = style.camera.visible && project.camera().exists();
        let places = Places::new(&Setting {
            project: &project,
            track: &track,
            path: &path,
            stage: &stage,
            camera: &camera,
            clicks: &clicks,
            person,
        });
        // A small placeholder pass can overlap the analysis interval
        // of the full redraw. Compare their actual end frames.
        let mut redraws = Vec::new();
        if let Some(activity) = &track.activity {
            for page in &activity.pages {
                if page.area.width() < 0.7 {
                    continue;
                }
                if let Some(first) = activity.opened.iter().find(|d| {
                    let delay = page.end - d.end;
                    delay > 0.
                        && delay < 0.16
                        && d.area.width() > 0.18
                        && page.area.with(&d.area) == page.area
                        && track
                            .presses
                            .iter()
                            .any(|&t| t <= d.end && d.end - t < 0.16)
                        && !track.presses.iter().any(|&t| t > d.end && t < page.end)
                }) {
                    redraws.push([first.end, page.end]);
                }
            }
        }
        Self {
            redraws,
            places,
            beside: places::beside(&project, &stage),
            person,
            project,
            track,
            path,
            stage,
            camera,
            clicks,
        }
    }

    #[must_use]
    pub(crate) fn with_edit(&self, edit: crate::project::Edit) -> Self {
        let mut project = self.project.clone();
        project.edit = edit;
        Self::new(project, self.track.clone())
    }

    #[must_use]
    pub fn picture_times(&self, t: f64) -> [f64; 2] {
        let at = self.project.edit.source_time(t);
        let next = self.redraws.partition_point(|r| r[1] <= at);
        let screen =
            self.redraws
                .get(next)
                .filter(|r| r[0] <= at)
                // Never bring a removed frame or an unmasked secret across
                // an edit boundary when revealing the finished redraw.
                .filter(|r| {
                    self.project
                        .edit
                        .clip_at(t)
                        .is_some_and(|clip| r[1] < clip.end)
                })
                .filter(|r| {
                    !self.project.edit.signs.iter().any(|sign| {
                        sign.kind == Point::Blur && sign.start > at && sign.start <= r[1]
                    })
                })
                .map_or(at, |r| r[1]);
        [screen, at]
    }

    #[must_use]
    pub fn project(&self) -> &Project {
        &self.project
    }

    #[must_use]
    pub fn path(&self) -> &PointerPath {
        &self.path
    }

    #[must_use]
    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    #[must_use]
    pub fn clicks(&self) -> &[f64] {
        &self.clicks
    }

    /// The recorded spot shown at `at` in the frame at `t` seconds, both as
    /// fractions.
    #[must_use]
    pub fn spot(&self, t: f64, at: [f32; 2]) -> [f64; 2] {
        let size = self.size(1080).map(|v| v as f32);
        let scene = self.uniforms(t, 0., size);
        let ([x, y, scale, _], [left, top, width, height]) = (scene.view[0], scene.frame);
        let place = |middle: f32, at: f32, size: f32, from: f32, over: f32| {
            f64::from((middle + (at - 0.5) * size / scale - from) / over).clamp(0., 1.)
        };
        [
            place(x, at[0], size[0], left, width),
            place(y, at[1], size[1], top, height),
        ]
    }

    /// Where the video shows a recorded spot at `t` seconds; the way back of
    /// [`Self::spot`].
    #[must_use]
    pub fn shown(&self, t: f64, spot: [f64; 2]) -> [f64; 2] {
        let size = self.size(1080).map(|v| v as f32);
        let scene = self.uniforms(t, 0., size);
        let ([x, y, scale, _], frame) = (scene.view[0], scene.frame);
        let place = |spot: f64, middle: f32, axis: usize| {
            let at = frame[axis] + spot as f32 * frame[axis + 2];
            f64::from((at - middle) * scale / size[axis] + 0.5)
        };
        [place(spot[0], x, 0), place(spot[1], y, 1)]
    }

    /// Left, top and side of what a zoom on `spot` shows, as fractions of the
    /// video. The side is the same part of its width and of its height.
    #[must_use]
    pub fn area(&self, t: f64, spot: [f64; 2], scale: f64) -> [f64; 3] {
        let (view, canvas) = (self.camera.at(t), self.stage.canvas);
        let middle = self.stage.hold(self.stage.place(spot), scale);
        let side = view.scale / scale;
        let from = |axis: usize, at: f64| {
            (middle[axis] - at) * view.scale / canvas[axis] + 0.5 - side / 2.
        };
        [from(0, view.x), from(1, view.y), side]
    }

    /// The spot whose zoom shows the area around `middle`; the way back of
    /// [`Self::area`].
    #[must_use]
    pub fn aim(&self, t: f64, middle: [f64; 2], scale: f64) -> [f64; 2] {
        let (view, stage) = (self.camera.at(t), &self.stage);
        let at = [view.x, view.y];
        let place =
            [0, 1].map(|axis| at[axis] + (middle[axis] - 0.5) * stage.canvas[axis] / view.scale);
        let place = stage.hold(place, scale);
        [0, 1].map(|axis| ((place[axis] - stage.frame[axis]) / stage.frame[axis + 2]).clamp(0., 1.))
    }

    /// The mark under a recorded spot at `t` seconds, the one on top first.
    #[must_use]
    pub fn signed(&self, t: f64, [x, y]: [f64; 2]) -> Option<usize> {
        const NEAR: f64 = 0.02;
        let edit = &self.project.edit;
        let still = self.project.recording.source == SourceKind::Picture;
        let [_, _, width, height] = self.stage.frame;
        let under = |sign: &project::Sign| {
            let [[a, b], [c, d]] = [sign.from, sign.to];
            let shown = edit.video_time(sign.start)..edit.video_time(sign.end);
            if !still && !shown.contains(&t) {
                return false;
            }
            if sign.kind != Point::Arrow {
                return (a.min(c)..a.max(c)).contains(&x) && (b.min(d)..b.max(d)).contains(&y);
            }
            let (along, from) = (
                [(c - a) * width, (d - b) * height],
                [(x - a) * width, (y - b) * height],
            );
            let long = along[0].powi(2) + along[1].powi(2);
            let part = (from[0] * along[0] + from[1] * along[1]) / long.max(1e-9);
            let part = part.clamp(0., 1.);
            (from[0] - along[0] * part).hypot(from[1] - along[1] * part) < NEAR
        };
        edit.signs.iter().rposition(under)
    }

    /// The width and height of a video whose shorter side has `short` pixels.
    #[must_use]
    pub fn size(&self, short: u32) -> [u32; 2] {
        let ratio = self.project.edit.style.shape.ratio(&self.project.recording);
        let short = f64::from(short);
        let even = |v: f64| ((v / 2.).round() as u32) * 2;
        if ratio >= 1. {
            [even(short * ratio), even(short)]
        } else {
            [even(short), even(short / ratio)]
        }
    }

    /// Describes the frame at `t` seconds of the finished video, which is shown
    /// for `step` seconds.
    #[must_use]
    pub fn frame(&self, t: f64, step: f64, size: [f32; 2]) -> Scene {
        self.frame_except(t, step, size, None)
    }

    // The inline field replaces its own plate while the user is typing.
    pub(crate) fn frame_except(
        &self,
        t: f64,
        step: f64,
        size: [f32; 2],
        editing: Option<usize>,
    ) -> Scene {
        let backdrop = match &self.project.edit.style.background {
            Background::Picture { file, blur } => Some(Backdrop {
                file: self.project.folder.join(file),
                blur: *blur,
            }),
            _ => None,
        };
        let mut uniforms = self.uniforms(t, step, size);
        let mut plates: Vec<_> = self.caption(t, size).into_iter().collect();
        for (i, text) in self.project.edit.texts.iter().enumerate() {
            if Some(i) == editing {
                continue;
            }
            if let Some((plate, cover)) = self.plate(text, t, size) {
                plates.push(plate);
                uniforms.over[3] = uniforms.over[3].max(cover);
            }
        }
        uniforms.over[1] *= 1. - uniforms.over[3];
        Scene {
            uniforms,
            plates,
            backdrop,
        }
    }

    // A text at `t` seconds of the video, and how far it covers the picture.
    fn plate(&self, text: &Text, t: f64, size: [f32; 2]) -> Option<(Plate, f32)> {
        const PACE: f64 = 24.;
        let edit = &self.project.edit;
        let [from, to] = [text.start, text.end].map(|t| edit.video_time(t));
        if t < from || t >= to || (text.text.trim().is_empty() && text.picture.is_none()) {
            return None;
        }
        let title = text.look == project::Look::Title;
        let last = to >= edit.length() - 0.01;
        let takes = f64::min(if title { 0.42 } else { 0.32 }, (to - from) / 3.);
        let still = self.project.recording.source == SourceKind::Picture;
        let share = |by: f64| {
            if still || text.motion == Motion::None {
                1.
            } else {
                (by / takes).clamp(0., 1.) as f32
            }
        };
        let (come, go) = (
            // The very first picture stands for the whole video in many places.
            share(t - from + if title && from <= 0.01 { 0.12 } else { 0. }),
            // The video ends with its last text.
            if last { 1. } else { share(to - t) },
        );
        let slow = |x: f32| 1. - (1. - x).powi(3);
        let short = size[0].min(size[1]);
        let letters = text.size * short / 1000.;
        let count = text.text.trim().chars().count();
        let (mut at, mut scale, mut written) =
            ([text.place[0] * size[0], text.place[1] * size[1]], 1., None);
        let mut opacity = slow(come);
        if title && !still {
            // It never stands quite still.
            scale = 1. + 0.035 * ((t - from) / (to - from)) as f32;
            at[1] -= (1. - go).powi(2) * letters * 0.5;
        }
        match text.motion {
            Motion::None | Motion::Fade => {}
            Motion::Rise => at[1] += (1. - slow(come)) * letters * 0.7,
            Motion::Pop => {
                // Overshoots a little and comes back.
                let x = come - 1.;
                scale = 0.7 + 0.3 * (1. + 2.7 * x.powi(3) + 1.7 * x.powi(2));
                opacity = (come * 2.5).min(1.);
            }
            Motion::Type if !still && text.picture.is_none() => {
                let pace = PACE.max(count as f64 / ((to - from) * 0.6));
                let done = ((t - from) * pace) as usize;
                written = (done < count).then_some(done);
                opacity = 1.;
            }
            Motion::Type => {}
        }
        let ease = |x: f32| x * x * (3. - 2. * x);
        let cover = match (title, from <= 0.01) {
            (false, _) => 0.,
            (true, true) => ease(go),
            (true, false) => ease(come.min(go)),
        };
        let plate = Plate {
            words: Words {
                text: text.text.trim().to_owned(),
                size: letters.round().max(1.) as u32,
                width: (size[0] * 0.86) as u32,
                look: text.look,
                dark: title && self.bright(),
                written,
                word: None,
                picture: text
                    .picture
                    .as_ref()
                    .map(|file| self.project.folder.join(file)),
            },
            at,
            above: 0.5,
            scale,
            opacity: opacity * go,
        };
        Some((plate, cover))
    }

    // What is being said at `t` seconds of the video.
    fn caption(&self, t: f64, size: [f32; 2]) -> Option<Plate> {
        let edit = &self.project.edit;
        let style = &edit.style.captions;
        let at = edit.source_time(t);
        // Nothing is heard under a title.
        let title =
            |clip: &Clip| !clip.still && clip.speed <= HOLDS && at >= clip.start && at < clip.end;
        if !style.visible || edit.clips.iter().any(title) {
            return None;
        }
        let i = edit
            .captions
            .iter()
            .position(|caption| at >= caption.start && at < caption.end)?;
        let (caption, spot) = (&edit.captions[i], self.places.captions.get(i)?);
        let text = caption.text.trim();
        if text.is_empty() {
            return None;
        }
        // It stays clear of the face while only the person is seen.
        let alone = |stand| f64::from(u8::from(stand == Stand::Full));
        let y = match self.places.person(t).filter(|_| self.person && !spot.top) {
            Some((before, after, part)) => {
                let alone = alone(before) + (alone(after) - alone(before)) * part;
                spot.y + (self.stage.canvas[1] - places::CAPTION_EDGE - spot.y) * alone
            }
            None => spot.y,
        };
        let short = size[0].min(size[1]);
        let part = (at - caption.start) / (caption.end - caption.start).max(0.01);
        let word = style.words.then(|| crate::captions::word_at(text, part));
        Some(Plate {
            words: Words {
                text: text.to_owned(),
                size: (style.size * short / 1000.).round().max(1.) as u32,
                width: (size[0] * spot.width as f32) as u32,
                look: style.look,
                dark: false,
                written: None,
                word,
                picture: None,
            },
            at: [size[0] / 2., y as f32 * short],
            above: if spot.top { 0. } else { 1. },
            scale: 1.,
            opacity: 1.,
        })
    }

    fn bright(&self) -> bool {
        let light =
            |[r, g, b]: [u8; 3]| 0.3 * f32::from(r) + 0.59 * f32::from(g) + 0.11 * f32::from(b);
        match &self.project.edit.style.background {
            Background::Color { color } => light(*color) > 160.,
            Background::Gradient { colors, .. } | Background::Waves { colors, .. } => {
                colors.iter().map(|c| light(*c)).sum::<f32>() > 480.
            }
            Background::Picture { .. } | Background::None => false,
        }
    }

    fn person(&self, t: f64, zoom: f32) -> ([f64; 4], f64) {
        let Some((before, after, part)) = self.places.person(t) else {
            return ([0.; 4], 0.);
        };
        let at = |stand| {
            let Stage { canvas, pad, .. } = self.stage;
            places::person_at(&self.project, stand, zoom.into(), canvas, pad)
        };
        let mix = |a: f64, b: f64| a + (b - a) * part;
        let ((a, from), (b, to)) = (at(before), at(after));
        let [left, top, right, bottom] = [0, 1, 2, 3].map(|n| mix(a[n], b[n]));
        ([left, top, right - left, bottom - top], mix(from, to))
    }

    fn aside(&self, t: f64) -> f64 {
        let beside = |stand| f64::from(u8::from(stand == Stand::Beside));
        self.places.person(t).map_or(0., |(before, after, part)| {
            beside(before) + (beside(after) - beside(before)) * part
        })
    }

    fn room(&self, t: f64) -> places::Rect {
        let [across, down] = self.stage.canvas;
        // Its edges and their shadow are out of sight.
        let all = [-1., -1., across + 1., down + 1.];
        let aside = self.aside(t);
        if aside == 0. {
            return all;
        }
        let edge = [0., 0., across, down];
        let room = places::room(&self.project, &self.stage);
        [0, 1, 2, 3].map(|n| edge[n] + (room[n] - edge[n]) * aside)
    }

    fn uniforms(&self, t: f64, step: f64, size: [f32; 2]) -> Uniforms {
        let recording = &self.project.recording;
        let style = &self.project.edit.style;
        let short = size[0].min(size[1]);
        let frame = self.stage.frame.map(|v| v as f32 * short);
        let fit = frame[2] / recording.width as f32;
        let [side, top, rounder] = self.stage.rim.map(|v| v as f32 * short);
        let rounding = style.rounding * short / 1000. + rounder;

        // A shutter that is open half the time looks like film.
        let open = step * f64::from(style.motion_blur);
        let ends = [t, (t + open).min(self.project.edit.length())];
        let camera = |t: f64| {
            let view = self.camera.at(t);
            let aside = self.aside(t);
            let ([x, y], fit) = self.beside;
            let scale = view.scale * (1. + (fit - 1.) * aside);
            let [across, down] = self.stage.canvas;
            [
                (view.x + (across / 2. - x) * aside / scale) as f32 * short,
                (view.y + (down / 2. - y) * aside / scale) as f32 * short,
                scale as f32,
                0.,
            ]
        };
        let travel = |a: [f32; 4], b: [f32; 4]| (a[0] - b[0]).hypot(a[1] - b[1]);
        // Integrate pointer motion only. A second exposure of the desktop
        // produces ghost letters in fast pans.
        // Return in edited time. A trim or a change of speed must not
        // move the seam back to the end of the source recording.
        let returning = |time: f64| {
            if !style.cursor_loop {
                return 0.;
            }
            let length = self.project.edit.length();
            let span = (length * 0.3).clamp(0.001, 0.65);
            let u = (1. - (length - time - step.min(span * 0.2)) / span).clamp(0., 1.);
            (u * u * (3. - 2. * u)) as f32
        };
        let blend = |now: [f32; 4], first: [f32; 4], amount: f32| {
            std::array::from_fn::<_, 4, _>(|i| now[i] + (first[i] - now[i]) * amount)
        };
        let back = returning(t);
        let view = [if back > 0. {
            blend(camera(t), camera(0.), back)
        } else {
            camera(t)
        }; 2];

        let look = self
            .track
            .at(self
                .project
                .edit
                .source_time(if back > 0.5 { 0. } else { t }))
            .map_or(Look::Arrow, |s| s.look);
        let cursor = |t| {
            let at = self.project.edit.source_time(t);
            let place = self.path.at(at);
            // The size a pointer has on a desktop: 24 logical pixels.
            let unit = 24. * recording.scale as f32 * fit * style.cursor_size;
            [
                frame[0] + place[0] as f32 * fit,
                frame[1] + place[1] as f32 * fit,
                unit * self.press(at),
                if style.cursor_visible {
                    self.presence(at)
                } else {
                    0.
                },
            ]
        };
        let pointer = ends.map(|time| {
            let amount = returning(time);
            if amount > 0. {
                blend(cursor(time), cursor(0.), amount)
            } else {
                cursor(time)
            }
        });

        // Moves shorter than a pixel need no blur, longer ones a sample per two pixels.
        let moved = travel(pointer[0], pointer[1]) * view[0][2];
        let samples = if moved < 1. {
            1.
        } else {
            (moved / 2.).ceil().clamp(4., 24.)
        };

        let ring = match style.click_effect {
            ClickEffect::None => [0.; 4],
            ClickEffect::Ring if back > 0. => [0.; 4],
            ClickEffect::Ring => self.ring(self.project.edit.source_time(t), pointer[0], fit),
        };
        let rgb = |[r, g, b]: [u8; 3]| [r, g, b].map(|v| f32::from(v) / 255.);
        let (kind, angle, colors) = match &style.background {
            Background::Gradient { colors, angle } => (1., *angle, colors.map(rgb)),
            Background::Color { color } => (1., 0., [rgb(*color); 3]),
            Background::Waves { colors, angle } => (2., *angle, colors.map(rgb)),
            Background::Picture { .. } => (3., 0., [[0.; 3]; 3]),
            Background::None if recording.source == SourceKind::Picture => (-1., 0., [[0.; 3]; 3]),
            Background::None => (0., 0., [[0.; 3]; 3]),
        };
        let (person, corner) = self.person(t, self.camera.at(t).scale as f32);
        Uniforms {
            target: [0., 0., size[0], size[1]],
            canvas: [size[0], size[1], samples, rounding + side],
            frame,
            view,
            pointer,
            ring,
            options: [
                style.shadow,
                kind,
                angle.to_radians(),
                f32::from(look as u8),
            ],
            colors: colors.map(|[r, g, b]| [r, g, b, 1.]),
            person: person.map(|side| side as f32 * short),
            over: [
                corner as f32 * short,
                f32::from(u8::from(self.person)),
                f32::from(u8::from(style.camera.mirrored)),
                0.,
            ],
            signs: self.signs(t, frame),
            room: self.room(t).map(|side| side as f32 * short),
            rim: [side, top, f32::from(style.frame as u8), rounding],
        }
    }

    fn signs(&self, t: f64, frame: [f32; 4]) -> [[f32; 4]; 2 * SIGNS] {
        let edit = &self.project.edit;
        let still = self.project.recording.source == SourceKind::Picture;
        let ease = |x: f64| {
            let x = x.clamp(0., 1.);
            x * x * (3. - 2. * x)
        };
        let mut signs = [[0.; 4]; 2 * SIGNS];
        let covers = |sign: &&crate::project::Sign| sign.kind == Point::Blur;
        let shown = edit
            .signs
            .iter()
            .filter(covers)
            .chain(edit.signs.iter().filter(|sign| !covers(sign)))
            .filter_map(|sign| {
                let [from, to] = [sign.start, sign.end].map(|t| edit.video_time(t));
                if still {
                    return Some((sign, 1., 1.));
                }
                let go = if to >= edit.length() - 0.01 {
                    1.
                } else {
                    ease((to - t) / 0.25)
                };
                (from..to).contains(&t).then(|| match sign.kind {
                    // Nothing may be read before or after it.
                    Point::Blur => (sign, 1., 1.),
                    Point::Arrow => {
                        let come = ((t - from + 0.04) / 0.4).min(1.);
                        (sign, go, 1. - (1. - come).powi(3))
                    }
                    Point::Spotlight | Point::Magnifier => {
                        (sign, go.min(ease((t - from) / 0.35)), 1.)
                    }
                })
            });
        for (i, (sign, strength, drawn)) in shown.enumerate() {
            let place = |spot: [f64; 2]| {
                [0, 1].map(|axis| frame[axis] + spot[axis] as f32 * frame[axis + 2])
            };
            let ([a, b], [c, d]) = (place(sign.from), place(sign.to));
            let (corners, kind) = match sign.kind {
                Point::Arrow => ([a, b, c, d], 1.),
                Point::Spotlight => ([a.min(c), b.min(d), a.max(c), b.max(d)], 2.),
                Point::Magnifier => ([a.min(c), b.min(d), a.max(c), b.max(d)], 4.),
                Point::Blur => ([a.min(c), b.min(d), a.max(c), b.max(d)], 3.),
            };
            if i < SIGNS {
                signs[2 * i] = corners;
                signs[2 * i + 1] = [kind, strength as f32, drawn as f32, f32::from(sign.solid)];
            } else if sign.kind == Point::Blur {
                // Combine the closest pair, including the new cover. Combining
                // all overflow with one fixed slot can blank unrelated areas.
                let mut pair = (f32::INFINITY, 0, 0, [0.; 4]);
                let area = |r: [f32; 4]| (r[2] - r[0]) * (r[3] - r[1]);
                for left in 0..SIGNS {
                    let x = signs[2 * left];
                    for right in left + 1..=SIGNS {
                        let y = if right == SIGNS {
                            corners
                        } else {
                            signs[2 * right]
                        };
                        let joined = [
                            x[0].min(y[0]),
                            x[1].min(y[1]),
                            x[2].max(y[2]),
                            x[3].max(y[3]),
                        ];
                        let extra = area(joined) - area(x).max(area(y));
                        if extra < pair.0 {
                            pair = (extra, left, right, joined)
                        }
                    }
                }
                let (_, left, right, joined) = pair;
                signs[2 * left] = joined;
                signs[2 * left + 1][3] = 1.;
                if right < SIGNS {
                    signs[2 * right] = corners;
                    signs[2 * right + 1] = [kind, 1., 1., f32::from(sign.solid)];
                }
            } else {
                break;
            }
        }
        signs
    }

    fn press(&self, t: f64) -> f32 {
        let next = self.clicks.partition_point(|&click| click < t - 0.4);
        let Some(&click) = self.clicks.get(next) else {
            return 1.;
        };
        let x = (t - click) / 0.11;
        let depth = if x < 0. {
            (-x * x * 2.).exp()
        } else {
            (-x * x / 3.).exp()
        };
        1. - 0.2 * depth as f32
    }

    fn ring(&self, t: f64, pointer: [f32; 4], fit: f32) -> [f32; 4] {
        const LASTS: f64 = 0.55;
        let next = self.clicks.partition_point(|&click| click < t - LASTS);
        match self.clicks.get(next) {
            Some(&click) if click <= t && pointer[3] > 0. => {
                let age = ((t - click) / LASTS) as f32;
                let out = 1. - (1. - age).powi(3);
                let at = self.path.at(click);
                let unit = self.project.recording.scale as f32 * fit;
                [
                    pointer[0] + (at[0] - self.path.at(t)[0]) as f32 * fit,
                    pointer[1] + (at[1] - self.path.at(t)[1]) as f32 * fit,
                    (8. + 24. * out) * unit * self.project.edit.style.cursor_size.max(1.).sqrt(),
                    (1. - age).powi(2) * pointer[3],
                ]
            }
            _ => [0.; 4],
        }
    }

    // Fades the pointer out when it leaves the picture or has rested a while.
    fn presence(&self, t: f64) -> f32 {
        const FADE: f64 = 0.25;
        let moves = &self.track.moves;
        if moves.is_empty() {
            return 0.;
        }
        let shown = |t: f64| self.track.at(t).is_some_and(|s| s.visible);
        let mut alpha: f64 = [-1., -0.5, 0., 0.5, 1.]
            .iter()
            .map(|k| {
                if shown((t + k * FADE / 2.).max(0.)) {
                    0.2
                } else {
                    0.
                }
            })
            .sum();
        if self.project.edit.style.cursor_hides {
            if self
                .track
                .at(t)
                .is_some_and(|s| s.look == crate::pointer::Look::Text)
                && let Some(rest) = self.path.rests.iter().find(|r| r.start <= t && t <= r.end)
            {
                alpha *= 1. - ((t - rest.start - 0.45).min(rest.end - t) / FADE).clamp(0., 1.);
            }
            // Reveal the control after a click. Return before motion or
            // the next press, including a second click at the same spot.
            let i = self.clicks.partition_point(|&click| click <= t);
            if i > 0 {
                let click = self.clicks[i - 1];
                let j = self.path.rests.partition_point(|rest| rest.end < t);
                if let Some(rest) = self.path.rests.get(j)
                    && rest.start <= t
                    && rest.start <= click + 0.15
                {
                    let until = self
                        .clicks
                        .get(i)
                        .copied()
                        .unwrap_or(rest.end)
                        .min(rest.end);
                    let fade = ((t - click - 0.18) / 0.18)
                        .min((until - t) / 0.18)
                        .clamp(0., 1.);
                    alpha *= 1. - 0.92 * fade;
                }
            }
            for [start, end] in &self.track.typing {
                let hide = ((t - start - 0.1) / 0.3).clamp(0., 1.);
                // It is back as soon as the hand is.
                let next = self.path.rests.iter().find(|rest| rest.end >= *start);
                let moved = next
                    .map_or(*end, |rest| rest.end.max(*start))
                    .min(end + 0.4);
                let back = ((t - moved) / 0.2).clamp(0., 1.);
                alpha *= (1. - hide).max(back);
            }
        }
        alpha as f32
    }
}
