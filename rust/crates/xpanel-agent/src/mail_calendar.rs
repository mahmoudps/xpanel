//! A mailbox's calendars in its account's Radicale store, the one devices sync. Reads come from
//! the launcher's store page; every write is a CalDAV request to the account's own Radicale over
//! its root-only socket, so Radicale writes as the account, inside the account's store, exactly
//! as it does for a device. The principal is the mailbox's service user id.

use std::time::Duration;

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err_detail;
use crate::mail_ops::ResolvedMailbox;
use crate::ports::now_iso_millis_utc;
use crate::state_store::FileDesiredStateStore;

pub const CALDAV_SOCKET_DIR: &str = "/run/xpanel-caldav";
const STORE_PATH: &str = "/.xpanel/store";
const DEFAULT_CALENDAR: &str = "calendar";
const DEFAULT_COLOR: &str = "#2563eb";
const ZONEINFO: &str = "/usr/share/zoneinfo";
const MAX_REPLY_BYTES: usize = 7 * 1024 * 1024;
const MAX_STORE_PAGES: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(30);
const X_TIMEZONE: &str = "{urn:xpanel:dav}timezone";
const X_CREATED: &str = "{urn:xpanel:dav}created";
/// A calendar's grants as JSON. A share also sets `{urn:xpanel:dav}grantees` to the service user
/// ids they name; the launcher's store page lists a collection to each principal in it.
const X_SHARES: &str = "{urn:xpanel:dav}shares";
const LIMIT_SHARES: usize = 100;
const LIMIT_CALENDARS: usize = 25;
const LIMIT_EVENTS: usize = 10_000;
const LIMIT_ICS_BYTES: usize = 256 * 1024;
const LIMIT_CALENDAR_BYTES: usize = 6 * 1024 * 1024;

pub(crate) fn refuse(code: ErrorCode, msg: &str) -> XpanelError {
    xpanel_err_detail(code, msg, &[("stateChanged", json!(false))])
}

pub(crate) fn invalid(msg: &str) -> XpanelError {
    refuse(ErrorCode::Validation, msg)
}

fn unavailable() -> XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "the calendar store is not available",
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("dav_store_unavailable")),
        ],
    )
}

fn write_refused(status: u16) -> XpanelError {
    if status == 412 {
        return xpanel_err_detail(
            ErrorCode::Conflict,
            "the item changed on another device; reload before saving",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("dav_item_changed")),
            ],
        );
    }
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "the calendar store refused the change",
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("dav_write_refused")),
            ("status", json!(status)),
        ],
    )
}

// ---- the account's Radicale ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavRequest {
    pub method: &'static str,
    pub path: String,
    pub body: Option<(String, &'static str)>,
    pub if_match: Option<String>,
    pub if_none_match: bool,
}

#[derive(Debug)]
pub struct DavReply {
    pub status: u16,
    pub etag: Option<String>,
    pub body: String,
}

/// The request bytes; the principal is named the way nginx names it for a device.
pub fn request_bytes(principal: &str, r: &DavRequest) -> Vec<u8> {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nX-Remote-User: {principal}\r\nConnection: close\r\n",
        r.method, r.path
    );
    let body = r.body.as_ref().map_or("", |(b, _)| b.as_str());
    if let Some((_, ct)) = &r.body {
        head.push_str(&format!("Content-Type: {ct}; charset=utf-8\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    if let Some(tag) = &r.if_match {
        head.push_str(&format!("If-Match: {tag}\r\n"));
    }
    if r.if_none_match {
        head.push_str("If-None-Match: *\r\n");
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

pub fn parse_reply(raw: &[u8]) -> Result<DavReply> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(unavailable)?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(unavailable)?;
    let mut etag = None;
    let mut chunked = false;
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "etag" => etag = Some(v.trim().to_owned()),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    let mut body = raw[split + 4..].to_vec();
    if chunked {
        let mut out = Vec::new();
        let mut rest = body.as_slice();
        while let Some(end) = rest.windows(2).position(|w| w == b"\r\n") {
            let size = usize::from_str_radix(
                String::from_utf8_lossy(&rest[..end])
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim(),
                16,
            )
            .map_err(|_| unavailable())?;
            rest = &rest[end + 2..];
            if size == 0 || rest.len() < size {
                break;
            }
            out.extend_from_slice(&rest[..size]);
            rest = rest.get(size + 2..).unwrap_or_default();
        }
        body = out;
    }
    Ok(DavReply {
        status,
        etag,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

async fn exchange(user: &str, principal: &str, r: &DavRequest) -> Result<DavReply> {
    let socket = format!("{CALDAV_SOCKET_DIR}/{user}.sock");
    // No socket means this host never set up the account's calendar service: a missing
    // component, not an outage. A socket that refuses or stalls is the outage.
    if !std::path::Path::new(&socket).exists() {
        return Err(xpanel_err_detail(
            ErrorCode::EngineUnavailable,
            "the calendar and contacts service is not set up for this account on this server",
            &[
                ("reason", json!("host_gated")),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    let run = async {
        let mut stream = tokio::net::UnixStream::connect(&socket).await.ok()?;
        stream.write_all(&request_bytes(principal, r)).await.ok()?;
        let mut raw = Vec::new();
        let mut chunk = [0u8; 16384];
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if raw.len() > MAX_REPLY_BYTES {
                return None;
            }
        }
        Some(raw)
    };
    let raw = tokio::time::timeout(TIMEOUT, run)
        .await
        .ok()
        .flatten()
        .ok_or_else(unavailable)?;
    parse_reply(&raw)
}

// ---- reading the store -----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Collection {
    pub name: String,
    pub props: Map<String, Value>,
    pub items: Vec<(String, String)>,
}

/// Every collection of the store pages the launcher serves, with its owner's principal: the
/// principal's own and those shared with it.
fn grouped(pages: Vec<Value>) -> Result<Vec<(String, Collection)>> {
    let mut out: Vec<(String, Collection)> = Vec::new();
    for mut page in pages {
        let Value::Array(list) = page["collections"].take() else {
            return Err(unavailable());
        };
        for mut c in list {
            if !c["props"]["tag"].is_string() {
                continue;
            }
            let owner = c["owner"].as_str().ok_or_else(unavailable)?.to_owned();
            let name = c["name"].as_str().ok_or_else(unavailable)?.to_owned();
            let (items, props) = (c["items"].take(), c["props"].take());
            let text = |v: Value| match v {
                Value::String(s) => Some(s),
                _ => None,
            };
            let items = match items {
                Value::Array(items) => items,
                _ => Vec::new(),
            };
            let items = items
                .into_iter()
                .filter_map(|mut i| Some((text(i["href"].take())?, text(i["text"].take())?)));
            // a collection continued on the next page gathers its items in one place
            match out.iter_mut().find(|(o, x)| *o == owner && x.name == name) {
                Some((_, x)) => x.items.extend(items),
                None => out.push((
                    owner,
                    Collection {
                        name,
                        props: match props {
                            Value::Object(props) => props,
                            _ => Map::new(),
                        },
                        items: items.collect(),
                    },
                )),
            }
        }
    }
    Ok(out)
}

/// The principal's own collections (calendars, address books, task lists).
fn own_collections(pages: Vec<Value>, principal: &str) -> Result<Vec<Collection>> {
    Ok(grouped(pages)?
        .into_iter()
        .filter(|(owner, _)| owner == principal)
        .map(|(_, c)| c)
        .collect())
}

/// Every collection the principal sees, with its owner: its own and those shared with it.
pub(crate) async fn read_visible(user: &str, principal: &str) -> Result<Vec<(String, Collection)>> {
    grouped(read_pages(user, principal).await?)
}

pub(crate) async fn read_store(user: &str, principal: &str) -> Result<Vec<Collection>> {
    own_collections(read_pages(user, principal).await?, principal)
}

async fn read_pages(user: &str, principal: &str) -> Result<Vec<Value>> {
    let mut pages = Vec::new();
    let mut path = STORE_PATH.to_owned();
    for _ in 0..MAX_STORE_PAGES {
        let reply = exchange(
            user,
            principal,
            &DavRequest {
                method: "GET",
                path: path.clone(),
                body: None,
                if_match: None,
                if_none_match: false,
            },
        )
        .await?;
        if reply.status != 200 {
            return Err(unavailable());
        }
        let page: Value = serde_json::from_str(&reply.body).map_err(|_| unavailable())?;
        let next = page["next"].as_str().map(str::to_owned);
        pages.push(page);
        match next {
            Some(n) if n.bytes().all(|b| b.is_ascii_hexdigit()) => {
                path = format!("{STORE_PATH}?after={n}");
            }
            Some(_) => return Err(unavailable()),
            None => return Ok(pages),
        }
    }
    Err(xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        "this mailbox store is too large to open here",
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("dav_store_too_large")),
        ],
    ))
}

// ---- iCalendar -------------------------------------------------------------------------------

pub(crate) fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if (raw.starts_with(' ') || raw.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&raw[1..]);
            }
        } else if !raw.is_empty() {
            lines.push(raw.to_owned());
        }
    }
    lines
}

/// `NAME;PARAMS:VALUE` as name, params and value.
pub(crate) fn split_line(line: &str) -> Option<(String, &str, &str)> {
    let mut quoted = false;
    let colon = line.char_indices().find_map(|(i, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        (c == ':' && !quoted).then_some(i)
    })?;
    let (left, value) = (&line[..colon], &line[colon + 1..]);
    let (name, params) = left.split_once(';').unwrap_or((left, ""));
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some((name.to_ascii_uppercase(), params, value))
}

pub(crate) fn decode_text(v: &str) -> String {
    let mut out = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn encode_text(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace("\r\n", "\n")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

fn clean_line(v: &str, max: usize) -> String {
    let s: String = v.chars().filter(|c| !c.is_control()).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().take(max).collect()
}

/// Folds a content line at 75 octets, on character boundaries.
pub(crate) fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out
}

/// The first VEVENT that is not an override of one occurrence: its lines at depth 0.
fn master_event(text: &str) -> Option<Vec<String>> {
    let lines = unfold(text);
    let mut i = 0;
    let mut first = None;
    while i < lines.len() {
        if lines[i].eq_ignore_ascii_case("BEGIN:VEVENT") {
            let mut depth = 0;
            let mut own = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let u = lines[j].to_ascii_uppercase();
                if u.starts_with("BEGIN:") {
                    depth += 1;
                } else if u.starts_with("END:") {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                } else if depth == 0 {
                    own.push(lines[j].clone());
                }
                j += 1;
            }
            let is_override = own
                .iter()
                .any(|l| split_line(l).is_some_and(|(n, _, _)| n == "RECURRENCE-ID"));
            if !is_override {
                return Some(own);
            }
            first.get_or_insert(own);
            i = j;
        }
        i += 1;
    }
    first
}

pub fn valid_timestamp(v: &str) -> bool {
    let b = v.as_bytes();
    let date_ok = |d: &[u8]| {
        d.len() == 8 && d.iter().all(u8::is_ascii_digit) && {
            let m = (d[4] - b'0') * 10 + (d[5] - b'0');
            let day = (d[6] - b'0') * 10 + (d[7] - b'0');
            (1..=12).contains(&m) && (1..=31).contains(&day)
        }
    };
    match b.len() {
        8 => date_ok(b),
        15 | 16 => {
            date_ok(&b[..8])
                && b[8] == b'T'
                && b[9..15].iter().all(u8::is_ascii_digit)
                && (b.len() == 15 || b[15] == b'Z')
        }
        _ => false,
    }
}

/// One event as the calendar page shows it; null for an item without a usable event.
pub fn parse_event(text: &str, id: &str, fallback_zone: &str) -> Option<Value> {
    let lines = master_event(text)?;
    let mut props: Vec<(String, String, String)> = Vec::new();
    for l in &lines {
        if let Some((n, p, v)) = split_line(l)
            && !props.iter().any(|(x, _, _)| *x == n)
        {
            props.push((n, p.to_owned(), v.to_owned()));
        }
    }
    let get = |n: &str| props.iter().find(|(x, _, _)| x == n);
    let (_, start_params, dtstart) = get("DTSTART")?;
    if !valid_timestamp(dtstart) {
        return None;
    }
    let dtend = get("DTEND")
        .map(|(_, _, v)| v.clone())
        .filter(|v| valid_timestamp(v) && v.len() == dtstart.len() && v >= dtstart)
        .unwrap_or_else(|| dtstart.clone());
    let zone = if dtstart.ends_with('Z') {
        "UTC".to_owned()
    } else {
        start_params
            .split(';')
            .find_map(|p| p.strip_prefix("TZID="))
            .map(|z| z.trim_matches('"').to_owned())
            .filter(|z| valid_zone_name(z))
            .unwrap_or_else(|| fallback_zone.to_owned())
    };
    let text_of = |n: &str, max: usize| {
        get(n)
            .map(|(_, _, v)| clean_line(&decode_text(v), max))
            .unwrap_or_default()
    };
    let summary = text_of("SUMMARY", 300);
    let description: String = get("DESCRIPTION")
        .map(|(_, _, v)| {
            decode_text(v)
                .chars()
                .filter(|c| *c == '\n' || !c.is_control())
                .take(5000)
                .collect()
        })
        .unwrap_or_default();
    Some(json!({
        "id": id,
        "uid": get("UID").map(|(_, _, v)| clean_line(v, 512)).filter(|u| !u.is_empty()).unwrap_or_else(|| id.to_owned()),
        "summary": if summary.is_empty() { "Untitled event".to_owned() } else { summary },
        "description": description.trim(),
        "location": text_of("LOCATION", 500),
        "dtstart": dtstart, "dtend": dtend, "timezone": zone,
    }))
}

/// A panel-made item name is its event id; a device's is hashed into the same shape.
pub fn item_id(collection: &str, href: &str) -> String {
    let stem = href
        .strip_suffix(".ics")
        .unwrap_or(href)
        .to_ascii_lowercase();
    if uuid::Uuid::parse_str(&stem).is_ok_and(|u| u.hyphenated().to_string() == stem) {
        return stem;
    }
    let h = sha256_hex(format!("{collection}\0{href}").as_bytes());
    format!(
        "{}-{}-4{}-8{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

pub fn valid_zone_name(z: &str) -> bool {
    !z.is_empty()
        && z.len() <= 100
        && z.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
        })
}

/// The UTC offset in seconds a TZif file gives for `at` (seconds since the epoch).
pub fn tzif_offset(data: &[u8], at: i64) -> Option<i32> {
    let be32 = |o: usize| Some(u32::from_be_bytes(data.get(o..o + 4)?.try_into().ok()?));
    if data.get(..4)? != b"TZif" {
        return None;
    }
    let counts = |base: usize| -> Option<[usize; 6]> {
        let mut c = [0usize; 6];
        for (i, v) in c.iter_mut().enumerate() {
            *v = be32(base + 20 + i * 4)? as usize;
        }
        Some(c)
    };
    // isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt
    let [isut, isstd, leap, timecnt, typecnt, charcnt] = counts(0)?;
    let (base, tsize) = if data[4] >= b'2' {
        let v1 = 44 + timecnt * 5 + typecnt * 6 + charcnt + leap * 8 + isstd + isut;
        (v1, 8)
    } else {
        (0, 4)
    };
    let [_, _, _, timecnt, typecnt, _] = counts(base)?;
    let times = base + 44;
    let idx = times + timecnt * tsize;
    let types = idx + timecnt;
    let mut pick = 0usize;
    for i in 0..timecnt {
        let o = times + i * tsize;
        let t = if tsize == 8 {
            i64::from_be_bytes(data.get(o..o + 8)?.try_into().ok()?)
        } else {
            i64::from(be32(o)? as i32)
        };
        if t > at {
            break;
        }
        pick = *data.get(idx + i)? as usize;
    }
    if pick >= typecnt {
        return None;
    }
    let o = types + pick * 6;
    Some(i32::from_be_bytes(data.get(o..o + 4)?.try_into().ok()?))
}

fn local_seconds(v: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| v.get(r)?.parse::<i64>().ok();
    let date = time::Date::from_calendar_date(
        n(0..4)? as i32,
        time::Month::try_from(n(4..6)? as u8).ok()?,
        n(6..8)? as u8,
    )
    .ok()?;
    let (h, m, s) = if v.len() > 8 {
        (n(9..11)?, n(11..13)?, n(13..15)?)
    } else {
        (0, 0, 0)
    };
    Some(date.midnight().assume_utc().unix_timestamp() + h * 3600 + m * 60 + s)
}

/// A fixed-offset VTIMEZONE for `zone` at the event's start, from the host's time zone data.
// shortcut: one offset per event, the one at its start; an event that crosses a change of offset
// shows the start's offset on devices. Upgrade when events repeat from the panel.
fn timezone_block(zone: &str, local: &str) -> Result<Vec<String>> {
    let data = std::fs::read(format!("{ZONEINFO}/{zone}"))
        .map_err(|_| invalid("timezone is not recognized"))?;
    let at = local_seconds(local).ok_or_else(|| invalid("DTSTART is not a valid calendar date"))?;
    let first = tzif_offset(&data, at).ok_or_else(|| invalid("timezone is not recognized"))?;
    let offset = tzif_offset(&data, at - i64::from(first)).unwrap_or(first);
    let mins = offset / 60;
    let text = format!(
        "{}{:02}{:02}",
        if mins < 0 { '-' } else { '+' },
        mins.abs() / 60,
        mins.abs() % 60
    );
    Ok(vec![
        "BEGIN:VTIMEZONE".into(),
        format!("TZID:{zone}"),
        "BEGIN:STANDARD".into(),
        "DTSTART:19700101T000000".into(),
        format!("TZOFFSETFROM:{text}"),
        format!("TZOFFSETTO:{text}"),
        "END:STANDARD".into(),
        "END:VTIMEZONE".into(),
    ])
}

fn date_line(name: &str, v: &str, zone: &str) -> String {
    if v.len() == 8 {
        format!("{name};VALUE=DATE:{v}")
    } else if v.ends_with('Z') {
        format!("{name}:{v}")
    } else if zone == "UTC" {
        format!("{name}:{v}Z")
    } else {
        format!("{name};TZID={zone}:{v}")
    }
}

fn needs_zone(v: &str, zone: &str) -> bool {
    v.len() > 8 && !v.ends_with('Z') && zone != "UTC"
}

fn stamp() -> String {
    let n = OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        n.year(),
        n.month() as u8,
        n.day(),
        n.hour(),
        n.minute(),
        n.second()
    )
}

/// An event a caller sends: bounded text, iCalendar timestamps and a known time zone.
pub fn event_input(body: &Value, fallback_zone: &str) -> Result<Value> {
    let m = body
        .as_object()
        .ok_or_else(|| invalid("calendar event must be an object"))?;
    if let Some(k) = m.keys().find(|k| {
        ![
            "summary",
            "description",
            "location",
            "dtstart",
            "dtend",
            "timezone",
            "expectedRevision",
        ]
        .contains(&k.as_str())
    }) {
        return Err(invalid(&format!("unsupported calendar event field {k}")));
    }
    let text = |k: &str, max: usize, multiline: bool| -> Result<String> {
        let v = match m.get(k) {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s.as_str(),
            _ => return Err(invalid(&format!("{k} must be bounded text"))),
        };
        if v.len() > max
            || v.chars()
                .any(|c| c.is_control() && !(multiline && (c == '\n' || c == '\r')))
        {
            return Err(invalid(&format!("{k} must be bounded text")));
        }
        Ok(v.replace("\r\n", "\n").trim().to_owned())
    };
    let summary = text("summary", 300, false)?;
    if summary.is_empty() {
        return Err(invalid("summary is required"));
    }
    let dtstart = text("dtstart", 16, false)?;
    let dtend = match text("dtend", 16, false)? {
        e if e.is_empty() => dtstart.clone(),
        e => e,
    };
    if !valid_timestamp(&dtstart) || !valid_timestamp(&dtend) {
        return Err(invalid(
            "DTSTART and DTEND must use the iCalendar timestamp format",
        ));
    }
    if dtstart.len() != dtend.len() || dtend < dtstart {
        return Err(invalid(
            "DTEND must match the DTSTART form and may not precede it",
        ));
    }
    let zone = match text("timezone", 100, false)? {
        z if z.is_empty() => fallback_zone.to_owned(),
        z => z,
    };
    if zone != "UTC" && !valid_zone_name(&zone) {
        return Err(invalid("timezone must be an IANA identifier"));
    }
    Ok(json!({
        "summary": summary, "description": text("description", 5000, true)?,
        "location": text("location", 500, false)?,
        "dtstart": dtstart, "dtend": dtend, "timezone": zone,
    }))
}

fn event_properties(e: &Value) -> Vec<String> {
    let s = |k: &str| e[k].as_str().unwrap_or_default();
    let mut out = vec![
        format!("SUMMARY:{}", encode_text(s("summary"))),
        date_line("DTSTART", s("dtstart"), s("timezone")),
        date_line("DTEND", s("dtend"), s("timezone")),
    ];
    if !s("description").is_empty() {
        out.push(format!("DESCRIPTION:{}", encode_text(s("description"))));
    }
    if !s("location").is_empty() {
        out.push(format!("LOCATION:{}", encode_text(s("location"))));
    }
    out
}

fn zone_lines(e: &Value) -> Result<Vec<String>> {
    let (start, zone) = (
        e["dtstart"].as_str().unwrap_or(""),
        e["timezone"].as_str().unwrap_or("UTC"),
    );
    if needs_zone(start, zone) {
        timezone_block(zone, start)
    } else {
        Ok(Vec::new())
    }
}

pub fn render_event(e: &Value, uid: &str, zone: Vec<String>) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".into(),
        "PRODID:-//xPanel//xMail//EN".into(),
    ];
    lines.extend(zone);
    lines.push("BEGIN:VEVENT".into());
    lines.push(format!("UID:{}", encode_text(uid)));
    lines.push(format!("DTSTAMP:{}", stamp()));
    lines.extend(event_properties(e));
    lines.extend(["END:VEVENT".to_owned(), "END:VCALENDAR".into()]);
    lines
        .iter()
        .map(|l| fold(l))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n"
}

/// Writes the event's own fields into the stored item and keeps everything else in it: alarms,
/// attendees, repeat rules and the overrides of single occurrences.
pub fn rewrite_event(source: &str, after: &Value, zone: Vec<String>) -> String {
    let blocks = unfold(source);
    let name = |b: &str| split_line(b).map(|(n, _, _)| n).unwrap_or_default();
    let mut range = None;
    let mut i = 0;
    while i < blocks.len() && range.is_none() {
        if blocks[i].eq_ignore_ascii_case("BEGIN:VEVENT") {
            let (mut depth, mut close, mut over) = (0, i + 1, false);
            while close < blocks.len() {
                let u = blocks[close].to_ascii_uppercase();
                if u.starts_with("BEGIN:") {
                    depth += 1;
                } else if u.starts_with("END:") {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                } else if depth == 0 && name(&blocks[close]) == "RECURRENCE-ID" {
                    over = true;
                }
                close += 1;
            }
            if over {
                i = close;
            } else {
                range = Some((i, close));
            }
        }
        i += 1;
    }
    let uid = master_event(source)
        .and_then(|l| {
            l.iter().find_map(|x| {
                split_line(x)
                    .filter(|(n, _, _)| n == "UID")
                    .map(|(_, _, v)| v.to_owned())
            })
        })
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let Some((start, end)) = range else {
        return render_event(after, &uid, zone);
    };
    const REPLACED: &[&str] = &[
        "DTSTAMP",
        "SUMMARY",
        "DESCRIPTION",
        "LOCATION",
        "DTSTART",
        "DTEND",
        "DURATION",
    ];
    let mut kept = Vec::new();
    let mut depth = 0i32;
    for b in &blocks[start + 1..end] {
        let u = b.to_ascii_uppercase();
        if u.starts_with("BEGIN:") {
            depth += 1;
        } else if u.starts_with("END:") {
            depth -= 1;
        } else if depth == 0 && REPLACED.contains(&name(b).as_str()) {
            continue;
        }
        kept.push(b.clone());
    }
    let tz_known = zone
        .get(1)
        .is_some_and(|tzid| blocks.iter().any(|b| b == tzid));
    let mut out: Vec<String> = blocks[..start].to_vec();
    if !tz_known {
        out.extend(zone);
    }
    out.push(blocks[start].clone());
    out.extend(kept);
    out.push(format!("DTSTAMP:{}", stamp()));
    out.extend(event_properties(after));
    out.extend(blocks[end..].iter().cloned());
    out.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
}

/// The VTIMEZONE and VEVENT components of an iCalendar file, each VEVENT grouped by UID with
/// its overrides, as whole items to store.
pub fn split_import(ics: &str) -> Result<Vec<String>> {
    let lines = unfold(ics);
    if !lines
        .first()
        .is_some_and(|l| l.eq_ignore_ascii_case("BEGIN:VCALENDAR"))
    {
        return Err(invalid("the file is not an iCalendar file"));
    }
    let mut zones: Vec<String> = Vec::new();
    let mut events: Vec<(String, Vec<String>)> = Vec::new();
    let mut i = 1;
    while i < lines.len() {
        let u = lines[i].to_ascii_uppercase();
        if let Some(kind) = u.strip_prefix("BEGIN:") {
            let kind = kind.to_owned();
            let mut depth = 0;
            let mut j = i + 1;
            while j < lines.len() {
                let x = lines[j].to_ascii_uppercase();
                if x.starts_with("BEGIN:") {
                    depth += 1;
                } else if x.starts_with("END:") {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                j += 1;
            }
            let block = lines[i..=j.min(lines.len() - 1)].to_vec();
            match kind.as_str() {
                "VTIMEZONE" => zones.extend(block),
                "VEVENT" => {
                    let uid = block
                        .iter()
                        .find_map(|l| {
                            split_line(l)
                                .filter(|(n, _, _)| n == "UID")
                                .map(|(_, _, v)| v.to_owned())
                        })
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    match events.iter_mut().find(|(u, _)| *u == uid) {
                        Some((_, b)) => b.extend(block),
                        None => events.push((uid, block)),
                    }
                }
                _ => {}
            }
            i = j;
        }
        i += 1;
    }
    Ok(events
        .into_iter()
        .map(|(_, block)| {
            let mut out = vec![
                "BEGIN:VCALENDAR".to_owned(),
                "VERSION:2.0".into(),
                "PRODID:-//xPanel//xMail//EN".into(),
            ];
            out.extend(zones.iter().cloned());
            out.extend(block);
            out.push("END:VCALENDAR".into());
            out.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
        })
        .collect())
}

pub(crate) fn xml_escape(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The collection properties a calendar change sets, as CalDAV XML.
pub fn props_xml(
    name: Option<&str>,
    color: Option<&str>,
    zone: Option<&str>,
    created: Option<&str>,
) -> String {
    let mut p = String::new();
    if let Some(n) = name {
        p.push_str(&format!("<D:displayname>{}</D:displayname>", xml_escape(n)));
    }
    if let Some(c) = color {
        p.push_str(&format!(
            "<I:calendar-color>{}</I:calendar-color>",
            xml_escape(c)
        ));
    }
    if let Some(z) = zone {
        p.push_str(&format!("<X:timezone>{}</X:timezone>", xml_escape(z)));
    }
    if let Some(c) = created {
        p.push_str(&format!("<X:created>{}</X:created>", xml_escape(c)));
    }
    p
}

fn calendar_input(
    body: &Value,
    create: bool,
) -> Result<(Option<String>, Option<String>, Option<String>)> {
    let m = body
        .as_object()
        .ok_or_else(|| invalid("calendar must be an object"))?;
    if let Some(k) = m
        .keys()
        .find(|k| !["name", "color", "timezone", "expectedRevision"].contains(&k.as_str()))
    {
        return Err(invalid(&format!("unsupported calendar field {k}")));
    }
    let field = |k: &str, max: usize| -> Result<Option<String>> {
        match m.get(k) {
            None => Ok(None),
            Some(Value::String(s))
                if s.len() <= max && !s.chars().any(char::is_control) && !s.trim().is_empty() =>
            {
                Ok(Some(s.trim().to_owned()))
            }
            _ => Err(invalid(&format!("{k} must be bounded text"))),
        }
    };
    let name = field("name", 128)?;
    let color = field("color", 80)?;
    if let Some(c) = &color
        && !(c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit()))
        && !(c.starts_with("oklch(")
            && c.ends_with(')')
            && c[6..c.len() - 1]
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b == b' '))
    {
        return Err(invalid("color must be a HEX or OKLCH value"));
    }
    let zone = field("timezone", 100)?;
    if let Some(z) = &zone
        && z != "UTC"
        && !(valid_zone_name(z) && std::path::Path::new(&format!("{ZONEINFO}/{z}")).is_file())
    {
        return Err(invalid("timezone is not recognized"));
    }
    if create && name.is_none() {
        return Err(invalid("name is required"));
    }
    Ok((name, color, zone))
}

// ---- the calendar page -----------------------------------------------------------------------

pub(crate) fn prop<'a>(c: &'a Collection, k: &str) -> Option<&'a str> {
    c.props.get(k).and_then(Value::as_str)
}

/// The grants a calendar holds: `{principal, granteeAuthority, permission, sharedAt}` each.
fn shares_of(c: &Collection) -> Vec<Value> {
    prop(c, X_SHARES)
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|g| {
            g["principal"].is_string()
                && g["sharedAt"].is_string()
                && matches!(g["permission"].as_str(), Some("read" | "read-write"))
        })
        .collect()
}

/// A grant still reaches its mailbox: the address belongs to the same email service user of
/// the account that it named when the calendar was shared.
fn effective(grant: &Value, peers: &[Session]) -> bool {
    peers.iter().any(|p| {
        grant["principal"] == p.mailbox.as_str()
            && grant["granteeAuthority"]["serviceUserId"] == p.principal.as_str()
    })
}

/// A calendar a mailbox sees: one of its own, or one another mailbox of its account shared with
/// it. Every write goes to the owner's store path as the owner, the only principal Radicale lets
/// write there.
pub(crate) struct Cal {
    id: String,
    owner: Session,
    /// The grantee's permission; `None` for the owner.
    grant: Option<String>,
    c: Collection,
}

impl Cal {
    fn own(s: &Session, c: Collection) -> Cal {
        Cal {
            id: c.name.clone(),
            owner: s.clone(),
            grant: None,
            c,
        }
    }

    fn can_write(&self) -> bool {
        self.grant.as_deref().is_none_or(|g| g == "read-write")
    }

    fn require_write(&self) -> Result<()> {
        if self.can_write() {
            Ok(())
        } else {
            Err(refuse(ErrorCode::Forbidden, "calendar share is read-only"))
        }
    }

    fn require_owner(&self) -> Result<()> {
        match self.grant {
            None => Ok(()),
            Some(_) => Err(refuse(
                ErrorCode::Forbidden,
                "only the calendar owner may manage this calendar",
            )),
        }
    }
}

fn calendar_view(cal: &Cal, peers: &[Session]) -> Value {
    let c = &cal.c;
    let zone = prop(c, X_TIMEZONE).unwrap_or("UTC");
    let mut events: Vec<Value> = c
        .items
        .iter()
        .filter_map(|(href, text)| parse_event(text, &item_id(&c.name, href), zone))
        .collect();
    events.sort_by(|a, b| a["dtstart"].as_str().cmp(&b["dtstart"].as_str()));
    let revision = sha256_hex(
        json!({ "owner": cal.owner.principal, "name": c.name, "props": c.props, "items": c.items })
            .to_string()
            .as_bytes(),
    );
    // A grantee sees that the calendar is shared with it, not with whom else.
    let shares: Vec<Value> = match cal.grant {
        Some(_) => Vec::new(),
        None => shares_of(c)
            .iter()
            .map(|g| json!({ "principal": g["principal"], "permission": g["permission"], "sharedAt": g["sharedAt"], "effective": effective(g, peers) }))
            .collect(),
    };
    json!({
        "id": cal.id,
        "owner": cal.owner.mailbox,
        "name": prop(c, "D:displayname").unwrap_or(&c.name),
        "color": prop(c, "ICAL:calendar-color").unwrap_or(DEFAULT_COLOR),
        "timezone": zone,
        "revision": revision,
        "storedBytes": c.items.iter().map(|(_, t)| t.len()).sum::<usize>(),
        "canWrite": cal.can_write(),
        "canManage": cal.grant.is_none(),
        "createdAt": prop(c, X_CREATED).unwrap_or("1970-01-01T00:00:00.000Z"),
        "events": events,
        "shares": shares,
    })
}

fn workspace(cals: &[Cal], mailbox: &str, peers: &[Session]) -> Value {
    let views: Vec<Value> = cals.iter().map(|c| calendar_view(c, peers)).collect();
    // Only the mailbox's own calendars bind a new calendar's revision.
    let revs: Vec<&Value> = cals
        .iter()
        .zip(&views)
        .filter(|(c, _)| c.grant.is_none())
        .map(|(_, v)| &v["revision"])
        .collect();
    json!({
        "context": { "mailbox": mailbox },
        "calendars": views,
        "revision": sha256_hex(json!([mailbox, revs]).to_string().as_bytes()),
        "limits": { "calendars": LIMIT_CALENDARS, "events": LIMIT_EVENTS, "shares": LIMIT_SHARES,
            "icsBytes": LIMIT_ICS_BYTES, "calendarBytes": LIMIT_CALENDAR_BYTES },
        "application": { "status": "dav_store", "nativeApplied": true, "syncVerified": false },
    })
}

#[derive(Clone)]
pub struct Session {
    pub(crate) user: String,
    pub(crate) principal: String,
    pub(crate) mailbox: String,
}

pub(crate) fn is_tag(c: &Collection, tag: &str) -> bool {
    c.props.get("tag").and_then(Value::as_str) == Some(tag)
}

/// `calendar`, `tasks` or `addressbook`: a calendar collection that holds no events is a task list.
pub(crate) fn kind_of(c: &Collection) -> Option<&'static str> {
    if is_tag(c, "VADDRESSBOOK") {
        return Some("addressbook");
    }
    if !is_tag(c, "VCALENDAR") {
        return None;
    }
    let comps = prop(c, "C:supported-calendar-component-set").unwrap_or("VEVENT");
    Some(if comps.split(',').any(|x| x.trim() == "VEVENT") {
        "calendar"
    } else {
        "tasks"
    })
}

impl Session {
    async fn calendars(&self) -> Result<Vec<Cal>> {
        Ok(read_store(&self.user, &self.principal)
            .await?
            .into_iter()
            .filter(|c| kind_of(c) == Some("calendar"))
            .map(|c| Cal::own(self, c))
            .collect())
    }

    async fn calendar(&self, id: &str) -> Result<Cal> {
        self.calendars()
            .await?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| refuse(ErrorCode::NotFound, "calendar not found"))
    }

    /// The mailbox's calendars and those `peers` (the email service users of its account)
    /// shared with it.
    async fn visible(&self, peers: &[Session]) -> Result<Vec<Cal>> {
        let pages = read_pages(&self.user, &self.principal).await?;
        Ok(visible_calendars(self, grouped(pages)?, peers))
    }

    async fn find(&self, id: &str, peers: &[Session]) -> Result<Cal> {
        self.visible(peers)
            .await?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| refuse(ErrorCode::NotFound, "calendar not found"))
    }

    pub(crate) async fn send(&self, r: DavRequest, ok: &[u16]) -> Result<DavReply> {
        let reply = exchange(&self.user, &self.principal, &r).await?;
        if ok.contains(&reply.status) {
            Ok(reply)
        } else {
            Err(write_refused(reply.status))
        }
    }

    pub(crate) fn path(&self, collection: &str, item: Option<&str>) -> String {
        match item {
            Some(i) => format!("/{}/{collection}/{i}", self.principal),
            None => format!("/{}/{collection}/", self.principal),
        }
    }

    async fn put_item(
        &self,
        collection: &str,
        href: &str,
        text: String,
        if_match: Option<String>,
    ) -> Result<()> {
        let new = if_match.is_none();
        self.send(
            DavRequest {
                method: "PUT",
                path: self.path(collection, Some(href)),
                body: Some((text, "text/calendar")),
                if_match,
                if_none_match: new,
            },
            &[200, 201, 204],
        )
        .await
        .map(|_| ())
    }
}

fn check_revision(body: &Value, current: &Value, required: bool) -> Result<()> {
    match body.get("expectedRevision").and_then(Value::as_str) {
        None if !required => Ok(()),
        Some(r) if Some(r) == current.as_str() => Ok(()),
        Some(r) if r.len() == 64 => Err(refuse(
            ErrorCode::Conflict,
            "calendar changed; reload and review before retrying",
        )),
        _ => Err(invalid("expectedRevision is required")),
    }
}

fn calendar_id(payload: &Value) -> Result<String> {
    payload["id"]
        .as_str()
        .or_else(|| payload["calendarId"].as_str())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && !id.starts_with('.')
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid("calendar identifier is invalid"))
}

/// The calendars among `all` (a store read of `s`) that `s` sees: its own, and each one a peer
/// owns whose grants name this mailbox and its service user.
fn visible_calendars(s: &Session, all: Vec<(String, Collection)>, peers: &[Session]) -> Vec<Cal> {
    all.into_iter()
        .filter(|(_, c)| kind_of(c) == Some("calendar"))
        .filter_map(|(owner, c)| {
            if owner == s.principal {
                return Some(Cal::own(s, c));
            }
            let from = peers.iter().find(|p| p.principal == owner)?;
            let grant = shares_of(&c).into_iter().find(|g| grants_session(g, s))?;
            Some(Cal {
                id: item_id(&owner, &c.name),
                owner: from.clone(),
                grant: grant["permission"].as_str().map(str::to_owned),
                c,
            })
        })
        .collect()
}

/// The PROPPATCH body that grants (or revokes) one mailbox of the account access to `cal`, after
/// the owner, revision, address and capacity checks. Grants name the grantee's service user, so a
/// mailbox deleted and made again under the same address does not inherit them.
fn share_change(
    cal: &Cal,
    body: &Value,
    revoke: bool,
    peers: &[Session],
    account_id: &str,
    now: &str,
) -> Result<String> {
    cal.require_owner()?;
    check_revision(body, &calendar_view(cal, peers)["revision"], true)?;
    let shares = grant_change(
        shares_of(&cal.c),
        body,
        revoke,
        &cal.owner.mailbox,
        peers,
        account_id,
        now,
    )?;
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:propertyupdate xmlns:D=\"DAV:\" xmlns:X=\"urn:xpanel:dav\"><D:set><D:prop><X:shares>{}</X:shares><X:grantees>{}</X:grantees></D:prop></D:set></D:propertyupdate>",
        xml_escape(&Value::Array(shares.clone()).to_string()),
        xml_escape(&grantees_of(&shares))
    ))
}

/// `shares` with one mailbox of the account granted read or read-write access (or revoked),
/// after the body, address and capacity checks. Shared by calendars and contacts.
pub(crate) fn grant_change(
    mut shares: Vec<Value>,
    body: &Value,
    revoke: bool,
    owner_mailbox: &str,
    peers: &[Session],
    account_id: &str,
    now: &str,
) -> Result<Vec<Value>> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON body is required"))?;
    if obj
        .keys()
        .any(|k| !["principal", "permission", "expectedRevision"].contains(&k.as_str()))
    {
        return Err(invalid(
            "only principal, permission and expectedRevision are accepted",
        ));
    }
    let address = |p: &str| {
        p.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.is_empty()
                && !p
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '/' | '\\'))
                && !domain.contains('@')
        })
    };
    let principal = obj
        .get("principal")
        .and_then(Value::as_str)
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| p.len() <= 254 && address(p) && *p != owner_mailbox)
        .ok_or_else(|| invalid("share principal must be another mailbox"))?;
    let at = shares
        .iter()
        .position(|g| g["principal"] == principal.as_str());
    if revoke {
        if let Some(at) = at {
            shares.remove(at);
        }
        return Ok(shares);
    }
    let permission = match obj.get("permission") {
        None => "read",
        Some(v) => v
            .as_str()
            .filter(|p| matches!(*p, "read" | "read-write"))
            .ok_or_else(|| invalid("share permission must be read or read-write"))?,
    };
    let target = peers
        .iter()
        .find(|p| p.mailbox == principal)
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "share target mailbox not found in account",
            )
        })?;
    let grant = json!({
        "principal": principal,
        "granteeAuthority": { "accountId": account_id, "serviceUserId": target.principal, "mailbox": principal },
        "permission": permission,
        "sharedAt": now,
    });
    match at {
        Some(at) => shares[at] = grant,
        None if shares.len() >= LIMIT_SHARES => {
            return Err(refuse(ErrorCode::LimitExceeded, "sharing capacity reached"));
        }
        None => shares.push(grant),
    }
    Ok(shares)
}

/// The service user ids grants name, for the store page to list the collection to them.
pub(crate) fn grantees_of<'a>(grants: impl IntoIterator<Item = &'a Value>) -> String {
    let mut ids: Vec<&str> = grants
        .into_iter()
        .filter_map(|g| g["granteeAuthority"]["serviceUserId"].as_str())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids.join(",")
}

/// Whether `grant` names the mailbox of session `s` and its service user.
pub(crate) fn grants_session(grant: &Value, s: &Session) -> bool {
    grant["principal"] == s.mailbox.as_str()
        && grant["granteeAuthority"]["serviceUserId"] == s.principal.as_str()
}

async fn create_calendar(s: &Session, body: &Value) -> Result<Value> {
    let (name, color, zone) = calendar_input(body, true)?;
    let cals = s.calendars().await?;
    check_revision(body, &workspace(&cals, &s.mailbox, &[])["revision"], false)?;
    if cals.len() >= LIMIT_CALENDARS {
        return Err(refuse(
            ErrorCode::LimitExceeded,
            "the mailbox has the most calendars it may hold",
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<C:mkcalendar xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\" xmlns:I=\"http://apple.com/ns/ical/\" xmlns:X=\"urn:xpanel:dav\"><D:set><D:prop>{}<C:supported-calendar-component-set><C:comp name=\"VEVENT\"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>",
        props_xml(
            name.as_deref(),
            Some(color.as_deref().unwrap_or(DEFAULT_COLOR)),
            Some(zone.as_deref().unwrap_or("UTC")),
            Some(&now_iso_millis_utc())
        )
    );
    s.send(
        DavRequest {
            method: "MKCALENDAR",
            path: s.path(&id, None),
            body: Some((xml, "application/xml")),
            if_match: None,
            if_none_match: false,
        },
        &[201],
    )
    .await?;
    Ok(json!({ "calendar": calendar_view(&s.calendar(&id).await?, &[]) }))
}

async fn update_calendar(s: &Session, id: &str, body: &Value, peers: &[Session]) -> Result<Value> {
    let (name, color, zone) = calendar_input(body, false)?;
    let cal = s.calendar(id).await?;
    check_revision(body, &calendar_view(&cal, peers)["revision"], false)?;
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:propertyupdate xmlns:D=\"DAV:\" xmlns:I=\"http://apple.com/ns/ical/\" xmlns:X=\"urn:xpanel:dav\"><D:set><D:prop>{}</D:prop></D:set></D:propertyupdate>",
        props_xml(name.as_deref(), color.as_deref(), zone.as_deref(), None)
    );
    s.send(
        DavRequest {
            method: "PROPPATCH",
            path: s.path(id, None),
            body: Some((xml, "application/xml")),
            if_match: None,
            if_none_match: false,
        },
        &[207],
    )
    .await?;
    Ok(json!({ "calendar": calendar_view(&s.calendar(id).await?, peers) }))
}

async fn delete_calendar(s: &Session, id: &str, body: &Value) -> Result<Value> {
    if id == DEFAULT_CALENDAR {
        return Err(refuse(
            ErrorCode::Forbidden,
            "the default calendar cannot be deleted",
        ));
    }
    let cal = s.calendar(id).await?;
    check_revision(body, &calendar_view(&cal, &[])["revision"], false)?;
    s.send(
        DavRequest {
            method: "DELETE",
            path: s.path(id, None),
            body: None,
            if_match: None,
            if_none_match: false,
        },
        &[200, 204],
    )
    .await?;
    Ok(json!({ "deleted": true, "id": id }))
}

/// The DAV session of each email service user of `account`; the principal is its service user id.
pub(crate) fn account_sessions(
    store: &FileDesiredStateStore,
    account: &crate::ports::AccountRecord,
) -> Result<Vec<Session>> {
    Ok(store
        .read_snapshot()?
        .service_users
        .into_iter()
        .filter(|su| {
            su.account_id == account.account.id
                && su.services.email
                && uuid::Uuid::parse_str(&su.id).is_ok()
        })
        .map(|su| Session {
            user: account.account.username.clone(),
            principal: su.id,
            mailbox: su.login.to_ascii_lowercase(),
        })
        .collect())
}

/// One mailbox row of the owner's calendars page, or the reason its store could not be read.
async fn account_mailbox_view(s: &Session, peers: &[Session]) -> Value {
    let all = match read_store(&s.user, &s.principal).await {
        Ok(all) => all,
        Err(e) => {
            let reason = e
                .detail
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("dav_store_unavailable")
                .to_owned();
            return json!({ "mailbox": s.mailbox, "refused": reason });
        }
    };
    let cals: Vec<Cal> = all
        .iter()
        .filter(|c| kind_of(c) == Some("calendar"))
        .map(|c| Cal::own(s, c.clone()))
        .collect();
    let contacts = crate::mail_contacts::summary(&all);
    json!({
        "mailbox": s.mailbox,
        "revision": workspace(&cals, &s.mailbox, peers)["revision"],
        "calendars": cals.iter().map(|c| {
            let v = calendar_view(c, peers);
            let shares: Vec<Value> = shares_of(&c.c)
                .iter()
                .filter(|g| effective(g, peers))
                .map(|g| json!({ "mailbox": g["principal"], "permission": g["permission"] }))
                .collect();
            json!({
                "id": v["id"], "name": v["name"], "color": v["color"], "timezone": v["timezone"],
                "eventCount": v["events"].as_array().map_or(0, Vec::len), "shares": shares,
            })
        }).collect::<Vec<_>>(),
        "contacts": contacts,
        "canCreateCalendar": cals.len() < LIMIT_CALENDARS,
    })
}

/// `collaboration.*`: the account owner's view of every mailbox's calendars, and calendar changes
/// made for one mailbox. A change names the mailbox and carries that mailbox's revision.
pub async fn handle_account(
    store: &FileDesiredStateStore,
    account: &crate::ports::AccountRecord,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    let sessions = account_sessions(store, account)?;
    if op == "collaboration.get" {
        let mut mailboxes = Vec::with_capacity(sessions.len());
        // one store read at a time, so a large account does not open every store at once
        for s in &sessions {
            mailboxes.push(account_mailbox_view(s, &sessions).await);
        }
        return Ok(json!({
            "context": { "account": account.account.username },
            "mailboxes": mailboxes,
            "limits": { "calendars": LIMIT_CALENDARS },
            "application": { "status": "dav_store", "nativeApplied": true },
        }));
    }
    let body = payload
        .get("body")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("a JSON body is required"))?;
    let mailbox = body
        .get("mailbox")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| invalid("mailbox is required"))?;
    let s = sessions
        .iter()
        .find(|s| s.mailbox == mailbox)
        .ok_or_else(|| refuse(ErrorCode::NotFound, "mailbox not found"))?;
    let cals = s.calendars().await?;
    check_revision(
        &Value::Object(body.clone()),
        &workspace(&cals, &s.mailbox, &sessions)["revision"],
        true,
    )?;
    let mut change = body.clone();
    change.remove("mailbox");
    change.remove("expectedRevision");
    let change = Value::Object(change);
    match op {
        "collaboration.calendars.create" => create_calendar(s, &change).await,
        "collaboration.calendars.update" => {
            update_calendar(s, &calendar_id(payload)?, &change, &sessions).await
        }
        "collaboration.calendars.delete" => {
            delete_calendar(s, &calendar_id(payload)?, &change).await
        }
        _ => Err(invalid("unsupported calendar operation")),
    }
}

/// The DAV session of the signed-in mailbox.
pub(crate) fn mailbox_session(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<Session> {
    let snapshot = store.read_snapshot()?;
    let principal = snapshot
        .service_users
        .iter()
        .find(|su| {
            su.account_id == ctx.account.account.id
                && su.services.email
                && su.login.eq_ignore_ascii_case(&ctx.email)
        })
        .map(|su| su.id.clone())
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or_else(|| refuse(ErrorCode::NotFound, "mailbox not found"))?;
    Ok(Session {
        user: ctx.account.account.username.clone(),
        principal,
        mailbox: ctx.email.clone(),
    })
}

/// `webmail.calendars.*` for the signed-in mailbox.
pub async fn handle(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    let s = mailbox_session(store, ctx)?;
    // The email service users of the mailbox's account: who may share with whom.
    let peers = account_sessions(store, &ctx.account)?;
    let body = payload.get("body").unwrap_or(&Value::Null);
    match op {
        "webmail.calendars.list" => Ok(workspace(&s.visible(&peers).await?, &s.mailbox, &peers)),
        "webmail.calendars.read" => Ok(
            json!({ "calendar": calendar_view(&s.find(&calendar_id(payload)?, &peers).await?, &peers) }),
        ),
        "webmail.calendars.create" => create_calendar(&s, body).await,
        "webmail.calendars.update" | "webmail.calendars.delete" => {
            let id = calendar_id(payload)?;
            s.find(&id, &peers).await?.require_owner()?;
            if op == "webmail.calendars.update" {
                update_calendar(&s, &id, body, &peers).await
            } else {
                delete_calendar(&s, &id, body).await
            }
        }
        "webmail.calendars.share" | "webmail.calendars.unshare" => {
            let id = calendar_id(payload)?;
            let cal = s.find(&id, &peers).await?;
            let change = share_change(
                &cal,
                body,
                op == "webmail.calendars.unshare",
                &peers,
                &ctx.account.account.id,
                &now_iso_millis_utc(),
            )?;
            s.send(
                DavRequest {
                    method: "PROPPATCH",
                    path: s.path(&cal.c.name, None),
                    body: Some((change, "application/xml")),
                    if_match: None,
                    if_none_match: false,
                },
                &[207],
            )
            .await?;
            Ok(json!({ "calendar": calendar_view(&s.find(&id, &peers).await?, &peers) }))
        }
        "webmail.calendars.events.list" => {
            let cal = s.find(&calendar_id(payload)?, &peers).await?;
            Ok(json!({ "events": calendar_view(&cal, &peers)["events"] }))
        }
        "webmail.calendars.events.create"
        | "webmail.calendars.events.update"
        | "webmail.calendars.events.delete" => {
            let id = calendar_id(payload)?;
            let shared = s.find(&id, &peers).await?;
            shared.require_write()?;
            let view = calendar_view(&shared, &peers);
            check_revision(body, &view["revision"], true)?;
            // a grantee's change is written to the owner's calendar, as the owner
            let (w, cal, name) = (&shared.owner, &shared.c, shared.c.name.as_str());
            let zone = prop(cal, X_TIMEZONE).unwrap_or("UTC");
            let event_id = if op == "webmail.calendars.events.create" {
                if cal.items.len() >= LIMIT_EVENTS {
                    return Err(refuse(
                        ErrorCode::LimitExceeded,
                        "the calendar holds the most events it may",
                    ));
                }
                let event = event_input(body, zone)?;
                let event_id = uuid::Uuid::new_v4().to_string();
                w.put_item(
                    name,
                    &format!("{event_id}.ics"),
                    render_event(&event, &event_id, zone_lines(&event)?),
                    None,
                )
                .await?;
                event_id
            } else {
                let event_id = payload["eventId"]
                    .as_str()
                    .ok_or_else(|| invalid("calendar event identifier is invalid"))?;
                let (href, _) = cal
                    .items
                    .iter()
                    .find(|(h, t)| {
                        item_id(name, h) == event_id && parse_event(t, event_id, zone).is_some()
                    })
                    .ok_or_else(|| refuse(ErrorCode::NotFound, "calendar event not found"))?;
                let current = w
                    .send(
                        DavRequest {
                            method: "GET",
                            path: w.path(name, Some(href)),
                            body: None,
                            if_match: None,
                            if_none_match: false,
                        },
                        &[200],
                    )
                    .await?;
                if op == "webmail.calendars.events.delete" {
                    w.send(
                        DavRequest {
                            method: "DELETE",
                            path: w.path(name, Some(href)),
                            body: None,
                            if_match: current.etag,
                            if_none_match: false,
                        },
                        &[200, 204],
                    )
                    .await?;
                    return Ok(
                        json!({ "calendar": calendar_view(&s.find(&id, &peers).await?, &peers) }),
                    );
                }
                let event = event_input(body, zone)?;
                let etag = current.etag.ok_or_else(unavailable)?;
                w.put_item(
                    name,
                    href,
                    rewrite_event(&current.body, &event, zone_lines(&event)?),
                    Some(etag),
                )
                .await?;
                event_id.to_owned()
            };
            let calendar = calendar_view(&s.find(&id, &peers).await?, &peers);
            let event = calendar["events"]
                .as_array()
                .and_then(|e| e.iter().find(|e| e["id"] == event_id.as_str()).cloned())
                .unwrap_or(Value::Null);
            Ok(json!({ "calendar": calendar, "event": event }))
        }
        "webmail.calendars.import" => {
            let id = calendar_id(payload)?;
            let ics = body["ics"]
                .as_str()
                .ok_or_else(|| invalid("ics is required"))?;
            if ics.len() > LIMIT_ICS_BYTES {
                return Err(refuse(
                    ErrorCode::LimitExceeded,
                    "the iCalendar file exceeds 256 KiB",
                ));
            }
            let shared = s.find(&id, &peers).await?;
            shared.require_write()?;
            check_revision(body, &calendar_view(&shared, &peers)["revision"], false)?;
            let items = split_import(ics)?;
            if shared.c.items.len() + items.len() > LIMIT_EVENTS {
                return Err(refuse(
                    ErrorCode::LimitExceeded,
                    "the calendar holds the most events it may",
                ));
            }
            let mut imported = 0;
            for text in items {
                match shared
                    .owner
                    .put_item(
                        &shared.c.name,
                        &format!("{}.ics", uuid::Uuid::new_v4()),
                        text,
                        None,
                    )
                    .await
                {
                    Ok(()) => imported += 1,
                    Err(e) if imported == 0 => return Err(e),
                    Err(e) => {
                        return Err(xpanel_err_detail(
                            e.code,
                            format!(
                                "{imported} events were imported before the store refused the rest: {}",
                                e.message
                            ),
                            &[
                                ("stateChanged", json!(true)),
                                ("importedCount", json!(imported)),
                            ],
                        ));
                    }
                }
            }
            Ok(
                json!({ "calendar": calendar_view(&s.find(&id, &peers).await?, &peers), "importedCount": imported }),
            )
        }
        "webmail.calendars.export" => {
            let id = calendar_id(payload)?;
            let cal = s.find(&id, &peers).await?.c;
            let mut lines = vec![
                "BEGIN:VCALENDAR".to_owned(),
                "VERSION:2.0".into(),
                "PRODID:-//xPanel//xMail//EN".into(),
            ];
            let mut count = 0;
            for (_, text) in &cal.items {
                let body = unfold(text);
                let inner = body
                    .iter()
                    .skip(1)
                    .take(body.len().saturating_sub(2))
                    .filter(|l| {
                        let u = l.to_ascii_uppercase();
                        !u.starts_with("VERSION:")
                            && !u.starts_with("PRODID:")
                            && !u.starts_with("CALSCALE:")
                            && !u.starts_with("METHOD:")
                    });
                count += body
                    .iter()
                    .filter(|l| l.eq_ignore_ascii_case("BEGIN:VEVENT"))
                    .count();
                lines.extend(inner.cloned());
            }
            lines.push("END:VCALENDAR".into());
            let ics = lines
                .iter()
                .map(|l| fold(l))
                .collect::<Vec<_>>()
                .join("\r\n")
                + "\r\n";
            Ok(json!({ "calendarId": id, "ics": ics, "eventsCount": count }))
        }
        _ => Err(refuse(
            ErrorCode::NotFound,
            "unsupported calendar operation",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_account_without_a_calendar_socket_is_host_gated_not_an_outage() {
        let r = DavRequest {
            method: "PROPFIND",
            path: "/p/".into(),
            body: None,
            if_match: None,
            if_none_match: false,
        };
        let err = exchange("nosuchaccount", "p", &r).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::EngineUnavailable);
        assert_eq!(err.detail["reason"], json!("host_gated"));
    }

    #[test]
    fn requests_name_the_principal_and_preconditions() {
        let r = DavRequest {
            method: "PUT",
            path: "/p/cal/x.ics".into(),
            body: Some(("BEGIN:VCALENDAR\r\n".into(), "text/calendar")),
            if_match: Some("\"e1\"".into()),
            if_none_match: false,
        };
        let raw = String::from_utf8(request_bytes("p", &r)).unwrap();
        assert!(raw.starts_with("PUT /p/cal/x.ics HTTP/1.1\r\n"));
        assert!(raw.contains("X-Remote-User: p\r\n") && raw.contains("If-Match: \"e1\"\r\n"));
        assert!(
            raw.contains("Content-Length: 17\r\n") && raw.ends_with("\r\n\r\nBEGIN:VCALENDAR\r\n")
        );
        let reply = parse_reply(b"HTTP/1.0 201 Created\r\nETag: \"abc\"\r\n\r\n").unwrap();
        assert_eq!(
            (reply.status, reply.etag.as_deref()),
            (201, Some("\"abc\""))
        );
        let chunked = parse_reply(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap();
        assert_eq!(chunked.body, "abcde");
    }

    const DEVICE_ITEM: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dev-1\r\nDTSTART;TZID=Europe/Berlin:20261201T090000\r\nDTEND;TZID=Europe/Berlin:20261201T100000\r\nSUMMARY:Stand\r\n up\r\nRRULE:FREQ=DAILY\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:dev-1\r\nRECURRENCE-ID:20261202T090000\r\nDTSTART:20261202T100000\r\nSUMMARY:Moved\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn device_items_parse_and_keep_their_extra_lines_when_rewritten() {
        let id = item_id("calendar", "dev-1.ics");
        assert_eq!(id, item_id("calendar", "dev-1.ics"));
        assert_eq!(id.len(), 36);
        let e = parse_event(DEVICE_ITEM, &id, "UTC").unwrap();
        assert_eq!(e["summary"], "Standup");
        assert_eq!(e["timezone"], "Europe/Berlin");
        assert_eq!(e["dtend"], "20261201T100000");
        let after = event_input(
            &json!({ "summary": "Daily, sync", "dtstart": "20261201T093000", "dtend": "20261201T100000", "timezone": "Europe/Berlin" }),
            "UTC",
        )
        .unwrap();
        let out = rewrite_event(DEVICE_ITEM, &after, Vec::new());
        assert!(out.contains("RRULE:FREQ=DAILY") && out.contains("TRIGGER:-PT5M"));
        assert!(
            out.contains("SUMMARY:Daily\\, sync")
                && out.contains("DTSTART;TZID=Europe/Berlin:20261201T093000")
        );
        assert!(out.contains("RECURRENCE-ID:20261202T090000") && out.contains("SUMMARY:Moved"));
        assert_eq!(out.matches("SUMMARY:").count(), 2);
        assert_eq!(
            parse_event(&out, &id, "UTC").unwrap()["summary"],
            "Daily, sync"
        );
    }

    #[test]
    fn events_are_checked_and_rendered() {
        for bad in [
            json!({ "summary": "", "dtstart": "20261201" }),
            json!({ "summary": "x", "dtstart": "20261301" }),
            json!({ "summary": "x", "dtstart": "20261201T100000", "dtend": "20261201" }),
            json!({ "summary": "x", "dtstart": "20261202", "dtend": "20261201" }),
            json!({ "summary": "x", "dtstart": "20261201", "timezone": "../../etc/passwd" }),
            json!({ "summary": "x", "dtstart": "20261201", "attendees": [] }),
        ] {
            assert!(event_input(&bad, "UTC").is_err(), "{bad}");
        }
        let e = event_input(
            &json!({ "summary": "All day", "dtstart": "20261224", "description": "a\nb" }),
            "UTC",
        )
        .unwrap();
        let ics = render_event(&e, "u-1", Vec::new());
        assert!(
            ics.contains("DTSTART;VALUE=DATE:20261224\r\n")
                && ics.contains("DESCRIPTION:a\\nb\r\n")
        );
        assert!(ics.contains("UID:u-1\r\n") && ics.ends_with("END:VCALENDAR\r\n"));
        let long = fold(&format!("SUMMARY:{}", "é".repeat(60)));
        assert!(long.split("\r\n").all(|l| l.len() <= 75));
    }

    #[test]
    fn imports_split_into_one_item_per_event_with_their_zones() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:X\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261201T090000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:b\r\nDTSTART:20261202\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID:20261208T090000Z\r\nDTSTART:20261208T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let items = split_import(ics).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.contains("TZID:X")));
        assert_eq!(items[0].matches("BEGIN:VEVENT").count(), 2);
        assert!(split_import("hello").is_err());
    }

    #[test]
    fn offsets_come_from_tzif_transitions() {
        // a TZif v1 file: one transition at t=1000 from type 0 (+3600) to type 1 (+7200)
        let mut d = b"TZif".to_vec();
        d.extend([0u8; 16]);
        for c in [0u32, 0, 0, 1, 2, 0] {
            d.extend(c.to_be_bytes());
        }
        d.extend(1000i32.to_be_bytes());
        d.push(1);
        for off in [3600i32, 7200] {
            d.extend(off.to_be_bytes());
            d.extend([0u8, 0]);
        }
        assert_eq!(tzif_offset(&d, 999), Some(3600));
        assert_eq!(tzif_offset(&d, 1000), Some(7200));
        assert_eq!(tzif_offset(b"nope", 0), None);
        assert!(valid_zone_name("America/Argentina/Buenos_Aires") && !valid_zone_name("a/../b"));
    }

    #[test]
    fn the_store_page_yields_only_the_principals_collections() {
        let pages = vec![json!({ "collections": [
            { "owner": "p", "name": "calendar", "props": { "tag": "VCALENDAR", "D:displayname": "Work" },
              "items": [{ "href": "a.ics", "text": DEVICE_ITEM }] },
            { "owner": "p", "name": "addressbook", "props": { "tag": "VADDRESSBOOK" }, "items": [] },
            { "owner": "q", "name": "calendar", "props": { "tag": "VCALENDAR" }, "items": [] },
        ], "omitted": 0, "next": null })];
        let all = own_collections(pages, "p").unwrap();
        assert_eq!(all.len(), 2, "the other principal's calendar is not listed");
        let me = Session {
            user: "u".into(),
            principal: "p".into(),
            mailbox: "a@x.test".into(),
        };
        let cals: Vec<Cal> = all
            .into_iter()
            .filter(|c| is_tag(c, "VCALENDAR"))
            .map(|c| Cal::own(&me, c))
            .collect();
        assert_eq!(cals.len(), 1);
        let view = workspace(&cals, "a@x.test", &[]);
        assert_eq!(view["calendars"][0]["name"], "Work");
        assert_eq!(view["calendars"][0]["events"][0]["summary"], "Standup");
        assert!(props_xml(Some("<b>"), None, None, None).contains("&lt;b&gt;"));
    }

    fn mailbox(principal: &str, address: &str) -> Session {
        Session {
            user: "acct".into(),
            principal: principal.into(),
            mailbox: address.into(),
        }
    }

    fn shared_store(grantee_id: &str, permission: &str) -> Vec<(String, Collection)> {
        let grants = json!([{ "principal": "a@x.test", "permission": permission, "sharedAt": "2026-12-16T10:00:00.000Z",
            "granteeAuthority": { "accountId": "acc", "serviceUserId": grantee_id, "mailbox": "a@x.test" } }]);
        let props = |extra: Value| {
            let mut m = json!({ "tag": "VCALENDAR", "D:displayname": "Team" });
            m.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            m.as_object().unwrap().clone()
        };
        vec![
            (
                "p".into(),
                Collection {
                    name: "calendar".into(),
                    props: props(json!({})),
                    items: vec![],
                },
            ),
            (
                "q".into(),
                Collection {
                    name: "calendar".into(),
                    props: props(
                        json!({ X_SHARES: grants.to_string(), "{urn:xpanel:dav}grantees": grantee_id }),
                    ),
                    items: vec![("e.ics".into(), DEVICE_ITEM.into())],
                },
            ),
        ]
    }

    #[test]
    fn a_shared_calendar_is_seen_only_by_its_grantee_and_written_as_its_owner() {
        let (me, owner) = (mailbox("p", "a@x.test"), mailbox("q", "b@x.test"));
        let peers = vec![me.clone(), owner.clone()];
        let cals = visible_calendars(&me, shared_store("p", "read"), &peers);
        assert_eq!(cals.len(), 2);
        let shared = &cals[1];
        assert_eq!(shared.id, item_id("q", "calendar"));
        assert_ne!(
            shared.id, cals[0].id,
            "two default calendars keep distinct ids"
        );
        let view = calendar_view(shared, &peers);
        assert_eq!(view["owner"], "b@x.test");
        assert_eq!(view["canWrite"], json!(false));
        assert_eq!(view["canManage"], json!(false));
        assert_eq!(
            view["shares"],
            json!([]),
            "a grantee does not see the other grants"
        );
        assert_eq!(view["events"][0]["summary"], "Standup");
        assert_eq!(
            shared.require_write().unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            shared.require_owner().unwrap_err().code,
            ErrorCode::Forbidden
        );
        // The write path is the owner's collection, requested as the owner.
        assert_eq!(shared.owner.principal, "q");
        assert_eq!(
            shared.owner.path(&shared.c.name, Some("e.ics")),
            "/q/calendar/e.ics"
        );

        let rw = visible_calendars(&me, shared_store("p", "read-write"), &peers);
        assert!(rw[1].can_write() && rw[1].require_owner().is_err());
        // A grant for another service user under the same address, or from a mailbox outside the
        // account, shows nothing.
        assert_eq!(
            visible_calendars(&me, shared_store("other", "read"), &peers).len(),
            1
        );
        assert_eq!(
            visible_calendars(&me, shared_store("p", "read"), std::slice::from_ref(&me)).len(),
            1
        );
        // The owner sees its grants and whether each still reaches its mailbox.
        let own = visible_calendars(&owner, shared_store("p", "read")[1..].to_vec(), &peers);
        let v = calendar_view(&own[0], &peers);
        assert_eq!(v["shares"][0]["principal"], "a@x.test");
        assert_eq!(v["shares"][0]["effective"], true);
        assert_eq!(
            calendar_view(&own[0], std::slice::from_ref(&owner))["shares"][0]["effective"],
            false
        );
    }

    #[test]
    fn share_changes_are_checked_and_name_the_grantee_service_user() {
        let (me, owner) = (mailbox("p", "a@x.test"), mailbox("q", "b@x.test"));
        let peers = vec![me.clone(), owner.clone()];
        let cal =
            visible_calendars(&owner, shared_store("p", "read")[1..].to_vec(), &peers).remove(0);
        let rev = calendar_view(&cal, &peers)["revision"].clone();
        let change = |body: Value, revoke: bool| {
            share_change(
                &cal,
                &body,
                revoke,
                &peers,
                "acc",
                "2026-12-16T11:00:00.000Z",
            )
        };

        let xml = change(
            json!({ "principal": " A@X.test ", "permission": "read-write", "expectedRevision": rev }),
            false,
        )
        .unwrap();
        let inner = |tag: &str| {
            let open = format!("<X:{tag}>");
            let from = xml.find(&open).unwrap() + open.len();
            xml[from..from + xml[from..].find("</").unwrap()].to_owned()
        };
        assert_eq!(inner("grantees"), "p");
        assert!(
            !xml.contains("\"principal\""),
            "the JSON is escaped inside the XML"
        );
        let grants: Value = serde_json::from_str(
            &inner("shares")
                .replace("&quot;", "\"")
                .replace("&amp;", "&"),
        )
        .unwrap();
        assert_eq!(
            grants.as_array().unwrap().len(),
            1,
            "a new grant replaces the old one"
        );
        assert_eq!(grants[0]["permission"], "read-write");
        assert_eq!(grants[0]["granteeAuthority"]["serviceUserId"], "p");
        assert_eq!(grants[0]["granteeAuthority"]["accountId"], "acc");

        let revoked = change(
            json!({ "principal": "a@x.test", "expectedRevision": rev }),
            true,
        )
        .unwrap();
        assert!(
            revoked.contains("<X:shares>[]</X:shares><X:grantees></X:grantees>"),
            "{revoked}"
        );

        for (body, code) in [
            (
                json!({ "principal": "a@x.test", "expectedRevision": "0".repeat(64) }),
                ErrorCode::Conflict,
            ),
            (json!({ "principal": "a@x.test" }), ErrorCode::Validation),
            (
                json!({ "principal": "b@x.test", "expectedRevision": rev }),
                ErrorCode::Validation,
            ),
            (
                json!({ "principal": "no one", "expectedRevision": rev }),
                ErrorCode::Validation,
            ),
            (
                json!({ "principal": "c@x.test", "expectedRevision": rev }),
                ErrorCode::NotFound,
            ),
            (
                json!({ "principal": "a@x.test", "permission": "owner", "expectedRevision": rev }),
                ErrorCode::Validation,
            ),
            (
                json!({ "principal": "a@x.test", "grantee": "x", "expectedRevision": rev }),
                ErrorCode::Validation,
            ),
        ] {
            assert_eq!(
                change(body.clone(), false).unwrap_err().code,
                code,
                "{body}"
            );
        }
        // A grantee cannot change the calendar's grants.
        let theirs = visible_calendars(&me, shared_store("p", "read-write"), &peers).remove(1);
        let err = share_change(
            &theirs,
            &json!({ "principal": "b@x.test" }),
            false,
            &peers,
            "acc",
            "now",
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }
}
