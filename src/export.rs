//! Turns an edited recording into a video file.

use crate::app::Export;
use crate::captions;
use crate::gif::Gif;
use crate::media::{Footage, Picture, Writer};
use crate::project::{SourceKind, free_name};
use crate::render::Offscreen;
use crate::scene::{Plan, Scene};
use crate::sound::{self, Mix};
use dma_texture::Use;
use iced::Task;
use iced::futures::channel::mpsc;
use serde::Deserialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, Deserialize)]
pub struct Settings {
    /// Pixels of the shorter side.
    pub short: u32,
    pub original: bool,
    /// Frames per second.
    pub rate: u32,
    pub format: Format,
    /// Writes the captions into a file of their own too.
    pub captions: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Mp4,
    WebM,
    ProRes,
    Gif,
}

pub const PENDING: &str = ".studio-export.json";

pub type Retry = (
    PathBuf,
    Settings,
    crate::project::Recording,
    crate::project::Edit,
);

pub fn retry(folder: &Path) -> Option<Retry> {
    let (name, settings, recording, edit): Retry =
        serde_json::from_slice(&crate::project::read_index(&folder.join(PENDING)).ok()?).ok()?;
    let path = folder.join(&name);
    (path.parent() == Some(folder)
        && name.extension().is_some_and(|ext| ext == "studio")
        && path.is_dir()
        && (1..=120).contains(&settings.rate)
        && (1..=4320).contains(&settings.short))
    .then_some((path, settings, recording, edit))
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::WebM => "webm",
            Self::ProRes => "mov",
            Self::Gif => "gif",
        }
    }

    /// The size and rate that suit it, for a start.
    #[must_use]
    pub fn usual(self) -> [u32; 2] {
        match self {
            Self::Mp4 => [1080, 60],
            // Websites rarely need more, and it takes twice as long.
            Self::WebM | Self::ProRes => [1080, 30],
            Self::Gif => [480, 15],
        }
    }
}

/// Exports into `folder` away from the interface and tells how it goes.
pub fn start(
    plan: impl FnOnce() -> Result<Arc<Plan>, String> + Send + 'static,
    settings: Settings,
    folder: PathBuf,
    cancel: Arc<AtomicBool>,
) -> Task<Export> {
    let (send, receive) = mpsc::unbounded();
    std::thread::spawn(move || {
        let mut shown = 0;
        let made = plan().map_err(Into::into).and_then(|plan| {
            let project = plan.project();
            let still = project.recording.source == SourceKind::Picture;
            let source = project.screen();
            let extension = if settings.original && project.unchanged_video() {
                source
                    .extension()
                    .and_then(|e| e.to_str())
                    .ok_or("missing video extension")?
            } else if still {
                "png"
            } else {
                settings.format.extension()
            };
            let with_captions = settings.captions && !project.edit.captions.is_empty();
            let (to, _reservation) =
                reserve(&folder, &project.edit.name, extension, with_captions)?;
            let make = if still { picture } else { run };
            let report = make(&plan, settings, &to, &cancel, &mut |part| {
                let now = (part * 200.) as u32;
                if now != shown {
                    shown = now;
                    let _ = send.unbounded_send(Export::Running(part));
                }
            })?;
            let Some(_) = report else {
                return Ok(Export::Failed("export-failed"));
            };
            if let Err(error) = Made::of(&to)
                .and_then(|made| crate::project::write(&project.folder.join(Made::NAME), &made))
            {
                eprintln!("could not note where the video is: {error}");
                // An older video must not pass for this one.
                let _ = std::fs::remove_file(project.folder.join(Made::NAME));
            }
            if with_captions
                && let Err(error) =
                    publish_captions(&to.with_extension("srt"), &captions::file(&project.edit))
            {
                return Ok(Export::Partial(
                    to,
                    if disk_full(&error) {
                        "export-subtitles-space"
                    } else {
                        "export-subtitles-failed"
                    },
                ));
            }
            let bytes = std::fs::metadata(&to).ok().map(|file| file.len());
            Ok::<_, Problem>(Export::Done(to, bytes))
        });
        let state = match made {
            Ok(state) => state,
            Err(error) => {
                eprintln!("export failed: {error}");
                Export::Failed(
                    if let Some(failure) = error.downcast_ref::<MediaFailure>() {
                        failure.0
                    } else if disk_full(error.as_ref()) {
                        "export-disk-full"
                    } else {
                        "export-failed"
                    },
                )
            }
        };
        let _ = send.unbounded_send(state);
    });
    Task::stream(receive)
}

/// The file that was made from a recording last, kept beside it.
#[derive(serde::Serialize, serde::Deserialize)]
struct Made {
    file: PathBuf,
    bytes: u64,
    changed: std::time::Duration,
}

impl Made {
    const NAME: &str = "exported.json";

    fn of(file: &Path) -> std::io::Result<Self> {
        let there = file.metadata()?;
        let changed = there.modified()?.duration_since(std::time::UNIX_EPOCH);
        Ok(Self {
            file: file.to_owned(),
            bytes: there.len(),
            changed: changed.unwrap_or_default(),
        })
    }
}

/// The last file made from the recording in `folder`, if it is still there as
/// it was written.
#[must_use]
pub fn made(folder: &Path) -> Option<PathBuf> {
    let bytes = crate::project::read_index(&folder.join(Made::NAME)).ok()?;
    let made: Made = serde_json::from_slice(&bytes).ok()?;
    let now = Made::of(&made.file).ok()?;
    (now.bytes == made.bytes && now.changed == made.changed).then_some(made.file)
}

fn reserve(
    folder: &Path,
    title: &str,
    extension: &str,
    captions: bool,
) -> std::io::Result<(PathBuf, tempfile::TempPath)> {
    let title = title
        .rsplit_once('.')
        .filter(|(name, typed)| !name.is_empty() && typed.eq_ignore_ascii_case(extension))
        .map_or(title, |(name, _)| name);
    for number in 1.. {
        let title = if number == 1 {
            title.to_owned()
        } else {
            format!("{title} {number}")
        };
        let video = free_name(folder, &title, extension);
        let caption = video.with_extension("srt");
        let marker = caption.with_extension("studio-reserved");
        if captions && caption.symlink_metadata().is_ok() {
            continue;
        }
        let lock = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
        {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let lock =
            tempfile::NamedTempFile::from_parts(lock, tempfile::TempPath::try_from_path(marker)?);
        if video.symlink_metadata().is_ok() || (captions && caption.symlink_metadata().is_ok()) {
            continue;
        }
        return Ok((video, lock.into_temp_path()));
    }
    unreachable!()
}

fn publish_captions(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut temporary = partial(path)?;
    temporary.write_all(contents.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

fn disk_full(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(io) = error.downcast_ref::<std::io::Error>()
        && io.kind() == std::io::ErrorKind::StorageFull
    {
        return true;
    }
    if let Some(persist) = error.downcast_ref::<tempfile::PersistError>() {
        return disk_full(&persist.error);
    }
    error.source().is_some_and(disk_full)
}

enum Output {
    Video(Writer),
    Gif(Gif),
}

/// What an export did.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub size: [u32; 2],
    pub frames: u64,
    pub encoder: &'static str,
}

/// Writes the video next to its final place and moves it there once complete.
///
/// `progress` receives the finished share. Setting `cancel` stops the export
/// and removes what was written; the result is then `None`.
///
/// # Errors
///
/// Fails when the recording cannot be read, drawn or encoded.
pub fn run(
    plan: &Plan,
    settings: Settings,
    to: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Option<Report>, Problem> {
    if to.symlink_metadata().is_ok() {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
    }
    let project = plan.project();
    if settings.original
        && project.unchanged_video()
        && to.extension() == project.screen().extension()
    {
        let mut part = partial(to)?;
        let mut input = std::fs::File::open(project.screen())?;
        std::io::copy(&mut input, &mut part)?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        part.as_file().sync_all()?;
        part.persist_noclobber(to)?;
        progress(1.);
        return Ok(Some(Report {
            size: [project.recording.width, project.recording.height],
            frames: 0,
            encoder: "original",
        }));
    }
    let mut shared = false;
    let made = attempt(plan, settings, to, cancel, progress, &mut shared, true);
    match made {
        Err(error) if shared => {
            eprintln!("video memory is not shared: {error}");
            attempt(plan, settings, to, cancel, progress, &mut shared, false)
        }
        made => made,
    }
}

type Problem = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug)]
struct MediaFailure(&'static str);

impl std::fmt::Display for MediaFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::i18n::tr(self.0))
    }
}
impl std::error::Error for MediaFailure {}

// `shared` tells whether frames stayed in memory of the video hardware, which
// `wanted` allows.
fn attempt(
    plan: &Plan,
    settings: Settings,
    to: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
    shared: &mut bool,
    wanted: bool,
) -> Result<Option<Report>, Problem> {
    if !(2..=8192).contains(&settings.short) || !(1..=240).contains(&settings.rate) {
        return Err("unsupported export resolution or frame rate".into());
    }
    let size = plan.size(settings.short);
    crate::project::check_size(size[0], size[1])?;
    let temporary = partial(to)?;
    let part = temporary.path().to_owned();
    let mut screen = iced::futures::executor::block_on(Offscreen::new(size))?;
    let edit = &plan.project().edit;
    let mut mix = match settings.format {
        Format::Gif => None,
        _ => Mix::for_export(&plan.project().folder, edit, plan.clicks())
            .map_err(|()| MediaFailure("export-sound-lost"))?,
    };
    let layouts = |usage| {
        if wanted {
            screen.layouts(usage)
        } else {
            Vec::new()
        }
    };
    let (read, fill) = (layouts(Use::Read), layouts(Use::Fill));
    *shared = !(read.is_empty() && fill.is_empty());
    let mut writer = if settings.format == Format::Gif {
        Output::Gif(Gif::create(&part, size, settings.rate)?)
    } else {
        let sound = mix.is_some();
        let mut writer = Writer::create(&part, size, settings.rate, settings.format, sound, &fill)?;
        screen.for_video(writer.pool.take());
        Output::Video(writer)
    };
    let step = 1. / f64::from(settings.rate);
    let frames = (edit.length() / step).ceil().max(1.) as u64;
    let done = std::thread::scope(|scope| {
        // Reading goes on while frames are drawn, drawing while they are encoded.
        let (send, ready) = std::sync::mpsc::sync_channel(4);
        scope.spawn(move || {
            let mut reader = Footage::shared(plan.project(), &read);
            for n in 0..frames {
                let t = n as f64 * step;
                let read = match &mut reader {
                    Ok(reader) => {
                        let times = plan.picture_times(t);
                        let picture = reader.at_times(times);
                        let screen = matches!(
                            plan.project().recording.source,
                            SourceKind::Screen | SourceKind::Window
                        );
                        if reader.broken().is_some() || (screen && reader.missing_screen(times[0]))
                        {
                            Err(MediaFailure("export-picture-lost"))
                        } else {
                            picture.ok_or(MediaFailure("export-picture-lost"))
                        }
                    }
                    Err(_) => Err(MediaFailure("export-picture-lost")),
                };
                let failed = read.is_err();
                let read = read.map(|picture| {
                    let scene = plan.frame(t, step, size.map(|v| v as f32));
                    (scene, picture)
                });
                if send.send(read).is_err() || failed {
                    return;
                }
            }
        });
        let whole = [0, 0, size[0], size[1]];
        let mut last: Option<(Scene, Picture)> = None;
        // Frames on their way: new ones, and those that repeat the one before.
        let mut waiting = VecDeque::new();
        let mut shown = 0;
        for n in 0..frames {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let (scene, picture) = ready.recv()??;
            let area = last.as_ref().map_or(Some(whole), |(old, seen)| {
                let size = [picture.width, picture.height];
                scene.changed(old, picture.changed(seen), size)
            });
            let new = area.is_some();
            if let Some(area) = area {
                screen.begin(&scene, &picture, area)?;
                last = Some((scene, picture));
            }
            waiting.push_back(new);
            if let (Some(mix), Output::Video(writer)) = (&mut mix, &mut writer) {
                let samples = |n: u64| n * u64::from(sound::RATE) / u64::from(settings.rate);
                let (from, to) = (samples(n), samples(n + 1));
                let audio = mix.next((to - from) as usize);
                if mix.failed() {
                    return Err(Problem::from(MediaFailure("export-sound-lost")));
                }
                writer.push_sound(sound::buffer(&audio, from))?;
            }
            while waiting.iter().filter(|new| **new).count() >= Offscreen::AHEAD
                || (n + 1 == frames && !waiting.is_empty())
            {
                let new = waiting.pop_front().unwrap_or(false);
                match &mut writer {
                    Output::Video(writer) => {
                        writer.push(new.then(|| screen.finish()).transpose()?)?;
                    }
                    Output::Gif(gif) => {
                        gif.push(new.then(|| screen.pixels()).transpose()?.as_deref())?;
                    }
                }
                shown += 1;
                progress(shown as f32 / frames as f32);
            }
        }
        Ok::<_, Problem>(true)
    })?;
    if !done {
        return Ok(None);
    }
    let encoder = match writer {
        Output::Video(writer) => {
            let encoder = writer.encoder;
            writer.finish()?;
            encoder
        }
        Output::Gif(gif) => {
            gif.finish()?;
            "gif"
        }
    };
    std::fs::File::open(&part)?.sync_all()?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    temporary.persist_noclobber(to)?;
    Ok(Some(Report {
        size,
        frames,
        encoder,
    }))
}

/// Writes a still picture, at the size of the screenshot in it.
///
/// # Errors
///
/// Fails when the screenshot cannot be read or drawn.
pub fn picture(
    plan: &Plan,
    _: Settings,
    to: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Option<Report>, Problem> {
    let width = f64::from(plan.project().recording.width);
    let short = (width / plan.stage().frame[2]).round().clamp(64., 4320.);
    let size = plan.size(short as u32);
    let picture = Footage::open(plan.project())?
        .at(0.)
        .ok_or("the screenshot has no picture")?;
    let mut screen = iced::futures::executor::block_on(Offscreen::new(size))?;
    let pixels = screen.frame(&plan.frame(0., 0., size.map(|v| v as f32)), &picture)?;
    let image = straight(size, pixels).ok_or("wrong size")?;
    let temporary = partial(to)?;
    let part = temporary.path().to_owned();
    image.save_with_format(&part, image::ImageFormat::Png)?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    progress(1.);
    temporary.persist_noclobber(to)?;
    Ok(Some(Report {
        size,
        frames: 1,
        encoder: "png",
    }))
}

/// A picture of drawn pixels, whose colours no longer fade with their cover.
#[must_use]
pub fn straight(size: [u32; 2], pixels: Vec<u8>) -> Option<image::RgbaImage> {
    let mut image = image::RgbaImage::from_raw(size[0], size[1], pixels)?;
    for image::Rgba([r, g, b, a]) in image.pixels_mut() {
        for part in [r, g, b] {
            *part = (u32::from(*part) * 255 / u32::from(*a).max(1)).min(255) as u8;
        }
    }
    Some(image)
}

// A process lock survives normal library rescans and disappears on a crash.
// Never unlink a user's unrelated .part file.
fn partial(to: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let file = tempfile::Builder::new()
        .prefix(".studio-export-")
        .suffix(".part")
        .tempfile_in(to.parent().unwrap_or(Path::new(".")))?;
    file.as_file().try_lock()?;
    Ok(file)
}

pub fn clean_parts(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".studio-export-")
            && name.ends_with(".part")
            && entry.file_type().is_ok_and(|t| t.is_file())
            && let Ok(file) = std::fs::File::open(entry.path())
            && file.try_lock().is_ok()
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_file_that_was_written_counts_as_exported() -> Result<(), Problem> {
        let folder = tempfile::tempdir()?;
        let video = folder.path().join("Demo.mp4");
        std::fs::write(&video, "ours")?;
        assert_eq!(made(folder.path()), None);
        crate::project::write(&folder.path().join(Made::NAME), &Made::of(&video)?)?;
        assert_eq!(made(folder.path()), Some(video.clone()));
        std::fs::write(&video, "of somebody else")?;
        assert_eq!(made(folder.path()), None);
        Ok(())
    }

    #[test]
    fn export_pair_does_not_replace_existing_files() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let from = dir.path();
        std::fs::write(from.join("Demo.srt"), b"older captions")?;
        let (video, _reservation) = reserve(from, "Demo", "mp4", true)?;
        assert_eq!(video.file_name().unwrap(), "Demo 2.mp4");
        let (other, _other_reservation) = reserve(from, "Demo", "webm", true)?;
        assert_ne!(other.with_extension("srt"), video.with_extension("srt"));
        let (typed, _typed_reservation) = reserve(from, "Trip.MP4", "mp4", false)?;
        assert_eq!(typed.file_name().unwrap(), "Trip.mp4");

        let staged = partial(&video)?;
        std::fs::write(staged.path(), b"new video")?;
        std::fs::write(&video, b"concurrent video")?;
        assert!(staged.persist_noclobber(&video).is_err());
        let subtitles = video.with_extension("srt");
        std::fs::write(&subtitles, b"concurrent captions")?;
        assert!(publish_captions(&subtitles, "new captions").is_err());
        assert_eq!(std::fs::read(&video)?, b"concurrent video");
        assert_eq!(std::fs::read(&subtitles)?, b"concurrent captions");
        assert_eq!(std::fs::read(from.join("Demo.srt"))?, b"older captions");
        Ok(())
    }
}
