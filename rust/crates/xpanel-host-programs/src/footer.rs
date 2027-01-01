//! Puts the footer an account settled for a domain under the messages that leave it. Postfix asks
//! over the milter protocol (version 6) before the message is signed for DKIM; `xpanel-sendmail
//! --footers` answers, started by its socket and gone when nothing is sent.
//!
//! Only the text of the message itself changes, never an attachment, and nothing at all in a
//! message that is signed or encrypted, a report of the mail system, or one whose text cannot be
//! read without a doubt. Whatever goes wrong here, the message leaves as it was written.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mail_builder::headers::content_type::ContentType as NewType;
use mail_builder::mime::MimePart;
use mail_parser::{MessageParser, MessagePart, PartKind};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use sha2::{Digest, Sha256};
use xpanel_os::mail::FOOTERS;

/// Names the footer a message carries, so that one sent on by a filter does not get it twice.
const MARK: &str = "X-Footer";

/// One packet; Postfix cuts a body into pieces of 64 KiB.
const PACKET_MAX: usize = 1024 * 1024;
/// A larger message leaves without a footer.
const MESSAGE_MAX: usize = 64 * 1024 * 1024;
const HEAD_MAX: usize = 1024 * 1024;
const PIECE: usize = 65_535;
/// Each holds two descriptors at most, and a program starts with 1024.
const CONNECTIONS: usize = 400;
/// What the messages being read may hold together. A change needs about five times its message, and
/// the service is ended beyond 512 MB.
const HELD_MAX: usize = 64 * 1024 * 1024;
static HELD: AtomicUsize = AtomicUsize::new(0);
/// Postfix keeps the connection as long as its client keeps sending.
const SILENCE: Duration = Duration::from_secs(600);
const IDLE_MS: u16 = 60_000;

/// What becomes of a message: its new body, and the header fields that describe it.
#[derive(Debug, PartialEq)]
pub struct Edited {
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn html(footer: &str) -> String {
    let escaped = footer
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    // Each line finds its own direction, so Arabic and English stand together.
    let lines = escaped.lines().map(|line| match line.trim() {
        "" => "<br>".to_owned(),
        _ => format!("<div dir=\"auto\">{line}</div>"),
    });
    format!("<br>\r\n{}\r\n", lines.collect::<Vec<_>>().join("\r\n"))
}

fn below(text: &str, footer: &str, is_html: bool) -> String {
    if is_html {
        let small = text.to_ascii_lowercase();
        let end = small.rfind("</body").or_else(|| small.rfind("</html"));
        let (page, rest) = text.split_at(end.unwrap_or(text.len()));
        return format!("{page}{}{rest}", html(footer));
    }
    let footer = footer.lines().collect::<Vec<_>>().join("\r\n");
    format!(
        "{}\r\n\r\n{footer}\r\n",
        text.trim_end_matches(['\r', '\n'])
    )
}

/// A text part anew: its two header fields and its body.
fn text_part(is_html: bool, kept: Vec<(&str, &str)>, text: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut kind = NewType::new(if is_html { "text/html" } else { "text/plain" });
    kind.attributes.push(("charset".into(), "utf-8".into()));
    for (name, value) in kept {
        kind.attributes.push((name.into(), value.into()));
    }
    let mut out = Vec::new();
    MimePart::new(kind, text).write_part(&mut out);
    let at = out.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body = out.split_off(at + 4);
    out.truncate(at + 2);
    Some((out, body))
}

fn is_multipart(part: &MessagePart<'_>, subtype: &str) -> bool {
    part.is_content_type("multipart", subtype)
}

/// Whether a change would break the message or say something its sender did not. An invitation is
/// one text with its calendar, which some programs answer by.
fn untouchable(part: &MessagePart<'_>) -> bool {
    let attached = part
        .content_disposition()
        .is_some_and(|d| d.is_attachment());
    if part.is_content_type("text", "calendar") && !attached {
        return true;
    }
    let named = part.content_type();
    let named = named.and_then(|t| t.subtype()).unwrap_or_default();
    let named = named.to_ascii_lowercase();
    ["signed", "encrypted", "report"]
        .iter()
        .any(|s| is_multipart(part, s))
        || named.contains("pkcs7")
        || named.contains("pgp")
}

type Edit = (Range<usize>, Vec<u8>);

struct Editor<'f> {
    footer: &'f str,
    edits: Vec<Edit>,
    /// The new fields of a message that is one text and nothing else.
    root: Option<Vec<u8>>,
}

impl Editor<'_> {
    /// Changes the text of `part`. `None` when the message must stay as it is, `Some(false)` when
    /// there is no text here.
    fn change(&mut self, part: &MessagePart<'_>) -> Option<bool> {
        if untouchable(part) {
            return None;
        }
        if part.is_multipart() {
            let children: Vec<_> = part.children().collect();
            // The versions of one text all get it; of parts beside each other the first is the text.
            if is_multipart(part, "alternative") {
                let mut any = false;
                for child in &children {
                    any |= self.change(child)?;
                }
                return Some(any);
            }
            let first = children.first()?;
            if self.change(first)? {
                return Some(true);
            }
            if !is_multipart(part, "mixed") {
                return Some(false);
            }
            // Only files: the footer becomes the text in front of them.
            let text = below("", self.footer, false);
            let (head, body) = text_part(false, Vec::new(), text.trim_start())?;
            let next = format!("\r\n--{}\r\n", part.boundary()?);
            let at = first.offset_header() as usize;
            let new = [&head[..], b"\r\n", &body, next.as_bytes()].concat();
            self.edits.push((at..at, new));
            return Some(true);
        }
        let is_html = matches!(part.kind(), PartKind::Html);
        if !part.is_text()
            || part
                .content_disposition()
                .is_some_and(|d| d.is_attachment())
        {
            return Some(false);
        }
        // A text of another kind is no text to read.
        let plain = part.content_type().is_none() || part.is_content_type("text", "plain");
        if !is_html && !plain {
            return Some(false);
        }
        let (text, problems) = part.text_checked()?;
        if !problems.is_empty() || text.contains("-----BEGIN PGP ") {
            return None;
        }
        let kept = part.content_type();
        let kept = kept.iter().flat_map(|t| t.attributes());
        let kept = kept.filter(|(name, _)| *name != "charset");
        let text = below(&text, self.footer, is_html);
        let (head, body) = text_part(is_html, kept.collect(), &text)?;
        if part.parent().is_none() {
            self.root = Some(head);
            self.edits.push((
                part.offset_body() as usize..part.offset_end() as usize,
                body,
            ));
            return Some(true);
        }
        let replaced = ["content-type", "content-transfer-encoding"];
        let mut fields = head;
        for field in part.headers().iter() {
            if !replaced.contains(&field.raw_name().to_ascii_lowercase().as_str()) {
                fields.extend_from_slice(field.raw_name().as_bytes());
                fields.push(b':');
                fields.extend_from_slice(field.raw_value().trim_ascii_end());
                fields.extend_from_slice(b"\r\n");
            }
        }
        let at = part.offset_header() as usize..part.offset_end() as usize;
        self.edits
            .push((at, [&fields[..], b"\r\n", &body].concat()));
        Some(true)
    }
}

/// The message with `footer` under its text, or `None` when it stays as it is.
pub fn with_footer(head: &[u8], body: &[u8], footer: &str) -> Option<Edited> {
    let whole = [head, b"\r\n", body].concat();
    let start = head.len() + 2;
    let message = MessageParser::new().parse(&whole)?;
    let root = message.root_part();
    let mut editor = Editor {
        footer,
        edits: Vec::new(),
        root: None,
    };
    if !editor.change(&root)? {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() + 4096);
    let mut done = start;
    editor.edits.sort_by_key(|(at, _)| at.start);
    for (at, new) in editor.edits {
        out.extend_from_slice(whole.get(done..at.start)?);
        out.extend_from_slice(&new);
        done = at.end;
    }
    out.extend_from_slice(whole.get(done..)?);
    let mut headers = Vec::new();
    if let Some(fields) = editor.root {
        let fields = String::from_utf8(fields).ok()?.replace("\r\n\t", " ");
        for (name, value) in fields.lines().filter_map(|l| l.split_once(':')) {
            headers.push((name.to_owned(), value.trim().to_owned()));
        }
        headers.push(("MIME-Version".to_owned(), "1.0".to_owned()));
    }
    Some(Edited { headers, body: out })
}

// ---- The milter protocol --------------------------------------------------------------------------

const ADD_HEADERS: u32 = 0x01;
const CHANGE_BODY: u32 = 0x02;
const CHANGE_HEADERS: u32 = 0x10;
const ACTIONS: u32 = ADD_HEADERS | CHANGE_BODY | CHANGE_HEADERS;
/// Neither the client, the names it gives, the addresses nor unknown commands are of interest, and
/// a header field needs no answer.
const NOT_NEEDED: u32 = 0x01 | 0x02 | 0x04 | 0x08 | 0x100 | 0x200;
const NO_ANSWER_TO_HEADERS: u32 = 0x80;

fn receive(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut size = [0; 4];
    match from.read_exact(&mut size) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        said => said?,
    }
    let size = u32::from_be_bytes(size) as usize;
    if !(1..=PACKET_MAX).contains(&size) {
        return Err(io::Error::other("a packet of a wrong size"));
    }
    let mut packet = vec![0; size];
    from.read_exact(&mut packet)?;
    let data = packet.split_off(1);
    Ok(Some((packet[0], data)))
}

fn answer(to: &mut impl Write, code: u8, data: &[u8]) -> io::Result<()> {
    let size = u32::try_from(data.len() + 1).map_err(io::Error::other)?;
    let packet = [&size.to_be_bytes()[..], &[code], data].concat();
    to.write_all(&packet)
}

fn field(name: &str, value: &str) -> Vec<u8> {
    [name.as_bytes(), &[0], value.as_bytes(), &[0]].concat()
}

/// The body of a message as far as it came, counted in [`HELD`].
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    /// Takes the next piece; false when it is too much.
    fn add(&mut self, piece: &[u8]) -> bool {
        let before = HELD.fetch_add(piece.len(), Ordering::SeqCst);
        if before + piece.len() > HELD_MAX || self.0.len() + piece.len() > MESSAGE_MAX {
            HELD.fetch_sub(piece.len(), Ordering::SeqCst);
            return false;
        }
        self.0.extend_from_slice(piece);
        true
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        HELD.fetch_sub(self.0.len(), Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Letter {
    head: Vec<u8>,
    names: Vec<String>,
    id: String,
    mark: Option<String>,
    body: Body,
    footer: Option<String>,
}

impl Letter {
    fn header(&mut self, data: &[u8]) {
        let mut parts = data.split(|b| *b == 0);
        let name = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
        let value = parts.next().unwrap_or_default();
        let text = || String::from_utf8_lossy(value).trim().to_owned();
        if name.eq_ignore_ascii_case(MARK) {
            self.mark = Some(text());
        } else if name.eq_ignore_ascii_case("message-id") {
            self.id = text();
        }
        self.head.extend_from_slice(name.as_bytes());
        self.head.extend_from_slice(b": ");
        // A folded value comes with bare line feeds.
        for (n, line) in value.split(|b| *b == b'\n').enumerate() {
            if n > 0 {
                self.head.extend_from_slice(b"\r\n");
            }
            self.head
                .extend_from_slice(line.strip_suffix(b"\r").unwrap_or(line));
        }
        self.head.extend_from_slice(b"\r\n");
        self.names.push(name);
    }

    /// The domain in whose name the message is written.
    fn domain(&self) -> Option<String> {
        let message = MessageParser::new().parse(&self.head)?;
        let from = message.from()?;
        let address = from.mailboxes().next()?.address()?.to_ascii_lowercase();
        address
            .rsplit_once('@')
            .map(|(_, domain)| domain.to_owned())
    }

    /// The mark of `footer` in this message.
    fn mark(&self, footer: &str) -> String {
        let digest = Sha256::digest(format!("{}\0{footer}", self.id).as_bytes());
        hex::encode(&digest[..8])
    }

    /// Says what changes, in one piece: nothing is said before all of it is known, and an end of
    /// this program does not leave half a change behind.
    fn finish(self, to: &mut impl Write) -> io::Result<()> {
        let edited = self.footer.as_deref().and_then(|footer| {
            let edited = with_footer(&self.head, &self.body.0, footer)?;
            Some((edited, self.mark(footer)))
        });
        let mut said = Vec::new();
        if let Some((edited, mark)) = edited {
            said.reserve(edited.body.len() + 4096);
            for (name, value) in &edited.headers {
                if self.names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                    let first = 1u32.to_be_bytes();
                    answer(&mut said, b'm', &[&first[..], &field(name, value)].concat())?;
                } else {
                    answer(&mut said, b'h', &field(name, value))?;
                }
            }
            answer(&mut said, b'h', &field(MARK, &mark))?;
            for piece in edited.body.chunks(PIECE) {
                answer(&mut said, b'b', piece)?;
            }
        }
        answer(&mut said, b'c', &[])?;
        to.write_all(&said)
    }
}

/// Serves one connection; `footer_of` gives the footer of a domain.
fn converse<S: Read + Write>(
    stream: &mut S,
    footer_of: impl Fn(&str) -> Option<String>,
) -> io::Result<()> {
    let mut letter = Letter::default();
    while let Some((command, data)) = receive(stream)? {
        match command {
            b'O' => {
                let number = |at: usize| {
                    let four = data.get(at..at + 4).and_then(|b| b.try_into().ok());
                    four.map(u32::from_be_bytes)
                        .ok_or_else(|| io::Error::other("a greeting that is too short"))
                };
                let (version, actions, steps) = (number(0)?, number(4)?, number(8)?);
                if version < 6 || actions & ACTIONS != ACTIONS {
                    return Err(io::Error::other("the mail server speaks an older protocol"));
                }
                let steps = steps & (NOT_NEEDED | NO_ANSWER_TO_HEADERS);
                if steps & NO_ANSWER_TO_HEADERS == 0 {
                    return Err(io::Error::other("the mail server waits for every field"));
                }
                let said = [6u32, ACTIONS, steps].map(u32::to_be_bytes).concat();
                answer(stream, b'O', &said)?;
            }
            // Macros come before the command they belong to.
            b'D' => {}
            b'L' => {
                if letter.head.len() + data.len() <= HEAD_MAX {
                    letter.header(&data);
                } else {
                    // Too many fields to be sure of them: no field of it is used.
                    letter.mark = Some(String::new());
                }
            }
            b'N' => {
                let footer = letter.domain().and_then(|domain| footer_of(&domain));
                let marked = |footer: &String| match letter.mark.as_deref() {
                    Some(mark) => mark.is_empty() || mark == letter.mark(footer),
                    None => false,
                };
                letter.footer = footer.filter(|footer| !marked(footer));
                // Without a footer the rest of the message need not come here.
                let code = if letter.footer.is_some() { b'c' } else { b'a' };
                answer(stream, code, &[])?;
            }
            b'B' => {
                if letter.body.add(&data) {
                    answer(stream, b'c', &[])?;
                } else {
                    letter = Letter::default();
                    answer(stream, b'a', &[])?;
                }
            }
            b'E' => {
                if !letter.body.add(&data) {
                    letter.footer = None;
                }
                std::mem::take(&mut letter).finish(stream)?;
            }
            b'A' | b'K' => letter = Letter::default(),
            b'Q' => return Ok(()),
            _ => answer(stream, b'c', &[])?,
        }
    }
    Ok(())
}

fn saved_footer(path: &Path, domain: &str) -> Option<String> {
    let read = std::fs::read(path).ok()?;
    let mut all: BTreeMap<Cow<'_, str>, String> = serde_json::from_slice(&read).ok()?;
    all.remove(domain).filter(|text| !text.trim().is_empty())
}

pub fn serve() -> io::Result<()> {
    serve_socket(talk)
}

/// Serves the socket systemd passes, and ends when nobody has been connected for a while.
pub(crate) fn serve_socket(talk: fn(UnixStream) -> io::Result<()>) -> io::Result<()> {
    if std::env::var("LISTEN_FDS").as_deref() != Ok("1") {
        return Err(io::Error::other("this service is started by its socket"));
    }
    // SAFETY: systemd passes the listening socket as descriptor 3 and nothing else holds it.
    let listener = unsafe { UnixListener::from_raw_fd(3) };
    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let mut ready = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        if poll(&mut ready, PollTimeout::from(IDLE_MS))? == 0 {
            if open.load(Ordering::SeqCst) == 0 {
                return Ok(());
            }
            continue;
        }
        let (stream, _) = listener.accept()?;
        // One that is closed at once leaves its message as it is.
        if open.load(Ordering::SeqCst) < CONNECTIONS {
            open.fetch_add(1, Ordering::SeqCst);
            let open = Arc::clone(&open);
            std::thread::spawn(move || {
                let served = std::panic::catch_unwind(|| talk(stream));
                if let Ok(Err(e)) = served {
                    eprintln!("xpanel-sendmail: {e}");
                }
                open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    }
}

fn talk(mut stream: UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    converse(&mut stream, |domain| {
        saved_footer(Path::new(FOOTERS), domain)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOOTER: &str = "Example Ltd <info>\nشركة المثال";

    fn edited(message: &str) -> Option<String> {
        let message = message.replace('\n', "\r\n");
        let (head, body) = message.split_once("\r\n\r\n").expect("a head and a body");
        let head = format!("{head}\r\n");
        let new = with_footer(head.as_bytes(), body.as_bytes(), FOOTER)?;
        let mut fields = head;
        for (name, value) in &new.headers {
            let of = |l: &&str| {
                let known = l.split(':').next().unwrap_or_default();
                known.eq_ignore_ascii_case(name)
            };
            let kept: Vec<&str> = fields.split_inclusive("\r\n").filter(|l| !of(l)).collect();
            fields = format!("{}{name}: {value}\r\n", kept.concat());
        }
        Some(format!(
            "{fields}\r\n{}",
            String::from_utf8(new.body).unwrap()
        ))
    }

    /// Every text of the message as a reader sees it.
    fn texts(message: &str) -> Vec<String> {
        let message = MessageParser::new().parse(message.as_bytes()).unwrap();
        let parts = message.parts().filter_map(|p| p.text_checked());
        parts
            .map(|(text, problems)| {
                assert!(problems.is_empty());
                text.into_owned()
            })
            .collect()
    }

    #[test]
    fn a_plain_text_gets_the_footer_in_any_charset() {
        let arabic = "From: a@a.test\nContent-Type: text/plain; charset=windows-1256; format=flowed\nContent-Transfer-Encoding: quoted-printable\n\n=E3=D1=CD=C8=C7\n";
        let new = edited(arabic).unwrap();
        assert_eq!(
            texts(&new)[0].trim_end(),
            "مرحبا\r\n\r\nExample Ltd <info>\r\nشركة المثال"
        );
        assert!(new.contains("flowed"), "{new}");
        let bare = edited("From: a@a.test\n\nHello\n").unwrap();
        assert!(texts(&bare)[0].starts_with("Hello\r\n\r\nExample Ltd"));
        assert!(bare.contains("MIME-Version: 1.0"));
    }

    #[test]
    fn both_versions_of_a_text_get_it_and_attachments_stay_byte_for_byte() {
        let file = "--m\nContent-Type: text/plain; name=\"n.txt\"\nContent-Disposition: attachment; filename=\"n.txt\"\n\nthe  file \n--m--\n";
        let message = format!(
            "From: a@a.test\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=m\n\npreamble\n--m\nContent-Type: multipart/alternative; boundary=\"a\"\n\n--a\nContent-Type: text/plain; charset=utf-8\nContent-ID: <x@y>\n\nHello\n--a\nContent-Type: text/html; charset=utf-8\n\n<html><body><p>Hello</p></body></html>\n--a--\n{file}"
        );
        let new = edited(&message).unwrap();
        let texts = texts(&new);
        assert_eq!(texts.len(), 3, "{new}");
        assert!(texts[0].contains("Example Ltd <info>"));
        assert!(texts[1].contains(
            "<p>Hello</p><br>\r\n<div dir=\"auto\">Example Ltd &lt;info&gt;</div>\r\n<div dir=\"auto\">شركة المثال</div>\r\n</body></html>"
        ));
        assert_eq!(texts[2], "the  file ");
        assert!(new.contains("Content-ID: <x@y>\r\n") && new.contains("preamble\r\n--m\r\n"));
        assert!(new.ends_with(&file.replace('\n', "\r\n")));
    }

    #[test]
    fn a_message_of_files_gets_a_text_in_front() {
        let message = "From: a@a.test\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=m\n\n--m\nContent-Type: application/pdf\nContent-Transfer-Encoding: base64\n\nJVBERg==\n--m--\n";
        let new = edited(message).unwrap();
        let read = MessageParser::new().parse(new.as_bytes()).unwrap();
        assert_eq!(read.parts().count(), 3, "{new}");
        assert!(texts(&new)[0].starts_with("Example Ltd"));
        assert!(new.contains("\r\n\r\nJVBERg==\r\n--m--\r\n"));
    }

    #[test]
    fn what_a_change_would_break_stays() {
        for kind in [
            "multipart/signed; boundary=m; protocol=\"application/pgp-signature\"",
            "multipart/encrypted; boundary=m; protocol=\"application/pgp-encrypted\"",
            "multipart/report; boundary=m; report-type=delivery-status",
        ] {
            let message = format!("From: a@a.test\nContent-Type: {kind}\n\n--m\n\nHello\n--m--\n");
            assert_eq!(edited(&message), None, "{kind}");
        }
        for message in [
            "From: a@a.test\nContent-Type: application/pkcs7-mime\nContent-Transfer-Encoding: base64\n\nAAAA\n",
            "From: a@a.test\n\n-----BEGIN PGP SIGNED MESSAGE-----\nHello\n",
            "From: a@a.test\nContent-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 8bit\n\n\u{fffd}\n",
            "From: a@a.test\nContent-Type: text/calendar\n\nBEGIN:VCALENDAR\n",
            // An invitation: its text and its calendar are versions of one another.
            "From: a@a.test\nContent-Type: multipart/mixed; boundary=m\n\n--m\nContent-Type: multipart/alternative; boundary=v\n\n--v\nContent-Type: text/plain\n\nMeeting\n--v\nContent-Type: text/calendar; method=REQUEST\n\nBEGIN:VCALENDAR\n--v--\n--m--\n",
            // Signed inside: the outer part may change, the signature must not break.
            "From: a@a.test\nContent-Type: multipart/mixed; boundary=m\n\n--m\nContent-Type: multipart/signed; boundary=s\n\n--s\n\nHello\n--s--\n--m--\n",
        ] {
            if message.contains('\u{fffd}') {
                // The letter itself is valid; only bytes that cannot be read keep a message as it is.
                assert!(edited(message).is_some());
            } else {
                assert_eq!(edited(message), None, "{message}");
            }
        }
        let broken = with_footer(
            b"From: a@a.test\r\nContent-Type: text/plain; charset=utf-8\r\n",
            b"\xff\xfe broken\r\n",
            FOOTER,
        );
        assert_eq!(broken, None);
    }

    fn packet(code: u8, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        answer(&mut out, code, data).unwrap();
        out
    }

    struct Talk {
        given: io::Cursor<Vec<u8>>,
        said: Vec<u8>,
    }

    impl Read for Talk {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.given.read(buf)
        }
    }

    impl Write for Talk {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.said.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn told(packets: &[Vec<u8>]) -> Vec<(u8, Vec<u8>)> {
        let mut talk = Talk {
            given: io::Cursor::new(packets.concat()),
            said: Vec::new(),
        };
        converse(&mut talk, |domain| {
            (domain == "a.test").then(|| FOOTER.to_owned())
        })
        .unwrap();
        let mut said = io::Cursor::new(talk.said);
        std::iter::from_fn(|| receive(&mut said).unwrap()).collect()
    }

    fn message(from: &str, mark: Option<&str>) -> Vec<Vec<u8>> {
        let mut all = vec![
            packet(b'L', &field("From", from)),
            packet(b'L', &field("Message-ID", "<1@a.test>")),
        ];
        all.extend(mark.map(|m| packet(b'L', &field(MARK, m))));
        all.extend([
            packet(b'N', &[]),
            packet(b'B', b"Hello\r\n"),
            packet(b'E', &[]),
        ]);
        all
    }

    #[test]
    fn postfix_hears_every_change_of_a_message_and_none_of_another_domain() {
        let hello = [6u32, 0x1ff, 0x1f_ffff].map(u32::to_be_bytes).concat();
        let mut all = vec![packet(b'O', &hello)];
        all.extend(message("Ann <a@A.test>", None));
        let said = told(&all);
        let codes: String = said.iter().map(|(code, _)| char::from(*code)).collect();
        assert_eq!(codes, "Occhhhhbc");
        let mark = said.iter().find(|(_, d)| d.starts_with(MARK.as_bytes()));
        let mark = String::from_utf8(mark.unwrap().1[MARK.len() + 1..].to_vec()).unwrap();
        // Sent on by a filter, the message keeps the one footer it has.
        let again = told(&message("a@a.test", Some(mark.trim_end_matches('\0'))));
        assert_eq!(again[0].0, b'a');
        assert_eq!(told(&message("a@a.test", Some("made up")))[0].0, b'c');
        assert_eq!(told(&message("a@other.test", None))[0].0, b'a');
    }

    #[test]
    fn many_large_messages_at_once_stay_within_bounds() {
        let piece = vec![b'x'; PACKET_MAX];
        let mut one = Body::default();
        while one.add(&piece) {}
        let mut other = Body::default();
        assert!(!other.add(&piece));
        assert!(one.0.len() <= HELD_MAX && one.0.len() > HELD_MAX / 2);
        drop(one);
        assert!(other.add(&piece));
    }

    #[test]
    fn a_packet_out_of_bounds_ends_the_connection() {
        let mut large = io::Cursor::new((PACKET_MAX as u32 + 1).to_be_bytes().to_vec());
        assert!(receive(&mut large).is_err());
        assert!(receive(&mut io::Cursor::new(vec![0; 4])).is_err());
        assert!(receive(&mut io::Cursor::new(Vec::new())).unwrap().is_none());
    }
}
