//! Just enough of the Wayland protocol to ask a compositor what it offers.
//!
//! One round trip: get the registry, get a callback, read until it fires.
//! Nothing is bound and no window is opened.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// The interface of `xdg-session-management`, by which programs will one day
/// restore their own windows.
pub const SESSION_MANAGER: &str = "xdg_session_manager_v1";

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const CALLBACK: u32 = 3;

fn socket() -> Option<PathBuf> {
    let name = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY")?);
    if name.is_absolute() {
        return Some(name);
    }
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(name))
}

/// The interfaces the running compositor announces.
pub fn globals() -> std::io::Result<Vec<String>> {
    let path = socket().ok_or_else(|| std::io::Error::other("WAYLAND_DISPLAY is not set"))?;
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    ask(stream)
}

fn message(object: u32, opcode: u32, argument: u32) -> [u8; 12] {
    let mut out = [0; 12];
    out[..4].copy_from_slice(&object.to_ne_bytes());
    out[4..8].copy_from_slice(&((12 << 16) | opcode).to_ne_bytes());
    out[8..].copy_from_slice(&argument.to_ne_bytes());
    out
}

fn ask(mut stream: impl Read + Write) -> std::io::Result<Vec<String>> {
    // wl_display.get_registry, then wl_display.sync: once the callback fires,
    // every global there was has been announced.
    stream.write_all(&message(DISPLAY, 1, REGISTRY))?;
    stream.write_all(&message(DISPLAY, 0, CALLBACK))?;
    let mut out = Vec::new();
    loop {
        let mut header = [0; 8];
        stream.read_exact(&mut header)?;
        let word = |b: &[u8]| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
        let (object, rest) = (word(&header), word(&header[4..]));
        let (size, opcode) = ((rest >> 16) as usize, rest & 0xffff);
        let mut body = vec![0; size.saturating_sub(8)];
        stream.read_exact(&mut body)?;
        match (object, opcode) {
            (CALLBACK, _) => return Ok(out),
            // wl_registry.global: name, interface as length and text, version.
            (REGISTRY, 0) if body.len() >= 8 => {
                let length = word(&body[4..]) as usize;
                let text = body.get(8..8 + length.saturating_sub(1)).unwrap_or(&[]);
                out.push(String::from_utf8_lossy(text).into_owned());
            }
            (DISPLAY, 0) => return Err(std::io::Error::other("the compositor refused")),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn global(interface: &str) -> Vec<u8> {
        let mut text = interface.as_bytes().to_vec();
        text.push(0);
        let length = text.len() as u32;
        text.resize(text.len().next_multiple_of(4), 0);
        let size = (8 + 8 + text.len() + 4) as u32;
        let mut out = Vec::new();
        for word in [REGISTRY, size << 16, 1, length] {
            out.extend(word.to_ne_bytes());
        }
        out.extend(text);
        out.extend(1u32.to_ne_bytes());
        out
    }

    #[test]
    fn announced_interfaces_are_read_up_to_the_callback() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        for part in [
            global("wl_compositor"),
            global(SESSION_MANAGER),
            message(CALLBACK, 0, 0).to_vec(),
            global("too_late"),
        ] {
            theirs.write_all(&part).unwrap();
        }
        assert_eq!(ask(ours).unwrap(), ["wl_compositor", SESSION_MANAGER]);
        let mut sent = [0; 24];
        theirs.read_exact(&mut sent).unwrap();
        assert_eq!(sent[..12], message(DISPLAY, 1, REGISTRY));
    }

    #[test]
    fn a_compositor_that_hangs_up_is_an_error() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        assert!(ask(ours).is_err());
    }
}
