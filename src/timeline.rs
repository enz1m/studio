//! The strip under the picture: what is kept, and where the camera zooms.

use crate::i18n::tr;
use crate::project::{Clip, Edit, Point as Mark, Project};
use crate::sound::WAVE;
use enzui_widgets::theme_lookup::palette;
use iced::advanced::image::Image;
use iced::keyboard::{self, Modifiers};
use iced::mouse::{self, Cursor, Interaction, ScrollDelta};
use iced::touch;
use iced::widget::canvas::{self, Action, Frame, Geometry, Path, Stroke, Text};
use iced::widget::image;
use iced::{Color, Event, Pixels, Point, Rectangle, Renderer, Size, Theme, alignment};
use std::time::{Duration, Instant};

const SOUND: f32 = 26.;
const TEXTS: f32 = 25.;
const SIDE: f32 = 14.;
const RULER: f32 = 22.;
const GAP: f32 = 7.;
const BELOW: f32 = 11.;
const EDGE: f32 = 14.;
const BESIDE: f32 = 6.;
const TWICE: (Duration, f32) = (Duration::from_millis(400), 6.);
/// The shortest thing worth keeping, in seconds.
pub const SHORTEST: f64 = 0.3;

/// The lowest and the highest strip.
#[must_use]
pub fn heights(heard: bool, edit: &Edit) -> [f32; 2] {
    let sound = if heard { SOUND } else { 0. };
    let more = written(edit).max(TEXTS) + signed(edit).max(25.);
    [120., 190.].map(|height| height + sound + more)
}

fn written(edit: &Edit) -> f32 {
    text_lanes(edit)
        .iter()
        .max()
        .map_or(0., |last| TEXTS * (last + 1).min(3) as f32)
}

fn signed(edit: &Edit) -> f32 {
    match lanes(edit).iter().max() {
        // Marks often come together.
        Some(most) => 5. + 20. * (most + 1).min(3) as f32,
        None => 0.,
    }
}

fn lanes(edit: &Edit) -> Vec<usize> {
    rows_for(edit.signs.iter().map(|s| (s.start, s.end)))
}

fn text_lanes(edit: &Edit) -> Vec<usize> {
    rows_for(edit.texts.iter().map(|t| (t.start, t.end)))
}

fn rows_for(ranges: impl Iterator<Item = (f64, f64)>) -> Vec<usize> {
    let mut ends: Vec<f64> = Vec::new();
    let mut lane = |start: f64, end: f64| {
        let free = ends.iter().position(|last| *last <= start + 0.001);
        let lane = free.unwrap_or(ends.len());
        ends.resize(ends.len().max(lane + 1), 0.);
        ends[lane] = end;
        lane
    };
    ranges.map(|(start, end)| lane(start, end)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Clip(usize),
    Zoom(usize),
    Text(usize),
    Sign(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    // Seconds of the finished video.
    Seek(f64),
    Scrub(f64),
    Select(Option<Item>),
    // Moves something, or one of its ends, to these seconds of the finished
    // video.
    Pull(Item, Part, [f64; 2]),
    Add(f64),
    Magnify(f64, f64),
    // Seconds to go along the enlarged strip.
    Slide(f64),
    Done,
}

#[derive(Clone, Copy)]
pub struct Timeline<'a> {
    pub removal: Option<(bool, f64)>,
    pub project: &'a Project,
    /// Small pictures by recording seconds.
    pub pictures: &'a [(f64, image::Handle)],
    /// How loud the microphone and the computer are, [`WAVE`] times a second.
    pub waves: [&'a [f32]; 2],
    pub clicks: &'a [f64],
    pub at: f64,
    pub selected: Option<Item>,
    /// The first moment that is seen, and how many seconds are.
    pub window: [f64; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Start,
    Middle,
    End,
}

#[derive(Clone, Copy, Debug)]
enum Drag {
    Seek,
    Reach {
        item: Item,
        part: Part,
        from: f32,
        ends: [f64; 2],
        moved: bool,
    },
}

#[derive(Debug, Default)]
pub struct State {
    drag: Option<Drag>,
    pressed: Option<(Instant, Point)>,
    modifiers: Modifiers,
}

/// When something is in the finished video.
#[must_use]
pub fn span(edit: &Edit, item: Item) -> Option<[f64; 2]> {
    let [start, end] = match item {
        Item::Clip(i) => {
            let clip = edit.clips.get(i)?;
            let start = edit.clips[..i]
                .iter()
                .fold(0., |sum, clip| sum + clip.length());
            return Some([start, start + clip.length()]);
        }
        Item::Zoom(i) => edit.zooms.get(i).map(|zoom| [zoom.start, zoom.end]),
        Item::Text(i) => edit.texts.get(i).map(|text| [text.start, text.end]),
        Item::Sign(i) => edit.signs.get(i).map(|sign| [sign.start, sign.end]),
    }?;
    Some([start, end].map(|t| edit.video_time(t)))
}

/// What lies under the marks. Pictures always cover the lines drawn with them.
pub struct Below<'a>(pub Timeline<'a>);

impl Timeline<'_> {
    fn rows(&self, height: f32) -> [[f32; 2]; 5] {
        let heard = self.waves.iter().any(|wave| !wave.is_empty());
        let sound = if heard { SOUND } else { 0. };
        let top = RULER + 6.;
        let [texts, signs] = [written, signed].map(|row| row(&self.project.edit));
        let room = height - top - GAP - BELOW - sound - texts - signs;
        let clips = (room * 0.62).round();
        let below = top + clips + sound;
        [
            [top, clips],
            [top + clips + 3., (sound - 3.).max(0.)],
            [below + GAP, room - clips],
            [below + GAP + room - clips + 3., (texts - 3.).max(0.)],
            [
                below + GAP + room - clips + texts + 3.,
                (signs - 3.).max(0.),
            ],
        ]
    }

    fn length(&self) -> f64 {
        self.project.edit.length().max(0.001)
    }

    fn x(&self, t: f64, width: f32) -> f32 {
        let [from, shown] = self.window;
        SIDE + ((t - from) / shown) as f32 * (width - 2. * SIDE)
    }

    fn time(&self, x: f32, width: f32) -> f64 {
        let [from, shown] = self.window;
        (from + f64::from((x - SIDE) / (width - 2. * SIDE).max(1.)) * shown)
            .clamp(0., self.length())
    }

    fn block(&self, item: Item, size: Size) -> Rectangle {
        let (width, [clips, _, zooms, texts, signs]) = (size.width, self.rows(size.height));
        let edit = &self.project.edit;
        let row = |[top, height]: [f32; 2], lanes: Vec<usize>, i: usize| {
            let high = height / (lanes.iter().max().unwrap_or(&0) + 1) as f32;
            [top + high * lanes[i] as f32, high - 1.]
        };
        let ([y, height], gap) = match item {
            Item::Clip(_) => (clips, 1.),
            Item::Zoom(_) => (zooms, 0.5),
            Item::Text(i) => (row(texts, text_lanes(edit), i), 0.5),
            Item::Sign(i) => (row(signs, lanes(edit), i), 0.5),
        };
        let [start, end] = span(edit, item).unwrap_or_default();
        let (from, to) = (self.x(start, width) + gap, self.x(end, width) - gap);
        Rectangle::new(Point::new(from, y), Size::new((to - from).max(0.), height))
    }

    fn hit(&self, at: Point, size: Size) -> Option<(Item, Part)> {
        let edit = &self.project.edit;
        let zooms = (0..edit.zooms.len()).map(Item::Zoom);
        let clips = (0..edit.clips.len()).map(Item::Clip);
        let texts = (0..edit.texts.len()).map(Item::Text);
        let signs = (0..edit.signs.len()).map(Item::Sign);
        // The two ends of the video can be pulled however short its first and
        // last parts are.
        let [[top, height], ..] = self.rows(size.height);
        if (top..top + height).contains(&at.y) && !edit.clips.is_empty() {
            let [from, to] = [0., self.length()].map(|t| self.x(t, size.width));
            if (-BESIDE..EDGE).contains(&(to - at.x)) {
                return Some((Item::Clip(edit.clips.len() - 1), Part::End));
            }
            if (-BESIDE..EDGE).contains(&(at.x - from)) {
                return Some((Item::Clip(0), Part::Start));
            }
        }
        let parts = zooms
            .chain(texts)
            .chain(signs)
            .chain(clips)
            .filter_map(|item| {
                let block = self.block(item, size);
                let (from, to) = (block.x, block.x + block.width);
                if block.width <= 0. || at.y < block.y || at.y > block.y + block.height {
                    return None;
                }
                // Too narrow for handles inside: all of it moves, and they are
                // beside it.
                let narrow = block.width < 3. * EDGE && !matches!(item, Item::Clip(_));
                if narrow && at.x > from - 2. && at.x < to + 2. {
                    let far = (from - at.x).max(at.x - to).max(0.);
                    return Some((far, item, Part::Middle));
                }
                if at.x < from || at.x > to {
                    let (part, far) = if at.x < from {
                        (Part::Start, from - at.x)
                    } else {
                        (Part::End, at.x - to)
                    };
                    return (far <= BESIDE).then_some((far, item, part));
                }
                let edge = EDGE.min(block.width / 4.);
                let part = if at.x > to - edge {
                    Part::End
                } else if at.x < from + edge {
                    Part::Start
                } else {
                    Part::Middle
                };
                Some((0., item, part))
            });
        parts
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, item, part)| (item, part))
    }

    fn press(&self, state: &mut State, at: Point, size: Size) -> Change {
        let width = size.width;
        let hit = (at.y > RULER).then(|| self.hit(at, size)).flatten();
        let before = state.pressed.replace((Instant::now(), at));
        let Some((item, part)) = hit else {
            let [_, _, [top, height], ..] = self.rows(size.height);
            let twice = before.is_some_and(|(when, place)| {
                when.elapsed() < TWICE.0 && place.distance(at) < TWICE.1
            });
            if twice && (top..top + height).contains(&at.y) {
                state.pressed = None;
                return Change::Add(self.time(at.x, width));
            }
            state.drag = Some(Drag::Seek);
            return Change::Seek(self.time(at.x, width));
        };
        state.drag = Some(Drag::Reach {
            item,
            part,
            from: at.x,
            ends: span(&self.project.edit, item).unwrap_or_default(),
            moved: false,
        });
        Change::Select(Some(item))
    }

    fn pull(&self, state: &mut State, x: f32, width: f32) -> Option<Change> {
        match state.drag.as_mut()? {
            Drag::Seek => Some(Change::Scrub(self.time(x, width))),
            Drag::Reach {
                item,
                part,
                from,
                ends: [start, end],
                moved,
            } => {
                if !*moved && (x - *from).abs() < 3. {
                    return None;
                }
                *moved = true;
                let by = f64::from((x - *from) / (width - 2. * SIDE).max(1.)) * self.window[1];
                let ends = match (*part, *item) {
                    (Part::Middle, Item::Clip(_)) => {
                        return Some(Change::Scrub(self.time(x, width)));
                    }
                    (Part::Start, _) => [*start + by, *end],
                    (Part::Middle, _) => [*start + by, *end + by],
                    (Part::End, _) => [*start, *end + by],
                };
                Some(Change::Pull(*item, *part, ends))
            }
        }
    }
}

impl canvas::Program<Change> for Timeline<'_> {
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Change>> {
        let width = bounds.width;
        let place = |at: Point| Point::new(at.x - bounds.x, at.y - bounds.y);
        let change = match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                self.press(state, cursor.position_in(bounds)?, bounds.size())
            }
            Event::Touch(touch::Event::FingerPressed { position, .. })
                if bounds.contains(*position) =>
            {
                self.press(state, place(*position), bounds.size())
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                self.pull(state, place(*position).x, width)?
            }
            Event::Touch(touch::Event::FingerMoved { position, .. }) => {
                self.pull(state, place(*position).x, width)?
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                match state.drag.take()? {
                    // A press on a block that did not move it also goes there.
                    Drag::Reach {
                        moved: false, from, ..
                    } => Change::Seek(self.time(from, width)),
                    _ => Change::Done,
                }
            }
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                state.modifiers = *modifiers;
                return None;
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let at = cursor.position_in(bounds)?;
                let [x, y] = match *delta {
                    ScrollDelta::Lines { x, y } => [x * 40., y * 40.],
                    ScrollDelta::Pixels { x, y } => [x, y],
                };
                if state.modifiers.command() {
                    Change::Magnify((f64::from(y) / 200.).exp(), self.time(at.x, width))
                } else {
                    let by = if x.abs() > y.abs() { x } else { y };
                    Change::Slide(-f64::from(by / width) * self.window[1])
                }
            }
            _ => return None,
        };
        Some(Action::publish(change).and_capture())
    }

    fn draw(
        &self,
        _: &State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let p = palette(theme);
        let on_accent = p.segment_selected_accent_fg();
        let mut frame = Frame::new(renderer, bounds.size());
        let width = bounds.width;
        let (size, [clips, ..]) = (bounds.size(), self.rows(bounds.height));
        self.ruler(&mut frame, width, p.text_muted, p.border);

        let edit = &self.project.edit;
        for (i, clip) in edit.clips.iter().enumerate() {
            let block = self.block(Item::Clip(i), size);
            // The held last picture is no change of speed worth telling.
            if (clip.speed - 1.).abs() > 0.01 && clip.speed > 0.1 {
                pace(&mut frame, block, clip.speed);
            }
            if self.selected == Some(Item::Clip(i)) {
                outline(&mut frame, block, p.accent);
            }
            if self.selected == Some(Item::Clip(i)) || i == 0 || i + 1 == edit.clips.len() {
                grips(&mut frame, block);
            }
        }
        for &click in self.clicks {
            if !edit.clips.iter().any(|c| (c.start..c.end).contains(&click)) {
                continue;
            }
            let at = Point::new(
                self.x(edit.video_time(click), width),
                clips[0] + clips[1] - 9.,
            );
            frame.fill(&Path::circle(at, 5.5), SHADOW);
            frame.fill(&Path::circle(at, 3.5), Color::WHITE);
        }
        for (i, zoom) in edit.zooms.iter().enumerate() {
            let block = self.block(Item::Zoom(i), size);
            if block.width <= 0. {
                continue;
            }
            let chosen = self.selected == Some(Item::Zoom(i));
            // What was set by hand stands out a little more.
            let quiet = Color {
                a: if zoom.automatic { 0.24 } else { 0.44 },
                ..p.accent
            };
            fill(&mut frame, block, if chosen { p.accent } else { quiet });
            if chosen && block.width >= 44. {
                grips(&mut frame, block);
            }
            if block.width > 27. {
                let color = if chosen { on_accent } else { p.text };
                label(
                    &mut frame,
                    block,
                    crate::view::times(zoom.scale as f32),
                    color,
                );
            }
        }

        for (i, text) in edit.texts.iter().enumerate() {
            let block = self.block(Item::Text(i), size);
            if block.width <= 0. {
                continue;
            }
            let chosen = self.selected == Some(Item::Text(i));
            let quiet = Color { a: 0.22, ..p.text };
            fill(&mut frame, block, if chosen { p.accent } else { quiet });
            let most = ((block.width - 12.) / 6.8).max(0.) as usize;
            if most > 2 {
                let mut words: String = text.text.chars().take(most).collect();
                if words.len() < text.text.len() {
                    words.pop();
                    words.push('…');
                }
                let color = if chosen { on_accent } else { p.text };
                label(&mut frame, block, words, color);
            }
        }

        for (i, sign) in edit.signs.iter().enumerate() {
            let block = self.block(Item::Sign(i), size);
            if block.width <= 0. {
                continue;
            }
            let chosen = self.selected == Some(Item::Sign(i));
            let quiet = Color { a: 0.22, ..p.text };
            fill(&mut frame, block, if chosen { p.accent } else { quiet });
            if block.width > 62. {
                let name = match sign.kind {
                    Mark::Arrow => tr("point-arrow"),
                    Mark::Spotlight => tr("point-spotlight"),
                    Mark::Magnifier => tr("point-magnifier"),
                    Mark::Blur => tr("point-blur"),
                };
                let color = if chosen { on_accent } else { p.text };
                label(&mut frame, block, name, color);
            }
        }

        // A cut shortens the ruler. Keep the removed source durations visible
        // at the corresponding grips, including after reopening the project.
        if width > 230.
            && let (Some(first), Some(last)) = (edit.clips.first(), edit.clips.last())
        {
            for (at, removed, right) in [
                (0., first.start, false),
                (
                    edit.length(),
                    self.project.recording.duration - last.end,
                    true,
                ),
            ] {
                let x = self.x(at, width);
                if removed < 0.05 || x < 0. || x > width {
                    continue;
                }
                let at = Point::new(if right { x - 84. } else { x + 16. }, clips[0] + 2.);
                let badge = Rectangle::new(at, Size::new(68., 18.));
                fill(&mut frame, badge, p.accent);
                label(&mut frame, badge, format!("−{removed:.1} s"), on_accent);
            }
        }
        if let Some((first, t)) = self.removal {
            let x = self.x(t, width).clamp(0., width);
            let start = if first { 0. } else { x };
            let wide = if first { x } else { width - x };
            frame.fill_rectangle(
                Point::new(start, 0.),
                Size::new(wide, size.height),
                Color::from_rgba(0.93, 0.22, 0.16, 0.32),
            );
            frame.fill_rectangle(
                Point::new(x, 0.),
                Size::new(2., size.height),
                Color::from_rgb(0.93, 0.22, 0.16),
            );
        }
        let x = self.x(self.at, width);
        frame.fill_rectangle(
            Point::new(x - 0.75, 16.),
            Size::new(1.5, size.height - 20.),
            p.text,
        );
        frame.fill(&Path::circle(Point::new(x, 14.), 5.), p.text);
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(&self, state: &State, bounds: Rectangle, cursor: Cursor) -> Interaction {
        let part = match state.drag {
            Some(Drag::Reach { item, part, .. }) => Some((item, part)),
            Some(Drag::Seek) => None,
            None => cursor
                .position_in(bounds)
                .and_then(|at| self.hit(at, bounds.size())),
        };
        match (part, state.drag) {
            (Some((_, Part::Start | Part::End)), _) => Interaction::ResizingHorizontally,
            (Some((Item::Clip(_), Part::Middle)), _) => Interaction::default(),
            (Some((_, Part::Middle)), Some(_)) => Interaction::Grabbing,
            (Some((_, Part::Middle)), None) => Interaction::Grab,
            _ => Interaction::default(),
        }
    }
}

impl canvas::Program<Change> for Below<'_> {
    type State = ();

    fn draw(
        &self,
        (): &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let p = palette(theme);
        let all = &self.0;
        let mut frame = Frame::new(renderer, bounds.size());
        let size = bounds.size();
        let [_, sound, zooms, texts, signs] = all.rows(size.height);
        let across = |[top, height]: [f32; 2]| {
            // Runs on where there is more to see.
            let left = all.x(0., size.width).max(-SIDE);
            let right = all.x(all.length(), size.width).min(size.width + SIDE);
            Rectangle::new(Point::new(left, top), Size::new(right - left, height))
        };
        fill(&mut frame, across(zooms), p.surface_alt);
        for row in [texts, signs] {
            if row[1] > 0. {
                fill(&mut frame, across(row), p.surface_alt);
            }
        }
        for (i, clip) in all.project.edit.clips.iter().enumerate() {
            let block = all.block(Item::Clip(i), size);
            fill(&mut frame, block, p.surface_selected);
            all.pictures(&mut frame, block, clip);
        }
        if sound[1] > 0. {
            fill(&mut frame, across(sound), p.surface_alt);
            all.sound(&mut frame, across(sound), [p.accent, p.text_muted]);
        }
        vec![frame.into_geometry()]
    }
}

impl Timeline<'_> {
    fn pictures(&self, frame: &mut Frame, block: Rectangle, clip: &Clip) {
        if self.pictures.is_empty() || block.width < 1. {
            return;
        }
        let recording = &self.project.recording;
        let wide = block.height * recording.width as f32 / recording.height.max(1) as f32;
        let wide = wide.clamp(16., 400.);
        let faded = if clip.speed > 1.01 { 0.5 } else { 1. };
        let Some(seen) = block.intersection(&Rectangle::with_size(frame.size())) else {
            return;
        };
        let width = frame.width();
        frame.with_clip(seen, |frame| {
            // Only those that are seen, however long the enlarged part is.
            let first = (-block.x / wide).max(0.) as usize;
            let last = ((width - block.x).min(block.width) / wide).ceil();
            for n in first..last.max(0.) as usize {
                let left = n as f32 * wide;
                let part = f64::from(((left + wide / 2.) / block.width).min(1.));
                let t = clip.start + part * (clip.end - clip.start);
                let next = self.pictures.partition_point(|(at, _)| *at <= t);
                let (_, picture) = &self.pictures[next.max(1) - 1];
                frame.draw_image(
                    Rectangle::new(
                        Point::new(block.x + left, block.y),
                        Size::new(wide, block.height),
                    ),
                    Image {
                        border_radius: 6.0.into(),
                        opacity: faded,
                        ..Image::new(picture.clone())
                    },
                );
            }
        });
    }

    // The microphone goes up from the middle and the computer down. One of
    // them alone goes both ways.
    fn sound(&self, frame: &mut Frame, area: Rectangle, colors: [Color; 2]) {
        const STEP: f32 = 3.;
        let width = frame.width();
        let edit = &self.project.edit;
        let alone = self.waves.iter().any(|wave| wave.is_empty());
        for (n, (wave, color)) in self.waves.into_iter().zip(colors).enumerate() {
            let loudest = wave.iter().copied().fold(0.02, f32::max);
            for step in 0..(area.width / STEP) as usize {
                let x = area.x + step as f32 * STEP;
                let from = edit.source_time(self.time(x, width));
                let to = edit.source_time(self.time(x + STEP, width));
                let [from, to] = [from, to].map(|t| (t * WAVE as f64) as usize);
                let part = wave.get(from..(to.max(from) + 1).min(wave.len()));
                let loud = part.unwrap_or_default().iter().copied().fold(0., f32::max);
                let high = (loud / loudest).sqrt() * (area.height / 2. - 2.);
                if high < 0.5 {
                    continue;
                }
                let middle = area.center_y();
                let (top, height) = match (alone, n) {
                    (true, _) => (middle - high, 2. * high),
                    (false, 0) => (middle - high, high),
                    (false, _) => (middle, high),
                };
                frame.fill_rectangle(Point::new(x, top), Size::new(2., height), color);
            }
        }
    }

    fn ruler(&self, frame: &mut Frame, width: f32, text: Color, line: Color) {
        let per_second = f64::from(width - 2. * SIDE) / self.window[1];
        let step = [1., 2., 5., 10., 15., 30., 60., 120., 300., 600.]
            .into_iter()
            .find(|step| step * per_second >= 62.)
            .unwrap_or(1800.);
        let [from, shown] = self.window;
        for n in (from / step) as u32..=((from + shown) / step) as u32 {
            let t = f64::from(n) * step;
            let x = self.x(t, width);
            frame.fill_rectangle(Point::new(x, 16.), Size::new(1., 7.), line);
            // The last label would run out of the strip.
            if x + 30. < width {
                frame.fill_text(Text {
                    content: format!("{}:{:02}", t as u64 / 60, t as u64 % 60),
                    position: Point::new(x + 4., 8.),
                    color: text,
                    size: Pixels(11.),
                    align_y: alignment::Vertical::Center,
                    ..Text::default()
                });
            }
        }
    }
}

fn rounded(area: Rectangle) -> Path {
    Path::rounded_rectangle(area.position(), area.size(), 6.0.into())
}

fn fill(frame: &mut Frame, area: Rectangle, color: Color) {
    frame.fill(&rounded(area), color);
}

const SHADOW: Color = Color {
    a: 0.62,
    ..Color::BLACK
};

fn pace(frame: &mut Frame, area: Rectangle, speed: f64) {
    let content = crate::view::times(speed as f32);
    let width = 11. + 6.5 * content.chars().count() as f32;
    if area.width < width + 2. {
        return;
    }
    let size = Size::new(width, 18.);
    let middle = area.center();
    let place = Point::new(middle.x - size.width / 2., middle.y - size.height / 2.);
    let place = Rectangle::new(place, size);
    frame.fill(
        &Path::rounded_rectangle(place.position(), size, 9.0.into()),
        SHADOW,
    );
    label(frame, place, content, Color::WHITE);
}

fn grips(frame: &mut Frame, area: Rectangle) {
    if area.width < 18. {
        return;
    }
    let h = 28_f32.min(area.height - 4.);
    for x in [area.x + 7., area.x + area.width - 7.] {
        let y = area.center().y - h / 2.;
        frame.fill_rectangle(
            Point::new(x - 7., y - 2.),
            Size::new(14., h + 4.),
            Color::WHITE,
        );
        frame.fill_rectangle(
            Point::new(x - 6., y - 1.),
            Size::new(12., h + 2.),
            Color::from_rgb8(15, 72, 196),
        );
        frame.fill_rectangle(Point::new(x - 1.5, y), Size::new(3., h), Color::WHITE);
    }
}

fn outline(frame: &mut Frame, area: Rectangle, color: Color) {
    frame.stroke(
        &rounded(area.shrink(1.)),
        Stroke::default().with_color(color).with_width(2.),
    );
}

fn label(frame: &mut Frame, area: Rectangle, content: String, color: Color) {
    // In the middle of what is seen of it.
    let (left, right) = (area.x.max(0.), (area.x + area.width).min(frame.width()));
    if right - left < 26. {
        return;
    }
    frame.fill_text(Text {
        content,
        position: Point::new(f32::midpoint(left, right), area.center_y()),
        color,
        size: Pixels(12.),
        align_x: iced::advanced::text::Alignment::Center,
        align_y: alignment::Vertical::Center,
        ..Text::default()
    });
}

#[test]
fn a_very_short_zoom_is_held_in_its_middle_and_pulled_beside_it() {
    let recording = crate::project::Recording {
        version: 1,
        created: 0,
        source: crate::project::SourceKind::Window,
        width: 1200,
        height: 800,
        scale: 1.,
        duration: 40.,
        media: None,
    };
    let mut edit = Edit::new(String::new(), &recording);
    edit.zooms = vec![crate::project::Zoom {
        start: 20.,
        end: 20.4,
        scale: 2.,
        focus: crate::project::Focus::Pointer,
        automatic: false,
        pace: crate::project::Pace::Normal,
    }];
    let project = Project {
        folder: Default::default(),
        recording,
        edit,
    };
    let timeline = Timeline {
        removal: None,
        project: &project,
        pictures: &[],
        waves: [&[]; 2],
        clicks: &[],
        at: 0.,
        selected: None,
        window: [0., 40.],
    };
    let size = Size::new(800., 160.);
    let block = timeline.block(Item::Zoom(0), size);
    assert!(block.width < 9.);
    let part = |x: f32| {
        timeline
            .hit(Point::new(x, block.center_y()), size)
            .map(|hit| hit.1)
    };
    assert_eq!(part(block.x + 0.5), Some(Part::Middle));
    assert_eq!(part(block.x + block.width - 0.5), Some(Part::Middle));
    assert_eq!(part(block.x - 4.), Some(Part::Start));
    assert_eq!(part(block.x + block.width + 4.), Some(Part::End));
}
