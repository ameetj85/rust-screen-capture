//! Screen capture tool that runs as a Windows service.
//!
//! Services live in the isolated session 0 and can neither see the desktop nor
//! receive hotkeys, so one executable plays two roles:
//!   * `service` - started by Windows; keeps one agent alive per logged-on user
//!   * `agent`   - runs as the user on their desktop; owns the hotkey and the UI

mod agent;
mod bitmap;
mod install;
mod overlay;
mod preview;
mod service;
mod util;

use std::process::ExitCode;

pub const APP_NAME: &str = "Screen Capture";
pub const SERVICE_NAME: &str = "ScreenCapture";
pub const HOTKEY_TEXT: &str = "Ctrl+Alt+Shift+S";
/// Agent exit code meaning another program already owns the hotkey.
pub const EXIT_HOTKEY_TAKEN: u8 = 3;
/// Agent exit code meaning Windows refused something the agent cannot run without.
pub const EXIT_SETUP_FAILED: u8 = 4;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let result = match std::env::args().nth(1).as_deref() {
        Some("install") => install::install(),
        Some("uninstall") => install::uninstall(),
        Some("service") => service::run(),
        Some("agent") => return agent::run(),
        _ => {
            println!(
                "{APP_NAME} - press {HOTKEY_TEXT} to capture\n\n\
                 Usage: screen-capture <command>\n\n  \
                 install     Install or upgrade the service and start it (administrator)\n  \
                 uninstall   Stop and remove the service (administrator)\n  \
                 agent       Run in this session without installing anything"
            );
            return ExitCode::SUCCESS;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}
