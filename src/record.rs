//! Records the screen, the pointer and sound into a recording's folder.
//!
//! Every file is readable up to the last moment written, so a recording that
//! is cut short by a crash or a full disk is completed by [`complete`].

use crate::activity::Activity;
use crate::clicks::{Action, Clicks};
use crate::pointer::{Event, Look};
use crate::project::{self, Edit, POINTER, Project, RECORDING, Recording, SCREEN, SourceKind};
use crate::{pointer, still, witness, zoom};
use ashpd::desktop::camera::Camera;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::VideoFrameExt as _;
use std::io::Write as _;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::Duration;

pub type Problem = Box<dyn std::error::Error + Send + Sync>;

/// What is recorded besides the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Choice {
    #[serde(skip)]
    pub microphone: bool,
    pub sound: bool,
    pub camera: bool,
    /// The camera's node; otherwise the desktop picks one.
    pub lens: Option<String>,
    /// Counts down before the recording begins.
    pub countdown: bool,
}

impl Choice {
    fn path() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("enzim-studio/recording.json"))
    }

    /// What was chosen last time.
    #[must_use]
    pub fn read() -> Self {
        Self::path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::path() {
            let folder = path.parent().unwrap_or(Path::new("."));
            let written =
                std::fs::create_dir_all(folder).and_then(|()| project::write(&path, self));
            if let Err(error) = written {
                eprintln!("the choice was not saved: {error}");
            }
        }
    }
}

/// A source the person agreed to share.
pub struct Source {
    pub(crate) restore: Option<String>,
    portal: Screencast,
    screen: Share,
    // The same source with the pointer drawn in, on desktops whose portal
    // cannot report the pointer separately.
    drawn: Option<Share>,
    clicks: Option<Clicks>,
    camera: Option<OwnedFd>,
}

struct Share {
    focused: bool,
    session: Session<Screencast>,
    node: u32,
    kind: SourceKind,
    logical: Option<(i32, i32)>,
}

// Pixels per unit on the desktop, where windows have the size `usual`.
fn picture_scale(kind: SourceKind, logical: Option<(i32, i32)>, width: u32, usual: f64) -> f64 {
    // A window's size is given in pixels, a screen's as it is on the desktop.
    match logical {
        Some((wide, _)) if wide > 0 && kind == SourceKind::Screen => {
            f64::from(width) / f64::from(wide)
        }
        _ => usual,
    }
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Source({:?})", self.screen.kind)
    }
}

/// Asks for the camera, if it is wanted, and then what to record; `None` when
/// the person declines the latter.
///
/// # Errors
///
/// Fails when the desktop offers no screen sharing.
pub async fn ask(choice: &Choice) -> Result<Option<Source>, Problem> {
    ask_again(choice, None).await
}
pub(crate) async fn ask_again(
    choice: &Choice,
    token: Option<&str>,
) -> Result<Option<Source>, Problem> {
    let camera = if choice.camera {
        // The screen is worth recording without the person.
        camera().await.unwrap_or_else(|error| {
            eprintln!("no camera: {error}");
            None
        })
    } else {
        None
    };
    Ok(match ask_screen(token).await {
        Err(_) if token.is_some() => ask_screen(None).await?,
        v => v?,
    }
    .map(|source| Source { camera, ..source }))
}

// Tells closing the question from a desktop that cannot answer it.
fn chosen<T>(answer: Result<T, ashpd::Error>) -> Result<Option<T>, ashpd::Error> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn camera() -> Result<Option<OwnedFd>, Problem> {
    let portal = Camera::new().await?;
    let asked = portal.request_access(Default::default()).await?;
    if chosen(asked.response())?.is_none() {
        return Ok(None);
    }
    Ok(Some(
        portal.open_pipe_wire_remote(Default::default()).await?,
    ))
}

/// A camera that can be chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lens {
    pub node: String,
    pub label: String,
}

/// The cameras there are, once the person allows using them.
///
/// # Errors
///
/// Fails when the desktop offers no cameras.
pub async fn lenses() -> Result<Vec<Lens>, Problem> {
    let Some(remote) = camera().await? else {
        return Ok(Vec::new());
    };
    tokio::task::spawn_blocking(move || {
        gst::init()?;
        let provider = gst::DeviceProviderFactory::by_name("pipewiredeviceprovider")
            .ok_or("no list of cameras")?;
        provider.set_property("fd", remote.as_raw_fd());
        let mut lenses: Vec<Lens> = Vec::new();
        for camera in provider.devices() {
            let node = camera
                .properties()
                .and_then(|all| all.get("node.name").ok());
            let Some(node) = node.filter(|_| camera.has_classes("Video/Source")) else {
                continue;
            };
            // Each one is reported twice.
            if lenses.iter().all(|lens| lens.node != node) {
                let label = camera.display_name().into();
                lenses.push(Lens { node, label });
            }
        }
        Ok(lenses)
    })
    .await?
}

async fn ask_screen(token: Option<&str>) -> Result<Option<Source>, Problem> {
    // A session restore grant belongs to the original portal client.
    static BUS: tokio::sync::OnceCell<ashpd::zbus::Connection> = tokio::sync::OnceCell::const_new();
    let bus = BUS
        .get_or_try_init(|| async {
            let bus = ashpd::zbus::Connection::session().await?;
            if !Path::new("/.flatpak-info").exists() {
                let options = std::collections::HashMap::<&str, ashpd::zvariant::Value<'_>>::new();
                let _ = bus
                    .call_method(
                        Some("org.freedesktop.portal.Desktop"),
                        "/org/freedesktop/portal/desktop",
                        Some("org.freedesktop.host.portal.Registry"),
                        "Register",
                        &(crate::app::APP_ID, options),
                    )
                    .await;
            }
            Ok::<_, ashpd::zbus::Error>(bus)
        })
        .await?
        .clone();
    let portal = Screencast::with_connection(bus.clone()).await?;
    let modes = portal.available_cursor_modes().await.unwrap_or_default();
    if modes.contains(CursorMode::Metadata) {
        let cast = cast(&portal, CursorMode::Metadata, token, Some(&bus)).await?;
        return Ok(cast.map(|(screen, restore, clicks)| Source {
            restore,
            portal,
            screen,
            drawn: None,
            clicks,
            camera: None,
        }));
    }
    let Some((drawn, token, _)) = cast(&portal, CursorMode::Embedded, token, Some(&bus)).await?
    else {
        return Ok(None);
    };
    // The answer to the question covers the same source again without asking.
    let plain = match token.clone() {
        Some(token) if modes.contains(CursorMode::Hidden) => {
            cast(&portal, CursorMode::Hidden, Some(&token), None).await?
        }
        _ => None,
    };
    Ok(Some(match plain {
        Some((screen, restore, ..)) => Source {
            restore,
            portal,
            screen,
            drawn: Some(drawn),
            clicks: None,
            camera: None,
        },
        None => Source {
            restore: token,
            portal,
            screen: drawn,
            drawn: None,
            clicks: None,
            camera: None,
        },
    }))
}

/// Asks what to take a picture of; `None` when the person declines.
///
/// # Errors
///
/// Fails when the desktop offers no screen sharing.
pub async fn ask_picture() -> Result<Option<Source>, Problem> {
    let portal = Screencast::new().await?;
    let cast = cast(&portal, CursorMode::Hidden, None, None).await?;
    Ok(cast.map(|(screen, ..)| Source {
        restore: None,
        portal,
        screen,
        drawn: None,
        clicks: None,
        camera: None,
    }))
}

impl Source {
    #[must_use]
    pub fn is_window(&self) -> bool {
        self.screen.kind == SourceKind::Window
    }

    pub(crate) fn warn_about_focus(&self) -> bool {
        self.screen.kind == SourceKind::Window
            && !self.drawn.as_ref().unwrap_or(&self.screen).focused
    }
    /// Gives back what was shared, so that the desktop no longer shows it.
    pub async fn close(self) {
        let _ = self.screen.session.close().await;
        if let Some(drawn) = self.drawn {
            let _ = drawn.session.close().await;
        }
    }

    /// Whether this is the window with these contents.
    pub async fn shows(&self, size: [u32; 2], pixels: Vec<u8>) -> bool {
        if self.screen.kind != SourceKind::Window {
            return false;
        }
        let options = Default::default();
        let remote = self
            .portal
            .open_pipe_wire_remote(&self.screen.session, options);
        let (Ok(remote), node) = (remote.await, self.screen.node) else {
            return false;
        };
        let compared = tokio::task::spawn_blocking(move || {
            let shown = one_picture(&remote, node).ok()?;
            let own = image::RgbaImage::from_raw(size[0], size[1], pixels)?;
            Some(alike(&shown, &own))
        });
        compared.await.ok().flatten().unwrap_or(false)
    }
}

// Whether two pictures show the same thing at sizes that may differ.
fn alike(a: &image::RgbaImage, b: &image::RgbaImage) -> bool {
    const NEAR: f64 = 5.;
    let ratio = |picture: &image::RgbaImage| {
        f64::from(picture.width()) / f64::from(picture.height().max(1))
    };
    if (ratio(a) / ratio(b) - 1.).abs() > 0.03 {
        return false;
    }
    let small = |picture: &image::RgbaImage| {
        let filter = image::imageops::FilterType::Triangle;
        image::imageops::resize(picture, 72, 45, filter)
    };
    let (a, b) = (small(a), small(b));
    let off = |(a, b): (&u8, &u8)| f64::from(a.abs_diff(*b));
    a.iter().zip(b.iter()).map(off).sum::<f64>() / (a.len() as f64) < NEAR
}

/// Takes one picture of `source` as a new recording.
///
/// # Errors
///
/// Fails when no picture arrives or it cannot be kept.
pub async fn screenshot(
    source: Source,
    library: PathBuf,
    name: String,
    scale: f64,
) -> Result<PathBuf, Problem> {
    let share = &source.screen;
    let options = Default::default();
    let remote = source
        .portal
        .open_pipe_wire_remote(&share.session, options)
        .await?;
    let node = share.node;
    let taken = tokio::task::spawn_blocking(move || one_picture(&remote, node)).await?;
    let _ = share.session.close().await;
    let taken = taken?;
    let (width, height) = taken.dimensions();
    let recording = Recording {
        version: project::VERSION,
        created: jiff::Timestamp::now().as_second(),
        source: SourceKind::Picture,
        width,
        height,
        scale: picture_scale(share.kind, share.logical, width, scale),
        duration: 1.,
        media: None,
    };
    recording.check()?;
    tokio::task::spawn_blocking(move || {
        let folder = project::create(&library, &name)?;
        taken.save(folder.join(project::SCREENSHOT))?;
        project::write(&folder.join(RECORDING), &recording)?;
        Ok(folder)
    })
    .await?
}

fn one_picture(remote: &OwnedFd, node: u32) -> Result<image::RgbaImage, Problem> {
    gst::init()?;
    let pipeline = gst::parse::launch(&format!(
        "pipewiresrc name=screen fd={} path={node} keepalive-time=500 ! \
         videoconvert ! video/x-raw,format=RGBA ! \
         appsink name=out sync=false max-buffers=1",
        remote.as_raw_fd()
    ))?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "not a pipeline")?;
    source_pad(&pipeline, "screen")?.add_probe(gst::PadProbeType::BUFFER, |_, info| {
        let whole = info.buffer().is_some_and(|buffer| {
            buffer.size() > 0 && !buffer.flags().contains(gst::BufferFlags::CORRUPTED)
        });
        if whole {
            gst::PadProbeReturn::Ok
        } else {
            gst::PadProbeReturn::Drop
        }
    });
    let sink = pipeline
        .by_name("out")
        .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok())
        .ok_or("no output element")?;
    let sample = pipeline
        .set_state(gst::State::Playing)
        .map(|_| sink.try_pull_sample(gst::ClockTime::from_seconds(5)));
    let _ = pipeline.set_state(gst::State::Null);
    let sample = sample?.ok_or("no picture")?;
    let info = gst_video::VideoInfo::from_caps(sample.caps().ok_or("no picture")?)?;
    let buffer = sample.buffer().ok_or("no picture")?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)?;
    let row = info.width() as usize * 4;
    let pixels = frame
        .plane_data(0)?
        .chunks(frame.plane_stride()[0].unsigned_abs() as usize)
        .take(info.height() as usize)
        .flat_map(|line| line[..row].iter().copied())
        .collect();
    Ok(image::RgbaImage::from_raw(info.width(), info.height(), pixels).ok_or("wrong size")?)
}

// ScreenCast filters unknown Start options. Use the existing request token
// to opt in on this call only. The session token is unique on our connection.
// Other backends ignore the prefix and leave the focus warning in place.
async fn start_recording_share(
    bus: &ashpd::zbus::Connection,
    session: &Session<Screencast>,
) -> Result<Option<(ashpd::desktop::screencast::Streams, bool)>, Problem> {
    use ashpd::zbus::Proxy;
    use ashpd::zvariant::{OwnedObjectPath, OwnedValue, Value};
    use iced::futures::StreamExt as _;
    use std::collections::HashMap;
    const DESKTOP: &str = "org.freedesktop.portal.Desktop";
    const ROOT: &str = "/org/freedesktop/portal/desktop";
    let name = serde_json::to_value(session)?;
    let (sender, id) = name
        .as_str()
        .and_then(|path| path.strip_prefix(&format!("{ROOT}/session/")))
        .and_then(|rest| rest.split_once('/'))
        .ok_or("invalid session path")?;
    let token = format!("enzim_focus_once_{id}");
    let path = format!("{ROOT}/request/{sender}/{token}");
    let request = Proxy::new(
        bus,
        DESKTOP,
        path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;
    let mut replies = request.receive_signal("Response").await?;
    let cast = Proxy::new(bus, DESKTOP, ROOT, "org.freedesktop.portal.ScreenCast").await?;
    let options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let returned: OwnedObjectPath = cast.call("Start", &(session, "", options)).await?;
    if returned.as_str() != path {
        return Err("unexpected share request path".into());
    }
    let reply = replies.next().await.ok_or("no share response")?;
    let body = reply.body();
    let (status, values): (u32, HashMap<String, OwnedValue>) = body.deserialize()?;
    match status {
        1 => Ok(None),
        0 => {
            let focused = values
                .get("enzim_focused")
                .and_then(|flag| bool::try_from(flag).ok())
                .unwrap_or_default();
            let (_, streams): (u32, ashpd::desktop::screencast::Streams) = body.deserialize()?;
            Ok(Some((streams, focused)))
        }
        _ => Err("could not start screen sharing".into()),
    }
}

async fn cast(
    portal: &Screencast,
    cursor: CursorMode,
    token: Option<&str>,
    focus: Option<&ashpd::zbus::Connection>,
) -> Result<Option<(Share, Option<String>, Option<Clicks>)>, Problem> {
    let session = portal.create_session(Default::default()).await?;
    let clicks = if cursor == CursorMode::Metadata {
        let name = serde_json::to_value(&session)?;
        let name = name.as_str().unwrap_or_default().to_owned();
        tokio::task::spawn_blocking(move || Clicks::announce(&name)).await?
    } else {
        None
    };
    // Request a session grant for retakes. The picker decides whether to issue one.
    let twice = cursor != CursorMode::Hidden || token.is_some();
    let keep = if twice {
        PersistMode::Application
    } else {
        PersistMode::DoNot
    };
    let options = SelectSourcesOptions::default()
        .set_cursor_mode(cursor)
        .set_sources(SourceType::Monitor | SourceType::Window)
        .set_persist_mode(keep)
        .set_restore_token(token);
    // Some desktops ask here already, others when it starts.
    let selected = portal.select_sources(&session, options).await?;
    if chosen(selected.response())?.is_none() {
        return Ok(None);
    }
    let (streams, focused) = if let Some(bus) = focus {
        let Some(answer) = start_recording_share(bus, &session).await? else {
            return Ok(None);
        };
        answer
    } else {
        let answer = portal.start(&session, None, Default::default()).await?;
        let Some(streams) = chosen(answer.response())? else {
            return Ok(None);
        };
        (streams, false)
    };
    let stream = streams.streams().first().ok_or("nothing was shared")?;
    let kind = match stream.source_type() {
        Some(SourceType::Window) => SourceKind::Window,
        _ => SourceKind::Screen,
    };
    let cast = Share {
        focused,
        node: stream.pipe_wire_node_id(),
        logical: stream.size(),
        kind,
        session,
    };
    let token = streams.restore_token().map(str::to_owned);
    Ok(Some((cast, token, clicks)))
}

#[derive(Debug, Default)]
struct Times {
    origin: Option<u64>,
    pauses: Vec<[u64; 2]>,
}

impl Times {
    // Nanoseconds into the recording, unless `at` was not recorded.
    fn place(&self, at: u64) -> Option<u64> {
        let mut into = at.checked_sub(self.origin?)?;
        for [from, to] in &self.pauses {
            if at >= *to {
                into -= to - from;
            } else if at >= *from {
                return None;
            }
        }
        Some(into)
    }

    fn paused(&self) -> bool {
        self.pauses.last().is_some_and(|[_, to]| *to == u64::MAX)
    }

    // Nanoseconds recorded so far.
    fn length(&self, now: u64) -> u64 {
        let now = match self.pauses.last() {
            Some([from, u64::MAX]) => *from,
            _ => now,
        };
        self.place(now).unwrap_or_else(|| {
            // A pause that starts now is not recorded itself.
            self.place(now.saturating_sub(1)).unwrap_or(0)
        })
    }
}

#[derive(Clone)]
struct Shared {
    picture: Arc<tokio::sync::Notify>,
    times: Arc<Mutex<Times>>,
    header: Arc<OnceLock<std::io::Result<Recording>>>,
    begin: Arc<dyn Fn([u32; 2]) -> std::io::Result<Recording> + Send + Sync>,
    pointer: Arc<OnceLock<mpsc::Sender<Event>>>,
}

impl Shared {
    fn times(&self) -> std::sync::MutexGuard<'_, Times> {
        self.times.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A recording being made.
pub struct Recorder {
    pub folder: PathBuf,
    // A library scan must never repair a recording in flight. The OS
    // releases this lock even when the recorder is killed.
    directory: std::fs::File,
    reserve: Mutex<Option<std::fs::File>>,
    failed: std::sync::atomic::AtomicBool,
    pipeline: gst::Pipeline,
    shared: Shared,
    sessions: Mutex<Vec<Session<Screencast>>>,
    clicks: Option<Clicks>,
    camera: Mutex<Option<Camcorder>>,
    _remotes: Vec<OwnedFd>,
    recording: Recording,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Recorder({})", self.folder.display())
    }
}

/// What the recording control shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    /// Seconds recorded.
    pub length: f64,
    pub paused: bool,
    /// Loudness of the microphone from 0 to 1.
    pub loudness: Option<f32>,
    pub system_level: Option<f32>,
    /// The source is gone or nothing more can be written.
    pub ended: bool,
    pub low_space: bool,
    pub graphics_lost: bool,
    pub camera_lost: bool,
}

/// Starts recording into a new folder in `library`.
///
/// # Errors
///
/// Fails when no picture arrives or it cannot be encoded.
pub async fn start(
    mut source: Source,
    choice: &Choice,
    library: PathBuf,
    name: String,
    scale: f64,
) -> Result<Recorder, Problem> {
    let folder = project::create(&library, &name)?;
    crate::recovery::recording(&folder);
    let encoders = tokio::task::spawn_blocking(encoders).await??;
    let directory = std::fs::File::open(&folder)?;
    directory.try_lock()?;
    // Reserve real blocks on the project volume. An unnamed file releases
    // them on startup failure and process death as well as normal stop.
    let mut reserve = tempfile::tempfile_in(&folder)?;
    const SPACE: usize = 2 * 1024 * 1024;
    if rustix::fs::fallocate(
        &reserve,
        rustix::fs::FallocateFlags::empty(),
        0,
        SPACE as u64,
    )
    .is_err()
    {
        reserve.write_all(&vec![0; SPACE])?;
    }
    reserve.sync_all()?;
    project::write(
        &folder.join("inputs.json"),
        &[choice.microphone, choice.sound],
    )?;
    let mut last: Problem = "no video encoder is installed".into();
    let mut casts = vec![(&source.screen, SCREEN)];
    casts.extend(source.drawn.iter().map(|cast| (cast, project::WITNESS)));
    for encoder in encoders {
        let mut remotes = Vec::new();
        for (cast, _) in &casts {
            let remote = source
                .portal
                .open_pipe_wire_remote(&cast.session, Default::default());
            remotes.push(remote.await?);
        }
        let streams: Vec<_> = casts
            .iter()
            .zip(&remotes)
            .map(|((cast, file), remote)| (cast.node, *file, remote))
            .collect();
        let shared = Shared {
            picture: Arc::default(),
            times: Arc::default(),
            header: Arc::default(),
            begin: {
                let path = folder.join(RECORDING);
                let kind = source.screen.kind;
                let logical = source.screen.logical;
                Arc::new(move |[width, height]| {
                    let recording = Recording {
                        version: project::VERSION,
                        created: jiff::Timestamp::now().as_second(),
                        source: kind,
                        width,
                        height,
                        scale: picture_scale(kind, logical, width, scale),
                        duration: 0.,
                        media: None,
                    };
                    recording.check()?;
                    project::write(&path, &recording)?;
                    Ok(recording)
                })
            },
            pointer: Arc::default(),
        };
        match run(&streams, encoder, choice, &folder, &shared).await {
            Ok(pipeline) => {
                let recording = shared
                    .header
                    .get()
                    .and_then(|r| r.as_ref().ok())
                    .ok_or("no picture")?
                    .clone();
                let clicks = source.clicks.take().map(|mut clicks| {
                    clicks.listen(write_clicks(&pipeline, &shared));
                    clicks
                });
                let lens = &choice.lens;
                let camera = source.camera.take().and_then(|remote| {
                    let made = Camcorder::start(
                        remote,
                        lens.as_deref(),
                        encoder,
                        &folder,
                        &pipeline,
                        &shared,
                    );
                    made.map_err(|error| eprintln!("no camera: {error}")).ok()
                });
                let mut sessions = vec![source.screen.session];
                sessions.extend(source.drawn.map(|cast| cast.session));
                return Ok(Recorder {
                    folder,
                    directory,
                    reserve: Mutex::new(Some(reserve)),
                    failed: Default::default(),
                    pipeline,
                    shared,
                    sessions: Mutex::new(sessions),
                    clicks,
                    camera: Mutex::new(camera),
                    _remotes: remotes,
                    recording,
                });
            }
            Err(error) => {
                // A new encoder would truncate any pictures already written.
                if crate::recovery::device_lost(&error.to_string()) || !empty_media(&folder) {
                    source.close().await;
                    return Err(Interrupted(folder).into());
                }
                last = error;
                // No other encoder helps against that.
                if last.is::<Unheard>() {
                    break;
                }
            }
        }
    }
    source.close().await;
    if empty_media(&folder) {
        let _ = std::fs::remove_dir_all(&folder);
    }
    Err(last)
}

fn empty_media(folder: &Path) -> bool {
    [
        SCREEN,
        project::CAMERA,
        project::WITNESS,
        project::MICROPHONE,
        project::SOUND,
    ]
    .iter()
    .all(|name| match std::fs::symlink_metadata(folder.join(name)) {
        Ok(file) => file.is_file() && file.len() == 0,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    })
}

pub(crate) const PICTURES: &str = "matroskamux writing-app=Studio min-cluster-duration=0";
pub(crate) const SOUNDS: &str = "matroskamux writing-app=Studio";

const ENCODERS: [&str; 4] = [
    "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709 ! \
     vah264enc rate-control=cqp qpi=18 qpp=20 qpb=22 key-int-max=10",
    "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709 ! \
     vah264lpenc rate-control=cqp qpi=18 qpp=20 qpb=22 key-int-max=10",
    "glupload ! glcolorconvert ! video/x-raw(memory:GLMemory),format=NV12 ! \
     nvh264enc rc-mode=constqp qp-const=20 gop-size=10",
    "videoconvert n-threads=4 ! video/x-raw,format=NV12,colorimetry=bt709 ! \
     x264enc pass=qual quantizer=20 vbv-buf-capacity=0 speed-preset=ultrafast key-int-max=10",
];

/// The encoders that work here, best first. The first call tries them all.
///
/// # Errors
///
/// Fails when the media framework cannot start.
pub fn encoders() -> Result<&'static [&'static str], Problem> {
    static WORKING: OnceLock<Vec<&str>> = OnceLock::new();
    gst::init()?;
    Ok(WORKING.get_or_init(|| {
        ENCODERS
            .into_iter()
            .filter(|encoder| works(encoder).unwrap_or(false))
            .collect()
    }))
}

fn works(encoder: &str) -> Result<bool, Problem> {
    let mut elements = encoder
        .split(" ! ")
        .filter_map(|part| part.split(' ').next());
    if elements.any(|name| !name.contains('/') && gst::ElementFactory::find(name).is_none()) {
        return Ok(false);
    }
    let pipeline = gst::parse::launch(&format!(
        "videotestsrc num-buffers=3 ! video/x-raw,format=BGRx,width=1280,height=720 ! \
         {encoder} ! fakesink"
    ))?;
    let bus = pipeline.bus().ok_or("no message bus")?;
    let started = pipeline.set_state(gst::State::Playing);
    let answer = started.ok().and_then(|_| {
        bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(5),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
    });
    pipeline.set_state(gst::State::Null)?;
    Ok(answer.is_some_and(|message| message.type_() == gst::MessageType::Eos))
}

// Records the camera beside the screen. It has its own pipeline, so that a
// camera that is pulled out does not end the recording.
struct Camcorder {
    pipeline: gst::Pipeline,
    mirror: gst_app::AppSink,
    lost: bool,
    _remote: OwnedFd,
}

// Pixels of the small picture that the person sees of themselves.
const MIRROR: u32 = 88;

impl Camcorder {
    fn start(
        remote: OwnedFd,
        lens: Option<&str>,
        encoder: &str,
        folder: &Path,
        main: &gst::Pipeline,
        shared: &Shared,
    ) -> Result<Self, Problem> {
        let pipeline = gst::parse::launch(&format!(
            "pipewiresrc name=camera fd={} provide-clock=false ! \
             capsfilter caps=\"video/x-raw;image/jpeg\" ! decodebin ! tee name=both  \
             both. ! queue max-size-buffers=4 max-size-bytes=0 max-size-time=0 ! \
             videoconvertscale ! videorate skip-to-first=true ! \
             video/x-raw,framerate=30/1,width=[16,1280],height=[16,720],pixel-aspect-ratio=1/1 ! \
             videoconvert ! {encoder} ! h264parse ! {PICTURES} ! \
             filesink name=file async=false buffer-mode=unbuffered  \
             both. ! queue leaky=downstream max-size-buffers=1 ! videorate drop-only=true ! \
             video/x-raw,framerate=[1/1,12/1] ! aspectratiocrop aspect-ratio=1/1 ! \
             videoconvertscale ! \
             video/x-raw,format=RGBA,width={MIRROR},height={MIRROR},pixel-aspect-ratio=1/1 ! \
             appsink name=mirror wait-on-eos=false sync=false max-buffers=1 drop=true",
            remote.as_raw_fd()
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline")?;
        let file = pipeline.by_name("file").ok_or("no file")?;
        file.set_property("location", folder.join(project::CAMERA));
        let source = pipeline.by_name("camera").ok_or("no source element")?;
        source.set_property("target-object", lens);
        let mirror = pipeline
            .by_name("mirror")
            .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok())
            .ok_or("no output element")?;
        // Both pipelines count from the same moment.
        pipeline.use_clock(main.clock().as_ref());
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(main.base_time().ok_or("no base time")?);
        let shared = shared.clone();
        source_pad(&pipeline, "camera")?.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            match info.buffer_mut() {
                Some(buffer) => retime(pad, buffer, &shared, false),
                None => gst::PadProbeReturn::Ok,
            }
        });
        let camcorder = Self {
            pipeline,
            mirror,
            lost: false,
            _remote: remote,
        };
        // A camera that does not answer blocks this.
        let pipeline = camcorder.pipeline.clone();
        std::thread::spawn(move || pipeline.set_state(gst::State::Playing));
        Ok(camcorder)
    }

    // Completes the file, which goes away when there is nothing in it.
    fn finish(&self, folder: &Path) {
        let file = folder.join(project::CAMERA);
        if !self.lost
            && !self.mirror.is_eos()
            && std::fs::metadata(&file).is_ok_and(|file| file.len() > 0)
        {
            end(&self.pipeline);
        }
        if self.pipeline.set_state(gst::State::Null).is_ok()
            && std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() == 0)
        {
            let _ = std::fs::remove_file(file);
        }
    }
}

impl Drop for Camcorder {
    fn drop(&mut self) {
        let pipeline = self.pipeline.clone();
        std::thread::spawn(move || pipeline.set_state(gst::State::Null));
    }
}

// Waits until everything on its way is written. The files have their index
// when it says yes.
fn end(pipeline: &gst::Pipeline) -> bool {
    pipeline.send_event(gst::event::Eos::new());
    let last = pipeline.bus().and_then(|bus| {
        bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
    });
    last.is_some_and(|message| message.type_() == gst::MessageType::Eos)
}

async fn run(
    streams: &[(u32, &str, &OwnedFd)],
    encoder: &str,
    choice: &Choice,
    folder: &Path,
    shared: &Shared,
) -> Result<gst::Pipeline, Problem> {
    let mut parts = Vec::new();
    let mut files = Vec::new();
    for (n, (node, file, remote)) in streams.iter().enumerate() {
        // Repeat the active H.264 headers at every IDR so a seek across
        // a window resize never needs an earlier picture to decode it.
        // The portal's four default buffers are shared by screencopy, the
        // keepalive picture, the encoder and pointer-only updates. At high
        // pointer rates a copy can miss its slot waiting for a free buffer.
        parts.push(format!(
            "pipewiresrc name=screen{n} fd={} path={node} provide-clock=false min-buffers=8 keepalive-time=500 ! \
             video/x-raw(ANY),max-framerate=60/1 ! \
             queue max-size-buffers=6 max-size-bytes=0 max-size-time=0 ! {encoder} ! \
             h264parse config-interval=-1 ! video/x-h264,stream-format=avc3 ! {PICTURES} ! \
             filesink name=file{} async=false buffer-mode=unbuffered",
            remote.as_raw_fd(),
            files.len(),
        ));
        files.push(*file);
    }
    let sounds = [
        (choice.microphone, "mic", "", 1, project::MICROPHONE),
        (
            choice.sound,
            "sound",
            "device=@DEFAULT_MONITOR@",
            2,
            project::SOUND,
        ),
    ];
    // Use the picture clock for each source and correct sample drift
    // before Opus encoding, tolerating one input block of jitter.
    for (wanted, name, device, channels, file) in sounds {
        if wanted {
            parts.push(format!(
                "pulsesrc name={name} {device} client-name=Studio provide-clock=false \
                 slave-method=re-timestamp buffer-time=40000 latency-time=5000 ! \
                 queue max-size-time=3000000000 max-size-buffers=0 max-size-bytes=0 ! \
                 audioconvert ! audioresample ! audio/x-raw,format=S16LE,rate=48000,channels={channels} ! \
                 identity name={name}-aligned ! level name={name}-level interval=100000000 ! opusenc bitrate=160000 ! \
                 {SOUNDS} ! \
                 filesink name=file{} async=false buffer-mode=unbuffered",
                files.len()
            ));
            files.push(file);
        }
    }
    let pipeline = gst::parse::launch(&parts.join("  "))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline")?;
    // The desktop stamps its pictures with this clock.
    pipeline.use_clock(Some(&gst::SystemClock::obtain()));
    for (n, file) in files.iter().enumerate() {
        let sink = pipeline.by_name(&format!("file{n}")).ok_or("no file")?;
        sink.set_property("location", folder.join(file));
    }
    for (n, _) in streams.iter().enumerate() {
        let pad = source_pad(&pipeline, &format!("screen{n}"))?;
        let shared = shared.clone();
        let pointer = if n == 0 {
            let file = PointerFile::create(&folder.join(POINTER))?;
            let _ = shared.pointer.set(file.send.clone());
            Some(Mutex::new(file))
        } else {
            None
        };
        let first = n == 0;
        let pace = Mutex::new(Pace::default());
        pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            picture(pad, info, &shared, first, &pace, pointer.as_ref())
        });
    }
    for (name, channels) in [("mic", 1), ("sound", 2)] {
        if let Ok(pad) = source_pad(&pipeline, name) {
            let align = source_pad(&pipeline, &format!("{name}-aligned"))?;
            let clock = Mutex::new(SampleClock::default());
            align.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(buffer) = info.buffer_mut() {
                    let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(new) = clock.align(buffer, channels) {
                        *buffer = new;
                    } else {
                        return gst::PadProbeReturn::Drop;
                    }
                }
                gst::PadProbeReturn::Ok
            });
            let shared = shared.clone();
            pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                let Some(buffer) = info.buffer_mut() else {
                    return gst::PadProbeReturn::Ok;
                };
                retime(pad, buffer, &shared, false)
            });
        }
    }
    let result = first_picture(&pipeline, shared).await;
    if result.is_err() {
        let _ = pipeline.set_state(gst::State::Null);
    }
    result.map(|()| pipeline)
}

#[derive(Debug)]
pub struct Interrupted(pub PathBuf);

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("graphics device lost during startup")
    }
}

impl std::error::Error for Interrupted {}

/// The microphone or the computer's sound does not open.
#[derive(Debug)]
pub struct Unheard;

impl std::fmt::Display for Unheard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sound could not be opened")
    }
}

impl std::error::Error for Unheard {}

fn trouble(bus: &gst::Bus) -> Option<Problem> {
    let message = bus.pop_filtered(&[gst::MessageType::Error])?;
    if message
        .src()
        .is_some_and(|source| ["mic", "sound"].contains(&source.name().as_str()))
    {
        return Some(Unheard.into());
    }
    match message.view() {
        gst::MessageView::Error(error) => {
            Some(format!("{} {:?}", error.error(), error.debug()).into())
        }
        _ => None,
    }
}

// Waits until a picture has been encoded.
async fn first_picture(pipeline: &gst::Pipeline, shared: &Shared) -> Result<(), Problem> {
    let sink = pipeline
        .by_name("file0")
        .and_then(|sink| sink.static_pad("sink"))
        .ok_or("no file")?;
    let bus = pipeline.bus().ok_or("no message bus")?;
    if let Err(error) = pipeline.set_state(gst::State::Playing) {
        return Err(trouble(&bus).unwrap_or_else(|| error.into()));
    }
    for _ in 0..160 {
        if let Some(error) = trouble(&bus) {
            return Err(error);
        }
        // Caps reach the file once the encoder has made its first picture.
        if let Some(header) = shared.header.get() {
            if let Err(error) = header {
                return Err(error.to_string().into());
            }
            if sink.current_caps().is_some() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("no picture arrived".into())
}

fn source_pad(pipeline: &gst::Pipeline, name: &str) -> Result<gst::Pad, Problem> {
    Ok(pipeline
        .by_name(name)
        .and_then(|source| source.static_pad("src"))
        .ok_or("no source")?)
}

// Keeps the pictures of a desktop that sends more than were asked for even.
#[derive(Default)]
struct Pace {
    dimensions: Option<[u32; 2]>,
    due: u64,
}

impl Pace {
    const PERIOD: u64 = 1_000_000_000 / 60;

    fn keep(&mut self, at: u64) -> bool {
        // An early window commit can split two refreshes into 8 + 25 ms.
        // Keep it without moving its timestamp. Charge it to its original
        // slot so a sustained fast source still averages 60 pictures/s.
        if self.due.saturating_sub(at) > 10_000_000 {
            return false;
        }
        let late = at.saturating_sub(self.due) > Self::PERIOD / 2;
        self.due = if late { at } else { self.due } + Self::PERIOD;
        true
    }
}

// Each input has its own running clock. Pulse negotiates a fixed output
// rate even if its underlying device changes format.
#[derive(Default)]
struct SampleClock {
    next: u64,
    phase: f64,
    error: f64,
    last: [f64; 2],
    started: bool,
}

impl SampleClock {
    fn align(&mut self, input: &gst::Buffer, channels: usize) -> Option<gst::Buffer> {
        const RATE: f64 = 48000.;
        let stamp = input.pts()?.nseconds() as f64 * RATE / 1e9;
        let bytes = input.map_readable().ok()?;
        let count = bytes.len() / (2 * channels);
        if count == 0 {
            return None;
        }
        let mut delta = stamp - self.next as f64;
        let mut skip = 0;
        // A genuine outage needs silence, not a pitch change. Skip only
        // repeated input after a clock reset, never rewind the output.
        let reset = !self.started || delta.abs() > RATE * 0.08;
        if reset {
            if delta < 0. {
                skip = (-delta).round() as usize;
                if skip >= count {
                    // Stay in reset until fresh samples actually arrive,
                    // including the last partial block of an overlap.
                    self.started = false;
                    return None;
                }
                delta += skip as f64;
            }
            self.phase = 0.;
            self.error = 0.;
            self.last = [0.; 2];
            self.started = true;
        }
        let gap = if reset {
            delta.max(0.).round() as u64
        } else {
            0
        };
        delta -= gap as f64;
        let sample = |i: usize, ch: usize| {
            let pos = (i * channels + ch) * 2;
            f64::from(i16::from_le_bytes([bytes[pos], bytes[pos + 1]]))
        };
        // Filter scheduler jitter over a quarter second. Slew at most
        // half a percent and carry the fractional position between blocks.
        self.error += (delta - self.error) * (count as f64 / (RATE * 0.25)).min(1.);
        let step = 1. - (self.error / RATE).clamp(-0.005, 0.005);
        let mut pcm = Vec::with_capacity((count + 1) * channels * 2);
        // Keep huge holes sparse instead of allocating minutes of samples.
        let silence = gap.min(48000);
        self.next += gap - silence;
        pcm.resize(silence as usize * channels * 2, 0);
        let mut x = self.phase + skip as f64;
        while x < count as f64 {
            let i = x as usize;
            for (ch, &previous) in self.last[..channels].iter().enumerate() {
                let left = if i == skip {
                    previous
                } else {
                    sample(i - 1, ch)
                };
                let v = left + (sample(i, ch) - left) * x.fract();
                pcm.extend_from_slice(&(v.round() as i16).to_le_bytes());
            }
            x += step;
        }
        self.phase = x - count as f64;
        for (ch, previous) in self.last[..channels].iter_mut().enumerate() {
            *previous = sample(count - 1, ch);
        }
        let start = self.next;
        self.next += (pcm.len() / (channels * 2)) as u64;
        let time = |n: u64| gst::ClockTime::from_nseconds(((n as f64) * 1e9 / RATE).round() as u64);
        let mut result = gst::Buffer::from_mut_slice(pcm);
        let b = result.get_mut()?;
        b.set_pts(time(start));
        b.set_duration(time(self.next) - time(start));
        Some(result)
    }
}

fn retime(
    pad: &gst::Pad,
    buffer: &mut gst::Buffer,
    shared: &Shared,
    first: bool,
) -> gst::PadProbeReturn {
    let Some(at) = place(pad, buffer, shared, first) else {
        return gst::PadProbeReturn::Drop;
    };
    let buffer = buffer.make_mut();
    buffer.set_pts(gst::ClockTime::from_nseconds(at));
    buffer.set_dts(gst::ClockTime::NONE);
    gst::PadProbeReturn::Ok
}

fn place(pad: &gst::Pad, buffer: &gst::Buffer, shared: &Shared, first: bool) -> Option<u64> {
    let element = pad.parent_element()?;
    let base = element.base_time()?.nseconds();
    let now = element.clock()?.time()?.nseconds().saturating_sub(base);
    let at = running(buffer.pts().map(gst::ClockTime::nseconds), base, now);
    let mut times = shared.times();
    if first && times.origin.is_none() {
        times.origin = Some(at);
    }
    times.place(at)
}

// The desktop may stamp pictures with the clock instead of the running time.
fn running(stamp: Option<u64>, base: u64, now: u64) -> u64 {
    let Some(stamp) = stamp else {
        return now;
    };
    let since = stamp.saturating_sub(base);
    if since.abs_diff(now) < stamp.abs_diff(now) {
        since
    } else {
        stamp
    }
}

fn picture(
    pad: &gst::Pad,
    info: &mut gst::PadProbeInfo,
    shared: &Shared,
    first: bool,
    pace: &Mutex<Pace>,
    pointer: Option<&Mutex<PointerFile>>,
) -> gst::PadProbeReturn {
    let Some(buffer) = info.buffer_mut() else {
        return gst::PadProbeReturn::Ok;
    };
    // Between two pictures the pointer comes alone.
    let empty = buffer.size() == 0 || buffer.flags().contains(gst::BufferFlags::CORRUPTED);
    if first
        && !empty
        && shared.header.get().is_none()
        && let Some(caps) = pad.current_caps()
        && let Some(size) = size(&caps)
    {
        // The recovery record must precede the very first encoded packet.
        let _ = shared.header.set((shared.begin)(size));
    }
    if let Some(pointer) = pointer
        && let Some(at) = place(pad, buffer, shared, first && !empty)
    {
        pointer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .see(at as f64 / 1e9, buffer);
    }
    if empty {
        return gst::PadProbeReturn::Drop;
    }
    if first {
        shared.picture.notify_waiters();
    }
    let result = retime(pad, buffer, shared, first);
    let at = buffer.pts().unwrap_or_default().nseconds();
    let mut pace = pace.lock().unwrap_or_else(PoisonError::into_inner);
    if result == gst::PadProbeReturn::Ok {
        if let Some(dimensions) = pad.current_caps().and_then(|caps| size(&caps))
            && pace
                .dimensions
                .replace(dimensions)
                .is_some_and(|old| old != dimensions)
        {
            // The new caps have travelled down the same queue. Request
            // an independently decodable frame before its first pixels.
            pace.due = at;
            drop(pace);
            let event = gst_video::video_event::DownstreamForceKeyUnitEvent::builder()
                .all_headers(true)
                .build();
            if !pad.push_event(event) {
                eprintln!("resize keyframe request refused");
            }
        } else if !pace.keep(at) {
            return gst::PadProbeReturn::Drop;
        }
    }
    result
}

fn size(caps: &gst::CapsRef) -> Option<[u32; 2]> {
    let shape = caps.structure(0)?;
    let side = |name| u32::try_from(shape.get::<i32>(name).ok()?).ok();
    Some([side("width")?, side("height")?])
}

fn write_clicks(
    pipeline: &gst::Pipeline,
    shared: &Shared,
) -> impl Fn(crate::clicks::Input) + Send + 'static {
    // The pipeline's clock is the monotonic one that the desktop uses.
    let base = pipeline.base_time().map_or(0, |t| t.nseconds());
    let shared = shared.clone();
    move |input| {
        let place = shared.times().place(input.at.saturating_sub(base));
        let (Some(at), Some(send)) = (place, shared.pointer.get()) else {
            return;
        };
        let (t, [x, y]) = (at as f64 / 1e9, input.place.map(f64::from));
        let _ = send.send(match input.action {
            Action::Press(button) => Event::Press { t, x, y, button },
            Action::Scroll([dx, dy]) => Event::Scroll { t, x, y, dx, dy },
        });
    }
}

struct PointerFile {
    send: mpsc::Sender<Event>,
    last: Option<Event>,
    look: ((u32, i32, i32), Look),
}

impl PointerFile {
    fn create(path: &Path) -> std::io::Result<Self> {
        let mut file = std::fs::File::create(path)?;
        let (send, receive) = mpsc::channel::<Event>();
        std::thread::spawn(move || {
            while let Ok(event) = receive.recv() {
                let Ok(mut line) = serde_json::to_vec(&event) else {
                    continue;
                };
                line.push(b'\n');
                if file.write_all(&line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            send,
            last: None,
            look: ((0, 0, 0), Look::Arrow),
        })
    }

    fn see(&mut self, t: f64, buffer: &gst::BufferRef) {
        let Some(meta) = buffer
            .iter_meta::<gst_video::VideoRegionOfInterestMeta>()
            .find(|meta| meta.roi_type() == "cursor")
        else {
            return;
        };
        let (x, y, ..) = meta.rect();
        let details = meta.param("pointer");
        if let Some(details) = details {
            // The spot that points can follow a little after a new picture.
            let picture = (
                details.get("picture").unwrap_or(0),
                details.get("hotspot-x").unwrap_or(0),
                details.get("hotspot-y").unwrap_or(0),
            );
            if picture != self.look.0 {
                self.look = (picture, look(details).unwrap_or_default());
            }
        }
        let event = if details.is_some_and(|d| d.get("visible") == Ok(false)) {
            Event::Gone { t }
        } else {
            // Places left of or above the picture arrive as very large numbers.
            Event::Move {
                t,
                x: f64::from(x.cast_signed()),
                y: f64::from(y.cast_signed()),
                look: self.look.1,
            }
        };
        let same = match (self.last, event) {
            (Some(Event::Gone { .. }) | None, Event::Gone { .. }) => true,
            (
                Some(Event::Move { x, y, look, .. }),
                Event::Move {
                    x: a,
                    y: b,
                    look: c,
                    ..
                },
            ) => (x, y, look) == (a, b, c),
            _ => false,
        };
        if !same {
            self.last = Some(event);
            let _ = self.send.send(event);
        }
    }
}

fn look(details: &gst::StructureRef) -> Option<Look> {
    let number = |name| usize::try_from(details.get::<i32>(name).ok()?).ok();
    let (width, height, stride) = (number("width")?, number("height")?, number("stride")?);
    let hot = [number("hotspot-x")?, number("hotspot-y")?];
    let bitmap = details.get::<gst::Buffer>("bitmap").ok()?;
    let pixels = bitmap.map_readable().ok()?;
    pointer::recognise([width, height], stride, hot, &pixels)
}

impl Recorder {
    fn now(&self) -> u64 {
        let base = self.pipeline.base_time().map_or(0, |t| t.nseconds());
        let clock = self.pipeline.clock().and_then(|clock| clock.time());
        clock.map_or(0, |t| t.nseconds()).saturating_sub(base)
    }

    pub fn pause(&self, pause: bool) {
        if let Some(clicks) = &self.clicks {
            clicks.hold(pause);
        }
        let now = self.now();
        let mut times = self.shared.times();
        match times.pauses.last_mut() {
            Some([_, to]) if *to == u64::MAX => {
                if !pause {
                    *to = now;
                }
            }
            _ if pause => times.pauses.push([now, u64::MAX]),
            _ => {}
        }
    }

    pub fn knows_clicks(&self) -> bool {
        self.clicks.is_some()
    }

    /// Remember only explicit tray activations. Opening Control Center
    /// precedes the pause. The original source stays intact for retrimming.
    pub fn panel_closed(&self, at: f64) {
        if self.recording.source == SourceKind::Screen {
            use std::io::Write;
            if let Ok(mut log) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.folder.join("panel-times"))
            {
                let _ = writeln!(log, "{at}");
            }
        }
    }

    pub(crate) fn has_camera(&self) -> bool {
        self.camera
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// What the camera sees: a small square of pixels, if there is a new one.
    #[must_use]
    pub fn mirror(&self) -> Option<(u32, Vec<u8>)> {
        let camera = self.camera.lock().unwrap_or_else(PoisonError::into_inner);
        let sample = camera
            .as_ref()?
            .mirror
            .try_pull_sample(gst::ClockTime::ZERO)?;
        let data = sample.buffer()?.map_readable().ok()?;
        Some((MIRROR, data.to_vec()))
    }

    pub fn pictures(&self) -> Arc<tokio::sync::Notify> {
        self.shared.picture.clone()
    }

    /// What has happened since the last look.
    #[must_use]
    pub fn status(&self, before: Status) -> Status {
        let mut status = Status {
            ended: before.ended,
            graphics_lost: before.graphics_lost,
            camera_lost: before.camera_lost
                || self
                    .camera
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_mut()
                    .is_some_and(|camera| {
                        camera.lost |= camera.pipeline.bus().is_some_and(|bus| {
                            bus.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos])
                                .is_some()
                        });
                        camera.lost
                    }),
            loudness: before.loudness,
            system_level: before.system_level,
            ..Status::default()
        };
        let kinds = [
            gst::MessageType::Element,
            gst::MessageType::Error,
            gst::MessageType::Eos,
        ];
        while let Some(message) = self.pipeline.bus().and_then(|bus| bus.pop_filtered(&kinds)) {
            match message.view() {
                gst::MessageView::Element(element) => {
                    if let Some(loudness) = element.structure().and_then(microphone_loudness) {
                        if message.src().is_some_and(|src| src.name() == "sound-level") {
                            status.system_level = Some(loudness)
                        } else {
                            status.loudness = Some(loudness)
                        }
                    }
                }
                gst::MessageView::Error(error) => {
                    self.failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    status.low_space |= error.error().matches(gst::ResourceError::NoSpaceLeft);
                    eprintln!("recording ended: {} {:?}", error.error(), error.debug());
                    status.graphics_lost |= crate::recovery::device_lost(&format!(
                        "{} {:?}",
                        error.error(),
                        error.debug()
                    ));
                    status.ended = true;
                }
                _ => status.ended = true,
            }
        }
        let now = self.now();
        let times = self.shared.times();
        status.paused = times.paused();
        status.length = times.length(now) as f64 / 1e9;
        drop(times);
        // Leave headroom for queued pictures, the indexes and metadata.
        status.low_space |= before.low_space
            || rustix::fs::fstatvfs(&self.directory)
                .is_ok_and(|fs| fs.f_bavail.saturating_mul(fs.f_frsize) < 32 * 1024 * 1024);
        status.ended |= status.low_space;
        status
    }

    /// Ends the recording and makes it ready to edit.
    ///
    /// # Errors
    ///
    /// Fails when the recording cannot be written or read back.
    pub async fn finish(&self) -> Result<PathBuf, Problem> {
        let camera = self
            .camera
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.pause(true);
        let duration = self.shared.times().length(self.now()) as f64 / 1e9;
        let (pipeline, folder) = (self.pipeline.clone(), self.folder.clone());
        let recording = Recording {
            duration,
            ..self.recording.clone()
        };
        // A failed sink cannot send EOS. Waiting on it also holds up the UI.
        let failed = self.failed.load(std::sync::atomic::Ordering::Acquire)
            || rustix::fs::fstatvfs(&self.directory)
                .is_ok_and(|fs| fs.f_bavail.saturating_mul(fs.f_frsize) < 1024 * 1024);
        let ended = !failed && tokio::task::spawn_blocking(move || end(&pipeline)).await?;
        // Without its stream a source stops before the files have their index.
        // Close the portal sessions in the background so Stop does not wait on D-Bus.
        let sessions =
            std::mem::take(&mut *self.sessions.lock().unwrap_or_else(PoisonError::into_inner));
        if !sessions.is_empty() {
            tokio::spawn(async move {
                for session in sessions {
                    let _ = session.close().await;
                }
            });
        }
        let pipeline = self.pipeline.clone();
        let reserve = self
            .reserve
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        tokio::task::spawn_blocking(move || {
            if let Some(camera) = camera {
                camera.finish(&folder);
            }
            pipeline.set_state(gst::State::Null)?;
            drop(reserve);
            // After a write failure the clock may run past the last
            // picture. Use the same on-disk duration as crash recovery.
            complete(&folder, ended.then_some(recording))?;
            Ok(folder)
        })
        .await?
    }

    /// Ends the recording and puts it aside.
    ///
    /// # Errors
    ///
    /// Fails when the recording cannot be written or moved.
    pub async fn discard(&self) -> Result<PathBuf, Problem> {
        Ok(crate::library::put_aside(&self.finish().await?)?)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn microphone_loudness(details: &gst::StructureRef) -> Option<f32> {
    if details.name() != "level" {
        return None;
    }
    let peaks = details.get::<gst::glib::ValueArray>("peak").ok()?;
    let loudest = peaks
        .iter()
        .filter_map(|peak| peak.get::<f64>().ok())
        .fold(f64::NEG_INFINITY, f64::max);
    // From quiet room noise to full level.
    Some(((loudest + 50.) / 50.).clamp(0., 1.) as f32)
}

/// Makes a recording ready to edit: also one that was cut short.
///
/// # Errors
///
/// Fails when the recording has no readable picture.
pub fn complete(folder: &Path, finished: Option<Recording>) -> Result<Project, Problem> {
    let screen = folder.join(SCREEN);
    let recording = match finished {
        Some(recording) => recording,
        None => {
            let mut recording = Project::open(folder)?.recording;
            // A second copy may not fit. Matroska can also be played
            // from complete clusters without a final seek index.
            let file = std::fs::File::open(&screen)?;
            if rustix::fs::fstatvfs(&file).is_ok_and(|fs| {
                fs.f_bavail.saturating_mul(fs.f_frsize)
                    > file
                        .metadata()
                        .map_or(u64::MAX, |m| m.len().saturating_add(32 << 20))
            }) {
                mend(folder)?;
            }
            recording.duration = still::last(&screen).ok_or("no pictures")? + 1. / 60.;
            recording
        }
    };
    let drawn = folder.join(project::WITNESS);
    if drawn.exists() {
        match witness::read(&screen, &drawn, recording.scale) {
            Ok(events) => {
                pointer::write(&folder.join(POINTER), &events)?;
                std::fs::remove_file(&drawn)?;
            }
            Err(error) => eprintln!("the pointer could not be read: {error}"),
        }
    }
    project::write(&folder.join(RECORDING), &recording)?;
    Ok(Project::open(folder)?)
}

/// Zooms where something happens, without the parts in which nothing does.
#[must_use]
pub fn first_edit(project: &Project, activity: &Activity) -> Edit {
    first_edit_checked(project, activity).0
}

pub(crate) fn first_edit_checked(project: &Project, activity: &Activity) -> (Edit, bool) {
    let recording = &project.recording;
    let mut edit = Edit::new(project::name_of(&project.folder), recording);
    if recording.source == SourceKind::Video {
        return (edit, false);
    }
    let mut track = pointer::Track::of(project);
    // Analysis is also valid when writing the cache was impossible.
    if track.activity.is_none() {
        track.learn(std::sync::Arc::new(activity.clone()));
    }
    let calm = f64::from(edit.style.cursor_smoothing);
    let path = pointer::PointerPath::new(&track, recording.duration, calm, recording.scale);
    let busy = still::busy(project, &track, &path, &track.presses);
    let gentle = still::Hurry {
        still: true,
        typing: false,
    };
    still::arrange(&mut edit, gentle, &busy, recording.duration);
    // A window settling or a double click can also be the first part of
    // the lesson. Delay the camera for loading, but never cut the source.
    let full = lost_action(&edit, &activity.changed);
    if full {
        edit = Edit::new(project::name_of(&project.folder), recording);
        eprintln!("Kept the original timing to preserve screen changes");
    }
    zoom::renew(&mut edit, recording, &track, &path, activity);
    (edit, full)
}

// Optional source boundaries. A panel activation during a pause is not a stop.
pub(crate) fn suggested_edges(project: &Project, track: &pointer::Track) -> [Option<f64>; 2] {
    let r = &project.recording;
    let moves = &track.moves;
    if !matches!(r.source, SourceKind::Screen | SourceKind::Window) || moves.is_empty() {
        return [None; 2];
    }
    let start = moves
        .iter()
        .find(|p| p.visible && p.t > 1.)
        .map(|p| p.t)
        .into_iter()
        .chain(track.presses.first().copied())
        .min_by(f64::total_cmp)
        .filter(|t| *t > 1.5 && *t < r.duration)
        .map(|t| t - 0.35);
    let stop = || {
        if r.source != SourceKind::Screen {
            return None;
        }
        let events = std::fs::read_to_string(project.folder.join("panel-times")).ok()?;
        let at = events.lines().last()?.parse::<f64>().ok()?;
        if (at - r.duration).abs() > 0.25 {
            return None;
        }
        let corner = |i: usize| {
            let p = &moves[i];
            p.visible && p.x >= f64::from(r.width) - 76. * r.scale && p.y <= 52. * r.scale
        };
        let mut i = (0..moves.len())
            .rev()
            .find(|&i| moves[i].t <= at && corner(i))?;
        // Cross the dwell in the menu button, then follow the approach back
        // to its first movement after a rest. Ignore the initial position.
        while i > 0 && corner(i - 1) {
            i -= 1
        }
        if i == 0 || !moves[i - 1].visible {
            return None;
        }
        while i > 1
            && moves[i - 1].visible
            && moves[i].t - moves[i - 1].t < 0.16
            && !track
                .presses
                .iter()
                .any(|&t| t >= moves[i - 1].t && t < moves[i].t)
        {
            i -= 1
        }
        let end = moves[i].t - 0.04;
        (end > start.unwrap_or(0.) + 0.5 && end < at).then_some(end)
    };
    [
        start.map(|t| t.min(10.)),
        stop().filter(|t| r.duration - *t <= 10.),
    ]
}

fn mend(folder: &Path) -> Result<(), Problem> {
    index(&folder.join(SCREEN), PICTURES)?;
    let others = [
        (project::MICROPHONE, SOUNDS),
        (project::SOUND, SOUNDS),
        (project::CAMERA, PICTURES),
    ];
    for (other, muxer) in others {
        let file = folder.join(other);
        // The picture is worth keeping without it.
        if file.exists()
            && let Err(error) = index(&file, muxer)
        {
            eprintln!("{}: {error}", file.display());
        }
    }
    Ok(())
}

fn index(file: &Path, muxer: &str) -> Result<(), Problem> {
    gst::init()?;
    let temporary =
        tempfile::NamedTempFile::new_in(file.parent().ok_or("missing project folder")?)?;
    let whole = temporary.path();
    let pipeline = gst::parse::launch(&format!(
        "filesrc name=from ! matroskademux ! {muxer} ! filesink name=to"
    ))?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "not a pipeline")?;
    for (name, path) in [("from", file), ("to", whole)] {
        let element = pipeline.by_name(name).ok_or("no file")?;
        element.set_property("location", path);
    }
    let bus = pipeline.bus().ok_or("no message bus")?;
    pipeline.set_state(gst::State::Playing)?;
    let end = bus.timed_pop_filtered(
        gst::ClockTime::NONE,
        &[gst::MessageType::Eos, gst::MessageType::Error],
    );
    pipeline.set_state(gst::State::Null)?;
    if end.is_some_and(|message| message.type_() == gst::MessageType::Eos) {
        std::fs::File::open(whole)?.sync_all()?;
        if muxer == PICTURES && still::last(whole).is_none() {
            return Err("no recoverable pictures".into());
        }
        temporary.persist(file)?;
        return Ok(());
    }
    Err("the file could not be repaired".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_pointer_recording_keeps_both_sources() -> Result<(), Problem> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path();
        let recording = Recording {
            version: project::VERSION,
            created: 0,
            source: SourceKind::Screen,
            width: 320,
            height: 240,
            scale: 1.,
            duration: 1.,
            media: None,
        };
        std::fs::write(folder.join(SCREEN), b"screen")?;
        std::fs::write(folder.join(project::WITNESS), b"partial")?;
        std::fs::write(folder.join(POINTER), b"existing")?;
        complete(folder, Some(recording))?;
        assert_eq!(std::fs::read(folder.join(project::WITNESS))?, b"partial");
        assert_eq!(std::fs::read(folder.join(POINTER))?, b"existing");
        Ok(())
    }

    #[test]
    fn early_window_commit_does_not_cost_an_entire_refresh() {
        let mut pace = Pace::default();
        for ms in [0, 17, 33, 41, 67, 83, 100] {
            assert!(pace.keep(ms * 1_000_000));
        }
        let mut fast = Pace::default();
        let kept = (0..1200)
            .filter(|i| fast.keep(i * 1_000_000_000 / 120))
            .count();
        assert!((600..=601).contains(&kept));
    }

    #[test]
    fn audio_clock_handles_gaps_overlaps_and_rate_changes() {
        gst::init().unwrap();
        let mut clock = SampleClock::default();
        let mut feed = |time| {
            let mut input = gst::Buffer::from_mut_slice(vec![1u8; 960]);
            input
                .get_mut()
                .unwrap()
                .set_pts(gst::ClockTime::from_useconds(time));
            clock.align(&input, 1)
        };
        assert_eq!(feed(0).unwrap().size(), 960);
        let after_gap = feed(200_000).unwrap();
        assert_eq!(after_gap.size(), 20 * 960);
        assert!(
            after_gap.map_readable().unwrap()[..19 * 960]
                .iter()
                .all(|v| *v == 0)
        );
        assert!(feed(100_000).is_none());
        assert!(feed(170_000).is_none());
        assert_eq!(feed(205_000).unwrap().size(), 480);
        let mut time = 215_000;
        for interval in [10_010, 9_990] {
            for _ in 0..800 {
                let out = feed(time).unwrap();
                assert!(out.size().abs_diff(960) <= 6);
                time += interval;
            }
            let out = feed(time).unwrap();
            assert!(out.pts().unwrap().useconds().abs_diff(time) < 2_000);
            time += interval;
        }
    }

    #[test]
    fn pauses_are_left_out() {
        let mut times = Times {
            origin: Some(100),
            pauses: vec![[200, 300], [500, u64::MAX]],
        };
        assert_eq!(times.place(99), None);
        assert_eq!(times.place(150), Some(50));
        assert_eq!(times.place(250), None);
        assert_eq!(times.place(400), Some(200));
        assert_eq!(times.place(600), None);
        assert_eq!(times.length(600), 299);
        times.pauses[1][1] = 700;
        assert_eq!(times.length(800), 400);
    }
}

// Compare actual playback time, including speed changes, not just cut ranges.
fn lost_action(edit: &Edit, changes: &[still::Span]) -> bool {
    let mut total = 0.;
    let mut kept = 0.;
    for &[start, end] in changes {
        total += end - start;
        let first = edit.clips.partition_point(|c| c.end <= start);
        for clip in edit.clips[first..].iter().take_while(|c| c.start < end) {
            kept += (end.min(clip.end) - start.max(clip.start)).max(0.)
                / if clip.eased() { 1. } else { clip.speed.max(1.) };
        }
    }
    kept < total * 0.5
}

#[test]
fn keep_the_lesson_even_if_a_speed_change_hides_it() {
    let source = Recording {
        version: 1,
        created: 0,
        source: crate::project::SourceKind::Window,
        width: 800,
        height: 600,
        scale: 1.,
        duration: 38.,
        media: None,
    };
    let mut edit = Edit::new("Lesson".into(), &source);
    let changes = [[1., 3.], [12., 16.], [22., 36.]];
    assert!(!lost_action(&edit, &changes));
    edit.clips[0].speed = 4.;
    assert!(lost_action(&edit, &changes));
    edit.clips[0].speed = 1.;
    edit.clips[0].start = 33.;
    assert!(lost_action(&edit, &changes));
}
