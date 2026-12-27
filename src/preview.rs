//! Shows a frame of the finished video inside the window.

use crate::media::Picture;
use crate::project::{self, Focus, Sign, Zoom};
use crate::render::Compositor;
use crate::scene::Plan;
use enzui_widgets::theme_lookup::palette;
use iced::advanced::{Layout, Shell, Widget, layout, renderer, widget};
use iced::mouse::{self, Cursor};
use iced::widget::canvas;
use iced::widget::shader::{self, Action, Viewport};
use iced::{Element, Event, Fill, Length, Point, Rectangle, Renderer, Size, Theme, wgpu};
use std::sync::Arc;

pub struct Preview {
    pub plan: Arc<Plan>,
    pub picture: Picture,
    /// Seconds into the finished video.
    pub at: f64,
    /// Seconds a frame lasts, which sets how far things blur while they move.
    pub step: f64,
    pub pick: Pick,
    pub editing: Option<usize>,
}

/// What a press on the picture is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Word,
    Play,
    Area(Zoom),
    Text([f32; 2]),
    Sign(Sign),
}

/// What of a mark or text is held, and where it was taken.
#[derive(Clone, Copy, Debug)]
pub enum Held {
    Text([f32; 2]),
    // Which end gives its place, across and down; both ends when all of it moves.
    End([usize; 2]),
    Whole([f64; 2], Sign),
    Middle([f64; 2]),
    Corner([f64; 2]),
}

/// A press on the picture.
#[derive(Clone, Copy, Debug)]
pub enum Press {
    Word([f64; 2]),
    Play,
    Area([f64; 2], f64),
    Place([f32; 2]),
    Placed,
    Sign([f64; 2], [f64; 2]),
    Choose(Option<usize>),
    Blank,
}

#[derive(Debug)]
pub struct Frame {
    plan: Arc<Plan>,
    picture: Picture,
    at: f64,
    step: f64,
    editing: Option<usize>,
}

impl Preview {
    // The end of a mark under the cursor: which one gives the place across
    // and which the one down.
    fn end(&self, sign: &Sign, at: [f32; 2], size: Size) -> Option<[usize; 2]> {
        ends(&self.plan, self.at, sign)
            .into_iter()
            .map(|(end, place)| {
                let far = |axis: usize, side: f32| (place[axis] as f32 - at[axis]) * side;
                (end, far(0, size.width).hypot(far(1, size.height)))
            })
            .filter(|(_, far)| *far < 18.)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(end, _)| end)
    }
}

fn ends(plan: &Plan, t: f64, sign: &Sign) -> Vec<([usize; 2], [f64; 2])> {
    let ends: &[[usize; 2]] = match sign.kind {
        project::Point::Arrow => &[[0, 0], [1, 1]],
        _ => &[[0, 0], [0, 1], [1, 0], [1, 1]],
    };
    let both = [sign.from, sign.to];
    let place = |end: &[usize; 2]| (*end, plan.shown(t, [both[end[0]][0], both[end[1]][1]]));
    ends.iter().map(place).collect()
}

/// The largest and the smallest area a zoom can show, as its enlargement.
pub const ZOOMS: [f64; 2] = [1., 4.];

fn area(plan: &Plan, t: f64, zoom: &Zoom) -> [f64; 3] {
    let spot = match zoom.focus {
        Focus::Point { x, y } => [x, y],
        Focus::Pointer => [0.5; 2],
    };
    plan.area(t, spot, zoom.scale.max(1.))
}

fn corner([left, top, side]: [f64; 3], at: [f32; 2], size: Size) -> Option<[bool; 2]> {
    let near = |from: f64, at: f32, long: f32| {
        let far = [from, from + side].map(|edge| (edge as f32 - at).abs() * long);
        (far[1] < far[0], far[0].min(far[1]))
    };
    let (right, across) = near(left, at[0], size.width);
    let (bottom, down) = near(top, at[1], size.height);
    (across.max(down) < 16.).then_some([right, bottom])
}

/// Shows the area of a zoom in the whole picture.
pub struct Area {
    pub plan: Arc<Plan>,
    pub at: f64,
    pub zoom: Zoom,
}

impl canvas::Program<Press> for Area {
    type State = ();

    fn draw(
        &self,
        (): &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<canvas::Geometry> {
        const ARM: f32 = 16.;
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let Size { width, height } = bounds.size();
        let [left, top, side] = area(&self.plan, self.at, &self.zoom).map(|v| v as f32);
        let (x, y) = (left * width, top * height);
        let (right, bottom) = (x + side * width, y + side * height);
        let shade = iced::Color {
            a: 0.5,
            ..iced::Color::BLACK
        };
        for (from, to) in [
            ([0., 0.], [width, y]),
            ([0., bottom], [width, height]),
            ([0., y], [x, bottom]),
            ([right, y], [width, bottom]),
        ] {
            let size = Size::new((to[0] - from[0]).max(0.), (to[1] - from[1]).max(0.));
            frame.fill_rectangle(from.into(), size, shade);
        }
        let line = |wide: f32| {
            canvas::Stroke::default()
                .with_color(iced::Color::WHITE)
                .with_width(wide)
        };
        let size = Size::new(right - x, bottom - y);
        frame.stroke_rectangle(Point::new(x, y), size, line(1.5));
        let accent = palette(theme).accent;
        for (x, inward) in [(x, ARM), (right, -ARM)] {
            for (y, down) in [(y, ARM), (bottom, -ARM)] {
                let arms = canvas::Path::new(|path| {
                    path.move_to(Point::new(x + inward, y));
                    path.line_to(Point::new(x, y));
                    path.line_to(Point::new(x, y + down));
                });
                for (color, wide) in [(iced::Color::WHITE, 7.), (accent, 4.)] {
                    let stroke = line(wide)
                        .with_color(color)
                        .with_line_cap(canvas::LineCap::Round)
                        .with_line_join(canvas::LineJoin::Round);
                    frame.stroke(&arms, stroke);
                }
            }
        }
        vec![frame.into_geometry()]
    }
}

/// Shows where a chosen mark can be taken hold of.
pub struct Handles {
    pub plan: Arc<Plan>,
    pub at: f64,
    pub sign: Sign,
}

impl canvas::Program<Press> for Handles {
    type State = ();

    fn draw(
        &self,
        (): &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<canvas::Geometry> {
        let accent = palette(theme).accent;
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let ends = ends(&self.plan, self.at, &self.sign);
        let place =
            |[x, y]: [f64; 2]| Point::new(x as f32 * bounds.width, y as f32 * bounds.height);
        if let [(_, a), _, _, (_, b)] = ends.as_slice() {
            let (a, b) = (place(*a), place(*b));
            let corner = Point::new(a.x.min(b.x), a.y.min(b.y));
            let size = Size::new((a.x - b.x).abs(), (a.y - b.y).abs());
            frame.stroke_rectangle(
                corner,
                size,
                canvas::Stroke::default().with_color(accent).with_width(1.5),
            );
        }
        for (_, at) in ends {
            frame.fill(&canvas::Path::circle(place(at), 7.), iced::Color::WHITE);
            frame.fill(&canvas::Path::circle(place(at), 5.), accent);
        }
        vec![frame.into_geometry()]
    }
}

impl shader::Program<Press> for Preview {
    type State = Option<Held>;
    type Primitive = Frame;

    fn update(
        &self,
        held: &mut Option<Held>,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Press>> {
        let part = |at: Point| [at.x / bounds.width, at.y / bounds.height];
        let press = match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let at = part(cursor.position_in(bounds)?);
                let spot = self.plan.spot(self.at, at);
                match self.pick {
                    Pick::Word => Press::Word(spot),
                    Pick::Play => match self.plan.signed(self.at, spot) {
                        Some(i) => Press::Choose(Some(i)),
                        None => Press::Play,
                    },
                    Pick::Sign(sign) => {
                        // Keep the centre available even on a very thin selected box.
                        if sign.kind == project::Point::Blur
                            && (0..2).all(|axis| {
                                let a = sign.from[axis];
                                let b = sign.to[axis];
                                (spot[axis] - (a + b) / 2.).abs() <= (a - b).abs() * 0.32
                            })
                        {
                            *held = Some(Held::Whole(spot, sign));
                            return Some(Action::capture());
                        }
                        if let Some(end) = self.end(&sign, at, bounds.size()) {
                            *held = Some(Held::End(end));
                            return Some(Action::capture());
                        }
                        match self.plan.signed(self.at, spot) {
                            Some(i) if self.plan.project().edit.signs[i] == sign => {
                                *held = Some(Held::Whole(spot, sign));
                                return Some(Action::capture());
                            }
                            other => Press::Choose(other),
                        }
                    }
                    Pick::Area(zoom) => {
                        let [left, top, side] = area(&self.plan, self.at, &zoom);
                        let point = at.map(f64::from);
                        if let Some([right, bottom]) = corner([left, top, side], at, bounds.size())
                        {
                            let other = |from: f64, far: bool| if far { from } else { from + side };
                            *held = Some(Held::Corner([other(left, right), other(top, bottom)]));
                            return Some(Action::capture());
                        }
                        let inside = [left, top]
                            .iter()
                            .zip(point)
                            .all(|(&from, at)| (from..from + side).contains(&at));
                        if inside {
                            let middle = [left, top].map(|from| from + side / 2.);
                            *held =
                                Some(Held::Middle([0, 1].map(|axis| point[axis] - middle[axis])));
                            return Some(Action::capture());
                        }
                        *held = Some(Held::Middle([0.; 2]));
                        Press::Area(self.plan.aim(self.at, point, zoom.scale), zoom.scale)
                    }
                    Pick::Text(place) => {
                        *held = Some(Held::Text([at[0] - place[0], at[1] - place[1]]));
                        return Some(Action::capture());
                    }
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let held = (*held)?;
                let at = part(Point::new(position.x - bounds.x, position.y - bounds.y));
                let off = match (held, self.pick) {
                    (Held::Text(off), _) => off,
                    (Held::Middle(off), Pick::Area(zoom)) => {
                        let middle = [0, 1].map(|axis| f64::from(at[axis]) - off[axis]);
                        let spot = self.plan.aim(self.at, middle, zoom.scale);
                        let area = Press::Area(spot, zoom.scale);
                        return Some(Action::publish(area).and_capture());
                    }
                    (Held::Corner(from), Pick::Area(_)) => {
                        let by = [0, 1].map(|axis| f64::from(at[axis]) - from[axis]);
                        let side = by[0].abs().max(by[1].abs());
                        let scale = (1. / side.max(0.01)).clamp(ZOOMS[0], ZOOMS[1]);
                        let middle = [0, 1].map(|axis| from[axis] + by[axis].signum() / scale / 2.);
                        let spot = self.plan.aim(self.at, middle, scale);
                        return Some(Action::publish(Press::Area(spot, scale)).and_capture());
                    }
                    (Held::End(end), Pick::Sign(sign)) => {
                        let spot = self.plan.spot(self.at, at);
                        let mut ends = [sign.from, sign.to];
                        ends[end[0]][0] = spot[0];
                        ends[end[1]][1] = spot[1];
                        let sign = Press::Sign(ends[0], ends[1]);
                        return Some(Action::publish(sign).and_capture());
                    }
                    (Held::Whole(from, sign), Pick::Sign(_)) => {
                        let spot = self.plan.spot(self.at, at);
                        let by = [0, 1].map(|axis| {
                            let ends = [sign.from[axis], sign.to[axis]];
                            let (low, high) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
                            (spot[axis] - from[axis]).clamp(-low, 1. - high)
                        });
                        let moved = |end: [f64; 2]| [end[0] + by[0], end[1] + by[1]];
                        let sign = Press::Sign(moved(sign.from), moved(sign.to));
                        return Some(Action::publish(sign).and_capture());
                    }
                    _ => return None,
                };
                let place = [0, 1].map(|axis| {
                    let place = (at[axis] - off[axis]).clamp(0.02, 0.98);
                    // The middle is easy to hit.
                    if (place - 0.5).abs() < 0.015 {
                        0.5
                    } else {
                        place
                    }
                });
                Press::Place(place)
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                held.take()?;
                Press::Placed
            }
            _ => return None,
        };
        Some(Action::publish(press).and_capture())
    }

    fn mouse_interaction(
        &self,
        held: &Option<Held>,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        match self.pick {
            Pick::Area(zoom) if !matches!(held, Some(Held::Middle(_))) => {
                let Some(at) = cursor.position_in(bounds) else {
                    return mouse::Interaction::default();
                };
                let at = [at.x / bounds.width, at.y / bounds.height];
                let [left, top, side] = area(&self.plan, self.at, &zoom);
                match corner([left, top, side], at, bounds.size()) {
                    Some([right, bottom]) if right == bottom => {
                        mouse::Interaction::ResizingDiagonallyDown
                    }
                    Some(_) => mouse::Interaction::ResizingDiagonallyUp,
                    None => mouse::Interaction::Grab,
                }
            }
            _ if held.is_some() => mouse::Interaction::Grabbing,
            Pick::Text(_) | Pick::Sign(_) if cursor.is_over(bounds) => mouse::Interaction::Grab,
            _ => mouse::Interaction::default(),
        }
    }

    fn draw(&self, _: &Option<Held>, _: Cursor, _: Rectangle) -> Frame {
        Frame {
            plan: self.plan.clone(),
            picture: self.picture.clone(),
            at: self.at,
            step: self.step,
            editing: self.editing,
        }
    }
}

impl shader::Primitive for Frame {
    type Pipeline = Compositor;

    fn prepare(
        &self,
        compositor: &mut Compositor,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let area = *bounds * viewport.scale_factor();
        let size = [area.width.round(), area.height.round()];
        let mut scene = self
            .plan
            .frame_except(self.at, self.step, size, self.editing);
        scene.uniforms.target = [area.x.round(), area.y.round(), size[0], size[1]];
        if let Err(error) = compositor.prepare(device, queue, &scene, &self.picture) {
            eprintln!("preview not drawn: {error}");
        }
    }

    fn render(
        &self,
        compositor: &Compositor,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        clip: &Rectangle<u32>,
    ) {
        compositor.draw(encoder, target, [clip.x, clip.y, clip.width, clip.height]);
    }
}

impl shader::Pipeline for Compositor {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        Self::new(device, queue, format)
    }
}

/// Reports a window that is drawn without a graphics device.
pub struct Probe;

impl Widget<Press, Theme, Renderer> for Probe {
    fn size(&self) -> Size<Length> {
        Size::new(Fill, Fill)
    }

    fn layout(&mut self, tree: &mut widget::Tree, _: &Renderer, limits: &layout::Limits) {
        layout::atomic_node(limits, Fill, Fill).apply(tree);
    }

    fn update(
        &mut self,
        _: &mut widget::Tree,
        _: &Event,
        _: Layout,
        _: Cursor,
        renderer: &Renderer,
        shell: &mut Shell<'_, Press>,
        _: &Rectangle,
    ) {
        if matches!(renderer, Renderer::Secondary(_)) {
            shell.publish(Press::Blank);
        }
    }

    fn draw(
        &self,
        _: &widget::Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        _: Layout,
        _: Cursor,
        _: &Rectangle,
    ) {
    }
}

impl From<Probe> for Element<'_, Press> {
    fn from(probe: Probe) -> Self {
        Self::new(probe)
    }
}

/// Only the editor draws these outlines. A suggestion must never silently
/// become an accepted mark in an export or in the saved project.
pub struct Suggestions<'a> {
    pub plan: &'a Plan,
    pub scan: &'a crate::privacy::Scan,
    pub at: f64,
}

impl canvas::Program<Press> for Suggestions<'_> {
    type State = ();
    fn draw(
        &self,
        (): &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let t = self.plan.project().edit.source_time(self.at);
        let point = |spot| {
            let [x, y] = self.plan.shown(self.at, spot);
            Point::new(x as f32 * bounds.width, y as f32 * bounds.height)
        };
        for track in &self.scan.suggestions {
            if let Some(mark) = track.signs.iter().find(|s| (s.start..s.end).contains(&t)) {
                let (a, b) = (point(mark.from), point(mark.to));
                let size = Size::new(b.x - a.x, b.y - a.y);
                for (color, width) in [(iced::Color::WHITE, 3.), (palette(theme).accent, 1.5)] {
                    frame.stroke_rectangle(
                        a,
                        size,
                        canvas::Stroke::default()
                            .with_color(color)
                            .with_width(width),
                    );
                }
            }
        }
        vec![frame.into_geometry()]
    }
}
