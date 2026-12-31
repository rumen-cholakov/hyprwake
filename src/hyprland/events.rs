//! Hyprland's event socket: one `name>>data` line for everything that
//! happens.

use crate::compositor::{Events, Happening};
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// Events that change the window layout. Title and focus events are
/// deliberately absent: they fire constantly and change nothing worth saving.
const LAYOUT_EVENTS: &[&str] = &[
    "openwindow",
    "closewindow",
    "movewindow",
    "movewindowv2",
    "changefloatingmode",
    "fullscreen",
    "pin",
    "movewindowtoworkspace",
    "movewindowtoworkspacev2",
    // Groups and workspaces change what a restore rebuilds.
    "togglegroup",
    "moveintogroup",
    "moveoutofgroup",
    "moveworkspace",
    "moveworkspacev2",
    "renameworkspace",
];

fn meaning(line: &str) -> Happening {
    let name = line.split_once(">>").map_or(line, |(name, _)| name);
    match name {
        // Each has a `v2` twin.
        "monitoradded" | "monitorremoved" => Happening::Outputs,
        name if LAYOUT_EVENTS.contains(&name) => Happening::Layout,
        _ => Happening::Nothing,
    }
}

pub fn socket() -> Option<PathBuf> {
    super::socket_path(".socket2.sock")
}

pub fn connect() -> std::io::Result<Box<dyn Events>> {
    let path = socket().ok_or_else(|| {
        std::io::Error::other("HYPRLAND_INSTANCE_SIGNATURE is not set; is Hyprland running?")
    })?;
    let stream = UnixStream::connect(&path).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("{} refused a connection ({e})", path.display()),
        )
    })?;
    Ok(Box::new(Lines {
        reader: BufReader::new(stream),
        line: Vec::new(),
    }))
}

struct Lines {
    reader: BufReader<UnixStream>,
    /// Bytes, not text: Hyprland cuts a long event short wherever that
    /// falls, which can be inside a character. And kept across a timeout,
    /// which can fall inside a line.
    line: Vec<u8>,
}

impl Events for Lines {
    fn next(&mut self, wait: Option<Duration>) -> std::io::Result<Happening> {
        // Zero would mean "no timeout" to the kernel, hence the floor.
        let wait = wait.map(|w| w.max(Duration::from_millis(1)));
        self.reader.get_ref().set_read_timeout(wait)?;
        match self.reader.read_until(b'\n', &mut self.line) {
            Ok(0) => Ok(Happening::Gone),
            Ok(_) => {
                let what = meaning(String::from_utf8_lossy(&self.line).trim_end());
                self.line.clear();
                Ok(what)
            }
            Err(e) if crate::compositor::timed_out(&e) => Ok(Happening::Nothing),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_events_are_recognised() {
        for line in [
            "openwindow>>55d,2,foot,foot",
            "closewindow>>55d",
            "movewindowv2>>55d,3,3",
            "changefloatingmode>>55d,1",
            // Measured on 0.56.2: groups and workspace moves have events of
            // their own.
            "togglegroup>>1,55d,55e",
            "moveworkspacev2>>3,3,HDMI-A-1",
            "renameworkspace>>3,mail",
        ] {
            assert_eq!(meaning(line), Happening::Layout, "{line}");
        }
        assert_eq!(
            meaning("monitoraddedv2>>1,DP-1,x"),
            Happening::Nothing,
            "its twin"
        );
        assert_eq!(meaning("monitoradded>>DP-1"), Happening::Outputs);
    }

    #[test]
    fn noisy_events_are_ignored() {
        for line in [
            "activewindow>>foot,~",
            "windowtitle>>55d",
            "windowtitlev2>>55d,some title",
            "workspace>>2",
            "openwindowx>>55d",
            "",
        ] {
            assert_eq!(meaning(line), Happening::Nothing, "{line}");
        }
    }

    #[test]
    fn a_line_cut_by_a_timeout_is_read_whole() {
        use std::io::Write;
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut events = Lines {
            reader: BufReader::new(ours),
            line: Vec::new(),
        };
        let brief = Some(Duration::from_millis(5));
        theirs.write_all(b"openwin").unwrap();
        assert_eq!(events.next(brief).unwrap(), Happening::Nothing);
        theirs.write_all(b"dow>>55d,2,f\xc3\n").unwrap();
        assert_eq!(events.next(brief).unwrap(), Happening::Layout);
        drop(theirs);
        assert_eq!(events.next(None).unwrap(), Happening::Gone);
    }
}
