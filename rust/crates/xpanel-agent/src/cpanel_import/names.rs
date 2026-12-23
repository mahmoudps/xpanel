//! File names of a home. Linux allows any byte but `/` and NUL in a name, and old sites have names
//! in Windows-1256 or with a line break. The reader works on text, so each byte that is not
//! printable text stands as one private character and becomes that byte again on this server's disk.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;

/// The character for byte 0; the last block of the last private plane.
const BASE: u32 = 0x10_FF00;

/// Only what [`text`] writes: a name of the archive cannot spell `/` or `.` this way.
fn byte_of(c: char) -> Option<u8> {
    let b = u8::try_from((c as u32).checked_sub(BASE)?).ok()?;
    (matches!(b, 1..=0x1f) || b >= 0x7f).then_some(b)
}

pub(super) fn text(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    let keep = |out: &mut String, bytes: &[u8]| {
        out.extend(
            bytes
                .iter()
                .filter_map(|b| char::from_u32(BASE + u32::from(*b))),
        );
    };
    for chunk in raw.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control() {
                keep(&mut out, c.encode_utf8(&mut [0; 4]).as_bytes());
            } else {
                out.push(c);
            }
        }
        keep(&mut out, chunk.invalid());
    }
    out
}

pub(super) fn on_disk(name: &str) -> PathBuf {
    let mut raw = Vec::with_capacity(name.len());
    for c in name.chars() {
        match byte_of(c) {
            Some(b) => raw.push(b),
            None => raw.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    PathBuf::from(OsString::from_vec(raw))
}

/// For a message: what cannot be shown is a question mark.
pub(super) fn shown(text: &str) -> String {
    text.replace(|c| byte_of(c).is_some(), "?")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt as _;

    #[test]
    fn every_name_comes_back_byte_for_byte_and_none_can_spell_a_separator() {
        for raw in [
            &b"public_html/a.txt"[..],
            "public_html/صورة.jpg".as_bytes(),
            b"public_html/\xd5\xe6\xd1\xc9.jpg",
            b"Icon\r",
            b"a\nb\x7f\xc2\x85c",
            b"old\\path.txt",
        ] {
            let name = text(raw);
            assert!(!name.chars().any(char::is_control));
            assert_eq!(on_disk(&name).as_os_str().as_bytes(), raw);
        }
        assert_eq!(
            text("public_html/صورة.jpg".as_bytes()),
            "public_html/صورة.jpg"
        );
        assert_eq!(shown(&text(b"Icon\r")), "Icon?");
        // A hostile archive that already uses the private characters.
        for b in *b"/.\0" {
            let forged = char::from_u32(BASE + u32::from(b)).unwrap().to_string();
            assert_eq!(on_disk(&forged).as_os_str().as_bytes(), forged.as_bytes());
        }
    }
}
