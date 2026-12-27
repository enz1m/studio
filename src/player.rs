//! Decodes the recording away from the interface.

use crate::media::{Footage, Picture};
use crate::project::Project;
use crate::render::Offscreen;
use crate::scene::Plan;
use iced::futures::channel::oneshot;
use iced::widget::image;
use std::sync::{Arc, mpsc};

type Request = ([f64; 2], bool, bool, oneshot::Sender<Option<Picture>>);

/// A decoder on its own thread, which ends when this is dropped.
pub struct Player {
    ask: mpsc::Sender<Request>,
}

impl Player {
    #[must_use]
    pub fn open(project: Project) -> Self {
        let (ask, asked) =
            mpsc::channel::<([f64; 2], bool, bool, oneshot::Sender<Option<Picture>>)>();
        std::thread::spawn(move || {
            let mut reader = None;
            while let Ok((t, coarse, sharp, answer)) = asked.recv() {
                // Keep only the returned full-size picture, never a second
                // decoder or a history of 4K frames between seeks.
                if sharp {
                    reader = None;
                    if let Some(picture) = Footage::paused(&project, t) {
                        let _ = answer.send(Some(picture));
                        continue;
                    }
                }
                if reader.is_none() {
                    reader = Footage::preview(&project).ok();
                }
                let _ = answer.send(reader.as_mut().and_then(|reader| {
                    if coarse {
                        reader.scrub(t)
                    } else {
                        reader.at_times(t)
                    }
                }));
            }
        });
        Self { ask }
    }

    /// The picture on screen at `t` seconds of the recording.
    pub fn picture(&self, t: f64) -> impl Future<Output = Option<Picture>> + use<> {
        self.picture_at([t, t])
    }

    pub(crate) fn picture_at(&self, t: [f64; 2]) -> impl Future<Output = Option<Picture>> + use<> {
        self.preview(t, false, true)
    }

    pub(crate) fn preview(
        &self,
        t: [f64; 2],
        coarse: bool,
        sharp: bool,
    ) -> impl Future<Output = Option<Picture>> + use<> {
        let (answer, picture) = oneshot::channel();
        let _ = self.ask.send((t, coarse, sharp, answer));
        async move { picture.await.ok().flatten() }
    }
}

/// A frame of the finished video to be drawn.
#[derive(Clone)]
pub struct Sketch {
    pub plan: Arc<Plan>,
    pub picture: Picture,
    pub at: f64,
    pub editing: Option<usize>,
}

impl PartialEq for Sketch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.plan, &other.plan)
            && self.picture == other.picture
            && self.at == other.at
            && self.editing == other.editing
    }
}

/// Draws frames on its own thread where the window has no graphics device to
/// draw them with.
pub struct Painter {
    ask: mpsc::Sender<(Sketch, oneshot::Sender<Option<image::Handle>>)>,
}

impl Painter {
    // Pixels of the shorter side: few, as the processor draws them.
    const SHORT: u32 = 480;

    #[must_use]
    pub fn start() -> Self {
        let (ask, asked) = mpsc::channel::<(Sketch, oneshot::Sender<Option<image::Handle>>)>();
        std::thread::spawn(move || {
            let mut screen: Option<([u32; 2], Offscreen)> = None;
            while let Ok((sketch, answer)) = asked.recv() {
                let size = sketch.plan.size(Self::SHORT);
                if screen.as_ref().is_none_or(|(old, _)| *old != size) {
                    screen = iced::futures::executor::block_on(Offscreen::new(size))
                        .ok()
                        .map(|screen| (size, screen));
                }
                let scene =
                    sketch
                        .plan
                        .frame_except(sketch.at, 0., size.map(|v| v as f32), sketch.editing);
                let pixels = screen
                    .as_mut()
                    .and_then(|(_, screen)| screen.frame(&scene, &sketch.picture).ok());
                let _ = answer
                    .send(pixels.map(|pixels| image::Handle::from_rgba(size[0], size[1], pixels)));
            }
        });
        Self { ask }
    }

    pub fn paint(&self, sketch: Sketch) -> impl Future<Output = Option<image::Handle>> + use<> {
        let (answer, painted) = oneshot::channel();
        let _ = self.ask.send((sketch, answer));
        async move { painted.await.ok().flatten() }
    }
}
