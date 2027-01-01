//! Finds the parts of a recording in which nothing happens and shortens them.

use crate::activity::{Activity, Deed};
use crate::pointer::{PointerPath, Track};
use crate::project::{Clip, Edit, MICROPHONE, Project, SOUND};
use crate::sound;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::path::Path;

// What stays before the first and after the last thing that happens.
const BEFORE: f64 = 0.35;
const AFTER: f64 = 0.35;
/// How long the last picture stays, for the camera to show everything once more.
pub const REST: f64 = 1.;
const HELD: f64 = 0.1;
const SEE: f64 = 0.35;
const BREATHE: f64 = 0.12;
const BURST: f64 = 1.5;
// How long the first page is shown before the next one comes.
const TITLE: f64 = 2.2;
const SHADE: f64 = 0.7;
// What the rest of a pause lasts, and how fast it may run for that.
const LEFT: f64 = 0.10;
const FASTEST: f64 = 16.; // Maximum playback rate in a saved project.
// Keyboard work that takes longer than this is hurried, the more the longer it
// takes, though not beyond reading.
const TYPED: f64 = 2.5;
const BRIEF: f64 = 1.3;
const HURRIED: [f64; 2] = [1.5, 2.25];
// What keeps its speed at both ends of it, and after something new appears.
const BEGIN: f64 = 0.25;
const FINISH: f64 = 0.4;
const NEWS: f64 = 0.7;
const JOINED: f64 = 0.9;

/// A stretch of recording seconds.
pub type Span = [f64; 2];

/// Where something happens, and where that is long keyboard work in silence.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Busy {
    pub all: Vec<Span>,
    pub typing: Vec<Span>,
    /// What is missing after the last change to read its text.
    pub unread: f64,
    /// When the pointer sets off for the button that stops the recording.
    pub leaving: Option<f64>,
}

/// Where something happens: the picture changes, the pointer moves or clicks, or
/// somebody types or speaks.
#[must_use]
pub fn busy(project: &Project, track: &Track, path: &PointerPath, clicks: &[f64]) -> Busy {
    let frames = packets(&project.screen()).unwrap_or_default();
    let mut spans = merge(changes(&frames));
    if let Some(activity) = &track.activity {
        let within = |span: &Span| {
            let mut blinks = activity.blinks.iter();
            blinks.any(|b| b[0] - 0.1 < span[0] && span[1] < b[1] + 0.1)
        };
        spans.retain(|span| !within(span));
    }
    // A final click can open another page after the pointer has already
    // left for Stop. Keep its response through the last changed frame,
    // bounded so an unrelated animation cannot keep the whole tail.
    let result = clicks
        .last()
        .map(|&press| result_end(&spans, press, project.recording.duration));
    // A window that gets the keyboard changes its shade before anything starts.
    if let Some(moved) = path.rests.first().map(|rest| rest.end) {
        while let [first, second, ..] = spans[..]
            && first[1] < moved
            && first[1] - first[0] < SHADE
            && second[0] - first[1] > SHADE
        {
            spans.remove(0);
        }
    }
    let mut from = 0.;
    for rest in &path.rests {
        spans.push([from, rest.start]);
        from = rest.end;
    }
    if from > 0. {
        // The last way of the pointer leads to the button that stops.
        spans.retain(|[start, _]| *start < from);
    } else if !path.points.is_empty() {
        spans.push([from, project.recording.duration]);
    }
    spans.extend(clicks.iter().map(|&t| [t, t + 0.1]));
    if let (Some(&press), Some(end)) = (clicks.last(), result) {
        spans.push([press, end]);
    }
    spans.extend(&track.typing);
    if let Some(activity) = &track.activity {
        // Pointer rests and packet sizes cannot tell us whether somebody is
        // working at the keyboard. Restore visual evidence after both filters.
        spans.extend_from_slice(&activity.changed);
        // A form can submit without a click. Keep the local response.
        spans.extend(
            activity
                .opened
                .iter()
                .filter(|d| {
                    track
                        .typing
                        .iter()
                        .any(|t| d.start >= t[1] && d.start - t[1] < 2.)
                })
                .map(|d| [d.start, d.end]),
        );
    }
    let spoken = sound::spoken(&project.folder.join(MICROPHONE));
    let typing = track.activity.as_ref().map_or(Vec::new(), |activity| {
        let mut apart = spoken.clone();
        apart.extend(sound::spoken(&project.folder.join(SOUND)));
        apart.extend(clicks.iter().map(|t| [t - 0.3, t + NEWS]));
        let mut from = 0.;
        for rest in &path.rests {
            apart.push([from, rest.start]);
            from = rest.end;
        }
        if !path.points.is_empty() {
            apart.push([from, project.recording.duration]);
        }
        working(activity, apart)
    });
    spans.extend(spoken);
    let leaving = path
        .rests
        .last()
        .map(|rest| result.map_or(rest.end, |end| rest.end.max(end + AFTER)));
    let mut all = merge(spans);
    let mut unread = 0.;
    if let Some(activity) = &track.activity {
        let ends = all.clone();
        let stop = leaving.unwrap_or(project.recording.duration);
        // A first page that makes way for another has to be read too.
        if let Some(first) = ends.first()
            && activity
                .pages
                .iter()
                .any(|p| (p.start - first[0]).abs() < 0.3 && p.area.share() > 0.8)
        {
            all.push([(first[0] - TITLE).max(0.), first[0]]);
        }
        let mut read = 0_f64;
        for (n, &[start, end]) in ends.iter().enumerate() {
            if end > stop && n > 0 {
                break;
            }
            let next = ends.get(n + 1).map_or(f64::MAX, |next| next[0]);
            let time = activity.reading([start.max(end - BURST), end + 0.1]);
            // What changes slightly meanwhile leaves no less to read.
            read = if time > 0. || end - start > 0.3 {
                end + time
            } else {
                read.max(end)
            };
            let until = read.min(next).min(stop.max(end));
            unread = read - until;
            all.push([end, until]);
        }
        all = merge(all);
    }
    Busy {
        all,
        typing,
        unread,
        leaving,
    }
}

// Long series of small changes while nothing else happens.
fn working(activity: &Activity, mut apart: Vec<Span>) -> Vec<Span> {
    let large = |deed: &&Deed| deed.area.width() > 0.2 && deed.area.height() > 0.14;
    let news = activity.opened.iter().filter(large);
    let news = news.chain(&activity.pages).chain(&activity.scrolls);
    apart.extend(news.map(|deed| [deed.start - 0.1, deed.end + NEWS]));
    // Letters come one after the other. What changes all the time is a result.
    let typed = |span: &Span| {
        let mut typing = activity.typing.iter();
        typing.any(|deed| deed.start < span[1] && deed.end > span[0])
    };
    let lasting = activity.changed.iter().filter(|s| s[1] - s[0] > 0.6);
    apart.extend(lasting.filter(|s| !typed(s)).map(|s| [s[0], s[1] + NEWS]));

    let mut runs: Vec<Span> = Vec::new();
    for &[start, end] in &activity.changed {
        match runs.last_mut() {
            Some(last) if start - last[1] < JOINED => last[1] = end,
            _ => runs.push([start, end]),
        }
    }
    for [from, to] in merge(apart) {
        runs = runs
            .into_iter()
            .flat_map(|[start, end]| [[start, end.min(from)], [start.max(to), end]])
            .filter(|[start, end]| end > start)
            .collect();
    }
    // One pace for all of it, unless none takes long.
    let longest = runs.iter().map(|[start, end]| end - start);
    let least = if longest.fold(0., f64::max) > TYPED {
        BRIEF
    } else {
        f64::MAX
    };
    runs.retain(|[start, end]| end - start > least);
    runs
}

fn result_end(changes: &[Span], press: f64, duration: f64) -> f64 {
    let limit = (press + 2.).min(duration);
    changes
        .iter()
        .filter(|[start, end]| *start <= limit && *end >= press)
        .map(|span| span[1])
        .fold(press + 0.1, f64::max)
        .min(limit)
}

#[test]
fn last_click_waits_for_the_result_but_never_past_stop() {
    let changes = [[1., 1.1], [1.8, 2.1], [4., 5.]];
    assert_eq!(result_end(&changes, 1., 6.), 2.1);
    assert_eq!(result_end(&changes, 1., 2.), 2.);
}

// Encoded pictures that differ from the one before need more bytes than
// those that repeat it, so nothing has to be decoded.
fn changes(all: &[Packet]) -> Vec<Span> {
    // The picture after a complete one only makes that one finer.
    let packets: Vec<&Packet> = all
        .windows(2)
        .filter(|pair| pair[0].delta && pair[1].delta)
        .map(|pair| &pair[1])
        .collect();
    let mut sizes: Vec<usize> = packets.iter().map(|packet| packet.size).collect();
    sizes.sort_unstable();
    let Some(&quiet) = sizes.get(sizes.len() / 20) else {
        return Vec::new();
    };
    let enough = quiet * 2 + 400;
    packets
        .iter()
        .filter(|packet| packet.size > enough)
        .map(|packet| [packet.at, packet.at + 0.05])
        .collect()
}

struct Packet {
    at: f64,
    size: usize,
    // Stored as the difference to the one before.
    delta: bool,
}

/// The time of the last picture, which a file that was cut short does not state.
#[must_use]
pub fn last(screen: &Path) -> Option<f64> {
    let mut last = None;
    scan(screen, |packet| {
        last = Some(packet.at.max(last.unwrap_or(0.)));
        true
    })?;
    last
}

// When a picture is stored that does not need the ones before.
pub(crate) fn complete(screen: &Path) -> Vec<f64> {
    let packets = packets(screen).unwrap_or_default().into_iter();
    packets.filter(|p| !p.delta).map(|p| p.at).collect()
}

fn packets(screen: &Path) -> Option<Vec<Packet>> {
    let mut found = Vec::new();
    scan(screen, |packet| {
        if found.len() == crate::project::MAX_VIDEO_PACKETS {
            return false;
        }
        found.push(packet);
        true
    })?;
    Some(found)
}

fn scan(screen: &Path, mut visit: impl FnMut(Packet) -> bool) -> Option<()> {
    gst::init().ok()?;
    let pipeline =
        gst::parse::launch("filesrc name=file ! matroskademux ! appsink name=out sync=false")
            .ok()?
            .downcast::<gst::Pipeline>()
            .ok()?;
    pipeline.by_name("file")?.set_property("location", screen);
    let sink = pipeline
        .by_name("out")?
        .downcast::<gst_app::AppSink>()
        .ok()?;
    if pipeline.set_state(gst::State::Playing).is_ok() {
        while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_seconds(5)) {
            let Some(buffer) = sample.buffer() else {
                continue;
            };
            if let Some(at) = buffer.pts() {
                if !visit(Packet {
                    at: at.nseconds() as f64 / 1e9,
                    size: buffer.size(),
                    delta: buffer.flags().contains(gst::BufferFlags::DELTA_UNIT),
                }) {
                    let _ = pipeline.set_state(gst::State::Null);
                    return None;
                }
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    Some(())
}

/// Puts spans in order and joins those that touch.
#[must_use]
pub fn merge(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|[start, end]| end > start);
    spans.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut merged: Vec<Span> = Vec::new();
    for [start, end] in spans {
        match merged.last_mut() {
            Some(last) if start - last[1] < 0.1 => last[1] = last[1].max(end),
            _ => merged.push([start, end]),
        }
    }
    merged
}

/// What the app hurries through by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hurry {
    /// Quiet stretches run faster, including at the beginning and end.
    pub still: bool,
    pub typing: bool,
}

impl Hurry {
    #[must_use]
    pub fn of(edit: &Edit) -> Self {
        Self {
            still: edit.shortened,
            typing: edit.quick_typing,
        }
    }
}

/// Makes the hurried parts of a video again.
pub fn arrange(edit: &mut Edit, hurry: Hurry, busy: &Busy, duration: f64) {
    edit.between_titles(|edit| {
        slow_down(edit);
        edit.shortened = hurry.still;
        edit.quick_typing = hurry.typing;
        if hurry.typing {
            let longest = busy.typing.iter().map(|[start, end]| end - start);
            let speed = HURRIED[0] + (longest.fold(0., f64::max) - TYPED) / 8.;
            let speed = (speed.min(HURRIED[1]) * 4.).round() / 4.;
            for [start, end] in &busy.typing {
                apply(edit, start + BEGIN, end - FINISH, speed);
            }
        }
        if hurry.still {
            shorten(edit, busy, duration, hurry.typing);
        }
    });
}

fn shorten(edit: &mut Edit, busy: &Busy, duration: f64, strong: bool) {
    let Busy {
        all: busy,
        leaving,
        unread,
        ..
    } = busy;
    let (Some(first), Some(last)) = (busy.first(), busy.last()) else {
        return;
    };
    let mut parts = Vec::new();
    let mut pause = |start: f64, end: f64| {
        let speed = ((end - start) / LEFT).min(FASTEST);
        if speed > 1.6 {
            parts.push((start, end, (speed * 2.).round() / 2.));
        }
    };
    pause(0., first[0] - BEFORE);
    for pair in busy.windows(2) {
        let (start, end) = (pair[0][1] + SEE, pair[1][0] - BREATHE);
        pause(start, end);
    }
    // The way to that button is not worth seeing.
    let leaving = leaving.map_or(duration, |leaving| leaving.max(last[1]));
    let end = (last[1] + AFTER).min(leaving).min(duration);
    pause(end, duration);
    for (start, end, speed) in parts {
        apply(edit, start, end, if strong { speed } else { 1.5 });
    }
    if !strong {
        return;
    }
    // No video takes longer than its recording.
    let saved = duration - edit.clips.iter().map(Clip::length).sum::<f64>();
    if let Some(last) = edit.clips.last_mut()
        && (last.speed == 1. || last.still)
        && last.end - last.start > 2. * HELD
    {
        last.end -= HELD;
        let held = Clip {
            start: last.end,
            end: last.end + HELD,
            speed: HELD / unread.clamp(REST, 3.).min(saved.max(0.) + HELD),
            still: true,
            camera: last.camera,
            audio: last.audio,
        };
        edit.clips.push(held);
    }
}

fn apply(edit: &mut Edit, start: f64, end: f64, speed: f64) {
    if end - start < 0.2 {
        return;
    }
    // Parts whose speed was chosen by hand stay as they are.
    let mut clips = Vec::new();
    for clip in &edit.clips {
        let (from, to) = (clip.start.max(start), clip.end.min(end));
        if from >= to || clip.speed != 1. {
            clips.push(*clip);
            continue;
        }
        let piece = |start, end| Clip {
            start,
            end,
            ..*clip
        };
        clips.push(piece(clip.start, from));
        clips.push(Clip {
            speed,
            still: true,
            ..piece(from, to)
        });
        clips.push(piece(to, clip.end));
    }
    clips.retain(|clip| clip.end - clip.start > 0.001);
    edit.clips = clips;
}

fn slow_down(edit: &mut Edit) {
    if !edit.shortened && !edit.quick_typing {
        return;
    }
    let mut clips: Vec<Clip> = Vec::new();
    for mut clip in std::mem::take(&mut edit.clips) {
        if clip.still {
            clip.speed = 1.;
            clip.still = false;
        }
        match clips.last_mut() {
            Some(last)
                if (last.end - clip.start).abs() < 0.001
                    && last.audio == clip.audio
                    && (last.speed, last.camera) == (clip.speed, clip.camera) =>
            {
                last.end = clip.end;
            }
            _ => clips.push(clip),
        }
    }
    edit.clips = clips;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Recording, SourceKind, Text};

    #[test]
    fn still_parts_are_shortened_and_come_back() {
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
        let mut edit = Edit::new("x".into(), &recording);
        let before = edit.clone();
        edit.open_with(Text::title("Hello".into()));
        let titled = edit.clone();
        let busy = Busy {
            all: vec![[2., 4.], [8., 11.]],
            typing: vec![[8., 11.]],
            leaving: None,
            unread: 0.,
        };
        let mut hurry = Hurry {
            still: true,
            typing: true,
        };
        arrange(&mut edit, hurry, &busy, 20.);
        assert!(edit.clips.iter().all(|clip| clip.speed <= 16.));
        assert!(
            edit.clips
                .iter()
                .any(|clip| (clip.start, clip.speed) == (8.25, 1.5))
        );
        // The speed changes without a jump.
        let steps: Vec<f64> = (0..=600)
            .map(|n| edit.source_time(edit.video_time(7.9) + f64::from(n) / 200.))
            .collect();
        let paces: Vec<f64> = steps.windows(2).map(|p| (p[1] - p[0]) * 200.).collect();
        assert!(
            paces
                .windows(2)
                .take(400)
                .all(|p| (p[1] - p[0]).abs() < 0.02)
        );
        for &t in &steps {
            assert!((edit.source_time(edit.video_time(t)) - t).abs() < 1e-6);
        }
        hurry.typing = false;
        arrange(&mut edit, hurry, &busy, 20.);
        let title = edit.clips[0].length();
        assert_eq!(edit.source_time(title), titled.clips[0].end);
        assert!((13.0..20.).contains(&(edit.length() - title)));
        assert!(
            edit.clips
                .iter()
                .filter(|clip| clip.still)
                .all(|clip| clip.speed == 1.5)
        );
        assert_eq!(edit.clips.last().map(|clip| clip.end), Some(20.));
        hurry.still = false;
        arrange(&mut edit, hurry, &busy, 20.);
        assert_eq!(edit, titled);
        edit.remove_text(0);
        assert_eq!(edit, before);
    }
}
