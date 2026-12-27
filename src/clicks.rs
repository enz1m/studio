//! Clicks and scrolls from the consented enzimOS recording session.

use recorder_protocol::enzui_recorder_v1::{self, EnzuiRecorderV1};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

/// One press or turn of the wheel, in pixels of the recorded picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Input {
    /// Nanoseconds of the monotonic clock.
    pub at: u64,
    pub place: [i32; 2],
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Press(u32),
    Scroll([f64; 2]),
}

/// Ends the sending when dropped.
pub struct Clicks {
    connection: Connection,
    recorder: EnzuiRecorderV1,
    handle: QueueHandle<State>,
    queue: Option<EventQueue<State>>,
}

impl std::fmt::Debug for Clicks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clicks")
    }
}

#[derive(Default)]
struct State {
    see: Option<Box<dyn Fn(Input) + Send>>,
    over: bool,
}

impl Clicks {
    /// Names the portal session of a recording that is about to be asked for;
    /// `None` on a desktop that offers no clicks.
    #[must_use]
    pub fn announce(session: &str) -> Option<Self> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
        let handle = queue.handle();
        let recorder: EnzuiRecorderV1 = globals.bind(&handle, 1..=1, ()).ok()?;
        recorder.announce(session.to_owned());
        // The desktop has to know the session before the portal asks about it.
        queue.roundtrip(&mut State::default()).ok()?;
        Some(Self {
            connection,
            recorder,
            handle,
            queue: Some(queue),
        })
    }

    /// Passes on what has been waiting and what follows.
    pub fn listen(&mut self, see: impl Fn(Input) + Send + 'static) {
        let Some(mut queue) = self.queue.take() else {
            return;
        };
        let mut state = State {
            see: Some(Box::new(see)),
            over: false,
        };
        std::thread::spawn(
            move || {
                while !state.over && queue.blocking_dispatch(&mut state).is_ok() {}
            },
        );
    }

    pub fn hold(&self, held: bool) {
        self.recorder.hold(held.into());
        let _ = self.connection.flush();
    }
}

impl Drop for Clicks {
    fn drop(&mut self) {
        self.recorder.destroy();
        // Its answer wakes the listening thread.
        self.connection.display().sync(&self.handle, ());
        let _ = self.connection.flush();
    }
}

impl Dispatch<EnzuiRecorderV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &EnzuiRecorderV1,
        event: enzui_recorder_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use enzui_recorder_v1::Event;
        let time = |high: u32, low: u32, nanos: u32| {
            ((u64::from(high) << 32) | u64::from(low)) * 1_000_000_000 + u64::from(nanos)
        };
        let input = match event {
            Event::Press {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                x,
                y,
                button,
            } => Input {
                at: time(tv_sec_hi, tv_sec_lo, tv_nsec),
                place: [x, y],
                action: Action::Press(button),
            },
            Event::Scroll {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                x,
                y,
                dx,
                dy,
            } => Input {
                at: time(tv_sec_hi, tv_sec_lo, tv_nsec),
                place: [x, y],
                action: Action::Scroll([dx, dy]),
            },
            _ => return,
        };
        if let Some(see) = &state.see {
            see(input);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.over = true;
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
