//! Reads recorded video and writes the finished one.

use crate::project::Project;
use dma_texture::Plane;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use std::collections::VecDeque;
use std::path::Path;
use std::str::FromStr as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A decoded picture: a brightness plane and a half-size colour plane.
#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Seconds into the recording.
    pub time: f64,
    /// Differs for every decoded picture.
    pub stamp: u64,
    /// The person in front of the camera at the same time.
    pub person: Option<Box<Picture>>,
    pixels: Pixels,
}

#[derive(Clone)]
enum Pixels {
    Readable(Arc<gst_video::VideoFrame<gst_video::video_frame::Readable>>),
    // Memory of the decoder in this layout, which only graphics devices read.
    Decoder(gst::Buffer, u64),
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Picture({}x{} at {})",
            self.width, self.height, self.time
        )
    }
}

impl Picture {
    fn new(time: f64, [width, height]: [u32; 2], pixels: Pixels) -> Self {
        static STAMP: AtomicU64 = AtomicU64::new(1);
        Self {
            width,
            height,
            time,
            stamp: STAMP.fetch_add(1, Ordering::Relaxed),
            person: None,
            pixels,
        }
    }

    /// Luma coefficients and range from the negotiated video caps.
    pub fn color(&self) -> [f32; 2] {
        let Pixels::Readable(frame) = &self.pixels else {
            return [0., 0.];
        };
        let c = frame.info().colorimetry();
        let matrix = match c.matrix() {
            gst_video::VideoColorMatrix::Bt601 => 1.,
            gst_video::VideoColorMatrix::Bt2020 => 2.,
            _ => 0.,
        };
        [
            matrix,
            f32::from(c.range() == gst_video::VideoColorRange::Range0_255),
        ]
    }

    /// Whether every pixel has its own colour, not every four together.
    #[must_use]
    pub fn fine(&self) -> bool {
        matches!(&self.pixels, Pixels::Readable(frame) if frame.format() == gst_video::VideoFormat::Nv24)
    }

    /// The pixels (left, top, right, bottom) that are not equal in `old`. A
    /// screen that rests is still recorded now and then, as a new picture.
    #[must_use]
    pub fn changed(&self, old: &Self) -> Option<[u32; 4]> {
        let whole = Some([0, 0, self.width, self.height]);
        if self == old {
            return None;
        }
        let kind = |of: &Self| {
            let plain = matches!(of.pixels, Pixels::Readable(_)) && !of.fine();
            (of.width, of.height, of.person.is_some() || !plain)
        };
        if kind(self) != kind(old) || kind(self).2 || self.color() != old.color() {
            return whole;
        }
        let (mut found, mut bottom): (Option<[u32; 4]>, u32) = (None, 0);
        // Colour is stored as pairs that two columns and two rows share.
        let wide = self.width.next_multiple_of(2) as usize;
        let planes = self.planes().into_iter().zip(old.planes());
        for (((now, stride), (before, other)), each) in planes.zip([1, 2]) {
            let rows = self.height.div_ceil(each) as usize;
            let line = |n: usize| {
                let at = |stride: u32| n * stride as usize..n * stride as usize + wide;
                Some((now.get(at(stride))?, before.get(at(other))?))
            };
            for n in 0..rows {
                let Some((a, b)) = line(n) else {
                    return whole;
                };
                if a == b {
                    continue;
                }
                let differs = |i: &usize| a[*i] != b[*i];
                let left = (0..wide).find(differs).unwrap_or(0) as u32 & !1;
                let right = (0..wide).rfind(differs).map_or(wide, |i| i + 1) as u32;
                let (top, right) = (n as u32 * each, right.next_multiple_of(2));
                let [l, t, r, _] = found.unwrap_or([left, top, right, 0]);
                found = Some([l.min(left), t.min(top), r.max(right), 0]);
                bottom = bottom.max(top + each);
            }
        }
        found.map(|[left, top, right, _]| [left, top, right, bottom])
    }

    /// The two planes with the bytes from one row to the next.
    #[must_use]
    pub fn planes(&self) -> [(&[u8], u32); 2] {
        [0, 1].map(|plane| match &self.pixels {
            Pixels::Readable(frame) => (
                frame.plane_data(plane as u32).unwrap_or_default(),
                frame.plane_stride()[plane].unsigned_abs(),
            ),
            Pixels::Decoder(..) => (&[][..], 0),
        })
    }

    /// The two planes where the decoder wrote them, when they are not readable.
    #[must_use]
    pub fn video_memory(&self) -> Option<[Plane<'_>; 2]> {
        let Pixels::Decoder(buffer, layout) = &self.pixels else {
            return None;
        };
        let plane = |n| Plane::of(buffer, n, *layout, [self.width, self.height]);
        Some([plane(0)?, plane(1)?])
    }
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp && self.person == other.person
    }
}

/// The recorded screen with the camera, by time.
pub struct Footage {
    screen: Reader,
    person: Option<Reader>,
}

impl Footage {
    /// # Errors
    ///
    /// Fails when the screen's recording cannot be read.
    pub fn open(project: &Project) -> Result<Self, Problem> {
        Self::shared(project, &[])
    }
    // Decode one full-size still without the export queue or seek history.
    pub(crate) fn paused(project: &Project, at: [f64; 2]) -> Option<Picture> {
        let mut screen = Reader::video(
            &project.screen(),
            project.recording.source == crate::project::SourceKind::Window,
            &[],
            None,
            1,
        )
        .ok()?;
        let mut picture = screen.at(at[0])?;
        drop(screen);
        let camera = project.camera();
        if camera.exists() {
            picture.person = Reader::open(&camera)
                .ok()
                .and_then(|mut reader| reader.camera_at(at[1]))
                .map(Box::new);
        }
        Some(picture)
    }
    pub(crate) fn preview(project: &Project) -> Result<Self, Problem> {
        let recording = &project.recording;
        let path = project.screen();
        let camera = project.camera();
        let mut screen = Reader::video(
            &path,
            recording.source == crate::project::SourceKind::Window,
            &[],
            Some([recording.width, recording.height]),
            1,
        )?;
        screen.history = 32_000_000;
        Ok(Self {
            screen,
            person: camera
                .exists()
                .then(|| Reader::open(&camera).ok())
                .flatten(),
        })
    }

    /// Leaves pictures in memory of the decoder when it has one of `layouts`.
    ///
    /// # Errors
    ///
    /// Fails when the screen's recording cannot be read.
    pub fn shared(project: &Project, layouts: &[u64]) -> Result<Self, Problem> {
        let camera = project.camera();
        Ok(Self {
            screen: Reader::video(
                &project.screen(),
                project.recording.source == crate::project::SourceKind::Window,
                layouts,
                None,
                6,
            )?,
            person: (project.edit.style.camera.visible && camera.try_exists()?)
                .then(|| Reader::open(&camera))
                .transpose()?,
        })
    }

    /// Why there are no more pictures, when that is not the end.
    #[must_use]
    pub fn broken(&self) -> Option<&str> {
        let person = self
            .person
            .as_ref()
            .and_then(|person| person.broken.as_deref());
        self.screen.broken.as_deref().or(person)
    }

    pub(crate) fn missing_screen(&self, requested: f64) -> bool {
        // A live screen sends a keepalive every half second, even when idle.
        self.screen.ended
            && self
                .screen
                .current
                .as_ref()
                .is_none_or(|p| requested > p.time + 1.)
    }

    /// The pictures on screen at `t` seconds.
    pub fn at(&mut self, t: f64) -> Option<Picture> {
        self.at_times([t, t])
    }

    // During long jumps show the preceding keyframe without downloading
    // every intervening frame. Leave it queued for the exact seek on release.
    pub(crate) fn scrub(&mut self, t: [f64; 2]) -> Option<Picture> {
        self.screen.seek(t[0]);
        if let Some(frame) = &self.screen.next
            && (t[0] - frame.time).abs() <= 1.
        {
            return Some(frame.clone());
        }
        self.at_times(t)
    }

    pub(crate) fn at_times(&mut self, [t, camera]: [f64; 2]) -> Option<Picture> {
        let person = self
            .person
            .as_mut()
            .and_then(|person| person.camera_at(camera));
        Some(Picture {
            person: person.map(Box::new),
            ..self.screen.at(t)?
        })
    }
}

// Seconds ahead from which seeking is faster than reading on. Recordings have a
// whole picture among every ten.
const FAR: f64 = 0.25;

const SHARES: &str = "vah264dec";

const ENCODED: &str = "matroskademux ! identity name=encoded !";

// Bytes of pictures to remember while going back.
const PASSED: usize = 160_000_000;

/// Pictures of one recorded video, by time.
pub struct Reader {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    current: Option<Picture>,
    next: Option<Picture>,
    ended: bool,
    // Why reading stopped before the end.
    broken: Option<String>,
    // Pictures right before the current one while going back, as each step
    // back would otherwise read them all again.
    passed: VecDeque<Picture>,
    back: bool,
    history: usize,
}

type Problem = Box<dyn std::error::Error + Send + Sync>;

// Studio's AVC access units use four-byte lengths. Keep the sequence and
// picture parameter sets before the first slice, including their lengths.
fn parameter_sets(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut headers = Vec::new();
    let mut kinds = 0;
    while let Some((length, rest)) = data.split_first_chunk::<4>() {
        let n = u32::from_be_bytes(*length) as usize;
        let unit = rest.get(..n)?;
        match unit.first()? & 31 {
            1..=5 => break,
            kind @ (7 | 8) => {
                if headers.len() + 4 + n > 65536 {
                    return None;
                }
                headers.extend_from_slice(length);
                headers.extend_from_slice(unit);
                kinds |= 1 << (kind - 7);
            }
            _ => {}
        }
        data = &rest[n..];
    }
    (kinds == 3).then_some(headers)
}

// Older recordings store the original H.264 configuration in the Matroska
// header. A later window resize may update it only once, in the video itself.
// Index changes on the first seek so jumping past one restores the same
// decoder state as playing through it. No decoded pixels or files to cache.
fn window_headers(path: &Path) -> Vec<(gst::ClockTime, Vec<u8>)> {
    let mut changes = Vec::new();
    let Ok(pipeline) = gst::parse::launch(
        "filesrc name=file ! matroskademux ! identity drop-buffer-flags=delta-unit ! \
         h264parse config-interval=-1 ! appsink name=out sync=false max-buffers=4 caps=video/x-h264,stream-format=avc3,alignment=au",
    ) else {
        return changes;
    };
    let Ok(pipeline) = pipeline.downcast::<gst::Pipeline>() else {
        return changes;
    };
    let Some(sink) = pipeline
        .by_name("out")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
    else {
        return changes;
    };
    let Some(file) = pipeline.by_name("file") else {
        return changes;
    };
    file.set_property("location", path);
    if pipeline.set_state(gst::State::Playing).is_ok() {
        while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_seconds(5)) {
            if let Some(buffer) = sample.buffer()
                && let Some(t) = buffer.pts()
                && let Ok(bytes) = buffer.map_readable()
                && let Some(sets) = parameter_sets(&bytes)
                && changes.last().is_none_or(|(_, last)| last != &sets)
            {
                changes.push((t, sets));
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    changes
}

// Install on the encoded side, before the decoder sees the first picture
// after a seek. AVC3 carries its parameter sets in every random-access frame.
fn restore_headers(pad: &gst::Pad, path: &Path) {
    let path = path.to_owned();
    let headers = std::sync::OnceLock::new();
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        if let Some(buffer) = info.buffer_mut()
            && buffer.flags().contains(gst::BufferFlags::DISCONT)
            && let Some(t) = buffer.pts()
            && (t > gst::ClockTime::ZERO || headers.get().is_some())
        {
            let changes = headers.get_or_init(|| {
                let config = pad
                    .current_caps()
                    .and_then(|caps| caps.structure(0)?.get::<gst::Buffer>("codec_data").ok());
                // The seven-byte AVC configuration record with no parameter
                // sets is what matroskademux supplies for new AVC3 takes.
                if config.is_some_and(|c| c.size() > 7) {
                    window_headers(&path)
                } else {
                    Vec::new()
                }
            });
            if changes.len() > 1 {
                let index = changes
                    .partition_point(|(at, _)| *at <= t)
                    .saturating_sub(1);
                buffer
                    .make_mut()
                    .prepend_memory(gst::Memory::from_slice(changes[index].1.clone()));
            }
        }
        gst::PadProbeReturn::Ok
    });
}

impl Reader {
    /// Duration reported by the container or decoder, in seconds.
    #[must_use]
    pub fn duration(&self) -> Option<f64> {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|duration| duration.nseconds() as f64 / 1e9)
            .filter(|duration| duration.is_finite() && *duration > 0.)
    }

    /// Size of the first decoded picture.
    #[must_use]
    pub fn dimensions(&self) -> Option<[u32; 2]> {
        self.next
            .as_ref()
            .or(self.current.as_ref())
            .map(|picture| [picture.width, picture.height])
    }

    /// # Errors
    ///
    /// Fails when the file is missing or no decoder can read it.
    pub fn open(path: &Path) -> Result<Self, Problem> {
        Self::video(
            path,
            path.extension().is_some_and(|s| s == "mkv"),
            &[],
            None,
            6,
        )
    }

    fn video(
        path: &Path,
        window: bool,
        layouts: &[u64],
        preview: Option<[u32; 2]>,
        buffers: u32,
    ) -> Result<Self, Problem> {
        gst::init()?;
        let kind = path.extension().and_then(|kind| kind.to_str());
        if kind == Some("png") || path.to_string_lossy().ends_with(".png.part") {
            return Self::unmoving(path);
        }
        if kind == Some("mkv") && !layouts.is_empty() && gst::ElementFactory::find(SHARES).is_some()
        {
            // The usual way chooses the memory before it knows who reads it.
            let mut caps: Vec<_> = layouts.iter().map(|layout| shared_caps(*layout)).collect();
            caps.push("video/x-raw,format=NV12".into());
            let chain = format!("{ENCODED} h264parse ! {SHARES}");
            if let Ok(reader) = Self::with(path, &chain, &caps.join(";"), 6) {
                return Ok(reader);
            }
        }
        let demux = if window { ENCODED } else { "" };
        let chain = format!("{demux} decodebin ! videoconvert n-threads=2");
        // Scale large previews before crossing the appsink. The export,
        // analysis and recognition readers keep the full source resolution.
        if let Some([w, h]) = preview
            && w.max(h) > 1920
            && w.min(h) > 0
        {
            let even =
                |v: u32| ((f64::from(v) * 960. / f64::from(w.max(h))).round() as u32).max(1) * 2;
            let caps = format!(
                "video/x-raw,format=NV12,width={},height={}",
                even(w),
                even(h)
            );
            if let Ok(reader) = Self::with(
                path,
                &format!("{chain} ! videoscale n-threads=2 add-borders=false"),
                &caps,
                1,
            ) {
                return Ok(reader);
            }
        }
        Self::with(path, &chain, "video/x-raw,format=NV12", buffers)
    }

    fn with(path: &Path, chain: &str, caps: &str, buffers: u32) -> Result<Self, Problem> {
        let pipeline = gst::parse::launch(&format!(
            "filesrc name=file ! {chain} ! appsink name=out sync=false max-buffers={buffers}",
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline")?;
        pipeline
            .by_name("file")
            .ok_or("no file element")?
            .set_property("location", path);
        let sink = pipeline
            .by_name("out")
            .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok())
            .ok_or("no output element")?;
        sink.set_caps(Some(&gst::Caps::from_str(caps)?));
        if let Some(pad) = sink.static_pad("sink") {
            // Video memory comes only to who asks where its planes are.
            pad.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM, |_, info| {
                if let Some(gst::QueryViewMut::Allocation(query)) =
                    info.query_mut().map(gst::QueryRef::view_mut)
                {
                    query.add_allocation_meta::<gst_video::VideoMeta>(None);
                    return gst::PadProbeReturn::Handled;
                }
                gst::PadProbeReturn::Ok
            });
        }
        if let Some(pad) = pipeline
            .by_name("encoded")
            .and_then(|e| e.static_pad("src"))
        {
            restore_headers(&pad, path);
        }
        pipeline.set_state(gst::State::Playing)?;
        let mut reader = Self {
            pipeline,
            sink,
            current: None,
            next: None,
            ended: false,
            broken: None,
            passed: VecDeque::new(),
            back: false,
            history: PASSED,
        };
        reader.next = reader.pull();
        if reader.next.is_none() {
            return Err(reader.problem().into());
        }
        Ok(reader)
    }

    fn unmoving(path: &Path) -> Result<Self, Problem> {
        let pixels = image::open(path)?.to_rgba8();
        let (width, height) = pixels.dimensions();
        let info =
            gst_video::VideoInfo::builder(gst_video::VideoFormat::Nv24, width, height).build()?;
        let buffer = gst::Buffer::from_mut_slice(split(&pixels, &info));
        let frame =
            gst_video::VideoFrame::from_buffer_readable(buffer, &info).map_err(|_| "wrong size")?;
        Ok(Self {
            pipeline: gst::Pipeline::new(),
            sink: gst_app::AppSink::builder().build(),
            current: Some(Picture::new(
                0.,
                [width, height],
                Pixels::Readable(Arc::new(frame)),
            )),
            next: None,
            ended: true,
            broken: None,
            passed: VecDeque::new(),
            back: false,
            history: PASSED,
        })
    }

    pub(crate) fn failed(&self) -> bool {
        self.broken.is_some()
    }

    fn problem(&self) -> String {
        let broken = self.broken.clone().or_else(|| self.error());
        broken.unwrap_or_else(|| "no pictures in this file".into())
    }

    fn error(&self) -> Option<String> {
        let message = self
            .pipeline
            .bus()?
            .pop_filtered(&[gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Error(error) => Some(error.error().to_string()),
            _ => None,
        }
    }

    fn pull(&mut self) -> Option<Picture> {
        let sample = self.sink.try_pull_sample(gst::ClockTime::from_seconds(10));
        let Some(sample) = sample else {
            self.ended = true;
            // An error also ends the stream.
            let error = self.error();
            if error.is_some() || !self.sink.is_eos() {
                self.broken = Some(error.unwrap_or_else(|| "the decoder stopped".into()));
            }
            return None;
        };
        let caps = sample.caps()?;
        let buffer = sample.buffer_owned()?;
        // MP4 edit lists can hide a decoder lead-in. Use presentation
        // time in the stream, including after a seek.
        let pts = buffer.pts().unwrap_or_default();
        let time = sample
            .segment()
            .and_then(|s| s.downcast_ref::<gst::ClockTime>())
            .and_then(|s| s.to_stream_time(pts))
            .unwrap_or(pts)
            .nseconds() as f64
            / 1e9;
        if let Some(layout) = shared_layouts(caps).first() {
            let side = |name| caps.structure(0)?.get::<i32>(name).ok()?.try_into().ok();
            let size = [side("width")?, side("height")?];
            if let Err(error) = crate::project::check_size(size[0], size[1]) {
                self.broken = Some(error.to_string());
                return None;
            }
            if let Err(error) = Plane::of(&buffer, 0, *layout, size)?.written() {
                self.broken = Some(error);
                return None;
            }
            return Some(Picture::new(time, size, Pixels::Decoder(buffer, *layout)));
        }
        let info = gst_video::VideoInfo::from_caps(caps).ok()?;
        let size = [info.width(), info.height()];
        if let Err(error) = crate::project::check_size(size[0], size[1]) {
            self.broken = Some(error.to_string());
            return None;
        }
        let frame = gst_video::VideoFrame::from_buffer_readable(buffer, &info).ok()?;
        Some(Picture::new(time, size, Pixels::Readable(Arc::new(frame))))
    }

    /// The next recorded picture, in order.
    pub fn advance(&mut self) -> Option<Picture> {
        let picture = self.next.take()?;
        self.next = self.pull();
        if self.next.is_none() && !self.ended && !self.failed() {
            self.broken = Some("The picture could not be decoded.".into());
        }
        let before = self.current.replace(picture.clone());
        if let Some(before) = before.filter(|_| self.back) {
            let bytes = before.width as usize * before.height as usize * 3 / 2;
            while self.passed.len() >= (self.history / bytes).max(1) {
                self.passed.pop_front();
            }
            self.passed.push_back(before);
        }
        Some(picture)
    }

    /// The picture on screen at `t` seconds: the last one recorded before it.
    pub fn at(&mut self, t: f64) -> Option<Picture> {
        let behind = self.current.as_ref().is_some_and(|p| t < p.time - 0.001);
        let far = self.next.as_ref().is_some_and(|p| t > p.time + FAR);
        if behind {
            let known = self.passed.partition_point(|p| p.time <= t + 0.001);
            if known > 0 {
                return self.passed.get(known - 1).cloned();
            }
        }
        self.back = behind;
        if behind || far {
            self.seek(t);
        }
        if !behind {
            self.passed.clear();
        }
        while self.next.as_ref().is_some_and(|next| next.time <= t) || self.current.is_none() {
            if self.advance().is_none() {
                break;
            }
        }
        self.current.clone()
    }

    fn camera_at(&mut self, t: f64) -> Option<Picture> {
        let picture = self.at(t)?;
        // Studio writes the camera at 30 frames per second.
        (!self.ended || t < picture.time + 1. / 30.).then_some(picture)
    }

    fn seek(&mut self, t: f64) {
        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_BEFORE;
        let to = gst::ClockTime::from_nseconds((t.max(0.) * 1e9) as u64);
        if self.pipeline.seek_simple(flags, to).is_ok() {
            self.ended = false;
            self.current = None;
            self.passed.clear();
            self.next = self.pull();
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn shared_caps(layout: u64) -> String {
    let layout = if layout == 0 {
        String::new()
    } else {
        format!(":{layout:#018x}")
    };
    format!("video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=(string)\"NV12{layout}\"")
}

fn shared_layouts(caps: &gst::CapsRef) -> Vec<u64> {
    let mut found = Vec::new();
    for (structure, features) in caps.iter_with_features() {
        if !features.contains("memory:DMABuf") {
            continue;
        }
        let names = match structure.get::<gst::List>("drm-format") {
            Ok(list) => list.iter().filter_map(|v| v.get::<String>().ok()).collect(),
            Err(_) => Vec::from_iter(structure.get::<String>("drm-format").ok()),
        };
        found.extend(names.iter().filter_map(|name| {
            let layout = name.strip_prefix("NV12")?;
            if layout.is_empty() {
                return Some(0);
            }
            u64::from_str_radix(layout.strip_prefix(":0x")?, 16).ok()
        }));
    }
    found
}

/// Pictures in memory of the encoder.
pub struct Pool {
    pool: gst::BufferPool,
    pub layout: u64,
}

impl Pool {
    fn of(source: &gst_app::AppSrc, info: &gst_video::VideoInfo, wanted: &[u64]) -> Option<Self> {
        let encoder = source.static_pad("src")?.peer()?;
        let known = shared_layouts(&encoder.query_caps(None));
        let layout = *known.iter().find(|layout| wanted.contains(layout))?;
        let mut caps = gst::Caps::from_str(&shared_caps(layout)).ok()?;
        let plain = info.to_caps().ok()?;
        for (name, value) in plain.structure(0)?.iter() {
            if name != "format" {
                caps.make_mut().set_value(name, value.clone());
            }
        }
        let mut query = gst::query::Allocation::new(Some(&caps), true);
        if !encoder.query(&mut query) {
            return None;
        }
        let pool = query
            .allocation_pools()
            .into_iter()
            .find_map(|pool| pool.0)?;
        pool.set_active(true).ok()?;
        source.set_caps(Some(&caps));
        Some(Self { pool, layout })
    }

    /// Memory for one more frame.
    ///
    /// # Errors
    ///
    /// Fails when there is none.
    pub fn next(&self) -> Result<gst::Buffer, String> {
        self.pool
            .acquire_buffer(None)
            .map_err(|error| error.to_string())
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let _ = self.pool.set_active(false);
    }
}

/// A drawn frame on its way into a file.
pub enum Frame {
    Drawn(crate::render::Drawn),
    Ready(gst::Buffer),
}

// Splits packed RGBA pixels into light and colour as BT.709 video has them.
//
// The converter of the media framework rounds down, which leaves white greenish.
fn split(pixels: &[u8], info: &gst_video::VideoInfo) -> Vec<u8> {
    let mut whole = vec![0; info.size()];
    let (light, color) = whole.split_at_mut(info.offset()[1]);
    let [across, stride] = [0, 1].map(|plane| info.stride()[plane].unsigned_abs() as usize);
    let rows = pixels.chunks_exact(info.width() as usize * 4);
    let lines = light.chunks_mut(across).zip(color.chunks_mut(stride));
    for ((light, color), row) in lines.zip(rows) {
        let color = color.as_chunks_mut::<2>().0;
        for ((light, color), p) in light.iter_mut().zip(color).zip(row.as_chunks::<4>().0) {
            let [r, g, b] = [p[0], p[1], p[2]].map(i32::from);
            let scaled = |sum: i32, from: i32| ((sum + (from << 16) + (1 << 15)) >> 16) as u8;
            *light = scaled(11966 * r + 40254 * g + 4064 * b, 16);
            *color = [
                scaled(-6596 * r - 22189 * g + 28785 * b, 128),
                scaled(28784 * r - 26145 * g - 2639 * b, 128),
            ];
        }
    }
    whole
}

/// Writes the finished video.
pub struct Writer {
    pipeline: gst::Pipeline,
    source: gst_app::AppSrc,
    sound: Option<gst_app::AppSrc>,
    info: gst_video::VideoInfo,
    rate: u32,
    count: u64,
    last: Option<gst::Buffer>,
    /// Where the encoder wants its frames, when a graphics device can.
    pub pool: Option<Pool>,
    pub encoder: &'static str,
}

const IN_MEMORY: &str =
    "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709 ! ";

const ENCODERS: [(&str, &str); 5] = [
    (
        "vah264enc",
        "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709 ! \
         vah264enc rate-control=cqp qpi=19 qpp=21 qpb=23 key-int-max=120",
    ),
    (
        "vah264lpenc",
        "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709 ! \
         vah264lpenc rate-control=cqp qpi=19 qpp=21 qpb=23 key-int-max=120",
    ),
    (
        "nvh264enc",
        "nvh264enc preset=p2 tune=high-quality rc-mode=constqp qp-const=20 gop-size=120",
    ),
    (
        "x264enc",
        "x264enc pass=qual quantizer=18 vbv-buf-capacity=0 speed-preset=fast key-int-max=120",
    ),
    ("openh264enc", "openh264enc bitrate=12000000 gop-size=120"),
];

const WEBM: [(&str, &str); 1] = [(
    "vp9enc",
    "videoconvert n-threads=4 ! vp9enc name=vp9 deadline=1 cpu-used=8 lag-in-frames=0 \
     row-mt=true tile-columns=2 end-usage=cq cq-level=22 target-bitrate=40000000 \
     keyframe-max-dist=120",
)];

const SOUND_ENCODERS: [(&str, &str); 3] = [
    ("fdkaacenc", "fdkaacenc bitrate=192000 ! aacparse"),
    ("avenc_aac", "avenc_aac bitrate=192000 ! aacparse name=aac"),
    ("opusenc", "opusenc bitrate=160000 ! opusparse"),
];

impl Writer {
    /// # Errors
    ///
    /// Fails when no encoder works or the file cannot be created.
    pub fn create(
        path: &Path,
        size: [u32; 2],
        rate: u32,
        format: crate::export::Format,
        sound: bool,
        layouts: &[u64],
    ) -> Result<Self, Problem> {
        gst::init()?;
        let mut last: Problem = "no video encoder is installed".into();
        let there = |(name, _): &&(&str, &str)| gst::ElementFactory::find(name).is_some();
        use crate::export::Format;
        let (encoders, sounds, file): (&[_], &[_], _) = match format {
            Format::Gif => return Err("GIF uses its own writer".into()),
            Format::ProRes => (
                &[
                    (
                        "avenc_prores",
                        "videoconvert n-threads=4 ! video/x-raw,format=I422_10LE ! avenc_prores threads=auto",
                    ),
                    (
                        "avenc_prores_ks",
                        "videoconvert n-threads=4 ! video/x-raw,format=I422_10LE ! avenc_prores_ks profile=standard threads=auto",
                    ),
                ],
                &[(
                    "audioconvert",
                    "audio/x-raw,format=S16LE,layout=interleaved",
                )],
                " ! queue ! qtmux name=mux",
            ),
            Format::WebM => (
                &WEBM,
                &SOUND_ENCODERS[2..],
                " ! queue max-size-time=0 max-size-bytes=0 max-size-buffers=0 ! \
                 webmmux name=mux writing-app=Studio",
            ),
            Format::Mp4 => (
                &ENCODERS,
                &SOUND_ENCODERS[..],
                " ! h264parse ! video/x-h264,profile=high ! \
                 queue max-size-time=0 max-size-bytes=0 max-size-buffers=0 ! \
                 mp4mux name=mux faststart=true",
            ),
        };
        let sound = sounds.iter().filter(|_| sound).find(there);
        let sound = sound.map_or(String::new(), |(_, encoder)| {
            format!(
                " appsrc name=sound format=time max-bytes=0 max-buffers=0 max-time=0 ! \
                 audioconvert ! audioresample ! {encoder} ! queue ! mux."
            )
        });
        // Video hardware takes frames as they are when they are in its memory.
        let direct = encoders
            .iter()
            .filter(|_| !layouts.is_empty())
            .filter(there);
        for (name, encoder) in direct {
            let Some(encoder) = encoder.strip_prefix(IN_MEMORY) else {
                continue;
            };
            let pipeline = format!(
                "appsrc name=in format=time block=true max-bytes=0 max-buffers=4 ! \
                 {encoder}{file} ! filesink name=file {sound}"
            );
            if let Ok(mut writer) = Self::with(path, size, rate, name, &pipeline) {
                writer.pool = Pool::of(&writer.source, &writer.info, layouts);
                if writer.pool.is_some() {
                    return Ok(writer);
                }
            }
        }
        for (name, encoder) in encoders.iter().filter(there) {
            let pipeline = format!(
                "appsrc name=in format=time block=true max-bytes=0 max-buffers=4 ! \
                 {encoder}{file} ! filesink name=file {sound}"
            );
            match Self::with(path, size, rate, name, &pipeline) {
                Ok(writer) => return Ok(writer),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn with(
        path: &Path,
        size: [u32; 2],
        rate: u32,
        name: &'static str,
        pipeline: &str,
    ) -> Result<Self, Problem> {
        let pipeline = gst::parse::launch(pipeline)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "not a pipeline")?;
        let info = gst_video::VideoInfo::builder(gst_video::VideoFormat::Nv12, size[0], size[1])
            .fps(gst::Fraction::new(rate as i32, 1))
            .colorimetry(&gst_video::VideoColorimetry::from_str("bt709")?)
            .build()?;
        let source = pipeline
            .by_name("in")
            .and_then(|source| source.downcast::<gst_app::AppSrc>().ok())
            .ok_or("no input element")?;
        source.set_caps(Some(&info.to_caps()?));
        let sound = pipeline
            .by_name("sound")
            .and_then(|source| source.downcast::<gst_app::AppSrc>().ok());
        // libav's AAC encoder prepends one access unit of priming.
        // Remove that unit and give the following packets their input times.
        if let Some(aac) = pipeline.by_name("aac") {
            let delay =
                gst::ClockTime::from_nseconds(1_024_000_000_000 / u64::from(crate::sound::RATE));
            aac.static_pad("src").ok_or("no AAC output")?.add_probe(
                gst::PadProbeType::BUFFER,
                move |_, info| {
                    if let Some(buffer) = info.buffer_mut()
                        && let Some(pts) = buffer.pts()
                    {
                        if pts < delay {
                            return gst::PadProbeReturn::Drop;
                        }
                        let writable = buffer.make_mut();
                        writable.set_pts(pts - delay);
                        writable.set_dts(pts - delay);
                    }
                    gst::PadProbeReturn::Ok
                },
            );
        }
        if let Some(sound) = &sound {
            sound.set_caps(Some(&crate::sound::format()));
        }
        pipeline
            .by_name("file")
            .ok_or("no file element")?
            .set_property("location", path);
        if let Some(encoder) = pipeline.by_name("vp9") {
            let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
            encoder.set_property("threads", cores.min(16) as i32);
        }
        if let Err(error) = pipeline.set_state(gst::State::Playing) {
            let _ = pipeline.set_state(gst::State::Null);
            return Err(error.into());
        }
        Ok(Self {
            pipeline,
            source,
            sound,
            info,
            rate,
            count: 0,
            last: None,
            pool: None,
            encoder: name,
        })
    }

    /// Adds one frame of light and colour, or shows the last one again.
    ///
    /// # Errors
    ///
    /// Fails when the encoder or the disk does.
    pub fn push(&mut self, frame: Option<Frame>) -> Result<(), Problem> {
        match frame {
            Some(Frame::Drawn(frame)) if frame.as_ref().len() != self.info.size() => {
                return Err("a frame of another size".into());
            }
            Some(Frame::Drawn(frame)) => self.last = Some(gst::Buffer::from_slice(frame)),
            Some(Frame::Ready(buffer)) => self.last = Some(buffer),
            None => {}
        }
        let mut buffer = self.last.clone().ok_or("no frame yet")?;
        buffer.make_mut();
        let time = |n: u64| gst::ClockTime::from_nseconds(n * 1_000_000_000 / u64::from(self.rate));
        if let Some(buffer) = buffer.get_mut() {
            buffer.set_pts(time(self.count));
            buffer.set_duration(time(self.count + 1) - time(self.count));
        }
        self.count += 1;
        self.source
            .push_buffer(buffer)
            .map_err(|error| self.failure().unwrap_or_else(|| error.into()))?;
        Ok(())
    }

    /// Adds sound that belongs to the next frame.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn push_sound(&mut self, buffer: gst::Buffer) -> Result<(), Problem> {
        if let Some(sound) = &self.sound {
            sound.push_buffer(buffer)?;
        }
        Ok(())
    }

    fn failure(&self) -> Option<Problem> {
        let message = self
            .pipeline
            .bus()?
            .pop_filtered(&[gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Error(error) => Some(output_error(error.error())),
            _ => None,
        }
    }

    /// Completes the file.
    ///
    /// # Errors
    ///
    /// Fails when the last part could not be written.
    pub fn finish(self) -> Result<(), Problem> {
        self.source.end_of_stream()?;
        if let Some(sound) = &self.sound {
            sound.end_of_stream()?;
        }
        let bus = self.pipeline.bus().ok_or("no message bus")?;
        let message = bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(60),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .ok_or("the encoder did not finish")?;
        match message.view() {
            gst::MessageView::Error(error) => Err(output_error(error.error())),
            _ => Ok(()),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn output_error(error: gst::glib::Error) -> Problem {
    if error.matches(gst::ResourceError::NoSpaceLeft) {
        return std::io::Error::from(std::io::ErrorKind::StorageFull).into();
    }
    error.to_string().into()
}
