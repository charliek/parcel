//! Ctrl-C while signing in: `stridelabs-login` listens, and this says how.

use anyhow::{Context, Result};
pub use stridelabs_login::cli::ctrl_c;
use stridelabs_login::cli::listen_for_ctrl_c;

use crate::error::EXIT_INTERRUPTED;

/// Begin to listen, if nothing has yet. Call it before telling the person of
/// something that Ctrl-C is to stop.
pub fn listen() -> Result<()> {
    let note = "note: finishing first, so that no sign-in is left behind; Ctrl-C again ends \
                this at once";
    listen_for_ctrl_c(note, EXIT_INTERRUPTED.into()).context("listening for Ctrl-C")
}
