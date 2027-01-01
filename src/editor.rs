//! One open recording: its edit, what is shown of it and the way back.

use crate::activity::{self, Activity};
use crate::app::Message;
use crate::captions::Silence;
use crate::library;
use crate::media::Picture;
use crate::player::{Painter, Player, Sketch};
use crate::pointer::Track;
use crate::privacy;
use crate::project::{
    self, Caption, Clip, EDIT, Edit, Focus, HOLDS, Look, MICROPHONE, Motion, Pace, Point, Project,
    SOUND, Sign, SourceKind, Text, Zoom,
};
use crate::record;
use crate::scene::Plan;
use crate::sound::{self, Speaker, WAVE};
use crate::still::{self, Busy, Hurry};
use crate::timeline::{Change, Item, Part, SHORTEST, span};
use crate::zoom;
use iced::Task;
use iced::widget::image;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STEPS: usize = 200;

pub struct Editor {
    pub cues: Option<iced::widget::text_editor::Content>,
    pub invalid_cues: bool,
    pub cue_unreadable: bool,
    pub project: Project,
    pub plan: Arc<Plan>,
    pub picture: Option<Picture>,
    /// What stands in for the preview in a window without a graphics device.
    pub painted: Option<image::Handle>,
    painter: Option<Painter>,
    sketch: Option<Sketch>,
    painting: bool,
    /// Seconds into the finished video.
    pub at: f64,
    pub playing: Option<(Instant, f64)>,
    pub selected: Option<Item>,
    // The whole picture, while the area of a zoom is chosen in it.
    whole: Option<Arc<Plan>>,
    // What the timeline shows while a part of the video is pulled, and how
    // many seconds that part has lost before the end being pulled.
    held: Option<([f64; 2], f64)>,
    near: f64,
    first: f64,
    /// Whether the microphone and the computer's sound were recorded.
    pub heard: [bool; 2],
    pub recorded: [bool; 2],
    /// A camera was recorded.
    pub filmed: bool,
    /// The app is listening for captions, or found none.
    pub listening: Option<Result<(), Silence>>,
    /// Local OCR scan for private data in the current frame (never saved).
    pub scan_id: Arc<()>,
    pub following: Option<(usize, Sign)>,
    pub privacy_scanning: bool,
    pub privacy_progress: u8,
    pub picking: bool,
    pub privacy_found: Option<Result<privacy::Scan, &'static str>>,
    speaker: Option<Speaker>,
    busy: Option<Arc<Busy>>,
    fresh: bool,
    pub analysis: Option<u8>,
    pub examination: Arc<()>,
    // Exports that began before the recording was looked through.
    waiters: Vec<mpsc::Sender<Arc<Plan>>>,
    /// Small pictures by recording seconds, and the loudness of both sounds.
    pub strip: Vec<(f64, image::Handle)>,
    pub waves: [Vec<f32>; 2],
    track: Track,
    edges: [Option<f64>; 2],
    pub hovered: Option<bool>,
    pub focused: Option<bool>,
    pub preview_end: Option<f64>,
    pub interrupted_voice: Option<(u64, f64)>,
    pub narration: Option<sound::Narration>,
    player: Player,
    waiting: bool,
    coarse: bool,
    scrubbing: bool,
    requested: Option<([f64; 2], bool, bool)>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    dragging: Option<&'static str>,
    agents: usize,
    saver: Saver,
}

// The seconds that the most enlarged timeline shows.
const LEAST_SHOWN: f64 = 4.;
// How far a cut may move to fall between two words.
const NEARBY: f64 = 0.3;
const NEW_ZOOM: f64 = 3.;
const PLAIN: Zoom = Zoom {
    start: 0.,
    end: 0.,
    scale: 1.8,
    focus: Focus::Pointer,
    pace: Pace::Normal,
    automatic: false,
};
const LONGEST_HELD: f64 = 20.;

impl Editor {
    pub fn save_status(&self) -> (bool, Option<String>) {
        let state = self
            .saver
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.pending, state.error.clone())
    }

    pub fn activity(&self) -> Option<Arc<Activity>> {
        self.track.activity.clone()
    }

    /// # Errors
    ///
    /// Fails when the recording cannot be read.
    pub fn open(folder: &Path) -> io::Result<Self> {
        let project = Project::open(folder)?;
        // A recording without a pointer track is still a video.
        let track = Track::of(&project);
        let fresh = project.recording.source != SourceKind::Video && !folder.join(EDIT).exists();
        let undo = project.before();
        Ok(Self {
            plan: Arc::new(Plan::new(project.clone(), track.clone())),
            player: Player::open(project.clone()),
            saver: Saver::new(),
            picture: None,
            whole: None,
            held: None,
            near: 1.,
            first: 0.,
            painted: None,
            painter: None,
            sketch: None,
            painting: false,
            at: 0.,
            playing: None,
            selected: None,
            recorded: sound::recorded_inputs(folder),
            heard: [MICROPHONE, SOUND].map(|file| folder.join(file).exists()),
            filmed: project.camera().exists(),
            listening: None,
            scan_id: Arc::new(()),
            following: None,
            privacy_scanning: false,
            privacy_progress: 0,
            picking: false,
            privacy_found: None,
            speaker: None,
            busy: None,
            cues: None,
            invalid_cues: false,
            cue_unreadable: false,
            fresh,
            analysis: (project.recording.source != SourceKind::Picture).then_some(0),
            examination: Arc::new(()),
            waiters: Vec::new(),
            strip: Vec::new(),
            waves: Default::default(),
            interrupted_voice: sound::interrupted_voice(&project.folder)
                .filter(|t| Some(*t) != project.edit.narration),
            narration: None,
            hovered: None,
            focused: None,
            preview_end: None,
            edges: record::suggested_edges(&project, &track),
            track,
            waiting: false,
            coarse: false,
            scrubbing: false,
            requested: None,
            agents: undo.len(),
            undo,
            redo: Vec::new(),
            dragging: None,
            project,
        })
    }

    #[must_use]
    pub fn length(&self) -> f64 {
        self.project.edit.length()
    }

    /// Whether this project has pointer data of its own.
    #[must_use]
    pub fn has_pointer(&self) -> bool {
        self.project.recording.source != SourceKind::Video
            && (!self.track.moves.is_empty()
                || !self.track.presses.is_empty()
                || self.project.folder.join(project::POINTER).exists())
    }

    /// The settings tabs that apply to this project.
    #[must_use]
    pub fn tabs(&self) -> Vec<crate::app::Tab> {
        use crate::app::Tab;
        let mut tabs = vec![Tab::Look];
        if self.has_pointer() {
            tabs.push(Tab::Pointer);
        }
        tabs.push(Tab::Motion);
        tabs.push(Tab::Text);
        if self.project.recording.source != SourceKind::Picture {
            tabs.push(Tab::Audio);
        }
        if self.filmed {
            tabs.push(Tab::Camera);
        }
        tabs
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[must_use]
    pub fn zoom(&self) -> Option<(usize, Zoom)> {
        match self.selected {
            Some(Item::Zoom(i)) => self.project.edit.zooms.get(i).map(|zoom| (i, *zoom)),
            _ => None,
        }
    }

    /// The zoom whose area is being chosen in the whole picture.
    #[must_use]
    pub fn framed(&self) -> Option<Zoom> {
        let (_, zoom) = self.zoom()?;
        (self.whole.is_some() && matches!(zoom.focus, Focus::Point { .. })).then_some(zoom)
    }

    /// What the preview shows.
    #[must_use]
    pub fn seen(&self) -> &Arc<Plan> {
        self.whole
            .as_ref()
            .filter(|_| self.framed().is_some())
            .unwrap_or(&self.plan)
    }

    /// Shows the whole picture to choose the area of a zoom in, or what the
    /// zoom makes of it again.
    pub fn frame(&mut self, on: bool) {
        let fixed = |(_, zoom): (usize, Zoom)| matches!(zoom.focus, Focus::Point { .. });
        if !on || self.playing.is_some() || !self.zoom().is_some_and(fixed) {
            self.whole = None;
            return;
        }
        let mut project = self.project.clone();
        project.edit.zooms.clear();
        if self
            .whole
            .as_ref()
            .is_none_or(|plan| *plan.project() != project)
        {
            self.whole = Some(Arc::new(Plan::new(project, self.track.clone())));
        }
    }

    /// Lets the chosen zoom stay on one place, and that be chosen.
    pub fn stay(&mut self, focus: Focus) {
        if let Some((i, zoom)) = self.zoom()
            && zoom.focus == Focus::Pointer
        {
            self.change(None, |edit| {
                (edit.zooms[i].focus, edit.zooms[i].automatic) = (focus, false);
            });
        }
        self.playing = None;
        self.go_to_zoom();
        self.frame(true);
    }

    /// Goes to where the chosen zoom shows what it is about.
    pub fn go_to_zoom(&mut self) {
        let chosen = self.selected.filter(|item| matches!(item, Item::Zoom(_)));
        if let Some([start, end]) = chosen.and_then(|item| span(&self.project.edit, item)) {
            let there = start + 0.9_f64.min((end - start) / 2.);
            if !(there..end).contains(&self.at) {
                self.seek(there);
            }
        }
    }

    fn choose(&mut self, item: Option<Item>) {
        self.selected = item;
        self.frame(true);
    }

    #[must_use]
    pub fn text(&self) -> Option<(usize, &Text)> {
        match self.selected {
            Some(Item::Text(i)) => self.project.edit.texts.get(i).map(|text| (i, text)),
            _ => None,
        }
    }

    #[must_use]
    pub fn sign(&self) -> Option<(usize, Sign)> {
        match self.selected {
            Some(Item::Sign(i)) => self.project.edit.signs.get(i).map(|sign| (i, *sign)),
            _ => None,
        }
    }

    pub fn pending(&self) -> bool {
        self.privacy_scanning
            || matches!(&self.privacy_found,Some(Ok(scan)) if !scan.suggestions.is_empty())
    }

    pub fn jump_cover(&mut self, forward: bool) {
        let edit = &self.project.edit;
        let mut times: Vec<_> = edit
            .signs
            .iter()
            .chain(
                self.privacy_found
                    .iter()
                    .filter_map(|s| s.as_ref().ok())
                    .flat_map(|scan| &scan.suggestions)
                    .filter_map(|t| t.signs.first()),
            )
            .filter(|s| s.kind == Point::Blur)
            .map(|s| edit.video_time(s.start))
            .collect();
        times.sort_by(f64::total_cmp);
        // A moving cover can have many adjacent positions.
        times.dedup_by(|a, b| (*a - *b).abs() < 0.20);
        if !forward {
            times.reverse()
        }
        if let Some(&time) = times
            .iter()
            .find(|&&t| {
                if forward {
                    t > self.at + 0.04
                } else {
                    t < self.at - 0.04
                }
            })
            .or(times.first())
        {
            self.seek(time);
        }
    }

    /// Accepts one suggested private-data blur as a normal blur mark.
    pub fn accept_private(&mut self, index: usize) {
        let suggestion = match &mut self.privacy_found {
            Some(Ok(scan)) if index < scan.suggestions.len() => {
                let item = scan.suggestions.remove(index);
                if scan.suggestions.is_empty() {
                    self.privacy_found = None;
                }
                item
            }
            _ => return,
        };
        self.change(None, |edit| {
            edit.signs.extend(suggestion.signs);
            edit.signs.sort_by(|a, b| a.start.total_cmp(&b.start));
        });
    }

    /// Accepts all suggested private-data blurs in one undo step.
    pub fn accept_all_private(&mut self) {
        let suggestions = match self.privacy_found.take() {
            Some(Ok(scan)) if !scan.suggestions.is_empty() => scan.suggestions,
            other => {
                self.privacy_found = other;
                return;
            }
        };
        self.change(None, |edit| {
            edit.signs
                .extend(suggestions.into_iter().flat_map(|track| track.signs));
            edit.signs.sort_by(|a, b| a.start.total_cmp(&b.start));
        });
    }

    /// Dismisses one suggested private-data blur, or all of them.
    pub fn dismiss_private(&mut self, index: Option<usize>) {
        match index {
            Some(i) => {
                if let Some(Ok(scan)) = &mut self.privacy_found
                    && i < scan.suggestions.len()
                {
                    scan.suggestions.remove(i);
                    if scan.suggestions.is_empty() {
                        self.privacy_found = None;
                    }
                }
            }
            None => self.privacy_found = None,
        }
    }

    /// Adds a mark where the pointer is now.
    pub fn add_sign(&mut self, kind: Point) {
        if kind == Point::Blur && self.playing.is_some() {
            self.play(Instant::now());
        }
        let recording = &self.project.recording;
        let still = recording.source == SourceKind::Picture;
        let [x, y] = self.plan.path().at(self.source());
        let sides = [recording.width, recording.height].map(f64::from);
        let at = if kind == Point::Blur {
            // The recorded pointer can be outside the current zoom.
            self.plan.spot(self.at, [0.5; 2])
        } else if still || self.track.moves.is_empty() {
            [0.5; 2]
        } else {
            [x / sides[0], y / sides[1]].map(|v| v.clamp(0.05, 0.95))
        };
        // The same length across and down.
        let long = |part: f64| [part, part * sides[0] / sides[1].max(1.)];
        let near = |by: [f64; 2]| [at[0] + by[0], at[1] + by[1]].map(|v| v.clamp(0.02, 0.98));
        let (from, to) = if kind == Point::Arrow {
            // It comes from where there is more room.
            let [across, down] = long(0.13);
            let side = |v: f64, by: f64| if v > 0.5 { -by } else { by };
            (
                near([side(at[0], across), side(at[1], down)]),
                near([0.; 2]),
            )
        } else {
            let [across, down] = [long(0.12)[0], long(0.06)[1]];
            (near([-across, -down]), near([across, down]))
        };
        let edit = &self.project.edit;
        let repair = kind == Point::Blur && !still;
        let from_time = if repair {
            self.at
        } else {
            self.at.min((self.length() - 1.).max(0.))
        };
        let start = edit.source_time(from_time);
        // At the end marker the last displayed frame still needs a nonempty interval.
        let start = if repair {
            start.min((recording.duration - 1. / 60.).max(0.))
        } else {
            start
        };
        let sign = Sign {
            solid: kind == Point::Blur,
            anchor: None,
            start,
            end: if repair {
                (start + 0.4).min(recording.duration)
            } else {
                edit.source_time(from_time + 2.5)
                    .max(start + SHORTEST)
                    .min(recording.duration)
            },
            kind,
            from,
            to,
        };
        let i = edit.signs.partition_point(|other| other.start <= start);
        self.change(None, |edit| edit.signs.insert(i, sign));
        self.selected = Some(Item::Sign(i));
        self.seek(
            from_time
                + if still || kind == Point::Blur {
                    0.
                } else {
                    0.5
                },
        );
    }

    /// Adds a text where the video is now, or a title before its beginning or
    /// after its end.
    pub fn add_text(&mut self, title: Option<Side>, words: String, badge: bool) {
        if title == Some(Side::End) {
            self.change(None, |edit| edit.close_with(Text::title(words)));
            self.selected = Some(Item::Text(self.project.edit.texts.len() - 1));
            self.seek(self.length() - 0.8);
            return;
        }
        if title == Some(Side::Start) {
            self.change(None, |edit| edit.open_with(Text::title(words)));
            self.selected = Some(Item::Text(0));
            self.seek(0.7);
            return;
        }
        // As long as it takes to read, also in a hurried part.
        let read = if badge { 1.8 } else { 2.8 };
        let mut edit = self.project.edit.clone();
        let before_title = |edit: &Edit| {
            let title = edit.title(true).map(|i| edit.texts[i].start);
            title.map_or(edit.length(), |start| edit.video_time(start))
        };
        if self.at + read > before_title(&edit) {
            edit.linger();
        }
        let last = before_title(&edit);
        let from = self.at.min((last - 1.).max(0.));
        let start = edit.source_time(from);
        let end = edit
            .source_time((from + read).min(last))
            .max(start + SHORTEST);
        // Keep the requested time and find the nearest free row on the canvas.
        let y = [0.84_f32, 0.68, 0.52, 0.36, 0.20]
            .into_iter()
            .find(|&y| {
                edit.texts
                    .iter()
                    .filter(|t| t.end > start && t.start < end)
                    .all(|t| (t.place[1] - y).abs() > 0.08 + t.size / 1000.)
            })
            .unwrap_or(0.12);
        let text = Text {
            start,
            end,
            text: words,
            place: [0.5, y],
            size: if badge { 40. } else { 56. },
            look: Look::Box,
            motion: Motion::Rise,
            picture: None,
        };
        let i = edit.texts.partition_point(|other| other.start <= start);
        edit.texts.insert(i, text);
        self.change(None, |now| *now = edit);
        self.selected = Some(Item::Text(i));
        // Shows it as it is once it has come.
        self.seek(from + 0.6);
    }

    /// The held picture under an opening title.
    #[must_use]
    pub fn hold(&self, i: usize) -> Option<usize> {
        self.project.edit.hold(i)
    }

    /// Takes the captions that were written, unless there are some by now.
    pub fn caption(&mut self, heard: Result<Vec<Caption>, Silence>) -> bool {
        match heard {
            Ok(captions) => {
                self.listening = None;
                if !self.project.edit.captions.is_empty() {
                    return false;
                }
                self.change(None, |edit| {
                    edit.captions = captions;
                    edit.style.captions.visible = true;
                });
            }
            Err(silence) => self.listening = Some(Err(silence)),
        }
        true
    }

    /// Changes the edit. Changes under the same `drag` count as one step back.
    pub fn change(&mut self, drag: Option<&'static str>, change: impl FnOnce(&mut Edit)) {
        let before = self.project.edit.clone();
        change(&mut self.project.edit);
        if self.project.edit == before {
            return;
        }
        // Automatic zooms fit one shape and one set of cuts.
        // Timing changes already map the same recording-time camera blocks.
        let fits = |edit: &Edit| (edit.style.shape, edit.style.fill);
        if fits(&before) != fits(&self.project.edit)
            && before.zooms.iter().any(|zoom| zoom.automatic)
        {
            self.renew_zooms();
        }
        if drag.is_none() || self.dragging != drag {
            self.undo.push(before);
            if self.undo.len() > STEPS {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.dragging = drag;
        // Once the person goes on, only the person takes the steps back.
        self.agents = 0;
        self.show();
        if matches!(drag, None | Some("words" | "name" | "caption")) {
            self.store();
        }
    }

    /// Takes a whole edit from an agent as one step.
    pub fn change_by_agent(&mut self, edit: Edit) {
        self.settle();
        let steps = self.agents;
        let before = self.project.edit.clone();
        if edit == before {
            return;
        }
        self.undo.push(before);
        self.redo.clear();
        self.project.edit = edit;
        self.selected = None;
        self.agents = steps + 1;
        self.show();
        self.store();
    }

    /// Takes the last step back if an agent made it.
    pub fn undo_agent(&mut self) -> bool {
        let steps = self.agents;
        if steps == 0 || self.dragging.is_some() {
            return false;
        }
        self.back(false, steps - 1);
        true
    }

    fn store(&self) {
        let steps = &self.undo[self.undo.len().saturating_sub(self.agents)..];
        self.saver.save(&self.project, steps);
    }

    /// Tells whether the edit as it is now was written.
    pub fn written(&self) -> Written {
        let status = self.saver.status.clone();
        let revision = status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .revision;
        Written(status, revision)
    }

    /// Ends a drag.
    pub fn settle(&mut self) {
        if self.dragging.take().is_some() {
            self.store();
        }
        self.scrubbing = false;
        self.coarse = false;
        self.held = None;
    }

    pub fn step_back(&mut self, forward: bool) {
        self.back(forward, 0);
    }

    fn back(&mut self, forward: bool, agents: usize) {
        self.settle();
        let (from, to) = if forward {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(edit) = from.pop() {
            self.agents = agents;
            let before = std::mem::replace(&mut self.project.edit, edit);
            self.selected = after_step(&before, &self.project.edit, self.selected);
            to.push(before);
            self.show();
            self.store();
        }
    }

    fn show(&mut self) {
        if self.project.edit.private() {
            self.painted = None;
        }
        self.at = self.at.min(self.length());
        self.hush();
        self.plan = Arc::new(Plan::new(self.project.clone(), self.track.clone()));
        self.frame(self.whole.is_some());
    }

    /// Looks through the whole recording away from the interface.
    pub fn examine(&self) -> Task<Message> {
        let (project, fresh, edges) = (self.project.clone(), self.fresh, self.edges);
        if project.recording.source == SourceKind::Picture {
            return Task::none();
        }
        let id = self.examination.clone();
        let (send, receive) = iced::futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            let examined = Examined::new(
                &project,
                fresh,
                edges,
                |percent| {
                    let _ = send.unbounded_send(Message::Analysing(id.clone(), percent));
                },
                |strip| {
                    let _ = send.unbounded_send(Message::Strip(id.clone(), strip));
                },
            );
            let _ = send.unbounded_send(Message::Examined(id, Arc::new(examined)));
        });
        Task::stream(receive)
    }

    /// Whether an export waits until the recording was looked through.
    #[must_use]
    pub fn awaited(&self) -> bool {
        !self.waiters.is_empty()
    }

    /// What to export, once the first edit is made. None when cancelled.
    pub fn finished(
        &mut self,
        cancel: Arc<AtomicBool>,
    ) -> impl FnOnce() -> Option<Arc<Plan>> + Send + use<> {
        let (send, receive) = mpsc::channel();
        if self.analysis.is_some() {
            self.waiters.push(send);
        } else {
            let _ = send.send(self.plan.clone());
        }
        move || {
            while !cancel.load(Ordering::Relaxed) {
                match receive.recv_timeout(Duration::from_millis(100)) {
                    Ok(plan) => return Some(plan),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None
        }
    }

    pub fn learn(&mut self, examined: &Examined) {
        if examined.folder != self.project.folder {
            return;
        }
        self.take_in(examined);
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(self.plan.clone());
        }
    }

    fn take_in(&mut self, examined: &Examined) {
        self.analysis = None;
        self.strip.clone_from(&examined.strip);
        self.edges = examined.edges;
        self.waves.clone_from(&examined.waves);
        self.track.learn(examined.activity.clone());
        if let Some(first) = &examined.first
            && self.fresh
        {
            // Style and name edits commute with analysis. Keep the same
            // automatic timeline when stepping back through those choices.
            let recording = &self.project.recording;
            let apply = |edit: &mut Edit| {
                let Some(mut made) = with_analysis(edit, recording, first) else {
                    return false;
                };
                if made.style != first.style {
                    zoom::renew(
                        &mut made,
                        recording,
                        &self.track,
                        self.plan.path(),
                        &examined.activity,
                    );
                }
                *edit = made;
                true
            };
            let source = self.project.edit.source_time(self.at);
            if !apply(&mut self.project.edit) {
                self.fresh = false;
                self.show();
                return;
            }
            for snapshot in self.undo.iter_mut().chain(&mut self.redo) {
                apply(snapshot);
            }
            self.at = self.project.edit.video_time(source);
            self.selected = None;
            self.keep_seen(0.);
            self.store();
        }
        self.fresh = false;
        self.show();
    }

    fn renew_zooms(&mut self) {
        let mut edit = self.project.edit.clone();
        self.renew(&mut edit);
        self.project.edit = edit;
    }

    fn renew(&self, edit: &mut Edit) {
        if let Some(activity) = &self.track.activity {
            let recording = &self.project.recording;
            zoom::renew(edit, recording, &self.track, self.plan.path(), activity);
        }
    }

    fn hush(&mut self) {
        self.speaker = None;
        if let Some((start, from)) = &mut self.playing {
            (*start, *from) = (Instant::now(), self.at);
        }
    }

    fn speak(&mut self) {
        let heard = self.heard.contains(&true) || sound::added(&self.project.edit);
        if self.speaker.is_none() && heard {
            self.speaker = Some(Speaker::play(
                &self.project.folder,
                &self.project.edit,
                self.plan.clicks(),
                self.at,
            ));
        }
    }

    pub fn play(&mut self, now: Instant) {
        self.preview_end = None;
        self.coarse = false;
        self.speaker = None;
        if self.project.recording.source == SourceKind::Picture {
            return;
        }
        self.playing = if self.playing.is_some() {
            None
        } else {
            if self.at >= self.length() - 0.05 {
                self.at = 0.;
            }
            Some((now, self.at))
        };
        if self.playing.is_some() {
            self.frame(false);
            self.speak();
        }
    }

    pub fn seek(&mut self, t: f64) {
        self.preview_end = None;
        self.at = t.clamp(0., self.length());
        self.hush();
        self.keep_seen(0.);
    }

    /// The first moment that the timeline shows, and how many seconds.
    #[must_use]
    pub fn window(&self) -> [f64; 2] {
        if let Some(([from, shown], lost)) = self.held {
            return [from - lost, shown];
        }
        let length = self.length().max(0.001);
        let shown = (length / self.near).max(LEAST_SHOWN.min(length));
        [self.first.clamp(0., length - shown), shown]
    }

    /// Whether the timeline can be enlarged and made smaller.
    #[must_use]
    pub fn magnifies(&self) -> [bool; 2] {
        let [_, shown] = self.window();
        [shown > LEAST_SHOWN + 0.01, shown < self.length() - 0.01]
    }

    // Goes along the timeline with the video. `on` is the part of the strip
    // that comes into view at once.
    fn keep_seen(&mut self, on: f64) {
        let [from, shown] = self.window();
        if self.at < from {
            self.first = self.at - on * shown;
        } else if self.at > from + shown {
            self.first = self.at - (1. - on) * shown;
        }
    }

    fn magnify(&mut self, by: f64, around: f64) {
        let [from, shown] = self.window();
        let part = (around - from) / shown;
        self.near = (self.length() / shown * by).clamp(1., (self.length() / LEAST_SHOWN).max(1.));
        self.first = around - part * self.window()[1];
    }

    pub fn tick(&mut self, now: Instant) {
        if let Some((start, from)) = self.playing {
            self.at = from + now.saturating_duration_since(start).as_secs_f64();
            if let Some(end) = self.preview_end
                && self.at >= end
            {
                self.play(now);
                self.seek((end - 0.001).max(0.));
                return;
            }
            if self.at >= self.length() {
                self.at = self.length();
                self.playing = None;
                self.speaker = None;
            } else if now.saturating_duration_since(start).as_secs_f64() > 0.15 {
                self.speak();
            }
            self.keep_seen(0.95);
        }
    }

    fn sharp(&self) -> bool {
        let r = &self.project.recording;
        r.width.max(r.height) > 1920
            && self.playing.is_none()
            && !self.scrubbing
            && matches!(self.dragging, None | Some("caption" | "words" | "name"))
    }

    /// Asks for the picture shown now, one request at a time.
    pub fn fetch(&mut self) -> Option<impl Future<Output = Option<Picture>> + use<>> {
        if self.waiting {
            return None;
        }
        let times = self.plan.picture_times(self.at);
        let request = (times, self.coarse, self.sharp());
        if self.requested == Some(request) && self.picture.is_some() {
            return None;
        }
        self.waiting = true;
        self.requested = Some(request);
        Some(self.player.preview(times, self.coarse, request.2))
    }

    #[must_use]
    pub fn paints(&self) -> bool {
        self.painter.is_some()
    }

    pub fn start_painting(&mut self) {
        self.painter = Some(Painter::start());
        self.painted = (!self.project.edit.private())
            .then(|| image::Handle::from_path(library::poster_of(&self.project)));
    }

    pub fn editing(&self) -> Option<usize> {
        self.text()
            .filter(|(_, text)| self.playing.is_none() && text.picture.is_none())
            .map(|(i, _)| i)
    }

    /// Draws the frame shown now where the window cannot, one at a time.
    pub fn paint(&mut self) -> Option<impl Future<Output = Option<image::Handle>> + use<>> {
        let sketch = Sketch {
            plan: self.seen().clone(),
            editing: self.editing(),
            picture: self.picture.clone()?,
            at: self.at,
        };
        let painter = self.painter.as_ref()?;
        if self.painting || self.sketch.as_ref() == Some(&sketch) {
            return None;
        }
        self.painting = true;
        self.sketch = Some(sketch.clone());
        Some(painter.paint(sketch))
    }

    pub fn show_painted(&mut self, painted: Option<image::Handle>) {
        self.painting = false;
        if self
            .sketch
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(&s.plan, self.seen()))
        {
            self.painted = painted.or(self.painted.take());
        }
    }

    fn source(&self) -> f64 {
        self.project.edit.source_time(self.at)
    }

    /// Takes a picture in; the answer tells whether another one is needed.
    pub fn receive(&mut self, picture: Option<Picture>) -> bool {
        self.waiting = false;
        let Some(picture) = picture else {
            self.requested = None;
            return false;
        };
        self.picture = Some(picture);
        self.playing.is_none()
            && self.requested != Some((self.plan.picture_times(self.at), self.coarse, self.sharp()))
    }

    pub fn timeline(&mut self, change: Change) {
        // A wide sweep can cross several seconds between pointer updates.
        // Fine movements, a release and edits with covers need the exact picture.
        self.scrubbing = matches!(change, Change::Scrub(_));
        self.coarse = matches!(change, Change::Scrub(t) if (t - self.at).abs() > 1.)
            && self.playing.is_none()
            && !self.project.edit.private()
            && !self.filmed;
        match change {
            Change::Scrub(t) | Change::Seek(t) => self.seek(t),
            Change::Select(item) => {
                self.settle();
                self.choose(item);
            }
            Change::Add(t) => self.add_zoom(t),
            Change::Done => {
                if self.dragging == Some("reach") {
                    self.go_to_zoom();
                }
                self.settle();
            }
            Change::Magnify(by, around) => self.magnify(by, around),
            Change::Slide(by) => {
                self.first = self.window()[0] + by;
                self.first = self.window()[0];
            }
            Change::Pull(Item::Clip(i), part, [start, end]) => {
                let duration = self.project.recording.duration;
                let window = self
                    .held
                    .map_or_else(|| self.window(), |(window, _)| window);
                // What is pulled is measured from where the drag began.
                let dragged = (self.dragging == Some("clip")).then(|| self.undo.last());
                let from = dragged
                    .flatten()
                    .unwrap_or(&self.project.edit)
                    .clips
                    .clone();
                let first = part == Part::Start;
                let whole = from.iter().map(Clip::length).sum::<f64>();
                self.change(Some("clip"), |edit| {
                    edit.clips = pulled(from, i, first, end - start, duration);
                });
                // The end that is held stays under the pointer.
                self.held = Some((window, if first { whole - self.length() } else { 0. }));
                if let Some(Item::Clip(chosen)) = &mut self.selected {
                    *chosen = (*chosen).min(self.project.edit.clips.len() - 1);
                }
            }
            Change::Pull(item, part, ends) => {
                let duration = self.project.recording.duration;
                let Some([start, end]) = reach(&self.project.edit, item, part, ends, duration)
                else {
                    return;
                };
                self.change(Some("reach"), |edit| match item {
                    Item::Zoom(i) => {
                        let zoom = &mut edit.zooms[i];
                        (zoom.start, zoom.end, zoom.automatic) = (start, end, false);
                    }
                    Item::Text(i) => (edit.texts[i].start, edit.texts[i].end) = (start, end),
                    Item::Sign(i) => (edit.signs[i].start, edit.signs[i].end) = (start, end),
                    Item::Clip(_) => {}
                });
            }
        }
    }

    /// The next or the previous thing in the timeline and where it begins in
    /// the finished video.
    #[must_use]
    pub fn neighbour(&self, forward: bool) -> Option<(Item, f64)> {
        let edit = &self.project.edit;
        let clips = (0..edit.clips.len())
            .filter(|_| edit.clips.len() > 1)
            .map(Item::Clip);
        let mut all: Vec<_> = clips
            .chain((0..edit.zooms.len()).map(Item::Zoom))
            .chain((0..edit.texts.len()).map(Item::Text))
            .chain((0..edit.signs.len()).map(Item::Sign))
            .filter_map(|item| Some((item, span(edit, item)?[0])))
            .collect();
        all.sort_by(|a, b| a.1.total_cmp(&b.1));
        let chosen = |(item, _): &(Item, f64)| Some(*item) == self.selected;
        match (all.iter().position(chosen), forward) {
            (Some(n), true) => all.get(n + 1).copied(),
            (Some(n), false) => all.get(n.checked_sub(1)?).copied(),
            (None, true) => all.into_iter().find(|(_, at)| *at >= self.at - 1e-6),
            (None, false) => all.into_iter().rfind(|(_, at)| *at <= self.at + 1e-6),
        }
    }

    /// Moves the chosen thing, or only its end, by seconds of the finished video.
    #[must_use]
    pub fn nudge(&self, by: f64, only_end: bool) -> Option<Change> {
        let item = self.selected?;
        let [start, end] = span(&self.project.edit, item)?;
        Some(match item {
            // A part can't be moved, only made longer or shorter.
            Item::Clip(_) => Change::Pull(item, Part::End, [start, end + by]),
            _ if only_end => Change::Pull(item, Part::End, [start, end + by]),
            _ => Change::Pull(item, Part::Middle, [start + by, end + by]),
        })
    }

    pub fn split(&mut self) {
        let t = self.source();
        let part = self
            .project
            .edit
            .clips
            .iter()
            .position(|clip| t > clip.start + SHORTEST && t < clip.end - SHORTEST);
        if let Some(i) = part {
            self.change(None, |edit| {
                let mut rest = edit.clips[i];
                edit.clips[i].end = t;
                rest.start = t;
                edit.clips.insert(i + 1, rest);
            });
            self.selected = Some(Item::Clip(i + 1));
        }
    }

    pub fn remove(&mut self) {
        match self.selected {
            Some(Item::Zoom(i)) if i < self.project.edit.zooms.len() => {
                self.change(None, |edit| {
                    edit.zooms.remove(i);
                });
            }
            Some(Item::Text(i)) if i < self.project.edit.texts.len() => {
                self.change(None, |edit| edit.remove_text(i));
            }
            Some(Item::Sign(i)) if i < self.project.edit.signs.len() => {
                self.change(None, |edit| {
                    edit.signs.remove(i);
                });
            }
            Some(Item::Clip(i)) if self.project.edit.clips.len() > 1 => {
                self.change(None, |edit| {
                    edit.clips.remove(i);
                });
            }
            _ => return,
        }
        self.selected = None;
    }

    /// Takes what somebody says out of the video, picture and all.
    pub fn cut_line(&mut self, i: usize) {
        let Some(line) = self.project.edit.captions.get(i) else {
            return;
        };
        let [from, to] = [line.start, line.end].map(|t| self.quiet(t, NEARBY));
        let mut edit = self.project.edit.clone();
        if to > from && edit.cut(from, to) {
            edit.captions.remove(i);
            let at = edit.video_time(from);
            self.change(None, |now| *now = edit);
            self.selected = None;
            self.seek(at);
        }
    }

    pub fn pauses(&self) -> Vec<[f64; 2]> {
        crate::captions::pauses(&self.project.edit, &self.waves[usize::from(!self.heard[0])])
    }

    pub fn cut_pauses(&mut self) {
        let pauses = self.pauses();
        if let Some(&[first, _]) = pauses.first() {
            self.change(None, |edit| {
                for [from, to] in pauses.into_iter().rev() {
                    edit.cut(from, to);
                }
            });
            self.selected = None;
            self.seek(self.project.edit.video_time(first));
        }
    }

    pub fn cut_fillers(&mut self) {
        let mut edit = self.project.edit.clone();
        if let Some(at) = crate::captions::cut_fillers(&mut edit, |t, r| self.quiet(t, r)) {
            self.change(None, |now| *now = edit);
            self.selected = None;
            self.seek(at);
        }
    }

    pub fn cut_word(&mut self, line: usize, word: usize) {
        let mut edit = self.project.edit.clone();
        if let Some(at) = crate::captions::cut_word(&mut edit, line, word, |t, r| self.quiet(t, r))
        {
            self.change(None, |now| *now = edit);
            self.selected = None;
            self.seek(at);
        }
    }

    // The quietest moment of the microphone around `t`, so that no word is cut
    // in the middle: when words are said is only estimated.
    fn quiet(&self, t: f64, radius: f64) -> f64 {
        let wave = &self.waves[0];
        let [from, to] = [t - radius, t + radius].map(|t| (t.max(0.) * WAVE as f64) as usize);
        let loud = |n: &usize| wave[*n] + 0.02 * (*n as f64 / WAVE as f64 - t).abs() as f32;
        (from..to.min(wave.len()))
            .min_by(|a, b| loud(a).total_cmp(&loud(b)))
            .map_or(t, |n| (n as f64 + 0.5) / WAVE as f64)
    }

    /// Whether the playhead is in a zoom, where no other one fits.
    #[must_use]
    pub fn zoomed(&self) -> bool {
        let edit = &self.project.edit;
        let spans = (0..edit.zooms.len()).filter_map(|i| span(edit, Item::Zoom(i)));
        spans
            .into_iter()
            .any(|[start, end]| (start..end).contains(&self.at))
    }

    /// Adds a zoom at `t` seconds of the finished video, or chooses the one
    /// that is there.
    pub fn add_zoom(&mut self, t: f64) {
        if self.playing.is_some() {
            self.play(Instant::now());
        }
        let edit = &self.project.edit;
        let zooms = &edit.zooms;
        let at = |i: usize| span(edit, Item::Zoom(i)).unwrap_or_default();
        if let Some(i) = (0..zooms.len()).find(|&i| (at(i)[0]..at(i)[1]).contains(&t)) {
            return self.choose(Some(Item::Zoom(i)));
        }
        let i = (0..zooms.len()).filter(|&i| at(i)[1] <= t).count();
        let low = i.checked_sub(1).map_or(0., |before| at(before)[1]);
        let high = if i < zooms.len() {
            at(i)[0]
        } else {
            edit.length()
        };
        if high - low < SHORTEST {
            if !zooms.is_empty() {
                self.choose(Some(Item::Zoom(i.min(zooms.len() - 1))));
            }
            return;
        }
        let from = t.min(high - NEW_ZOOM).max(low);
        let to = (from + NEW_ZOOM).min(high);
        // Start a window frame at the largest centred size that keeps both
        // edges visible. The user can then pull a corner to crop deliberately.
        let recording = &self.project.recording;
        let scale = if recording.source == SourceKind::Window {
            let stage = zoom::Stage::of(edit, recording);
            let outer = stage.outer();
            (stage.canvas[0] / outer[2])
                .min(stage.canvas[1] / outer[3])
                .clamp(1., 1.2)
        } else {
            1.2
        };
        let zoom = Zoom {
            start: edit.source_time(from),
            end: edit.source_time(to),
            focus: Focus::Point { x: 0.5, y: 0.5 },
            scale,
            automatic: false,
            ..PLAIN
        };
        self.change(None, |edit| edit.zooms.insert(i, zoom));
        self.choose(Some(Item::Zoom(i)));
        self.go_to_zoom();
        self.frame(true);
    }

    /// Gives every zoom the size and speed of the chosen one.
    pub fn zoom_all_alike(&mut self) {
        if let Some((_, like)) = self.zoom() {
            self.change(None, |edit| {
                for zoom in &mut edit.zooms {
                    (zoom.scale, zoom.pace, zoom.automatic) = (like.scale, like.pace, false);
                }
            });
        }
    }

    /// Makes the chosen zoom what the app suggests there.
    pub fn reset_zoom(&mut self) {
        let Some((i, old)) = self.zoom() else {
            return;
        };
        let mut edit = self.project.edit.clone();
        let low = i.checked_sub(1).map_or(0., |before| edit.zooms[before].end);
        let high = edit
            .zooms
            .get(i + 1)
            .map_or(self.project.recording.duration, |next| next.start);
        edit.zooms.clear();
        self.renew(&mut edit);
        let both = |zoom: &Zoom| zoom.end.min(old.end) - zoom.start.max(old.start);
        let best = edit
            .zooms
            .into_iter()
            .filter(|zoom| both(zoom) > 0.)
            .max_by(|a, b| both(a).total_cmp(&both(b)));
        let new = match best {
            Some(zoom) => Zoom {
                start: zoom.start.max(low),
                end: zoom.end.min(high),
                ..zoom
            },
            None => Zoom {
                start: old.start,
                end: old.end,
                ..PLAIN
            },
        };
        self.change(None, |edit| edit.zooms[i] = new);
        self.choose(Some(Item::Zoom(i)));
    }

    /// Marks a click here, or takes the mark away again.
    pub fn mark(&mut self) {
        if !self.has_pointer() {
            return;
        }
        let t = self.source();
        self.change(None, |edit| {
            let near = edit.marks.iter().position(|mark| (mark - t).abs() < 0.12);
            match near {
                Some(i) => {
                    edit.marks.remove(i);
                }
                None => edit.marks.push(t),
            }
        });
    }

    /// Looks for the parts in which something happens.
    pub fn find_busy(&mut self, hurry: Hurry) -> Task<Message> {
        if let Some(busy) = &self.busy {
            return Task::done(Message::Busy(hurry, busy.clone()));
        }
        let (plan, track) = (self.plan.clone(), self.track.clone());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    still::busy(plan.project(), &track, plan.path(), plan.clicks())
                })
                .await
                .unwrap_or_default()
            },
            move |busy| Message::Busy(hurry, Arc::new(busy)),
        )
    }

    pub fn offered(&self, first: bool) -> bool {
        self.edges[usize::from(!first)].is_some()
    }
    pub fn suggestion(&self, first: bool) -> Option<f64> {
        if self.analysis.is_some()
            || self.project.edit.narration.is_some()
            || self.project.edit.music.is_some()
            || self.filmed
        {
            return None;
        }
        let edit = &self.project.edit;
        let edge = self.edges[usize::from(!first)]?;
        let start = edit.clips.first()?.start;
        let end = edit.clips.last()?.end;
        (edge > start
            && edge < end
            && if first {
                start == 0. && end - edge > 0.5
            } else {
                end == self.project.recording.duration && edge - start > 0.5
            })
        .then_some(edge)
    }

    pub fn trim_edge(&mut self, first: bool) {
        let Some(edge) = self.suggestion(first) else {
            return;
        };
        let duration = self.project.recording.duration;
        self.choose(None);
        self.change(None, |edit| {
            if first {
                edit.cut(0., edge);
            } else {
                edit.cut(edge, duration);
            }
        });
        self.seek(if first {
            0.
        } else {
            (self.length() - 0.5).max(0.)
        });
    }

    pub fn hurry(&mut self, hurry: Hurry, busy: &Arc<Busy>) {
        self.busy = Some(busy.clone());
        let duration = self.project.recording.duration;
        self.selected = None;
        self.change(None, |edit| still::arrange(edit, hurry, busy, duration));
    }

    pub fn zoom_by_itself(&mut self) {
        let before = self.project.edit.clone();
        self.renew_zooms();
        let made = std::mem::replace(&mut self.project.edit, before);
        self.change(None, |edit| *edit = made);
        self.selected = None;
    }
}

/// Where a title stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Start,
    End,
}

// The parts after one end of part `i` was pulled until `wanted` seconds of it
// show. The two ends of the video take whole parts along.
fn pulled(mut clips: Vec<Clip>, i: usize, first: bool, wanted: f64, duration: f64) -> Vec<Clip> {
    let low = i.checked_sub(1).map_or(0., |before| clips[before].end);
    let high = clips.get(i + 1).map_or(duration, |next| next.start);
    let last = i + 1 == clips.len();
    if i == 0 && first && wanted < SHORTEST && clips.len() > 1 {
        let left = clips[1].length() + wanted;
        clips.remove(0);
        return pulled(clips, 0, first, left, duration);
    }
    let Some(clip) = clips.get_mut(i) else {
        return clips;
    };
    let shown = clip.length();
    if last && !first && wanted < SHORTEST {
        let mut less = shown - wanted;
        while clips.len() > 1 && less > 0. {
            let shown = clips[clips.len() - 1].length();
            if shown - less >= SHORTEST.min(shown / 2.) {
                break;
            }
            less -= shown;
            clips.pop();
        }
        if less > 0.
            && let Some(clip) = clips.last_mut()
        {
            let shown = clip.length();
            clip.show((shown - less).max(SHORTEST.min(shown)));
        }
        return clips;
    }
    let wanted = wanted.max(SHORTEST.min(shown));
    if clip.speed <= HOLDS {
        clip.show(wanted.min(LONGEST_HELD));
        return clips;
    }
    // The speed can change within a part, so its length is searched for.
    let with = |t: f64| {
        let mut clip = *clip;
        *(if first {
            &mut clip.start
        } else {
            &mut clip.end
        }) = t;
        clip
    };
    let (mut short, mut long) = if first {
        (clip.end, low)
    } else {
        (clip.start, high)
    };
    for _ in 0..50 {
        let middle = f64::midpoint(short, long);
        if with(middle).length() < wanted {
            short = middle;
        } else {
            long = middle;
        }
    }
    *clip = with(long);
    clips
}

// Where something begins and ends in the recording once it, or one end of it,
// was pulled to these seconds of the finished video.
fn reach(
    edit: &Edit,
    item: Item,
    part: Part,
    [start, end]: [f64; 2],
    duration: f64,
) -> Option<[f64; 2]> {
    let (old, [low, high]) = match item {
        Item::Zoom(i) => {
            let zoom = edit.zooms.get(i)?;
            let low = i.checked_sub(1).map_or(0., |before| edit.zooms[before].end);
            let high = edit.zooms.get(i + 1).map_or(duration, |next| next.start);
            ([zoom.start, zoom.end], [low, high])
        }
        // A held title has no more recording to reach into.
        Item::Text(i) if edit.hold(i).is_some() => return None,
        Item::Text(i) => {
            let text = edit.texts.get(i)?;
            ([text.start, text.end], [0., duration])
        }
        Item::Sign(i) => {
            let sign = edit.signs.get(i)?;
            ([sign.start, sign.end], [0., duration])
        }
        Item::Clip(_) => return None,
    };
    let [first, last] = [low, high].map(|t| edit.video_time(t));
    let [start, end] = match part {
        Part::Start => {
            let start = start.clamp(first, (end - SHORTEST).max(first));
            [edit.source_time(start), old[1]]
        }
        Part::Middle => {
            let length = end - start;
            let start = start.clamp(first, (last - length).max(first));
            [start, start + length].map(|t| edit.source_time(t))
        }
        Part::End => {
            let end = end.clamp((start + SHORTEST).min(last), last);
            [old[0], edit.source_time(end)]
        }
    };
    Some([start.max(low), end.min(high)])
}

// What is chosen after a step back: what has come back, or still the same.
fn after_step(before: &Edit, after: &Edit, chosen: Option<Item>) -> Option<Item> {
    fn back<T: PartialEq>(before: &[T], after: &[T]) -> Option<usize> {
        (after.len() == before.len() + 1).then(|| {
            let same = before.iter().zip(after).take_while(|(a, b)| a == b);
            same.count()
        })
    }
    let back = back(&before.zooms, &after.zooms)
        .map(Item::Zoom)
        .or_else(|| back(&before.texts, &after.texts).map(Item::Text))
        .or_else(|| back(&before.signs, &after.signs).map(Item::Sign))
        .or_else(|| back(&before.clips, &after.clips).map(Item::Clip));
    let count = |edit: &Edit| {
        [
            edit.zooms.len(),
            edit.texts.len(),
            edit.signs.len(),
            edit.clips.len(),
        ]
    };
    back.or(chosen.filter(|_| count(before) == count(after)))
}

/// What a look through a recording brings.
#[derive(Debug)]
pub struct Examined {
    folder: PathBuf,
    edges: [Option<f64>; 2],
    activity: Arc<Activity>,
    strip: Vec<(f64, image::Handle)>,
    waves: [Vec<f32>; 2],
    first: Option<Edit>,
    pub kept_full: bool,
}

impl Examined {
    fn new(
        project: &Project,
        fresh: bool,
        edges: [Option<f64>; 2],
        progress: impl FnMut(u8),
        preview: impl FnOnce(Vec<(f64, image::Handle)>),
    ) -> Self {
        let handles = |thumbs: Vec<activity::Thumb>| {
            thumbs
                .into_iter()
                .map(|thumb| {
                    let [width, height] = thumb.size;
                    (thumb.t, image::Handle::from_rgba(width, height, thumb.rgba))
                })
                .collect()
        };
        let (activity, thumbs) =
            activity::look_with_progress(project, progress, |thumbs| preview(handles(thumbs)));
        let (first, kept_full) = if fresh {
            let (edit, full) = record::first_edit_checked(project, &activity);
            (Some(edit), full)
        } else {
            (None, false)
        };
        let waves = [MICROPHONE, SOUND].map(|file| sound::wave(&project.folder.join(file)));
        let duration = project.recording.duration;
        let inputs = std::fs::read(project.folder.join("inputs.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<[bool; 2]>(&bytes).ok());
        // Check the actual decoded frames, including changes shorter than an
        // activity sample. The pointer has its own track.
        let quiet = |a: f64, b: f64| -> Option<f64> {
            let opening = a == 0.;
            let mut limit = b;
            let inputs = inputs?;
            for (i, file) in [MICROPHONE, SOUND].iter().enumerate() {
                if inputs[i] || project.folder.join(file).exists() {
                    let buckets = |t: f64| t * sound::WAVE as f64;
                    let samples = waves[i].get(buckets(a) as usize..buckets(b).ceil() as usize)?;
                    if samples.is_empty() {
                        return None;
                    }
                    if let Some(i) = samples.iter().position(|&v| v != 0.) {
                        if opening {
                            limit = limit.min(i as f64 / sound::WAVE as f64 - 0.35);
                            continue;
                        }
                        return None;
                    }
                }
            }
            let mut reader =
                crate::media::Reader::open(&project.folder.join(crate::project::SCREEN)).ok()?;
            let b = limit;
            if opening && b < 1.5 {
                return None;
            }
            // The picker can still be fading out in the first second.
            // Audio above is checked from sample zero without this grace.
            let picture_start = if opening { 1. } else { a };
            let first = reader.at(picture_start)?;
            if first.time > picture_start + 0.001 {
                return None;
            }
            let mut last = first.time;
            while let Some(next) = reader.advance() {
                if next.time > b {
                    return Some(if opening { b } else { a });
                }
                if next.changed(&first).is_some() {
                    // A change later in the wait bounds a shorter offer.
                    // Leave the entire transition and a lead-in intact.
                    return (opening && next.time >= 1.85).then_some(next.time - 0.35);
                }
                last = next.time;
            }
            (!reader.failed() && last >= b - 0.05).then_some(if opening { b } else { a })
        };
        // A terminal may start changing before the pointer moves. Require
        // evidence of an actual transition before offering a pointerless cut.
        let opening = if let Some(t) = edges[0] {
            quiet(0., t)
        } else if matches!(
            project.recording.source,
            SourceKind::Screen | SourceKind::Window
        ) {
            let until = duration.min(10.);
            quiet(0., until).filter(|&t| t < until)
        } else {
            None
        };
        let edges = [opening, edges[1].and_then(|t| quiet(t, duration))];
        Self {
            edges,
            folder: project.folder.clone(),
            first,
            kept_full,
            waves,
            strip: handles(thumbs),
            activity: Arc::new(activity),
        }
    }
}

#[derive(Default)]
struct SaveStatus {
    revision: u64,
    saved: u64,
    pending: bool,
    error: Option<String>,
}

/// A change on its way to the file.
pub struct Written(Arc<std::sync::Mutex<SaveStatus>>, u64);

impl Written {
    /// Whether it is in the file, or why it is not there yet.
    pub fn outcome(&self) -> Option<Result<(), String>> {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.saved >= self.1 {
            return Some(Ok(()));
        }
        state.error.clone().map(Err)
    }
}

struct Saver {
    send: Option<mpsc::Sender<(u64, Project, Vec<Edit>)>>,
    thread: Option<JoinHandle<()>>,
    status: Arc<std::sync::Mutex<SaveStatus>>,
}

impl Saver {
    fn new() -> Self {
        let (send, receive) = mpsc::channel::<(u64, Project, Vec<Edit>)>();
        let status = Arc::new(std::sync::Mutex::new(SaveStatus::default()));
        let reported = status.clone();
        let thread = std::thread::spawn(move || {
            let Ok(mut newest) = receive.recv() else {
                return;
            };
            loop {
                while let Ok(next) = receive.try_recv() {
                    newest = next;
                }
                let (revision, project, steps) = &newest;
                let result = project.save(steps);
                {
                    let mut state = reported
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if result.is_ok() {
                        state.saved = *revision;
                    }
                    if *revision == state.revision {
                        state.pending = result.is_err();
                        state.error = result.as_ref().err().map(ToString::to_string);
                    }
                }
                if result.is_err() {
                    match receive.recv_timeout(std::time::Duration::from_secs(1)) {
                        Ok(next) => newest = next,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                    }
                } else {
                    if let Some((id, _)) = project.edit.narration
                        && sound::interrupted_voice(&project.folder).is_some_and(|t| t.0 == id)
                    {
                        let _ = std::fs::remove_file(project.folder.join("pending-voice.json"));
                    }
                    match receive.recv() {
                        Ok(next) => newest = next,
                        Err(_) => return,
                    }
                }
            }
        });
        Self {
            send: Some(send),
            thread: Some(thread),
            status,
        }
    }

    fn save(&self, project: &Project, steps: &[Edit]) {
        if let Some(send) = &self.send {
            let mut state = self
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.revision += 1;
            state.pending = true;
            state.error = None;
            let _ = send.send((state.revision, project.clone(), steps.to_vec()));
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.send = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn with_analysis(edit: &Edit, recording: &project::Recording, first: &Edit) -> Option<Edit> {
    let mut plain = Edit::new(edit.name.clone(), recording);
    plain.style = edit.style.clone();
    if *edit != plain {
        return None;
    }
    Some(Edit {
        name: plain.name,
        style: plain.style,
        ..first.clone()
    })
}

#[test]
fn changing_shape_during_analysis_keeps_camera_but_manual_edits_win() {
    let recording = project::Recording {
        version: 1,
        created: 0,
        source: SourceKind::Window,
        width: 1200,
        height: 800,
        scale: 1.,
        duration: 10.,
        media: None,
    };
    let mut chosen = Edit::new(String::new(), &recording);
    let mut first = chosen.clone();
    first.zooms.push(Zoom {
        start: 1.,
        end: 4.,
        focus: Focus::Point { x: 0.3, y: 0.2 },
        scale: 2.,
        automatic: true,
        ..PLAIN
    });
    chosen.style.shape = project::Shape::Tall;
    let made = with_analysis(&chosen, &recording, &first).unwrap();
    assert_eq!(made.style.shape, project::Shape::Tall);
    assert_eq!(made.zooms, first.zooms);
    chosen.clips[0].start = 2.;
    assert!(with_analysis(&chosen, &recording, &first).is_none());
}

#[test]
fn pulling_the_end_shortens_the_video_even_after_a_held_picture() {
    let clip = |start, end, speed| Clip {
        start,
        end,
        speed,
        still: speed != 1.,
        camera: None,
        audio: Default::default(),
    };
    let clips = vec![clip(0., 6., 1.), clip(6., 7.6, 16.), clip(7.6, 7.7, 0.05)];
    let length = |clips: &[Clip]| clips.iter().map(Clip::length).sum::<f64>();
    for by in [0.5, 1.9, 2.05, 4.] {
        let less = pulled(clips.clone(), 2, false, 2. - by, 9.);
        assert!((length(&clips) - by - length(&less)).abs() < 0.2, "{by}");
    }
    let more = pulled(clips.clone(), 2, false, 3., 9.);
    assert!((length(&more) - length(&clips) - 1.).abs() < 1e-6);
}

#[test]
fn a_zoom_goes_where_it_is_pulled_over_a_hurried_part() {
    let recording = project::Recording {
        version: 1,
        created: 0,
        source: SourceKind::Window,
        width: 1200,
        height: 800,
        scale: 1.,
        duration: 40.,
        media: None,
    };
    let mut edit = Edit::new(String::new(), &recording);
    let clip = |start, end, speed| Clip {
        start,
        end,
        speed,
        still: speed != 1.,
        camera: None,
        audio: Default::default(),
    };
    edit.clips = vec![clip(0., 10., 1.), clip(10., 30., 2.25), clip(31., 40., 1.)];
    edit.zooms = vec![Zoom {
        start: 2.,
        end: 6.,
        ..PLAIN
    }];
    let zoom = Item::Zoom(0);
    for (part, to) in [
        (Part::Middle, [8., 12.]),
        (Part::End, [8., 15.]),
        (Part::Start, [11., 15.]),
        (Part::Middle, [17., 21.]),
    ] {
        let [start, end] = reach(&edit, zoom, part, to, 40.).unwrap();
        (edit.zooms[0].start, edit.zooms[0].end) = (start, end);
        let now = span(&edit, zoom).unwrap();
        assert!(
            (0..2).all(|i| (now[i] - to[i]).abs() < 1e-6),
            "{part:?} {now:?}"
        );
    }
}
