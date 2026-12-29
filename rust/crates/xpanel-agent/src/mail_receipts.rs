//! Passive message disposition notifications (RFC 8098). A report is an unverified claim,
//! never proof of identity or authorization to contact its sender.

use std::collections::BTreeMap;

use mail_parser::{Message, MessageParser, MessagePart, PartFlags};
use serde_json::{Value, json};

use crate::mail_messages::is_address;

const HEADER_LIMIT: usize = 64 * 1024;
const REPORT_LIMIT: usize = 1024 * 1024;
const RECORD_LIMIT: usize = 16 * 1024;
const MDN: &str = "disposition-notification";

fn parser() -> MessageParser {
    MessageParser::new()
        .max_header_size(HEADER_LIMIT)
        .max_headers(256)
        .max_header_values(1024)
        .max_depth(6)
        .max_parts(32)
}

fn headers(raw: &str) -> Option<Message<'_>> {
    // A draft may have large attachments. Never scan them, or trust a truncated header block.
    let msg = parser().parse_headers(&raw.as_bytes()[..raw.len().min(HEADER_LIMIT + 1)])?;
    let root = msg.root_part();
    (root.raw_headers().len() <= HEADER_LIMIT && !root.flags().contains(PartFlags::HEADER_LIMIT))
        .then_some(msg)
}

fn address(value: &str) -> bool {
    is_address(value)
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.split('.').any(str::is_empty)
                && domain.split('.').all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                })
        })
}

/// Read only the single mailbox form emitted by the draft composer.
pub(crate) fn destination<'a>(msg: &'a Message<'_>) -> Option<&'a str> {
    let root = msg.root_part();
    if root.raw_headers().len() > HEADER_LIMIT || root.flags().contains(PartFlags::HEADER_LIMIT) {
        return None;
    }
    let mut fields = msg.headers().all("Disposition-Notification-To");
    let field = fields.next()?;
    let value = std::str::from_utf8(field.raw_value()).ok()?.trim_ascii();
    let value = value
        .strip_prefix('<')
        .and_then(|v| v.strip_suffix('>'))
        .unwrap_or(value);
    (fields.next().is_none() && address(value)).then_some(value)
}

pub(crate) fn report_type(root: &MessagePart<'_>) -> bool {
    if !root.is_content_type("multipart", "report")
        || root.headers().all("Content-Type").count() != 1
    {
        return false;
    }
    let Some(mime) = root.content_type() else {
        return false;
    };
    let mut kinds = mime.attributes().filter(|(name, _)| *name == "report-type");
    kinds
        .next()
        .is_some_and(|(_, kind)| kind.eq_ignore_ascii_case(MDN))
        && kinds.next().is_none()
}

/// The list has only the envelope headers. Defer checking the actual parts to the reading pane.
pub(crate) fn candidate(headers_only: &str) -> bool {
    headers(headers_only).is_some_and(|msg| report_type(&msg.root_part()))
}

fn recipient(field: &str) -> Option<&str> {
    let (kind, value) = field.split_once(';')?;
    let value = value.trim_ascii();
    (kind.trim_ascii().eq_ignore_ascii_case("rfc822") && address(value)).then_some(value)
}

// A Message-ID need not be a deliverable mailbox. Accept a single bracketed dot-atom
// pair, with a bounded length and no comments, quoting, controls or extra IDs.
fn message_id(value: &str) -> Option<&str> {
    let id = value.strip_prefix('<')?.strip_suffix('>')?;
    let (left, right) = id.split_once('@')?;
    let atom = |s: &str| {
        s.split('.').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~".contains(&b))
        })
    };
    (id.len() <= 255 && atom(left) && atom(right)).then_some(id)
}

/// One machine-readable field block. Do not recover malformed lines, join multiple
/// recipient blocks, or interpret encoded words as syntax.
fn record(bytes: &[u8]) -> Option<Value> {
    if bytes.len() > RECORD_LIMIT || !bytes.is_ascii() {
        return None;
    }
    let body = std::str::from_utf8(bytes).ok()?;
    let mut fields = BTreeMap::<String, String>::new();
    let mut current = String::new();
    let mut ended = false;
    for line in body.lines() {
        if line.is_empty() {
            ended = true;
            continue;
        }
        if ended || line.len() > 998 || line.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return None;
        }
        if line.starts_with([' ', '\t']) {
            let previous = fields.get_mut(&current)?;
            previous.push(' ');
            previous.push_str(line.trim_ascii());
            continue;
        }
        let (key, value) = line.split_once(':')?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        current = key.to_ascii_lowercase();
        if fields.len() >= 32
            || fields
                .insert(current.clone(), value.trim_ascii().to_owned())
                .is_some()
        {
            return None;
        }
    }
    let (modes, disposition) = fields.get("disposition")?.split_once(';')?;
    let (action, sending) = modes.trim_ascii().split_once('/')?;
    if !matches!(
        action.to_ascii_lowercase().as_str(),
        "manual-action" | "automatic-action"
    ) || !matches!(
        sending.to_ascii_lowercase().as_str(),
        "mdn-sent-manually" | "mdn-sent-automatically"
    ) || !disposition.trim_ascii().eq_ignore_ascii_case("displayed")
        || ["error", "failure", "action", "status"]
            .iter()
            .any(|name| fields.contains_key(*name))
    {
        return None;
    }
    let final_address = recipient(fields.get("final-recipient")?)?;
    if let Some(original) = fields.get("original-recipient")
        && !recipient(original)?.eq_ignore_ascii_case(final_address)
    {
        return None;
    }
    let id = message_id(fields.get("original-message-id")?)?;
    Some(json!({"recipient": final_address, "originalMessageId": id}))
}

/// Inspect only the second direct part of the top-level report. Neither the human text nor
/// a returned copy of the original message may supply any of the displayed fields.
pub(crate) fn displayed(raw: impl AsRef<[u8]>) -> Option<Value> {
    let raw = raw.as_ref();
    if raw.len() > REPORT_LIMIT || !candidate(&String::from_utf8_lossy(raw)) {
        return None;
    }
    let message = parser().parse(raw)?;
    let root = message.root_part();
    let mut parts = root.children();
    if !(2..=3).contains(&parts.len())
        || message.parts().any(|part| {
            part.has_problems()
                || part.headers().all("Content-Type").count() > 1
                || part.headers().all("Content-Transfer-Encoding").count() > 1
        })
        || root
            .content_type()?
            .attributes()
            .filter(|(key, _)| *key == "boundary")
            .count()
            != 1
        || root
            .headers()
            .iter()
            .any(|h| h.raw_name().to_ascii_lowercase().starts_with("resent-"))
    {
        return None;
    }
    let human = parts.next()?;
    let machine = parts.next()?;
    if !(human.is_text()
        || human.is_content_type("multipart", "alternative")
            && human.children().all(|part| part.is_text()))
        || !machine.is_content_type("message", MDN)
        || machine.raw_body().len() > 2 * RECORD_LIMIT
        || parts.next().is_some_and(|part| {
            !part.is_content_type("message", "rfc822")
                && !part.is_content_type("text", "rfc822-headers")
        })
    {
        return None;
    }
    let (decoded, problems) = machine.decoded_checked();
    if !problems.is_empty() {
        return None;
    }
    record(&decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADERS: &str = concat!(
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/report; boundary=\"report\";\r\n",
        " report-type=\"disposition-notification\"\r\n",
    );
    const FIELDS: &str = concat!(
        "Final-Recipient: rfc822; user@example.test\r\n",
        "Original-Message-ID: <A.12@example.test>\r\n",
        "Disposition: manual-action/MDN-sent-manually; displayed",
    );
    fn report(fields: &str) -> String {
        format!(
            "{HEADERS}\r\n--report\r\nContent-Type: text/plain\r\n\r\nHuman text\r\n\
            --report\r\nContent-Type: message/disposition-notification\r\n\r\n{fields}\r\n--report--\r\n"
        )
    }

    fn requested(raw: &str) -> bool {
        headers(raw).is_some_and(|msg| destination(&msg).is_some())
    }

    #[test]
    fn only_a_single_top_level_request_marks_a_draft() {
        let ask = "Disposition-Notification-To: user@example.test\r\n";
        assert!(requested(ask));
        assert!(requested(
            "disposition-notification-to: <user@example.test>\n\nBody"
        ));
        assert!(!requested(&format!("Subject: Request\r\n\r\n{ask}")));
        assert!(!requested(&format!("{ask}{ask}")));
        assert!(!requested(
            "Disposition-Notification-To: a@example.test, b@example.test\n"
        ));
        assert!(!requested("Disposition-Notification-To: missing-domain\n"));
        assert!(!requested(&format!(
            "{ask}X-Test: {}",
            "x".repeat(HEADER_LIMIT)
        )));
    }

    #[test]
    fn listing_recognizes_only_the_top_level_report_type() {
        assert!(candidate(HEADERS));
        assert!(!candidate("Subject: Read: disposition-notification\n\n"));
        assert!(!candidate(&format!(
            "Content-Type: text/plain\n\n{HEADERS}"
        )));
        assert!(!candidate(&HEADERS.replace(MDN, "delivery-status")));
        assert!(!candidate(&format!(
            "{HEADERS}Content-Type: text/plain\r\n"
        )));
        assert!(!candidate(&format!(
            "{HEADERS} ; report-type=delivery-status\r\n"
        )));
        assert!(displayed(HEADERS).is_none());
    }

    #[test]
    fn displayed_reads_one_decoded_record_and_exposes_only_two_fields() {
        let expected =
            json!({"recipient": "user@example.test", "originalMessageId": "A.12@example.test"});
        assert_eq!(displayed(report(FIELDS)).as_ref(), Some(&expected));
        let automatic = FIELDS.replace(
            "manual-action/MDN-sent-manually; displayed",
            "automatic-action/MDN-sent-automatically;\r\n\tDISPLAYED",
        );
        let raw = report(&automatic.replace("@", "=40"))
            .replace("message/disposition-notification", "message/disposition-notification\r\nContent-Transfer-Encoding: quoted-printable")
            .replace("--report--", "--report\r\nContent-Type: text/rfc822-headers\r\n\r\nSubject: Private\r\n--report--");
        assert_eq!(displayed(&raw).as_ref(), Some(&expected));
        assert_eq!(
            displayed(report(FIELDS).replace("\r\n", "\n")).as_ref(),
            Some(&expected)
        );
    }

    #[test]
    fn plain_text_bounces_forwarded_and_damaged_reports_are_not_receipts() {
        let raw = report(FIELDS);
        for invalid in [
            format!("Content-Type: text/plain\r\n\r\n{FIELDS}"),
            format!("Content-Type: message/rfc822\r\n\r\n{raw}"),
            format!("Resent-From: other@example.test\r\n{raw}"),
            raw.replace("multipart/report", "multipart/mixed"),
            raw.replace(MDN, "delivery-status"),
            raw.replace("message/disposition-notification", "text/plain"),
            raw.replace(
                "message/disposition-notification",
                "message/disposition-notification\r\nContent-Type: text/plain",
            ),
            raw.replace(
                "message/disposition-notification",
                "message/disposition-notification\r\nContent-Transfer-Encoding: unknown",
            ),
            raw.replace("text/plain", "message/disposition-notification"),
            raw.replace("--report--", ""),
            raw.replace("Human text", &"x".repeat(REPORT_LIMIT)),
        ] {
            assert!(displayed(&invalid).is_none());
        }
    }

    #[test]
    fn ambiguous_fields_and_non_display_dispositions_fail_closed() {
        for invalid in [
            FIELDS.replace("displayed", "deleted"),
            FIELDS.replace("displayed", "displayed/forwarded"),
            FIELDS.replace("manual-action", "something"),
            FIELDS.replace("MDN-sent-manually", "unknown"),
            FIELDS.replace("rfc822", "unknown"),
            FIELDS.replace("user@", "a..b@"),
            FIELDS.replace("user@", "a@bad, user@"),
            FIELDS.replace("user@", "u\u{202e}ser@"),
            FIELDS.replace("A.12@", "A..12@"),
            FIELDS.replace("<A.12@example.test>", "A.12@example.test"),
            FIELDS.replace("A.12@", "id@sender.test> <A.12@"),
            format!("{FIELDS}\r\nfinal-recipient: rfc822; user@example.test"),
            format!("{FIELDS}\r\nOriginal-Recipient: rfc822; other@example.test"),
            format!("{FIELDS}\r\nOriginal-Message-ID: <other@example.test>"),
            format!("{FIELDS}\r\nDisposition: automatic-action/MDN-sent-automatically; deleted"),
            format!("{FIELDS}\r\n\r\n{FIELDS}"),
            format!("{FIELDS}\r\nStatus: 5.1.1"),
        ] {
            assert!(displayed(report(&invalid)).is_none());
        }
    }
}
