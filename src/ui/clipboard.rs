//! System clipboard access without a clipboard crate.
//!
//! `pbcopy` is guaranteed present on macOS and works where OSC 52 does not
//! (Terminal.app). The OSC 52 escape is the fallback for everything else —
//! it reaches the local clipboard even over SSH and inside tmux.

use std::io::Write;
use std::process::{Command, Stdio};

/// Some terminals silently truncate OSC 52 payloads; cap ours well below
/// common limits so a partial copy cannot masquerade as a full one.
const OSC52_MAX_BYTES: usize = 100_000;

/// Copy `text` to the system clipboard. Returns false when every mechanism
/// failed.
pub fn copy(text: &str) -> bool {
    copy_via_pbcopy(text) || copy_via_osc52(text)
}

#[cfg(target_os = "macos")]
fn copy_via_pbcopy(text: &str) -> bool {
    let Ok(mut child) = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(stdin) = child.stdin.take() {
        let mut stdin = stdin;
        if stdin.write_all(text.as_bytes()).is_err() {
            let _ = child.wait();
            return false;
        }
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn copy_via_pbcopy(_text: &str) -> bool {
    false
}

fn copy_via_osc52(text: &str) -> bool {
    if text.len() > OSC52_MAX_BYTES {
        return false;
    }
    let mut out = std::io::stdout();
    let seq = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    out.write_all(seq.as_bytes()).is_ok() && out.flush().is_ok()
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let sextets = [n >> 18, (n >> 12) & 63, (n >> 6) & 63, n & 63];
        for (i, s) in sextets.iter().enumerate() {
            if i <= chunk.len() {
                out.push(BASE64_ALPHABET[*s as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0x00, 0xfe]), "/wD+");
    }
}
