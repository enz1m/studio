//! What agents can find out: what happens when, and how the video looks.

use super::change::{Clock, Times, revision};
use super::{failed, id, wrong};
use crate::activity::{Activity, Deed};
use crate::letters::{Letters, Words};
use crate::media::Footage;
use crate::pointer::Track;
use crate::project::{self, Clip, Edit, Look, Project, SourceKind};
use crate::render::Offscreen;
use crate::scene::Plan;
use crate::still::{self, Span};
use crate::{captions, export, sound, takes, zoom};
use enzui_agent::center::{CenterFailure, CenterOutcome};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use image::RgbaImage;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

type Problem = Box<dyn std::error::Error + Send + Sync>;

// Pixels across a sheet of pictures, and the bytes a picture may have: the
// center passes on half a megabyte, written in base64.
const SHEET: u32 = 1536;
const MOST: usize = 360 * 1024;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Looking {
    pub recording: Option<String>,
    at_video: Option<f64>,
    at_recording: Option<f64>,
    from_video: Option<f64>,
    to_video: Option<f64>,
    pictures: Option<usize>,
    size: Option<u32>,
    pub exported: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Reading {
    pub recording: Option<String>,
    pub full: bool,
}

fn round(value: f64) -> f64 {
    (value * 100.).round() / 100.
}

fn shown(edit: &Edit, [start, end]: Span) -> Value {
    let [from, to] = [start, end].map(|t| edit.video_time(t));
    if to - from < 0.01 {
        Value::Null
    } else {
        json!([round(from), round(to)])
    }
}

fn is_title(clip: &Clip) -> bool {
    !clip.still && clip.speed <= project::HOLDS
}

const DOUBLE: f64 = 0.45;

// What happens in the recording, in order: when, until when, what and where.
fn events(
    track: &Track,
    activity: &Activity,
    project: &Project,
) -> Vec<(Span, &'static str, Value)> {
    let recording = &project.recording;
    let size = [f64::from(recording.width), f64::from(recording.height)];
    let mut all: Vec<(Span, &'static str, Value)> = Vec::new();
    for t in zoom::clicks(&track.presses, &project.edit.marks) {
        let place = track
            .at(t)
            .map(|at| json!([round(at.x / size[0]), round(at.y / size[1])]));
        match all.last_mut() {
            Some(([first, _], what, _)) if t - *first < DOUBLE => *what = "double click",
            _ => all.push(([t, t], "click", place.unwrap_or_default())),
        }
    }
    // One window or page often changes in many places at once.
    let mut deeds = |deeds: &[Deed], what| {
        let mut one: Vec<(Span, [f64; 4])> = Vec::new();
        for Deed { start, end, area } in deeds {
            let area = area.0;
            match one.last_mut() {
                Some((span, whole)) if *start <= span[1] => {
                    span[1] = span[1].max(*end);
                    *whole = [
                        whole[0].min(area[0]),
                        whole[1].min(area[1]),
                        whole[2].max(area[2]),
                        whole[3].max(area[3]),
                    ];
                }
                _ => one.push(([*start, *end], area)),
            }
        }
        all.extend(
            one.into_iter()
                .map(|(span, area)| (span, what, json!(area.map(round)))),
        );
    };
    deeds(&activity.typing, "typing");
    deeds(&activity.scrolls, "scrolling");
    deeds(&activity.opened, "something opens or changes");
    deeds(&activity.pages, "the whole picture changes");
    for part in takes::parts(&project.folder) {
        all.push(([part.at, part.at], "marked", json!(part.name)));
    }
    all.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
    all
}

/// What is in a recording and in its edit, with both kinds of time.
pub fn read(project: &Project, activity: &Activity, full: bool) -> CenterOutcome {
    const EVENTS: usize = 150;
    let Project {
        recording, edit, ..
    } = project;
    let track = Track::of(project);
    let has = |file: &str| project.folder.join(file).exists();
    let mut notes = Vec::new();
    let mut answer = json!({
        "recording": id(&project.folder),
        "kind": recording.source,
        "size": [recording.width, recording.height],
        "recorded_seconds": round(recording.duration),
        "video_seconds": round(edit.length()),
        "revision": revision(edit),
        "has": {
            "microphone": has(project::MICROPHONE),
            "sound": has(project::SOUND),
            "camera": has(project::CAMERA),
        },
    });
    if recording.source == SourceKind::Picture {
        answer["edit"] = json!(edit);
        return Ok(answer);
    }

    let mut happens = events(&track, activity, project);
    if happens.len() > EVENTS {
        notes.push(format!(
            "{} things happen; only the first {EVENTS} are listed",
            happens.len()
        ));
        happens.truncate(EVENTS);
    }
    answer["events"] = happens
        .into_iter()
        .map(|([start, end], what, place)| {
            let mut one = json!({"what": what, "recording": round(start)});
            if edit.shows(start) {
                one["video"] = json!(round(edit.video_time(start)));
            } else {
                one["video"] = Value::Null;
            }
            if end > start {
                one["until"] = json!(round(end));
            }
            one[if what == "marked" { "name" } else { "place" }] = place;
            one
        })
        .collect();
    if track.presses.is_empty() && recording.source != SourceKind::Video {
        notes.push("no clicks are known: the person did not allow them, there were none, or this desktop does not report them".into());
    }

    let plan = Plan::new(project.clone(), track.clone());
    let busy = still::busy(project, &track, plan.path(), plan.clicks());
    answer["nothing_happens"] = between(&busy.all, recording.duration, 1.)
        .into_iter()
        .map(|span| json!({"recording": span.map(round), "video": shown(edit, span)}))
        .collect();
    let speech = still::merge(sound::spoken(&captions::speech(&project.folder)));
    if !speech.is_empty() {
        answer["speech"] = still::merge(speech.iter().map(|[a, b]| [*a, b + 0.4]).collect())
            .into_iter()
            .map(|[a, b]| json!({"recording": [round(a), round(b - 0.4)], "video": shown(edit, [a, b - 0.4])}))
            .collect();
        if edit.captions.is_empty() {
            notes.push("somebody speaks and there are no captions".into());
        }
    }

    let mut from = 0.;
    answer["parts"] = edit
        .clips
        .iter()
        .map(|clip| {
            let start = from;
            from += clip.length();
            let mut one = json!({
                "recording": [round(clip.start), round(clip.end)],
                "video": [round(start), round(from)],
            });
            if is_title(clip) {
                one["held"] = json!(true);
            } else if (clip.speed - 1.).abs() > 0.01 {
                one["speed"] = json!(round(clip.speed));
            }
            if clip.audio != project::PartAudio::default() {
                one["audio"] = json!(clip.audio);
            }
            one
        })
        .collect();
    let numbered = |spans: Vec<(Span, Value)>| -> Value {
        spans
            .into_iter()
            .enumerate()
            .map(|(n, (span, mut one))| {
                one["number"] = json!(n + 1);
                one["recording"] = json!(span.map(round));
                one["video"] = shown(edit, span);
                one
            })
            .collect()
    };
    answer["zooms"] = numbered(
        edit.zooms
            .iter()
            .map(|zoom| {
                let mut one = json!({"scale": round(zoom.scale)});
                match zoom.focus {
                    project::Focus::Pointer => one["follows"] = json!("pointer"),
                    project::Focus::Point { x, y } => one["place"] = json!([round(x), round(y)]),
                }
                if zoom.automatic {
                    one["automatic"] = json!(true);
                }
                ([zoom.start, zoom.end], one)
            })
            .collect(),
    );
    answer["texts"] = numbered(
        edit.texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let mut one =
                    json!({"text": text.text, "place": text.place.map(|v| round(v.into()))});
                if edit.hold(i).is_some() {
                    one["title"] = json!(true);
                }
                if text.picture.is_some() {
                    one["picture"] = json!(true);
                }
                ([text.start, text.end], one)
            })
            .collect(),
    );
    answer["signs"] = numbered(
        edit.signs
            .iter()
            .map(|sign| {
                let one = json!({"kind": sign.kind, "from": sign.from.map(round), "to": sign.to.map(round)});
                ([sign.start, sign.end], one)
            })
            .collect(),
    );
    answer["captions"] = numbered(
        edit.captions
            .iter()
            .map(|line| ([line.start, line.end], json!({"text": line.text})))
            .collect(),
    );
    answer["sound"] = json!({
        "voice": edit.voice, "sound": edit.sound, "even": edit.even, "clean": edit.clean,
        "voice_over": edit.narration.is_some(),
        "music": edit.music.as_ref().map(|music| match music.file {
            Some(_) => json!({"tune": "a file the person chose", "volume": music.volume}),
            None => json!({"tune": music.tune, "volume": music.volume}),
        }),
    });
    answer["shape"] = json!(edit.style.shape);
    answer["notes"] = json!(notes);
    if full {
        answer["edit"] = json!(edit);
    }
    Ok(answer)
}

fn between(spans: &[Span], end: f64, least: f64) -> Vec<Span> {
    let mut gaps = Vec::new();
    let mut at = 0.;
    for [from, to] in still::merge(spans.to_vec()).into_iter().chain([[end, end]]) {
        if from - at >= least {
            gaps.push([at, from]);
        }
        at = f64::max(at, to);
    }
    gaps
}

/// The project in a few words, after it was changed.
pub fn brief(project: &Project, was: Option<f64>, notes: &[String]) -> Value {
    let edit = &project.edit;
    let mut answer = json!({
        "recording": id(&project.folder),
        "video_seconds": round(edit.length()),
        "recorded_seconds": round(project.recording.duration),
        "zooms": edit.zooms.len(),
        "texts": edit.texts.len(),
        "captions": edit.captions.len(),
        "revision": revision(edit),
        "notes": notes,
    });
    if edit.music.is_some() {
        answer["music"] = json!(true);
    }
    if edit.narration.is_some() {
        answer["voice_over"] = json!(true);
    }
    if let Some(was) = was {
        answer["was_seconds"] = json!(round(was));
    }
    answer
}

// The moments that tell most about a video: after something happened, and
// where nothing else is shown for long.
fn moments(wanted: &[f64], [from, to]: Span, count: usize) -> Vec<f64> {
    let long = (to - from).max(0.01);
    let last = to - (long / 100.).min(0.05);
    let mut chosen = vec![from + (long / 100.).min(0.05)];
    if count > 1 {
        chosen.push(last);
    }
    let apart = long / count as f64 * 0.6;
    for &t in wanted {
        if chosen.len() < count.div_ceil(3) * 2
            && t < last
            && chosen.iter().all(|other| (other - t).abs() >= apart)
            && t > from
        {
            chosen.push(t);
        }
    }
    while chosen.len() < count {
        chosen.sort_by(f64::total_cmp);
        let gap = chosen
            .windows(2)
            .max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])));
        match gap {
            Some(&[a, b]) if b - a > 0.08 => chosen.push(f64::midpoint(a, b)),
            _ => break,
        }
    }
    chosen.sort_by(f64::total_cmp);
    chosen
}

/// Pictures of the finished video, drawn as the export draws them.
pub fn look(project: &Project, activity: &Activity, looking: &Looking) -> CenterOutcome {
    let edit = &project.edit;
    let length = edit.length();
    let still = project.recording.source == SourceKind::Picture;
    let single = match (looking.at_video, looking.at_recording) {
        (Some(_), Some(_)) => {
            return Err(wrong("give at_video or at_recording, not both"));
        }
        (None, Some(at)) => {
            let times = Times {
                edit,
                clock: Some(Clock::Recording),
                recorded: project.recording.duration,
            };
            let at = times.at("at_recording", at)?;
            let end = edit.clips.last().is_some_and(|clip| clip.end == at);
            if !edit.shows(at) && !end {
                return Err(wrong(format!(
                    "second {at} of the recording is cut out of the video, so there is no picture of it; \
                     read_recording tells what is kept"
                )));
            }
            Some(edit.video_time(at))
        }
        (Some(at), None) => {
            let times = Times {
                edit,
                clock: Some(Clock::Video),
                recorded: project.recording.duration,
            };
            times.at("at_video", at)?;
            Some(at)
        }
        (None, None) if still => Some(0.),
        (None, None) => None,
    };
    let track = Track::of(project);
    let plan = Plan::new(project.clone(), track.clone());
    let mut footage = Footage::open(project).map_err(failed)?;
    let mut draw = |times: &[f64], short: u32| -> Result<Vec<RgbaImage>, CenterFailure> {
        const STEP: f64 = 1. / 60.;
        let size = plan.size(short);
        let mut screen = iced::futures::executor::block_on(Offscreen::new(size)).map_err(failed)?;
        times
            .iter()
            .map(|&t| {
                let picture = footage
                    .at_times(plan.picture_times(t))
                    .ok_or_else(|| failed("the recording has no pictures"))?;
                let scene = plan.frame(t, STEP, size.map(|side| side as f32));
                let pixels = screen.frame(&scene, &picture).map_err(failed)?;
                export::straight(size, pixels).ok_or_else(|| failed("wrong size"))
            })
            .collect()
    };
    if let Some(at) = single {
        // The last frame still shows something.
        let at = at.clamp(0., (length - 0.02).max(0.));
        let short = looking.size.unwrap_or(720).clamp(240, 1440);
        let picture = draw(&[at], short)?.remove(0);
        let mut answer = picture_answer(&picture)?;
        answer["recording"] = json!(id(&project.folder));
        answer["at_video"] = json!(round(at));
        answer["at_recording"] = json!(round(edit.source_time(at)));
        answer["video_seconds"] = json!(round(length));
        return Ok(answer);
    }

    let range = range(looking, length)?;
    let count = looking.pictures.unwrap_or(12).clamp(1, 24);
    let happens = events(&track, activity, project);
    let mut wanted: Vec<f64> = happens
        .iter()
        .filter(|(span, ..)| edit.shows(span[0]))
        .map(|(span, what, _)| {
            let after = if *what == "click" { 0.3 } else { 0.15 };
            edit.video_time(span[1]) + after
        })
        .collect();
    let mut from = 0.;
    for clip in &edit.clips {
        if is_title(clip) {
            wanted.insert(0, from + clip.length() * 0.6);
        }
        from += clip.length();
    }
    let times = moments(&wanted, range, count);
    let [wide, high] = plan.size(1000);
    let (columns, across) = columns(f64::from(wide) / f64::from(high), times.len());
    let short = if wide >= high {
        across * high / wide
    } else {
        across
    };
    let pictures = draw(&times, short.max(2))?;
    let mut answer = picture_answer(&sheet(&pictures, &times, columns))?;
    answer["recording"] = json!(id(&project.folder));
    answer["video_seconds"] = json!(round(length));
    answer["pictures"] = times
        .iter()
        .enumerate()
        .map(|(n, &at)| {
            let source = edit.source_time(at);
            let near: Vec<_> = happens
                .iter()
                .filter(|(span, ..)| span[0] <= source && source - span[1] < 0.6)
                .map(|(_, what, _)| *what)
                .collect();
            let mut one = json!({"number": n + 1, "video": round(at), "recording": round(source)});
            if let Some(what) = near.last() {
                one["after"] = json!(what);
            }
            one
        })
        .collect();
    Ok(answer)
}

fn range(looking: &Looking, length: f64) -> Result<Span, CenterFailure> {
    let from = looking.from_video.unwrap_or(0.);
    let to = looking.to_video.unwrap_or(length).min(length);
    if (0. ..to).contains(&from) {
        Ok([from, to])
    } else {
        Err(wrong(format!(
            "from_video has to be before to_video, both within the {length:.2} seconds of the video"
        )))
    }
}

fn columns(ratio: f64, count: usize) -> (u32, u32) {
    let columns = if ratio > 1.2 {
        4
    } else if ratio > 0.8 {
        5
    } else {
        6
    };
    let columns = columns.min(count.max(1) as u32);
    // One or two pictures alone need not be larger than one looked at alone.
    (columns, (SHEET / columns).min(768) - GAP)
}

const GAP: u32 = 8;

fn sheet(pictures: &[RgbaImage], times: &[f64], columns: u32) -> RgbaImage {
    const FOOT: u32 = 30;
    let (wide, high) = pictures
        .first()
        .map_or((1, 1), image::GenericImageView::dimensions);
    let rows = (pictures.len() as u32).div_ceil(columns);
    let paper = image::Rgba([255; 4]);
    let mut sheet = RgbaImage::from_pixel(
        columns * (wide + GAP) + GAP,
        rows * (high + FOOT) + GAP,
        paper,
    );
    let mut letters = Letters::default();
    for (n, (picture, t)) in pictures.iter().zip(times).enumerate() {
        let (x, y) = (
            GAP + n as u32 % columns * (wide + GAP),
            GAP + n as u32 / columns * (high + FOOT),
        );
        image::imageops::overlay(&mut sheet, picture, x.into(), y.into());
        let words = Words {
            text: format!("{}   {t:.2} s", n + 1),
            size: 17,
            width: wide,
            look: Look::Title,
            dark: true,
            written: None,
            word: None,
            picture: None,
        };
        let label = letters
            .draw(&words)
            .and_then(|map| RgbaImage::from_raw(map.width(), map.height(), map.take()));
        if let Some(label) = label {
            let down = y + high + (FOOT - GAP).saturating_sub(label.height()) / 2;
            image::imageops::overlay(&mut sheet, &label, x.into(), down.into());
        }
    }
    sheet
}

fn picture_answer(picture: &RgbaImage) -> Result<Value, CenterFailure> {
    use base64::Engine as _;
    let mut picture = image::DynamicImage::from(picture.clone()).to_rgb8();
    let mut quality = 86;
    loop {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
            .encode_image(&picture)
            .map_err(failed)?;
        let bytes = bytes.into_inner();
        if bytes.len() <= MOST {
            return Ok(json!({
                "mime_type": "image/jpeg",
                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            }));
        }
        if quality > 60 {
            quality -= 13;
        } else {
            let (wide, high) = picture.dimensions();
            let filter = image::imageops::FilterType::Triangle;
            picture = image::imageops::resize(&picture, wide * 3 / 4, high * 3 / 4, filter);
        }
    }
}

/// Looks into a file that was exported, not at what it was made from.
pub fn look_into(file: &Path, looking: &Looking) -> CenterOutcome {
    let single = looking.at_video;
    if looking.at_recording.is_some() {
        return Err(wrong("a file only has video times; use at_video"));
    }
    let mut film = Film::open(file).map_err(failed)?;
    let length = film.length;
    let times = match single {
        Some(at) if (0. ..=length + 0.1).contains(&at) => vec![at.min((length - 0.05).max(0.))],
        Some(at) => {
            return Err(wrong(format!(
                "at_video: {at} is outside the file, which lasts {length:.2} seconds"
            )));
        }
        None => {
            let count = looking.pictures.unwrap_or(12).clamp(1, 24);
            moments(&[], range(looking, length)?, count)
        }
    };
    let mut pictures = Vec::new();
    for t in &times {
        pictures.push(film.at(*t).map_err(failed)?);
    }
    let (wide, high) = pictures[0].dimensions();
    let filter = image::imageops::FilterType::Triangle;
    let picture = if single.is_some() {
        let short = looking.size.unwrap_or(720).clamp(240, 1440);
        let part = (f64::from(short) / f64::from(wide.min(high))).min(1.);
        let [w, h] = [wide, high].map(|side| (f64::from(side) * part).round() as u32);
        image::imageops::resize(&pictures[0], w, h, filter)
    } else {
        let (columns, across) = columns(f64::from(wide) / f64::from(high), times.len());
        let small: Vec<_> = pictures
            .iter()
            .map(|picture| image::imageops::resize(picture, across, across * high / wide, filter))
            .collect();
        sheet(&small, &times, columns)
    };
    let mut answer = picture_answer(&picture)?;
    answer["file"] = json!(file);
    answer["video_seconds"] = json!(round(length));
    answer["size"] = json!([wide, high]);
    answer["has_sound"] = json!(sound::plays(file));
    answer["bytes"] = json!(std::fs::metadata(file).map_or(0, |file| file.len()));
    answer["pictures"] = times
        .iter()
        .enumerate()
        .map(|(n, at)| json!({"number": n + 1, "video": round(*at)}))
        .collect();
    Ok(answer)
}

struct Film {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    length: f64,
}

impl Film {
    fn open(file: &Path) -> Result<Self, Problem> {
        gst::init()?;
        let pipeline = gst::parse::launch(
            "filesrc name=from ! decodebin ! videoconvert ! video/x-raw,format=RGBA ! \
             appsink name=to sync=false max-buffers=1",
        )?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline")?;
        pipeline
            .by_name("from")
            .ok_or("no file")?
            .set_property("location", file);
        let sink = pipeline
            .by_name("to")
            .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok())
            .ok_or("no pictures")?;
        let mut film = Self {
            pipeline,
            sink,
            length: 0.,
        };
        film.pipeline.set_state(gst::State::Paused)?;
        film.settle()?;
        film.length = film
            .pipeline
            .query_duration::<gst::ClockTime>()
            .ok_or("the file has no length")?
            .nseconds() as f64
            / 1e9;
        Ok(film)
    }

    fn settle(&self) -> Result<(), Problem> {
        let (done, ..) = self.pipeline.state(gst::ClockTime::from_seconds(20));
        done?;
        Ok(())
    }

    fn at(&mut self, t: f64) -> Result<RgbaImage, Problem> {
        let at = gst::ClockTime::from_nseconds((t * 1e9) as u64);
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, at)?;
        self.settle()?;
        let sample = self
            .sink
            .try_pull_preroll(gst::ClockTime::from_seconds(10))
            .ok_or("no picture at this time")?;
        let info = gstreamer_video::VideoInfo::from_caps(sample.caps().ok_or("no size")?)?;
        let buffer = sample.buffer().ok_or("no picture")?;
        let map = buffer.map_readable()?;
        let row = info.width() as usize * 4;
        let mut pixels = Vec::with_capacity(row * info.height() as usize);
        for line in map
            .chunks(info.stride()[0] as usize)
            .take(info.height() as usize)
        {
            pixels.extend_from_slice(line.get(..row).ok_or("a short row")?);
        }
        RgbaImage::from_raw(info.width(), info.height(), pixels).ok_or_else(|| "wrong size".into())
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
