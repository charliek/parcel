//! Ctrl-C while signing in, where to end at once could leave a sign-in at the
//! provider that nobody holds and nobody was told of.
//!
//! Until something here listens, the key ends the command by itself, as it does
//! any program that wasn't told to ignore it. From then on it no longer does, for the rest of the process:
//! nothing gives a signal back. So that no later step is deaf to it, the first
//! press is kept until something asks for it, now or later, and once that has
//! had a moment, another press ends the command at once.

use std::future::{pending, poll_fn, Future};
use std::io::{stderr, IsTerminal, Write};
use std::pin::pin;
use std::sync::{mpsc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::watch;

use crate::error::EXIT_INTERRUPTED;

/// How long the first press has to end the command before another one does, as
/// near as the two are heard. It also takes in a second one that nobody pressed: whoever started us may pass
/// on the signal that the terminal has sent us already.
const MOMENT: Duration = Duration::from_secs(1);

/// Begin to listen, if nothing has yet. Call it before telling the person of
/// something that Ctrl-C is to stop.
pub fn listen() {
    listening();
}

/// Ready once the person has pressed Ctrl-C, also if that was before this was
/// called. Never, if we were started deaf to it.
pub async fn ctrl_c() {
    let mut key = listening().subscribe();
    if key.wait_for(|pressed| *pressed).await.is_err() {
        pending().await
    }
}

/// Whether the key was pressed. The first call begins to listen for it.
fn listening() -> &'static watch::Sender<bool> {
    static PRESSED: OnceLock<watch::Sender<bool>> = OnceLock::new();
    PRESSED.get_or_init(|| {
        let pressed = watch::Sender::new(false);
        // To listen would undo that it is ignored.
        if !is_ignored() {
            let (ready, is_ready) = mpsc::channel();
            let pressed = pressed.clone();
            // An error, of either, means that it can't, and the key still ends
            // the command.
            let hears = std::thread::Builder::new().spawn(move || hear(&pressed, &ready));
            let _ = hears.map(|_| is_ready.recv());
        }
        pressed
    })
}

/// Whether we were started with the key's signal ignored, as a script does with
/// what it runs in the background (`&`): a Ctrl-C is then not meant for us.
#[cfg(unix)]
fn is_ignored() -> bool {
    // SAFETY: without a new action this only fills in the one there is.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGINT, std::ptr::null(), &mut action) == 0
            && action.sa_sigaction == libc::SIG_IGN
    }
}

#[cfg(not(unix))]
fn is_ignored() -> bool {
    false
}

#[cfg(unix)]
fn key() -> std::io::Result<tokio::signal::unix::Signal> {
    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
}

#[cfg(windows)]
fn key() -> std::io::Result<tokio::signal::windows::CtrlC> {
    tokio::signal::windows::ctrl_c()
}

/// On a thread of its own: the runtime of `sign_in.rs` stands still between two
/// calls.
fn hear(pressed: &watch::Sender<bool>, ready: &mpsc::Sender<()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else { return };
    runtime.block_on(async {
        let Ok(mut key) = key() else { return };
        let _ = ready.send(());
        if key.recv().await.is_none() {
            return;
        }
        if stderr().is_terminal() {
            // The terminal has shown `^C` where the cursor was.
            write_aside("\n");
        }
        pressed.send_replace(true);
        let note = || {
            write_aside(
                "note: finishing first, so that no sign-in is left behind; Ctrl-C again ends \
                 this at once\n",
            );
        };
        if another_press(|cx| key.poll_recv(cx), note).await {
            std::process::exit(EXIT_INTERRUPTED.into());
        }
    });
}

/// Ready when the key is pressed again, once the first press has had its moment;
/// `note` is called in between.
async fn another_press(
    mut key: impl FnMut(&mut Context) -> Poll<Option<()>>,
    note: impl FnOnce(),
) -> bool {
    let mut moment = pin!(tokio::time::sleep(MOMENT));
    poll_fn(|cx| {
        while key(cx) == Poll::Ready(Some(())) {}
        moment.as_mut().poll(cx)
    })
    .await;
    note();
    poll_fn(key).await.is_some()
}

/// Write to stderr, and wait for that only as long as nobody notices: a terminal
/// that has stalled must not keep the key from being heard.
fn write_aside(text: &'static str) {
    let (done, is_done) = mpsc::channel();
    let writes = std::thread::Builder::new().spawn(move || {
        // Not `eprint!`, which panics when the terminal has gone.
        let _ = stderr().write_all(text.as_bytes());
        let _ = done.send(());
    });
    let _ = writes.map(|_| is_done.recv_timeout(Duration::from_millis(100)));
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use tokio::time::{sleep, Instant};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_second_press_counts_once_the_first_has_had_its_moment() {
        let (press, mut presses) = tokio::sync::mpsc::unbounded_channel();
        let (start, noted) = (Instant::now(), Cell::new(None));
        let note = || noted.set(Some(start.elapsed()));
        let person = async {
            press.send(()).unwrap();
            sleep(MOMENT / 2).await;
            press.send(()).unwrap();
            sleep(MOMENT).await;
            assert_eq!(noted.get().map(|at| at.as_secs()), Some(1));
            press.send(()).unwrap();
        };
        let ended = async {
            let ended = another_press(|cx| presses.poll_recv(cx), note).await;
            (ended, start.elapsed() >= MOMENT * 3 / 2)
        };
        assert_eq!(tokio::join!(ended, person).0, (true, true));
    }
}
