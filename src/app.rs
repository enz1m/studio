//! The app's state and what each message does to it.

use crate::agent::change::Improve;
use crate::agent::{Bringing, Brought, Call, Jobs, Revision, Work};
use crate::captions::{self, Silence};
use crate::editor::{Editor, Examined, Side};
use crate::export::{self, Format, Settings};
use crate::i18n::{tr, tr_with};
use crate::library::{self, Entry};
use crate::looks::{self, Kept};
use crate::media::Picture;
use crate::preview::Press;
use crate::privacy;
use crate::project::{Background, Caption, Edit, Focus, Music, Point, SourceKind, Tune};
use crate::record::{self, Choice, Lens, Recorder, Source, Status};
use crate::still::{Busy, Hurry};
use crate::timeline::{Change, Item};
use ashpd::ActivationToken;
use ashpd::desktop::open_uri::OpenDirectoryRequest;
use enzui_agent::center::{
    CallRef, CenterCall, CenterFailure, CenterHost, CenterOutcome, ConnectorEvent,
};
use enzui_agent_app::AgentProcess;
use enzui_core::menu_model::{MenuEntryModel, MenuModel};
use enzui_core::portal::global_shortcuts::ShortcutEvent;
use enzui_core::theme_file::integration::{ThemeEvent, ThemeIntegration};
use enzui_widgets::app_shell::{DesktopApplicationIdentity, ShellLayout};
use enzui_widgets::context_menu_host::{ContextMenuEvent, ContextMenuState, apply_event};
use enzui_widgets::popover;
use enzui_widgets::single_instance::SingleInstance;
use enzui_widgets::title_bar_gesture::WindowCommand;
use enzui_widgets::toast_host::{ToastEvent, ToastHost, ToastId, ToastSpec};
use iced::advanced::widget::{Id, operate};
use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::image::Handle;
use iced::{Event, Size, Subscription, Task, event, keyboard, window};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

struct Pictures(Arc<Notify>);

impl std::hash::Hash for Pictures {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

pub const APP_ID: &str = "dev.enzim.Studio";
const CONTROL_ID: &str = "dev.enzim.Studio.Control";
const MIN: Size = Size::new(480., 560.);
const WINDOW: Size = Size::new(1240., 800.);
const HIDDEN: Duration = Duration::from_millis(400);
const COUNTDOWN: Duration = Duration::from_secs(3);
// How far the keyboard moves something in the timeline, in seconds.
const NUDGE: f64 = 0.1;
pub(crate) const STOP: &str = "stop";
const CONTROL: Size = Size::new(300., 56.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Look,
    Pointer,
    Motion,
    Audio,
    Text,
    // Only where a camera was recorded.
    Camera,
}

pub const TABS: [Tab; 6] = [
    Tab::Look,
    Tab::Pointer,
    Tab::Motion,
    Tab::Text,
    Tab::Audio,
    Tab::Camera,
];

/// What the recording control is doing.
#[derive(Clone, Debug)]
pub enum Capture {
    // Waits until then, or for a word that calls it off.
    Counting(Instant, Arc<Notify>),
    Preparing,
    Running(Arc<Recorder>),
    Saving,
}

/// Hands something that cannot be copied from one task to the next.
pub struct Once<T>(Arc<Mutex<Option<T>>>);

impl<T> Once<T> {
    fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(Some(value))))
    }

    fn take(&self) -> Option<T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl<T> Clone for Once<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::fmt::Debug for Once<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Once")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Export {
    Running(f32),
    Done(PathBuf, Option<u64>),

    Partial(PathBuf, &'static str),
    Failed(&'static str),
}

/// A change made with a control: what is dragged, if anything, and the change.
#[derive(Clone)]
pub struct Set(pub Option<&'static str>, pub Arc<EditChange>);

pub type EditChange = dyn Fn(&mut Edit) + Send + Sync;

impl std::fmt::Debug for Set {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Set({:?})", self.0)
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    Theme(Box<ThemeEvent>),
    Window(WindowCommand),
    Opened(window::Id),
    StopFallback(Arc<record::Recorder>),
    TrayReady,
    SavePoll,
    KeepEditing,
    LeaveUnsaved,
    CloseRequested(window::Id),
    Close,
    Activate,
    Indicator,
    Scale(f32),
    Width(window::Id, f32),
    Drag,
    Search(String),
    Recording(bool),
    AskVoice,
    Choice(Choice),
    Lenses(Vec<Lens>),
    Record,
    Retake,
    RecoverVoice(bool),
    Narrate,
    Shared(Result<Option<Once<Source>>, &'static str>),
    Compared(Once<Source>, bool, bool),
    Interrupted(PathBuf),
    Begin(Once<Source>, Choice, PathBuf, String, f64),
    Started(Result<Arc<Recorder>, &'static str>),
    CallOff,
    CalledOff,
    Shortcut(ShortcutEvent),
    Look,
    Pause,
    Resume(Arc<Recorder>),
    Stop,
    Discard,
    PutAside(Option<PathBuf>),
    PutBack,
    Forget,
    OpenSettings,
    Menu(PathBuf, ContextMenuEvent),
    Recorded(Option<PathBuf>),
    Screenshot,
    Framed(Once<Source>),
    NoScreenshot(bool),
    Listed(Vec<Entry>),
    Posted(PathBuf, Option<Handle>),
    ChooseVideo,
    DropVideos(Vec<PathBuf>),
    OpenPath(PathBuf),
    Imported(Result<PathBuf, &'static str>),
    Open(PathBuf),
    Back,
    Frame(Instant),
    Analysing(Arc<()>, u8),
    Strip(Arc<()>, Vec<(f64, Handle)>),
    Examined(Arc<()>, Arc<Examined>),
    Picture(Option<Picture>),
    Pressed(Press),
    Painted(Option<Handle>),
    Play,
    Timeline(Change),
    Tab(usize),
    Set(Set),
    Framing(bool),
    ZoomStay(Focus),
    ZoomAlike,
    ZoomReset,
    Settle,
    Undo,
    Redo,
    Split,
    Mark,
    Hurry(Hurry),
    TrimEdge(bool),
    HoverEdge(Option<bool>),
    CheckEdges,
    FocusEdge(bool, bool),
    PreviewEdge(bool),
    Busy(Hurry, Arc<Busy>),
    Rename(String),
    AddZoom,
    AddText,
    AddBadge,
    AddTitle(Side),
    AddSign(Point),
    EditCues,
    OpenCues,
    ApplyCues,
    CancelCues,
    LoadedCues(PathBuf, Result<Option<String>, ()>),
    Cue(iced::widget::text_editor::Action),
    Listen,
    Heard(PathBuf, Result<Vec<Caption>, Silence>),
    OcrReady(bool),
    FindPrivate,
    FollowCover,
    JumpCover(bool),
    CancelScan,
    WaitScan,
    ExportAccepted,
    PickWord,
    ScanProgress(Arc<()>, u8),
    FoundPrivate(Arc<()>, Result<privacy::Scan, &'static str>),
    AcceptPrivate(usize),
    AcceptAllPrivate,
    DismissPrivate(Option<usize>),
    ChoosePicture,
    Chosen(PathBuf, Option<PathBuf>),
    ChooseMusic,
    Unfit(&'static str),
    MusicChosen(PathBuf, Option<PathBuf>),
    NameLook(Option<PathBuf>),
    LookName(String),
    CancelLook,
    KeepLook,
    UseLook(PathBuf),
    RemoveLook(PathBuf),
    LookToast(ToastEvent),
    ZoomByItself,
    ClearAuto,
    Remove,
    RetryExport,
    RetryVersion(bool),
    Exporting(bool),
    Original(bool),
    ExportSize(u32),
    ExportRate(u32),
    ExportFormat(Format),
    ExportCaptions(bool),
    Copy(PathBuf),
    Copied(bool),
    Export,
    CancelExport,
    Exported(Export),
    ShowInFiles(PathBuf),
    CutLine(usize),
    CutFillers,
    CutPauses,
    CutWord(usize, usize),
    Key(Key, Modifiers),
    Center(ConnectorEvent),
    Expire,
    Answer(CallRef, CenterOutcome),
    Revised(CallRef, PathBuf, Work, Result<Revision, CenterFailure>),
    Listened(
        CallRef,
        PathBuf,
        Box<Improve>,
        Result<Option<Vec<Caption>>, String>,
    ),
    Brought(CallRef, PathBuf, Box<(Bringing, Brought)>),
    AgentExport(Export),
    Wake,
    Refused(String),
}

/// What can be done with a recording in the library.
pub struct CardMenu(pub MenuModel, pub ContextMenuState);

impl Default for CardMenu {
    fn default() -> Self {
        let remove = MenuEntryModel::command("remove", tr("remove")).icon("trash-2");
        Self(MenuModel::new(vec![remove]), ContextMenuState::closed())
    }
}

pub struct Studio {
    pub retry: Option<export::Retry>,
    pub retry_choice: Option<(crate::project::Recording, Edit, bool)>,
    instance: Option<SingleInstance>,
    pub agent: AgentProcess<Message>,
    pub center: Option<CenterHost<Call>>,
    pub calls: Vec<CenterCall>,
    pub jobs: Jobs,
    pub next: Option<Message>,
    /// The recording made last.
    pub last: Option<PathBuf>,
    pub themes: ThemeIntegration,
    folder: PathBuf,
    pub library: Option<Vec<Entry>>,
    interrupted: Option<PathBuf>,
    pub editor: Option<Editor>,
    pub notice: Option<String>,
    pub leave_unsaved: Option<Box<Message>>,
    tray_ready: bool,
    /// The recording removed last, which can come back.
    pub aside: Option<PathBuf>,
    /// The menu of the card it was opened on.
    pub menu: (PathBuf, CardMenu),
    pub closed: CardMenu,
    pub main: Option<window::Id>,
    pub warn_about_focus: bool,
    control: Option<window::Id>,
    scale: f32,
    pub width: f32,
    pub search: String,
    pub record_open: bool,
    pub choice: Choice,
    restore: Option<String>,
    /// The cameras to choose from.
    pub lenses: Vec<Lens>,
    /// The desktop is asking what to share.
    pub asking: bool,
    pub capture: Option<Capture>,
    pub status: Status,
    /// The keys that stop a recording, as the desktop names them.
    pub stop_keys: Option<String>,
    /// What the camera sees while recording.
    pub mirror: Option<Handle>,
    pub naming: Option<(Option<PathBuf>, String)>,
    pub looks: Vec<(PathBuf, Kept)>,
    /// A look that was removed and can still be brought back.
    lost: Option<(ToastId, PathBuf)>,
    pub look_toast: ToastHost,
    pub tab: Tab,
    pub export_open: bool,
    pub settings: Settings,
    pub export: Option<Export>,
    /// When the export began.
    pub exporting: Instant,
    /// Was left while an export waited for its first edit.
    pub leaving: Option<Editor>,
    /// Whether the desktop's local OCR service is ready (never downloads).
    pub ocr_ready: bool,
    /// The exported file is on the clipboard.
    pub copied: bool,
    cancel: Arc<AtomicBool>,
}

impl Studio {
    pub fn new(
        instance: Option<SingleInstance>,
        agent: AgentProcess<Message>,
        dark: Option<bool>,
        folder: PathBuf,
        open: Option<PathBuf>,
    ) -> (Self, Task<Message>) {
        let (mut studio, boot) = Self::windowless(agent, dark, folder);
        studio.instance = instance;
        studio.next = open.map(Message::OpenPath);
        let window = studio.present();
        (studio, Task::batch([boot, window]))
    }

    /// Everything but the window, for agents.
    pub fn windowless(
        agent: AgentProcess<Message>,
        dark: Option<bool>,
        folder: PathBuf,
    ) -> (Self, Task<Message>) {
        let (mut themes, boot) = ThemeIntegration::boot();
        if let Some(dark) = dark {
            themes.set_mode_override(Some(if dark {
                enzui_theme::EnzThemeMode::Dark
            } else {
                enzui_theme::EnzThemeMode::Light
            }));
        }
        let mut studio = Self {
            instance: None,
            agent,
            center: None,
            calls: Vec::new(),
            jobs: Jobs::default(),
            next: None,
            last: None,
            themes,
            retry: export::retry(&folder),
            retry_choice: None,
            folder,
            library: None,
            interrupted: crate::recovery::interrupted(),
            editor: None,
            notice: None,
            leave_unsaved: None,
            tray_ready: false,
            aside: None,
            menu: Default::default(),
            closed: CardMenu::default(),
            main: None,
            warn_about_focus: false,
            control: None,
            scale: 1.,
            width: WINDOW.width,
            search: String::new(),
            record_open: false,
            lenses: Vec::new(),
            choice: Choice::read(),
            restore: None,
            asking: false,
            capture: None,
            stop_keys: None,
            status: Status::default(),
            mirror: None,
            naming: None,
            looks: looks::list(&looks::folder()),
            lost: None,
            look_toast: ToastHost::new(),
            tab: Tab::default(),
            export_open: false,
            settings: Settings {
                original: true,
                short: 1080,
                rate: 60,
                format: Format::Mp4,
                captions: false,
            },
            export: None,
            exporting: Instant::now(),
            leaving: None,
            ocr_ready: false,
            copied: false,
            cancel: Arc::default(),
        };
        studio.connect();
        (studio, boot.map(|event| Message::Theme(Box::new(event))))
    }

    /// Opens the window and does what waited for it.
    pub fn present(&mut self) -> Task<Message> {
        crate::recovery::install();
        let (launch, deferred) = self.agent.begin_presenting();
        if self.next.is_none()
            && let Some(enzui_agent_app::ApplicationIntent::Open(uris)) = launch
            && let Some(path) = uris.into_iter().find_map(uri_to_path)
        {
            self.next = Some(Message::OpenPath(path));
        }
        let folder = self.folder.clone();
        // Trying the encoders, rasterising pointer art, and cleaning aside
        // folders should not delay startup or opening the editor.
        std::thread::spawn(move || {
            crate::export::clean_parts(&folder);
            crate::render::warm_pointers();
            let _ = record::encoders();
        });
        let window = self.show_main();
        let first = match self.next.take() {
            Some(message @ (Message::Open(_) | Message::OpenPath(_))) => self.update(message),
            Some(message) => Task::batch([self.list(), self.update(message)]),
            None => self.list(),
        };
        let ocr = Task::perform(privacy::available(), Message::OcrReady);
        Task::batch([deferred, window, first, ocr])
    }

    /// Does something the person sees, with a window for it.
    pub fn on_screen(&mut self, message: Message) -> Task<Message> {
        if self.agent.is_windowless() {
            self.next = Some(message);
            self.agent
                .request_present(enzui_agent_app::ApplicationIntent::Activate);
            return Task::none();
        }
        Task::batch([self.show_main(), self.update(message)])
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The editor, if this recording is open in it.
    pub fn opened(&mut self, folder: &Path) -> Option<&mut Editor> {
        self.editor
            .as_mut()
            .filter(|editor| same_folder(&editor.project.folder, folder))
    }

    fn show_main(&mut self) -> Task<Message> {
        if let Some(id) = self.main {
            return window::gain_focus(id);
        }
        let Ok(identity) = DesktopApplicationIdentity::new(APP_ID) else {
            return iced::exit();
        };
        let settings = identity.apply_to_window_settings(window::Settings {
            size: WINDOW,
            min_size: Some(MIN),
            exit_on_close_request: false,
            ..identity.window_settings(ShellLayout::TitlebarContent)
        });
        let (id, open) = window::open(settings);
        self.main = Some(id);
        open.map(Message::Opened)
    }

    fn show_control(&mut self) -> Task<Message> {
        let (id, open) = window::open(window::Settings {
            size: if self.warn_about_focus {
                Size::new(440., CONTROL.height + 32.)
            } else if self.choice.camera {
                Size::new(CONTROL.width + 54., CONTROL.height)
            } else {
                CONTROL
            },
            resizable: false,
            decorations: false,
            level: window::Level::AlwaysOnTop,
            exit_on_close_request: false,
            platform_specific: window::settings::PlatformSpecific {
                application_id: CONTROL_ID.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        self.control = Some(id);
        open.discard()
    }

    fn forget(&mut self) {
        self.aside = None;
        if let Some((id, look)) = self.lost.take() {
            self.look_toast.dismiss(id);
            looks::remove(&look);
        }
    }

    fn compare(&self, source: Source, picture: bool) -> Task<Message> {
        let is_window = source.is_window();
        let source = Once::new(source);
        if !is_window {
            return Task::done(Message::Compared(source, false, picture));
        }
        let Some(id) = self.main else {
            return Task::done(Message::Compared(source, false, picture));
        };
        window::screenshot(id).then(move |shot| {
            let source = source.clone();
            Task::perform(
                async move {
                    let source = source.take()?;
                    let size = [shot.size.width, shot.size.height];
                    let own = source.shows(size, shot.rgba.to_vec()).await;
                    Some((Once::new(source), own))
                },
                move |compared| match compared {
                    Some((source, own)) => Message::Compared(source, own, picture),
                    None => Message::Settle,
                },
            )
        })
    }

    // Takes the window out of the picture, unless it is the picture.
    fn hide(&mut self, own: bool) -> Task<Message> {
        if own {
            return Task::none();
        }
        let closed = self.main.take().map_or_else(Task::none, window::close);
        // This is answered once the window is closed.
        closed.chain(window::oldest().discard())
    }

    /// What the person chose, without what an agent left out of this recording.
    pub fn chosen(&self) -> Choice {
        let mut choice = self.choice.clone();
        if self.jobs.silent {
            (choice.microphone, choice.camera) = (false, false);
        }
        choice
    }

    // Brings the main window back after a recording.
    fn end_capture(&mut self) -> Task<Message> {
        crate::recovery::clear();
        self.capture = None;
        self.mirror = None;
        self.stop_keys = None;
        self.tray_ready = false;
        let control = self.control.take().map_or_else(Task::none, window::close);
        // Without any window the graphics device would be set up again.
        self.show_main().chain(control)
    }

    pub fn is_control(&self, id: window::Id) -> bool {
        self.control == Some(id)
    }

    pub fn theme(&self, _: window::Id) -> iced::Theme {
        self.themes.iced_theme()
    }

    pub fn window_title(&self, id: window::Id) -> String {
        if self.is_control(id) {
            tr("control")
        } else {
            self.title()
        }
    }

    pub fn title(&self) -> String {
        self.editor
            .as_ref()
            .map_or_else(|| tr("studio"), |editor| editor.project.edit.name.clone())
    }

    pub fn list(&self) -> Task<Message> {
        let folder = self.folder.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || library::list(&folder))
                    .await
                    .unwrap_or_default()
            },
            Message::Listed,
        )
    }

    fn post(&self) -> Task<Message> {
        let mut entries = self.library.iter().flatten();
        let Some(entry) = entries.find(|entry| entry.outdated) else {
            return Task::none();
        };
        let folder = entry.folder.clone();
        Task::perform(
            async move {
                let of = folder.clone();
                let poster = tokio::task::spawn_blocking(move || library::paint(&of)).await;
                (folder, poster.ok().flatten())
            },
            |(folder, poster)| Message::Posted(folder, poster),
        )
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let playing = self.editor.as_ref().is_some_and(|e| e.playing.is_some());
        Subscription::batch([
            self.themes
                .subscription()
                .map(|event| Message::Theme(Box::new(event))),
            self.instance
                .as_ref()
                .map_or_else(Subscription::none, |instance| {
                    instance.subscription(|_| Message::Activate)
                }),
            if self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.save_status().0)
            {
                iced::time::every(Duration::from_millis(250)).map(|_| Message::SavePoll)
            } else {
                Subscription::none()
            },
            self.agent_subscription(),
            match self.look_toast.next_expiry() {
                Some(deadline) => Subscription::run_with(deadline, |deadline| {
                    let deadline = *deadline;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(deadline.into()).await;
                        Message::LookToast(ToastEvent::Tick(Instant::now()))
                    })
                }),
                None => Subscription::none(),
            },
            if playing {
                window::frames().map(Message::Frame)
            } else {
                Subscription::none()
            },
            match &self.capture {
                Some(Capture::Counting(..)) => {
                    iced::time::every(Duration::from_millis(100)).map(|_| Message::Look)
                }
                Some(Capture::Running(recorder)) => {
                    Subscription::run_with(Pictures(recorder.pictures()), |pictures| {
                        iced::futures::stream::unfold(pictures.0.clone(), |signal| async move {
                            // Paint the clock just after a capture, so its damage
                            // doesn't race the next window commit. Still check a
                            // paused, idle or disconnected stream without frames.
                            tokio::time::sleep(Duration::from_millis(85)).await;
                            let _ =
                                tokio::time::timeout(Duration::from_millis(50), signal.notified())
                                    .await;
                            Some((Message::Look, signal))
                        })
                    })
                }
                _ => Subscription::none(),
            },
            // It also makes a still screen change, which is then sent.
            if matches!(self.capture, Some(Capture::Preparing | Capture::Running(_))) {
                Subscription::run_with(tr("record-indicator"), |title| {
                    crate::indicator::watch(title)
                })
            } else {
                Subscription::none()
            },
            // Keep the binding while the recording options or picker are open.
            if self.record_open || self.asking || self.capture.is_some() {
                Subscription::run_with(tr("shortcut-stop"), |title| {
                    crate::indicator::shortcut(title)
                })
            } else {
                Subscription::none()
            },
            event::listen_with(|event, status, id| match event {
                Event::Keyboard(keyboard::Event::KeyReleased {
                    key: Key::Named(Named::Tab),
                    ..
                }) => Some(Message::CheckEdges),
                Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })
                    if status == event::Status::Ignored =>
                {
                    Some(Message::Key(key, modifiers))
                }
                Event::Window(window::Event::CloseRequested) => Some(Message::CloseRequested(id)),
                Event::Window(window::Event::Resized(size)) => Some(Message::Width(id, size.width)),
                Event::Window(window::Event::Rescaled(scale)) => Some(Message::Scale(scale)),
                Event::Window(window::Event::FileDropped(path)) => {
                    Some(Message::DropVideos(vec![path]))
                }
                _ => None,
            }),
        ])
    }

    /// What agents need, with or without a window.
    pub fn agent_subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.center_subscription(),
            self.agent.subscription(|_| Message::Wake, Message::Refused),
            if self.calls.is_empty() && !self.jobs.timed() {
                Subscription::none()
            } else {
                iced::time::every(self.jobs.pace()).map(|_| Message::Expire)
            },
        ])
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Center(event) => return self.center_event(event),
            Message::Expire => return self.expire(),
            Message::Answer(call, outcome) => {
                self.answer(&call, outcome);
                // Names, lengths and pictures may have changed.
                if self.main.is_some() && self.editor.is_none() {
                    return self.list();
                }
            }
            Message::Revised(call, folder, work, edits) => {
                return self.revise(&call, folder, work, edits);
            }
            Message::Listened(call, folder, improve, heard) => {
                return self.listened(&call, folder, *improve, heard);
            }
            Message::Brought(call, folder, brought) => {
                let (bring, brought) = *brought;
                return self.brought(&call, folder, bring, brought);
            }
            Message::AgentExport(state) => self.agent_exported(state),
            Message::Heard(folder, heard) => {
                if let Some(editor) = self.opened(&folder)
                    && !editor.caption(heard)
                {
                    self.notice = Some(tr("captions-kept"));
                }
                return Task::none();
            }
            Message::OcrReady(ready) => {
                self.ocr_ready = ready;
                return Task::none();
            }
            Message::Wake => {
                let calls = self.agent.take_application_calls();
                if !calls.is_empty()
                    && matches!(self.capture, Some(Capture::Running(_)))
                    && self.control.is_none()
                {
                    return self.update(Message::Activate);
                }
                let window = self.main.or(self.control);
                let mut open = None;
                let mut tasks: Vec<Task<Message>> = calls
                    .into_iter()
                    .map(|call| {
                        if open.is_none()
                            && let enzui_agent_app::ApplicationIntent::Open(uris) = call.intent
                        {
                            open = uris.into_iter().find_map(uri_to_path);
                        }
                        match (window, call.context) {
                            (Some(id), Some(context)) => {
                                context.activate(id, Instant::now()).discard()
                            }
                            (Some(id), None) => window::gain_focus(id),
                            _ => Task::none(),
                        }
                    })
                    .collect();
                if let Some(path) = open
                    && self.capture.is_none()
                {
                    tasks.push(self.update(Message::OpenPath(path)));
                }
                return Task::batch(tasks);
            }
            Message::Refused(error) => eprintln!("a task did not start: {error}"),
            Message::Theme(event) => {
                return self
                    .themes
                    .update(*event)
                    .map(|event| Message::Theme(Box::new(event)));
            }
            Message::Window(command) => {
                return self
                    .main
                    .map_or_else(Task::none, |id| command.into_task(id));
            }
            Message::SavePoll => {}
            Message::KeepEditing => self.leave_unsaved = None,
            Message::LeaveUnsaved => {
                if let Some(next) = self.leave_unsaved.take() {
                    self.editor = None;
                    return self.update(*next);
                }
            }
            next @ (Message::Close | Message::Back | Message::Open(_))
                if self
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.save_status().0) =>
            {
                self.leave_unsaved = Some(Box::new(next));
                return Task::none();
            }
            // Its own window can be what is recorded.
            Message::Close if self.capture.is_some() => {
                return self.main.take().map_or_else(Task::none, window::close);
            }
            Message::Close if matches!(self.export, Some(Export::Running(_))) => {
                self.notice = Some(tr("export-wait"));
                self.export_open = self.editor.is_some();
                return Task::none();
            }
            Message::Close => {
                // Closing the editor waits for its last change to be written.
                self.editor = None;
                self.forget();
                self.disconnect();
                return iced::exit();
            }
            Message::CloseRequested(id) => {
                let message = if self.is_control(id) {
                    Message::Stop
                } else {
                    Message::Close
                };
                return self.update(message);
            }
            Message::Indicator => {
                if let Some(Capture::Running(recorder)) = &self.capture {
                    recorder.pause(true);
                    self.status = recorder.status(self.status);
                    recorder.panel_closed(self.status.length);
                    return self.update(Message::Stop);
                }
            }
            Message::Activate => {
                let window = self.main.or(self.control);
                let (intents, raise) = match &mut self.instance {
                    Some(instance) => instance.drain(window),
                    None => (
                        Vec::new(),
                        window.map_or_else(Task::none, window::gain_focus),
                    ),
                };
                // The portal can include any mapped window. Pause the stream
                // before mapping controls, even for an area or window share.
                if let Some(Capture::Running(recorder)) = &self.capture
                    && self.control.is_none()
                {
                    recorder.pause(true);
                    self.status = recorder.status(self.status);
                    return self.show_control();
                }
                let open = intents.into_iter().find_map(|intent| match intent {
                    enzui_agent_app::ApplicationIntent::Open(uris) => {
                        uris.into_iter().find_map(uri_to_path)
                    }
                    _ => None,
                });
                if let Some(path) = open
                    && self.capture.is_none()
                {
                    return Task::batch([raise, self.update(Message::OpenPath(path))]);
                }
                return raise;
            }
            Message::Opened(id) => return window::scale_factor(id).map(Message::Scale),
            Message::Scale(scale) => self.scale = scale,
            Message::Width(id, width) => {
                if self.main == Some(id) {
                    self.width = width;
                }
            }
            Message::Drag => return self.control.map_or_else(Task::none, window::drag),
            Message::Search(search) => self.search = search,
            Message::AskVoice => {
                let back = if self.editor.is_some() {
                    self.update(Message::Back)
                } else {
                    Task::none()
                };
                let ask = self.update(Message::Recording(true));
                self.choice.microphone = true;
                return Task::batch([back, ask]);
            }
            Message::Recording(open) => {
                if open && !self.record_open {
                    self.choice.microphone = false;
                }
                self.record_open = open;
                if !open && self.jobs.voice && !self.asking && self.capture.is_none() {
                    self.unrecorded(None);
                }
                if !open && !self.asking && self.capture.is_none() {
                    self.stop_keys = None;
                }
                let find = if open && self.choice.camera {
                    find_lenses()
                } else {
                    Task::none()
                };
                return Task::batch([find, focus_panel(RECORD, open)]);
            }
            Message::Lenses(lenses) => self.lenses = lenses,
            Message::Choice(choice) => {
                let find = choice.camera && !self.choice.camera;
                choice.save();
                self.choice = choice;
                if find {
                    return find_lenses();
                }
            }
            Message::Record | Message::Retake => {
                if self.editor.as_ref().is_some_and(|e| e.narration.is_some()) {
                    return Task::none();
                }
                let retake = matches!(message, Message::Retake);
                let mut token = None;
                if retake {
                    let Some(editor) = self.editor.as_mut() else {
                        return Task::none();
                    };
                    if !matches!(
                        editor.project.recording.source,
                        SourceKind::Screen | SourceKind::Window
                    ) {
                        return Task::none();
                    }
                    if editor.playing.is_some() {
                        editor.play(Instant::now())
                    }
                    if self.last.as_ref() == Some(&editor.project.folder) {
                        token = self.restore.clone()
                    }
                    self.choice.microphone = editor.heard[0];
                    self.choice.sound = editor.heard[1];
                    self.choice.camera = editor.filmed;
                }
                if self.asking || self.capture.is_some() {
                    return Task::none();
                }
                self.record_open = false;
                self.forget();
                self.asking = true;
                self.jobs.dropped = false;
                self.notice = None;
                crate::recovery::watch(&self.folder);
                let choice = self.chosen();
                return Task::perform(
                    async move {
                        // Ask while the library is still visible. A denied Flatpak
                        // can be terminated as soon as the control replaces it.
                        if std::path::Path::new("/.flatpak-info").exists() {
                            let permission = ashpd::desktop::background::Background::request()
                                .reason(tr("record-background-reason").as_str())
                                .send()
                                .await
                                .and_then(|request| request.response());
                            if !permission.is_ok_and(|answer| answer.run_in_background()) {
                                return Err("record-background");
                            }
                        }
                        record::ask_again(&choice, token.as_deref())
                            .await
                            .map(|source| source.map(Once::new))
                            .map_err(|error| {
                                eprintln!("nothing to record: {error}");
                                "record-unavailable"
                            })
                    },
                    Message::Shared,
                );
            }
            Message::Shared(answer) => {
                self.asking = false;
                let source = match answer {
                    Ok(source) => source.and_then(|source| source.take()),
                    Err(reason) => {
                        self.unrecorded(Some(reason));
                        self.notice = Some(tr(reason));
                        crate::recovery::clear();
                        return Task::none();
                    }
                };
                let Some(source) = source else {
                    self.unrecorded(None);
                    crate::recovery::clear();
                    return Task::none();
                };
                return self.compare(source, false);
            }
            Message::Compared(source, own, false) => {
                let Some(source) = source.take() else {
                    return Task::none();
                };
                if std::mem::take(&mut self.jobs.dropped) {
                    self.unrecorded(Some("cancelled"));
                    crate::recovery::clear();
                    return Task::future(source.close()).discard();
                }
                self.restore = source.restore.clone();
                self.warn_about_focus = source.warn_about_focus();
                let called_off = Arc::new(Notify::new());
                let wait = if self.choice.countdown {
                    let until = Instant::now() + COUNTDOWN;
                    self.capture = Some(Capture::Counting(until, called_off.clone()));
                    COUNTDOWN
                } else {
                    self.capture = Some(Capture::Preparing);
                    HIDDEN
                };
                self.status = Status::default();
                let (choice, folder) = (self.chosen(), self.folder.clone());
                let (name, scale) = (name("recording-name"), f64::from(self.scale));
                let hide = self.hide(own);
                let start = Task::perform(
                    async move {
                        tokio::select! {
                            () = tokio::time::sleep(wait) => {}
                            () = called_off.notified() => {
                                source.close().await;
                                return None;
                            }
                        }
                        Some(Once::new(source))
                    },
                    move |source| match source {
                        Some(source) => Message::Begin(
                            source,
                            choice.clone(),
                            folder.clone(),
                            name.clone(),
                            scale,
                        ),
                        None => Message::CalledOff,
                    },
                );
                if self.choice.countdown {
                    let countdown = self.show_control();
                    return countdown.chain(hide).chain(start);
                }
                return hide.chain(start);
            }
            Message::Begin(source, choice, folder, name, scale) => {
                let Some(source) = source.take() else {
                    return Task::none();
                };
                let close = self.control.take().map_or_else(Task::none, window::close);
                return close.chain(window::oldest().discard()).chain(Task::perform(
                    async move {
                        if choice.countdown {
                            tokio::time::sleep(HIDDEN).await;
                        }
                        Some(record::start(source, &choice, folder, name, scale).await)
                    },
                    |started| match started {
                        None => Message::CalledOff,
                        Some(Ok(recorder)) => Message::Started(Ok(Arc::new(recorder))),
                        Some(Err(error)) => {
                            eprintln!("could not record: {error}");
                            if let Some(take) = error.downcast_ref::<record::Interrupted>() {
                                return Message::Interrupted(take.0.clone());
                            }
                            Message::Started(Err(if error.is::<record::Unheard>() {
                                "record-unheard"
                            } else {
                                "record-failed"
                            }))
                        }
                    },
                ));
            }
            Message::Started(Ok(recorder)) => {
                self.capture = Some(Capture::Running(recorder.clone()));
                if std::mem::take(&mut self.jobs.dropped) {
                    return self.update(Message::Discard);
                }
                return Task::perform(
                    async { tokio::time::sleep(Duration::from_secs(1)).await },
                    move |()| Message::StopFallback(recorder.clone()),
                );
            }
            Message::TrayReady => self.tray_ready = true,
            Message::StopFallback(previous) => {
                if let Some(Capture::Running(recorder)) = &self.capture
                    && Arc::ptr_eq(recorder, &previous)
                    && !self.tray_ready
                    && self.control.is_none()
                {
                    return self.show_control();
                }
            }
            Message::CallOff => {
                if let Some(Capture::Counting(_, called_off)) = &self.capture {
                    called_off.notify_one();
                }
            }
            Message::CalledOff => {
                self.unrecorded(Some("called-off"));
                return self.end_capture();
            }
            Message::Shortcut(ShortcutEvent::Bound(keys) | ShortcutEvent::Changed(keys)) => {
                let keys = keys.into_iter().find(|key| key.id == STOP);
                self.stop_keys = keys.map(|key| key.trigger).filter(|keys| !keys.is_empty());
            }
            Message::Shortcut(ShortcutEvent::Activated(id)) if id == "pause-studio" => {
                if !matches!(self.capture, Some(Capture::Running(_))) {
                    return Task::none();
                }
                return self.update(if self.control.is_none() {
                    Message::Activate
                } else {
                    Message::Pause
                });
            }
            Message::Shortcut(ShortcutEvent::Activated(_)) => {
                return self.update(Message::Stop);
            }
            Message::Shortcut(_) => {}
            Message::Interrupted(take) => {
                self.unrecorded(Some("record-failed"));
                self.interrupted = Some(take);
                return Task::batch([self.end_capture(), self.list()]);
            }
            Message::Started(Err(notice)) => {
                self.unrecorded(Some(notice));
                self.notice = Some(tr(notice));
                return Task::batch([self.end_capture(), self.list()]);
            }
            Message::Look => {
                if let Some(Capture::Counting(until, _)) = &self.capture
                    && Instant::now() >= *until
                {
                    self.capture = Some(Capture::Preparing);
                }
                if let Some(Capture::Running(recorder)) = &self.capture {
                    let warned = self.status.camera_lost;
                    self.status = recorder.status(self.status);
                    crate::indicator::levels(self.status);
                    if self.choice.camera && (self.status.camera_lost || !recorder.has_camera()) {
                        self.status.camera_lost = true;
                        self.mirror = None;
                        if !warned && !self.status.ended {
                            let text = tr("camera-stopped");
                            return Task::future(async move {
                                use ashpd::desktop::notification::{
                                    Notification, NotificationProxy,
                                };
                                if let Ok(proxy) = NotificationProxy::new().await {
                                    let _ = proxy
                                        .add_notification(
                                            "camera-stopped",
                                            Notification::new(&text),
                                        )
                                        .await;
                                }
                            })
                            .discard();
                        }
                    } else if let Some((side, pixels)) = recorder.mirror() {
                        let handle = iced::widget::image::Handle::from_rgba(side, side, pixels);
                        self.mirror = Some(handle);
                    }
                    if self.status.ended {
                        return self.update(Message::Stop);
                    }
                }
            }
            Message::Resume(previous) => {
                if let Some(Capture::Running(recorder)) = &self.capture
                    && Arc::ptr_eq(recorder, &previous)
                    && self.control.is_none()
                {
                    recorder.pause(false);
                    self.status = recorder.status(self.status);
                }
            }
            Message::Pause => {
                if let Some(Capture::Running(recorder)) = &self.capture {
                    if self.status.paused {
                        if !self.tray_ready {
                            recorder.pause(false);
                            self.status = recorder.status(self.status);
                            return if self.control.is_none() {
                                self.show_control()
                            } else {
                                Task::none()
                            };
                        }
                        let recorder = recorder.clone();
                        let close = self.control.take().map_or_else(Task::none, window::close);
                        return close.chain(window::oldest().discard()).chain(Task::perform(
                            async { tokio::time::sleep(HIDDEN).await },
                            move |()| Message::Resume(recorder.clone()),
                        ));
                    }
                    recorder.pause(true);
                    self.status = recorder.status(self.status);
                }
            }
            Message::Stop => {
                if matches!(self.capture, Some(Capture::Counting(..))) {
                    return self.update(Message::CallOff);
                }
                if let Some(Capture::Running(recorder)) = &self.capture {
                    let recorder = recorder.clone();
                    self.capture = Some(Capture::Saving);
                    let show = if self.status.low_space {
                        self.notice = Some(tr("record-low-space"));
                        self.show_main()
                    } else {
                        Task::none()
                    };
                    return Task::batch([
                        show,
                        Task::perform(async move { recorder.finish().await }, |finished| {
                            match finished {
                                Ok(folder) => Message::Recorded(Some(folder)),
                                Err(error) => {
                                    eprintln!("could not finish: {error}");
                                    Message::Recorded(None)
                                }
                            }
                        }),
                    ]);
                }
            }
            Message::Discard => {
                if let Some(Capture::Running(recorder)) = &self.capture {
                    let recorder = recorder.clone();
                    self.unrecorded(Some("discarded"));
                    self.capture = Some(Capture::Saving);
                    return Task::perform(async move { recorder.discard().await }, |aside| {
                        Message::PutAside(aside.ok())
                    });
                }
            }
            Message::PutAside(aside) => {
                self.aside = aside;
                let window = if self.capture.is_some() {
                    self.end_capture()
                } else {
                    Task::none()
                };
                return Task::batch([window, self.list()]);
            }
            Message::PutBack => {
                if let Some(aside) = self.aside.take() {
                    if let Err(error) = library::put_back(&aside) {
                        eprintln!("the recording was not brought back: {error}");
                    }
                    return self.list();
                }
            }
            Message::OpenSettings => {
                self.notice = None;
                return Task::perform(
                    async {
                        let page = ["enzimos-settings:apps/permissions"];
                        if let Ok(uri) = page[0].parse()
                            && ashpd::desktop::open_uri::OpenFileRequest::default()
                                .send_uri(&uri)
                                .await
                                .is_ok_and(|request| request.response().is_ok())
                        {
                            return Ok(());
                        }
                        let bus = ashpd::zbus::Connection::session().await?;
                        let platform =
                            std::collections::HashMap::<&str, ashpd::zvariant::Value<'_>>::new();
                        bus.call_method(
                            Some("dev.enzim.Settings"),
                            "/dev/enzim/Settings",
                            Some("org.freedesktop.Application"),
                            "Open",
                            &(&page[..], platform),
                        )
                        .await?;
                        Ok(())
                    },
                    |opened: ashpd::zbus::Result<_>| match opened {
                        Ok(_) => Message::Forget,
                        Err(error) => {
                            eprintln!("settings did not open: {error}");
                            Message::Unfit("settings-unavailable")
                        }
                    },
                );
            }
            Message::LookToast(event) => {
                let undo = matches!(event, ToastEvent::Action(..));
                let resolved = self.look_toast.update(event);
                if let Some((id, path)) = &self.lost
                    && resolved.contains(id)
                {
                    if undo {
                        self.looks = looks::list(&looks::folder());
                    } else {
                        looks::remove(path);
                    }
                    self.lost = None;
                }
            }
            Message::Forget => {
                self.notice = None;
                self.forget();
            }
            Message::Menu(folder, event) => {
                if self.menu.0 != folder {
                    self.menu = (folder, CardMenu::default());
                }
                let CardMenu(model, state) = &mut self.menu.1;
                if apply_event(model, state, &event).is_some() {
                    self.forget();
                    let aside = library::put_aside(&self.menu.0);
                    return self.update(Message::PutAside(aside.ok()));
                }
            }
            Message::Recorded(folder) => {
                let window = self.end_capture();
                self.asking = false;
                let next = match folder {
                    Some(folder) => {
                        self.recorded();
                        self.last = Some(folder.clone());
                        let filmed = self.choice.camera;
                        let unseen = |editor: &Editor| {
                            let picture = editor.project.recording.source == SourceKind::Picture;
                            filmed && !picture && !editor.filmed
                        };
                        let open = self.update(Message::Open(folder));
                        if self.status.graphics_lost && self.editor.is_some() {
                            self.notice = Some(tr("graphics-saved"));
                        } else if self.status.low_space {
                            self.notice = Some(tr("record-low-space"));
                        } else if self.status.camera_lost {
                            self.notice = Some(tr("camera-ended"));
                        } else if self.editor.as_ref().is_some_and(unseen) {
                            self.notice = Some(tr("record-unseen"));
                        }
                        open
                    }
                    None => {
                        let notice = if self.status.low_space {
                            "record-low-space"
                        } else if self.status.graphics_lost {
                            "graphics-empty"
                        } else {
                            "record-failed"
                        };
                        self.unrecorded(Some(notice));
                        self.notice = Some(tr(notice));
                        self.list()
                    }
                };
                return Task::batch([window, next]);
            }
            Message::NoScreenshot(failed) => {
                self.asking = false;
                self.notice = failed.then(|| tr("screenshot-unavailable"));
                return self.show_main();
            }
            Message::Screenshot => {
                if self.asking || self.capture.is_some() {
                    return Task::none();
                }
                self.asking = true;
                self.notice = None;
                return Task::perform(record::ask_picture(), |answer| match answer {
                    Ok(Some(source)) => Message::Framed(Once::new(source)),
                    Ok(None) => Message::NoScreenshot(false),
                    Err(error) => {
                        eprintln!("no screenshot: {error}");
                        Message::NoScreenshot(true)
                    }
                });
            }
            Message::Framed(source) => {
                return source
                    .take()
                    .map_or_else(Task::none, |source| self.compare(source, true));
            }
            Message::Compared(source, own, true) => {
                let Some(source) = source.take() else {
                    return Task::none();
                };
                let (folder, name) = (self.folder.clone(), name("screenshot-name"));
                let scale = f64::from(self.scale);
                let hide = self.hide(own);
                let take = Task::perform(
                    async move {
                        tokio::time::sleep(HIDDEN).await;
                        record::screenshot(source, folder, name, scale).await
                    },
                    |taken| match taken {
                        Ok(folder) => Message::Recorded(Some(folder)),
                        Err(error) => {
                            eprintln!("no screenshot: {error}");
                            Message::NoScreenshot(true)
                        }
                    },
                );
                return hide.chain(take);
            }
            Message::Listed(entries) => {
                if let Some(take) = self.interrupted.take() {
                    self.notice = Some(tr(if entries.iter().any(|entry| entry.folder == take) {
                        "graphics-saved"
                    } else {
                        "graphics-empty"
                    }));
                }
                self.library = Some(entries);
                return self.post();
            }
            Message::Posted(folder, poster) => {
                let entries = self.library.iter_mut().flatten();
                for entry in entries.filter(|entry| entry.folder == folder) {
                    entry.outdated = false;
                    if !entry.private && poster.is_some() {
                        entry.poster.clone_from(&poster);
                    }
                }
                return self.post();
            }
            Message::ChooseVideo => {
                if self.asking || self.capture.is_some() {
                    return Task::none();
                }
                let filter = ashpd::desktop::file_chooser::FileFilter::new("MP4, MOV, WebM, MKV")
                    .glob("*.mp4")
                    .glob("*.MP4")
                    .glob("*.mov")
                    .glob("*.MOV")
                    .glob("*.webm")
                    .glob("*.WEBM")
                    .glob("*.mkv")
                    .glob("*.MKV")
                    .mimetype("video/mp4")
                    .mimetype("video/quicktime")
                    .mimetype("video/webm")
                    .mimetype("video/x-matroska");
                let title = tr("open-video-title");
                return Task::perform(
                    async move { looks::ask(title, filter).await.ok().flatten() },
                    |chosen| match chosen {
                        Some(path) => Message::OpenPath(path),
                        None => Message::Settle,
                    },
                );
            }
            Message::DropVideos(paths) => {
                if self.editor.is_some() || self.capture.is_some() {
                    return Task::none();
                }
                let chosen = paths
                    .into_iter()
                    .find(|path| path.is_dir() || library::is_video_path(path));
                match chosen {
                    Some(path) => return self.update(Message::OpenPath(path)),
                    None => self.notice = Some(tr("video-unreadable")),
                }
            }
            Message::OpenPath(path) => {
                if path.is_dir() {
                    return self.update(Message::Open(path));
                }
                let library = self.folder.clone();
                self.notice = Some(tr("video-importing"));
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || library::import_video(&path, &library))
                            .await
                            .map_err(|_| "video-unreadable")?
                            .map_err(|error| {
                                eprintln!("could not open video: {error}");
                                if error.is::<library::AudioImport>() {
                                    "video-sound-unreadable"
                                } else {
                                    "video-unreadable"
                                }
                            })
                    },
                    Message::Imported,
                );
            }
            Message::Imported(Ok(folder)) => return self.update(Message::Open(folder)),
            Message::Imported(Err(notice)) => {
                self.notice = Some(tr(notice));
                return self.list();
            }
            Message::Open(folder) => match Editor::open(&folder) {
                Ok(editor) => {
                    let examine = editor.examine();
                    self.settings.original = true;
                    self.naming = None;
                    self.editor = Some(editor);
                    self.retry_choice = None;
                    self.notice = None;
                    if !matches!(self.export, Some(Export::Running(_))) {
                        self.export = None;
                    }
                    return Task::batch([examine, self.fetch()]);
                }
                Err(error) => self.notice = Some(format!("{} {error}", tr("unreadable"))),
            },
            Message::Back => {
                self.retry_choice = None;
                // An export can still wait for the first edit.
                let left = self.editor.take().filter(Editor::awaited);
                self.leaving = left.or(self.leaving.take());
                self.export_open = false;
                self.tab = Tab::default();
                return self.list();
            }
            Message::Tab(tab) => {
                self.naming = None;
                let tab = self
                    .editor
                    .as_ref()
                    .and_then(|editor| editor.tabs().get(tab).copied())
                    .or_else(|| TABS.get(tab).copied())
                    .unwrap_or_default();
                if let Some(editor) = &mut self.editor
                    && (tab == self.tab || !matches!(editor.selected, Some(Item::Clip(_))))
                {
                    editor.selected = None;
                }
                self.tab = tab;
            }
            Message::ShowInFiles(file) => {
                let Some(id) = self.main else {
                    return Task::none();
                };
                // Lets a window that is already open come to the front.
                return window::request_activation_token(id)
                    .then(move |token| {
                        let file = file.clone();
                        let token = token.ok().and_then(|token| {
                            let token = token.xdg_activation_token().or(token.untyped_token());
                            token.map(ActivationToken::from)
                        });
                        Task::future(async move {
                            if let Err(error) = show_in_files(&file, token).await {
                                eprintln!("{}: {error}", file.display());
                            }
                        })
                    })
                    .discard();
            }
            Message::RetryExport => {
                if let Some((folder, settings, recording, edit)) = self.retry.take() {
                    let opened = self.update(Message::Open(folder.clone()));
                    if self
                        .editor
                        .as_ref()
                        .is_some_and(|e| e.project.folder == folder)
                    {
                        self.settings = settings;
                        self.export_open = true;
                        if self.editor.as_ref().is_some_and(|e| {
                            e.project.edit != edit || e.project.recording != recording
                        }) {
                            self.retry_choice = Some((recording, edit, false));
                            return opened;
                        }
                        return Task::batch([opened, self.update(Message::Export)]);
                    }
                    return opened;
                }
            }
            Message::RetryVersion(saved) => {
                if let Some((_, _, choice)) = &mut self.retry_choice {
                    *choice = saved;
                }
            }
            Message::Exporting(open) => {
                self.retry_choice = None;
                self.export_open = open;
                if open && !matches!(self.export, Some(Export::Running(_))) {
                    self.export = None;
                }
                return focus_panel(EXPORT, open);
            }
            Message::Original(on) => self.settings.original = on,
            Message::ExportSize(short) => self.settings.short = short,
            Message::ExportRate(rate) => self.settings.rate = rate,
            Message::ExportFormat(format) => {
                if self.settings.format != format {
                    self.settings.format = format;
                    if (format == Format::Gif) != (self.settings.short < 1080) {
                        self.settings.short = format.usual()[0];
                    }
                }
            }
            Message::ExportCaptions(captions) => self.settings.captions = captions,
            Message::Copy(file) => {
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || contents(file))
                            .await
                            .ok()
                    },
                    |contents| contents,
                )
                .then(|contents| {
                    contents.map_or_else(Task::none, |contents| {
                        iced::clipboard::write(contents)
                            .map(|written| Message::Copied(written.is_ok()))
                    })
                });
            }
            Message::Copied(copied) => self.copied = copied,
            Message::WaitScan => {
                self.retry_choice = None;
                self.export_open = false;
                self.tab = Tab::Text;
                if let Some(editor) = &mut self.editor {
                    editor.selected = None;
                }
            }
            Message::Export if self.editor.as_ref().is_some_and(Editor::pending) => {
                self.export_open = true
            }
            Message::ExportAccepted => {
                self.export_open = false;
                return self.export();
            }
            Message::Export => return self.export(),
            Message::CancelExport => self.cancel.store(true, Ordering::Relaxed),
            Message::Exported(state) => {
                if !matches!(state, Export::Running(_)) {
                    let _ = std::fs::remove_file(self.folder.join(export::PENDING));
                }
                let cancelled = self.cancel.load(Ordering::Relaxed);
                if !cancelled && !self.export_open {
                    match &state {
                        Export::Done(path, ..) => {
                            self.notice = Some(tr_with(
                                "export-done",
                                &[("folder", &path.display().to_string())],
                            ))
                        }
                        Export::Partial(_, notice) | Export::Failed(notice) => {
                            self.notice = Some(tr(notice));
                        }
                        Export::Running(_) => {}
                    }
                }
                self.export = (!cancelled || matches!(state, Export::Running(_))).then_some(state);
            }
            Message::Key(Key::Named(Named::Escape), _)
                if matches!(self.capture, Some(Capture::Counting(..))) =>
            {
                return self.update(Message::CallOff);
            }
            Message::Key(Key::Character(k), m) if m.command() && k.as_str() == "r" => {
                return self.update(Message::Retake);
            }
            Message::Key(Key::Named(Named::Escape), _) if self.naming.is_some() => {
                self.naming = None
            }
            Message::Key(key, modifiers) => return self.key(&key, modifiers),
            message => return self.edit(message),
        }
        self.fetch()
    }

    /// How far the look through the recording is that an export waits for.
    #[must_use]
    pub fn awaiting(&self) -> Option<u8> {
        let mut editors = self.editor.iter().chain(&self.leaving);
        editors.find(|editor| editor.awaited())?.analysis
    }

    fn edit(&mut self, message: Message) -> Task<Message> {
        if self.editor.as_ref().is_some_and(|e| e.narration.is_some())
            && matches!(message, Message::Play | Message::Pressed(Press::Play))
        {
            return self.edit(Message::Narrate);
        }
        if let Some(left) = &mut self.leaving {
            match &message {
                Message::Analysing(id, percent) if Arc::ptr_eq(id, &left.examination) => {
                    left.analysis = Some(*percent);
                    return Task::none();
                }
                Message::Examined(id, examined) if Arc::ptr_eq(id, &left.examination) => {
                    left.learn(examined);
                    self.leaving = None;
                    self.exporting = Instant::now();
                    return Task::none();
                }
                _ => {}
            }
        }
        if matches!(message, Message::KeepLook | Message::RemoveLook(_)) {
            self.forget();
        }
        let Some(editor) = &mut self.editor else {
            return Task::none();
        };
        match message {
            Message::Frame(now) => {
                editor.tick(now);
                if editor.playing.is_none() && editor.narration.is_some() {
                    return self.edit(Message::Narrate);
                }
            }
            Message::RecoverVoice(keep) => {
                if let Some(track) = editor.interrupted_voice.take() {
                    if keep {
                        editor.change(None, |edit| edit.narration = Some(track))
                    } else {
                        let folder = &editor.project.folder;
                        let _ = std::fs::remove_file(folder.join(format!("voice-{}.wav", track.0)));
                        let _ = std::fs::remove_file(folder.join("pending-voice.json"));
                    }
                }
            }
            Message::Narrate => {
                if editor.interrupted_voice.is_some() {
                    return Task::none();
                }
                if let Some(mut take) = editor.narration.take() {
                    if editor.playing.is_some() {
                        editor.play(Instant::now())
                    }
                    if let Some(track) = take.finish() {
                        editor.change(None, |edit| edit.narration = Some(track))
                    } else {
                        drop(take);
                        editor.interrupted_voice =
                            crate::sound::interrupted_voice(&editor.project.folder);
                        self.notice = Some(tr("voice-error"))
                    }
                } else {
                    if editor.playing.is_some() {
                        editor.play(Instant::now())
                    }
                    if editor.at >= editor.length() - 0.05 {
                        editor.seek(0.)
                    }
                    match crate::sound::Narration::start(
                        &editor.project.folder,
                        editor.project.edit.source_time(editor.at),
                    ) {
                        Ok(take) => {
                            editor.narration = Some(take);
                            editor.play(Instant::now())
                        }
                        Err(_) => self.notice = Some(tr("voice-error")),
                    }
                }
            }
            Message::Strip(id, strip) => {
                if Arc::ptr_eq(&id, &editor.examination) {
                    editor.strip = strip;
                }
                return Task::none();
            }
            Message::Analysing(id, percent) => {
                if Arc::ptr_eq(&id, &editor.examination) {
                    editor.analysis = Some(percent);
                }
                return Task::none();
            }
            Message::Examined(id, examined) => {
                if editor.awaited() {
                    self.exporting = Instant::now();
                }
                if Arc::ptr_eq(&id, &editor.examination) {
                    editor.learn(&examined);
                    if examined.kept_full {
                        self.notice = Some(tr("kept-full"));
                    }
                }
            }
            Message::Picture(picture) => {
                if !editor.receive(picture) {
                    return self.paint();
                }
            }
            Message::Painted(painted) => {
                editor.show_painted(painted);
                return self.paint();
            }
            Message::Pressed(Press::Blank) => {
                if !editor.paints() {
                    editor.start_painting();
                }
            }
            Message::Play | Message::Pressed(Press::Play) => editor.play(Instant::now()),
            Message::Pressed(Press::Area([x, y], scale)) => {
                if let Some((i, _)) = editor.zoom() {
                    editor.change(Some("area"), |edit| {
                        let zoom = &mut edit.zooms[i];
                        zoom.focus = Focus::Point { x, y };
                        (zoom.scale, zoom.automatic) = (scale, false);
                    });
                }
            }
            Message::Framing(on) => {
                editor.frame(on);
                editor.go_to_zoom();
            }
            Message::ZoomStay(focus) => editor.stay(focus),
            Message::ZoomAlike => editor.zoom_all_alike(),
            Message::ZoomReset => editor.reset_zoom(),
            Message::Pressed(Press::Place(place)) => {
                if let Some((i, _)) = editor.text() {
                    editor.change(Some("place"), |edit| edit.texts[i].place = place);
                }
            }
            Message::Pressed(Press::Sign(from, to)) => {
                if let Some((i, _)) = editor.sign() {
                    editor.change(Some("sign"), |edit| {
                        (edit.signs[i].from, edit.signs[i].to) = (from, to);
                    });
                }
            }
            Message::Pressed(Press::Choose(sign)) => {
                editor.selected = sign.map(Item::Sign);
                self.tab = Tab::Text;
            }
            Message::Timeline(change) => {
                editor.timeline(change);
                match change {
                    // How the camera is shown can differ from part to part.
                    Change::Select(Some(Item::Clip(_)))
                        if matches!(self.tab, Tab::Camera | Tab::Audio) => {}
                    Change::Select(item) => self.show_tab(item),
                    Change::Add(_) => self.tab = Tab::Motion,
                    _ => {}
                }
            }
            Message::Set(Set(drag, change)) => {
                if drag == Some("zoom-size")
                    && let Some((_, zoom)) = editor.zoom()
                {
                    editor.frame(false);
                    let edit = &editor.project.edit;
                    editor.seek(f64::midpoint(
                        edit.video_time(zoom.start),
                        edit.video_time(zoom.end),
                    ));
                }
                editor.change(drag, |edit| change(edit));
            }
            Message::Settle | Message::Pressed(Press::Placed) => editor.settle(),
            Message::Undo | Message::Redo => {
                let before = editor.selected;
                editor.step_back(matches!(message, Message::Redo));
                let chosen = editor.selected;
                if chosen != before {
                    self.show_tab(chosen);
                }
            }
            Message::Split => editor.split(),
            Message::CutLine(line) => editor.cut_line(line),
            Message::CutFillers => editor.cut_fillers(),
            Message::CutPauses => editor.cut_pauses(),
            Message::CutWord(line, word) => editor.cut_word(line, word),
            Message::Mark => editor.mark(),
            Message::Rename(name) => editor.change(Some("name"), |edit| edit.name = name),
            Message::HoverEdge(edge) => {
                editor.hovered = edge;
                return Task::none();
            }
            Message::CheckEdges => {
                return Task::batch([true, false].map(|first| {
                    iced::widget::operation::is_focused(Id::new(if first {
                        "trim-idle"
                    } else {
                        "trim-stop"
                    }))
                    .map(move |on| Message::FocusEdge(first, on))
                }));
            }
            Message::FocusEdge(first, on) => {
                if on {
                    editor.focused = Some(first)
                } else if editor.focused == Some(first) {
                    editor.focused = None
                }
                return Task::none();
            }
            Message::PreviewEdge(first) => {
                if let Some(edge) = editor.suggestion(first) {
                    let end = editor.project.edit.video_time(edge);
                    if editor.playing.is_some() {
                        editor.play(Instant::now())
                    }
                    editor.seek((end - 2.).max(0.));
                    editor.play(Instant::now());
                    editor.preview_end = Some(end);
                }
            }
            Message::TrimEdge(first) => {
                if editor.playing.is_some() {
                    editor.play(Instant::now())
                }
                editor.hovered = None;
                editor.focused = None;
                editor.trim_edge(first)
            }
            Message::Hurry(hurry) => return editor.find_busy(hurry),
            Message::Busy(hurry, busy) => editor.hurry(hurry, &busy),
            Message::AddZoom => {
                editor.add_zoom(editor.at);
                self.tab = Tab::Motion;
            }
            Message::AddText | Message::AddBadge => {
                if editor.playing.is_some() {
                    editor.play(Instant::now());
                }
                let badge = matches!(message, Message::AddBadge);
                editor.add_text(
                    None,
                    if badge {
                        "Super+K".into()
                    } else {
                        String::new()
                    },
                    badge,
                );
                self.tab = Tab::Text;
                return Task::batch([self.fetch(), self.paint(), write_words()]);
            }
            Message::AddTitle(side) => {
                let words = tr(match side {
                    Side::Start => "title-new",
                    Side::End => "title-end",
                });
                editor.add_text(Some(side), words, false);
                self.tab = Tab::Text;
                return Task::batch([self.fetch(), self.paint(), write_words()]);
            }
            Message::AddSign(kind) => {
                editor.frame(false);
                editor.add_sign(kind);
                self.tab = Tab::Text;
            }
            Message::EditCues => {
                editor.cues = Some(iced::widget::text_editor::Content::with_text(
                    &captions::file(&editor.project.edit),
                ));
                editor.invalid_cues = false;
                editor.cue_unreadable = false;
            }
            Message::Cue(action) => {
                if let Some(cues) = &mut editor.cues {
                    cues.perform(action);
                    editor.invalid_cues = false;
                    editor.cue_unreadable = false;
                }
            }
            Message::OpenCues => {
                let title = tr("cue-open");
                let folder = editor.project.folder.clone();
                let filter = ashpd::desktop::file_chooser::FileFilter::new("SRT, WebVTT")
                    .glob("*.srt")
                    .glob("*.SRT")
                    .glob("*.vtt")
                    .glob("*.VTT")
                    .mimetype("application/x-subrip")
                    .mimetype("text/vtt");
                return Task::perform(
                    async move {
                        use std::io::Read as _;
                        let Some(path) = looks::ask(title, filter).await.map_err(|_| ())? else {
                            return Ok(None);
                        };
                        let mut text = String::new();
                        let file = std::fs::File::open(path).map_err(|_| ())?;
                        if !file.metadata().map_err(|_| ())?.is_file() {
                            return Err(());
                        }
                        file.take(1_048_577)
                            .read_to_string(&mut text)
                            .map_err(|_| ())?;
                        if text.len() > 1_048_576 {
                            return Err(());
                        }
                        Ok(Some(text))
                    },
                    move |result| Message::LoadedCues(folder.clone(), result),
                );
            }
            Message::LoadedCues(folder, result) if folder == editor.project.folder => {
                match result {
                    Ok(Some(text)) => {
                        editor.cue_unreadable = text.trim().is_empty();
                        editor.invalid_cues =
                            captions::parse(&editor.project.edit, &text).is_none();
                        editor.cues = Some(iced::widget::text_editor::Content::with_text(&text));
                    }
                    Ok(None) => {}
                    Err(()) => editor.cue_unreadable = true,
                }
            }
            Message::CancelCues => {
                editor.cues = None;
                editor.invalid_cues = false;
                editor.cue_unreadable = false;
            }
            Message::ApplyCues => {
                if let Some(lines) = editor
                    .cues
                    .as_ref()
                    .and_then(|c| captions::parse(&editor.project.edit, &c.text()))
                {
                    editor.change(None, |edit| {
                        edit.captions = lines;
                        edit.style.captions.visible = true;
                        edit.style.captions.words = false;
                    });
                    editor.cues = None;
                    editor.invalid_cues = false;
                    editor.cue_unreadable = false;
                } else {
                    editor.cue_unreadable = false;
                    editor.invalid_cues = true;
                }
            }
            Message::Listen => {
                editor.listening = Some(Ok(()));
                let project = editor.project.clone();
                let folder = project.folder.clone();
                return Task::perform(captions::write(project), move |heard| {
                    Message::Heard(folder.clone(), heard)
                });
            }
            Message::PickWord => {
                editor.picking = !editor.picking;
                if editor.playing.is_some() {
                    editor.play(Instant::now());
                }
                return Task::none();
            }
            Message::CancelScan => {
                editor.scan_id = Arc::new(());
                editor.privacy_scanning = false;
                editor.following = None;
                return Task::none();
            }
            Message::JumpCover(forward) => editor.jump_cover(forward),
            Message::ScanProgress(id, n) if Arc::ptr_eq(&id, &editor.scan_id) => {
                editor.privacy_progress = n;
                return Task::none();
            }
            Message::FollowCover | Message::FindPrivate | Message::Pressed(Press::Word(_)) => {
                if editor.privacy_scanning
                    || (!self.ocr_ready && !matches!(message, Message::FollowCover))
                {
                    return Task::none();
                }
                let Some(picture) = editor.picture.clone() else {
                    editor.privacy_found = Some(Err("privacy-failed"));
                    return Task::none();
                };
                editor.privacy_scanning = true;
                if !matches!(message, Message::FollowCover) {
                    editor.privacy_found = None;
                }
                if editor.playing.is_some() {
                    editor.play(Instant::now());
                }
                editor.scan_id = Arc::new(());
                let weak = Arc::downgrade(&editor.scan_id);
                editor.following = if matches!(message, Message::FollowCover) {
                    editor.sign()
                } else {
                    None
                };
                let manual = editor.following.map(|(_, s)| s);
                let pick = if let Message::Pressed(Press::Word([x, y])) = message {
                    Some([picture.time, x, y])
                } else {
                    None
                };
                editor.picking = false;
                editor.privacy_progress = 0;
                let project = editor.project.clone();
                let (send, recv) = iced::futures::channel::mpsc::unbounded();
                std::thread::spawn(move || {
                    let mut shown = None;
                    let result = privacy::scan(&project, pick, manual, |n| {
                        let Some(id) = weak.upgrade() else {
                            return false;
                        };
                        if shown == Some(n) {
                            return true;
                        }
                        shown = Some(n);
                        send.unbounded_send(Message::ScanProgress(id, n)).is_ok()
                    });
                    if let Some(id) = weak.upgrade() {
                        let _ = send.unbounded_send(Message::FoundPrivate(id, result));
                    }
                });
                return Task::run(recv, std::convert::identity);
            }
            Message::FoundPrivate(id, found) if Arc::ptr_eq(&id, &editor.scan_id) => {
                editor.privacy_scanning = false;
                if let Some((i, old)) = editor.following.take() {
                    if let Ok(scan) = found
                        && let Some(track) = scan.suggestions.first()
                        && editor.project.edit.signs.get(i) == Some(&old)
                    {
                        editor.change(None, |edit| {
                            edit.signs.splice(i..=i, track.signs.iter().copied());
                            edit.signs.sort_by(|a, b| a.start.total_cmp(&b.start));
                        });
                        editor.selected = None;
                    } else {
                        self.notice = Some(tr("privacy-failed"));
                    }
                    return Task::none();
                }
                editor.privacy_found = Some(found);
                return Task::none();
            }
            Message::AcceptPrivate(index) => editor.accept_private(index),
            Message::AcceptAllPrivate => editor.accept_all_private(),
            Message::DismissPrivate(index) => {
                editor.dismiss_private(index);
                return Task::none();
            }
            Message::ChoosePicture => {
                let folder = editor.project.folder.clone();
                let choose = looks::choose(tr("background-choose"), folder.clone());
                return Task::perform(choose, move |chosen| match chosen {
                    Ok(chosen) => Message::Chosen(folder.clone(), chosen),
                    Err(error) => {
                        eprintln!("no picture: {error}");
                        Message::Unfit("picture-unreadable")
                    }
                });
            }
            Message::Chosen(folder, Some(picture)) => {
                if editor.project.folder == folder
                    && let Some(file) = picture.file_name()
                {
                    let file = file.to_string_lossy().into_owned();
                    editor.change(None, |edit| {
                        edit.style.background = Background::Picture { file, blur: 0. };
                    });
                }
            }
            Message::Unfit(notice) => self.notice = Some(tr(notice)),
            Message::ChooseMusic => {
                let folder = editor.project.folder.clone();
                let choose = looks::choose_music(tr("music-choose"), folder.clone());
                return Task::perform(choose, move |chosen| match chosen {
                    Ok(chosen) => Message::MusicChosen(folder.clone(), chosen),
                    Err(error) => {
                        eprintln!("no music: {error}");
                        Message::Unfit("music-unreadable")
                    }
                });
            }
            Message::MusicChosen(folder, Some(music)) => {
                if editor.project.folder == folder {
                    let file = music.file_name().map(|name| name.to_string_lossy().into());
                    editor.change(None, |edit| {
                        let volume = edit.music.as_ref().map_or(1., |music| music.volume);
                        edit.music = Some(Music {
                            tune: Tune::default(),
                            file,
                            volume,
                        });
                    });
                }
            }
            Message::NameLook(path) => {
                let name = if let Some(target) = &path {
                    let Some((_, kept)) = self.looks.iter().find(|(p, _)| p == target) else {
                        return Task::none();
                    };
                    kept.name.clone()
                } else {
                    (1..)
                        .map(|n: usize| tr_with("look-name", &[("number", &n.to_string())]))
                        .find(|name| self.looks.iter().all(|(_, look)| look.name != *name))
                        .unwrap_or_default()
                };
                self.naming = Some((path, name));
                return Task::none();
            }
            Message::LookName(name) => {
                if let Some((_, draft)) = &mut self.naming {
                    *draft = name;
                }
                return Task::none();
            }
            Message::CancelLook => self.naming = None,
            Message::KeepLook => {
                let Some((path, draft)) = &self.naming else {
                    return Task::none();
                };
                let name = draft.trim();
                if name.is_empty() {
                    return Task::none();
                }
                let folder = looks::folder();
                let result = if let Some(target) = path {
                    let Some((_, kept)) = self.looks.iter().find(|(p, _)| p == target) else {
                        return Task::none();
                    };
                    let mut renamed = kept.clone();
                    renamed.name = name.to_owned();
                    crate::project::write(target, &renamed).map_err(Into::into)
                } else {
                    looks::keep(&folder, name, &editor.project)
                };
                if let Err(error) = result {
                    eprintln!("the look was not kept: {error}");
                    self.notice = Some(tr("look-failed"));
                } else {
                    self.naming = None;
                    self.looks = looks::list(&folder);
                }
            }
            Message::UseLook(path) => {
                let kept = self.looks.iter().find(|(other, _)| *other == path);
                if let Some((_, kept)) = kept {
                    match looks::fetch(&looks::folder(), kept, &editor.project.folder) {
                        // The same look suits videos of any shape.
                        Ok(style) => editor.change(None, |edit| {
                            let shape = edit.style.shape;
                            edit.style = style;
                            edit.style.shape = shape;
                        }),
                        Err(error) => eprintln!("the look was not used: {error}"),
                    }
                }
            }
            Message::RemoveLook(path) => {
                self.notice = None;
                self.looks.retain(|(other, _)| *other != path);
                let id = self.look_toast.push(
                    ToastSpec::new(tr("look-removed"))
                        .show_icon(false)
                        .action_label(tr("undo")),
                );
                self.lost = Some((id, path));
            }
            Message::ZoomByItself => editor.zoom_by_itself(),
            Message::ClearAuto => {
                editor.selected = None;
                editor.change(None, |edit| edit.zooms.retain(|zoom| !zoom.automatic));
            }
            Message::Remove => editor.remove(),
            _ => {}
        }
        Task::batch([self.fetch(), self.paint()])
    }

    fn show_tab(&mut self, chosen: Option<Item>) {
        match chosen {
            Some(Item::Clip(_)) if self.tab == Tab::Audio => {}
            Some(Item::Zoom(_) | Item::Clip(_)) => self.tab = Tab::Motion,
            Some(Item::Text(_) | Item::Sign(_)) => self.tab = Tab::Text,
            None => {}
        }
    }

    fn paint(&mut self) -> Task<Message> {
        self.editor
            .as_mut()
            .and_then(Editor::paint)
            .map_or_else(Task::none, |painted| {
                Task::perform(painted, Message::Painted)
            })
    }

    fn fetch(&mut self) -> Task<Message> {
        self.editor
            .as_mut()
            .and_then(Editor::fetch)
            .map_or_else(Task::none, |picture| {
                Task::perform(picture, Message::Picture)
            })
    }

    fn key(&mut self, key: &Key, modifiers: Modifiers) -> Task<Message> {
        let Some(editor) = &mut self.editor else {
            return Task::none();
        };
        let by = if modifiers.shift() { 1. } else { 1. / 60. };
        if modifiers.alt() {
            let by = match key {
                Key::Named(Named::ArrowLeft) => -NUDGE,
                Key::Named(Named::ArrowRight) => NUDGE,
                _ => return Task::none(),
            };
            let Some(change) = editor.nudge(by, modifiers.shift()) else {
                return Task::none();
            };
            return self
                .edit(Message::Timeline(change))
                .chain(Task::done(Message::Settle));
        }
        let message = match key.as_ref() {
            Key::Character("z") if modifiers.command() && !modifiers.shift() => Message::Undo,
            Key::Character("z" | "Z") if modifiers.command() => Message::Redo,
            Key::Named(Named::Space) => Message::Play,
            Key::Named(Named::ArrowLeft) => Message::Timeline(Change::Seek(editor.at - by)),
            Key::Named(Named::ArrowRight) => Message::Timeline(Change::Seek(editor.at + by)),
            Key::Named(way @ (Named::ArrowUp | Named::ArrowDown)) => {
                let Some((item, at)) = editor.neighbour(way == Named::ArrowDown) else {
                    return Task::none();
                };
                editor.seek(at);
                Message::Timeline(Change::Select(Some(item)))
            }
            Key::Character("+" | "=") => Message::Timeline(Change::Magnify(2., editor.at)),
            Key::Character("-") => Message::Timeline(Change::Magnify(0.5, editor.at)),
            Key::Named(Named::Home) => Message::Timeline(Change::Seek(0.)),
            Key::Named(Named::End) => Message::Timeline(Change::Seek(editor.length())),
            Key::Named(Named::Delete | Named::Backspace) => Message::Remove,
            Key::Named(Named::Escape) => Message::Timeline(Change::Select(None)),
            Key::Character("s") if modifiers.is_empty() => Message::Split,
            Key::Character("c") if modifiers.is_empty() => Message::Mark,
            Key::Character("z") if modifiers.is_empty() => Message::AddZoom,
            Key::Character("t") if modifiers.is_empty() => Message::AddText,
            _ => return Task::none(),
        };
        self.edit(message)
    }

    fn export(&mut self) -> Task<Message> {
        let retry = self
            .retry_choice
            .take()
            .and_then(|(recording, edit, saved)| {
                if saved {
                    Some((recording, edit))
                } else {
                    let current = &self.editor.as_ref()?.project;
                    Some((current.recording.clone(), current.edit.clone()))
                }
            });
        self.export_edit(retry)
    }

    fn export_edit(&mut self, retry: Option<(crate::project::Recording, Edit)>) -> Task<Message> {
        if matches!(self.export, Some(Export::Running(_))) {
            return Task::none();
        }
        let Some(editor) = &mut self.editor else {
            return Task::none();
        };
        editor.playing = None;
        self.cancel = Arc::default();
        self.retry = None;
        let library = self.folder.clone();
        let plan = editor.finished(self.cancel.clone());
        let settings = self.settings;
        self.export = Some(Export::Running(0.));
        self.exporting = Instant::now();
        self.copied = false;
        export::start(
            move || {
                let mut plan = plan().ok_or_else(|| "cancelled".to_owned())?;
                if let Some((recording, edit)) = retry {
                    if recording != plan.project().recording {
                        return Err("The recording changed.".into());
                    }
                    edit.check_open(&plan.project().folder, &recording)
                        .map_err(|e| e.to_string())?;
                    plan = Arc::new(plan.with_edit(edit));
                }
                let project = plan.project();
                if project.folder.parent() == Some(library.as_path())
                    && let Some(name) = project.folder.file_name().and_then(|n| n.to_str())
                {
                    crate::project::write(
                        &library.join(export::PENDING),
                        &(name, settings, &project.recording, &project.edit),
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok(plan)
            },
            settings,
            self.folder.clone(),
            self.cancel.clone(),
        )
        .map(Message::Exported)
    }
}

/// Whether two paths lead to one recording.
pub fn same_folder(one: &Path, other: &Path) -> bool {
    let whole = |path: &Path| path.canonicalize().ok();
    one == other || whole(one).is_some_and(|path| Some(path) == whole(other))
}

fn contents(file: PathBuf) -> iced::advanced::clipboard::Content {
    use iced::advanced::clipboard::{Content, Image};
    // A picture can go right into a message or a document.
    let picture = file.extension().is_some_and(|end| end == "png");
    match picture.then(|| image::open(&file).ok()).flatten() {
        Some(picture) => {
            let picture = picture.to_rgba8();
            let size = Size::new(picture.width(), picture.height());
            Content::Image(Image {
                rgba: picture.into_raw().into(),
                size,
            })
        }
        None => Content::Files(vec![file]),
    }
}

/// The buttons with a panel; the panel's name is the second one.
pub const RECORD: [&str; 2] = ["record", "record-panel"];
pub const EXPORT: [&str; 2] = ["export", "export-panel"];

fn focus_panel([button, panel]: [&'static str; 2], open: bool) -> Task<Message> {
    if open {
        operate(popover::focus_operation(Id::new(panel)))
    } else {
        iced::widget::operation::focus(Id::new(button))
    }
}

fn write_words() -> Task<Message> {
    let field = Id::new("text-words");
    iced::widget::operation::focus(field.clone()).chain(iced::widget::operation::select_all(field))
}

async fn show_in_files(
    file: &Path,
    token: Option<ActivationToken>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let file = std::fs::File::open(file)?;
    OpenDirectoryRequest::default()
        .activation_token(token)
        .send(&file)
        .await?
        .response()?;
    Ok(())
}

fn find_lenses() -> Task<Message> {
    Task::perform(record::lenses(), |lenses| {
        Message::Lenses(lenses.unwrap_or_else(|error| {
            eprintln!("no cameras: {error}");
            Vec::new()
        }))
    })
}

fn uri_to_path(raw: String) -> Option<PathBuf> {
    if raw.starts_with("file://") {
        gstreamer::glib::filename_from_uri(&raw)
            .ok()
            .map(|(path, _)| path)
    } else if !raw.is_empty() {
        Some(PathBuf::from(raw))
    } else {
        None
    }
}

fn name(key: &'static str) -> String {
    let now = jiff::Zoned::now().strftime("%-d %b %Y %H.%M").to_string();
    tr_with(key, &[("time", &now)])
}
