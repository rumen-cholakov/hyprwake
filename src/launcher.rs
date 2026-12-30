//! Starting a program whose window has to be known before it opens.
//!
//! Hyprland places the window of a command it is given. Others only know a
//! window by the process that opens it, and by the time a program runs it is
//! too late to say where its window goes. So the compositor is asked to start
//! `hyprwake hold`, which says which process it is, waits until everything is
//! ready for its window, and then becomes the program.
//!
//! The compositor starts it, rather than hyprwake, so that programs belong to
//! the session and have its environment, not that of a terminal.

use std::io::{Error, ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const COMMAND: &str = "hold";

/// How long the compositor has to start a process.
const PATIENCE: Duration = Duration::from_secs(5);

/// Start a shell `command`. `ask` gives the compositor the argv to run, and
/// `prepare` is told the process that will become the program.
pub fn start<E: From<Error>>(
    command: &str,
    ask: impl FnOnce(&[String]) -> Result<(), E>,
    prepare: impl FnOnce(i32) -> Result<(), E>,
) -> Result<(), E> {
    let socket = Socket::new()?;
    let binary = std::env::current_exe()?.display().to_string();
    // What the kernel adds when a newer version was installed meanwhile.
    let binary = binary.trim_end_matches(" (deleted)").to_string();
    ask(&[binary, COMMAND.into(), socket.path.display().to_string()])?;
    let mut held = socket.accept(PATIENCE)?;
    let mut pid = [0; 4];
    held.read_exact(&mut pid)?;
    prepare(i32::from_ne_bytes(pid))?;
    held.write_all(command.as_bytes())?;
    Ok(())
}

struct Socket {
    listener: UnixListener,
    path: PathBuf,
}

impl Socket {
    fn new() -> std::io::Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| Error::other("XDG_RUNTIME_DIR is not set"))?;
        let path = dir.join(format!(
            "hyprwake-{}-{}.sock",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, path })
    }

    fn accept(&self, patience: Duration) -> std::io::Result<UnixStream> {
        let deadline = Instant::now() + patience;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    stream.set_read_timeout(Some(patience))?;
                    return Ok(stream);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    return Err(Error::new(
                        ErrorKind::TimedOut,
                        "the compositor did not start it",
                    ));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Wait at `socket` for what to run, and become it. Returns only if that
/// fails.
pub fn hold(socket: &Path) -> Error {
    match told(socket) {
        Ok(command) if command.is_empty() => Error::other("nothing to run"),
        Ok(command) => std::process::Command::new("/bin/sh")
            .args(["-c", &command])
            // Permission to take the focus, which a window put back on
            // another workspace should not use.
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .exec(),
        Err(e) => e,
    }
}

fn told(socket: &Path) -> std::io::Result<String> {
    let mut stream = UnixStream::connect(socket)?;
    stream.write_all(&(std::process::id() as i32).to_ne_bytes())?;
    let mut command = String::new();
    stream.read_to_string(&mut command)?;
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_process_says_who_it_is_and_is_told_what_to_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let socket = Socket {
            listener,
            path: path.clone(),
        };
        let held = std::thread::spawn(move || told(&path).unwrap());
        let mut stream = socket.accept(PATIENCE).unwrap();
        let mut pid = [0; 4];
        stream.read_exact(&mut pid).unwrap();
        assert_eq!(i32::from_ne_bytes(pid) as u32, std::process::id());
        stream.write_all(b"foot --title 'a b'").unwrap();
        drop(stream);
        assert_eq!(held.join().unwrap(), "foot --title 'a b'");
        let late = socket.accept(Duration::from_millis(3)).unwrap_err();
        assert_eq!(late.kind(), ErrorKind::TimedOut);
    }
}
