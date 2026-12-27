//! The app without a window, as the desktop starts it for agents.

use crate::app::{APP_ID, Message, Studio};
use crate::library;
use enzui_agent::center::background::Disposition;
use enzui_agent::center::task_host::{TaskHost, TaskHostError};
use enzui_agent_app::{
    AgentProcess, BackgroundApp, BackgroundExit, DEFAULT_IDLE_EXIT, claim_background,
    deadline_instant, disposition, run_background,
};
use iced::{Subscription, Task};
use std::sync::Arc;
use std::time::Instant;

struct Background(Studio);

/// Returns the app once somebody wants to see it, or nothing when it is done.
///
/// # Errors
///
/// Fails when the desktop's session cannot be reached.
pub fn run() -> Result<Option<Studio>, Box<dyn std::error::Error + Send + Sync>> {
    let Some(service) = claim_background(APP_ID)? else {
        return Ok(None);
    };
    let tasks = Arc::new(TaskHost::spawn().map_err(|error| error.to_string())?);
    let agent = AgentProcess::windowless(Some(service), tasks.clone());
    let (studio, boot) = Studio::windowless(agent, None, library::folder());
    let exit = run_background(Background(studio), boot, &tasks, DEFAULT_IDLE_EXIT)
        .map_err(|error| error.to_string())?;
    Ok(match exit {
        BackgroundExit::Present(Background(studio)) => Some(studio),
        BackgroundExit::Idle(Background(mut studio))
        | BackgroundExit::Exit(Background(mut studio)) => {
            studio.disconnect();
            None
        }
    })
}

impl BackgroundApp for Background {
    type Message = Message;

    fn update(&mut self, message: Message) -> Task<Message> {
        self.0.update(message)
    }

    fn subscription(&self) -> Subscription<Message> {
        self.0.agent_subscription()
    }

    fn disposition(&self) -> Disposition {
        let studio = &self.0;
        disposition(studio.center.as_ref(), &studio.agent, studio.jobs.busy())
    }

    fn wake_at(&self) -> Option<Instant> {
        self.0.center.as_ref().and_then(deadline_instant)
    }

    fn wake(&mut self) -> Task<Message> {
        self.0.expire();
        Task::none()
    }

    fn refused(&mut self, error: TaskHostError) -> Task<Message> {
        self.0.update(Message::Refused(error.to_string()))
    }
}
