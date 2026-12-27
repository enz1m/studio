//! Last resort when the renderer panics during capture. Ordinary surface
//! loss is handled by iced without interrupting the recording.
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

static RESTART: Mutex<Option<Command>> = Mutex::new(None);
const INTERRUPTED: &str = "ENZIM_STUDIO_INTERRUPTED";

pub fn interrupted() -> Option<PathBuf> {
    std::env::var_os(INTERRUPTED).map(PathBuf::from)
}

pub fn install() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(message) = info.payload_as_str()
                && device_lost(message)
                && let Ok(mut restart) = RESTART.try_lock()
                && let Some(mut command) = restart.take()
            {
                // Replace the broken renderer, even for an aborting worker
                // panic. CLOEXEC releases the capture lock before library scan.
                let error = command.exec();
                eprintln!("Studio could not reopen after graphics loss: {error}");
            }
            previous(info);
        }));
    });
}

pub fn device_lost(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    text.contains("device lost")
        || text.contains("device is lost")
        || text.contains("devicelost")
        || text.contains("device was lost")
        || (text.contains("device::poll") && text.contains("lost"))
}

// Only a new recording arms a restart. A failing library cannot loop.
pub fn watch(library: &Path) {
    if let Ok(exe) = std::env::current_exe() {
        let mut command = Command::new(exe);
        command.arg("--library").arg(library).env(INTERRUPTED, "");
        *RESTART
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(command);
    }
}

pub fn recording(take: &Path) {
    if let Some(command) = RESTART
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        command.env(INTERRUPTED, take);
    }
}

pub fn clear() {
    *RESTART
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}
