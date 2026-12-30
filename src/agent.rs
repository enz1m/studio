//! What agents may do here, through the desktop's MCP center.
//!
//! Every change goes the way a change by hand goes and can be undone. Starting
//! a recording only opens the desktop's own question what to share.
//!
//! The center lists functions by name, and a small assistant sees only the
//! first few of an app. The names put the whole way from a recording to a file
//! first, and what needs exact times after it.

pub mod change;
mod see;

use crate::activity::{self, Activity};
use crate::app::{APP_ID, Capture, Export, Message, Studio, same_folder};
use crate::captions::{self, Silence};
use crate::editor::Written;
use crate::export::{self, Format, Settings};
use crate::i18n::tr;
use crate::pointer::Track;
use crate::project::{
    self, Background, Caption, Edit, Look, Motion, Music, Project, SourceKind, Text, Tune,
};
use crate::scene::Plan;
use crate::{library, looks, record, sound, takes};
use change::{Changed, Clock, Improve, Times, Update};
use enzui_agent::center::{
    AppFunction, AppFunctionRegistry, AppMetadata, CallRef, CenterCall, CenterEnded, CenterFailure,
    CenterHost, CenterOutcome, CenterProvision, CenterTurn, ConnectorEvent, ConsentScope,
    EndReason, FunctionRisk, FunctionSpec,
};
use iced::{Subscription, Task};
use see::{Looking, Reading};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

// How long a call waits for something to be done. The center lets go of it
// after 30 seconds unless the agent says otherwise.
const PATIENCE: Duration = Duration::from_secs(24);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Look,
    Read,
    Status,
    Export,
    Improve,
    Record,
    Stop,
    Undo,
    Recorder,
    Update,
    File,
    Takes,
    View,
}

/// A request with its arguments, which are read here so that an agent is told
/// what is wrong with them.
#[derive(Clone, Debug)]
pub struct Call(What, Value);

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Named {
    recording: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Patience {
    wait_seconds: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Exporting {
    recording: Option<String>,
    size: Option<u32>,
    rate: Option<u32>,
    format: Format,
    caption_file: bool,
    cancel: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Starting {
    #[serde(alias = "seconds")]
    only_for_seconds: Option<f64>,
    microphone: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Action {
    Mark,
    Pause,
    Resume,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Steering {
    action: Action,
    name: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Picture,
    Background,
    Music,
    Voice,
    Video,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bringing {
    kind: Kind,
    recording: Option<String>,
    times: Option<Clock>,
    start: Option<f64>,
    end: Option<f64>,
    x: Option<f32>,
    y: Option<f32>,
    size: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Joining {
    recordings: Vec<String>,
    name: Option<String>,
}

type Doing = dyn Fn(&Project, &Activity) -> Changed + Send + Sync;

/// A change an agent asked for, how often it may still be made again when the
/// person was faster, and how long it waits for the person's window.
#[derive(Clone)]
pub struct Work(Arc<Doing>, u8, Option<Instant>);

impl std::fmt::Debug for Work {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Work({})", self.1)
    }
}

/// The edit a change began with, the one it made, and what to say about it.
pub type Revision = Box<(Edit, Edit, Vec<String>)>;

enum Awaited {
    /// The person answers and the recording begins.
    Recording,
    /// The recording is kept and was looked through.
    Kept,
    Exported,
    /// Nothing that takes time is going on.
    Rest,
    /// The answer comes by itself, or this one after a while.
    Answer(&'static str),
    /// The change to the open recording is in its file.
    Written(Written, Value),
}

struct Wait {
    call: CallRef,
    awaited: Awaited,
    end: Instant,
}

/// What an agent started and may ask about.
#[derive(Default)]
pub struct Jobs {
    captions: Option<(PathBuf, Option<Result<(), String>>)>,
    export: Option<(PathBuf, Export)>,
    cancel: Arc<AtomicBool>,
    /// Why there is no recording although one was asked for.
    trouble: Option<(&'static str, String)>,
    /// Ends the recording by itself.
    stop_at: Option<f64>,
    /// No microphone and no camera, because the person was not asked for them.
    pub silent: bool,
    /// The person is asked in Studio's window, with the microphone turned on.
    pub voice: bool,
    waits: Vec<Wait>,
    // Calls about a recording that is being looked through or changed.
    held: Vec<Held>,
    /// The changes that are being made now.
    changing: Vec<(CallRef, PathBuf)>,
    /// Calls that were cancelled while their change was being made.
    cancelled: Vec<CallRef>,
    /// The start was cancelled while the desktop was asking.
    pub dropped: bool,
}

const EDITING: &str = "the last edit is still being made; ask progress with wait_seconds first";

struct Held {
    request: Call,
    call: CallRef,
    // What the call is about, as it was when it came.
    about: Vec<PathBuf>,
    end: Instant,
}

impl Held {
    fn meets(&self, about: &[PathBuf]) -> bool {
        self.about.iter().any(|folder| about.contains(folder))
    }
}

impl Jobs {
    pub fn busy(&self) -> bool {
        matches!(self.captions, Some((_, None)))
            || matches!(self.export, Some((_, Export::Running(_))))
    }

    fn writes(&self, folder: &Path) -> bool {
        matches!(&self.captions, Some((there, None)) if there == folder)
    }

    fn changes(&self, folder: &Path) -> bool {
        self.changing.iter().any(|(_, there)| there == folder)
    }

    pub fn cancel(&self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// How often to look whether something is ready.
    pub fn pace(&self) -> Duration {
        if self.waits.is_empty() && self.held.is_empty() && self.stop_at.is_none() {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(150)
        }
    }

    pub fn timed(&self) -> bool {
        self.stop_at.is_some()
    }
}

// Limits are told in words and checked here: what the center itself refuses
// reaches the agent without a reason.
fn open_schema(properties: Value) -> Value {
    json!({"type": "object", "properties": properties})
}

fn list_of(text: &str, properties: Value) -> Value {
    json!({"type": "array", "description": text, "items": open_schema(properties)})
}

fn text(what: &str) -> Value {
    json!({"type": "string", "description": what})
}

fn number(what: &str) -> Value {
    json!({"type": "number", "description": what})
}

fn whole(what: &str) -> Value {
    json!({"type": "integer", "description": what})
}

fn flag(what: &str) -> Value {
    json!({"type": "boolean", "description": what})
}

fn one_of(what: &str, choices: &[&str]) -> Value {
    json!({"type": "string", "enum": choices, "description": what})
}

fn update_schema(which: &Value) -> Value {
    let (start, end) = (number("Seconds, see times."), number("Seconds, see times."));
    let spans = |what: &str| json!({"type": "array", "description": what, "items": {"type": "array", "items": {"type": "number"}}});
    let corner =
        |what: &str| json!({"type": "array", "items": {"type": "number"}, "description": what});
    let numbers = json!({"type": "array", "items": {"type": "integer"}});
    let pace = one_of(
        "How fast the camera goes there and back.",
        &["slow", "normal", "fast"],
    );
    let style = json!({"type": "object", "description": "Only what changes; read_recording with full shows every field.", "properties": {
            "shape": one_of("Wide is 16:9, tall 9:16.", &["wide", "tall", "square", "original"]),
            "fill": flag("Let the recording fill the video without a background."),
            "padding": number("Background around the picture, 0 to 0.4."),
            "rounding": number("Corners, 0 to 200."), "shadow": number("0 to 1."),
            "frame": one_of("Drawn around the picture.", &["none", "device"]),
            "background": {"description": format!("none, {}. Or {{\"kind\":\"color\",\"color\":[r,g,b]}}, or {{\"kind\":\"gradient\" or \"waves\",\"colors\":[[r,g,b],[r,g,b],[r,g,b]],\"angle\":35}}", crate::project::BACKGROUND_NAMES.join(", "))},
            "cursor_visible": flag("Show the pointer."), "cursor_size": number("0.5 to 5."),
            "cursor_smoothing": number("0 to 1."), "motion_blur": number("0 to 1."),
            "camera": {"type": "object", "description": "visible, layout (corner, beside, full), corner, size, round, mirrored."},
            "captions": {"type": "object", "description": "visible, look, size, place (bottom, top), words."}}});
    let mut all = json!({
        "recording": which,
        "times": one_of("Needed with any time: video is seconds of the finished video as it is before this call; recording is seconds of the recording before cuts and speed.", &["video", "recording"]),
        "cut": spans("Stretches to leave out, such as [[3.5, 6]]."),
        "keep": spans("Leave out everything else."),
        "restore": spans("Put back what was cut. Use recording times."),
        "parts": list_of("Speed or loudness of a stretch.", json!({"start": start, "end": end, "speed": number("1 is as recorded; 0.1 to 16."), "volume": number("0 to 2; 0 is silent.")})),
        "zooms": list_of("Zooms to add. One replaces what it overlaps.", json!({"start": start, "end": end,
            "scale": number("1 to 4; 1.6 to 2.2 suits most places."),
            "x": number("Middle of the zoom, 0 left to 1 right of the recorded picture. Without x and y it follows the pointer."),
            "y": number("0 top to 1 bottom."), "pace": pace})),
        "texts": list_of("Texts to add.", json!({"start": start, "end": end, "text": text("The words."),
            "x": number("Middle of the text, 0 to 1 of the video; 0.5."), "y": number("0 top to 1 bottom; 0.84, or 0.14 above captions."),
            "size": number("Thousandths of the shorter side, 16 to 300; 56."),
            "look": one_of("Box is usual; title is very large.", &["box", "plain", "title"]),
            "motion": one_of("How it comes.", &["rise", "fade", "pop", "type", "none"])})),
        "signs": list_of("Marks on the recorded picture. Blur makes what is in it unreadable.", json!({"start": start, "end": end,
            "kind": one_of("Which mark.", &["arrow", "spotlight", "magnifier", "blur"]),
            "from": corner("[x, y], 0 to 1 of the recorded picture: the tail of an arrow, or one corner."),
            "to": corner("[x, y]: the tip, or the other corner.")})),
        "clicks": {"type": "array", "items": {"type": "number"}, "description": "Show a click at these times."},
        "captions": list_of("Caption lines to write; one replaces what it overlaps.", json!({"start": start, "end": end, "text": text("The words.")})),
        "remove": {"type": "object", "description": "By number in read_recording.",
            "properties": {"zooms": numbers, "texts": numbers, "signs": numbers, "captions": numbers}},
        "clear": {"type": "array", "description": "Take all of these away. cuts also resets every speed.",
            "items": {"type": "string", "enum": ["cuts", "zooms", "texts", "signs", "clicks", "captions", "titles", "music", "voice"]}},
    });
    let rest = json!({
        "opening_title": text("Large words before the video begins; empty takes them away."),
        "closing_title": text("Large words at the end; empty takes them away."),
        "still_parts": one_of("Hurry through parts in which nothing happens.", &["shorten", "keep"]),
        "typing": one_of("Hurry through typing in silence.", &["hurry", "keep"]),
        "automatic_zooms": flag("Make Studio's own zooms again."),
        "music": one_of("Made by Studio, quieter under speech.", &["calm", "bright", "steady", "none"]),
        "music_volume": number("0 to 2."),
        "voice": number("Loudness of the microphone, 0 to 2."),
        "sound": number("Loudness of the computer's sound, 0 to 2."),
        "even": flag("Make quiet and loud speech equally loud."),
        "clean": flag("Take noise out of the microphone."),
        "name": text("Name of the video and its file."),
        "style": style,
        "style_of": text("Take the whole style of this other recording."),
        "revision": text("As read_recording gave it, to refuse the change if the video was edited since."),
    });
    if let (Value::Object(all), Value::Object(rest)) = (&mut all, rest) {
        all.extend(rest);
    }
    open_schema(all)
}

/// The registry in English, whatever the desktop speaks: it is part of the package.
#[must_use]
pub fn registry() -> AppFunctionRegistry<Call> {
    let which = text("Only if the person named one. Usual: the newest.");
    let any = || json!({"type": "object"});
    let changed = || {
        json!({"type": "object", "properties": {"recording": {"type": "string"},
            "video_seconds": {"type": "number"}, "revision": {"type": "string"},
            "notes": {"type": "array", "items": {"type": "string"}}}})
    };
    let state = || json!({"type": "object", "properties": {"state": {"type": "string"}, "note": {"type": "string"}}});
    let (reads, changes) = (FunctionRisk::SensitiveRead, FunctionRisk::Mutating);
    let function = |what: What, id: &str, title: &str, about: &str, input: Value, output, risk| {
        let consent = vec![ConsentScope::Once, ConsentScope::Session];
        let spec = FunctionSpec::new(id, title, about, input, output, risk, consent)
            .max_result_bytes(512 * 1024);
        AppFunction::new(spec, move |arguments| Call(what, arguments)).expect("a valid function")
    };
    AppFunctionRegistry::from_functions([
        function(
            What::Look,
            "look_at_video",
            "Look at a video",
            "See pictures of the person's video at certain moments: many moments with their times, or one moment. \
             Give at_video or at_recording for one exact frame. Pictures look like the export. \
             With exported it looks into the last exported file instead.",
            open_schema(json!({
                "recording": which,
                "at_video": number("One moment, in seconds of the finished video."),
                "at_recording": number("One moment, in seconds of the recording."),
                "from_video": number("Many moments, from here."),
                "to_video": number("Many moments, until here."),
                "pictures": whole("How many moments, 1 to 24; 12."),
                "size": whole("Height of a wide picture of one moment, 240 to 1440; 720."),
                "exported": flag("Look into the exported file."),
            })),
            any(),
            reads,
        ),
        function(
            What::Read,
            "read_recording",
            "Read a recording",
            "What happens in the newest recording and when: clicks, typing, speech, cuts, zooms, texts. \
             `recording` times are seconds before cuts and speed, `video` times are seconds of the \
             finished video; null means cut. Places are fractions of the recorded picture.",
            open_schema(json!({
                "recording": which,
                "full": flag("Add every setting, also of the style."),
            })),
            any(),
            reads,
        ),
        function(
            What::Status,
            "progress",
            "What Studio is doing",
            "Is an export or a recording still running, or is it done?",
            open_schema(json!({
                "wait_seconds": number("Wait this long for the end."),
            })),
            any(),
            reads,
        ),
        function(
            What::Export,
            "export_video",
            "Export a video",
            "Export the newest video as an MP4 file, or cancel the export that runs. \
             The file goes to the Videos folder. Answers with the file once it is written. If that takes longer it answers \
             \"running\"; progress then says when it is done.",
            open_schema(json!({
                "recording": which,
                "format": one_of("mp4 is usual. A gif has no sound.", &["mp4", "webm", "gif", "prores"]),
                "size": whole("Shorter side, if the person said one: 480 to 2160."),
                "rate": whole("Pictures per second, if the person said it."),
                "caption_file": flag("Write the captions as an .srt file too."),
                "cancel": flag("Stop the export that is running."),
            })),
            state(),
            changes,
        ),
        function(
            What::Improve,
            "improve_video",
            "Improve a video",
            "Edit the newest video: shorter, captions, zoom where clicked, cut, remove ums, music, title, tall. \
             With nothing named it does what suits most recordings. It is one step for undo_edits. \
             The recording itself never changes.",
            open_schema(json!({
                "recording": which,
                "make": {"type": "array", "description": "What to do.",
                    "items": {"type": "string", "enum": ["shorter", "zoom_on_clicks", "captions",
                        "trim_ends", "remove_pauses", "remove_ums", "even_sound", "clean_voice", "music", "part_titles"]}},
                "seconds": number("Make the whole video this long."),
                "cut_from": number("Cut out a part: from this second."),
                "cut_to": number("Cut out a part: to this second."),
                "shape": one_of("Tall is for phones.", &["wide", "tall", "square"]),
                "title": text("Only words the person gave, shown before the video."),
                "end_title": text("Only words the person gave, shown at the end."),
            })),
            changed(),
            changes,
        ),
        function(
            What::Record,
            "start_recording",
            "Start a recording",
            "Start recording the screen until stop_recording. The person is asked first. \
             They choose what to share, also one window, and nothing is recorded before that. \
             Answers once the recording runs.",
            open_schema(json!({
                "only_for_seconds": number("Rare. Only for a request like 'record for 20 seconds'."),
                "microphone": flag("Leave out. True only if the person wants to talk. Then Studio's window asks, with the microphone on. Otherwise microphone and camera stay off."),
            })),
            state(),
            changes,
        ),
        function(
            What::Stop,
            "stop_recording",
            "Stop recording",
            "End the recording and keep it. Answers with its name once it is ready to edit.",
            open_schema(json!({})),
            changed(),
            changes,
        ),
        function(
            What::Undo,
            "undo_edits",
            "Undo an edit",
            "Undo the last change to the newest video, if an assistant made it.",
            open_schema(json!({"recording": which})),
            changed(),
            changes,
        ),
        function(
            What::Recorder,
            "update_recorder",
            "Mark or pause while recording",
            "While recording: mark that the next part begins now, pause, or go on. \
             Marks become part titles in improve_video.",
            open_schema(json!({
                "action": one_of("What to do.", &["mark", "pause", "resume"]),
                "name": text("Name of the part that begins."),
            })),
            state(),
            changes,
        ),
        function(
            What::Update,
            "update_video",
            "Edit a video exactly",
            "Exact edits: cuts, speed, zooms, texts, marks, captions, sound and style. \
             Several at once are one step for undo_edits. Lists add to what is there. \
             Say with `times` which seconds you mean.",
            update_schema(&which),
            changed(),
            changes,
        ),
        function(
            What::File,
            "use_file",
            "Use a file of the person",
            "Ask the person for a picture, logo, background, music, voice-over or video to use. \
             A file chooser opens; Studio only gets what the person picks. \
             A video becomes a recording of its own.",
            open_schema(json!({
                "kind": one_of("picture lays a logo over the video.", &["picture", "background", "music", "voice", "video"]),
                "recording": which,
                "times": one_of("Which seconds start and end are.", &["video", "recording"]),
                "start": number("When the picture or the voice begins."),
                "end": number("When the picture ends."),
                "x": number("Middle of the picture, 0 to 1 of the video."),
                "y": number("0 top to 1 bottom."),
                "size": number("Height of the picture in thousandths of the shorter side, 16 to 1000."),
            })),
            changed(),
            changes,
        ),
        function(
            What::Takes,
            "use_takes",
            "Join recordings",
            "Put several recordings one after the other into a new one. They keep their edits; \
             the look is that of the first. All need the same size.",
            open_schema(json!({
                "recordings": {"type": "array", "items": {"type": "string"}, "description": "Names, in order."},
                "name": text("Name of the new recording."),
            })),
            changed(),
            changes,
        ),
        function(
            What::View,
            "view_recording",
            "Show a recording",
            "Open a recording in Studio's window for the person.",
            open_schema(json!({"recording": which})),
            state(),
            changes,
        ),
    ])
    .expect("a valid registry")
}

#[must_use]
pub fn metadata() -> AppMetadata {
    AppMetadata {
        id: APP_ID.into(),
        name: "Studio".into(),
        description: "Screen recorder and video editor".into(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

fn wrong(message: impl Into<String>) -> CenterFailure {
    CenterFailure::new("invalid_arguments", message)
}

fn failed(error: impl std::fmt::Display) -> CenterFailure {
    CenterFailure::new("failed", error.to_string())
}

fn busy(message: &str) -> CenterFailure {
    CenterFailure::new("busy", message)
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, CenterFailure> {
    serde_json::from_value(arguments).map_err(|error| wrong(error.to_string()))
}

fn id(folder: &Path) -> String {
    project::name_of(folder)
}

// Recordings that are finished, newest first, without reading them.
fn newest(library: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(library)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|end| end == project::EXTENSION)
        })
        .filter_map(|path| {
            let made = std::fs::metadata(path.join(project::RECORDING)).ok()?;
            Some((made.modified().ok()?, path))
        })
        .collect();
    found.sort_by_key(|(made, _)| std::cmp::Reverse(*made));
    found.into_iter().map(|(_, path)| path).collect()
}

// A name from outside never leads out of the library.
fn find(library: &Path, id: &str) -> Result<PathBuf, CenterFailure> {
    let plain = !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\0']);
    let folder = library.join(format!("{id}.{}", project::EXTENSION));
    if plain && folder.join(project::RECORDING).is_file() {
        return Ok(folder);
    }
    let there: Vec<_> = newest(library)
        .iter()
        .take(6)
        .map(|path| format!("\"{}\"", self::id(path)))
        .collect();
    let message = if there.is_empty() {
        "there are no recordings yet; start_recording makes one".to_owned()
    } else {
        format!(
            "there is no recording \"{id}\"; the newest are {}",
            there.join(", ")
        )
    };
    Err(CenterFailure::new("not_found", message))
}

fn finished(folder: &Path) -> Result<Project, CenterFailure> {
    let project = Project::open(folder).map_err(failed)?;
    if project.recording.source != SourceKind::Picture && project.recording.duration <= 0. {
        return Err(busy("the recording is not finished; use stop_recording"));
    }
    Ok(project)
}

fn prepare(folder: &Path) -> Result<(Project, Activity), CenterFailure> {
    let mut project = finished(folder)?;
    if project.recording.source == SourceKind::Picture {
        return Ok((project, Activity::default()));
    }
    let activity = Activity::known(&project).unwrap_or_else(|| activity::look(&project).0);
    if !folder.join(project::EDIT).exists() {
        project.edit = record::first_edit(&project, &activity);
        if !project.save_first().map_err(failed)? {
            project = finished(folder)?;
        }
    }
    Ok((project, activity))
}

fn round(value: f64) -> f64 {
    (value * 100.).round() / 100.
}

// Changes a recording that is not open and keeps what it was before. `None` if
// it is not as it was when the change was made. Only the window's thread does
// this and opens recordings, so nobody comes in between.
fn commit(
    folder: &Path,
    (before, after, notes): &(Edit, Edit, Vec<String>),
) -> Option<CenterOutcome> {
    let made = || -> Result<Option<Value>, CenterFailure> {
        let mut project = finished(folder)?;
        if project.edit != *before {
            return Ok(None);
        }
        if after != before {
            let mut steps = project.before();
            steps.push(std::mem::replace(&mut project.edit, after.clone()));
            project.save(&steps).map_err(failed)?;
        }
        Ok(Some(see::brief(&project, Some(before.length()), notes)))
    };
    made().transpose()
}

fn undo_closed(folder: &Path) -> CenterOutcome {
    let mut project = finished(folder)?;
    let was = project.edit.length();
    let mut steps = project.before();
    project.edit = steps.pop().ok_or_else(nothing_to_undo)?;
    project.save(&steps).map_err(failed)?;
    Ok(see::brief(&project, Some(was), &[]))
}

fn nothing_to_undo() -> CenterFailure {
    CenterFailure::new(
        "nothing_to_undo",
        "no assistant changed this recording since the person last did",
    )
}

fn silence(why: Silence) -> String {
    match why {
        Silence::Nothing => "nobody speaks in it",
        Silence::Missing => "speech recognition is off; the person can turn it on in Settings, AI",
        Silence::Declined => "the person did not allow it",
        Silence::Failed => "speech recognition did not work",
    }
    .into()
}

// Uses a file the person chose. The copy in the recording is already made.
fn use_file(bring: &Bringing, file: &str, label: &str, project: &Project) -> Changed {
    let mut edit = project.edit.clone();
    let mut notes = Vec::new();
    let times = Times {
        edit: &project.edit,
        clock: bring.times,
        recorded: project.recording.duration,
    };
    match bring.kind {
        Kind::Background => {
            edit.style.background = Background::Picture {
                file: file.to_owned(),
                blur: 0.,
            };
        }
        Kind::Music => {
            edit.music = Some(Music {
                tune: Tune::default(),
                file: Some(file.to_owned()),
                volume: edit.music.map_or(1., |music| music.volume),
            });
        }
        Kind::Voice => {
            let at = bring.start.map_or(Ok(0.), |at| times.at("start", at))?;
            let id = file
                .strip_prefix("voice-")
                .and_then(|rest| rest.strip_suffix(".wav"))
                .and_then(|id| id.parse().ok())
                .ok_or_else(|| failed("the voice-over was not kept"))?;
            if edit.narration.is_some() {
                notes.push("it replaces the voice-over that was there".into());
            }
            edit.narration = Some((id, at));
        }
        Kind::Picture => {
            let [start, end] = match (bring.start, bring.end) {
                (None, None) => [edit.source_time(0.), edit.source_end(edit.length())],
                (start, end) => {
                    let most = match bring.times {
                        Some(Clock::Recording) => project.recording.duration,
                        _ => edit.length(),
                    };
                    times.span("start and end", [start.unwrap_or(0.), end.unwrap_or(most)])?
                }
            };
            edit.texts.push(Text {
                start,
                end,
                text: label.to_owned(),
                place: [bring.x.unwrap_or(0.9), bring.y.unwrap_or(0.1)],
                size: bring.size.unwrap_or(90.),
                look: Look::Plain,
                motion: Motion::Fade,
                picture: Some(file.to_owned()),
            });
        }
        Kind::Video => {}
    }
    edit.check(&project.folder, &project.recording)
        .map_err(wrong)?;
    Ok((edit, notes))
}

impl Studio {
    /// Connects to the MCP center where the desktop has one that knows this app.
    pub fn connect(&mut self) {
        let Some(provision) = CenterProvision::discover(APP_ID) else {
            return;
        };
        match CenterHost::spawn(provision, metadata(), registry()) {
            Ok(host) => self.center = Some(host),
            Err(error) => eprintln!("agents cannot reach Studio: {error}"),
        }
    }

    pub fn center_subscription(&self) -> Subscription<Message> {
        self.center
            .as_ref()
            .map_or_else(Subscription::none, |host| {
                host.subscription(Message::Center)
            })
    }

    pub fn disconnect(&mut self) {
        self.jobs.cancel();
        if let Some(host) = self.center.take() {
            host.shutdown();
        }
    }

    pub fn center_event(&mut self, event: ConnectorEvent) -> Task<Message> {
        let Some(host) = &mut self.center else {
            return Task::none();
        };
        let update = host.receive_with_ends(event);
        let ended = self.let_go(&update.ended);
        let CenterTurn::Call(call, request) = update.turn else {
            return ended;
        };
        let reference = call.reference();
        self.calls.push(call);
        Task::batch([ended, self.serve(request, reference, None)])
    }

    // Forgets calls that ended. What a cancelled one began ends too; one that
    // only waited too long is asked about later.
    fn let_go(&mut self, ended: &[CenterEnded]) -> Task<Message> {
        let mut tasks = Vec::new();
        for CenterEnded { call, reason } in ended {
            self.calls.retain(|known| known.reference() != *call);
            self.jobs.held.retain(|held| held.call != *call);
            let waits = &mut self.jobs.waits;
            let place = waits.iter().position(|wait| wait.call == *call);
            let wait = place.map(|place| waits.remove(place));
            // The center can tell of a cancelled call as one whose caller is gone.
            if *reason == EndReason::Deadline {
                continue;
            }
            match wait.map(|wait| wait.awaited) {
                Some(Awaited::Recording) => tasks.push(self.drop_start()),
                Some(Awaited::Exported) => self.jobs.cancel(),
                Some(Awaited::Answer(_)) => self.jobs.cancelled.push(call.clone()),
                _ if self.jobs.changing.iter().any(|(one, _)| one == call) => {
                    self.jobs.cancelled.push(call.clone());
                }
                _ => {}
            }
        }
        Task::batch(tasks)
    }

    // Ends a start wherever it is. What the person still answers is not used.
    fn drop_start(&mut self) -> Task<Message> {
        if matches!(self.next, Some(Message::Record | Message::AskVoice)) {
            self.next = None;
            self.unrecorded(Some("cancelled"));
            return Task::none();
        }
        match self.capture {
            Some(Capture::Counting(..)) => self.update(Message::CallOff),
            Some(Capture::Running(_)) => self.update(Message::Discard),
            None if self.record_open => self.update(Message::Recording(false)),
            _ => {
                self.jobs.dropped = true;
                Task::none()
            }
        }
    }

    fn waited_for(&self, reference: &CallRef) -> bool {
        self.calls.iter().any(|call| call.reference() == *reference)
    }

    /// Lets go of calls nobody waits for any longer, and answers those that
    /// waited for something.
    pub fn expire(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        if let Some(host) = &mut self.center {
            let ended = host.poll_ended();
            tasks.push(self.let_go(&ended));
        }
        for wait in std::mem::take(&mut self.jobs.waits) {
            if !self.waited_for(&wait.call) {
                continue;
            }
            match self.outcome(&wait) {
                Some(outcome) => self.answer(&wait.call, outcome),
                None => self.jobs.waits.push(wait),
            }
        }
        for held in std::mem::take(&mut self.jobs.held) {
            let why = self.unready(held.request.0, &held.about);
            // The first of two about one recording is served first.
            let behind = self.jobs.held.iter().any(|other| other.meets(&held.about));
            if why.is_none() && !behind {
                tasks.push(self.serve(held.request, held.call, Some(held.about)));
            } else if Instant::now() >= held.end {
                let why = why.unwrap_or_else(|| EDITING.into());
                self.answer(&held.call, Err(busy(&why)));
            } else {
                self.jobs.held.push(held);
            }
        }
        if let Some(Capture::Running(recorder)) = &self.capture
            && self
                .jobs
                .stop_at
                .is_some_and(|at| recorder.status(self.status).length >= at)
        {
            self.jobs.stop_at = None;
            tasks.push(Task::done(Message::Stop));
        }
        Task::batch(tasks)
    }

    // The answer to a call that waited, once there is one.
    fn outcome(&mut self, wait: &Wait) -> Option<CenterOutcome> {
        let late = Instant::now() >= wait.end;
        let running = |note: &str| Some(Ok(json!({"state": "running", "note": note})));
        let lost = |jobs: &Jobs| {
            let (code, why) = jobs.trouble.clone()?;
            Some(Err(CenterFailure::new(code, why)))
        };
        let idle = self.capture.is_none() && !self.asking;
        match &wait.awaited {
            Awaited::Recording => {
                if let Some(Capture::Running(recorder)) = &self.capture {
                    let folder = &recorder.folder;
                    let choice = self.chosen();
                    return Some(Ok(json!({
                        "state": "recording",
                        "recording": id(folder),
                        "clicks": recorder.knows_clicks(),
                        "microphone": choice.microphone,
                        "computer_sound": choice.sound,
                        "camera": choice.camera,
                        "note": match self.jobs.stop_at {
                            Some(_) => "it ends by itself and is ready to edit and export soon after",
                            None => "stop_recording ends it",
                        },
                    })));
                }
                if idle && self.jobs.trouble.is_some() {
                    return lost(&self.jobs);
                }
                late.then(|| {
                    Ok(json!({"state": "asking",
                        "note": "the person has not answered yet; ask progress with wait_seconds"}))
                })
            }
            Awaited::Kept => {
                if idle {
                    if self.jobs.trouble.is_some() {
                        return lost(&self.jobs);
                    }
                    let folder = self.last.clone()?;
                    let known = match self.opened(&folder) {
                        Some(editor) if editor.analysis.is_none() => Some(editor.project.clone()),
                        Some(_) => None,
                        None => Project::open(&folder).ok(),
                    };
                    if let Some(project) = known {
                        let mut answer = see::brief(&project, None, &[]);
                        answer["state"] = json!("saved");
                        return Some(Ok(answer));
                    }
                }
                late.then(|| running("it is still being saved; ask progress with wait_seconds"))?
            }
            Awaited::Exported => {
                let Some((_, export)) = &self.jobs.export else {
                    return Some(Ok(
                        json!({"state": "cancelled", "note": "no file is left behind"}),
                    ));
                };
                match export {
                    Export::Running(part) => late.then(|| {
                        let percent = (part * 100.) as u32;
                        Ok(json!({"state": "running", "percent": percent,
                            "note": "ask progress with wait_seconds until it is done"}))
                    }),
                    Export::Failed(why) => {
                        let why = tr(why);
                        Some(Err(CenterFailure::new("export_failed", why)))
                    }
                    Export::Done(..) | Export::Partial(..) => {
                        let mut answer = self.exported_file().unwrap_or_default();
                        answer["state"] = json!("done");
                        Some(Ok(answer))
                    }
                }
            }
            Awaited::Rest => {
                let recorder = !matches!(self.capture, Some(Capture::Running(_)) | None);
                let looks = self
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.analysis.is_some());
                let working = recorder || self.asking || self.jobs.busy() || looks;
                (late || !working).then(|| Ok(self.report()))
            }
            Awaited::Answer(note) => late.then(|| running(note))?,
            Awaited::Written(written, answer) => match written.outcome() {
                Some(Ok(())) => Some(Ok(answer.clone())),
                Some(Err(why)) => Some(Err(CenterFailure::new(
                    "not_saved",
                    format!(
                        "the change shows in Studio's window but could not be saved: {why}. \
                         Studio goes on trying while the window is open"
                    ),
                ))),
                None => late.then(|| running("the change is made and is still being saved"))?,
            },
        }
    }

    // How far a recording is looked through, or why nothing can be said about
    // these recordings yet.
    fn looks(&self, folder: &Path) -> Option<u8> {
        let mut editors = self.editor.iter().chain(&self.leaving);
        editors
            .find(|editor| same_folder(&editor.project.folder, folder))?
            .analysis
    }

    fn unready(&self, what: What, about: &[PathBuf]) -> Option<String> {
        if let Some(percent) = about.iter().find_map(|folder| self.looks(folder)) {
            return Some(format!(
                "Studio is still looking through the recording ({percent} %); try again in a moment"
            ));
        }
        let depends = !matches!(what, What::Improve | What::Update | What::File);
        about
            .iter()
            .any(|folder| self.jobs.changes(folder) || depends && self.jobs.writes(folder))
            .then(|| EDITING.into())
    }

    fn wait(&mut self, call: &CallRef, awaited: Awaited, patience: Duration) {
        self.jobs.waits.push(Wait {
            call: call.clone(),
            awaited,
            end: Instant::now() + patience,
        });
    }

    pub fn answer(&mut self, reference: &CallRef, outcome: CenterOutcome) {
        self.jobs.cancelled.retain(|call| call != reference);
        let place = self
            .calls
            .iter()
            .position(|call| call.reference() == *reference);
        if let (Some(place), Some(host)) = (place, &mut self.center) {
            let call: CenterCall = self.calls.remove(place);
            host.answer(call, outcome);
        }
    }

    /// Remembers why there is no recording, for whoever asked for it.
    pub fn unrecorded(&mut self, notice: Option<&'static str>) {
        (self.jobs.silent, self.jobs.voice) = (false, false);
        self.jobs.stop_at = None;
        self.jobs.trouble = Some(match notice {
            None => ("declined", "the person did not share anything".into()),
            Some("cancelled") => ("cancelled", "the request was cancelled".into()),
            Some("called-off") => ("declined", "the person called the recording off".into()),
            Some("discarded") => ("declined", "the person threw the recording away".into()),
            Some(key) => ("not_recorded", tr(key)),
        });
    }

    /// What an agent asked for holds for one recording only.
    pub fn recorded(&mut self) {
        (self.jobs.silent, self.jobs.voice) = (false, false);
        self.jobs.stop_at = None;
        self.jobs.trouble = None;
    }

    fn serve(
        &mut self,
        request: Call,
        call: CallRef,
        about: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        match self.begin(request, &call, about) {
            Ok((task, None)) => task,
            Ok((task, Some(answer))) => {
                self.answer(&call, Ok(answer));
                task
            }
            Err(failure) => {
                self.answer(&call, Err(failure));
                Task::none()
            }
        }
    }

    // The recording an agent means.
    fn which(&self, name: Option<&str>) -> Result<PathBuf, CenterFailure> {
        let library = self.folder();
        let newest_words = ["latest", "newest", "last", "open", "current"];
        if let Some(name) = name {
            let found = find(library, name);
            if found.is_ok() || !newest_words.contains(&name.to_lowercase().as_str()) {
                return found;
            }
        }
        let ready = |path: &&PathBuf| path.join(project::RECORDING).is_file();
        self.editor
            .as_ref()
            .map(|editor| &editor.project.folder)
            .or(self.last.as_ref())
            .filter(ready)
            .cloned()
            .or_else(|| newest(library).into_iter().next())
            .map_or_else(|| find(library, ""), Ok)
    }

    fn begin(
        &mut self,
        request: Call,
        call: &CallRef,
        about: Option<Vec<PathBuf>>,
    ) -> Result<(Task<Message>, Option<Value>), CenterFailure> {
        let library = self.folder().to_owned();
        let Call(what, mut arguments) = request.clone();
        // Small models fill in every field. In the lists of an exact edit an
        // empty one can mean that something goes away.
        if what != What::Update
            && let Some(fields) = arguments.as_object_mut()
        {
            fields.retain(|name, value| {
                let nothing = ["seconds", "only_for_seconds", "size", "rate"]
                    .contains(&name.as_str())
                    && value.as_f64() == Some(0.);
                !(nothing || value.is_null() || *value == json!("") || *value == json!([]))
            });
        }
        let field = |name: &str| arguments.get(name).and_then(Value::as_str);
        let stops = arguments.get("cancel").is_some_and(|cancel| cancel == true);
        let about = match (about, what) {
            (Some(about), _) => about,
            (None, What::File) => {
                let bring: Bringing = parse(arguments.clone())?;
                // A video becomes a recording of its own.
                if bring.kind == Kind::Video {
                    Vec::new()
                } else {
                    vec![self.which(bring.recording.as_deref())?]
                }
            }
            (None, What::Export) if stops => Vec::new(),
            (None, What::Takes) => parse::<Joining>(arguments.clone())?
                .recordings
                .iter()
                .map(|name| find(&library, name))
                .collect::<Result<_, _>>()?,
            (
                None,
                What::Look
                | What::Read
                | What::Export
                | What::Improve
                | What::Undo
                | What::Update
                | What::View,
            ) => vec![self.which(field("recording"))?],
            _ => Vec::new(),
        };
        // Whatever is said about a recording that Studio still looks through
        // would be wrong a moment later. The call stays with the recording it
        // was about when it came.
        if what != What::View
            && (self.unready(what, &about).is_some()
                || self.jobs.held.iter().any(|held| held.meets(&about)))
        {
            self.jobs.held.push(Held {
                request,
                call: call.clone(),
                about,
                end: Instant::now() + PATIENCE,
            });
            return Ok((Task::none(), None));
        }
        let folder = about.first().cloned().unwrap_or_else(|| library.clone());
        let later = |work: Box<dyn FnOnce() -> CenterOutcome + Send>| {
            let call = call.clone();
            let task = Task::perform(
                async move {
                    tokio::task::spawn_blocking(work)
                        .await
                        .unwrap_or_else(|error| Err(failed(error)))
                },
                move |outcome| Message::Answer(call.clone(), outcome),
            );
            Ok((task, None))
        };
        let state = |state: &str, note: &str| Some(json!({"state": state, "note": note}));
        match what {
            What::Look => {
                let looking: Looking = parse(arguments)?;
                let (open, activity) = self.known(&folder);
                later(Box::new(move || {
                    if looking.exported {
                        let file = export::made(&folder).ok_or_else(|| {
                            CenterFailure::new(
                                "not_found",
                                "this recording was not exported yet, or its file was moved or changed since; use export_video",
                            )
                        })?;
                        return see::look_into(&file, &looking);
                    }
                    let (project, activity) = known_or_read(open, activity, &folder)?;
                    see::look(&project, &activity, &looking)
                }))
            }
            What::Read => {
                let reading: Reading = parse(arguments)?;
                let (open, activity) = self.known(&folder);
                later(Box::new(move || {
                    let (project, activity) = known_or_read(open, activity, &folder)?;
                    see::read(&project, &activity, reading.full)
                }))
            }
            What::Status => {
                let patience: Patience = parse(arguments)?;
                if patience.wait_seconds > 0. {
                    let most = Duration::from_secs_f64(patience.wait_seconds.min(100.));
                    self.wait(call, Awaited::Rest, most);
                    return Ok((Task::none(), None));
                }
                Ok((Task::none(), Some(self.report())))
            }
            What::Improve => {
                let improve: Improve = parse(arguments)?;
                let (open, activity) = self.known(&folder);
                if self.jobs.writes(&folder) && improve.needs_words() {
                    return Err(busy(
                        "captions are still being written; ask progress with wait_seconds first",
                    ));
                }
                if !improve.listens() {
                    let tries = improve.tries();
                    let work: Arc<Doing> =
                        Arc::new(move |project, activity| improve.apply(project, activity, None));
                    return Ok((self.change(call, folder, Work(work, tries, None)), None));
                }
                if matches!(self.jobs.captions, Some((_, None))) {
                    return Err(busy("captions are being written already; ask progress"));
                }
                self.jobs.captions = Some((folder.clone(), None));
                if let Some(editor) = self.opened(&folder) {
                    editor.listening = Some(Ok(()));
                }
                self.wait(
                    call,
                    Awaited::Answer(
                        "captions are being written; the desktop may be asking the person to allow it. \
                         Ask progress with wait_seconds until they are done",
                    ),
                    PATIENCE,
                );
                let call = call.clone();
                let there = folder.clone();
                let task = Task::perform(
                    async move {
                        let read = tokio::task::spawn_blocking(move || {
                            known_or_read(open, activity, &there)
                        });
                        let (project, _) = read
                            .await
                            .map_err(|error| error.to_string())?
                            .map_err(|failure| failure.message)?;
                        if !project.edit.captions.is_empty() {
                            return Ok(None);
                        }
                        let heard = [crate::project::MICROPHONE, crate::project::SOUND]
                            .iter()
                            .any(|file| project.folder.join(file).exists());
                        captions::write(project)
                            .await
                            .map(Some)
                            .map_err(|why| match why {
                                Silence::Nothing if !heard => {
                                    "it has no sound; start_recording with \
                                microphone asks the person to speak"
                                        .into()
                                }
                                why => silence(why),
                            })
                    },
                    move |heard: Result<Option<Vec<Caption>>, String>| {
                        Message::Listened(
                            call.clone(),
                            folder.clone(),
                            Box::new(improve.clone()),
                            heard,
                        )
                    },
                );
                Ok((task, None))
            }
            What::Update => {
                let mut update: Update = parse(arguments)?;
                if let Some(name) = &update.style_of {
                    update.like = Some(find(&library, name)?);
                }
                let tries = update.tries();
                let work: Arc<Doing> =
                    Arc::new(move |project, activity| update.apply(project, activity));
                Ok((self.change(call, folder, Work(work, tries, None)), None))
            }
            What::Undo => {
                let _: Named = parse(arguments)?;
                if let Some(editor) = self.opened(&folder) {
                    let was = editor.project.edit.length();
                    if !editor.undo_agent() {
                        return Err(nothing_to_undo());
                    }
                    let answer = see::brief(&editor.project, Some(was), &[]);
                    let written = editor.written();
                    self.wait(call, Awaited::Written(written, answer), PATIENCE);
                    return Ok((Task::none(), None));
                }
                let answer = undo_closed(&folder)?;
                Ok((self.relist(), Some(answer)))
            }
            What::File => {
                let bring: Bringing = parse(arguments)?;
                self.wait(
                    call,
                    Awaited::Answer(
                        "the person is choosing a file; read_recording shows it once it is used",
                    ),
                    Duration::from_secs(100),
                );
                let chosen = choose(bring.kind);
                Ok((brings(call, folder, bring, chosen), None))
            }
            What::Takes => {
                let joining: Joining = parse(arguments)?;
                let open = self.editor.as_ref().map(|editor| editor.project.clone());
                later(Box::new(move || {
                    let takes = about
                        .iter()
                        .map(|folder| match &open {
                            Some(project) if project.folder == *folder => Ok(project.clone()),
                            _ => Ok(prepare(folder)?.0),
                        })
                        .collect::<Result<Vec<_>, CenterFailure>>()?;
                    let name = joining
                        .name
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or_else(|| {
                            takes.first().map_or_else(String::new, |take| {
                                format!("{} and more", take.edit.name)
                            })
                        });
                    let made = takes::join(&takes, &library, &name)
                        .map_err(|error| wrong(error.to_string()))?;
                    let (project, _) = prepare(&made)?;
                    Ok(see::brief(&project, None, &[]))
                }))
            }
            What::Export => {
                let exporting: Exporting = parse(arguments)?;
                let running = matches!(self.jobs.export, Some((_, Export::Running(_))));
                if exporting.cancel {
                    let named = exporting.recording.as_deref();
                    let named = named.map(|name| self.which(Some(name))).transpose()?;
                    let meant = |folder: &PathBuf| named.as_ref().is_none_or(|one| one == folder);
                    let answer = || json!({"state": "cancelled", "note": "no file is left behind"});
                    let (ended, held): (Vec<_>, _) = std::mem::take(&mut self.jobs.held)
                        .into_iter()
                        .partition(|held| {
                            held.request.0 == What::Export && held.about.first().is_some_and(meant)
                        });
                    self.jobs.held = held;
                    for held in &ended {
                        self.answer(&held.call, Ok(answer()));
                    }
                    if running && self.jobs.export.as_ref().is_some_and(|job| meant(&job.0)) {
                        self.jobs.cancel();
                        self.wait(call, Awaited::Exported, PATIENCE);
                        return Ok((Task::none(), None));
                    }
                    if ended.is_empty() {
                        return Err(CenterFailure::new("not_running", "nothing is exported"));
                    }
                    return Ok((Task::none(), Some(answer())));
                }
                if running {
                    return Err(busy(
                        "an export is running already; ask progress, or give cancel",
                    ));
                }
                let [size, rate] = exporting.format.usual();
                let settings = Settings {
                    original: false,
                    short: exporting.size.unwrap_or(size),
                    rate: exporting.rate.unwrap_or(rate),
                    format: exporting.format,
                    captions: exporting.caption_file,
                };
                if ![480, 720, 1080, 1440, 2160].contains(&settings.short) {
                    return Err(wrong("size has to be 480, 720, 1080, 1440 or 2160"));
                }
                if ![15, 24, 25, 30, 50, 60].contains(&settings.rate) {
                    return Err(wrong("rate has to be 15, 24, 25, 30, 50 or 60"));
                }
                finished(&folder)?;
                self.jobs.export = Some((folder.clone(), Export::Running(0.)));
                self.jobs.cancel = Arc::default();
                let cancel = self.jobs.cancel.clone();
                let open = self.opened(&folder).map(|editor| editor.finished(cancel));
                let plan = move || match open {
                    Some(plan) => plan().ok_or_else(|| "cancelled".to_owned()),
                    None => {
                        let (project, _) = prepare(&folder).map_err(|failure| failure.message)?;
                        let track = Track::of(&project);
                        Ok(Arc::new(Plan::new(project, track)))
                    }
                };
                self.wait(call, Awaited::Exported, PATIENCE);
                let task = export::start(plan, settings, library, self.jobs.cancel.clone());
                Ok((task.map(Message::AgentExport), None))
            }
            What::View => {
                let _: Named = parse(arguments)?;
                self.free()?;
                let task = self.on_screen(Message::Open(folder));
                Ok((task, state("open", "the person sees it now")))
            }
            What::Record => {
                let starting: Starting = parse(arguments)?;
                self.free()?;
                if starting
                    .only_for_seconds
                    .is_some_and(|seconds| !(1. ..=7200.).contains(&seconds))
                {
                    return Err(wrong("only_for_seconds has to be 1 to 7200"));
                }
                self.recorded();
                self.jobs.silent = !starting.microphone;
                self.jobs.voice = starting.microphone;
                self.jobs.stop_at = starting.only_for_seconds;
                self.wait(call, Awaited::Recording, PATIENCE);
                let ask = if starting.microphone {
                    Message::AskVoice
                } else {
                    Message::Record
                };
                Ok((self.on_screen(ask), None))
            }
            What::Stop => {
                let _: Named = parse(arguments)?;
                match self.capture {
                    Some(Capture::Running(_)) => {
                        self.wait(call, Awaited::Kept, PATIENCE);
                        Ok((Task::done(Message::Stop), None))
                    }
                    Some(Capture::Saving) => {
                        self.wait(call, Awaited::Kept, PATIENCE);
                        Ok((Task::none(), None))
                    }
                    _ => Err(CenterFailure::new(
                        "not_recording",
                        "nothing is being recorded",
                    )),
                }
            }
            What::Recorder => {
                let steering: Steering = parse(arguments)?;
                let Some(Capture::Running(recorder)) = &self.capture else {
                    return Err(CenterFailure::new(
                        "not_recording",
                        "nothing is being recorded",
                    ));
                };
                let paused = self.status.paused;
                let at = recorder.status(self.status).length;
                match steering.action {
                    Action::Mark => {
                        let mut parts = takes::parts(&recorder.folder);
                        let name = steering
                            .name
                            .unwrap_or_else(|| format!("Part {}", parts.len() + 1));
                        parts.push(takes::Part { at, name });
                        project::write(&recorder.folder.join(takes::PARTS), &parts)
                            .map_err(failed)?;
                        let answer = json!({"state": "marked", "recording_seconds": round(at)});
                        Ok((Task::none(), Some(answer)))
                    }
                    Action::Pause if paused => {
                        Ok((Task::none(), state("paused", "it was already")))
                    }
                    Action::Resume if !paused => {
                        Ok((Task::none(), state("recording", "it was not paused")))
                    }
                    Action::Pause => Ok((
                        Task::done(Message::Pause),
                        state("paused", "resume goes on in the same recording"),
                    )),
                    Action::Resume => Ok((Task::done(Message::Pause), state("recording", ""))),
                }
            }
        }
    }

    // An open recording as it is now; its file may be a moment behind.
    fn known(&mut self, folder: &Path) -> (Option<Project>, Option<Arc<Activity>>) {
        self.opened(folder).map_or((None, None), |editor| {
            (Some(editor.project.clone()), editor.activity())
        })
    }

    fn change(&mut self, call: &CallRef, folder: PathBuf, work: Work) -> Task<Message> {
        let (open, activity) = self.known(&folder);
        let call = call.clone();
        self.jobs.changing.push((call.clone(), folder.clone()));
        let doing = work.0.clone();
        let there = folder.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let (project, activity) = known_or_read(open, activity, &there)?;
                    let (edit, notes) = doing(&project, &activity)?;
                    Ok(Box::new((project.edit, edit, notes)))
                })
                .await
                .unwrap_or_else(|error| Err(failed(error)))
            },
            move |revision| Message::Revised(call.clone(), folder.clone(), work.clone(), revision),
        )
    }

    // Names, lengths and pictures in the library may have changed.
    fn relist(&self) -> Task<Message> {
        if self.main.is_some() && self.editor.is_none() {
            self.list()
        } else {
            Task::none()
        }
    }

    /// Takes a change an agent made, if the recording is as it was meanwhile.
    pub fn revise(
        &mut self,
        call: &CallRef,
        folder: PathBuf,
        mut work: Work,
        revision: Result<Revision, CenterFailure>,
    ) -> Task<Message> {
        self.jobs.changing.retain(|(one, _)| one != call);
        if self.jobs.cancelled.contains(call) {
            self.answer(call, Err(CenterFailure::new("cancelled", "")));
            return Task::none();
        }
        let revision = match revision {
            Ok(revision) => revision,
            Err(failure) => {
                self.answer(call, Err(failure));
                return Task::none();
            }
        };
        // The person opened it meanwhile, and it is looked through first.
        if let Some(why) = self.unready(What::Update, std::slice::from_ref(&folder)) {
            let end = work.2.get_or_insert_with(|| Instant::now() + PATIENCE);
            if Instant::now() >= *end {
                self.answer(call, Err(busy(&why)));
                return Task::none();
            }
            let call = call.clone();
            self.jobs.changing.push((call.clone(), folder.clone()));
            return Task::perform(
                async { tokio::time::sleep(Duration::from_millis(200)).await },
                move |()| {
                    let revision = Ok(revision.clone());
                    Message::Revised(call.clone(), folder.clone(), work.clone(), revision)
                },
            );
        }
        let outcome = if let Some(editor) = self.opened(&folder) {
            let (before, after, notes) = &*revision;
            (editor.project.edit == *before).then(|| {
                editor.change_by_agent(after.clone());
                let answer = see::brief(&editor.project, Some(before.length()), notes);
                (editor.written(), answer)
            })
        } else {
            match commit(&folder, &revision) {
                Some(outcome) => {
                    self.answer(call, outcome);
                    return self.relist();
                }
                None => None,
            }
        };
        match outcome {
            Some((written, answer)) => {
                self.jobs.waits.retain(|wait| wait.call != *call);
                self.wait(call, Awaited::Written(written, answer), PATIENCE);
            }
            None if work.1 > 0 => {
                work.1 -= 1;
                return self.change(call, folder, work);
            }
            None => self.answer(call, Err(change::changed_meanwhile())),
        }
        Task::none()
    }

    /// Goes on with an improvement once the captions are written.
    pub fn listened(
        &mut self,
        call: &CallRef,
        folder: PathBuf,
        improve: Improve,
        heard: Result<Option<Vec<Caption>>, String>,
    ) -> Task<Message> {
        let done = heard.as_ref().map(|_| ()).map_err(Clone::clone);
        self.jobs.captions = Some((folder.clone(), Some(done)));
        if let Some(editor) = self.opened(&folder) {
            editor.listening = None;
        }
        if self.jobs.cancelled.contains(call) {
            self.answer(call, Err(CenterFailure::new("cancelled", "")));
            return Task::none();
        }
        let heard = heard.transpose();
        let tries = improve.tries();
        let work: Arc<Doing> =
            Arc::new(move |project, activity| improve.apply(project, activity, heard.as_ref()));
        self.change(call, folder, Work(work, tries, None))
    }

    /// Goes on with a file once the person has chosen one.
    pub fn brought(
        &mut self,
        call: &CallRef,
        folder: PathBuf,
        bring: Bringing,
        brought: Brought,
    ) -> Task<Message> {
        let outcome = match brought {
            _ if self.jobs.cancelled.contains(call) => Err(CenterFailure::new("cancelled", "")),
            Ok(Some(Chosen::Path(from))) => {
                let copy = bring_in(bring.kind, from, folder.clone());
                return brings(call, folder, bring, copy);
            }
            Ok(Some(Chosen::Video(answer))) => Ok(answer),
            Ok(Some(Chosen::File(file, label))) => {
                let file = looks::name_of(&file);
                let work: Arc<Doing> =
                    Arc::new(move |project, _| use_file(&bring, &file, &label, project));
                return self.change(call, folder, Work(work, change::TRIES, None));
            }
            Ok(None) => Err(CenterFailure::new(
                "declined",
                "the person did not choose a file",
            )),
            Err(why) => Err(CenterFailure::new("unusable_file", why)),
        };
        self.answer(call, outcome);
        self.relist()
    }

    fn free(&self) -> Result<(), CenterFailure> {
        if self.capture.is_some() || self.asking {
            Err(busy("Studio is recording; use stop_recording first"))
        } else if matches!(self.export, Some(Export::Running(_))) {
            Err(busy("the person is exporting a video; try again later"))
        } else {
            Ok(())
        }
    }

    pub fn agent_exported(&mut self, state: Export) {
        if matches!(state, Export::Failed(_))
            && self.jobs.cancel.load(std::sync::atomic::Ordering::Relaxed)
        {
            self.jobs.export = None;
        } else if let Some((_, export)) = &mut self.jobs.export {
            *export = state;
        }
    }

    fn exported_file(&self) -> Option<Value> {
        let (folder, export) = self.jobs.export.as_ref()?;
        let (Export::Done(file, _) | Export::Partial(file, _)) = export else {
            return None;
        };
        let mut answer = json!({
            "recording": id(folder),
            "file": file,
            "bytes": file.metadata().map_or(0, |file| file.len()),
        });
        if let Export::Partial(_, why) = export {
            answer["note"] = json!(tr(why));
        }
        Some(answer)
    }

    fn report(&self) -> Value {
        let captions = self.jobs.captions.as_ref().map(|(folder, done)| {
            let (state, note) = match done {
                None => ("running", ""),
                Some(Ok(())) => ("done", ""),
                Some(Err(why)) => ("failed", why.as_str()),
            };
            json!({"recording": id(folder), "state": state, "note": note})
        });
        let export = self.jobs.export.as_ref().map(|(folder, export)| {
            let (state, note) = match export {
                Export::Running(part) => {
                    let percent = (part * 100.) as u32;
                    return json!({"recording": id(folder), "state": "running", "percent": percent});
                }
                Export::Done(..) | Export::Partial(..) => {
                    let mut answer = self.exported_file().unwrap_or_default();
                    answer["state"] = json!("done");
                    return answer;
                }
                Export::Failed(why) => ("failed", tr(why)),
            };
            json!({"recording": id(folder), "state": state, "note": note})
        });
        let recorder = match &self.capture {
            None if self.asking || self.jobs.voice => "asking the person",
            None => "idle",
            Some(Capture::Counting(..) | Capture::Preparing) => "starting",
            Some(Capture::Running(_)) if self.status.paused => "paused",
            Some(Capture::Running(_)) => "recording",
            Some(Capture::Saving) => "saving",
        };
        let mut recorder = json!({"state": recorder});
        if let Some(Capture::Running(running)) = &self.capture {
            recorder["seconds"] = json!(round(running.status(self.status).length));
            recorder["recording"] = json!(id(&running.folder));
            recorder["clicks"] = json!(running.knows_clicks());
        } else if let Some((_, why)) = &self.jobs.trouble {
            recorder["note"] = json!(why);
        }
        let open = self.editor.as_ref().map(|editor| {
            let mut open = json!({"recording": id(&editor.project.folder)});
            if let Some(percent) = editor.analysis {
                open["looked_through_percent"] = json!(percent);
            }
            open
        });
        let recordings: Vec<Value> = newest(self.folder())
            .iter()
            .filter_map(|folder| Project::open(folder).ok())
            .filter(|project| {
                project.recording.source == SourceKind::Picture || project.recording.duration > 0.
            })
            .take(8)
            .map(|project| {
                let mut one = json!({
                    "recording": id(&project.folder),
                    "kind": project.recording.source,
                    "video_seconds": round(project.edit.length()),
                });
                if project.edit.name != id(&project.folder) {
                    one["name"] = json!(project.edit.name);
                }
                one
            })
            .collect();
        json!({
            "recorder": recorder,
            "open": open,
            "newest": recordings,
            "captions": captions,
            "export": export,
        })
    }
}

fn known_or_read(
    open: Option<Project>,
    activity: Option<Arc<Activity>>,
    folder: &Path,
) -> Result<(Project, Arc<Activity>), CenterFailure> {
    let Some(project) = open else {
        let (project, activity) = prepare(folder)?;
        return Ok((project, Arc::new(activity)));
    };
    let activity = activity
        .or_else(|| Activity::known(&project).map(Arc::new))
        .unwrap_or_default();
    Ok((project, activity))
}

/// What became of a file the person chose.
#[derive(Clone, Debug)]
pub enum Chosen {
    /// Nothing was done with it yet.
    Path(PathBuf),
    /// Where it was copied to and what it is called.
    File(PathBuf, String),
    /// A recording of its own, and what to say about it.
    Video(Value),
}

/// None if the person chose nothing.
pub type Brought = Result<Option<Chosen>, String>;

fn brings(
    call: &CallRef,
    folder: PathBuf,
    bring: Bringing,
    work: impl Future<Output = Brought> + Send + 'static,
) -> Task<Message> {
    let call = call.clone();
    Task::perform(work, move |brought| {
        let brought = Box::new((bring.clone(), brought));
        Message::Brought(call.clone(), folder.clone(), brought)
    })
}

fn choose(kind: Kind) -> impl Future<Output = Brought> {
    use ashpd::desktop::file_chooser::FileFilter;
    let pictures = || {
        FileFilter::new("PNG, JPEG")
            .mimetype("image/png")
            .mimetype("image/jpeg")
    };
    let (title, filter) = match kind {
        Kind::Picture | Kind::Background => ("background-choose", pictures()),
        Kind::Music => (
            "music-choose",
            FileFilter::new("MP3, Ogg, FLAC, WAV").mimetype("audio/*"),
        ),
        Kind::Voice => (
            "voice-choose",
            FileFilter::new("MP3, Ogg, FLAC, WAV").mimetype("audio/*"),
        ),
        Kind::Video => (
            "open-video-title",
            FileFilter::new("MP4, MOV, WebM, MKV").mimetype("video/*"),
        ),
    };
    // Only the window's own thread knows the language.
    let title = tr(title);
    async move {
        let chosen = looks::ask(title, filter).await;
        chosen
            .map(|chosen| chosen.map(Chosen::Path))
            .map_err(|error| error.to_string())
    }
}

async fn bring_in(kind: Kind, from: PathBuf, into: PathBuf) -> Brought {
    tokio::task::spawn_blocking(move || {
        let label = id(&from);
        let made = match kind {
            Kind::Picture => looks::copy_picture(&from, &into),
            Kind::Background => looks::copy(&from, &into),
            Kind::Music => looks::copy_music(&from, &into),
            Kind::Voice => sound::copy_voice(&from, &into),
            Kind::Video => {
                let made = library::import_video(&from, &into);
                let made = made.map_err(|error| error.to_string())?;
                let (project, _) = prepare(&made).map_err(|failure| failure.message)?;
                return Ok(Some(Chosen::Video(see::brief(&project, None, &[]))));
            }
        };
        made.map(|made| Some(Chosen::File(made, label)))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Recording;

    #[test]
    fn an_agent_changes_only_what_it_names_and_goes_back_step_by_step() {
        let library = tempfile::tempdir().unwrap();
        let recording = Recording {
            version: 1,
            created: 0,
            source: SourceKind::Window,
            width: 100,
            height: 50,
            scale: 1.,
            duration: 20.,
            media: None,
        };
        let edit = Edit::new("x".into(), &recording);
        let path = library.path().join("x.studio");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(project::SCREEN), []).unwrap();
        project::write(&path.join(project::RECORDING), &recording).unwrap();
        project::write(&path.join(project::EDIT), &edit).unwrap();
        // Known already, so nothing has to be read from a video.
        project::write(
            &path.join("activity.json"),
            &json!({"version": activity::VERSION, "typing": [], "scrolls": [], "opened": [], "pages": [], "layouts": []}),
        )
        .unwrap();
        let made = |work: &dyn Fn(&Project, &Activity) -> Changed| {
            let (project, activity) = prepare(&path)?;
            let (edit, notes) = work(&project, &activity)?;
            commit(&path, &(project.edit, edit, notes)).expect("nobody else changes it")
        };
        let change = |value: Value| {
            let update: Update = parse(value)?;
            made(&|project, activity| update.apply(project, activity))
        };
        let now = || Project::open(&path).unwrap().edit;

        change(
            json!({"times": "recording", "cut": [[4, 6]], "opening_title": "Hello",
            "style": {"shape": "tall", "camera": {"round": false}}}),
        )
        .unwrap();
        let first = now();
        assert_eq!(first.style.shape, project::Shape::Tall);
        assert!(!first.style.camera.round && first.style.camera.visible);
        assert_eq!(
            (first.texts[0].text.as_str(), first.hold(0)),
            ("Hello", Some(0))
        );

        // The video runs 1.4 seconds late behind the title and jumps at the cut.
        let title = first.clips[0].length() - first.clips[0].end;
        change(json!({"times": "video", "zooms": [{"start": 1. + title, "end": 6. + title}]}))
            .unwrap();
        let zoom = now().zooms[0];
        assert!(
            (zoom.start - 1.).abs() < 0.01 && (zoom.end - 8.).abs() < 0.01,
            "{zoom:?}"
        );
        change(json!({"times": "recording", "restore": [[4, 6]]})).unwrap();
        assert!(now().shows(5.));

        for (wrong, says) in [
            (json!({"cut": [[1, 2]]}), "times"),
            (
                json!({"times": "video", "cut": [[5, 2]]}),
                "after the start",
            ),
            (
                json!({"times": "recording", "zooms": [{"start": 1, "end": 40}]}),
                "20.00",
            ),
            (json!({"style": {"color": 1}}), "background"),
            (
                json!({"style": {"background": {"kind": "picture", "file": "../y.png", "blur": 0}}}),
                "not in the recording",
            ),
            (json!({"cuts": []}), "restore"),
        ] {
            let failure = change(wrong).unwrap_err();
            assert_eq!(failure.code, "invalid_arguments");
            assert!(failure.message.contains(says), "{}", failure.message);
        }
        assert!(find(library.path(), "../x").is_err() && find(library.path(), "x").is_ok());

        let improve: Improve = parse(json!({"make": [], "cut_from": 10, "cut_to": 12})).unwrap();
        made(&|project, activity| improve.apply(project, activity, None)).unwrap();
        assert!(!now().shows(10.) && now().shows(12.));

        // A change made from an older edit is not written over a newer one.
        let mut late = first.clone();
        late.name = "late".into();
        assert!(commit(&path, &(first.clone(), late, Vec::new())).is_none());

        undo_closed(&path).unwrap();
        undo_closed(&path).unwrap();
        undo_closed(&path).unwrap();
        assert_eq!(now(), first);
        undo_closed(&path).unwrap();
        assert_eq!(now(), edit);
        assert!(undo_closed(&path).is_err());
        let _ = registry();
    }
}
