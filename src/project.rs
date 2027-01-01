//! What a recording and its edit look like on disk.
//!
//! The recording index also remembers whether the separate edit must be present.

use crate::still::REST;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

pub const EXTENSION: &str = "studio";
pub const RECORDING: &str = "recording.json";
pub const EDIT: &str = "edit.json";
/// Where older versions kept the edit before an agent's change.
pub const BEFORE: &str = "before.json";
pub const POINTER: &str = "pointer.jsonl";
pub const SCREEN: &str = "screen.mkv";
pub const MICROPHONE: &str = "microphone.mkv";
pub const SOUND: &str = "sound.mkv";
pub const CAMERA: &str = "camera.mkv";
pub const SCREENSHOT: &str = "screenshot.png";
/// The same picture with the pointer drawn in, kept only until the pointer's
/// path has been read from it.
pub const WITNESS: &str = "pointer.mkv";

/// The version this build writes; a newer file is refused rather than misread.
pub const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    #[default]
    Screen,
    Window,
    Picture,
    Video,
}

/// Facts about the recorded media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    pub version: u32,
    /// Seconds since the Unix epoch.
    pub created: i64,
    pub source: SourceKind,
    /// The recorded picture in pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels per logical pixel of the recorded desktop.
    pub scale: f64,
    /// Seconds.
    pub duration: f64,
    /// The media file inside the project folder when it is not `screen.mkv`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PartAudio {
    pub volume: f32,
    pub muted: bool,
    pub fade_in: f32,
    pub fade_out: f32,
}
impl Default for PartAudio {
    fn default() -> Self {
        Self {
            volume: 1.,
            muted: false,
            fade_in: 0.,
            fade_out: 0.,
        }
    }
}

/// A stretch of the recording that is kept, in recording seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    #[serde(default)]
    pub audio: PartAudio,
    pub start: f64,
    pub end: f64,
    #[serde(default = "one")]
    pub speed: f64,
    /// Hurried by the app because nothing happens in it, or only typing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub still: bool,
    /// Where the person stands meanwhile, if not where the style says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraLayout>,
}

impl Clip {
    /// Seconds this clip lasts in the finished video.
    #[must_use]
    pub fn length(&self) -> f64 {
        let long = (self.end - self.start).max(0.);
        let (ramp, passed) = self.ramp();
        2. * ramp + (long - 2. * passed) / self.speed.max(0.01)
    }

    /// Whether the app plays this part faster, but slow enough to follow.
    #[must_use]
    pub fn eased(&self) -> bool {
        self.still && self.speed > 1. && self.speed <= FOLLOWED
    }

    // Seconds in which the speed changes at each end, and the recorded
    // seconds that pass meanwhile.
    fn ramp(&self) -> (f64, f64) {
        if !self.eased() {
            return (0., 0.);
        }
        let pace = f64::midpoint(1., self.speed);
        let ramp = RAMP.min((self.end - self.start).max(0.) / 2. / pace);
        (ramp, ramp * pace)
    }

    // The recording time shown `into` seconds after this clip begins.
    fn source(&self, into: f64) -> f64 {
        let (ramp, passed) = self.ramp();
        let bend = |t: f64| t + (self.speed - 1.) * t * t / (2. * ramp);
        let left = self.length() - into;
        if into < ramp {
            self.start + bend(into)
        } else if left < ramp {
            self.end - bend(left.max(0.))
        } else {
            self.start + passed + (into - ramp) * self.speed
        }
    }

    // Seconds from the beginning of this clip until `at` is shown.
    fn until(&self, at: f64) -> f64 {
        let (ramp, passed) = self.ramp();
        let bend = |s: f64| {
            let a = (self.speed - 1.) / (2. * ramp);
            ((1. + 4. * a * s).sqrt() - 1.) / (2. * a)
        };
        let (into, left) = (at - self.start, self.end - at);
        if into < passed {
            bend(into)
        } else if left < passed {
            self.length() - bend(left)
        } else {
            ramp + (into - passed) / self.speed
        }
    }

    /// Makes it last `seconds` of the video by moving its end, or by holding
    /// its picture that long.
    pub fn show(&mut self, seconds: f64) {
        if self.speed <= HOLDS {
            self.end = self.end.min(self.start + HOLDS * seconds);
            self.speed = (self.end - self.start) / seconds;
        } else {
            self.end = self.source(seconds);
        }
    }

    fn held(start: f64, end: f64, shown: f64) -> Self {
        Self {
            start,
            end,
            speed: (end - start).max(0.001) / shown,
            still: false,
            camera: None,
            audio: Default::default(),
        }
    }

    fn reach(&mut self, start: f64, end: f64) {
        if self.speed <= HOLDS {
            self.speed *= (end - start) / (self.end - self.start).max(0.001);
        }
        (self.start, self.end) = (start, end);
    }
}

// The highest speed at which one can follow what happens, and how long the
// speed takes to change.
const FOLLOWED: f64 = 2.5;
const RAMP: f64 = 0.35;

// Recorded seconds that are held under a title, and how long it is shown.
const HELD: f64 = 0.08;
const SHOWN: f64 = 1.4;
// How long the last picture still stays before a closing title.
const SOON: f64 = 0.8;

/// Clips this slow hold a picture and are silent.
pub const HOLDS: f64 = 0.1;

fn one() -> f64 {
    1.
}

/// Where a zoom looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "at")]
pub enum Focus {
    #[default]
    Pointer,
    Point {
        x: f64,
        y: f64,
    },
}

/// How fast the camera goes to a zoom and back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pace {
    Slow,
    #[default]
    Normal,
    Fast,
}

/// A zoom block in recording seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zoom {
    pub start: f64,
    pub end: f64,
    pub scale: f64,
    #[serde(default)]
    pub focus: Focus,
    #[serde(default)]
    pub pace: Pace,
    /// Made by the app; making the automatic zooms again replaces it.
    #[serde(default)]
    pub automatic: bool,
}

/// How a text looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Look {
    Plain,
    #[default]
    Box,
    Title,
}

/// How a text comes and goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Motion {
    None,
    Fade,
    #[default]
    Rise,
    Pop,
    Type,
}

/// Words laid over the video, in recording seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Text {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// The middle of the text as fractions of the video.
    pub place: [f32; 2],
    /// Letter size in thousandths of the shorter side of the video.
    pub size: f32,
    #[serde(default)]
    pub look: Look,
    #[serde(default)]
    pub motion: Motion,
    /// A picture in the recording's folder that is shown instead of the words,
    /// as high as `size` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
}

impl Text {
    fn largest(&self) -> f32 {
        if self.picture.is_some() { 1000. } else { 300. }
    }

    /// A title, for [`Edit::open_with`] and [`Edit::close_with`].
    #[must_use]
    pub fn title(words: String) -> Self {
        Self {
            start: 0.,
            end: 0.,
            text: words,
            place: [0.5; 2],
            size: 96.,
            look: Look::Title,
            motion: Motion::Rise,
            picture: None,
        }
    }
}

/// What a mark in the picture does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Point {
    #[default]
    Arrow,
    Spotlight,
    Magnifier,
    Blur,
}

/// A mark that sticks to the recorded picture, in recording seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sign {
    pub start: f64,
    pub end: f64,
    pub kind: Point,
    /// Replace the source pixels entirely instead of sampling a blur.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub solid: bool,
    /// Source position for older project files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<[f64; 3]>,
    /// The tail of an arrow or one corner, as fractions of the picture.
    pub from: [f64; 2],
    /// The tip of an arrow or the other corner.
    pub to: [f64; 2],
}

/// Marks that can be seen at the same time.
pub const SIGNS: usize = 8;

/// Music made by the app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tune {
    #[default]
    Calm,
    Bright,
    Steady,
}

/// Music under the video, which gives way to speech.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Music {
    #[serde(default)]
    pub tune: Tune,
    /// Music of one's own in the recording's folder, instead of the tune.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default = "full")]
    pub volume: f32,
}

/// A line of what is said, in recording seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Caption {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptionStyle {
    pub visible: bool,
    pub look: Look,
    /// Like [`Text::size`].
    pub size: f32,
    pub place: Place,
    /// Marks the word that is being said.
    pub words: bool,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        Self {
            visible: true,
            look: Look::Box,
            size: 38.,
            place: Place::Bottom,
            words: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

/// At which edge of the video captions stand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Place {
    #[default]
    #[serde(alias = "free")]
    Bottom,
    Top,
}

/// How the person and the recorded picture share the video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CameraLayout {
    #[default]
    Corner,
    Beside,
    // Only the person is seen.
    Full,
}

/// Where the person stands in the video.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraStyle {
    pub visible: bool,
    pub layout: CameraLayout,
    pub corner: Corner,
    /// Goes to another corner when it would cover what matters.
    pub dodges: bool,
    /// Height as a fraction of the shorter side of the video.
    pub size: f32,
    pub round: bool,
    pub mirrored: bool,
    /// Makes room while the picture is zoomed in.
    pub shrinks: bool,
}

impl Default for CameraStyle {
    fn default() -> Self {
        Self {
            visible: true,
            layout: CameraLayout::Corner,
            corner: Corner::BottomRight,
            dodges: true,
            size: 0.3,
            round: false,
            mirrored: true,
            shrinks: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Background {
    None,
    Color { color: [u8; 3] },
    Gradient { colors: [[u8; 3]; 3], angle: f32 },
    Waves { colors: [[u8; 3]; 3], angle: f32 },
    Picture { file: String, blur: f32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClickEffect {
    None,
    #[default]
    Ring,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shape {
    #[default]
    Wide,
    Tall,
    Square,
    Original,
}

impl Shape {
    /// Width over height.
    #[must_use]
    pub fn ratio(self, recording: &Recording) -> f64 {
        match self {
            Self::Wide => 16. / 9.,
            Self::Tall => 9. / 16.,
            Self::Square => 1.,
            Self::Original => f64::from(recording.width) / f64::from(recording.height.max(1)),
        }
    }
}

/// What is drawn around the recorded picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Frame {
    #[default]
    #[serde(alias = "light", alias = "dark")]
    None,
    Device,
}

impl Frame {
    /// The width of its sides and of its top, and how much rounder it makes
    /// the picture, all as fractions of the picture's shorter side.
    #[must_use]
    pub fn rim(self, recording: &Recording) -> [f64; 3] {
        match self {
            Self::None => [0.; 3],
            Self::Device if recording.height > recording.width => [0.035, 0.035, 0.09],
            Self::Device => [0.022, 0.022, 0.01],
        }
    }
}

/// The look, which can be saved and used again for other recordings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    pub shape: Shape,
    /// Shows a closer part that follows the pointer where the whole picture
    /// would leave much of the video empty.
    pub fill: bool,
    pub background: Background,
    pub frame: Frame,
    /// Space around the picture as a fraction of the shorter side of the video.
    pub padding: f32,
    /// Corner radius in thousandths of the shorter side of the video.
    pub rounding: f32,
    /// 0 to 1.
    pub shadow: f32,
    pub cursor_visible: bool,
    /// 1 is the size it had on screen.
    pub cursor_size: f32,
    /// 0 is the recorded path, 1 the calmest.
    pub cursor_smoothing: f32,
    pub cursor_hides: bool,
    pub cursor_loop: bool,
    pub click_effect: ClickEffect,
    /// Clicks can be heard.
    pub click_sound: bool,
    /// 0 to 1; the camera's own movement blurs less.
    pub motion_blur: f32,
    pub camera: CameraStyle,
    pub captions: CaptionStyle,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            shape: Shape::Wide,
            fill: true,
            background: BACKGROUNDS[0].clone(),
            frame: Frame::None,
            padding: 0.05,
            rounding: 18.,
            shadow: 0.55,
            cursor_visible: true,
            cursor_size: 1.7,
            cursor_smoothing: 0.5,
            cursor_hides: true,
            cursor_loop: false,
            click_effect: ClickEffect::Ring,
            click_sound: false,
            motion_blur: 0.5,
            camera: CameraStyle::default(),
            captions: CaptionStyle::default(),
        }
    }
}

const fn gradient(a: [u8; 3], b: [u8; 3], c: [u8; 3], angle: f32) -> Background {
    Background::Gradient {
        colors: [a, b, c],
        angle,
    }
}

const fn waves(a: [u8; 3], b: [u8; 3], c: [u8; 3], angle: f32) -> Background {
    Background::Waves {
        colors: [a, b, c],
        angle,
    }
}

/// The backgrounds offered in the editor.
pub const BACKGROUNDS: [Background; 13] = [
    waves([52, 38, 190], [140, 76, 230], [255, 132, 120], 62.),
    waves([8, 52, 104], [20, 126, 176], [126, 222, 208], 55.),
    waves([112, 34, 110], [232, 78, 98], [255, 186, 92], 68.),
    waves([12, 62, 60], [34, 142, 110], [206, 226, 122], 58.),
    waves([250, 226, 208], [244, 190, 196], [176, 170, 226], 64.),
    gradient([74, 58, 255], [142, 84, 233], [255, 138, 128], 35.),
    gradient([14, 77, 146], [36, 144, 196], [137, 224, 214], 30.),
    gradient([255, 153, 102], [255, 110, 127], [191, 90, 242], 40.),
    gradient([19, 78, 74], [42, 157, 124], [222, 236, 141], 35.),
    gradient([28, 31, 46], [52, 58, 88], [96, 92, 148], 45.),
    gradient([246, 211, 189], [240, 185, 196], [190, 178, 224], 30.),
    gradient([224, 231, 240], [205, 215, 230], [184, 197, 219], 60.),
    gradient([20, 20, 24], [32, 32, 38], [46, 46, 54], 60.),
];

/// What assistants call them, in the same order.
pub const BACKGROUND_NAMES: [&str; 13] = [
    "purple waves",
    "blue waves",
    "red waves",
    "green waves",
    "pastel waves",
    "purple",
    "blue",
    "orange",
    "green",
    "dusk",
    "pastel",
    "light gray",
    "black",
];

/// Every choice made in the editor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edit {
    pub version: u32,
    pub name: String,
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub zooms: Vec<Zoom>,
    #[serde(default)]
    pub texts: Vec<Text>,
    #[serde(default)]
    pub captions: Vec<Caption>,
    #[serde(default)]
    pub signs: Vec<Sign>,
    /// Clicks added by hand, in recording seconds.
    #[serde(default)]
    pub marks: Vec<f64>,
    /// Still parts are cut or hurried by the app.
    #[serde(default)]
    pub shortened: bool,
    /// Typing in silence is hurried by the app.
    #[serde(default)]
    pub quick_typing: bool,
    /// Loudness of the microphone and the computer's sound; 1 is as recorded.
    #[serde(default = "full")]
    pub voice: f32,
    #[serde(default)]
    pub even: bool,
    /// Older edits placed narration on the output clock.
    #[serde(default)]
    pub source_anchored: bool,
    /// Unique local take and its anchor in the source recording.
    #[serde(default)]
    pub narration: Option<(u64, f64)>,
    #[serde(default = "full")]
    pub sound: f32,
    #[serde(default)]
    pub music: Option<Music>,
    /// Takes steady noise out of the microphone.
    #[serde(default)]
    pub clean: bool,
    #[serde(default)]
    pub style: Style,
}

fn full() -> f32 {
    1.
}

impl Edit {
    fn pictures(&self) -> impl Iterator<Item = &str> {
        self.texts.iter().filter_map(|text| text.picture.as_deref())
    }

    pub fn private(&self) -> bool {
        self.signs.iter().any(|sign| sign.kind == Point::Blur)
    }

    #[must_use]
    pub fn new(name: String, recording: &Recording) -> Self {
        Self {
            version: VERSION,
            name,
            clips: vec![Clip {
                start: 0.,
                end: recording.duration,
                speed: 1.,
                still: false,
                camera: None,
                audio: Default::default(),
            }],
            zooms: Vec::new(),
            texts: Vec::new(),
            captions: Vec::new(),
            signs: Vec::new(),
            marks: Vec::new(),
            shortened: false,
            quick_typing: false,
            voice: 1.,
            even: false,
            source_anchored: true,
            narration: None,
            sound: 1.,
            music: None,
            clean: false,
            style: match recording.source {
                SourceKind::Window => Style {
                    shape: Shape::Original,
                    padding: 0.025,
                    ..Style::default()
                },
                SourceKind::Video => Style {
                    shape: Shape::Original,
                    fill: false,
                    padding: 0.,
                    rounding: 0.,
                    shadow: 0.,
                    motion_blur: 0.,
                    cursor_visible: false,
                    ..Style::default()
                },
                _ => Style::default(),
            },
        }
    }

    /// Holds the first picture under an opening title.
    pub fn open_with(&mut self, title: Text) {
        let Some(first) = self.clips.first_mut() else {
            return;
        };
        let start = first.start;
        let end = (start + HELD).min(first.end);
        first.reach(end, first.end);
        self.clips.insert(0, Clip::held(start, end, SHOWN));
        self.clips.retain(|clip| clip.end > clip.start);
        // Whatever began the video follows the title now.
        for text in &mut self.texts {
            if (start..end).contains(&text.start) && text.end > end {
                text.start = end;
            }
        }
        self.texts.insert(
            0,
            Text {
                start,
                end,
                ..title
            },
        );
    }

    /// Holds the last picture under a closing title.
    pub fn close_with(&mut self, title: Text) {
        let Some(last) = self.clips.last_mut() else {
            return;
        };
        let end = last.end;
        // The title follows sooner, unless there is still something to read.
        let read = self.texts.iter().any(|text| text.end > last.start);
        if last.still && !read {
            last.speed = (end - last.start) / SOON;
        }
        let start = (end - HELD).max(last.start);
        last.reach(last.start, start);
        self.clips.push(Clip::held(start, end, SHOWN + 0.6));
        self.clips.retain(|clip| clip.end > clip.start);
        for text in &mut self.texts {
            if text.end > start && text.start < start {
                text.end = start;
            }
        }
        self.texts.push(Text {
            start,
            end,
            ..title
        });
    }

    /// Gives the last picture its full time again.
    pub fn linger(&mut self) {
        if let Some(rest) = self
            .clips
            .iter_mut()
            .rfind(|clip| clip.still && !clip.eased())
        {
            rest.speed = (rest.end - rest.start) / REST;
        }
    }

    /// Leaves a stretch of the recording out. False if nothing would remain.
    pub fn cut(&mut self, from: f64, to: f64) -> bool {
        let mut clips = Vec::new();
        for clip in &self.clips {
            let title = !clip.still && clip.speed <= HOLDS;
            if title || clip.end <= from || clip.start >= to {
                clips.push(*clip);
                continue;
            }
            for (start, end) in [(clip.start, from), (to, clip.end)] {
                if end - start > 0.05 {
                    clips.push(Clip {
                        start,
                        end,
                        ..*clip
                    });
                }
            }
        }
        let remains = !clips.is_empty();
        if remains {
            self.clips = clips;
        }
        remains
    }

    /// Takes a text away, and the picture that was held only for it.
    pub fn remove_text(&mut self, i: usize) {
        let held = self.hold(i);
        let Text { start, end, .. } = self.texts.remove(i);
        let Some(at) = held else {
            return;
        };
        self.clips.remove(at);
        if let Some(next) = self.clips.get_mut(at)
            && next.start == end
        {
            next.reach(start, next.end);
        } else if let Some(before) = at.checked_sub(1).and_then(|at| self.clips.get_mut(at))
            && before.end == start
        {
            before.reach(before.start, end);
            self.linger();
        }
    }

    /// Changes the clips as if there were no titles before and after them.
    pub fn between_titles(&mut self, change: impl FnOnce(&mut Self)) {
        let mut titles = Vec::new();
        while let Some((i, at)) = (0..self.texts.len()).find_map(|i| Some((i, self.hold(i)?))) {
            titles.push((self.texts[i].clone(), self.clips[at].length(), at == 0));
            self.remove_text(i);
        }
        change(self);
        for (title, length, opening) in titles {
            let at = if opening {
                self.open_with(title);
                0
            } else {
                self.close_with(title);
                self.clips.len().saturating_sub(1)
            };
            if let Some(clip) = self.clips.get_mut(at) {
                clip.speed = (clip.end - clip.start) / length;
            }
        }
    }

    /// The text of the opening or the closing title.
    #[must_use]
    pub fn title(&self, closing: bool) -> Option<usize> {
        let at = if closing {
            self.clips.len().checked_sub(1).filter(|at| *at > 0)?
        } else {
            0
        };
        (0..self.texts.len()).find(|&i| self.hold(i) == Some(at))
    }

    /// The held picture under an opening or closing title.
    #[must_use]
    pub fn hold(&self, i: usize) -> Option<usize> {
        let text = self.texts.get(i)?;
        self.clips.iter().position(|clip| {
            !clip.still && clip.speed <= HOLDS && (clip.start, clip.end) == (text.start, text.end)
        })
    }

    /// Puts what came from outside in order, or says what is wrong with it.
    ///
    /// # Errors
    ///
    /// Names the first part that cannot be used.
    pub fn check(&mut self, folder: &Path, recording: &Recording) -> Result<(), String> {
        const NEAR: f64 = 0.002;
        let duration = recording.duration;
        let within = |what: &str, i: usize, start: &mut f64, end: &mut f64| {
            if *start >= 0. && *start < *end && *end <= duration + NEAR {
                *end = end.min(duration);
                return Ok(());
            }
            Err(format!(
                "{what} {i} needs 0 <= start < end <= {duration:.3}, not {start} to {end}"
            ))
        };
        let number = |what: &str, value: f64, low: f64, high: f64| {
            if (low..=high).contains(&value) {
                Ok(())
            } else {
                Err(format!("{what} is {value} and must be {low} to {high}"))
            }
        };
        if self.version != VERSION || self.name.trim().is_empty() {
            return Err("the name must not be empty".into());
        }
        if recording.source == SourceKind::Picture {
            if !(self.zooms.is_empty() && self.texts.is_empty() && self.captions.is_empty()) {
                return Err("a screenshot takes only a name and a style".into());
            }
        } else if self.clips.is_empty() {
            return Err("at least one clip must stay".into());
        } else {
            for (i, clip) in self.clips.iter_mut().enumerate() {
                within("clip", i, &mut clip.start, &mut clip.end)?;
                number("part volume", clip.audio.volume.into(), 0., 2.)?;
                for fade in [clip.audio.fade_in, clip.audio.fade_out] {
                    number("fade", fade.into(), 0., 5.)?
                }
                number("the speed of a clip", clip.speed, 0.02, 16.)?;
            }
        }
        for (i, zoom) in self.zooms.iter_mut().enumerate() {
            within("zoom", i, &mut zoom.start, &mut zoom.end)?;
            number("the scale of a zoom", zoom.scale, 1., 4.)?;
            if let Focus::Point { x, y } = zoom.focus {
                number("x of a zoom", x, 0., 1.)?;
                number("y of a zoom", y, 0., 1.)?;
            }
        }
        for (i, text) in self.texts.iter_mut().enumerate() {
            within("text", i, &mut text.start, &mut text.end)?;
            number(
                "the size of a text",
                text.size.into(),
                16.,
                text.largest().into(),
            )?;
            for part in text.place {
                number("the place of a text", part.into(), 0., 1.)?;
            }
        }
        for (i, sign) in self.signs.iter_mut().enumerate() {
            if recording.source != SourceKind::Picture {
                within("sign", i, &mut sign.start, &mut sign.end)?;
            }
            for part in sign.from.into_iter().chain(sign.to) {
                number("the place of a sign", part, 0., 1.)?;
            }
        }
        for (i, caption) in self.captions.iter_mut().enumerate() {
            within("caption", i, &mut caption.start, &mut caption.end)?;
        }
        // The rest of the app counts on the order of all of them.
        self.zooms.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.signs.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.texts.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.captions.sort_by(|a, b| a.start.total_cmp(&b.start));
        let apart = |ends: Vec<[f64; 2]>| ends.windows(2).all(|two| two[1][0] >= two[0][1] - NEAR);
        if !apart(
            self.clips
                .iter()
                .map(|clip| [clip.start, clip.end])
                .collect(),
        ) {
            return Err("clips must follow each other and not overlap".into());
        }
        if !apart(
            self.zooms
                .iter()
                .map(|zoom| [zoom.start, zoom.end])
                .collect(),
        ) {
            return Err("zooms must not overlap".into());
        }
        for mark in &self.marks {
            number("a mark", *mark, 0., duration)?;
        }
        number("voice", self.voice.into(), 0., 2.)?;
        number("sound", self.sound.into(), 0., 2.)?;
        let kept = |file: &str| local_file(folder, file).is_ok();
        if let Some(music) = &self.music {
            number("the volume of the music", music.volume.into(), 0., 2.)?;
            if music.file.as_ref().is_some_and(|file| !kept(file)) {
                return Err("the music is not in the recording".into());
            }
        }
        self.check_render_values()?;
        if let Background::Picture { file, blur } = &self.style.background {
            number("blur", (*blur).into(), 0., 1.)?;
            if !kept(file) {
                return Err("the background picture is not in the recording".into());
            }
        }
        if !self.pictures().all(kept) {
            return Err("the picture is not in the recording".into());
        }
        Ok(())
    }

    /// Seconds the finished video lasts.
    #[must_use]
    pub fn length(&self) -> f64 {
        self.clips.iter().map(Clip::length).sum()
    }

    /// The clip shown at `at` seconds of the finished video.
    #[must_use]
    pub fn clip_at(&self, at: f64) -> Option<&Clip> {
        let mut left = at;
        self.clips.iter().find(|clip| {
            left -= clip.length();
            left < 0.
        })
    }

    /// The recording time shown at `at` seconds of the finished video.
    #[must_use]
    pub fn source_time(&self, at: f64) -> f64 {
        let mut left = at.max(0.);
        for clip in &self.clips {
            let length = clip.length();
            if left < length {
                return clip.source(left);
            }
            left -= length;
        }
        self.clips.last().map_or(0., |clip| clip.end)
    }

    /// Like [`Edit::source_time`] for the end of a stretch: where the video
    /// goes on after a cut, it ends before that cut.
    #[must_use]
    pub fn source_end(&self, at: f64) -> f64 {
        let mut left = at.max(0.);
        for clip in &self.clips {
            let length = clip.length();
            if left <= length + 0.001 {
                return clip.source(left.min(length)).min(clip.end);
            }
            left -= length;
        }
        self.clips.last().map_or(0., |clip| clip.end)
    }

    /// Whether the finished video shows this moment of the recording.
    #[must_use]
    pub fn shows(&self, at: f64) -> bool {
        self.clips
            .iter()
            .any(|clip| (clip.start..clip.end).contains(&at))
    }

    /// Puts a stretch of the recording back that was left out.
    pub fn restore(&mut self, from: f64, to: f64) {
        self.between_titles(|edit| {
            let mut clips = Vec::new();
            let mut at = from;
            let whole = |start, end| Clip {
                start,
                end,
                speed: 1.,
                still: false,
                camera: None,
                audio: PartAudio::default(),
            };
            for clip in &edit.clips {
                let gap = clip.start.min(to);
                if gap - at > 0.01 {
                    clips.push(whole(at, gap));
                }
                at = at.max(clip.end);
                clips.push(*clip);
            }
            if to - at > 0.01 {
                clips.push(whole(at, to));
            }
            edit.clips = clips;
        });
    }

    /// Changes a stretch of the recording as a part of its own.
    pub fn part(&mut self, from: f64, to: f64, change: impl Fn(&mut Clip)) {
        let mut clips = Vec::new();
        for clip in &self.clips {
            let (start, end) = (clip.start.max(from), clip.end.min(to));
            let title = !clip.still && clip.speed <= HOLDS;
            if title || end - start < 0.02 {
                clips.push(*clip);
                continue;
            }
            for (start, end, inside) in [
                (clip.start, start, false),
                (start, end, true),
                (end, clip.end, false),
            ] {
                if end - start > 0.001 {
                    let mut piece = Clip {
                        start,
                        end,
                        ..*clip
                    };
                    if inside {
                        change(&mut piece);
                    }
                    clips.push(piece);
                }
            }
        }
        self.clips = clips;
    }

    fn anchor_voice(&mut self) {
        if !self.source_anchored {
            self.narration = self.narration.map(|(id, t)| (id, self.source_time(t)));
            self.source_anchored = true;
        }
    }

    #[must_use]
    pub fn voice_start(&self) -> Option<(u64, f64)> {
        let (id, t) = self.narration?;
        self.clips
            .iter()
            .any(|clip| (clip.start..clip.end).contains(&t))
            .then(|| (id, self.video_time(t)))
    }

    /// The video time at which recording time `at` is shown, or the next kept
    /// moment after it.
    #[must_use]
    pub fn video_time(&self, at: f64) -> f64 {
        let mut before = 0.;
        for clip in &self.clips {
            if at < clip.start {
                return before;
            }
            if at < clip.end {
                return before + clip.until(at);
            }
            before += clip.length();
        }
        before
    }
}

/// A recording's folder with its parsed contents.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub folder: PathBuf,
    pub recording: Recording,
    pub edit: Edit,
}

fn expects_edit(folder: &Path) -> io::Result<bool> {
    #[derive(Deserialize)]
    struct Index {
        #[serde(default)]
        edited: bool,
    }
    Ok(read::<Index>(&folder.join(RECORDING))?.edited)
}

impl Project {
    pub fn unchanged_video(&self) -> bool {
        self.recording.source == SourceKind::Video
            && self.edit == Edit::new(self.edit.name.clone(), &self.recording)
    }

    /// # Errors
    ///
    /// Fails when the recording's own file is missing or from a newer version.
    pub fn open(folder: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(folder)?.is_dir() {
            return Err(invalid("The project must be an ordinary directory."));
        }
        let recording: Recording = read(&folder.join(RECORDING))?;
        if recording.version > VERSION {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "newer project version",
            ));
        }
        recording.check()?;
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !kind.is_dir() || name.ends_with(".json") || name.ends_with(".mkv") {
                local_file(folder, &name)?;
            }
        }
        let media =
            recording
                .media
                .as_deref()
                .unwrap_or(if recording.source == SourceKind::Picture {
                    SCREENSHOT
                } else {
                    SCREEN
                });
        local_file(folder, media)?;
        if recording.source == SourceKind::Picture {
            check_image(&folder.join(media))?;
        }
        let mut edit = match read::<Edit>(&folder.join(EDIT)) {
            Ok(edit) => edit,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if expects_edit(folder)? {
                    return Err(invalid(
                        "The saved edit is missing. Studio cannot open it without risking the loss of privacy covers. Restore edit.json from a backup.",
                    ));
                }
                Edit::new(name_of(folder), &recording)
            }
            Err(error) => {
                let preserved = keep_unreadable(folder).is_ok();
                let backup = if preserved {
                    "Studio kept a backup copy."
                } else {
                    "The original edit is still in place."
                };
                return Err(invalid(format!(
                    "The saved edit is unreadable. {backup} Studio cannot open it without risking the loss of privacy covers. {error}"
                )));
            }
        };
        edit.check_open(folder, &recording)?;
        edit.anchor_voice();
        Ok(Self {
            folder: folder.to_owned(),
            recording,
            edit,
        })
    }

    /// Saves the edit and, in the same file, the edits before each change by an
    /// agent, oldest first.
    ///
    /// # Errors
    ///
    /// Fails when the folder cannot be written; what was saved is then intact.
    pub fn save(&self, steps: &[Edit]) -> io::Result<()> {
        let _lock = self.lock_pictures()?;
        self.write_edit(steps)
    }

    /// Saves the first edit unless there is one already, and tells which it was.
    ///
    /// # Errors
    ///
    /// As [`Self::save`].
    pub fn save_first(&self) -> io::Result<bool> {
        let _lock = self.lock_pictures()?;
        let first = !self.folder.join(EDIT).exists();
        if first && expects_edit(&self.folder)? {
            return Err(invalid("The saved edit is missing."));
        }
        if first {
            self.write_edit(&[])?;
        }
        Ok(first)
    }

    fn write_edit(&self, steps: &[Edit]) -> io::Result<()> {
        #[derive(Serialize)]
        struct Saved<'a> {
            #[serde(flatten)]
            edit: &'a Edit,
            history: &'a [Edit],
        }
        const MOST: usize = 30;
        self.edit.check_open(&self.folder, &self.recording)?;
        if self.edit.private() {
            crate::library::clear_pictures(&self.folder)?;
        }
        let saved = Saved {
            edit: &self.edit,
            history: &steps[steps.len().saturating_sub(MOST)..],
        };
        // Commit the guard first so a crash cannot leave an unmarked private edit.
        let index = self.folder.join(RECORDING);
        if !expects_edit(&self.folder)? {
            let mut recording: serde_json::Value = read(&index)?;
            recording["edited"] = true.into();
            write(&index, &recording)?;
        }
        write(&self.folder.join(EDIT), &saved)?;
        // Not read any more now that the edit has a history.
        let _ = fs::remove_file(self.folder.join(BEFORE));
        Ok(())
    }

    pub(crate) fn lock_pictures(&self) -> io::Result<fs::File> {
        let folder = fs::File::open(&self.folder)?;
        folder.lock()?;
        Ok(folder)
    }

    pub(crate) fn cache_allowed(&self) -> bool {
        !self.edit.private()
            && match read::<Edit>(&self.folder.join(EDIT)) {
                Ok(edit) => !edit.private(),
                Err(e) => {
                    e.kind() == io::ErrorKind::NotFound
                        && matches!(expects_edit(&self.folder), Ok(false))
                }
            }
    }

    /// The edits before each change by an agent, oldest first.
    #[must_use]
    pub fn before(&self) -> Vec<Edit> {
        #[derive(Deserialize)]
        struct Past {
            history: Option<Vec<Edit>>,
        }
        let mut steps = match read(&self.folder.join(EDIT)) {
            Ok(Past {
                history: Some(steps),
            }) => steps,
            Ok(_) => read(&self.folder.join(BEFORE)).into_iter().collect(),
            Err(_) => Vec::new(),
        };
        steps.iter_mut().for_each(Edit::anchor_voice);
        steps.retain(|edit| edit.check_open(&self.folder, &self.recording).is_ok());
        steps
    }

    #[must_use]
    pub fn screen(&self) -> PathBuf {
        if let Some(media) = &self.recording.media {
            return self.folder.join(media);
        }
        self.folder.join(match self.recording.source {
            SourceKind::Picture => SCREENSHOT,
            _ => SCREEN,
        })
    }

    #[must_use]
    pub fn camera(&self) -> PathBuf {
        self.folder.join(CAMERA)
    }
}

/// The name a folder gives its recording.
#[must_use]
pub fn name_of(folder: &Path) -> String {
    folder
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A name in `folder` that is not taken yet.
#[must_use]
pub fn free_name(folder: &Path, name: &str, extension: &str) -> PathBuf {
    let name: String = name
        .chars()
        .map(|c| if c == '/' || c.is_control() { '-' } else { c })
        .collect();
    let mut path = folder.join(format!("{name}.{extension}"));
    let mut n = 1;
    while path.symlink_metadata().is_ok() {
        n += 1;
        path = folder.join(format!("{name} {n}.{extension}"));
    }
    path
}

pub(crate) const MAX_INDEX: u64 = 64 << 20;
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 8192 * 4320;
const MAX_EDITS: usize = 20_000;
pub(crate) const MAX_POINTER_EVENTS: usize = 4_000_000;
pub(crate) const MAX_VIDEO_PACKETS: usize = 3_500_000;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn local_file(folder: &Path, name: &str) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    if Path::new(name).file_name().is_none_or(|part| part != name) {
        return Err(invalid(
            "Project media must use a file name inside the project.",
        ));
    }
    let file = fs::symlink_metadata(folder.join(name)).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(error.kind(), format!("Missing file: {name}"))
        } else {
            error
        }
    })?;
    if !file.is_file() || file.nlink() != 1 {
        return Err(invalid(format!(
            "{name} must be an ordinary file without links."
        )));
    }
    Ok(())
}

pub(crate) fn sample_rate(duration: f64, requested: f64, steps: usize) -> f64 {
    requested.min(steps as f64 / duration.max(1.))
}

pub(crate) fn check_image(path: &Path) -> io::Result<()> {
    let (width, height) = image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_dimensions()
        .map_err(|error| invalid(error.to_string()))?;
    check_size(width, height)
}

pub(crate) fn check_size(width: u32, height: u32) -> io::Result<()> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(invalid("The picture exceeds the project dimensions limit."));
    }
    Ok(())
}

impl Recording {
    pub(crate) fn check(&self) -> io::Result<()> {
        check_size(self.width, self.height)?;
        if !self.duration.is_finite()
            || self.duration < 0.
            || !self.scale.is_finite()
            || self.scale <= 0.
        {
            return Err(invalid("The recording duration or scale is out of range."));
        }
        Ok(())
    }
}

impl Edit {
    fn check_render_values(&self) -> Result<(), String> {
        let number = |what, value, low, high| {
            if (low..=high).contains(&value) {
                Ok(())
            } else {
                Err(format!("{what} must be between {low} and {high}."))
            }
        };
        let style = &self.style;
        for (what, value, low, high) in [
            ("padding", style.padding, 0., 0.4),
            ("rounding", style.rounding, 0., 200.),
            ("shadow", style.shadow, 0., 1.),
            ("cursor_size", style.cursor_size, 0.5, 5.),
            ("cursor smoothing", style.cursor_smoothing, 0., 1.),
            ("motion_blur", style.motion_blur, 0., 1.),
            ("the size of the camera", style.camera.size, 0.05, 0.8),
            ("the size of captions", style.captions.size, 16., 120.),
        ] {
            number(what, value.into(), low, high)?;
        }
        for text in &self.texts {
            number(
                "the size of a text",
                text.size.into(),
                16.,
                text.largest().into(),
            )?;
        }
        for zoom in &self.zooms {
            number("the scale of a zoom", zoom.scale, 1., 4.)?;
        }
        if let Background::Picture { blur, .. } = &style.background {
            number("background blur", (*blur).into(), 0., 1.)?;
        }
        Ok(())
    }

    pub(crate) fn check_open(&self, folder: &Path, recording: &Recording) -> io::Result<()> {
        if self.version > VERSION {
            return Err(invalid("This edit needs a newer version of Studio."));
        }
        self.check_render_values().map_err(invalid)?;
        let count = self.clips.len()
            + self.zooms.len()
            + self.texts.len()
            + self.signs.len()
            + self.captions.len()
            + self.marks.len();
        if count > MAX_EDITS
            || !self.length().is_finite()
            || self.clips.iter().any(|clip| {
                !(0. ..=recording.duration + 0.002).contains(&clip.start)
                    || !(clip.start..=recording.duration + 0.002).contains(&clip.end)
                    || !clip.speed.is_finite()
                    || clip.speed <= 0.
            })
        {
            return Err(invalid(
                "The edit exceeds the project length or edit limits.",
            ));
        }
        if let Some(file) = self.music.as_ref().and_then(|music| music.file.as_deref()) {
            local_file(folder, file)?;
        }
        if let Background::Picture { file, .. } = &self.style.background {
            local_file(folder, file)?;
            check_image(&folder.join(file))?;
        }
        for file in self.pictures() {
            local_file(folder, file)?;
            check_image(&folder.join(file))?;
        }
        if let Some((id, _)) = self.narration {
            local_file(folder, &format!("voice-{id}.wav"))?;
        }
        Ok(())
    }
}

pub(crate) fn private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(path)
}

pub(crate) fn create(folder: &Path, name: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    loop {
        let path = free_name(folder, name, EXTENSION);
        match private_directory(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_slice(&read_index(path)?).map_err(io::Error::from)
}

pub(crate) fn read_index(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read as _;
    let folder = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    local_file(folder, name)?;
    let mut buffer = Vec::new();
    fs::File::open(path)?
        .take(MAX_INDEX + 1)
        .read_to_end(&mut buffer)?;
    if buffer.len() as u64 > MAX_INDEX {
        return Err(invalid("The project index is too large."));
    }
    Ok(buffer)
}

fn keep_unreadable(folder: &Path) -> io::Result<()> {
    let path = folder.join(EDIT);
    let bytes = read_index(&path)?;
    let stamp = fs::metadata(&path)?
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let backup = folder.join(format!("edit-unreadable-{stamp}.json"));
    let mut copy = tempfile::NamedTempFile::new_in(folder)?;
    copy.write_all(&bytes)?;
    copy.as_file().sync_all()?;
    match copy.persist_noclobber(&backup) {
        Ok(_) => Ok(()),
        Err(error)
            if error.error.kind() == io::ErrorKind::AlreadyExists
                && read_index(&backup)? == bytes =>
        {
            Ok(())
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            error.file.keep().map_err(|error| error.error)?;
            Ok(())
        }
        Err(error) => Err(error.error),
    }
}

/// Replaces a file in one step, so a crash leaves the old or the new contents.
pub fn write<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    let bytes = serde_json::to_vec_pretty(value)?;
    if bytes.len() as u64 > MAX_INDEX {
        return Err(invalid("The project index exceeds the file size limit."));
    }
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    fs::File::open(folder)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_that_stops_anywhere_leaves_the_edit_with_its_way_back() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let folder = create(root.path(), "Take")?;
        fs::write(folder.join(SCREEN), [])?;
        let recording = Recording {
            version: VERSION,
            created: 0,
            source: SourceKind::Screen,
            width: 1280,
            height: 720,
            scale: 1.,
            duration: 10.,
            media: None,
        };
        write(&folder.join(RECORDING), &recording)?;
        let edits = ["first", "second", "third"].map(|name| Edit::new(name.into(), &recording));
        let save = |edit: usize, steps: usize| -> io::Result<()> {
            let project = Project {
                folder: folder.clone(),
                recording: recording.clone(),
                edit: edits[edit].clone(),
            };
            project.save(&edits[..steps])
        };
        let is = |edit: usize, steps: usize| -> io::Result<()> {
            let project = Project::open(&folder)?;
            assert_eq!(project.edit, edits[edit]);
            assert_eq!(project.before(), edits[..steps]);
            Ok(())
        };
        // As an older version leaves it, with a new edit that is not in place yet.
        write(&folder.join(EDIT), &edits[1])?;
        write(&folder.join(BEFORE), &edits[0])?;
        fs::write(folder.join(".tmp"), "{")?;
        is(1, 1)?;
        // Every save may stop before the older file is gone.
        for (edit, steps) in [(2, 2), (1, 1), (0, 0), (2, 0)] {
            save(edit, steps)?;
            write(&folder.join(BEFORE), &edits[0])?;
            is(edit, steps)?;
        }
        fs::remove_file(folder.join(EDIT))?;
        assert!(
            Project::open(&folder)
                .unwrap_err()
                .to_string()
                .contains("privacy covers")
        );
        Ok(())
    }

    #[test]
    fn rejects_unbounded_pointer_smoothing_on_open() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let folder = create(root.path(), "Take")?;
        let recording = Recording {
            version: VERSION,
            created: 0,
            source: SourceKind::Screen,
            width: 1280,
            height: 720,
            scale: 1.,
            duration: 10.,
            media: None,
        };
        write(&folder.join(RECORDING), &recording)?;
        fs::write(folder.join(SCREEN), b"screen")?;
        fs::write(folder.join(POINTER), b"{\"t\":0,\"x\":1,\"y\":1}\n")?;
        let mut edit = Edit::new("Take".into(), &recording);
        edit.style.cursor_smoothing = 1e30;
        write(&folder.join(EDIT), &edit)?;
        let error = Project::open(&folder).expect_err("smoothing must be checked before planning");
        assert!(error.to_string().contains("cursor smoothing"));
        Ok(())
    }

    #[test]
    fn long_recording_and_slow_edit_round_trip() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for (duration, speed) in [(5. * 3600., 1.), (3. * 3600., 0.5)] {
            let folder = create(root.path(), "Long take")?;
            let recording = Recording {
                version: VERSION,
                created: 0,
                source: SourceKind::Screen,
                width: 1280,
                height: 720,
                scale: 1.,
                duration,
                media: None,
            };
            recording.check()?;
            write(&folder.join(RECORDING), &recording)?;
            fs::write(folder.join(SCREEN), b"screen")?;
            let mut project = Project::open(&folder)?;
            project.edit.clips[0].speed = speed;
            project.save(&[])?;
            let opened = Project::open(&folder)?;
            assert_eq!(opened.edit.length(), duration / speed);
            assert_eq!(
                crate::library::projects(root.path()).len(),
                if speed == 1. { 1 } else { 2 }
            );
        }
        Ok(())
    }

    #[test]
    fn opens_local_media_and_refuses_paths_and_links() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let folder = create(root.path(), "Take")?;
        let mut recording = Recording {
            version: VERSION,
            created: 0,
            source: SourceKind::Video,
            width: 1280,
            height: 720,
            scale: 1.,
            duration: 10.,
            media: Some("video.mkv".into()),
        };
        let index = folder.join(RECORDING);
        let media = folder.join("video.mkv");
        fs::write(&media, b"fixture")?;
        write(&index, &recording)?;
        assert!(Project::open(&folder).is_ok());

        let outside = root.path().join("outside.mkv");
        fs::write(&outside, b"outside")?;
        for path in [
            "../outside.mkv".into(),
            outside.to_string_lossy().into_owned(),
        ] {
            recording.media = Some(path);
            write(&index, &recording)?;
            assert!(Project::open(&folder).is_err());
        }
        recording.media = Some("linked.mkv".into());
        write(&index, &recording)?;
        std::os::unix::fs::symlink(&outside, folder.join("linked.mkv"))?;
        assert!(Project::open(&folder).is_err());
        fs::remove_file(folder.join("linked.mkv"))?;
        fs::hard_link(&outside, folder.join("linked.mkv"))?;
        assert!(Project::open(&folder).is_err());
        assert_eq!(fs::read(outside)?, b"outside");
        Ok(())
    }

    #[test]
    fn cuts_and_speed_map_both_ways() {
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
        edit.clips = vec![
            Clip {
                start: 1.,
                end: 5.,
                speed: 2.,
                still: false,
                camera: None,
                audio: Default::default(),
            },
            Clip {
                start: 10.,
                end: 13.,
                speed: 1.,
                still: false,
                camera: None,
                audio: Default::default(),
            },
        ];
        assert_eq!(edit.length(), 5.);
        assert_eq!(edit.source_time(1.), 3.);
        assert_eq!(edit.source_time(2.5), 10.5);
        assert_eq!(edit.video_time(3.), 1.);
        assert_eq!(edit.video_time(7.), 2.);
        assert_eq!(edit.video_time(11.), 3.);
        edit.narration = Some((7, edit.source_time(2.5)));
        let original = edit.clone();
        edit.clips[0].speed = 1.;
        assert_eq!(edit.voice_start(), Some((7, 4.5)));
        edit.clips[0].start = 2.;
        assert_eq!(edit.voice_start(), Some((7, 3.5)));
        assert!(edit.cut(10., 11.));
        assert_eq!(edit.voice_start(), None);
        assert_eq!(edit.narration, Some((7, 10.5)));
        edit = original;
        assert_eq!(edit.voice_start(), Some((7, 2.5)));
        assert!(edit.cut(4., 11.));
        assert_eq!(edit.length(), 3.5);
        assert_eq!(edit.source_time(2.), 11.5);
    }

    #[test]
    fn no_added_window_bar_and_legacy_frames_open() {
        for source in [SourceKind::Screen, SourceKind::Window, SourceKind::Picture] {
            let recording = Recording {
                version: 1,
                created: 0,
                source,
                width: 1280,
                height: 800,
                scale: 1.,
                duration: 10.,
                media: None,
            };
            assert_eq!(Edit::new("x".into(), &recording).style.frame, Frame::None);
        }
        for raw in ["\"light\"", "\"dark\"", "\"none\""] {
            let frame: Frame = serde_json::from_str(raw).unwrap();
            assert_eq!(frame, Frame::None);
        }
        let device: Frame = serde_json::from_str("\"device\"").unwrap();
        assert_eq!(device, Frame::Device);
    }
}
