//! The recordings on this computer.

use crate::export::straight;
use crate::media::{Footage, Picture, Reader};
use crate::pointer::Track;
use crate::project::{self, EXTENSION, Project, RECORDING, Recording, SOUND, SourceKind};
use crate::record;
use crate::render::Offscreen;
use crate::scene::Plan;
use crate::{sound, still};
use gstreamer as gst;
use gstreamer::prelude::*;
use iced::widget::image::Handle;
use std::path::{Path, PathBuf};

// A still of the finished video, made again when the edit changes.
const POSTER: &str = "poster-v3.png";
// Pictures that may show a window bar, which is no longer drawn.
const OLD_POSTER: &str = "poster-v2.png";

#[derive(Clone, Debug)]
pub struct Entry {
    pub folder: PathBuf,
    pub name: String,
    pub recording: Recording,
    /// Width over height of the finished video.
    pub ratio: f64,
    /// Seconds of the finished video.
    pub length: f64,
    pub poster: Option<Handle>,
    pub unavailable: Option<String>,
    pub private: bool,
    /// The poster is missing or shows an older edit; see [`paint`].
    pub outdated: bool,
}

#[must_use]
pub fn poster_of(project: &Project) -> PathBuf {
    project.folder.join(POSTER)
}

/// Where recordings and finished videos are kept.
#[must_use]
pub fn folder() -> PathBuf {
    dirs::video_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_default()
        .join("Studio")
}

const TRASH: &str = ".studio-trash";

pub fn put_aside(folder: &Path) -> std::io::Result<PathBuf> {
    let trash = folder.with_file_name(TRASH);
    if let Err(error) = project::private_directory(&trash)
        && (error.kind() != std::io::ErrorKind::AlreadyExists
            || !trash.symlink_metadata()?.is_dir())
    {
        return Err(error);
    }
    let slot = tempfile::Builder::new()
        .prefix("deleted-")
        .tempdir_in(trash)?;
    let aside = slot.path().join(folder.file_name().unwrap_or_default());
    std::fs::rename(folder, &aside)?;
    let _ = slot.keep();
    Ok(aside)
}

pub fn put_back(aside: &Path) -> std::io::Result<PathBuf> {
    let slot = aside
        .parent()
        .ok_or_else(|| std::io::Error::other("missing trash folder"))?;
    let trash = slot
        .parent()
        .ok_or_else(|| std::io::Error::other("missing trash folder"))?;
    let library = trash
        .parent()
        .ok_or_else(|| std::io::Error::other("missing library"))?;
    let folder = project::create(library, &project::name_of(aside))?;
    if let Err(error) = std::fs::rename(aside, &folder) {
        let _ = std::fs::remove_dir(&folder);
        return Err(error);
    }
    let _ = std::fs::remove_dir(slot);
    Ok(folder)
}

/// Recordings in the library, newest first.
#[must_use]
pub fn list(folder: &Path) -> Vec<Entry> {
    let mut entries = Vec::new();
    let projects = scan(folder, |path, error| {
        let Ok(recording) = project::read::<Recording>(&path.join(RECORDING)) else {
            return;
        };
        if recording.duration <= 0. || recording.check().is_err() {
            return;
        }
        entries.push(Entry {
            name: project::name_of(path),
            folder: path.to_owned(),
            ratio: f64::from(recording.width) / f64::from(recording.height),
            length: recording.duration,
            recording,
            poster: None,
            private: true,
            outdated: false,
            unavailable: Some(error.to_string()),
        });
    });
    entries.extend(projects.into_iter().map(|project| {
        let private = project.edit.private();
        if private && let Ok(_lock) = project.lock_pictures() {
            let _ = clear_pictures(&project.folder);
        }
        let poster = (!private)
            .then(|| project.folder.join(POSTER))
            .filter(|path| !outdated(&project) && project::check_image(path).is_ok())
            .and_then(|path| image::open(path).ok())
            .map(|poster| {
                let rgba = poster.into_rgba8();
                Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
            });
        Entry {
            private,
            unavailable: None,
            outdated: !private && poster.is_none(),
            poster,
            ratio: project.edit.style.shape.ratio(&project.recording),
            length: project.edit.length(),
            name: project.edit.name,
            recording: project.recording,
            folder: project.folder,
        }
    }));
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.recording.created));
    entries
}

/// Every readable recording with its edit, newest first.
#[must_use]
pub fn projects(folder: &Path) -> Vec<Project> {
    scan(folder, |_, _| {})
}

fn scan(folder: &Path, mut unavailable: impl FnMut(&Path, std::io::Error)) -> Vec<Project> {
    let mut projects: Vec<Project> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()? != EXTENSION {
                return None;
            }
            let mut project = Project::open(&path)
                .map_err(|error| unavailable(&path, error))
                .ok()?;
            if project.recording.duration <= 0. {
                // Zero duration also means a recording is still in progress.
                let directory = std::fs::File::open(&path).ok()?;
                directory.try_lock().ok()?;
                // Recheck after locking in case Stop just committed the index.
                project = Project::open(&path).ok()?;
                if project.recording.duration > 0. {
                    return Some(project);
                }
                project = record::complete(&path, None).ok()?;
            }
            Some(project)
        })
        .collect();
    projects.sort_by_key(|project| std::cmp::Reverse(project.recording.created));
    projects
}

fn detail(picture: &Picture) -> f64 {
    let [(light, stride), _] = picture.planes();
    let rows = light.chunks(stride.max(1) as usize).step_by(8);
    let width = picture.width as usize;
    let (mut edges, mut all) = (0_u32, 1_u32);
    for row in rows.take(picture.height as usize / 8) {
        for pair in row[..width.min(row.len())].windows(4).step_by(4) {
            edges += u32::from(pair[0].abs_diff(pair[3]) > 24);
            all += 1;
        }
    }
    f64::from(edges) / f64::from(all)
}

/// One picture of the finished video.
///
/// # Errors
///
/// Fails when the recording cannot be read or drawn.
pub fn still(
    project: &Project,
    at: f64,
    short: u32,
) -> Result<image::DynamicImage, Box<dyn std::error::Error + Send + Sync>> {
    let plan = Plan::new(project.clone(), Track::of(project));
    let picture = Footage::open(project)?
        .at(project.edit.source_time(at))
        .ok_or("the recording has no pictures")?;
    draw(&plan, at, short, &picture)
}

fn draw(
    plan: &Plan,
    at: f64,
    short: u32,
    picture: &Picture,
) -> Result<image::DynamicImage, Box<dyn std::error::Error + Send + Sync>> {
    let size = plan.size(short);
    let mut screen = iced::futures::executor::block_on(Offscreen::new(size))?;
    let pixels = screen.frame(&plan.frame(at, 0., size.map(|v| v as f32)), picture)?;
    Ok(straight(size, pixels).ok_or("wrong size")?.into())
}

pub(crate) fn clear_pictures(folder: &Path) -> std::io::Result<()> {
    for name in [POSTER, OLD_POSTER, "poster.png", crate::activity::STRIP] {
        if let Err(e) = std::fs::remove_file(folder.join(name))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(())
}

fn outdated(project: &Project) -> bool {
    let written = |name| std::fs::metadata(project.folder.join(name)).and_then(|m| m.modified());
    let edited = written(crate::project::EDIT).ok();
    written(POSTER).map_or(true, |made| edited.is_some_and(|edited| made < edited))
}

/// Makes the poster of a recording again.
#[must_use]
pub fn paint(folder: &Path) -> Option<Handle> {
    let project = Project::open(folder).ok()?;
    let path = poster(&project).ok()?;
    // Under the same path the old picture would stay on the screen.
    Some(Handle::from_bytes(std::fs::read(path).ok()?))
}

fn poster(project: &Project) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let path = project.folder.join(POSTER);
    let track = Track::of(project);
    // A terminal can spend most of a long recording at a prompt.
    // Look just after its largest changes, before the next clear.
    let mut changes = Vec::new();
    if let Some(activity) = &track.activity {
        changes.extend(activity.opened.iter().filter(|d| d.area.height() > 0.09));
        let area = |d: &crate::activity::Deed| d.area.width() * d.area.height();
        changes.sort_by(|a, b| area(b).total_cmp(&area(a)));
    }
    let results: Vec<_> = changes
        .iter()
        .take(3)
        .map(|d| project.edit.video_time(d.end + 0.12))
        .collect();
    let mut whole = project.clone();
    whole.edit.zooms.clear();
    let plan = Plan::new(whole, track);
    let edit = &project.edit;
    let mut reader = Footage::open(project)?;
    let length = edit.length();
    // Zooms are where something happens, but one may meet an empty page.
    let zooms = edit.zooms.iter().take(4);
    let (_, at, picture) = zooms
        .map(|zoom| edit.video_time(f64::midpoint(zoom.start, zoom.end)))
        .chain(results)
        .chain([0.3, 0.5, 0.7].map(|part| part * length))
        .filter_map(|at| {
            let picture = reader.at_times(plan.picture_times(at))?;
            Some((detail(&picture), at, picture))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .ok_or("the recording has no pictures")?;
    let rendered = draw(&plan, at, 480, &picture)?;
    let _lock = project.lock_pictures()?;
    if !project.cache_allowed() {
        return Err("preview hidden".into());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&project.folder)?;
    rendered.write_to(temporary.as_file_mut(), image::ImageFormat::Png)?;
    temporary.persist(&path)?;
    let _ = std::fs::remove_file(project.folder.join(OLD_POSTER));
    Ok(path)
}

// Video extensions Studio accepts when opening an existing file.
const VIDEO_EXTENSIONS: [&str; 4] = ["mp4", "mov", "webm", "mkv"];

/// Whether `path` has a video extension Studio can open.
#[must_use]
pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| VIDEO_EXTENSIONS.iter().any(|v| ext.eq_ignore_ascii_case(v)))
}

/// Copies a file that the person chose, which can be on a network folder.
pub(crate) fn copy_file(from: &Path, to: &Path) -> std::io::Result<u64> {
    let _opened = std::fs::File::open(from)?;
    // The kernel's SMB client fills what a file gained since its folder was
    // listed with zeros, unless its name is looked up after opening it.
    let _ = std::fs::symlink_metadata(from);
    std::fs::copy(from, to)
}

/// Copies an existing video into a new Studio project in `library` without
/// changing the original file.
///
/// # Errors
///
/// Fails when the file is not a readable video or cannot be copied.
pub fn import_video(
    source: &Path,
    library: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    if !source.is_file() {
        return Err("not a regular file".into());
    }
    let ext = source
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
        .unwrap_or_else(|| "mp4".into());
    let title = source
        .file_stem()
        .map(|s| s.to_string_lossy().trim_start_matches('.').to_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Video".into());
    let folder = project::create(library, &title)?;
    let result = (|| -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
        let media_name = format!("video.{ext}");
        let dest = folder.join(&media_name);
        copy_file(source, &dest)?;
        let reader = Reader::open(&dest)?;
        let [width, height] = reader.dimensions().ok_or("no decodable video frames")?;
        let duration = reader
            .duration()
            .or_else(|| still::last(&dest).map(|t| t + 1. / 60.))
            .filter(|d| *d > 0.)
            .ok_or("unknown video duration")?;
        drop(reader);
        let recording = Recording {
            version: project::VERSION,
            created: jiff::Timestamp::now().as_second(),
            source: SourceKind::Video,
            width,
            height,
            scale: 1.,
            duration,
            media: Some(media_name),
        };
        recording.check()?;
        let audio = has_audio(&dest).map_err(|_| AudioImport)?;
        if audio {
            let sound = folder.join(SOUND);
            extract_audio(&dest, &sound).map_err(|_| AudioImport)?;
            if !sound::plays(&sound) {
                return Err(AudioImport.into());
            }
        }
        project::write(&folder.join("inputs.json"), &[false, audio])?;
        project::write(&folder.join(RECORDING), &recording)?;
        Ok(folder.clone())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    result
}

#[derive(Debug)]
pub(crate) struct AudioImport;

impl std::fmt::Display for AudioImport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Studio couldn’t read the sound in this video.")
    }
}
impl std::error::Error for AudioImport {}

fn has_audio(path: &Path) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let pipeline = gst::parse::launch("filesrc name=src ! parsebin ! fakesink")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline")?;
    pipeline
        .by_name("src")
        .ok_or("no source")?
        .set_property("location", path);
    let bus = pipeline.bus().ok_or("no bus")?;
    pipeline.set_state(gst::State::Paused)?;
    let message = bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(10),
        &[gst::MessageType::StreamCollection, gst::MessageType::Error],
    );
    // Let dynamic pads finish linking before tearing the pipeline down.
    let _ = pipeline.state(gst::ClockTime::from_seconds(10));
    let _ = pipeline.set_state(gst::State::Null);
    match message.as_ref().map(|message| message.view()) {
        Some(gst::MessageView::StreamCollection(streams)) => Ok(streams
            .stream_collection()
            .iter()
            .any(|stream| stream.stream_type().contains(gst::StreamType::AUDIO))),
        _ => Err(AudioImport.into()),
    }
}

// Extracts the audio stream of an imported video into `sound.mkv` so playback,
// waveform, volume, export mixing and captions all work without changing the
// original file.
fn extract_audio(from: &Path, to: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    gst::init()?;
    let pipeline = gst::parse::launch(
        "filesrc name=src ! decodebin ! audioconvert ! audioresample ! \
         opusenc bitrate=160000 ! matroskamux ! filesink name=out",
    )?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "not a pipeline")?;
    pipeline
        .by_name("src")
        .ok_or("no source")?
        .set_property("location", from);
    pipeline
        .by_name("out")
        .ok_or("no sink")?
        .set_property("location", to);
    pipeline.set_state(gst::State::Playing)?;
    let mut bytes = 0;
    let ended = pipeline.bus().is_some_and(|bus| {
        loop {
            if let Some(message) = bus.timed_pop_filtered(
                gst::ClockTime::from_seconds(120),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            ) {
                break message.type_() == gst::MessageType::Eos;
            }
            let written = std::fs::metadata(to).map_or(0, |m| m.len());
            if written <= bytes {
                break false;
            }
            bytes = written;
        }
    });
    let _ = pipeline.set_state(gst::State::Null);
    if !ended {
        let _ = std::fs::remove_file(to);
        return Err("could not extract audio".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_import_survives_trash_and_restore() {
        gst::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join(".sample.mkv");
        let lib = dir.path().join("lib");
        let pipeline = gst::parse::launch(
            "videotestsrc num-buffers=30 ! video/x-raw,width=320,height=240,framerate=30/1 ! \
             vp8enc ! matroskamux ! filesink name=out",
        )
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        pipeline
            .by_name("out")
            .unwrap()
            .set_property("location", &src);
        pipeline.set_state(gst::State::Playing).unwrap();
        let _ = pipeline.bus().unwrap().timed_pop_filtered(
            gst::ClockTime::from_seconds(15),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let _ = pipeline.set_state(gst::State::Null);
        let before = std::fs::read(&src).unwrap();
        let mtime = std::fs::metadata(&src).unwrap().modified().unwrap();

        let folder = import_video(&src, &lib).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(folder.file_name().unwrap(), "sample.studio");
        assert_eq!(
            folder.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        let legacy = lib.join(".old.studio");
        std::fs::rename(folder, &legacy).unwrap();
        assert_eq!(projects(&lib).len(), 1);
        let aside = put_aside(&legacy).unwrap();
        assert!(aside.starts_with(lib.join(TRASH)));
        assert!(projects(&lib).is_empty());
        let folder = put_back(&aside).unwrap();
        let project = Project::open(&folder).unwrap();
        assert_eq!(project.recording.source, SourceKind::Video);
        assert_eq!(project.recording.width, 320);
        assert_eq!(project.recording.height, 240);
        assert!(project.recording.duration >= 0.9);
        assert!(!project.edit.style.cursor_visible);
        assert_eq!(std::fs::read(&src).unwrap(), before);
        assert_eq!(std::fs::metadata(&src).unwrap().modified().unwrap(), mtime);
    }
}
