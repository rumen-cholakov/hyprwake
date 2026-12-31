//! Sway's socket: `i3-ipc`, a length, a type, and JSON.

use crate::compositor::{CompositorError, Events, Happening};
use serde::Deserialize;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub const RUN_COMMAND: u32 = 0;
const SUBSCRIBE: u32 = 2;
pub const GET_OUTPUTS: u32 = 3;
pub const GET_TREE: u32 = 4;
pub const GET_VERSION: u32 = 7;

const MAGIC: &[u8; 6] = b"i3-ipc";
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

pub fn socket() -> Option<PathBuf> {
    std::env::var_os("SWAYSOCK")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn connect() -> Result<UnixStream, CompositorError> {
    let path = socket().ok_or(CompositorError::NotRunning(
        "no sway to talk to: SWAYSOCK is not set (is this terminal inside a sway session?)",
    ))?;
    let stream = UnixStream::connect(&path).map_err(|source| CompositorError::Unreachable {
        name: "sway",
        path: path.display().to_string(),
        source,
    })?;
    stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
    stream.set_write_timeout(Some(REPLY_TIMEOUT))?;
    Ok(stream)
}

fn send(stream: &mut impl Write, kind: u32, payload: &str) -> std::io::Result<()> {
    let mut message = Vec::with_capacity(14 + payload.len());
    message.extend(MAGIC);
    message.extend((payload.len() as u32).to_ne_bytes());
    message.extend(kind.to_ne_bytes());
    message.extend(payload.as_bytes());
    stream.write_all(&message)
}

/// The type and length of the message a header announces.
fn header(bytes: &[u8; 14]) -> Option<(u32, usize)> {
    let word = |at: usize| u32::from_ne_bytes([0, 1, 2, 3].map(|i| bytes[at + i]));
    (bytes[..6] == *MAGIC).then(|| (word(10), word(6) as usize))
}

pub fn ask<T: for<'de> Deserialize<'de>>(kind: u32, payload: &str) -> Result<T, CompositorError> {
    let mut stream = connect()?;
    send(&mut stream, kind, payload)?;
    let mut start = [0; 14];
    stream.read_exact(&mut start)?;
    let (_, length) =
        header(&start).ok_or_else(|| CompositorError::Failed("not a sway socket".into()))?;
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

#[derive(Deserialize)]
struct Outcome {
    success: bool,
    #[serde(default)]
    error: String,
}

/// Run commands, separated by `;`, in one go.
pub fn run(commands: &str) -> Result<(), CompositorError> {
    let outcomes: Vec<Outcome> = ask(RUN_COMMAND, commands)?;
    match outcomes.into_iter().find(|o| !o.success) {
        Some(bad) => Err(CompositorError::DispatchRejected(format!(
            "{} :: {commands}",
            bad.error
        ))),
        None => Ok(()),
    }
}

// ── Events ─────────────────────────────────────────────────────────────────

const WORKSPACE: u32 = 0x8000_0000;
const OUTPUT: u32 = 0x8000_0001;
const WINDOW: u32 = 0x8000_0003;
const SHUTDOWN: u32 = 0x8000_0006;

pub fn subscribe() -> std::io::Result<Box<dyn Events>> {
    let mut stream = connect().map_err(std::io::Error::other)?;
    let wanted = r#"["window","workspace","output","shutdown"]"#;
    send(&mut stream, SUBSCRIBE, wanted)?;
    Ok(Box::new(Messages {
        stream,
        got: Vec::new(),
    }))
}

struct Messages<S> {
    stream: S,
    /// What has arrived of the next message: a timeout can fall inside one.
    got: Vec<u8>,
}

fn meaning(kind: u32, body: &[u8]) -> Happening {
    #[derive(Deserialize)]
    struct Change {
        #[serde(default)]
        change: String,
    }
    let change = serde_json::from_slice::<Change>(body).map_or(String::new(), |c| c.change);
    match (kind, change.as_str()) {
        // Focus, titles and urgency change nothing worth saving.
        (WINDOW, "new" | "close" | "move" | "floating" | "fullscreen_mode") => Happening::Layout,
        (WORKSPACE, "move" | "rename") => Happening::Layout,
        (OUTPUT, _) => Happening::Outputs,
        (SHUTDOWN, _) => Happening::Ending,
        _ => Happening::Nothing,
    }
}

impl<S: Read> Messages<S> {
    /// The next message if all of it is here.
    fn whole(&mut self) -> Option<Happening> {
        let (kind, length) = header(self.got.first_chunk::<14>()?)?;
        let body = self.got.get(14..14 + length)?;
        let what = meaning(kind, body);
        self.got.drain(..14 + length);
        Some(what)
    }

    fn advance(&mut self) -> std::io::Result<Happening> {
        if let Some(what) = self.whole() {
            return Ok(what);
        }
        let mut buffer = [0; 8192];
        match self.stream.read(&mut buffer) {
            Ok(0) => Ok(Happening::Gone),
            Ok(n) => {
                self.got.extend(&buffer[..n]);
                Ok(self.whole().unwrap_or(Happening::Nothing))
            }
            Err(e) if crate::compositor::timed_out(&e) => Ok(Happening::Nothing),
            Err(e) => Err(e),
        }
    }
}

impl Events for Messages<UnixStream> {
    fn next(&mut self, wait: Option<Duration>) -> std::io::Result<Happening> {
        // Zero would mean "no timeout" to the kernel, hence the floor.
        let wait = wait.map(|w| w.max(Duration::from_millis(1)));
        self.stream.set_read_timeout(wait)?;
        self.advance()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u32, body: &str) -> Vec<u8> {
        let mut out = Vec::new();
        send(&mut out, kind, body).unwrap();
        out
    }

    #[test]
    fn messages_are_read_whole_however_they_arrive() {
        struct Pieces(Vec<Vec<u8>>);
        impl Read for Pieces {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let piece = self.0.remove(0);
                out[..piece.len()].copy_from_slice(&piece);
                Ok(piece.len())
            }
        }
        let mut bytes = message(SUBSCRIBE, r#"{"success":true}"#);
        bytes.extend(message(WINDOW, r#"{"change":"new"}"#));
        bytes.extend(message(WINDOW, r#"{"change":"title"}"#));
        bytes.extend(message(OUTPUT, r#"{"change":"unspecified"}"#));
        let (one, two) = bytes.split_at(40);
        let mut events = Messages {
            stream: Pieces(vec![one.to_vec(), two.to_vec()]),
            got: vec![],
        };
        let mut seen = Vec::new();
        loop {
            match events.advance().unwrap() {
                Happening::Gone => break,
                what => seen.push(what),
            }
        }
        use Happening::{Layout, Nothing, Outputs};
        assert_eq!(seen, [Nothing, Layout, Nothing, Outputs]);
        let end = meaning(SHUTDOWN, br#"{"change":"exit"}"#);
        assert_eq!(end, Happening::Ending);
    }
}
