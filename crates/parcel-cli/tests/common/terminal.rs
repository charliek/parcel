//! A command run on a terminal of its own, with the test as the person at it.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};

const PATIENCE: Duration = Duration::from_secs(20);

pub struct Terminal {
    child: Child,
    keyboard: File,
    screen: Arc<Mutex<Vec<u8>>>,
    /// Held open, so that what was written last isn't thrown away when the
    /// command closes its own, as macOS does.
    _end: File,
}

impl Terminal {
    /// Start `cmd` with its stdin, stdout and stderr on a new terminal.
    pub fn run(cmd: &mut Command) -> Self {
        Self::start(cmd, None)
    }

    /// [`Terminal::run`], with stdout sent elsewhere (`parcel … > file`).
    pub fn run_with_stdout(cmd: &mut Command, stdout: File) -> Self {
        Self::start(cmd, Some(stdout))
    }

    fn start(cmd: &mut Command, stdout: Option<File>) -> Self {
        let keyboard = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&keyboard).unwrap();
        unlockpt(&keyboard).unwrap();
        let name = ptsname(&keyboard, Vec::new()).unwrap();
        let path = name.to_str().unwrap();
        // Never the terminal of the test run itself.
        let end = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NOCTTY.bits() as i32)
            .open(path)
            .unwrap();
        let handle = || Stdio::from(end.try_clone().unwrap());
        let stdout = stdout.map_or_else(handle, Stdio::from);
        cmd.stdin(handle()).stdout(stdout).stderr(handle());
        let child = cmd.spawn().expect("failed to run the parcel binary");

        let keyboard = File::from(keyboard);
        let screen = Arc::new(Mutex::new(Vec::new()));
        let (mut from, to) = (keyboard.try_clone().unwrap(), screen.clone());
        std::thread::spawn(move || {
            let mut chunk = [0; 1024];
            while let Ok(n @ 1..) = from.read(&mut chunk) {
                to.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        });
        Terminal {
            child,
            keyboard,
            screen,
            _end: end,
        }
    }

    pub fn screen(&self) -> String {
        String::from_utf8_lossy(&self.screen.lock().unwrap()).replace("\r\n", "\n")
    }

    /// Wait until `text` is on the screen, and return all that is.
    #[track_caller]
    pub fn wait_for(&self, text: &str) -> String {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let screen = self.screen();
            if screen.contains(text) {
                return screen;
            }
            assert!(Instant::now() < deadline, "no {text:?} on:\n{screen}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn type_line(&mut self, line: &str) {
        self.type_bytes(line.as_bytes());
    }

    /// [`Terminal::type_line`], for a line that is no text.
    pub fn type_bytes(&mut self, line: &[u8]) {
        self.keyboard.write_all(&[line, b"\n"].concat()).unwrap();
    }

    /// Ctrl-C, as the terminal would send it.
    pub fn interrupt(&self) {
        let pid = rustix::process::Pid::from_child(&self.child);
        rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
    }

    /// The exit code (`None` when a signal ended it), and the whole screen.
    #[track_caller]
    pub fn finish(mut self) -> (Option<i32>, String) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                // What it wrote last may still be on its way.
                std::thread::sleep(Duration::from_millis(100));
                return (status.code(), self.screen());
            }
            if Instant::now() > deadline {
                panic!("still running, with:\n{}", self.screen());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A test that fails leaves no command waiting for its answer.
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
