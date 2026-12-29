//! Looks that are kept for other recordings, and pictures of one's own.

use crate::project::{self, Background, Project, Style};
use crate::sound;
use ashpd::desktop::ResponseError;
use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

type Problem = Box<dyn std::error::Error + Send + Sync>;

/// A small picture of layers with curved edges; `scene.wgsl` draws the same.
#[must_use]
pub fn waves(colors: &[[u8; 3]; 3], angle: f32, size: [u32; 2]) -> Vec<u8> {
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let (sine, cosine) = angle.to_radians().sin_cos();
    let [wide, high] = size.map(|side| side as f32);
    let reach = cosine.abs() * wide + sine.abs() * high;
    let mut pixels = Vec::with_capacity((size[0] * size[1] * 4) as usize);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let from = [x as f32 + 0.5 - wide / 2., y as f32 + 0.5 - high / 2.];
            let t = ((from[0] * cosine + from[1] * sine) / reach + 0.5).clamp(0., 1.);
            let across = (from[1] * cosine - from[0] * sine) / reach;
            let color = [0, 1, 2].map(|part| {
                let [a, b, c] = colors.map(|color| f32::from(color[part]));
                let mut value = a * (1. - 0.12 * t);
                for n in 1..6 {
                    let n = n as f32;
                    let edge = 0.17 * n - 0.03
                        + 0.07 * (across * 4.2 + n * 1.9).sin()
                        + 0.025 * (across * 9. - n * 2.6).sin();
                    let past = t - edge;
                    let level = n / 5. * 2.;
                    let layer = mix(mix(a, b, level.min(1.)), c, (level - 1.).max(0.))
                        * (1.06 - 0.35 * past.max(0.));
                    value *= 1. - 0.22 * (past.min(0.) * 22.).exp();
                    value = mix(value, layer, (past * reach * 0.8 + 0.5).clamp(0., 1.));
                }
                value.min(255.) as u8
            });
            pixels.extend([color[0], color[1], color[2], 255]);
        }
    }
    pixels
}

/// A kept look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub name: String,
    pub style: Style,
}

/// Where looks are kept, with the pictures they use.
#[must_use]
pub fn folder() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_default()
        .join("enzim-studio/looks")
}

/// Every kept look with its file, oldest first.
#[must_use]
pub fn list(folder: &Path) -> Vec<(PathBuf, Kept)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|end| end == "json"))
        .filter_map(|path| {
            let made = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
            let kept = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            Some((made, path, kept))
        })
        .collect();
    found.sort_by_key(|(made, ..)| *made);
    found
        .into_iter()
        .map(|(_, path, kept)| (path, kept))
        .collect()
}

/// Keeps the look of a recording.
///
/// # Errors
///
/// Fails when the look or its picture cannot be written.
pub fn keep(folder: &Path, name: &str, project: &Project) -> Result<(), Problem> {
    std::fs::create_dir_all(folder)?;
    let path = project::free_name(folder, name, "json");
    let mut style = project.edit.style.clone();
    if let Background::Picture { file, .. } = &mut style.background {
        let picture = path.with_extension("jpg");
        std::fs::copy(project.folder.join(&*file), &picture)?;
        *file = name_of(&picture);
    }
    let kept = Kept {
        name: project::name_of(&path),
        style,
    };
    Ok(project::write(&path, &kept)?)
}

/// The kept look, ready to be used in a recording's folder.
///
/// # Errors
///
/// Fails when the look's picture cannot be copied.
pub fn fetch(looks: &Path, kept: &Kept, into: &Path) -> Result<Style, Problem> {
    let mut style = kept.style.clone();
    if let Background::Picture { file, .. } = &mut style.background {
        *file = name_of(&copy(&looks.join(&*file), into)?);
    }
    Ok(style)
}

/// Forgets a look.
pub fn remove(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("jpg"));
}

/// Copies a picture into a recording's folder, no larger than a video shows.
///
/// # Errors
///
/// Fails when the file is no picture or cannot be written.
pub fn copy(from: &Path, into: &Path) -> Result<PathBuf, Problem> {
    const MOST: u32 = 3840;
    let mut picture = image::ImageReader::open(from)?
        .with_guessed_format()?
        .decode()?;
    if picture.width().max(picture.height()) > MOST {
        picture = picture.resize(MOST, MOST, image::imageops::FilterType::Triangle);
    }
    // Earlier pictures stay for the way back.
    let path = project::free_name(into, "background", "jpg");
    let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
    let writer = image::codecs::jpeg::JpegEncoder::new_with_quality(file, 92);
    picture.to_rgb8().write_with_encoder(writer)?;
    Ok(path)
}

/// Asks for a picture and copies it into `into`; `None` when the person
/// declines.
///
/// # Errors
///
/// Fails when no picture can be chosen or read.
pub async fn choose(title: String, into: PathBuf) -> Result<Option<PathBuf>, Problem> {
    let filter = FileFilter::new("PNG, JPEG")
        .mimetype("image/png")
        .mimetype("image/jpeg");
    let Some(from) = ask(title, filter).await? else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || copy(&from, &into).map(Some)).await?
}

/// Like [`choose`], for music.
///
/// # Errors
///
/// Fails when no file can be chosen or copied, or when it holds no sound.
pub async fn choose_music(title: String, into: PathBuf) -> Result<Option<PathBuf>, Problem> {
    let filter = FileFilter::new("MP3, Ogg, FLAC, WAV").mimetype("audio/*");
    let Some(from) = ask(title, filter).await? else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || copy_music(&from, &into).map(Some)).await?
}

/// Copies music into a recording's folder.
///
/// # Errors
///
/// Fails when the file cannot be copied or holds no sound.
pub fn copy_music(from: &Path, into: &Path) -> Result<PathBuf, Problem> {
    let end = from.extension().unwrap_or_default().to_string_lossy();
    let path = project::free_name(into, "music", &end);
    crate::library::copy_file(from, &path)?;
    if !sound::plays(&path) {
        std::fs::remove_file(&path)?;
        return Err("no sound in the file".into());
    }
    Ok(path)
}

/// Copies a picture that lies over the video, with what is see-through in it.
///
/// # Errors
///
/// Fails when the file is no picture or cannot be written.
pub fn copy_picture(from: &Path, into: &Path) -> Result<PathBuf, Problem> {
    const MOST: u32 = 2160;
    let mut picture = image::ImageReader::open(from)?
        .with_guessed_format()?
        .decode()?;
    if picture.width().max(picture.height()) > MOST {
        picture = picture.resize(MOST, MOST, image::imageops::FilterType::Lanczos3);
    }
    let path = project::free_name(into, "picture", "png");
    picture.save(&path)?;
    Ok(path)
}

pub(crate) async fn ask(title: String, filter: FileFilter) -> Result<Option<PathBuf>, Problem> {
    let answer = SelectedFiles::open_file()
        .title(title.as_str())
        .modal(true)
        .filter(filter)
        .send()
        .await?
        .response();
    let files = match answer {
        Ok(files) => files,
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let chosen = files.uris().first().ok_or("nothing was chosen")?;
    Ok(Some(gstreamer::glib::filename_from_uri(chosen.as_str())?.0))
}

pub(crate) fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
