#![forbid(unsafe_code)]
use enzim_studio::{
    agent, app, background, export, i18n, library, pointer, project, record, scene, view,
};
use enzui_agent::center::installed::{BACKGROUND_FLAG, EXPORT_MANIFEST_FLAG};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn main() {
    i18n::from_environment().scope(run);
}

fn run() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        [BACKGROUND_FLAG] => background(),
        [EXPORT_MANIFEST_FLAG] => {
            let _ = enzui_agent_app::print_manifest(&agent::registry(), agent::metadata());
            Ok(())
        }
        ["export", folder, to, short, rate] => export(Path::new(folder), to.into(), short, rate),
        ["record", folder, seconds, sounds @ ..] => record(folder.into(), seconds, sounds),
        words => match open_words(words) {
            Some((dark, folder, project)) => window(dark, folder, project),
            None => Err("enzim-studio [--light|--dark] [--library FOLDER] [RECORDING]".into()),
        },
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

type Launch = (Option<bool>, PathBuf, Option<PathBuf>);

fn open_words(words: &[&str]) -> Option<Launch> {
    let (mut dark, mut folder, mut project) = (None, None, None);
    let mut words = words.iter();
    while let Some(word) = words.next() {
        match *word {
            "--light" => dark = Some(false),
            "--dark" => dark = Some(true),
            "--library" => folder = Some(PathBuf::from(words.next()?)),
            word if word.starts_with('-') => return None,
            word => project = Some(path_from_arg(word)),
        }
    }
    Some((dark, folder.unwrap_or_else(library::folder), project))
}

fn path_from_arg(word: &str) -> PathBuf {
    if word.starts_with("file://")
        && let Ok((path, _)) = gstreamer::glib::filename_from_uri(word)
    {
        return path;
    }
    PathBuf::from(word)
}

fn window(dark: Option<bool>, folder: PathBuf, project: Option<PathBuf>) -> Outcome {
    use enzui_agent_app::{AgentProcess, ApplicationIntent, DesktopClaim, claim_desktop};
    use enzui_widgets::single_instance::{InstanceStart, SingleInstance};
    let intent = match &project {
        Some(path) => {
            let uri = path
                .canonicalize()
                .ok()
                .and_then(|abs| gstreamer::glib::filename_to_uri(abs, None).ok())
                .map_or_else(
                    || path.to_string_lossy().into_owned(),
                    |uri| uri.to_string(),
                );
            ApplicationIntent::Open(vec![uri])
        }
        None => ApplicationIntent::Activate,
    };
    let service = match claim_desktop(app::APP_ID, intent.clone())? {
        DesktopClaim::Owner(service) => Some(service),
        DesktopClaim::Forwarded => return Ok(()),
        DesktopClaim::Independent => None,
    };
    let instance = if service.is_some() {
        None
    } else {
        match SingleInstance::start_with_intent(app::APP_ID, &intent) {
            InstanceStart::Forwarded => return Ok(()),
            InstanceStart::Owner(owner, _) => Some(owner),
        }
    };
    show(move || {
        app::Studio::new(
            instance,
            AgentProcess::desktop(service),
            dark,
            folder,
            project,
        )
    })
}

// Serves agents without a window until somebody wants to see one.
fn background() -> Outcome {
    if let Some(mut studio) = background::run()? {
        show(move || {
            let task = studio.present();
            (studio, task)
        })?;
    }
    Ok(())
}

fn show(boot: impl FnOnce() -> (app::Studio, iced::Task<app::Message>) + 'static) -> Outcome {
    use enzui_widgets::app_setup::{AppServices, run_with_services};
    let boot = std::cell::RefCell::new(Some(boot));
    run_with_services(
        iced::daemon(
            move || (boot.borrow_mut().take().expect("started once"))(),
            app::Studio::update,
            view::root,
        )
        .title(app::Studio::window_title)
        .theme(app::Studio::theme)
        .subscription(app::Studio::subscription),
        AppServices::default().localizer(i18n::from_environment()),
    )?;
    Ok(())
}

type Outcome = Result<(), Box<dyn std::error::Error + Send + Sync>>;

// Records without a window, for scripts.
fn record(library: PathBuf, seconds: &str, sounds: &[&str]) -> Outcome {
    let seconds: f64 = seconds.parse()?;
    let choice = record::Choice {
        microphone: sounds.contains(&"microphone"),
        sound: sounds.contains(&"sound"),
        camera: sounds.contains(&"camera"),
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        record::encoders()?;
        let Some(source) = record::ask(&choice).await? else {
            println!("declined");
            return Ok(());
        };
        let recorder = record::start(source, &choice, library, "Test".into(), 1.).await?;
        eprintln!("Recording. Press Ctrl+C to stop and save.");
        let interrupt = tokio::signal::ctrl_c();
        tokio::pin!(interrupt);
        let mut status = record::Status::default();
        while !status.ended && status.length < seconds {
            tokio::select! {
                result = &mut interrupt => { result?; break; }
                () = tokio::time::sleep(std::time::Duration::from_millis(50)) => (),
            }
            status = recorder.status(status);
        }
        let folder = recorder.finish().await?;
        println!("{} {status:?}", folder.display());
        Ok(())
    })
}

fn export(folder: &Path, to: PathBuf, short: &str, rate: &str) -> Outcome {
    if to.symlink_metadata().is_ok() {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
    }
    let project = project::Project::open(folder)?;
    let track = pointer::Track::of(&project);
    let plan = scene::Plan::new(project, track);
    let settings = export::Settings {
        original: short == "1080" && rate == "60",
        short: short.parse()?,
        rate: rate.parse()?,
        format: match to.extension().and_then(|end| end.to_str()) {
            Some("mov") => export::Format::ProRes,
            Some("gif") => export::Format::Gif,
            Some("webm") => export::Format::WebM,
            _ => export::Format::Mp4,
        },
        captions: false,
    };
    let started = std::time::Instant::now();
    let report = export::run(&plan, settings, &to, &AtomicBool::new(false), &mut |_| {})?;
    println!("{report:?} in {:.1} s", started.elapsed().as_secs_f32());
    Ok(())
}
