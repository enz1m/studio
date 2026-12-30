//! What agents change in an edit, always as one step that can be taken back.

use super::{failed, wrong};
use crate::activity::Activity;
use crate::captions;
use crate::looks;
use crate::pointer::Track;
use crate::project::{
    self, Background, Caption, Edit, Focus, Look, MICROPHONE, Motion, Music, Pace, Place, Point,
    Project, Sign, SourceKind, Text, Tune, Zoom,
};
use crate::scene::Plan;
use crate::sound;
use crate::still::{self, Hurry};
use crate::{record, takes, zoom};
use enzui_agent::center::CenterFailure;
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

/// The new edit, and what the agent should know about it.
pub type Changed = Result<(Edit, Vec<String>), CenterFailure>;

type Span = [f64; 2];

/// Which seconds an agent means.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Clock {
    Recording,
    Video,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StillParts {
    Shorten,
    Keep,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Typing {
    Hurry,
    Keep,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Song {
    Calm,
    Bright,
    Steady,
    None,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Clear {
    Cuts,
    Zooms,
    Texts,
    Signs,
    Clicks,
    Captions,
    Titles,
    Music,
    Voice,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPart {
    start: f64,
    end: f64,
    speed: Option<f64>,
    volume: Option<f32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewZoom {
    start: f64,
    end: f64,
    scale: Option<f64>,
    x: Option<f64>,
    y: Option<f64>,
    #[serde(default)]
    pace: Pace,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewText {
    start: f64,
    end: f64,
    text: String,
    x: Option<f32>,
    y: Option<f32>,
    size: Option<f32>,
    #[serde(default)]
    look: Look,
    #[serde(default)]
    motion: Motion,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSign {
    start: f64,
    end: f64,
    kind: Point,
    from: [f64; 2],
    to: [f64; 2],
}

/// Numbers as `read_recording` gives them, beginning with 1.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Remove {
    zooms: Vec<usize>,
    texts: Vec<usize>,
    signs: Vec<usize>,
    captions: Vec<usize>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Update {
    pub recording: Option<String>,
    revision: Option<String>,
    times: Option<Clock>,
    keep: Vec<Span>,
    cut: Vec<Span>,
    restore: Vec<Span>,
    parts: Vec<NewPart>,
    zooms: Vec<NewZoom>,
    texts: Vec<NewText>,
    signs: Vec<NewSign>,
    clicks: Vec<f64>,
    captions: Vec<Caption>,
    clear: Vec<Clear>,
    remove: Remove,
    name: Option<String>,
    opening_title: Option<String>,
    closing_title: Option<String>,
    automatic_zooms: bool,
    still_parts: Option<StillParts>,
    typing: Option<Typing>,
    music: Option<Song>,
    music_volume: Option<f32>,
    voice: Option<f32>,
    sound: Option<f32>,
    even: Option<bool>,
    clean: Option<bool>,
    style: Option<Value>,
    pub style_of: Option<String>,
    /// The folder behind `style_of`, found by the app.
    #[serde(skip)]
    pub like: Option<PathBuf>,
}

/// Names an edit, so that an agent can tell whether it is still the same.
#[must_use]
pub fn revision(edit: &Edit) -> String {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(edit)
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("{:08x}", hasher.finish() as u32)
}

/// Turns the times an agent gives into recording seconds.
#[derive(Clone, Copy)]
pub struct Times<'a> {
    pub edit: &'a Edit,
    pub clock: Option<Clock>,
    pub recorded: f64,
}

impl Times<'_> {
    fn known(&self, what: &str, t: f64) -> Result<Clock, CenterFailure> {
        let clock = self.clock.ok_or_else(|| {
            wrong(
                "add `times`: \"video\" for seconds of the finished video, or \"recording\" for \
                 seconds of the recording before cuts and speed",
            )
        })?;
        let (most, name) = match clock {
            Clock::Recording => (self.recorded, "recording"),
            Clock::Video => (self.edit.length(), "finished video"),
        };
        if t.is_finite() && t >= 0. && t <= most + 0.1 {
            Ok(clock)
        } else {
            Err(wrong(format!(
                "{what}: {t} is outside the {name}, which goes from 0 to {most:.2} seconds"
            )))
        }
    }

    pub fn at(&self, what: &str, t: f64) -> Result<f64, CenterFailure> {
        Ok(match self.known(what, t)? {
            Clock::Recording => t.min(self.recorded),
            Clock::Video => self.edit.source_time(t),
        })
    }

    pub fn span(&self, what: &str, [from, to]: Span) -> Result<Span, CenterFailure> {
        if to <= from {
            return Err(wrong(format!(
                "{what}: the end ({to}) has to be after the start ({from})"
            )));
        }
        self.known(what, from)?;
        let span = match self.known(what, to)? {
            Clock::Recording => [from, to.min(self.recorded)],
            Clock::Video => [self.edit.source_time(from), self.edit.source_end(to)],
        };
        if span[1] > span[0] {
            Ok(span)
        } else {
            Err(wrong(format!(
                "{what}: nothing of the recording is between {from} and {to}"
            )))
        }
    }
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

fn styled(edit: &mut Edit, mut style: Value) -> Result<(), CenterFailure> {
    if let Some(background) = style.get_mut("background")
        && let Some(name) = background.as_str()
    {
        let names = project::BACKGROUND_NAMES;
        let chosen = match names.iter().position(|known| *known == name) {
            Some(i) => project::BACKGROUNDS[i].clone(),
            None if name == "none" => Background::None,
            None => {
                return Err(wrong(format!(
                    "there is no background `{name}`; there are none, {}",
                    names.join(", ")
                )));
            }
        };
        *background = serde_json::to_value(chosen).map_err(failed)?;
    }
    let mut whole = serde_json::to_value(&edit.style).map_err(failed)?;
    if let (Value::Object(old), Value::Object(new)) = (&whole, &style)
        && let Some(other) = new.keys().find(|key| !old.contains_key(*key))
    {
        let known: Vec<_> = old.keys().map(String::as_str).collect();
        return Err(wrong(format!(
            "style has no `{other}`; it has {}",
            known.join(", ")
        )));
    }
    lay_over(&mut whole, style);
    edit.style = serde_json::from_value(whole).map_err(|error| wrong(format!("style: {error}")))?;
    Ok(())
}

fn title(edit: &mut Edit, words: &str, closing: bool) {
    let empty = words.trim().is_empty();
    match edit.title(closing) {
        Some(i) if empty => edit.remove_text(i),
        Some(i) => words.clone_into(&mut edit.texts[i].text),
        None if empty => {}
        None if closing => edit.close_with(Text::title(words.to_owned())),
        None => edit.open_with(Text::title(words.to_owned())),
    }
}

fn hurry(edit: &mut Edit, project: &Project, track: &Track, hurry: Hurry) {
    let shown = Project {
        edit: edit.clone(),
        ..project.clone()
    };
    let plan = Plan::new(shown, track.clone());
    let busy = still::busy(project, track, plan.path(), plan.clicks());
    still::arrange(edit, hurry, &busy, project.recording.duration);
}

fn renew(edit: &mut Edit, project: &Project, track: &Track, activity: &Activity) {
    let shown = Project {
        edit: edit.clone(),
        ..project.clone()
    };
    let plan = Plan::new(shown, track.clone());
    zoom::renew(edit, &project.recording, track, plan.path(), activity);
}

fn seen(edit: &Edit, [start, end]: Span) -> f64 {
    edit.video_time(end) - edit.video_time(start)
}

fn take_out<T>(list: &mut Vec<T>, what: &str, numbers: &[usize]) -> Result<(), CenterFailure> {
    let mut numbers = numbers.to_vec();
    numbers.sort_unstable();
    numbers.dedup();
    for n in numbers.into_iter().rev() {
        if n == 0 || n > list.len() {
            return Err(wrong(format!(
                "there is no {what} {n}; they are numbered 1 to {} in read_recording",
                list.len()
            )));
        }
        list.remove(n - 1);
    }
    Ok(())
}

fn add_zoom(edit: &mut Edit, zoom: Zoom) {
    // The new one counts where another one was.
    let mut zooms = Vec::new();
    for old in edit.zooms.drain(..) {
        for (start, end) in [
            (old.start, old.end.min(zoom.start)),
            (old.start.max(zoom.end), old.end),
        ] {
            let whole = (start, end) == (old.start, old.end);
            if (whole || end - start > 0.6) && !zooms.contains(&Zoom { start, end, ..old }) {
                zooms.push(Zoom { start, end, ..old });
            }
        }
    }
    zooms.push(zoom);
    edit.zooms = zooms;
}

pub const TRIES: u8 = 5;

pub fn changed_meanwhile() -> CenterFailure {
    CenterFailure::new(
        "changed_meanwhile",
        "the video was changed meanwhile; read_recording again",
    )
}

impl Update {
    /// How often it is made again on a newer edit. Numbers and times of the
    /// video mean something else there.
    pub fn tries(&self) -> u8 {
        let fixed = self.remove != Remove::default() || self.times == Some(Clock::Video);
        if fixed { 0 } else { TRIES }
    }

    pub fn apply(&self, project: &Project, activity: &Activity) -> Changed {
        let recording = &project.recording;
        let old = &project.edit;
        if self
            .revision
            .as_ref()
            .is_some_and(|given| *given != revision(old))
        {
            return Err(changed_meanwhile());
        }
        let picture = recording.source == SourceKind::Picture;
        let times = Times {
            edit: old,
            clock: self.times,
            recorded: recording.duration,
        };
        let spans = |what: &str, spans: &[Span]| -> Result<Vec<Span>, CenterFailure> {
            spans.iter().map(|&span| times.span(what, span)).collect()
        };
        let keep = spans("keep", &self.keep)?;
        let cut = spans("cut", &self.cut)?;
        let restore = spans("restore", &self.restore)?;
        let mut edit = old.clone();
        let mut notes = Vec::new();

        if let Some(folder) = &self.like {
            let other = Project::open(folder).map_err(failed)?;
            edit.style = other.edit.style.clone();
            if let Background::Picture { file, .. } = &mut edit.style.background {
                let copy = looks::copy(&other.folder.join(&*file), &project.folder);
                *file = looks::name_of(&copy.map_err(failed)?);
            }
        }
        if let Some(style) = &self.style {
            styled(&mut edit, style.clone())?;
        }
        if let Some(name) = &self.name {
            name.trim().clone_into(&mut edit.name);
        }
        take_out(&mut edit.zooms, "zoom", &self.remove.zooms)?;
        take_out(&mut edit.signs, "sign", &self.remove.signs)?;
        take_out(&mut edit.captions, "caption", &self.remove.captions)?;
        let mut texts = self.remove.texts.clone();
        texts.sort_unstable();
        texts.dedup();
        for n in texts.into_iter().rev() {
            if n == 0 || n > edit.texts.len() {
                return Err(wrong(format!(
                    "there is no text {n}; they are numbered 1 to {} in read_recording",
                    old.texts.len()
                )));
            }
            edit.remove_text(n - 1);
        }
        for clear in &self.clear {
            match clear {
                Clear::Cuts => {
                    edit.restore(0., recording.duration);
                    let normal = |clip: &mut project::Clip| (clip.speed, clip.still) = (1., false);
                    edit.part(0., recording.duration, normal);
                    (edit.shortened, edit.quick_typing) = (false, false);
                }
                Clear::Zooms => edit.zooms.clear(),
                Clear::Texts => {
                    while let Some(i) = (0..edit.texts.len()).find(|&i| edit.hold(i).is_none()) {
                        edit.texts.remove(i);
                    }
                }
                Clear::Signs => edit.signs.clear(),
                Clear::Clicks => edit.marks.clear(),
                Clear::Captions => edit.captions.clear(),
                Clear::Titles => {
                    title(&mut edit, "", false);
                    title(&mut edit, "", true);
                }
                Clear::Music => edit.music = None,
                Clear::Voice => edit.narration = None,
            }
        }

        if self.still_parts.is_some() || self.typing.is_some() {
            let now = Hurry::of(&edit);
            let new = Hurry {
                still: self
                    .still_parts
                    .map_or(now.still, |parts| matches!(parts, StillParts::Shorten)),
                typing: self
                    .typing
                    .map_or(now.typing, |typing| matches!(typing, Typing::Hurry)),
            };
            hurry(&mut edit, project, &Track::of(project), new);
        }
        for [from, to] in restore {
            edit.restore(from, to);
        }
        if !keep.is_empty() {
            let mut keep = still::merge(keep);
            keep.push([recording.duration, recording.duration]);
            let mut at = 0.;
            for [from, to] in keep {
                if from - at > 0.01 && !edit.cut(at, from) {
                    return Err(wrong("nothing would be left of the video"));
                }
                at = to;
            }
        }
        for [from, to] in cut {
            if !edit.cut(from, to) {
                return Err(wrong("nothing would be left of the video"));
            }
        }
        for part in &self.parts {
            let [from, to] = times.span("parts", [part.start, part.end])?;
            if let Some(speed) = part.speed
                && !(0.1..=16.).contains(&speed)
            {
                return Err(wrong(format!("parts: speed {speed} has to be 0.1 to 16")));
            }
            edit.part(from, to, |clip| {
                if let Some(speed) = part.speed {
                    (clip.speed, clip.still) = (speed.max(0.101), false);
                }
                if let Some(volume) = part.volume {
                    clip.audio.volume = volume;
                    clip.audio.muted = volume == 0.;
                }
            });
        }

        for new in &self.zooms {
            let [start, end] = times.span("zooms", [new.start, new.end])?;
            let focus = match (new.x, new.y) {
                (Some(x), Some(y)) => Focus::Point { x, y },
                (None, None) => Focus::Pointer,
                _ => return Err(wrong("zooms: give both x and y, or neither")),
            };
            let zoom = Zoom {
                start,
                end,
                scale: new.scale.unwrap_or(1.8),
                focus,
                pace: new.pace,
                automatic: false,
            };
            add_zoom(&mut edit, zoom);
            if seen(&edit, [start, end]) < 0.5 {
                notes.push(format!(
                    "the zoom at {} is too short to see",
                    round(new.start)
                ));
            }
        }
        for new in &self.texts {
            let [start, end] = times.span("texts", [new.start, new.end])?;
            let large = new.look == Look::Title;
            edit.texts.push(Text {
                start,
                end,
                text: new.text.clone(),
                place: [
                    new.x.unwrap_or(0.5),
                    new.y.unwrap_or(if large {
                        0.5
                    } else {
                        free_height(&edit, [start, end])
                    }),
                ],
                size: new.size.unwrap_or(if large { 96. } else { 56. }),
                look: new.look,
                motion: new.motion,
                picture: None,
            });
            let shown = seen(&edit, [start, end]);
            if shown < 1. {
                notes.push(format!(
                    "\"{}\" shows for only {shown:.1} seconds; 2 or more are readable",
                    new.text
                ));
            }
        }
        for new in &self.signs {
            let [start, end] = times.span("signs", [new.start, new.end])?;
            edit.signs.push(Sign {
                start,
                end,
                kind: new.kind,
                solid: new.kind == Point::Blur,
                anchor: None,
                from: new.from,
                to: new.to,
            });
        }
        for &t in &self.clicks {
            edit.marks.push(times.at("clicks", t)?);
        }
        for new in &self.captions {
            let [start, end] = times.span("captions", [new.start, new.end])?;
            edit.captions
                .retain(|old| old.end <= start + 0.05 || old.start >= end - 0.05);
            edit.captions.push(Caption {
                start,
                end,
                text: new.text.clone(),
            });
            edit.style.captions.visible = true;
        }

        if let Some(song) = self.music {
            let volume = edit.music.as_ref().map_or(1., |music| music.volume);
            let made = |tune| {
                Some(Music {
                    tune,
                    file: None,
                    volume,
                })
            };
            edit.music = match song {
                Song::Calm => made(Tune::Calm),
                Song::Bright => made(Tune::Bright),
                Song::Steady => made(Tune::Steady),
                Song::None => None,
            };
        }
        if let Some(volume) = self.music_volume {
            match &mut edit.music {
                Some(music) => music.volume = volume,
                None => return Err(wrong("music_volume: there is no music; give `music` too")),
            }
        }
        for (new, old) in [(self.voice, &mut edit.voice), (self.sound, &mut edit.sound)] {
            *old = new.unwrap_or(*old);
        }
        edit.even = self.even.unwrap_or(edit.even);
        edit.clean = self.clean.unwrap_or(edit.clean);

        if (self.opening_title.is_some() || self.closing_title.is_some()) && picture {
            return Err(wrong("a screenshot has no title"));
        }
        if let Some(words) = &self.opening_title {
            title(&mut edit, words, false);
        }
        if let Some(words) = &self.closing_title {
            title(&mut edit, words, true);
        }
        finish(&mut edit, project, activity, self.automatic_zooms)?;
        Ok((edit, notes))
    }
}

fn round(value: f64) -> f64 {
    (value * 100.).round() / 100.
}

// Automatic zooms fit one shape and one set of hurried parts.
fn finish(
    edit: &mut Edit,
    project: &Project,
    activity: &Activity,
    anew: bool,
) -> Result<(), CenterFailure> {
    edit.check(&project.folder, &project.recording)
        .map_err(wrong)?;
    let fits = |edit: &Edit| (edit.style.shape, edit.style.fill, Hurry::of(edit));
    let stale = fits(&project.edit) != fits(edit) && edit.zooms.iter().any(|zoom| zoom.automatic);
    if (anew || stale) && project.recording.source != SourceKind::Picture {
        renew(edit, project, &Track::of(project), activity);
    }
    Ok(())
}

/// One thing that makes a video better.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Make {
    Shorter,
    TrimEnds,
    ZoomOnClicks,
    Captions,
    #[serde(alias = "cut_pauses")]
    RemovePauses,
    #[serde(alias = "cut_fillers")]
    RemoveUms,
    EvenSound,
    CleanVoice,
    Music,
    PartTitles,
}

// Small models give one thing without a list around it.
fn makes<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<Make>, D::Error> {
    let value = Value::deserialize(from)?;
    let list = match value {
        Value::Array(list) => list,
        Value::Null => Vec::new(),
        one => vec![one],
    };
    list.into_iter()
        .map(|one| serde_json::from_value(one).map_err(serde::de::Error::custom))
        .collect()
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Improve {
    pub recording: Option<String>,
    #[serde(deserialize_with = "makes")]
    pub make: Vec<Make>,
    seconds: Option<f64>,
    title: Option<String>,
    end_title: Option<String>,
    shape: Option<project::Shape>,
    cut_from: Option<f64>,
    cut_to: Option<f64>,
}

// What somebody watching has to see, with a moment around it.
fn happens(activity: &Activity, track: &Track) -> Vec<Span> {
    let deeds = [
        &activity.opened,
        &activity.pages,
        &activity.typing,
        &activity.scrolls,
    ];
    let seen = deeds
        .into_iter()
        .flatten()
        .map(|deed| [deed.start, deed.end]);
    let films = activity
        .changed
        .iter()
        .filter(|[start, end]| end - start > 1.);
    let clicks = track.presses.iter().map(|&at| [at, at]);
    still::merge(
        seen.chain(films.copied())
            .chain(clicks)
            .map(|[start, end]| [start - 0.4, end + 1.])
            .collect(),
    )
}

impl Improve {
    pub fn listens(&self) -> bool {
        self.make.contains(&Make::Captions)
    }

    /// Works on captions, so that it has to wait while they are being written.
    pub fn needs_words(&self) -> bool {
        let of_words = [Make::Captions, Make::RemovePauses, Make::RemoveUms];
        of_words.iter().any(|one| self.make.contains(one))
    }

    /// As [`Update::tries`].
    pub fn tries(&self) -> u8 {
        let fixed = self.cut_from.or(self.cut_to).is_some();
        if fixed { 0 } else { TRIES }
    }

    /// `heard` are new captions, or why there are none.
    pub fn apply(
        &self,
        project: &Project,
        activity: &Activity,
        heard: Option<&Result<Vec<Caption>, String>>,
    ) -> Changed {
        let recording = &project.recording;
        if recording.source == SourceKind::Picture {
            return Err(wrong(
                "this is a screenshot; update_video can change its style",
            ));
        }
        let mut edit = project.edit.clone();
        let mut notes = Vec::new();
        let named = self.title.is_some()
            || self.end_title.is_some()
            || self.shape.is_some()
            || self.seconds.is_some()
            || self.cut_from.or(self.cut_to).is_some();
        let make = if self.make.is_empty() && !named {
            let mut all = vec![Make::TrimEnds, Make::Shorter, Make::EvenSound];
            if !edit.zooms.iter().any(|zoom| !zoom.automatic) {
                all.push(Make::ZoomOnClicks);
            }
            if !takes::parts(&project.folder).is_empty() {
                all.push(Make::PartTitles);
            }
            all
        } else {
            self.make.clone()
        };
        if self.cut_from.or(self.cut_to).is_some() {
            let times = Times {
                edit: &project.edit,
                clock: Some(Clock::Video),
                recorded: recording.duration,
            };
            let to = self.cut_to.unwrap_or_else(|| project.edit.length());
            let [from, to] = times.span("cut", [self.cut_from.unwrap_or(0.), to])?;
            if !edit.cut(from, to) {
                return Err(wrong("nothing would be left of the video"));
            }
        }
        let does = |one: Make| make.contains(&one);
        let track = Track::of(project);
        let speech = captions::speech(&project.folder);

        match heard {
            Some(Ok(_)) if !edit.captions.is_empty() => {
                edit.style.captions.visible = true;
                notes.push("somebody added captions meanwhile; those stay".into());
            }
            Some(Ok(lines)) => {
                edit.captions.clone_from(lines);
                edit.style.captions.visible = true;
            }
            Some(Err(why)) if make == [Make::Captions] => {
                return Err(CenterFailure::new("no_captions", why.as_str()));
            }
            Some(Err(why)) => notes.push(format!("no captions: {why}")),
            None if does(Make::Captions) => {
                edit.style.captions.visible = true;
                notes.push("the captions that were there stay; clear them with update_video to have new ones written".into());
            }
            None => {}
        }
        if does(Make::TrimEnds) || does(Make::Shorter) {
            let [mut start, mut stop] = record::suggested_edges(project, &track);
            // The last result stays for a moment, not for as long as it took
            // to end the recording.
            if let Some([_, last]) = happens(activity, &track).last() {
                let at = last + 1.5;
                stop = Some(stop.map_or(at, |stop| stop.min(at)))
                    .filter(|at| recording.duration - at > 0.5);
            }
            // What is heard stays, with a breath around it.
            for file in [MICROPHONE, project::SOUND] {
                let heard = sound::spoken(&project.folder.join(file));
                if let (Some([first, _]), Some([_, last])) = (heard.first(), heard.last()) {
                    start = start.map(|at| at.min(first - 0.2)).filter(|at| *at > 0.3);
                    stop = stop
                        .map(|at| at.max(last + 0.2))
                        .filter(|at| recording.duration - at > 0.3);
                }
            }
            if let Some(at) = start {
                edit.cut(0., at);
            }
            if let Some(at) = stop {
                edit.cut(at, recording.duration);
            }
        }
        if (does(Make::RemovePauses) || does(Make::RemoveUms)) && edit.captions.is_empty() {
            notes.push(
                "pauses and filler words are found through captions, and there are none".into(),
            );
        }
        if does(Make::RemovePauses) {
            for [from, to] in captions::pauses(&edit, &sound::wave(&speech))
                .into_iter()
                .rev()
            {
                let mut from = from;
                for [start, end] in happens(activity, &track)
                    .into_iter()
                    .chain([[to, to]])
                    .filter(|[start, end]| *end > from && *start <= to)
                    .collect::<Vec<_>>()
                {
                    if start - from > 0.3 {
                        edit.cut(from, start);
                    }
                    from = from.max(end);
                }
            }
        }
        if does(Make::RemoveUms) {
            captions::cut_fillers(&mut edit, |t, _| t);
        }
        if does(Make::Shorter) || self.seconds.is_some() {
            let new = Hurry {
                still: true,
                typing: true,
            };
            hurry(&mut edit, project, &track, new);
        }
        if does(Make::EvenSound) {
            edit.even = true;
        }
        if does(Make::CleanVoice) {
            edit.clean = true;
        }
        if does(Make::Music) && edit.music.is_none() {
            edit.music = Some(Music {
                tune: Tune::Calm,
                file: None,
                volume: 1.,
            });
        }
        if let Some(shape) = self.shape {
            edit.style.shape = shape;
        }
        if let Some(words) = &self.title {
            title(&mut edit, words, false);
        }
        if let Some(words) = &self.end_title {
            title(&mut edit, words, true);
        }
        if let Some(seconds) = self.seconds {
            let spoken = !sound::spoken(&speech).is_empty();
            notes.extend(fit(&mut edit, seconds, spoken)?);
        }
        if does(Make::PartTitles) {
            let parts = takes::parts(&project.folder);
            if parts.is_empty() {
                notes.push(
                    "no moment was marked while recording, so there are no part titles".into(),
                );
            }
            for part in parts {
                name_part(&mut edit, &part);
            }
        }
        if edit.style.captions.visible {
            let parts = takes::parts(&project.folder);
            for i in 0..edit.texts.len() {
                let text = &edit.texts[i];
                if parts.iter().any(|part| part.name.trim() == text.text) {
                    let y = free_height(&edit, [text.start, text.end]);
                    edit.texts[i].place[1] = y;
                }
            }
        }
        finish(&mut edit, project, activity, does(Make::ZoomOnClicks))?;
        if does(Make::ZoomOnClicks) {
            let clicks = zoom::clicks(&track.presses, &edit.marks);
            if !self.make.is_empty() {
                on_clicks(&mut edit, &track, recording, &clicks);
            }
            if clicks.is_empty() {
                notes.push(
                    "no clicks are known in this recording; the zooms follow what changes on the screen".into(),
                );
            }
        }
        finish(&mut edit, project, activity, false)?;
        Ok((edit, notes))
    }
}

// Plays everything but the titles faster, as far as one can still follow it, or
// the pauses slower again.
fn fit(edit: &mut Edit, seconds: f64, spoken: bool) -> Result<Option<String>, CenterFailure> {
    if !(1. ..=7200.).contains(&seconds) {
        return Err(wrong(format!("seconds: {seconds} has to be 1 to 7200")));
    }
    let title = |clip: &project::Clip| !clip.still && clip.speed <= project::HOLDS;
    let held: f64 = edit
        .clips
        .iter()
        .filter(|clip| title(clip))
        .map(project::Clip::length)
        .sum();
    let most = if spoken { 1.25 } else { 2. };
    let faster = ((edit.length() - held) / (seconds - held).max(0.1)).clamp(1., most);
    if faster > 1.01 {
        for clip in edit.clips.iter_mut().filter(|clip| !title(clip)) {
            clip.speed = (clip.speed * faster).min(16.);
        }
    }
    // Pauses need not go by faster than the wished length asks for.
    let pause = |clip: &project::Clip| clip.still && clip.speed > 1.;
    let pauses = edit.clips.iter().filter(|clip| pause(clip));
    let hurried: f64 = pauses.map(project::Clip::length).sum();
    let spare = seconds - edit.length();
    if spare > 0. && hurried > 0. {
        let slower = hurried / (hurried + spare);
        for clip in edit.clips.iter_mut().filter(|clip| pause(clip)) {
            clip.speed = (clip.speed * slower).max(1.);
        }
    }
    let now = edit.length();
    Ok((now > seconds * 1.03 + 0.1).then(|| {
        format!(
            "it lasts {now:.1} seconds; playing it any faster would be hard to follow. \
             Look at it and cut whole parts with update_video to reach {seconds}"
        )
    }))
}

// A text stands at the bottom unless captions are there meanwhile.
fn free_height(edit: &Edit, [start, end]: Span) -> f32 {
    let captions = edit.style.captions.visible
        && edit
            .captions
            .iter()
            .any(|line| line.start < end && line.end > start);
    let below = edit.style.captions.place == Place::Bottom;
    if captions && below { 0.14 } else { 0.84 }
}

fn name_part(edit: &mut Edit, part: &takes::Part) {
    let name = part.name.trim();
    if name.is_empty() || edit.texts.iter().any(|text| text.text == name) {
        return;
    }
    let from = edit.video_time(part.at) + 0.1;
    let to = (from + 2.4).min(edit.length());
    let (start, end) = (edit.source_time(from), edit.source_end(to));
    if to - from > 1. && end > start {
        edit.texts.push(Text {
            start,
            end,
            text: name.to_owned(),
            place: [0.5, free_height(edit, [start, end])],
            size: 56.,
            look: Look::Box,
            motion: Motion::Rise,
            picture: None,
        });
    }
}

// Clicks that no zoom shows yet get one of their own.
fn on_clicks(edit: &mut Edit, track: &Track, recording: &project::Recording, clicks: &[f64]) {
    const BEFORE: f64 = 0.9;
    const AFTER: f64 = 1.6;
    let mut groups: Vec<Span> = Vec::new();
    for &t in clicks {
        let covered = edit.zooms.iter().any(|zoom| zoom.start < t && t < zoom.end);
        if covered || !edit.shows(t) {
            continue;
        }
        match groups.last_mut() {
            Some(last)
                if t - last[1] < BEFORE + AFTER
                    && !edit
                        .zooms
                        .iter()
                        .any(|zoom| zoom.start < t && last[1] < zoom.end) =>
            {
                last[1] = t;
            }
            _ => groups.push([t, t]),
        }
    }
    for [first, last] in groups {
        let low = edit.zooms.iter().map(|zoom| zoom.end);
        let low = low.filter(|end| *end <= first).fold(0., f64::max);
        let high = edit.zooms.iter().map(|zoom| zoom.start);
        let high = high
            .filter(|start| *start >= last)
            .fold(recording.duration, f64::min);
        let (start, end) = ((first - BEFORE).max(low), (last + AFTER).min(high));
        if end - start < 1.2 {
            continue;
        }
        let place = track.at(first).filter(|_| first == last).map(|sample| {
            [
                (sample.x / f64::from(recording.width)).clamp(0., 1.),
                (sample.y / f64::from(recording.height)).clamp(0., 1.),
            ]
        });
        let (scale, focus) = match place.map(|place| (place, result(track, first, place))) {
            None => (1.6, Focus::Pointer),
            Some(([x, y], None)) => (1.6, Focus::Point { x, y }),
            Some((_, Some([left, top, right, bottom]))) => {
                let scale = (0.8 / (right - left).max(bottom - top)).min(1.8);
                if scale < 1.25 {
                    continue;
                }
                let (x, y) = ((left + right) / 2., (top + bottom) / 2.);
                (scale, Focus::Point { x, y })
            }
        };
        edit.zooms.push(Zoom {
            start,
            end,
            scale,
            focus,
            pace: Pace::Normal,
            automatic: false,
        });
        edit.zooms.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
}

// The place of a click together with what changes because of it.
fn result(track: &Track, click: f64, [x, y]: [f64; 2]) -> Option<[f64; 4]> {
    let activity = track.activity.as_ref()?;
    let deeds = [
        &activity.opened,
        &activity.typing,
        &activity.pages,
        &activity.scrolls,
    ];
    let mut deeds: Vec<_> = deeds
        .into_iter()
        .flatten()
        .filter(|deed| (click - 0.1..click + 2.).contains(&deed.start))
        .collect();
    deeds.sort_by(|a, b| a.start.total_cmp(&b.start));
    let soon = deeds.first()?.start + 0.3;
    let both = deeds.iter().take_while(|deed| deed.start < soon);
    Some(both.fold([x, y, x, y], |all, deed| {
        let [left, top, right, bottom] = deed.area.0;
        [
            all[0].min(left),
            all[1].min(top),
            all[2].max(right),
            all[3].max(bottom),
        ]
    }))
}
