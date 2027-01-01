//! The recorded sound, cut and hurried like the picture.

use crate::music::{self, Samples};
use crate::project::{Clip, Edit, HOLDS, MICROPHONE, Music, SOUND};
use crate::still::Span;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Samples per second, each with a left and a right value.
pub const RATE: u32 = 48_000;

const FORMAT: &str = "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2";

type Problem = Box<dyn std::error::Error + Send + Sync>;

struct Voice {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    held: Vec<f32>,
    from: i64,
    ended: bool,
    failed: bool,
    cleaner: Option<Cleaner>,
    level: Option<Level>,
    pcm: bool,
}

struct Cleaner {
    state: Box<nnnoiseless::DenoiseState<'static>>,
    // Decoded samples that do not fill a piece yet.
    waiting: Vec<f32>,
    first: bool,
}

impl Cleaner {
    fn new() -> Self {
        Self {
            state: nnnoiseless::DenoiseState::new(),
            waiting: Vec::new(),
            first: true,
        }
    }

    fn clean(&mut self, values: impl Iterator<Item = f32>, out: &mut Vec<f32>) {
        const PIECE: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
        // The filter counts in whole steps of sixteen bits.
        const FULL: f32 = 32_768.;
        self.waiting
            .extend(values.step_by(2).map(|value| value * FULL));
        let whole = self.waiting.len() / PIECE * PIECE;
        let mut clean = [0.; PIECE];
        for piece in self.waiting[..whole].as_chunks::<PIECE>().0 {
            self.state.process_frame(&mut clean, piece);
            // Each piece comes out with the one after it.
            if !std::mem::take(&mut self.first) {
                out.extend(clean.iter().flat_map(|value| [value / FULL; 2]));
            }
        }
        self.waiting.drain(..whole);
    }
}

impl Voice {
    fn open(path: &Path) -> Result<Self, Problem> {
        gst::init()?;
        let pipeline = gst::parse::launch(&format!(
            "filesrc name=file ! decodebin ! audioconvert ! audioresample ! \
             appsink name=out sync=false max-buffers=50 caps={FORMAT}"
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline")?;
        let file = pipeline.by_name("file").ok_or("no file element")?;
        file.set_property("location", path);
        let sink = pipeline
            .by_name("out")
            .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok())
            .ok_or("no output element")?;
        pipeline.set_state(gst::State::Playing)?;
        Ok(Self {
            pipeline,
            sink,
            held: Vec::new(),
            from: 0,
            ended: false,
            failed: false,
            cleaner: None,
            level: None,
            pcm: false,
        })
    }

    fn end(&self) -> i64 {
        self.from + (self.held.len() / 2) as i64
    }

    fn pull(&mut self) {
        let sample = self.sink.try_pull_sample(gst::ClockTime::from_seconds(5));
        let received = sample.is_some();
        let Some((buffer, at)) = sample
            .and_then(|sample| sample.buffer_owned())
            .and_then(|buffer| buffer.pts().map(|at| (buffer, at)))
        else {
            self.ended = true;
            self.failed |= received
                || !self.sink.is_eos()
                || self
                    .pipeline
                    .bus()
                    .is_some_and(|bus| bus.pop_filtered(&[gst::MessageType::Error]).is_some());
            if let Some(cleaner) = &mut self.cleaner {
                cleaner.clean(std::iter::repeat_n(0., 4 * 480), &mut self.held);
            }
            return;
        };
        // Narration is one contiguous PCM stream. Its first sample belongs
        // exactly at the anchor, independent of packet timestamps.
        let at = if self.pcm && !self.held.is_empty() {
            self.end()
        } else if self.pcm && self.from == 0 {
            0
        } else {
            (at.nseconds() as f64 / 1e9 * f64::from(RATE)).round() as i64
        };
        let Ok(data) = buffer.map_readable() else {
            self.failed = true;
            self.ended = true;
            return;
        };
        let values = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let mut waiting = 0;
        if let Some(cleaner) = &self.cleaner {
            waiting = cleaner.waiting.len() + if cleaner.first { 0 } else { 480 };
        }
        if self.held.is_empty() && waiting == 0 {
            self.from = at;
        }
        // Sound missing from the file is silence.
        let gap = at - self.end() - waiting as i64;
        let quiet = std::iter::repeat_n(0., gap.max(0) as usize * 2);
        let values = quiet.chain(values.skip((-gap).max(0) as usize * 2));
        match &mut self.cleaner {
            Some(cleaner) => cleaner.clean(values, &mut self.held),
            None => self.held.extend(values),
        }
    }

    // Adds the samples from `at` on to `out`.
    fn add(&mut self, at: i64, volume: f32, out: &mut [f32]) {
        const BEHIND: i64 = 4096;
        if at < self.from - BEHIND || at > self.end() + i64::from(RATE) * 2 {
            let to = (at - BEHIND).max(0) as f64 / f64::from(RATE);
            let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
            let to = gst::ClockTime::from_nseconds((to * 1e9) as u64);
            if self.pipeline.seek_simple(flags, to).is_ok() {
                self.held.clear();
                if self.pcm {
                    self.from = (at - BEHIND).max(0);
                }
                self.ended = false;
                if let Some(cleaner) = &mut self.cleaner {
                    *cleaner = Cleaner::new();
                }
            }
        }
        let until = at
            + (out.len() / 2) as i64
            + if self.level.is_some() {
                i64::from(RATE) * 3 / 2
            } else {
                0
            };
        while !self.ended && (self.held.is_empty() || self.end() < until) {
            self.pull();
        }
        for (n, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if let Ok(i) = usize::try_from(at + n as i64 - self.from)
                && let Some(held) = self.held.get(i * 2..i * 2 + 2)
            {
                let volume = volume
                    * self
                        .level
                        .as_mut()
                        .map_or(1., |level| level.gain(&self.held[i * 2..]));
                pair[0] += held[0] * volume;
                pair[1] += held[1] * volume;
            }
        }
        let old = (at - BEHIND - self.from).clamp(0, (self.held.len() / 2) as i64);
        if old > i64::from(RATE) {
            self.held.drain(..old as usize * 2);
            self.from += old;
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Parts that are too fast or too slow to be heard.
#[must_use]
pub fn silent(clip: &Clip) -> bool {
    clip.still || clip.speed > 2.5 || clip.speed <= HOLDS
}

// A phrase estimate looks through pauses so gain can settle before the
// next word. Silence holds the previous gain rather than amplifying noise.
struct Level {
    current: f32,
    target: f32,
    left: usize,
}
impl Level {
    fn new() -> Self {
        Self {
            current: 1.,
            target: 1.,
            left: 0,
        }
    }
    fn gain(&mut self, ahead: &[f32]) -> f32 {
        if self.left == 0 {
            self.left = RATE as usize / 20;
            let peak = ahead
                .iter()
                .take(RATE as usize * 3)
                .fold(0f32, |p, x| p.max(x.abs()));
            if peak > 0.006 {
                self.target = (0.31 / peak).clamp(0.35, 5.);
            }
        }
        self.left -= 1;
        // Less than 1.2 dB per 100 ms at 48 kHz.
        const STEP: f32 = 1.000027;
        self.current = self.target.clamp(self.current / STEP, self.current * STEP);
        self.current
    }
}

/// The sound of the finished video.
pub struct Mix {
    narration: Option<(Voice, i64)>,
    even: bool,

    voices: Vec<(Voice, f32)>,
    clips: Vec<Clip>,
    // Samples given out so far.
    at: u64,
    stretch: Stretch,
    band: Option<Band>,
    // The sound of a click, and the samples at which it starts.
    taps: (Samples, Vec<u64>),
}

/// Whether the finished video has a sound besides the recorded ones.
#[must_use]
pub fn added(edit: &Edit) -> bool {
    edit.narration.is_some() || edit.style.click_sound || edit.music.is_some()
}

#[test]
fn an_absent_input_needs_an_explicit_mute() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    crate::project::write(&folder.join("inputs.json"), &[true, false]).unwrap();
    let recording = crate::project::Recording {
        version: crate::project::VERSION,
        created: 0,
        source: crate::project::SourceKind::Screen,
        width: 320,
        height: 240,
        scale: 1.,
        duration: 1.,
        media: None,
    };
    let mut edit = Edit::new("Take".into(), &recording);
    assert!(Mix::for_export(folder, &edit, &[]).is_err());
    edit.voice = 0.;
    assert!(Mix::for_export(folder, &edit, &[]).is_ok());
}

pub(crate) fn recorded_inputs(folder: &Path) -> [bool; 2] {
    crate::project::read_index(&folder.join("inputs.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

impl Mix {
    /// `None` when there is nothing to hear.
    #[must_use]
    pub fn open(folder: &Path, edit: &Edit, clicks: &[f64], from: f64) -> Option<Self> {
        let voices: Vec<_> = [(MICROPHONE, edit.voice), (SOUND, edit.sound)]
            .into_iter()
            .filter(|(file, volume)| *volume > 0. && folder.join(file).exists())
            .filter_map(|(file, volume)| {
                let mut voice = Voice::open(&folder.join(file)).ok()?;
                voice.level = (edit.even
                    && (file == MICROPHONE || !folder.join(MICROPHONE).exists()))
                .then(Level::new);
                voice.cleaner = (edit.clean && file == MICROPHONE).then(Cleaner::new);
                Some((voice, volume))
            })
            .collect();
        let band = edit.music.as_ref();
        let band = band.and_then(|music| Band::new(folder, edit, music));
        let heard = |click: &&f64| {
            let mut clips = edit.clips.iter().filter(|clip| !silent(clip));
            clips.any(|clip| (clip.start..clip.end).contains(click))
        };
        let taps = if edit.style.click_sound {
            let kept = clicks.iter().filter(heard);
            kept.map(|t| (edit.video_time(*t) * f64::from(RATE)) as u64)
                .collect()
        } else {
            Vec::new()
        };
        let narration = edit.voice_start().and_then(|(id, offset)| {
            let mut voice = Voice::open(&folder.join(format!("voice-{id}.wav"))).ok()?;
            voice.pcm = true;
            voice.level = edit.even.then(Level::new);
            Some((voice, (offset * f64::from(RATE)).round() as i64))
        });
        let nothing = narration.is_none() && voices.is_empty() && band.is_none() && taps.is_empty();
        (!nothing).then(|| Self {
            band,
            narration,
            even: edit.even,

            taps: (music::click(), taps),
            voices,
            clips: edit.clips.clone(),
            at: (from.max(0.) * f64::from(RATE)) as u64,
            stretch: Stretch::default(),
        })
    }

    pub(crate) fn for_export(
        folder: &Path,
        edit: &Edit,
        clicks: &[f64],
    ) -> Result<Option<Self>, ()> {
        let inputs = recorded_inputs(folder);
        let mut expected = 0;
        for ((file, volume), required) in [(MICROPHONE, edit.voice), (SOUND, edit.sound)]
            .into_iter()
            .zip(inputs)
        {
            if volume > 0. && (required || folder.join(file).try_exists().map_err(|_| ())?) {
                expected += 1;
            }
        }
        let mix = Self::open(folder, edit, clicks, 0.);
        if expected != mix.as_ref().map_or(0, |m| m.voices.len())
            || edit.voice_start().is_some() != mix.as_ref().is_some_and(|m| m.narration.is_some())
            || edit.music.is_some() != mix.as_ref().is_some_and(|m| m.band.is_some())
        {
            return Err(());
        }
        Ok(mix)
    }

    pub(crate) fn failed(&self) -> bool {
        self.voices.iter().any(|(v, _)| v.failed)
            || self.narration.as_ref().is_some_and(|(v, _)| v.failed)
            || self
                .band
                .as_ref()
                .is_some_and(|b| matches!(&b.tune, Err((v, _)) if v.failed))
    }

    /// The next `count` samples; silence after the end.
    pub fn next(&mut self, count: usize) -> Vec<f32> {
        let rate = f64::from(RATE);
        let mut out = vec![0.; count * 2];
        let mut before = 0;
        for (n, clip) in self.clips.iter().enumerate() {
            let length = (clip.length() * rate) as u64;
            let (start, end) = (before, before + length);
            before = end;
            let from = self.at.max(start);
            let to = (self.at + count as u64).min(end);
            if from >= to || silent(clip) {
                continue;
            }
            let part = &mut out[(from - self.at) as usize * 2..(to - self.at) as usize * 2];
            let voices = &mut self.voices;
            let mut read = |at: i64, out: &mut [f32]| {
                for (voice, volume) in voices.iter_mut() {
                    voice.add(at, *volume, out);
                }
            };
            let source = (clip.start * rate) as i64;
            let into = from - start;
            if clip.speed == 1. {
                read(source + into as i64, part);
            } else {
                self.stretch
                    .read((n, into), source, clip.speed, part, &mut read);
            }
            // Cuts would click without a short fade.
            let fade = 240;
            for (i, pair) in part.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let i = into + i as u64;
                let edge = i.min(length - i.min(length));
                if edge < fade {
                    let level = edge as f32 / fade as f32;
                    pair[0] *= level;
                    pair[1] *= level;
                }
            }
        }
        let (tap, starts) = &self.taps;
        let long = (tap.len() / 2) as u64;
        for &start in starts {
            if start < self.at + count as u64 && start + long > self.at {
                for (n, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let into = (self.at + n as u64).checked_sub(start);
                    if let Some(i) = into.filter(|i| *i < long) {
                        pair[0] += tap[i as usize * 2];
                        pair[1] += tap[i as usize * 2 + 1];
                    }
                }
            }
        }
        if let Some(band) = &mut self.band {
            band.play(self.at, &mut out);
        }
        if let Some((voice, offset)) = &mut self.narration {
            let skip = (*offset - self.at as i64).clamp(0, count as i64) as usize;
            if skip < count {
                voice.add((self.at as i64 - *offset).max(0), 1., &mut out[skip * 2..]);
            }
        }
        // Apply the same envelope to both channels and to all layers.
        let mut start = 0;
        for clip in &self.clips {
            let end = start + (clip.length() * rate) as u64;
            let a = start.max(self.at);
            let b = end.min(self.at + count as u64);
            let audio = clip.audio;
            for t in a..b {
                let i = ((t - self.at) * 2) as usize;
                let pair = &mut out[i..i + 2];
                let ramp = |samples: u64, seconds: f32| {
                    if seconds <= 0. {
                        1.
                    } else {
                        (samples as f32 / (seconds * RATE as f32)).min(1.)
                    }
                };
                let mut gain = if audio.muted {
                    0.
                } else {
                    audio.volume
                        * ramp(t - start, audio.fade_in)
                        * ramp(end - t - 1, audio.fade_out)
                };
                if self.even {
                    let peak = pair[0].abs().max(pair[1].abs());
                    // Limit stereo peaks together, leaving headroom for
                    // codec overshoot and stereo downmix.
                    if peak * gain > 0.65 {
                        gain = 0.65 / peak;
                    }
                }
                for v in pair {
                    *v *= gain;
                }
            }
            start = end;
            if start >= self.at + count as u64 {
                break;
            }
        }
        self.at += count as u64;
        for value in &mut out {
            *value = value.clamp(-1., 1.);
        }
        out
    }
}

struct Band {
    tune: Result<Samples, (Voice, i64)>,
    volume: f32,
    // Where somebody speaks, and the length, in seconds of the video.
    spoken: Vec<Span>,
    length: f64,
}

impl Band {
    fn new(folder: &Path, edit: &Edit, music: &Music) -> Option<Self> {
        let tune = match &music.file {
            Some(file) => {
                let voice = Voice::open(&folder.join(file)).ok()?;
                let bus = voice.pipeline.bus()?;
                bus.timed_pop_filtered(
                    gst::ClockTime::from_seconds(3),
                    &[gst::MessageType::AsyncDone, gst::MessageType::Error],
                );
                let long = voice.pipeline.query_duration::<gst::ClockTime>()?;
                let long = long.nseconds() as f64 / 1e9 * f64::from(RATE);
                Err((voice, (long as i64).max(1)))
            }
            None => Ok(music::tune(music.tune)),
        };
        let mut spoken: Vec<Span> = Vec::new();
        if edit.voice > 0. {
            for clip in edit.clips.iter().filter(|clip| !silent(clip)) {
                for [start, end] in spoken_in(&folder.join(MICROPHONE)).iter() {
                    let (start, end) = (start.max(clip.start), end.min(clip.end));
                    if start < end {
                        let [start, end] = [start, end - 0.001].map(|t| edit.video_time(t));
                        match spoken.last_mut() {
                            // It does not swell up in every breath.
                            Some(last) if start - last[1] < 1.4 => last[1] = last[1].max(end),
                            _ => spoken.push([start, end]),
                        }
                    }
                }
            }
        }
        Some(Self {
            tune,
            volume: music.volume,
            spoken,
            length: edit.length(),
        })
    }

    // How loud it is at `t` seconds of the video.
    fn level(&self, t: f64) -> f32 {
        const UNDER: f64 = 0.24;
        let ease = |x: f64| {
            let x = x.clamp(0., 1.);
            x * x * (3. - 2. * x)
        };
        let over =
            |[start, end]: &Span| ease((t - start) / 0.35 + 1.).min(ease((end - t) / 0.8 + 1.));
        let speech = self.spoken.iter().map(over).fold(0., f64::max);
        let ends = ease(t / 0.4 + 0.2) * ease((self.length - t) / 1.8);
        (ends * (1. - (1. - UNDER) * speech)) as f32 * self.volume
    }

    fn play(&mut self, at: u64, out: &mut [f32]) {
        const PART: usize = 256;
        for (n, part) in out.chunks_mut(PART * 2).enumerate() {
            let at = at + (n * PART) as u64;
            let count = part.len() / 2;
            let mut heard = [0.; PART * 2];
            match &mut self.tune {
                Ok(tune) => {
                    let long = tune.len() / 2;
                    for i in 0..count {
                        let from = (at as usize + i) % long * 2;
                        heard[i * 2..i * 2 + 2].copy_from_slice(&tune[from..from + 2]);
                    }
                }
                Err((voice, long)) => voice.add(at as i64 % *long, 1., &mut heard[..count * 2]),
            }
            let time = |at: u64| at as f64 / f64::from(RATE);
            let ends = [time(at), time(at + count as u64)].map(|t| self.level(t));
            for i in 0..count {
                let level = ends[0] + (ends[1] - ends[0]) * i as f32 / count as f32;
                part[i * 2] += heard[i * 2] * level;
                part[i * 2 + 1] += heard[i * 2 + 1] * level;
            }
        }
    }
}

// Plays faster or slower at the same pitch, by laying short pieces of the
// sound over each other where they fit best.
#[derive(Default)]
struct Stretch {
    clip: usize,
    // Samples of the clip made so far, and those not yet given out.
    made: u64,
    ready: Vec<f32>,
    tail: Vec<f32>,
}

impl Stretch {
    const HOP: usize = 960;
    const SEARCH: usize = 480;

    fn read(
        &mut self,
        (clip, into): (usize, u64),
        source: i64,
        speed: f64,
        out: &mut [f32],
        read: &mut impl FnMut(i64, &mut [f32]),
    ) {
        let next = self.made - (self.ready.len() / 2) as u64;
        if clip != self.clip || into != next {
            *self = Self {
                clip,
                made: into,
                ..Self::default()
            };
        }
        while self.ready.len() < out.len() {
            self.piece(source, speed, read);
        }
        out.copy_from_slice(&self.ready[..out.len()]);
        self.ready.drain(..out.len());
    }

    fn piece(&mut self, source: i64, speed: f64, read: &mut impl FnMut(i64, &mut [f32])) {
        let place = source + (self.made as f64 * speed) as i64 - Self::SEARCH as i64;
        let mut heard = vec![0.; (Self::HOP * 2 + Self::SEARCH * 2) * 2];
        read(place, &mut heard);
        let fit = |by: usize| -> f32 {
            let pairs = heard[by * 2..].iter().zip(&self.tail).step_by(8);
            pairs.map(|(a, b)| a * b).sum()
        };
        let by = if self.tail.is_empty() {
            Self::SEARCH
        } else {
            (0..=Self::SEARCH * 2)
                .step_by(4)
                .max_by(|a, b| fit(*a).total_cmp(&fit(*b)))
                .unwrap_or(Self::SEARCH)
        };
        let piece = &heard[by * 2..][..Self::HOP * 4];
        for i in 0..Self::HOP {
            let rise = i as f32 / Self::HOP as f32;
            for side in 0..2 {
                let old = self.tail.get(i * 2 + side).map_or(0., |v| v * (1. - rise));
                let new = piece[i * 2 + side];
                let new = if self.tail.is_empty() {
                    new
                } else {
                    new * rise
                };
                self.ready.push(old + new);
            }
        }
        self.tail = piece[Self::HOP * 2..].to_vec();
        self.made += Self::HOP as u64;
    }
}

/// Plays the sound of the finished video until it is dropped.
pub struct Speaker {
    stop: Arc<AtomicBool>,
}

impl Speaker {
    #[must_use]
    pub fn play(folder: &Path, edit: &Edit, clicks: &[f64], from: f64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (folder, edit, stopped) = (folder.to_owned(), edit.clone(), stop.clone());
        let clicks = clicks.to_owned();
        std::thread::spawn(move || {
            // The device takes this long to start.
            const DELAY: f64 = 0.06;
            if let Some(mix) = Mix::open(&folder, &edit, &clicks, from + DELAY)
                && let Err(error) = speak(mix, &stopped)
            {
                eprintln!("no sound: {error}");
            }
        });
        Self { stop }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn speak(mut mix: Mix, stop: &AtomicBool) -> Result<(), Problem> {
    let pipeline = gst::parse::launch(&format!(
        "appsrc name=in format=time block=true max-time=80000000 max-bytes=0 max-buffers=0 \
         caps={FORMAT} ! audioconvert ! pulsesink client-name=Studio buffer-time=80000"
    ))?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "not a pipeline")?;
    let source = pipeline
        .by_name("in")
        .and_then(|source| source.downcast::<gst_app::AppSrc>().ok())
        .ok_or("no input element")?;
    pipeline.set_state(gst::State::Playing)?;
    let mut count = 0;
    while !stop.load(Ordering::Relaxed) {
        let samples = 960;
        let buffer = buffer(&mix.next(samples), count);
        count += samples as u64;
        if source.push_buffer(buffer).is_err() {
            break;
        }
    }
    pipeline.set_state(gst::State::Null)?;
    Ok(())
}

/// Packs samples that start at sample `at`.
#[must_use]
pub fn buffer(values: &[f32], at: u64) -> gst::Buffer {
    let bytes: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let time = |n: u64| gst::ClockTime::from_nseconds(n * 1_000_000_000 / u64::from(RATE));
    let mut buffer = gst::Buffer::from_mut_slice(bytes);
    if let Some(buffer) = buffer.get_mut() {
        buffer.set_pts(time(at));
        buffer.set_duration(time(at + values.len() as u64 / 2) - time(at));
    }
    buffer
}

#[must_use]
pub fn format() -> gst::Caps {
    use std::str::FromStr as _;
    gst::Caps::from_str(FORMAT).unwrap_or_else(|_| gst::Caps::new_any())
}

/// Whether there is sound in a file.
#[must_use]
pub fn plays(file: &Path) -> bool {
    Voice::open(file).is_ok_and(|mut voice| {
        voice.add(0, 1., &mut vec![0.; RATE as usize / 5]);
        voice.end() > 0
    })
}

/// Parts of a second whose loudness is judged together.
pub const WAVE: usize = 20;

/// How loud a sound file is, [`WAVE`] times a second.
#[must_use]
pub fn wave(file: &Path) -> Vec<f32> {
    const PART: usize = RATE as usize / WAVE;
    let Some(mut voice) = file.exists().then(|| Voice::open(file).ok()).flatten() else {
        return Vec::new();
    };
    let mut loudness = Vec::new();
    loop {
        let mut part = vec![0.; PART * 2];
        voice.add((loudness.len() * PART) as i64, 1., &mut part);
        if voice.ended && voice.end() <= (loudness.len() * PART) as i64 {
            return loudness;
        }
        let sum: f32 = part.iter().map(|value| value * value).sum();
        loudness.push((sum / part.len() as f32).sqrt());
    }
}

/// Where somebody speaks into the microphone.
#[must_use]
pub fn spoken(file: &Path) -> Vec<Span> {
    let loudness = wave(file);
    let mut sorted = loudness.clone();
    sorted.sort_by(f32::total_cmp);
    let noise = sorted.get(sorted.len() / 10).copied().unwrap_or(0.);
    let enough = (noise * 3.5).max(0.006);
    let each = 1. / WAVE as f64;
    loudness
        .iter()
        .enumerate()
        .filter(|(_, loud)| **loud > enough)
        // Quiet beginnings and ends of words belong to them.
        .map(|(n, _)| {
            [
                (n as f64 * each - 0.15).max(0.),
                (n + 1) as f64 * each + 0.2,
            ]
        })
        .collect()
}

// The same as [`spoken`]; a recorded file never changes.
fn spoken_in(file: &Path) -> Arc<[Span]> {
    static LAST: Mutex<Option<(PathBuf, Arc<[Span]>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    match &*last {
        Some((known, spans)) if known == file => spans.clone(),
        _ => {
            let spans: Arc<[Span]> = spoken(file).into();
            *last = Some((file.to_owned(), spans.clone()));
            spans
        }
    }
}

/// Stretches of a voice as mono samples, one kept of every `every`.
#[must_use]
pub fn voice(file: &Path, stretches: &[Span], every: u32) -> Vec<Vec<i16>> {
    let Ok(mut voice) = Voice::open(file) else {
        return vec![Vec::new(); stretches.len()];
    };
    stretches
        .iter()
        .map(|[start, end]| {
            let count = ((end - start) * f64::from(RATE)) as usize;
            let mut part = vec![0.; count * 2];
            voice.add((start * f64::from(RATE)) as i64, 1., &mut part);
            part.chunks_exact(every as usize * 2)
                .map(|values| {
                    let middle = values.iter().sum::<f32>() / values.len() as f32;
                    (middle.clamp(-1., 1.) * 32_767.) as i16
                })
                .collect()
        })
        .collect()
}

/// A new file per take keeps earlier narration available to Undo.
pub struct Narration {
    pipeline: gst::Pipeline,
    path: PathBuf,
    track: (u64, f64),
    kept: bool,
}
pub(crate) fn interrupted_voice(folder: &Path) -> Option<(u64, f64)> {
    let bytes = crate::project::read_index(&folder.join("pending-voice.json")).ok()?;
    let track: (u64, f64) = serde_json::from_slice(&bytes).ok()?;
    (folder
        .join(format!("voice-{}.wav", track.0))
        .metadata()
        .ok()?
        .len()
        > 44)
        .then_some(track)
}
/// Copies a voice-over made elsewhere into a recording's folder.
///
/// # Errors
///
/// Fails when the file holds no sound or cannot be written.
pub fn copy_voice(from: &Path, into: &Path) -> Result<PathBuf, Problem> {
    gst::init()?;
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as u64;
    let path = into.join(format!("voice-{id}.wav"));
    let pipeline = gst::parse::launch(
        "filesrc name=from ! decodebin ! audioconvert ! audioresample ! \
         audio/x-raw,format=S16LE,channels=1,rate=48000 ! wavenc ! filesink name=to",
    )?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "not a pipeline")?;
    for (name, file) in [("from", from), ("to", &path)] {
        pipeline
            .by_name(name)
            .ok_or("no file")?
            .set_property("location", file);
    }
    pipeline.set_state(gst::State::Playing)?;
    let end = pipeline.bus().ok_or("no message bus")?.timed_pop_filtered(
        gst::ClockTime::from_seconds(120),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    );
    pipeline.set_state(gst::State::Null)?;
    if end.is_none_or(|message| message.type_() != gst::MessageType::Eos) || !plays(&path) {
        let _ = std::fs::remove_file(&path);
        return Err("no sound in the file".into());
    }
    Ok(path)
}

impl Narration {
    pub fn start(folder: &Path, at: f64) -> Result<Self, Problem> {
        gst::init()?;
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos() as u64;
        let path = folder.join(format!("voice-{id}.wav"));
        std::fs::File::create_new(&path)?;
        let pipeline=gst::parse::launch("pulsesrc client-name=Studio ! audioconvert ! audioresample ! audio/x-raw,format=S16LE,channels=1,rate=48000 ! wavenc ! filesink name=file buffer-mode=unbuffered")?.downcast::<gst::Pipeline>().map_err(|_|"pipeline")?;
        pipeline
            .by_name("file")
            .ok_or("file")?
            .set_property("location", &path);
        let take = Self {
            pipeline,
            path,
            track: (id, at),
            kept: false,
        };
        crate::project::write(&folder.join("pending-voice.json"), &take.track)?;
        take.pipeline.set_state(gst::State::Playing)?;
        Ok(take)
    }
    pub fn finish(&mut self) -> Option<(u64, f64)> {
        if !self.pipeline.send_event(gst::event::Eos::new()) {
            return None;
        }
        let msg = self.pipeline.bus()?.timed_pop_filtered(
            gst::ClockTime::from_seconds(2),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        )?;
        self.pipeline.set_state(gst::State::Null).ok()?;
        self.kept = msg.type_() == gst::MessageType::Eos && self.path.metadata().ok()?.len() > 44;
        self.kept.then_some(self.track)
    }
}
impl Drop for Narration {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        if !self.kept && self.path.metadata().is_ok_and(|m| m.len() <= 44) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
