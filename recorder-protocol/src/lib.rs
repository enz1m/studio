//! The desktop's interface for the clicks and scrolls of our own recordings.
#![allow(
    clippy::all,
    clippy::pedantic,
    dead_code,
    missing_debug_implementations,
    non_camel_case_types,
    non_upper_case_globals,
    unused
)]

use wayland_client;
use wayland_client::protocol::*;

pub mod __interfaces {
    use wayland_client::protocol::__interfaces::*;
    wayland_scanner::generate_interfaces!("./protocols/enzui-recorder-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("./protocols/enzui-recorder-v1.xml");
