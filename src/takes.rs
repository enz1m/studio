//! Several takes as one recording. The recorded packets are copied as they are.

use crate::pointer::{self, Event};
use crate::project::{
    self, CAMERA, Edit, MICROPHONE, POINTER, Project, RECORDING, Recording, SCREEN, SOUND,
    SourceKind,
};
use crate::record::{PICTURES, SOUNDS};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::path::{Path, PathBuf};

type Problem = Box<dyn std::error::Error + Send + Sync>;

/// Moments the person or an agent named while recording.
pub const PARTS: &str = "parts.json";

/// A named moment in recording seconds.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Part {
    pub at: f64,
    pub name: String,
}

#[must_use]
pub fn parts(folder: &Path) -> Vec<Part> {
    project::read_index(&folder.join(PARTS))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Puts takes one after the other into a new recording that keeps their edits.
/// The look and the music are those of the first.
///
/// # Errors
///
/// Says why the takes do not fit together or cannot be copied.
pub fn join(takes: &[Project], library: &Path, name: &str) -> Result<PathBuf, Problem> {
    let [first, rest @ ..] = takes else {
        return Err("there is nothing to join".into());
    };
    if rest.is_empty() {
        return Err("joining needs at least two recordings".into());
    }
    let recorded = |take: &Project| {
        matches!(
            take.recording.source,
            SourceKind::Screen | SourceKind::Window
        )
    };
    if let Some(other) = takes.iter().find(|take| !recorded(take)) {
        return Err(format!(
            "`{}` was not recorded with Studio, and only recordings can be joined",
            project::name_of(&other.folder)
        )
        .into());
    }
    let size = |take: &Project| [take.recording.width, take.recording.height];
    if let Some(other) = rest.iter().find(|take| size(take) != size(first)) {
        let ([a, b], [c, d]) = (size(first), size(other));
        return Err(format!(
            "the takes need one size, but `{}` is {a} x {b} and `{}` is {c} x {d}",
            project::name_of(&first.folder),
            project::name_of(&other.folder)
        )
        .into());
    }
    let named = |take: &Project| project::name_of(&take.folder);
    for (file, track, field) in [
        (MICROPHONE, "microphone", "voice"),
        (SOUND, "computer's sound", "sound"),
    ] {
        let mut with = takes.iter().filter(|take| take.folder.join(file).exists());
        if let Some(one) = with.next()
            && let Some(other) = with.find(|take| volume(take, file) != volume(one, file))
        {
            return Err(format!(
                "the {track} has another volume in `{}` than in `{}`; \
                 give `{field}` the same value in both with update_video first",
                named(one),
                named(other)
            )
            .into());
        }
    }
    let mut spoken = takes.iter().filter(|take| take.edit.narration.is_some());
    if let (Some(one), Some(other)) = (spoken.next(), spoken.next()) {
        return Err(format!(
            "`{}` and `{}` both have a voice-over and only one can be kept; \
             take one away with update_video, clear voice, first",
            named(one),
            named(other)
        )
        .into());
    }
    let filmed = takes.iter().filter(|take| take.camera().exists()).count();
    if filmed != 0 && filmed != takes.len() {
        return Err("either all takes or none need a camera".into());
    }
    let folder = project::create(library, name)?;
    let made = fill(takes, &folder);
    if let Err(error) = made {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(error);
    }
    Ok(folder)
}

fn volume(take: &Project, file: &str) -> f32 {
    if file == MICROPHONE {
        take.edit.voice
    } else {
        take.edit.sound
    }
}

fn fill(takes: &[Project], folder: &Path) -> Result<(), Problem> {
    let mut offsets = Vec::new();
    let mut length = 0.;
    for take in takes {
        offsets.push(length);
        length += take.recording.duration;
    }
    for (file, parser, muxer) in [
        (
            SCREEN,
            "h264parse config-interval=-1 ! video/x-h264,stream-format=avc3,alignment=au",
            PICTURES,
        ),
        (
            CAMERA,
            "h264parse config-interval=-1 ! video/x-h264,stream-format=avc3,alignment=au",
            PICTURES,
        ),
        (MICROPHONE, "opusparse ! audio/x-opus", SOUNDS),
        (SOUND, "opusparse ! audio/x-opus", SOUNDS),
    ] {
        let there: Vec<_> = takes
            .iter()
            .zip(&offsets)
            .map(|(take, offset)| (take.folder.join(file), *offset))
            .filter(|(path, _)| path.exists())
            .collect();
        if !there.is_empty() {
            append(&there, parser, muxer, &folder.join(file))?;
        }
    }
    let mut events = Vec::new();
    let mut named = Vec::new();
    let mut inputs = [false; 2];
    for (take, offset) in takes.iter().zip(&offsets) {
        events.extend(moved(&take.folder.join(POINTER), *offset));
        named.push(Part {
            at: *offset,
            name: take.edit.name.clone(),
        });
        named.extend(parts(&take.folder).into_iter().map(|part| Part {
            at: part.at + offset,
            ..part
        }));
        let there = [MICROPHONE, SOUND].map(|file| take.folder.join(file).exists());
        for (all, one) in inputs.iter_mut().zip(there) {
            *all |= one;
        }
    }
    pointer::write(&folder.join(POINTER), &events)?;
    project::write(&folder.join(PARTS), &named)?;
    project::write(&folder.join("inputs.json"), &inputs)?;
    let recording = Recording {
        created: jiff::Timestamp::now().as_second(),
        duration: length,
        ..takes[0].recording.clone()
    };
    project::write(&folder.join(RECORDING), &recording)?;
    let edit = together(takes, &offsets, folder)?;
    Project {
        folder: folder.to_owned(),
        recording,
        edit,
    }
    .save(&[])?;
    Ok(())
}

// The edits after each other, with the files they show or play.
fn together(takes: &[Project], offsets: &[f64], folder: &Path) -> Result<Edit, Problem> {
    let mut whole = Edit {
        name: project::name_of(folder),
        clips: Vec::new(),
        zooms: Vec::new(),
        texts: Vec::new(),
        captions: Vec::new(),
        signs: Vec::new(),
        marks: Vec::new(),
        narration: None,
        ..takes[0].edit.clone()
    };
    for (n, (take, by)) in takes.iter().zip(offsets).enumerate() {
        let edit = &take.edit;
        // Files with the same name in two takes are different ones.
        let bring = |file: &mut String| -> Result<(), Problem> {
            project::local_file(&take.folder, file)?;
            let new = format!("{}-{file}", n + 1);
            let to = folder.join(&new);
            if !to.exists() {
                std::fs::copy(take.folder.join(&*file), to)?;
            }
            *file = new;
            Ok(())
        };
        if n == 0 {
            if let project::Background::Picture { file, .. } = &mut whole.style.background {
                bring(file)?;
            }
            if let Some(file) = whole.music.as_mut().and_then(|music| music.file.as_mut()) {
                bring(file)?;
            }
        }
        for (file, volume) in [(MICROPHONE, &mut whole.voice), (SOUND, &mut whole.sound)] {
            if take.folder.join(file).exists() {
                *volume = self::volume(take, file);
            }
        }
        if let Some((id, at)) = edit.narration {
            let voice = format!("voice-{id}.wav");
            std::fs::copy(take.folder.join(&voice), folder.join(&voice))?;
            whole.narration = Some((id, at + by));
        }
        let shift = |start: &mut f64, end: &mut f64| {
            *start += by;
            *end += by;
        };
        let mut edit = edit.clone();
        for clip in &mut edit.clips {
            shift(&mut clip.start, &mut clip.end);
        }
        for zoom in &mut edit.zooms {
            shift(&mut zoom.start, &mut zoom.end);
        }
        for text in &mut edit.texts {
            shift(&mut text.start, &mut text.end);
            if let Some(file) = &mut text.picture {
                bring(file)?;
            }
        }
        for caption in &mut edit.captions {
            shift(&mut caption.start, &mut caption.end);
        }
        for sign in &mut edit.signs {
            shift(&mut sign.start, &mut sign.end);
            if let Some(anchor) = &mut sign.anchor {
                anchor[0] += by;
            }
        }
        whole.clips.append(&mut edit.clips);
        whole.zooms.append(&mut edit.zooms);
        whole.texts.append(&mut edit.texts);
        whole.captions.append(&mut edit.captions);
        whole.signs.append(&mut edit.signs);
        whole.marks.extend(edit.marks.iter().map(|mark| mark + by));
    }
    Ok(whole)
}

fn moved(file: &Path, by: f64) -> Vec<Event> {
    let Ok(text) = project::read_index(file) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&text)
        .lines()
        .map_while(|line| serde_json::from_str(line).ok())
        .map(|mut event| {
            let (Event::Move { t, .. }
            | Event::Gone { t }
            | Event::Press { t, .. }
            | Event::Scroll { t, .. }) = &mut event;
            *t += by;
            event
        })
        .collect()
}

fn append(takes: &[(PathBuf, f64)], parser: &str, muxer: &str, to: &Path) -> Result<(), Problem> {
    gst::init()?;
    let launch = |text: &str| -> Result<gst::Pipeline, Problem> {
        gst::parse::launch(text)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "not a pipeline".into())
    };
    // The muxer opens a track for pictures or for sound by what it is linked to.
    let track = parser.rsplit(" ! ").next().unwrap_or(parser);
    let writer = launch(&format!(
        "appsrc name=in format=time block=true max-bytes=33554432 ! {track} ! {muxer} ! \
         filesink name=to"
    ))?;
    writer
        .by_name("to")
        .ok_or("no file")?
        .set_property("location", to);
    let input = writer
        .by_name("in")
        .and_then(|input| input.downcast::<gst_app::AppSrc>().ok())
        .ok_or("no input")?;
    writer.set_state(gst::State::Playing)?;
    let copied = (|| -> Result<(), Problem> {
        for (file, offset) in takes {
            let reader = launch(&format!(
                "filesrc name=from ! matroskademux ! {parser} ! appsink name=out sync=false max-buffers=200"
            ))?;
            reader
                .by_name("from")
                .ok_or("no file")?
                .set_property("location", file);
            let output = reader
                .by_name("out")
                .and_then(|output| output.downcast::<gst_app::AppSink>().ok())
                .ok_or("no output")?;
            reader.set_state(gst::State::Playing)?;
            let by = gst::ClockTime::from_nseconds((offset * 1e9) as u64);
            let result = pass_on(&output, &input, by);
            let broken = reader
                .bus()
                .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]));
            reader.set_state(gst::State::Null)?;
            result?;
            if broken.is_some() {
                return Err(format!("{} cannot be read", file.display()).into());
            }
        }
        input.end_of_stream()?;
        let end = writer.bus().ok_or("no message bus")?.timed_pop_filtered(
            gst::ClockTime::from_seconds(60),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        if end.is_none_or(|message| message.type_() != gst::MessageType::Eos) {
            return Err("the takes could not be written".into());
        }
        Ok(())
    })();
    writer.set_state(gst::State::Null)?;
    copied
}

fn pass_on(
    output: &gst_app::AppSink,
    input: &gst_app::AppSrc,
    by: gst::ClockTime,
) -> Result<(), Problem> {
    while let Some(sample) = output.try_pull_sample(gst::ClockTime::from_seconds(20)) {
        let (Some(caps), Some(mut buffer)) = (sample.caps_owned(), sample.buffer_owned()) else {
            continue;
        };
        {
            let buffer = buffer.make_mut();
            buffer.set_pts(buffer.pts().map(|at| at + by));
            buffer.set_dts(buffer.dts().map(|at| at + by));
        }
        let caps = match input.caps() {
            Some(first) => like(&first, &caps),
            None => {
                quiet(input, &caps, by)?;
                caps
            }
        };
        input.push_sample(&gst::Sample::builder().caps(&caps).buffer(&buffer).build())?;
    }
    if output.is_eos() {
        Ok(())
    } else {
        Err("a take ended early".into())
    }
}

// Sound that only a later take has begins with silence, so that the file can be
// read from its start.
fn quiet(input: &gst_app::AppSrc, caps: &gst::Caps, until: gst::ClockTime) -> Result<(), Problem> {
    // One packet of silence, for one and for two channels.
    const SILENCE: [[u8; 3]; 2] = [[0xf8, 0xff, 0xfe], [0xfc, 0xff, 0xfe]];
    const EACH: gst::ClockTime = gst::ClockTime::from_mseconds(20);
    let Some(sound) = caps
        .structure(0)
        .filter(|caps| caps.name() == "audio/x-opus")
    else {
        return Ok(());
    };
    let packet = SILENCE[usize::from(sound.get::<i32>("channels") == Ok(2))];
    let mut at = gst::ClockTime::ZERO;
    while at + EACH <= until {
        let mut buffer = gst::Buffer::from_slice(packet);
        {
            let buffer = buffer.make_mut();
            buffer.set_pts(at);
            buffer.set_duration(EACH);
        }
        input.push_sample(&gst::Sample::builder().caps(caps).buffer(&buffer).build())?;
        at += EACH;
    }
    Ok(())
}

// The file keeps what its header says of the first take. Only what a decoder
// needs may be another in a later one.
fn like(first: &gst::Caps, next: &gst::Caps) -> gst::Caps {
    let mut caps = first.clone();
    if let (Some(caps), Some(next)) = (caps.make_mut().structure_mut(0), next.structure(0)) {
        for name in ["codec_data", "width", "height", "profile", "level"] {
            if let Ok(value) = next.value(name) {
                caps.set_value(name, value.clone());
            }
        }
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Reader;

    #[test]
    fn joined_takes_show_and_keep_what_each_had() -> Result<(), Problem> {
        // Its picture becomes larger and has another colour after two seconds.
        let film = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/resized.mkv");
        let library = tempfile::tempdir()?;
        let take = |name: &str| -> Result<Project, Problem> {
            let folder = project::create(library.path(), name)?;
            std::fs::copy(&film, folder.join(SCREEN))?;
            let recording = Recording {
                version: project::VERSION,
                created: 0,
                source: SourceKind::Screen,
                width: 96,
                height: 64,
                scale: 1.,
                duration: Reader::open(&film)?.duration().ok_or("no length")?,
                media: None,
            };
            project::write(&folder.join(RECORDING), &recording)?;
            pointer::write(&folder.join(POINTER), &[Event::Gone { t: 0.5 }])?;
            let mut edit = Edit::new(name.into(), &recording);
            assert!(edit.cut(3., recording.duration));
            edit.marks.push(1.);
            project::write(&folder.join(project::EDIT), &edit)?;
            Ok(Project::open(&folder)?)
        };
        let takes = [take("One")?, take("Two")?];
        let second = takes[0].recording.duration;
        let tone = gst::parse::launch(&format!(
            "audiotestsrc num-buffers=50 ! opusenc ! {SOUNDS} ! filesink name=to"
        ))?;
        let tone = tone
            .downcast::<gst::Pipeline>()
            .map_err(|_| "no pipeline")?;
        let file = takes[1].folder.join(MICROPHONE);
        tone.by_name("to")
            .ok_or("no file")?
            .set_property("location", file);
        tone.set_state(gst::State::Playing)?;
        tone.bus()
            .ok_or("no bus")?
            .timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos]);
        tone.set_state(gst::State::Null)?;
        let mut muted = takes.clone();
        std::fs::copy(
            takes[1].folder.join(MICROPHONE),
            takes[0].folder.join(MICROPHONE),
        )?;
        muted[1].edit.voice = 0.;
        assert!(join(&muted, library.path(), "Muted").is_err());
        std::fs::remove_file(takes[0].folder.join(MICROPHONE))?;
        let folder = join(&takes, library.path(), "Both")?;
        let both = Project::open(&folder)?;
        assert_eq!(both.edit.marks, [1., second + 1.]);
        assert!((both.edit.length() - 6.).abs() < 0.01);
        assert_eq!(parts(&folder)[1].at, second);
        let loud = crate::sound::wave(&folder.join(MICROPHONE));
        let first = loud.iter().position(|loud| *loud > 0.1).ok_or("silent")?;
        assert!((first as f64 / crate::sound::WAVE as f64 - second).abs() < 0.1);
        let mut film = Reader::open(&both.screen())?;
        for (t, width) in [(1., 96), (3., 176), (second + 1., 96), (second + 3., 176)] {
            assert_eq!(film.at(t).ok_or("no picture")?.width, width, "at {t}");
        }
        Ok(())
    }
}
