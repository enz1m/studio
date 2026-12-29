//! What agents may do here, through the desktop's MCP center.
//!
//! Every change goes the way a change by hand goes and can be undone. Starting
//! a recording only opens the desktop's own question what to share.

use crate::activity::{self, Activity};
use crate::app::{APP_ID, Capture, Export, Message, Studio};
use crate::captions::{self, Silence};
use crate::export::{self, Format, Settings};
use crate::pointer::Track;
use crate::project::{self, Caption, Edit, Project, SourceKind, Text};
use crate::scene::Plan;
use crate::still::Hurry;
use crate::{library, record, still, zoom};
use enzui_agent::center::{
    AppFunction, AppFunctionRegistry, AppMetadata, CallRef, CenterCall, CenterFailure, CenterHost,
    CenterOutcome, CenterProvision, CenterTurn, ConnectorEvent, ConsentScope, FunctionRisk,
    FunctionSpec, object_schema,
};
use iced::{Subscription, Task};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

// Pixels of the shorter side of a picture an agent looks at.
const LOOK: u32 = 540;

#[derive(Debug)]
pub enum Call {
    List,
    Read(Named),
    Look(Looking),
    Edit(Box<Changes>),
    Undo(Named),
    Caption(Named),
    Export(Exporting),
    Status,
    Show(Named),
    Record,
    Stop,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Named {
    recording: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Looking {
    recording: String,
    at: Option<f64>,
    video_at: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exporting {
    recording: String,
    #[serde(default = "full_hd")]
    size: u32,
    #[serde(default = "smooth")]
    rate: u32,
    #[serde(default)]
    format: Format,
    #[serde(default)]
    caption_file: bool,
}

fn full_hd() -> u32 {
    1080
}

fn smooth() -> u32 {
    60
}

#[derive(Debug, Deserialize)]
pub struct Changes {
    recording: String,
    opening_title: Option<String>,
    closing_title: Option<String>,
    #[serde(default)]
    automatic_zooms: bool,
    still_parts: Option<StillParts>,
    typing: Option<Typing>,
    #[serde(flatten)]
    parts: Map<String, Value>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StillParts {
    Shorten,
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Typing {
    Hurry,
    Keep,
}

/// What an agent started and may ask about.
#[derive(Default)]
pub struct Jobs {
    captions: Option<(PathBuf, Option<Result<(), Silence>>)>,
    export: Option<(PathBuf, Export)>,
    cancel: Arc<AtomicBool>,
}

impl Jobs {
    pub fn busy(&self) -> bool {
        matches!(self.captions, Some((_, None)))
            || matches!(self.export, Some((_, Export::Running(_))))
    }

    pub fn cancel(&self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn seconds(what: &str) -> Value {
    json!({"type": "number", "minimum": 0, "description": what})
}

fn list_of(properties: Value, required: &[&str], most: u32) -> Value {
    json!({"type": "array", "maxItems": most, "items": object_schema(properties, required)})
}

fn changes_schema() -> Value {
    let (start, end) = (seconds("Recording seconds."), seconds("Recording seconds."));
    let color = json!({"type": "array", "minItems": 3, "maxItems": 3, "items": {"type": "integer", "minimum": 0, "maximum": 255}});
    let looks = json!({"type": "string", "enum": ["plain", "box", "title"]});
    let part = json!({"type": "number", "minimum": 0, "maximum": 1});
    object_schema(
        json!({
            "recording": {"type": "string", "maxLength": 255},
            "name": {"type": "string", "minLength": 1, "maxLength": 200},
            "clips": {"description": "The parts of the recording that stay, in order. Leave a stretch out to cut it.",
                "type": "array", "minItems": 1, "maxItems": 500,
                "items": object_schema(json!({"start": start, "end": end,
                    "speed": {"type": "number", "minimum": 0.02, "maximum": 16},
                    "still": {"type": "boolean"}}), &["start", "end"])},
            "zooms": list_of(json!({"start": start, "end": end,
                "scale": {"type": "number", "minimum": 1, "maximum": 4, "description": "1.6 to 2.2 suits most places."},
                "focus": {"type": "object", "description": "{\"at\":\"pointer\"} follows the pointer; {\"at\":\"point\",\"x\":0.5,\"y\":0.5} stays there, as fractions of the picture."},
                "pace": {"type": "string", "enum": ["slow", "normal", "fast"], "description": "How fast the camera goes there and back."},
                "automatic": {"type": "boolean"}}), &["start", "end", "scale"], 500),
            "texts": list_of(json!({"start": start, "end": end,
                "text": {"type": "string", "maxLength": 500},
                "place": {"type": "array", "minItems": 2, "maxItems": 2, "items": part, "description": "The middle of the text as fractions of the video."},
                "size": {"type": "number", "minimum": 16, "maximum": 300, "description": "Thousandths of the shorter side; 56 is usual."},
                "look": looks,
                "motion": {"type": "string", "enum": ["none", "fade", "rise", "pop", "type"]}}), &["start", "end", "text"], 200),
            "captions": list_of(json!({"start": start, "end": end, "text": {"type": "string", "maxLength": 500}}), &["start", "end", "text"], 5000),
            "signs": list_of(json!({"start": start, "end": end,
                "kind": {"type": "string", "enum": ["arrow", "spotlight", "blur", "magnifier"], "description": "Blur makes what is in it unreadable."},
                "from": {"type": "array", "minItems": 2, "maxItems": 2, "items": part, "description": "The tail of an arrow or one corner, as fractions of the recorded picture."},
                "to": {"type": "array", "minItems": 2, "maxItems": 2, "items": part, "description": "The tip or the other corner."}}), &["start", "end", "kind", "from", "to"], 200),
            "music": {"type": ["object", "null"], "description": "Music made by Studio that gets quieter under speech: {\"tune\":\"calm\",\"volume\":1}. `tune` is calm, bright or steady."},
            "marks": {"type": "array", "maxItems": 1000, "items": seconds("A click to show, in recording seconds.")},
            "voice": {"type": "number", "minimum": 0, "maximum": 2, "description": "Loudness of the microphone."},
            "sound": {"type": "number", "minimum": 0, "maximum": 2, "description": "Loudness of the computer's sound."},
            "clean": {"type": "boolean", "description": "Take noise out of the microphone."},
            "style": {"type": "object", "description": "Only what changes; read_recording shows every field. `shape` is wide, tall, square or original. `frame` is what is drawn around the picture: none or device.",
                "properties": {"shape": {"type": "string", "enum": ["wide", "tall", "square", "original"]},
                    "frame": {"type": "string", "enum": ["none", "device"]},
                    "background": {"type": "object", "description": "{\"kind\":\"none\"}, {\"kind\":\"color\",\"color\":[r,g,b]} or {\"kind\":\"gradient\",\"colors\":[[r,g,b],[r,g,b],[r,g,b]],\"angle\":35}; \"waves\" takes the same as \"gradient\"",
                        "properties": {"color": color}}}},
            "opening_title": {"type": "string", "maxLength": 200, "description": "Shown large before the video begins; empty takes it away."},
            "closing_title": {"type": "string", "maxLength": 200, "description": "Shown large at the end; empty takes it away."},
            "automatic_zooms": {"type": "boolean", "description": "Make the app's own zooms again; zooms made by hand stay."},
            "still_parts": {"type": "string", "enum": ["shorten", "keep"], "description": "Hurry through parts in which nothing happens, or play them as recorded."},
            "typing": {"type": "string", "enum": ["hurry", "keep"], "description": "Hurry through typing in silence, or play it as recorded."}
        }),
        &["recording"],
    )
}

/// The registry in English, whatever the desktop speaks: it is part of the package.
#[must_use]
pub fn registry() -> AppFunctionRegistry<Call> {
    let named = || {
        object_schema(
            json!({"recording": {"type": "string", "maxLength": 255, "description": "As list_recordings names it."}}),
            &["recording"],
        )
    };
    let nothing = || object_schema(json!({}), &[]);
    let edited = || {
        object_schema(
            json!({"recording": {"type": "string"}, "video_seconds": {"type": "number"},
                "edit": {"type": "object"}}),
            &["recording", "video_seconds", "edit"],
        )
    };
    let state = || {
        object_schema(
            json!({"state": {"type": "string"}, "note": {"type": "string"}}),
            &["state", "note"],
        )
    };
    let spec = |id: &str, title: &str, text: &str, input: Value, output: Value, risk| {
        let consent = vec![ConsentScope::Once, ConsentScope::Session];
        FunctionSpec::new(id, title, text, input, output, risk, consent)
    };
    let (reads, changes) = (FunctionRisk::SensitiveRead, FunctionRisk::Mutating);
    let functions = [
        AppFunction::new(
            spec(
                "list_recordings",
                "List recordings",
                "The recordings and screenshots in Studio, newest first.",
                nothing(),
                object_schema(
                    json!({"recordings": list_of(json!({
                        "recording": {"type": "string"}, "name": {"type": "string"},
                        "kind": {"type": "string", "enum": ["screen", "window", "picture"]},
                        "created": {"type": "string"}, "video_seconds": {"type": "number"}}),
                        &["recording", "name", "kind", "created", "video_seconds"], 1000)}),
                    &["recordings"],
                ),
                reads,
            ),
            |_| Call::List,
        ),
        AppFunction::typed(
            spec(
                "read_recording",
                "Read a recording",
                "The whole edit of a recording, and what happens in it and when: clicks, typing, \
                 scrolling, things that open, pages that change. Times are seconds of the \
                 recording, before cuts and speed. Areas are left, top, right, bottom as \
                 fractions of the picture.",
                named(),
                object_schema(
                    json!({"recording": {"type": "string"}, "kind": {"type": "string"},
                        "recorded_seconds": {"type": "number"}, "video_seconds": {"type": "number"},
                        "size": {"type": "array", "items": {"type": "integer"}},
                        "has": {"type": "object"}, "events": {"type": "object"},
                        "edit": {"type": "object"}}),
                    &[
                        "recording",
                        "kind",
                        "recorded_seconds",
                        "video_seconds",
                        "size",
                        "has",
                        "events",
                        "edit",
                    ],
                ),
                reads,
            )
            .max_result_bytes(512 * 1024),
            Call::Read,
        ),
        AppFunction::typed(
            spec(
                "look_at",
                "Look at a moment",
                "One picture of the finished video with zooms, texts and background. Give `at` in \
                 seconds of the recording or `video_at` in seconds of the finished video.",
                object_schema(
                    json!({"recording": {"type": "string", "maxLength": 255},
                        "at": seconds("Recording seconds."),
                        "video_at": seconds("Seconds of the finished video.")}),
                    &["recording"],
                ),
                object_schema(
                    json!({"mime_type": {"type": "string"}, "data": {"type": "string"},
                        "at": {"type": "number"}, "video_at": {"type": "number"}}),
                    &["mime_type", "data", "at", "video_at"],
                ),
                reads,
            )
            .max_result_bytes(512 * 1024),
            Call::Look,
        ),
        AppFunction::typed(
            spec(
                "edit_recording",
                "Edit a recording",
                "Changes cuts, speed, zooms, texts, captions, sound and look. A list you give \
                 replaces the whole list; what you leave out stays. Times are seconds of the \
                 recording. The recorded files never change, and the person can undo it.",
                changes_schema(),
                edited(),
                changes,
            )
            .max_result_bytes(512 * 1024),
            |changes| Call::Edit(Box::new(changes)),
        ),
        AppFunction::typed(
            spec(
                "undo_edits",
                "Undo edits",
                "Takes back what agents changed in a recording since the person last had it open. \
                 In a recording that is open, takes back the last change by an agent.",
                named(),
                edited(),
                changes,
            )
            .max_result_bytes(512 * 1024),
            Call::Undo,
        ),
        AppFunction::typed(
            spec(
                "write_captions",
                "Write captions",
                "Listens to the microphone of a recording on this computer and writes captions. \
                 Replaces the captions that are there. Ask status until it is done.",
                named(),
                state(),
                changes,
            ),
            Call::Caption,
        ),
        AppFunction::typed(
            spec(
                "export_video",
                "Export a video",
                "Writes the finished video, or the picture of a screenshot, to the person's \
                 Videos folder on this computer. Ask status until it is done.",
                object_schema(
                    json!({"recording": {"type": "string", "maxLength": 255},
                        "size": {"type": "integer", "enum": [480, 720, 1080, 1440, 2160], "description": "Pixels of the shorter side."},
                        "rate": {"type": "integer", "enum": [15, 30, 60]},
                        "format": {"type": "string", "enum": ["mp4", "webm", "gif", "prores"], "description": "A gif has no sound; 480 at 15 suits it."},
                        "caption_file": {"type": "boolean", "description": "Write the captions as an .srt file too."}}),
                    &["recording"],
                ),
                state(),
                changes,
            ),
            Call::Export,
        ),
        AppFunction::new(
            spec(
                "status",
                "What Studio is doing",
                "Whether something is being recorded, and how captions and exports that agents \
                 started are going.",
                nothing(),
                object_schema(
                    json!({"recorder": {"type": "string", "enum": ["idle", "asking", "starting", "recording", "paused", "saving"]},
                        "recorded_seconds": {"type": "number"},
                        "last_recording": {"type": ["string", "null"]},
                        "captions": {"type": ["object", "null"]},
                        "export": {"type": ["object", "null"]}}),
                    &[
                        "recorder",
                        "recorded_seconds",
                        "last_recording",
                        "captions",
                        "export",
                    ],
                ),
                reads,
            ),
            |_| Call::Status,
        ),
        AppFunction::typed(
            spec(
                "open_recording",
                "Open a recording",
                "Shows a recording to the person in Studio's window.",
                named(),
                state(),
                changes,
            ),
            Call::Show,
        ),
        AppFunction::new(
            spec(
                "start_recording",
                "Start a recording",
                "Opens the desktop's question what to share. Only the person can answer it, and \
                 nothing is recorded before. Microphone, sound and camera stay as the person \
                 last set them.",
                nothing(),
                state(),
                changes,
            ),
            |_| Call::Record,
        ),
        AppFunction::new(
            spec(
                "stop_recording",
                "Stop recording",
                "Ends the recording and keeps it. Status names it once it is saved.",
                nothing(),
                state(),
                changes,
            ),
            |_| Call::Stop,
        ),
    ];
    AppFunctionRegistry::from_functions(
        functions
            .into_iter()
            .map(|function| function.expect("a valid function")),
    )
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

fn id(folder: &Path) -> String {
    project::name_of(folder)
}

// A name from outside never leads out of the library.
fn find(library: &Path, id: &str) -> Result<PathBuf, CenterFailure> {
    let plain = !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\0']);
    let folder = library.join(format!("{id}.{}", project::EXTENSION));
    if plain && folder.join(project::RECORDING).is_file() {
        Ok(folder)
    } else {
        Err(CenterFailure::new(
            "not_found",
            "there is no such recording",
        ))
    }
}

fn prepare(folder: &Path) -> Result<(Project, Activity), CenterFailure> {
    let mut project = Project::open(folder).map_err(failed)?;
    if project.recording.source == SourceKind::Picture {
        return Ok((project, Activity::default()));
    }
    if project.recording.duration <= 0. {
        return Err(busy("the recording is not finished"));
    }
    let activity = Activity::known(&project).unwrap_or_else(|| activity::look(&project).0);
    if !folder.join(project::EDIT).exists() {
        project.edit = record::first_edit(&project, &activity);
        project.save().map_err(failed)?;
    }
    Ok((project, activity))
}

fn list(library: &Path) -> CenterOutcome {
    let recordings: Vec<Value> = library::projects(library)
        .into_iter()
        .map(|project| {
            let created = jiff::Timestamp::from_second(project.recording.created);
            json!({
                "recording": id(&project.folder),
                "name": project.edit.name,
                "kind": project.recording.source,
                "created": created.map(|time| time.to_string()).unwrap_or_default(),
                "video_seconds": round(project.edit.length()),
            })
        })
        .take(1000)
        .collect();
    Ok(json!({ "recordings": recordings }))
}

fn round(value: f64) -> f64 {
    (value * 1000.).round() / 1000.
}

fn read(folder: &Path, open: Option<Edit>) -> CenterOutcome {
    let (mut project, activity) = prepare(folder)?;
    if let Some(edit) = open {
        project.edit = edit;
    }
    let track = Track::of(&project);
    let Project {
        recording, edit, ..
    } = &project;
    let size = [f64::from(recording.width), f64::from(recording.height)];
    let clicks: Vec<Value> = track
        .presses
        .iter()
        .map(|&t| {
            let after = track.moves.partition_point(|sample| sample.t <= t);
            let place = track.moves.get(after.saturating_sub(1));
            json!({
                "at": round(t),
                "x": place.map(|sample| round(sample.x / size[0])),
                "y": place.map(|sample| round(sample.y / size[1])),
            })
        })
        .collect();
    let deeds = |deeds: &[activity::Deed]| -> Vec<Value> {
        let area = |area: &activity::Area| area.0.map(round);
        deeds
            .iter()
            .map(|deed| json!({"start": round(deed.start), "end": round(deed.end), "area": area(&deed.area)}))
            .collect()
    };
    let has = |file: &str| folder.join(file).exists();
    Ok(json!({
        "recording": id(folder),
        "kind": recording.source,
        "recorded_seconds": round(recording.duration),
        "video_seconds": round(edit.length()),
        "size": [recording.width, recording.height],
        "has": {
            "microphone": has(project::MICROPHONE),
            "sound": has(project::SOUND),
            "camera": has(project::CAMERA),
        },
        "events": {
            "clicks": clicks,
            "typing": deeds(&activity.typing),
            "scrolls": deeds(&activity.scrolls),
            "opened": deeds(&activity.opened),
            "pages": deeds(&activity.pages),
        },
        "edit": edit,
    }))
}

fn look(project: &Project, looking: &Looking) -> CenterOutcome {
    use base64::Engine as _;
    let edit = &project.edit;
    let video_at = match (looking.at, looking.video_at) {
        (Some(at), None) => edit.video_time(at),
        (None, Some(at)) => at,
        _ => return Err(wrong("give either `at` or `video_at`")),
    };
    // The last frame still shows something.
    let video_at = video_at.clamp(0., (edit.length() - 0.02).max(0.));
    let image = library::still(project, video_at, LOOK).map_err(failed)?;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 82)
        .encode_image(&image.to_rgb8())
        .map_err(failed)?;
    Ok(json!({
        "mime_type": "image/jpeg",
        "data": base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
        "at": round(edit.source_time(video_at)),
        "video_at": round(video_at),
    }))
}

fn edited(project: &Project) -> Value {
    json!({
        "recording": id(&project.folder),
        "video_seconds": round(project.edit.length()),
        "edit": project.edit,
    })
}

// Lays given parts over what is there; objects keep what is not given.
fn lay_over(old: &mut Value, new: Value) {
    match (old, new) {
        (Value::Object(old), Value::Object(new)) if !new.contains_key("kind") => {
            for (key, value) in new {
                lay_over(old.entry(key).or_insert(Value::Null), value);
            }
        }
        (old, new) => *old = new,
    }
}

impl Changes {
    fn apply(self, project: &Project, activity: &Activity) -> Result<Edit, CenterFailure> {
        const PARTS: [&str; 12] = [
            "signs", "music", "name", "clips", "zooms", "texts", "captions", "marks", "voice",
            "sound", "clean", "style",
        ];
        if let Some(other) = self.parts.keys().find(|key| !PARTS.contains(&key.as_str())) {
            return Err(wrong(format!("there is no `{other}`")));
        }
        let recording = &project.recording;
        let mut whole = serde_json::to_value(&project.edit).map_err(failed)?;
        lay_over(&mut whole, Value::Object(self.parts));
        let mut edit: Edit =
            serde_json::from_value(whole).map_err(|error| wrong(error.to_string()))?;
        edit.check(&project.folder, recording).map_err(wrong)?;
        for (words, closing) in [(self.opening_title, false), (self.closing_title, true)] {
            let Some(words) = words else {
                continue;
            };
            match edit.title(closing) {
                _ if recording.source == SourceKind::Picture => {
                    return Err(wrong("a screenshot has no title"));
                }
                Some(i) if words.trim().is_empty() => edit.remove_text(i),
                Some(i) => edit.texts[i].text = words,
                None if words.trim().is_empty() => {}
                None if closing => edit.close_with(Text::title(words)),
                None => edit.open_with(Text::title(words)),
            }
        }
        let track = Track::of(project);
        let mut shown = project.clone();
        if self.still_parts.is_some() || self.typing.is_some() {
            let old = Hurry::of(&edit);
            let hurry = Hurry {
                still: self
                    .still_parts
                    .map_or(old.still, |parts| matches!(parts, StillParts::Shorten)),
                typing: self
                    .typing
                    .map_or(old.typing, |typing| typing == Typing::Hurry),
            };
            shown.edit = edit.clone();
            let plan = Plan::new(shown.clone(), track.clone());
            let busy = still::busy(project, &track, plan.path(), plan.clicks());
            still::arrange(&mut edit, hurry, &busy, recording.duration);
        }
        let old = &project.edit;
        let fits = |edit: &Edit| (edit.style.shape, edit.style.fill, Hurry::of(edit));
        let stale = fits(old) != fits(&edit) && edit.zooms.iter().any(|zoom| zoom.automatic);
        if (self.automatic_zooms || stale) && recording.source != SourceKind::Picture {
            shown.edit = edit.clone();
            let plan = Plan::new(shown, track.clone());
            zoom::renew(&mut edit, recording, &track, plan.path(), activity);
        }
        Ok(edit)
    }
}

static CHANGING: Mutex<()> = Mutex::new(());

// Changes a recording that is not open and keeps what it was before.
fn change_closed(
    folder: &Path,
    change: impl FnOnce(&Project, &Activity) -> Result<Edit, CenterFailure>,
) -> CenterOutcome {
    let _one = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut project, activity) = prepare(folder)?;
    let edit = change(&project, &activity)?;
    let before = folder.join(project::BEFORE);
    if edit != project.edit && !before.exists() {
        project::write(&before, &project.edit).map_err(failed)?;
    }
    project.edit = edit;
    project.save().map_err(failed)?;
    Ok(edited(&project))
}

fn undo_closed(folder: &Path) -> CenterOutcome {
    let _one = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut project = Project::open(folder).map_err(failed)?;
    project.edit = project.before().ok_or_else(nothing_to_undo)?;
    project.save().map_err(failed)?;
    std::fs::remove_file(folder.join(project::BEFORE)).map_err(failed)?;
    Ok(edited(&project))
}

fn nothing_to_undo() -> CenterFailure {
    CenterFailure::new("nothing_to_undo", "no agent changed this recording")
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
        self.calls.retain(|call| {
            !update
                .ended
                .iter()
                .any(|ended| ended.call == call.reference())
        });
        let CenterTurn::Call(call, request) = update.turn else {
            return Task::none();
        };
        let reference = call.reference();
        self.calls.push(call);
        self.serve(request, reference)
    }

    /// Lets go of calls nobody waits for any longer.
    pub fn expire(&mut self) {
        if let Some(host) = &mut self.center {
            let ended = host.poll_ended();
            self.calls
                .retain(|call| !ended.iter().any(|ended| ended.call == call.reference()));
        }
    }

    pub fn answer(&mut self, reference: &CallRef, outcome: CenterOutcome) {
        let place = self
            .calls
            .iter()
            .position(|call| call.reference() == *reference);
        if let (Some(place), Some(host)) = (place, &mut self.center) {
            let call: CenterCall = self.calls.remove(place);
            host.answer(call, outcome);
        }
    }

    fn serve(&mut self, request: Call, call: CallRef) -> Task<Message> {
        let (task, outcome) = match self.begin(request, &call) {
            Ok((task, outcome)) => (task, outcome.map(Ok)),
            Err(failure) => (Task::none(), Some(Err(failure))),
        };
        if let Some(outcome) = outcome {
            self.answer(&call, outcome);
        }
        task
    }

    fn begin(
        &mut self,
        request: Call,
        call: &CallRef,
    ) -> Result<(Task<Message>, Option<Value>), CenterFailure> {
        let library = self.folder().to_owned();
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
        match request {
            Call::List => later(Box::new(move || list(&library))),
            Call::Read(named) => {
                let folder = find(&library, &named.recording)?;
                let open = self.opened(&folder);
                let edit = open.map(|editor| editor.project.edit.clone());
                later(Box::new(move || read(&folder, edit)))
            }
            Call::Look(looking) => {
                let folder = find(&library, &looking.recording)?;
                let open = self.opened(&folder).map(|editor| editor.project.clone());
                later(Box::new(move || {
                    let project = open.map_or_else(|| Ok(prepare(&folder)?.0), Ok)?;
                    look(&project, &looking)
                }))
            }
            Call::Edit(changes) => {
                let folder = find(&library, &changes.recording)?;
                let Some(editor) = self.opened(&folder) else {
                    return later(Box::new(move || {
                        change_closed(&folder, |project, activity| {
                            changes.apply(project, activity)
                        })
                    }));
                };
                let project = editor.project.clone();
                let activity = editor.activity();
                let call = call.clone();
                let task = Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            let activity = activity
                                .or_else(|| Activity::known(&project).map(Arc::new))
                                .unwrap_or_default();
                            let edit = changes.apply(&project, &activity)?;
                            Ok((project.edit, edit))
                        })
                        .await
                        .unwrap_or_else(|error| Err(failed(error)))
                    },
                    move |edits| {
                        Message::Revised(call.clone(), folder.clone(), edits.map(Box::new))
                    },
                );
                Ok((task, None))
            }
            Call::Undo(named) => {
                let folder = find(&library, &named.recording)?;
                if let Some(editor) = self.opened(&folder) {
                    if !editor.undo_agent() {
                        return Err(nothing_to_undo());
                    }
                    let answer = edited(&editor.project);
                    return Ok((Task::done(Message::Settle), Some(answer)));
                }
                later(Box::new(move || undo_closed(&folder)))
            }
            Call::Caption(named) => {
                let folder = find(&library, &named.recording)?;
                if matches!(self.jobs.captions, Some((_, None))) {
                    return Err(busy("captions are being written already"));
                }
                if !folder.join(project::MICROPHONE).exists() {
                    return Err(wrong("the recording has no microphone"));
                }
                let project = Project::open(&folder).map_err(failed)?;
                self.jobs.captions = Some((folder.clone(), None));
                if let Some(editor) = self.opened(&folder) {
                    editor.listening = Some(Ok(()));
                }
                let task = Task::perform(captions::write(project), move |heard| {
                    Message::Heard(folder.clone(), heard)
                });
                Ok((task, state("running", "ask status until it is done")))
            }
            Call::Export(exporting) => {
                let folder = find(&library, &exporting.recording)?;
                if matches!(self.jobs.export, Some((_, Export::Running(_)))) {
                    return Err(busy("an export is running already"));
                }
                self.jobs.export = Some((folder.clone(), Export::Running(0.)));
                self.jobs.cancel = Arc::default();
                let cancel = self.jobs.cancel.clone();
                let open = self.opened(&folder).map(|editor| editor.finished(cancel));
                let settings = Settings {
                    original: false,
                    short: exporting.size,
                    rate: exporting.rate,
                    format: exporting.format,
                    captions: exporting.caption_file,
                };
                let plan = move || match open {
                    Some(plan) => plan().ok_or_else(|| "cancelled".to_owned()),
                    None => {
                        let (project, _) = prepare(&folder).map_err(|failure| failure.message)?;
                        let track = Track::of(&project);
                        Ok(Arc::new(Plan::new(project, track)))
                    }
                };
                let task = export::start(plan, settings, library, self.jobs.cancel.clone());
                let task = task.map(Message::AgentExport);
                Ok((task, state("running", "ask status until it is done")))
            }
            Call::Status => Ok((Task::none(), Some(self.report()))),
            Call::Show(named) => {
                let folder = find(&library, &named.recording)?;
                self.free()?;
                let task = self.on_screen(Message::Open(folder));
                Ok((task, state("open", "the person sees it now")))
            }
            Call::Record => {
                self.free()?;
                let task = self.on_screen(Message::Record);
                let note = "the person chooses what to share, or nothing; ask status";
                Ok((task, state("asking", note)))
            }
            Call::Stop => {
                if !matches!(self.capture, Some(Capture::Running(_))) {
                    return Err(CenterFailure::new("not_recording", "nothing is recorded"));
                }
                let note = "status names the recording once it is saved";
                Ok((Task::done(Message::Stop), state("saving", note)))
            }
        }
    }

    fn free(&self) -> Result<(), CenterFailure> {
        if self.capture.is_some() || self.asking {
            Err(busy("Studio is recording"))
        } else if matches!(self.export, Some(Export::Running(_))) {
            Err(busy("the person is exporting a video"))
        } else {
            Ok(())
        }
    }

    /// Takes a change an agent made to the open recording.
    pub fn revise(
        &mut self,
        call: &CallRef,
        folder: &Path,
        edits: Result<Box<(Edit, Edit)>, CenterFailure>,
    ) {
        let outcome = edits.and_then(|edits| {
            let (before, after) = *edits;
            let editor = self
                .opened(folder)
                .ok_or_else(|| busy("the recording was closed; try again"))?;
            if editor.project.edit != before {
                return Err(busy("the person changed it just now; read it again"));
            }
            editor.change_by_agent(after);
            Ok(edited(&editor.project))
        });
        self.answer(call, outcome);
    }

    /// What came of listening, for a recording that may be open or not.
    pub fn heard(
        &mut self,
        folder: PathBuf,
        heard: Result<Vec<Caption>, Silence>,
    ) -> Task<Message> {
        let ours = matches!(&self.jobs.captions, Some((job, None)) if *job == folder);
        if ours {
            self.jobs.captions = Some((
                folder.clone(),
                Some(heard.as_ref().map(|_| ()).map_err(|&why| why)),
            ));
        }
        match (self.opened(&folder), heard) {
            (Some(editor), heard) => editor.caption(heard),
            (None, Ok(captions)) if ours => {
                return Task::future(async move {
                    let saved = tokio::task::spawn_blocking(move || {
                        change_closed(&folder, |project, _| {
                            let mut edit = project.edit.clone();
                            edit.captions = captions;
                            edit.style.captions.visible = true;
                            Ok(edit)
                        })
                    });
                    if let Ok(Err(failure)) = saved.await {
                        eprintln!("the captions were not kept: {}", failure.message);
                    }
                })
                .discard();
            }
            _ => {}
        }
        Task::none()
    }

    pub fn agent_exported(&mut self, state: Export) {
        if let Some((_, export)) = &mut self.jobs.export {
            *export = state;
        }
    }

    fn report(&self) -> Value {
        let captions = self.jobs.captions.as_ref().map(|(folder, done)| {
            let (state, note) = match done {
                None => ("running", ""),
                Some(Ok(())) => ("done", ""),
                Some(Err(Silence::Nothing)) => ("failed", "nobody speaks in it"),
                Some(Err(Silence::Missing)) => ("failed", "speech recognition is off in Settings"),
                Some(Err(Silence::Declined)) => ("failed", "the person did not allow it"),
                Some(Err(Silence::Failed)) => ("failed", ""),
            };
            json!({"recording": id(folder), "state": state, "note": note})
        });
        let export = self.jobs.export.as_ref().map(|(folder, export)| {
            let (state, part, file) = match export {
                Export::Running(part) => ("running", *part, None),
                Export::Done(path, ..) => ("done", 1., Some(path)),
                Export::Partial(path, _) => ("done", 1., Some(path)),
                Export::Failed(_) => ("failed", 0., None),
            };
            json!({"recording": id(folder), "state": state, "finished_part": part, "file": file})
        });
        let recorder = match &self.capture {
            None if self.asking => "asking",
            None => "idle",
            Some(Capture::Counting(..) | Capture::Preparing) => "starting",
            Some(Capture::Running(_)) if self.status.paused => "paused",
            Some(Capture::Running(_)) => "recording",
            Some(Capture::Saving) => "saving",
        };
        json!({
            "recorder": recorder,
            "recorded_seconds": round(self.status.length),
            "last_recording": self.last.as_deref().map(id),
            "captions": captions,
            "export": export,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Recording;

    #[test]
    fn an_agent_changes_only_what_it_names() {
        let folder = tempfile::tempdir().unwrap();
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
        let path = folder.path().join("x.studio");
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
        let change = |value: Value| {
            let changes: Changes = serde_json::from_value(value).unwrap();
            change_closed(&path, |project, activity| changes.apply(project, activity))
        };

        let clips = json!([{"start": 1, "end": 4}, {"start": 6, "end": 10, "speed": 2}]);
        change(
            json!({"recording": "x", "clips": clips, "opening_title": "Hello",
            "style": {"shape": "tall", "camera": {"round": false}}}),
        )
        .unwrap();
        let project = Project::open(&path).unwrap();
        assert_eq!(project.edit.style.shape, project::Shape::Tall);
        assert!(!project.edit.style.camera.round && project.edit.style.camera.visible);
        assert_eq!(project.edit.texts[0].text, "Hello");
        assert_eq!(project.edit.hold(0), Some(0));

        for wrong in [
            json!({"recording": "x", "clips": [{"start": 5, "end": 2}]}),
            json!({"recording": "x", "zooms": [{"start": 1, "end": 40, "scale": 2}]}),
            json!({"recording": "x", "style": {"background": {"kind": "picture", "file": "../y.png", "blur": 0}}}),
            json!({"recording": "x", "version": 9}),
        ] {
            assert_eq!(change(wrong).unwrap_err().code, "invalid_arguments");
        }
        assert!(find(folder.path(), "../x").is_err() && find(folder.path(), "x").is_ok());

        change(json!({"recording": "x", "opening_title": ""})).unwrap();
        undo_closed(&path).unwrap();
        assert_eq!(Project::open(&path).unwrap().edit, edit);
        assert!(undo_closed(&path).is_err());
        let _ = registry();
    }
}
