//! niri's socket: a line of JSON each way.

use crate::compositor::{CompositorError, Events, Happening};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

pub fn socket() -> Option<PathBuf> {
    std::env::var_os("NIRI_SOCKET")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn connect() -> Result<UnixStream, CompositorError> {
    let path = socket().ok_or(CompositorError::NotRunning(
        "no niri to talk to: NIRI_SOCKET is not set (is this terminal inside a niri session?)",
    ))?;
    let stream = UnixStream::connect(&path).map_err(|source| CompositorError::Unreachable {
        name: "niri",
        path: path.display().to_string(),
        source,
    })?;
    stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
    stream.set_write_timeout(Some(REPLY_TIMEOUT))?;
    Ok(stream)
}

#[derive(Deserialize)]
enum Reply {
    Ok(Value),
    Err(String),
}

fn send(request: &Value) -> Result<Value, CompositorError> {
    let mut stream = connect()?;
    stream.write_all(format!("{request}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    match serde_json::from_str(&line)? {
        Reply::Ok(answer) => Ok(answer),
        Reply::Err(why) => Err(CompositorError::DispatchRejected(format!(
            "{why} :: {request}"
        ))),
    }
}

/// Ask for something by its name, which the answer is wrapped in.
pub fn ask<T: for<'de> Deserialize<'de>>(what: &str) -> Result<T, CompositorError> {
    let mut answer = send(&json!(what))?;
    Ok(serde_json::from_value(answer[what].take())?)
}

/// Ask for an action. It says that it was understood, never whether there
/// was anything to do it to.
pub fn act(action: &str, arguments: Value) -> Result<(), CompositorError> {
    send(&json!({ "Action": { action: arguments } })).map(|_| ())
}

// ── Events ─────────────────────────────────────────────────────────────────

pub fn follow() -> std::io::Result<Box<dyn Events>> {
    let mut stream = connect().map_err(std::io::Error::other)?;
    stream.write_all(b"\"EventStream\"\n")?;
    Ok(Box::new(Lines {
        stream,
        got: Vec::new(),
        windows: HashMap::new(),
    }))
}

/// What of a window matters to a snapshot. An event about it also comes with
/// every new title.
#[derive(Debug, PartialEq, Deserialize)]
struct Placed {
    id: u64,
    app_id: Option<String>,
    workspace_id: Option<u64>,
    is_floating: bool,
}

struct Lines<S> {
    stream: S,
    /// What has arrived of the next line.
    got: Vec<u8>,
    windows: HashMap<u64, Placed>,
}

impl<S: Read> Lines<S> {
    fn meaning(&mut self, line: &[u8]) -> Happening {
        let Ok(Value::Object(event)) = serde_json::from_slice(line) else {
            return Happening::Nothing;
        };
        let Some((name, mut body)) = event.into_iter().next() else {
            return Happening::Nothing;
        };
        match name.as_str() {
            "WindowOpenedOrChanged" => {
                let Ok(now) = serde_json::from_value::<Placed>(body["window"].take()) else {
                    return Happening::Nothing;
                };
                if self.windows.get(&now.id) == Some(&now) {
                    return Happening::Nothing;
                }
                self.windows.insert(now.id, now);
                Happening::Layout
            }
            "WindowClosed" => {
                self.windows
                    .remove(&body["id"].as_u64().unwrap_or_default());
                Happening::Layout
            }
            "WindowsChanged" | "WindowLayoutsChanged" | "WorkspacesChanged" => Happening::Layout,
            // Focus, urgency, keyboard layouts, casts.
            _ => Happening::Nothing,
        }
    }

    /// The next line if all of it is here.
    fn whole(&mut self) -> Option<Happening> {
        let end = self.got.iter().position(|b| *b == b'\n')?;
        let line: Vec<u8> = self.got.drain(..=end).collect();
        Some(self.meaning(&line))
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

impl Events for Lines<UnixStream> {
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

    fn follow(text: &str) -> Vec<Happening> {
        let mut lines = Lines {
            stream: text.as_bytes(),
            got: Vec::new(),
            windows: HashMap::new(),
        };
        let mut out = Vec::new();
        loop {
            match lines.advance().unwrap() {
                Happening::Gone => return out,
                what => out.push(what),
            }
        }
    }

    #[test]
    fn a_new_title_is_no_change_and_a_move_is() {
        let window = |title: &str, workspace: u32| {
            format!(
                r#"{{"WindowOpenedOrChanged":{{"window":{{"id":2,"title":"{title}","app_id":"foot",
                "pid":7,"workspace_id":{workspace},"is_floating":false}}}}}}"#
            )
            .replace('\n', "")
        };
        let text = [
            r#"{"Ok":"Handled"}"#.to_string(),
            window("a", 1),
            window("b", 1),
            window("b", 2),
            r#"{"WindowFocusChanged":{"id":2}}"#.into(),
            r#"{"WindowLayoutsChanged":{"changes":[]}}"#.into(),
            r#"{"WindowClosed":{"id":2}}"#.into(),
            String::new(),
        ];
        use Happening::{Layout, Nothing};
        assert_eq!(
            follow(&text.join("\n")),
            [Nothing, Layout, Nothing, Layout, Nothing, Layout, Layout]
        );
    }
}
