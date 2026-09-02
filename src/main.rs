//! Emilio: a companion app for Diablo II: Resurrected.
//!
//! ```text
//! cargo run
//! cargo run -- "D:\somewhere\else"
//! ```
//!
//! The save directory and the hotkeys come from the settings file. That file is written with
//! sensible defaults the first time Emilio runs. An argument overrides the directory for one run
//! only, without touching the file.
//!
//! `main` prints an error itself instead of returning one. Returning an error would print its
//! Debug form, and a settings file that fails to parse would then print as a struct with the
//! whole file quoted inside it -- not useful to a player. A missing save directory is also
//! caught here, instead of left for `file::watch` to fail on, because fixing it means changing a
//! setting, and the player has to be told which one.

#![deny(unsafe_code)]

/// Talking to Windows, which is the only thing allowed to be unsafe.
#[allow(unsafe_code)]
pub mod compat;

pub mod errors;
pub mod gui;
pub mod hotkeys;
pub mod run;
pub mod settings;

use std::path::PathBuf;
use std::process::ExitCode;

use errors::{Error, Result};
use settings::Settings;

fn main() -> ExitCode {
    // Quiet unless asked. `RUST_LOG=debug` follows the decisions, `RUST_LOG=trace` adds every
    // write the game makes, and `RUST_LOG=emilio=debug,d2r=trace` mixes the two.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    match open() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("emilio: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Reads what the player has set, then hands over to the window.
fn open() -> Result<()> {
    let configured = settings::path()?;
    let mut settings = Settings::read_or_create(&configured)?;

    if let Some(directory) = std::env::args().nth(1) {
        settings.saves = PathBuf::from(directory);
    }

    if !settings.saves.is_dir() {
        return Err(Error::NoSaves {
            saves: settings.saves,
            settings: configured,
        });
    }

    gui::run(settings, configured)
}
