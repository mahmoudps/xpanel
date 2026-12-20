//! One advisory exchange with the provider the operator connected, or on
//! /run/xpanel-hermes/agent.sock. Either peer receives a closed summary, numbers and the operator's
//! action choices. It never receives a command channel.
use super::{MAX_ACTIONS, Summary, evidence::Evidence, unavailable};
use crate::{
    AppState, assistant,
    routes::ApiError,
    session::{now_ms, parse_iso_ms},
};
use nix::unistd::{getegid, geteuid};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::Path,
    time::Duration,
};
use tokio::{
    fs::symlink_metadata,
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use xpanel_core::{Locale, validation::has_control_chars};

const METRICS: [&str; 19] = [
    "logicalCpus",
    "load1",
    "load5",
    "load15",
    "memoryTotalMiB",
    "memoryAvailableMiB",
    "memoryUsedPercent",
    "swapTotalMiB",
    "swapUsedMiB",
    "swapUsedPercent",
    "diskTotalMiB",
    "diskAvailableMiB",
    "diskUsedPercent",
    "inodesUsedPercent",
    "cpuPressurePercent",
    "memoryPressurePercent",
    "ioPressurePercent",
    "failedServices",
    "uptimeSeconds",
];
const MAX_LINE: u64 = 8192;
pub(super) const LOCAL: &str = "local";

fn numbers(view: &Value) -> Option<Value> {
    let mut fields = Map::new();
    for key in METRICS {
        let value = &view[key];
        if value.is_null() {
            continue;
        }
        let valid = match key {
            "logicalCpus" | "memoryTotalMiB" | "diskTotalMiB" => value.as_u64()? > 0,
            "load1" | "load5" | "load15" => value.as_f64()? >= 0.0,
            _ if key.ends_with("Percent") => (0.0..=100.0).contains(&value.as_f64()?),
            _ => value.is_u64(),
        };
        if !valid {
            return None;
        }
        fields.insert(key.into(), value.clone());
    }
    for (total, part) in [
        ("memoryTotalMiB", "memoryAvailableMiB"),
        ("swapTotalMiB", "swapUsedMiB"),
        ("diskTotalMiB", "diskAvailableMiB"),
    ] {
        if let (Some(total), Some(part)) = (view[total].as_u64(), view[part].as_u64())
            && part > total
        {
            return None;
        }
    }
    if fields.is_empty() {
        return None;
    }
    fields.insert("missingMetrics".into(), json!(METRICS.len() - fields.len()));
    Some(Value::Object(fields))
}

pub(super) fn host_metrics(view: &Value) -> Result<Value, ApiError> {
    let observed = view["observedAt"]
        .as_str()
        .filter(|s| s.trim() == *s && (s.ends_with('Z') || s.ends_with("+00:00")))
        .and_then(parse_iso_ms)
        .ok_or_else(unavailable)?;
    if !(0..=300_000).contains(&(now_ms() - observed)) {
        return Err(unavailable());
    }
    numbers(view).ok_or_else(unavailable)
}

// systemd creates this directory beneath the root-controlled /run. The
// service owns it and the API's primary group can traverse but not modify it.
async fn socket_identity(dir: &Path, api_uid: u32, group: u32) -> Option<(u32, u64, u64)> {
    let parent = symlink_metadata(dir).await.ok()?;
    if !parent.is_dir()
        || parent.mode() & 0o7777 != 0o750
        || parent.uid() == 0
        || parent.uid() == api_uid
        || group == 0
        || parent.gid() != group
    {
        return None;
    }
    let socket = symlink_metadata(dir.join("agent.sock")).await.ok()?;
    if !socket.file_type().is_socket()
        || socket.mode() & 0o7777 != 0o660
        || socket.nlink() != 1
        || socket.uid() != parent.uid()
        || socket.gid() != group
        || socket.dev() != parent.dev()
    {
        return None;
    }
    Some((parent.uid(), parent.ino(), socket.ino()))
}

async fn connect(dir: &Path, api_uid: u32, group: u32) -> Option<UnixStream> {
    let identity = socket_identity(dir, api_uid, group).await?;
    let stream = UnixStream::connect(dir.join("agent.sock")).await.ok()?;
    let peer = xpanel_peer_identity::get_socket_peer_cred(stream.as_raw_fd()).ok()?;
    if peer.uid != identity.0
        || peer.gid != group
        || socket_identity(dir, api_uid, group).await? != identity
    {
        return None;
    }
    Some(stream)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    text: String,
    // Required even when the answer deliberately declines to select an action.
    choice: Value,
}

fn parse_reply(line: &[u8], count: usize) -> Option<(String, Option<usize>)> {
    let data = line.strip_suffix(b"\n")?;
    if line.len() > MAX_LINE as usize
        || !data.trim_ascii_start().starts_with(b"{")
        || data.iter().any(u8::is_ascii_control)
    {
        return None;
    }
    let Line { text, choice } = serde_json::from_slice(data).ok()?;
    if text.len() > 2048
        || text.trim().is_empty()
        || has_control_chars(&text)
        || text
            .chars()
            .any(|c| matches!(c, '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}'))
    {
        return None;
    }
    let index = if choice.is_null() {
        None
    } else {
        let index = usize::try_from(choice.as_u64()?).ok()?;
        if index >= count {
            return None;
        }
        Some(index)
    };
    Some((text, index))
}

fn question(
    summary: &Summary,
    evidence: &Evidence,
    actions: &[String],
    effects: &[&str],
    locale: Locale,
) -> Option<Value> {
    let host = &evidence.host;
    if (!host.is_null() && numbers(host).as_ref() != Some(host))
        || actions.len() > MAX_ACTIONS
        || actions.len() != effects.len()
        || actions.iter().any(|id| super::module(id).is_none())
    {
        return None;
    }
    Some(json!({
        "summary": summary, "host": host, "signals": evidence.signals,
        "actions": actions, "effects": effects, "language": locale.as_str()
    }))
}

async fn exchange(
    mut stream: UnixStream,
    question: &Value,
    count: usize,
) -> Option<(String, Option<usize>)> {
    let mut request = serde_json::to_vec(question).ok()?;
    request.push(b'\n');
    if request.len() > 16384 {
        return None;
    }
    stream.write_all(&request).await.ok()?;
    stream.shutdown().await.ok()?;
    let mut line = Vec::new();
    stream
        .take(MAX_LINE + 1)
        .read_to_end(&mut line)
        .await
        .ok()?;
    parse_reply(&line, count)
}

async fn local() -> Option<UnixStream> {
    let run = symlink_metadata("/run").await.ok()?;
    if !run.is_dir() || run.uid() != 0 || run.mode() & 0o022 != 0 {
        return None;
    }
    connect(
        Path::new("/run/xpanel-hermes"),
        geteuid().as_raw(),
        getegid().as_raw(),
    )
    .await
}

async fn health(mut stream: UnixStream) -> Option<()> {
    stream.write_all(b"{\"health\":true}\n").await.ok()?;
    stream.shutdown().await.ok()?;
    let mut reply = Vec::new();
    stream.take(64).read_to_end(&mut reply).await.ok()?;
    (reply == b"{\"ready\":true}\n").then_some(())
}

pub(super) async fn ready() -> bool {
    tokio::time::timeout(Duration::from_millis(800), async {
        health(local().await?).await
    })
    .await
    .is_ok_and(|result| result.is_some())
}

/// A review, who wrote it, and why the connected provider did not.
pub(super) struct Reply {
    pub text: String,
    pub index: Option<usize>,
    pub engine: &'static str,
    pub fallback: Option<&'static str>,
}

// Measurements leave the server only here, and only after the operator chose the provider for
// Hermes. An instance name can hold an account, so those units are not offered to it.
async fn provider(
    state: &AppState,
    principal: &str,
    question: &Value,
    actions: &[String],
    effects: &[&str],
) -> Option<(&'static str, Result<(String, Option<usize>), &'static str>)> {
    let offered: Vec<_> = actions
        .iter()
        .map(String::as_str)
        .zip(effects.iter().copied())
        .filter(|(id, _)| !id.contains('@'))
        .collect();
    let mut facts = question.clone();
    let fields = facts.as_object_mut()?;
    fields.remove("effects");
    fields.insert(
        "actions".into(),
        offered
            .iter()
            .map(|(id, effect)| ((*id).to_owned(), json!(effect)))
            .collect::<Map<_, _>>()
            .into(),
    );
    let names: Vec<_> = offered.iter().map(|(id, _)| *id).collect();
    let reply = assistant::consult(state, principal, &facts, &names).await?;
    let answer = reply.answer.and_then(|(text, action)| {
        let choice = action.map(|name| actions.iter().position(|id| *id == name));
        // The same limits hold for both peers.
        let line = format!("{}\n", json!({ "text": text, "choice": choice }));
        parse_reply(line.as_bytes(), actions.len()).ok_or("invalid")
    });
    Some((reply.provider.as_str(), answer))
}

pub(super) async fn advise(
    state: &AppState,
    principal: &str,
    summary: &Summary,
    evidence: &Evidence,
    actions: &[String],
    effects: &[&str],
    locale: Locale,
) -> Result<Reply, ApiError> {
    let question = question(summary, evidence, actions, effects, locale).ok_or_else(unavailable)?;
    let mut fallback = None;
    match provider(state, principal, &question, actions, effects).await {
        Some((engine, Ok((text, index)))) => {
            return Ok(Reply {
                text,
                index,
                engine,
                fallback,
            });
        }
        Some((_, Err(reason))) => fallback = Some(reason),
        None => {}
    }
    let (text, index) = tokio::time::timeout(Duration::from_secs(125), async {
        exchange(local().await?, &question, actions.len()).await
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(unavailable)?;
    Ok(Reply {
        text,
        index,
        engine: LOCAL,
        fallback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::format_ms_iso;

    fn summary() -> Summary {
        let report: Value = serde_json::from_str(include_str!(
            "../../../../../tests/ui/fixtures/ops-assistant.json"
        ))
        .unwrap();
        serde_json::from_value(report["summary"].clone()).unwrap()
    }

    #[test]
    fn only_fresh_numeric_measurements_cross_the_boundary() {
        let mut view = json!({
            "observedAt":format_ms_iso(now_ms()), "logicalCpus":4, "load5":0.1,
            "swapTotalMiB":0, "swapUsedPercent":null, "cpuPressurePercent":100.0,
            "failedServices":0, "ignored":"private", "other":7
        });
        assert_eq!(
            host_metrics(&view).unwrap(),
            json!({
                "logicalCpus":4,"load5":0.1,"swapTotalMiB":0,"cpuPressurePercent":100.0,
                "failedServices":0,"missingMetrics":14
            })
        );
        for key in METRICS {
            view[key] = json!(1);
        }
        assert_eq!(host_metrics(&view).unwrap()["missingMetrics"], 0);
        for (key, value) in [
            ("logicalCpus", json!(0)),
            ("load1", json!(-1)),
            ("load15", json!("1")),
            ("failedServices", json!(0.5)),
            ("ioPressurePercent", json!(101)),
            ("memoryAvailableMiB", json!(2)),
            ("diskAvailableMiB", json!(2)),
            ("swapUsedMiB", json!(2)),
            ("observedAt", json!(format_ms_iso(now_ms() - 301_000))),
            ("observedAt", json!(format_ms_iso(now_ms() + 60_000))),
            ("observedAt", json!(format!(" {}", format_ms_iso(now_ms())))),
            ("observedAt", Value::Null),
        ] {
            let mut bad = view.clone();
            bad[key] = value;
            assert!(host_metrics(&bad).is_err(), "{key}");
        }
        assert!(host_metrics(&json!({"observedAt":view["observedAt"],"load1":null})).is_err());
    }

    #[test]
    fn reply_requires_one_text_and_an_explicit_bounded_choice() {
        let reply = |text: &str, choice: Value| {
            let line = format!("{}\n", json!({"text":text,"choice":choice}));
            parse_reply(line.as_bytes(), 1)
        };
        assert_eq!(
            reply("المراجعة", json!(0)),
            Some(("المراجعة".into(), Some(0)))
        );
        assert_eq!(reply("ok", Value::Null), Some(("ok".into(), None)));
        assert!(reply(&"ن".repeat(1024), Value::Null).is_some());
        assert!(reply(&"ن".repeat(1025), Value::Null).is_none());
        for value in [
            json!(-1),
            json!(1),
            json!(0.0),
            json!("0"),
            json!(false),
            json!([]),
        ] {
            assert!(reply("ok", value).is_none());
        }
        for text in [
            "  ",
            "x\n",
            "a\u{061c}",
            "a\u{202e}",
            "a\u{2067}",
            "a\u{200b}",
        ] {
            assert!(reply(text, Value::Null).is_none());
        }
        for data in [
            "{\"text\":\"ok\",\"choice\":null}",
            "{\"text\":\"ok\"}\n",
            "{\"text\":\"ok\",\"choice\":null,\"choice\":0}\n",
            "{\"text\":\"ok\",\"choice\":null,\"action\":\"mail-retry\"}\n",
            "{\"text\":\"ok\",\"choice\":0}\n",
            "[\"ok\",null]\n",
        ] {
            assert!(parse_reply(data.as_bytes(), 0).is_none());
        }
    }

    #[tokio::test]
    async fn local_health_probe_requires_an_exact_reply_without_sending_measurements() {
        for reply in [
            "{\"ready\":true}\n",
            "{\"ready\":false}\n",
            "{\"ready\":true}\nextra",
            "",
        ] {
            let (client, mut peer) = UnixStream::pair().unwrap();
            let service = async {
                let mut bytes = vec![];
                peer.read_to_end(&mut bytes).await.unwrap();
                assert_eq!(bytes, b"{\"health\":true}\n");
                peer.write_all(reply.as_bytes()).await.unwrap();
                peer.shutdown().await.unwrap();
            };
            let (result, ()) = tokio::join!(health(client), service);
            assert_eq!(result.is_some(), reply == "{\"ready\":true}\n");
        }
    }

    #[tokio::test]
    async fn one_request_and_one_suggestion_over_a_socket_pair() {
        let summary = summary();
        let actions = vec!["mail-check".into(), "drift-check".into()];
        let host = json!({"logicalCpus":4, "missingMetrics":18});
        let mut evidence = Evidence {
            host: host.clone(),
            ..Evidence::default()
        };
        evidence
            .signals
            .insert("mail-check".into(), json!({"messages":3,"ageSeconds":1}));
        let effects = ["automatic", "approval"];
        let (client, mut peer) = UnixStream::pair().unwrap();
        let service = async {
            let mut bytes = vec![];
            peer.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes.pop(), Some(b'\n'));
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({
                    "summary":summary,"host":host,"signals":evidence.signals,
                    "actions":actions,"effects":effects,"language":"ar"
                })
            );
            peer.write_all(b"{\"text\":\"ok\",\"choice\":1}\n")
                .await
                .unwrap();
            peer.shutdown().await.unwrap();
        };
        let asked = question(&summary, &evidence, &actions, &effects, Locale::Ar).unwrap();
        let (answer, ()) = tokio::join!(exchange(client, &asked, actions.len()), service);
        assert_eq!(answer, Some(("ok".into(), Some(1))));
        evidence.host = json!({"logicalCpus":4,"missingMetrics":18,"extra":"private"});
        assert!(question(&summary, &evidence, &actions, &effects, Locale::En).is_none());
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(&vec![b'x'; MAX_LINE as usize + 1])
            .await
            .unwrap();
        let asked = question(&summary, &Evidence::default(), &[], &[], Locale::En).unwrap();
        assert!(exchange(client, &asked, 0).await.is_none());
    }

    #[tokio::test]
    async fn unix_peer_must_own_the_protected_runtime_directory_and_socket() {
        use std::{
            fs,
            os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
            path::PathBuf,
        };
        struct Runtime(PathBuf);
        impl Drop for Runtime {
            fn drop(&mut self) {
                for name in ["agent.sock", "alias"] {
                    let _ = fs::remove_file(self.0.join(name));
                }
                let _ = fs::remove_dir(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!("hermes-test-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o750).create(&path).unwrap();
        let runtime = Runtime(path);
        let dir = &runtime.0;
        let path = dir.join("agent.sock");
        let _listener = tokio::net::UnixListener::bind(&path).unwrap();
        let set =
            |p: &Path, mode| fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
        set(dir, 0o750);
        set(&path, 0o660);
        let uid = geteuid().as_raw();
        let group = getegid().as_raw();
        assert!(connect(dir, uid, group).await.is_none());
        let api = uid ^ 1;
        assert_eq!(
            connect(dir, api, group).await.is_some(),
            uid != 0 && group != 0
        );
        set(&path, 0o666);
        assert!(connect(dir, api, group).await.is_none());
        set(&path, 0o660);
        set(dir, 0o770);
        assert!(connect(dir, api, group).await.is_none());
        set(dir, 0o750);
        symlink(dir, dir.join("alias")).unwrap();
        assert!(connect(&dir.join("alias"), api, group).await.is_none());
        fs::rename(&path, dir.join("alias")).unwrap();
        symlink("alias", &path).unwrap();
        assert!(connect(dir, api, group).await.is_none());
    }
}
