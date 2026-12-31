//! Talking to Hyprland: its request socket, its JSON, its dispatchers.
//!
//! This is the only module that knows how an [`Action`] is spelled for
//! Hyprland. Requests go over the compositor's own socket rather than through
//! the `hyprctl` binary, which does the same thing after a fork, an exec and
//! a dynamic link: measured on 0.56.2, one query takes 0.3 ms instead of 11,
//! and the eight settings layout inference reads take 0.2 ms instead of 92.
//! A restore polls while windows map, and the watcher saves on every change,
//! so both feel it.

mod arrange;
mod checks;
mod events;
pub mod options;

use crate::compositor::{Action, Compositor, CompositorError, Events, Float, Output, Window};
use crate::config::Config;
use crate::doctor::Check;
use crate::layout::{LayoutOptions, Tiling};
use crate::lua::{lua_long_str, lua_str};
use crate::workspace::WorkspaceRef;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

// ── What only Hyprland has ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HyprWorkspace {
    #[serde(flatten)]
    pub workspace: WorkspaceRef,
    /// The layout it is tiled with, which can be another than
    /// `general:layout`. Empty before Hyprland 0.54.
    #[serde(default, rename = "tiledLayout")]
    pub tiled_layout: String,
}

/// The ways to ask Hyprland something, which a test double can answer too.
pub trait Wire {
    /// The workspaces there are, or none where that cannot be asked.
    fn workspaces(&self) -> Vec<HyprWorkspace> {
        Vec::new()
    }
    /// Send one dispatcher call, verbatim.
    fn dispatch(&self, call: &str) -> Result<(), CompositorError>;
    /// Run a script inside the compositor, all in one go.
    fn eval(&self, script: &str) -> Result<(), CompositorError> {
        self.dispatch(script)
    }
    /// One configuration value, as `hyprctl -j getoption` reports it
    /// (`{"int": 5}`, `{"css": "5 5 5 5"}`, `{"str": "dwindle"}`, …), or
    /// `None` when it cannot be read.
    fn get_option(&self, _name: &str) -> Option<serde_json::Value> {
        None
    }
    /// Several values at once, in order; one round trip where that can be
    /// managed.
    fn get_options(&self, names: &[&str]) -> Vec<Option<serde_json::Value>> {
        names.iter().map(|n| self.get_option(n)).collect()
    }
}

fn perform(wire: &dyn Wire, action: &Action) -> Result<(), CompositorError> {
    match action {
        Action::Group { .. } | Action::Arrange { .. } => {
            let done = wire.eval(&call(action));
            if done.is_err() {
                let _ = wire.eval(arrange::RECOVER);
            }
            done
        }
        _ => wire.dispatch(&call(action)),
    }
}

// ── Dispatcher syntax ──────────────────────────────────────────────────────

/// How Hyprland's Lua dispatchers spell an [`Action`], or the script that
/// carries it out.
pub fn call(action: &Action) -> String {
    let window = |address: &str| lua_str(&format!("address:{address}"));
    match action {
        Action::Launch {
            command,
            workspace,
            float,
            pinned,
            mark,
        } => {
            let mut rules = vec![format!(
                "workspace = {}",
                lua_str(&format!("{workspace} silent"))
            )];
            if let Some(Float {
                geometry,
                on_monitor: [x, y],
            }) = float
            {
                // A rule counts from the monitor its workspace is on, and
                // the window keeps its place on it when that changes.
                let [w, h] = geometry.size;
                rules.push(format!(
                    "float = true, move = {{{x}, {y}}}, size = {{{w}, {h}}}"
                ));
            }
            if *pinned {
                rules.push("pin = true".to_string());
            }
            if let Some(mark) = mark {
                rules.push(format!("tag = {}", lua_str(&format!("+{mark}"))));
            }
            format!(
                "hl.dsp.exec_cmd({}, {{ {} }})",
                lua_long_str(command),
                rules.join(", ")
            )
        }
        // Hyprland adds the `*` to a tag that a rule gave.
        Action::Unmark { window: w, mark } => format!(
            "hl.dsp.window.tag({{ tag = {}, window = {} }})",
            lua_str(&format!("-{mark}*")),
            window(w)
        ),
        Action::SendToWorkspace {
            window: w,
            workspace,
        } => format!(
            "hl.dsp.window.move({{ workspace = {}, follow = false, window = {} }})",
            lua_str(workspace),
            window(w)
        ),
        Action::Float { window: w } => format!(
            "hl.dsp.window.float({{ action = 'on', window = {} }})",
            window(w)
        ),
        Action::Tile { window: w } => format!(
            "hl.dsp.window.float({{ action = 'off', window = {} }})",
            window(w)
        ),
        Action::Resize { window: w, size } => format!(
            "hl.dsp.window.resize({{ x = {}, y = {}, window = {} }})",
            size[0],
            size[1],
            window(w)
        ),
        // `relative = false` pins the coordinates as absolute rather than as
        // an offset from wherever the window currently sits.
        Action::MoveTo { window: w, at } => format!(
            "hl.dsp.window.move({{ x = {}, y = {}, relative = false, window = {} }})",
            at[0],
            at[1],
            window(w)
        ),
        Action::Pin { window: w } => format!(
            "hl.dsp.window.pin({{ action = 'on', window = {} }})",
            window(w)
        ),
        Action::Fullscreen {
            window: w,
            maximized,
        } => format!(
            "hl.dsp.window.fullscreen({{ mode = '{}', action = 'set', window = {} }})",
            if *maximized {
                "maximized"
            } else {
                "fullscreen"
            },
            window(w)
        ),
        Action::Close { window: w } => {
            format!("hl.dsp.window.close({{ window = {} }})", window(w))
        }
        Action::WorkspaceToMonitor { workspace, monitor } => format!(
            "hl.dsp.workspace.move({{ workspace = {}, monitor = {} }})",
            lua_str(workspace),
            lua_str(monitor)
        ),
        Action::FocusMonitor(name) => {
            format!("hl.dsp.focus({{ monitor = {} }})", lua_str(name))
        }
        Action::FocusWorkspace(selector) => {
            format!("hl.dsp.focus({{ workspace = {} }})", lua_str(selector))
        }
        Action::FocusWindow(w) => format!("hl.dsp.focus({{ window = {} }})", window(w)),
        Action::Group { tabs, shown } => arrange::group(tabs, *shown),
        Action::Arrange {
            workspace,
            windows,
            carefully,
        } => arrange::workspace(workspace, windows, *carefully),
    }
}

// ── Real implementation ────────────────────────────────────────────────────

/// Which running Hyprland this process belongs to.
pub fn instance() -> Option<String> {
    std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .filter(|s| !s.is_empty())
}

/// One of the running compositor's sockets: `.socket.sock` answers requests,
/// `.socket2.sock` publishes events.
pub fn socket_path(name: &str) -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    Some(runtime.join("hypr").join(instance()?).join(name))
}

/// A wedged compositor must not wedge a save, let alone the watcher.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Hyprland reads a request in pieces of this many bytes and takes a short
/// piece as the end, so a request that is an exact multiple of it is waited
/// on forever (measured on 0.56.2; `hyprctl` hangs the same way).
const REQUEST_CHUNK: usize = 1023;

/// Send one request and read the reply to its end.
fn ask(path: &Path, request: &str) -> Result<Vec<u8>, CompositorError> {
    let unreachable = |source| CompositorError::Unreachable {
        name: "Hyprland",
        path: path.display().to_string(),
        source,
    };
    let mut stream = UnixStream::connect(path).map_err(unreachable)?;
    stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
    stream.set_write_timeout(Some(REPLY_TIMEOUT))?;
    stream.write_all(padded(request).as_bytes())?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).map_err(unreachable)?;
    Ok(reply)
}

/// `request`, never a multiple of [`REQUEST_CHUNK`] long.
fn padded(request: &str) -> std::borrow::Cow<'_, str> {
    if !request.is_empty() && request.len().is_multiple_of(REQUEST_CHUNK) {
        format!("{request} ").into()
    } else {
        request.into()
    }
}

/// The replies to a batch of `count` requests, or `None` when they cannot be
/// told apart.
fn split_batch(reply: &str, count: usize) -> Option<Vec<&str>> {
    let parts: Vec<&str> = reply.trim_end().split("\n\n\n").collect();
    (parts.len() == count).then_some(parts)
}

/// What a script's error says. Hyprland puts the script itself before it.
fn message(error: &str) -> String {
    let said = error.rfind("\"]:").map_or(error, |at| &error[at + 3..]);
    let line = said.lines().next().unwrap_or_default();
    line.chars().take(300).collect()
}

pub struct Hyprland;

impl Hyprland {
    fn request(&self, request: &str) -> Result<Vec<u8>, CompositorError> {
        ask(
            &socket_path(".socket.sock").ok_or(CompositorError::NotRunning(
                "no Hyprland to talk to: HYPRLAND_INSTANCE_SIGNATURE is not set (is this \
                 terminal inside a Hyprland session?)",
            ))?,
            request,
        )
    }

    fn json<T: for<'de> Deserialize<'de>>(&self, what: &str) -> Result<T, CompositorError> {
        Ok(serde_json::from_slice(
            &self.request(&format!("j/{what}"))?,
        )?)
    }
}

impl Wire for Hyprland {
    fn workspaces(&self) -> Vec<HyprWorkspace> {
        self.json("workspaces").unwrap_or_default()
    }

    fn eval(&self, script: &str) -> Result<(), CompositorError> {
        let reply = self.request(&format!("/eval {script}"))?;
        let reply = String::from_utf8_lossy(&reply).trim().to_string();
        match reply.strip_prefix("error: ") {
            None if reply == "ok" => Ok(()),
            why => Err(CompositorError::Failed(message(why.unwrap_or(&reply)))),
        }
    }

    fn dispatch(&self, call: &str) -> Result<(), CompositorError> {
        let reply = self.request(&format!("/dispatch {call}"))?;
        // The verdict is the payload: "ok", or an "error:"/"warning:" line.
        let payload = String::from_utf8_lossy(&reply).trim().to_string();
        if !payload.to_lowercase().starts_with("ok") {
            return Err(CompositorError::DispatchRejected(format!(
                "{payload} :: {call}"
            )));
        }
        Ok(())
    }

    fn get_option(&self, name: &str) -> Option<serde_json::Value> {
        self.json(&format!("getoption {name}")).ok()
    }

    fn get_options(&self, names: &[&str]) -> Vec<Option<serde_json::Value>> {
        let batch: Vec<String> = names.iter().map(|n| format!("j/getoption {n}")).collect();
        let reply = self
            .request(&format!("[[BATCH]]{}", batch.join(";")))
            .unwrap_or_default();
        let reply = String::from_utf8_lossy(&reply);
        match split_batch(&reply, names.len()) {
            Some(parts) => parts
                .into_iter()
                .map(|p| serde_json::from_str(p).ok())
                .collect(),
            None => names.iter().map(|n| self.get_option(n)).collect(),
        }
    }
}

impl Compositor for Hyprland {
    fn name(&self) -> &'static str {
        "Hyprland"
    }

    fn version(&self) -> Result<String, CompositorError> {
        // "Hyprland 0.56.2 built from branch ..."
        let reply = self.request("/version")?;
        Ok(String::from_utf8_lossy(&reply)
            .split_whitespace()
            .nth(1)
            .unwrap_or("unknown")
            .to_string())
    }

    fn instance(&self) -> Option<String> {
        instance()
    }

    fn after_a_crash(&self) -> bool {
        // `start-hyprland` watches over it, and starts it again like this.
        socket_path("hyprland.lock")
            .and_then(|lock| std::fs::read_to_string(lock).ok())
            .and_then(|lock| lock.lines().next()?.trim().parse::<i32>().ok())
            .and_then(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok())
            .is_some_and(|argv| argv.split(|b| *b == 0).any(|arg| arg == b"--safe-mode"))
    }

    fn windows(&self) -> Result<Vec<Window>, CompositorError> {
        self.json("clients")
    }

    fn outputs(&self) -> Result<Vec<Output>, CompositorError> {
        self.json("monitors")
    }

    fn tiling(&self) -> Tiling {
        let version = self.version().unwrap_or_default();
        Tiling::Inferred(LayoutOptions {
            scrolling_edge_gaps: checks::at_least(&version, (0, 57)),
            ..options::read(self)
        })
    }

    fn perform(&self, action: &Action) -> Result<(), CompositorError> {
        perform(self, action)
    }

    fn spell(&self, action: &Action) -> String {
        call(action)
    }

    fn command(&self) -> &'static str {
        "hyprctl dispatch"
    }

    fn events(&self) -> std::io::Result<Box<dyn Events>> {
        events::connect()
    }

    fn explain(&self, error: &CompositorError) -> Option<&'static str> {
        // Every restore call is a Lua dispatcher. A Hyprland on a legacy
        // hyprland.conf rejects all of them.
        error.to_string().contains("Invalid dispatcher").then_some(
            "this Hyprland is not running the Lua config manager, which every restore call \
             needs: Hyprland 0.55 or later with a hyprland.lua config.",
        )
    }

    fn checks(&self, config: &Config) -> Vec<Check> {
        checks::all(self, config)
    }
}

// ── Test double ────────────────────────────────────────────────────────────

#[cfg(any(test, feature = "testing"))]
pub mod mock {
    use super::*;
    use std::cell::RefCell;

    /// Records dispatches and replays scripted `windows` responses, one
    /// per call, so a whole restore run can be driven without a compositor.
    pub struct MockHyprland {
        pub dispatched: RefCell<Vec<String>>,
        pub client_frames: RefCell<Vec<Vec<Window>>>,
        pub monitors: Vec<Output>,
        pub workspaces: Vec<HyprWorkspace>,
        pub reject: Option<String>,
        /// `getoption` answers by name; anything absent reads as unknown.
        pub options: std::collections::HashMap<String, serde_json::Value>,
        pub instance: Option<String>,
        pub version: String,
    }

    impl Default for MockHyprland {
        fn default() -> Self {
            Self::new(vec![])
        }
    }

    impl MockHyprland {
        pub fn new(frames: Vec<Vec<Window>>) -> Self {
            Self {
                dispatched: RefCell::new(Vec::new()),
                client_frames: RefCell::new(frames),
                monitors: vec![Output {
                    id: 0,
                    name: "eDP-1".to_string(),
                    width: 1920,
                    height: 1080,
                    transform: 0,
                    active_workspace: Some(WorkspaceRef::new(1, "1")),
                    special: None,
                    focused: true,
                    make: "Sharp Corporation".to_string(),
                    model: "0x149A".to_string(),
                    serial: String::new(),
                    scale: 1.0,
                    x: 0,
                    y: 0,
                    reserved: [0; 4],
                }],
                workspaces: vec![],
                reject: None,
                options: Default::default(),
                instance: None,
                version: "0.56.2-mock".to_string(),
            }
        }

        pub fn calls(&self) -> Vec<String> {
            self.dispatched.borrow().clone()
        }
    }

    impl Wire for MockHyprland {
        fn workspaces(&self) -> Vec<HyprWorkspace> {
            self.workspaces.clone()
        }

        fn dispatch(&self, call: &str) -> Result<(), CompositorError> {
            self.dispatched.borrow_mut().push(call.to_string());
            match &self.reject {
                Some(msg) => Err(CompositorError::DispatchRejected(msg.clone())),
                None => Ok(()),
            }
        }

        fn get_option(&self, name: &str) -> Option<serde_json::Value> {
            self.options.get(name).cloned()
        }
    }

    impl Compositor for MockHyprland {
        fn name(&self) -> &'static str {
            "Hyprland"
        }

        fn version(&self) -> Result<String, CompositorError> {
            Ok(self.version.clone())
        }

        fn instance(&self) -> Option<String> {
            self.instance.clone()
        }

        fn windows(&self) -> Result<Vec<Window>, CompositorError> {
            let mut frames = self.client_frames.borrow_mut();
            if frames.is_empty() {
                return Ok(vec![]);
            }
            // Keep replaying the last frame once the script runs out.
            if frames.len() == 1 {
                Ok(frames[0].clone())
            } else {
                Ok(frames.remove(0))
            }
        }

        fn outputs(&self) -> Result<Vec<Output>, CompositorError> {
            Ok(self.monitors.clone())
        }

        fn tiling(&self) -> Tiling {
            Tiling::Inferred(options::read(self))
        }

        fn perform(&self, action: &Action) -> Result<(), CompositorError> {
            perform(self, action)
        }

        fn spell(&self, action: &Action) -> String {
            call(action)
        }

        fn command(&self) -> &'static str {
            Hyprland.command()
        }

        fn explain(&self, error: &CompositorError) -> Option<&'static str> {
            Hyprland.explain(error)
        }

        fn checks(&self, config: &Config) -> Vec<Check> {
            checks::all(self, config)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockHyprland;
    use super::*;

    fn client(class: &str, ws: i32) -> Window {
        Window {
            address: format!("0x{class}{ws}"),
            class: class.to_string(),
            initial_class: class.to_string(),
            title: String::new(),
            initial_title: String::new(),
            workspace: WorkspaceRef::new(ws, ws.to_string()),
            monitor: 0,
            at: [0, 0],
            size: [800, 600],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            pid: 100,
            mapped: true,
            grouped: vec![],
            visible: true,
            tags: vec![],
        }
    }

    #[test]
    fn mock_records_dispatch_calls_verbatim() {
        let mock = MockHyprland::default();
        mock.dispatch("hl.dsp.exec_cmd([[foot]], { workspace = '2 silent' })")
            .unwrap();
        assert_eq!(
            mock.calls(),
            vec!["hl.dsp.exec_cmd([[foot]], { workspace = '2 silent' })"]
        );
    }

    #[test]
    fn mock_replays_frames_then_repeats_the_last() {
        let mock = MockHyprland::new(vec![vec![], vec![client("foot", 1)]]);
        assert_eq!(mock.windows().unwrap().len(), 0);
        assert_eq!(mock.windows().unwrap().len(), 1);
        assert_eq!(mock.windows().unwrap().len(), 1);
    }

    #[test]
    fn a_request_is_never_a_multiple_of_the_chunk_hyprland_reads() {
        for len in [1, 1022, 1023, 1024, 2046, 4092] {
            let sent = padded(&"x".repeat(len)).len();
            assert_ne!(sent % REQUEST_CHUNK, 0, "{len}");
            assert!(sent - len <= 1, "{len}");
        }
    }

    #[test]
    fn a_batch_reply_is_split_only_when_every_answer_is_there() {
        let reply = "{\"int\": 2 }\n\n\nno such option\n\n\n{\"str\": \"dwindle\" }\n\n\n";
        assert_eq!(
            split_batch(reply, 3),
            Some(vec![
                "{\"int\": 2 }",
                "no such option",
                "{\"str\": \"dwindle\" }"
            ])
        );
        assert_eq!(split_batch(reply, 2), None);
    }

    /// A compositor stand-in on a real socket: one connection per request,
    /// closed after the reply, as Hyprland does.
    #[test]
    fn a_request_travels_over_the_socket_and_the_reply_is_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).unwrap();
            stream.write_all(&vec![b'x'; 200_000]).unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        assert_eq!(ask(&path, "j/clients").unwrap().len(), 200_000);
        assert_eq!(server.join().unwrap(), "j/clients");
    }

    #[test]
    fn a_failed_script_is_not_repeated_in_its_error() {
        let long = "[string \"local OPTIONS = {\nlots\nof lines\"]:45: a window has closed\nmore";
        assert_eq!(message(long), "45: a window has closed");
        assert_eq!(message("a window has closed"), "a window has closed");
    }

    #[test]
    fn a_missing_socket_says_which_one() {
        let e = ask(Path::new("/nonexistent/s"), "version").unwrap_err();
        assert!(e.to_string().contains("/nonexistent/s"), "{e}");
    }

    #[test]
    fn closing_and_joining_name_the_window() {
        let w = "0x1".to_string();
        assert_eq!(
            call(&Action::Close { window: w.clone() }),
            "hl.dsp.window.close({ window = 'address:0x1' })"
        );
        assert_eq!(
            call(&Action::Unmark {
                window: w,
                mark: "hyprwake-3".into()
            }),
            "hl.dsp.window.tag({ tag = '-hyprwake-3*', window = 'address:0x1' })"
        );
    }

    #[test]
    fn unmapped_windows_are_not_restorable() {
        let mut c = client("foot", 1);
        c.mapped = false;
        assert!(!c.is_restorable());
    }

    #[test]
    fn classless_windows_are_not_restorable() {
        let mut c = client("foot", 1);
        c.class = String::new();
        assert!(!c.is_restorable());
    }

    #[test]
    fn windows_without_a_pid_are_not_restorable() {
        let mut c = client("foot", 1);
        c.pid = 0;
        assert!(!c.is_restorable());
    }

    #[test]
    fn ordinary_window_is_restorable() {
        assert!(client("foot", 1).is_restorable());
    }

    #[test]
    fn client_json_without_optional_fields_parses() {
        // Older hyprctl builds omit pinned/initialClass; defaults must hold.
        let json = r#"{"address":"0x1","class":"foot","workspace":{"id":1,"name":"1"},
                       "at":[0,0],"size":[100,100],"pid":42}"#;
        let c: Window = serde_json::from_str(json).unwrap();
        assert!(!c.pinned);
        assert!(c.mapped);
        assert_eq!(c.class, "foot");
    }
}
