use crate::mime::iso_utc_millis;
use crate::sendmail::{ensure_dir_700, write_file_600};
use hyper::Request;
use hyper::body::{Body, Bytes, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::future::poll_fn;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command as StdCommand, Stdio};
use std::task::{Context, Poll};
use std::time::{Duration as StdDuration, Instant};
use time::{OffsetDateTime, UtcOffset};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::process::Command as TokioCommand;
use url::Url;
use xpanel_lifecycle::safe_path;

pub const LOG_MAX: usize = 1024 * 1024;
pub const OUTPUT_MAX: usize = 64 * 1024;
pub const RECORDS_MAX: usize = 50;
pub const URL_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_TASKS_DIR: &str = "/etc/xpanel/tasks";
pub const DEFAULT_LOGS_DIR: &str = "/var/log/xpanel-tasks";

const SANITIZED_ENV: [(&str, &str); 3] = [
    (
        "PATH",
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    ),
    ("LC_ALL", "C"),
    ("HOME", "/root"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostTaskStep {
    pub argv: Option<Vec<String>>,
    pub url: Option<String>,
    /// Opened for the step, whose `{folder}` then is the open folder.
    pub folder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostTaskRetention {
    pub dir: String,
    pub keep: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostTaskTrigger {
    pub id: String,
    pub name: String,
    #[serde(rename = "match")]
    pub match_kind: String,
    pub value: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostTaskSpec {
    pub id: String,
    pub name: String,
    pub steps: Vec<HostTaskStep>,
    pub stamped: bool,
    pub returns: String,
    pub alert: bool,
    pub retention: Option<HostTaskRetention>,
    pub triggers: Vec<HostTaskTrigger>,
    pub refuse: Option<String>,
}

pub struct HostTaskOptions {
    pub tasks_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub now: Box<dyn FnMut() -> OffsetDateTime + Send>,
    pub sendmail: Box<dyn FnMut(&str) -> bool + Send>,
    pub start: Box<dyn FnMut(&str) -> bool + Send>,
}

impl Default for HostTaskOptions {
    fn default() -> Self {
        Self {
            tasks_dir: PathBuf::from(DEFAULT_TASKS_DIR),
            logs_dir: PathBuf::from(DEFAULT_LOGS_DIR),
            now: Box::new(OffsetDateTime::now_utc),
            sendmail: Box::new(default_sendmail),
            start: Box::new(default_systemctl_start),
        }
    }
}

fn default_sendmail(text: &str) -> bool {
    let mut cmd = StdCommand::new("/usr/sbin/sendmail");
    cmd.args(["-i", "root"])
        .env_clear()
        .envs(SANITIZED_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let stdin = child.stdin.take();
    let bytes = text.as_bytes();
    std::thread::scope(|s| {
        if let Some(mut pipe) = stdin {
            s.spawn(move || {
                let _ = pipe.write_all(bytes);
            });
        }
        wait_std_child(&mut child, StdDuration::from_secs(15))
    })
}

fn default_systemctl_start(unit: &str) -> bool {
    let mut cmd = StdCommand::new("/usr/bin/systemctl");
    cmd.args(["start", "--no-block", unit])
        .env_clear()
        .envs(SANITIZED_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    wait_std_child(&mut child, StdDuration::from_secs(15))
}

fn wait_std_child(child: &mut std::process::Child, timeout: StdDuration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(now)
                        .min(StdDuration::from_millis(10)),
                );
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

pub fn is_valid_task_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 12 && b.iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9'))
}

fn is_stamp_filename(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 20
        && b[..8].iter().all(|c| c.is_ascii_digit())
        && b[8] == b'T'
        && b[9..18].iter().all(|c| c.is_ascii_digit())
        && b[18] == b'Z'
        && b[19] == b'.'
}

pub fn stamp_of(date: OffsetDateTime) -> String {
    let dt = date.to_offset(UtcOffset::UTC);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}{:03}Z",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.millisecond()
    )
}

/// The declared return type is checked on the last output line.
pub fn return_result(returns: &str, output: &str) -> &'static str {
    if returns == "string" {
        return "ok";
    }
    let last = output.trim().rsplit('\n').next().unwrap_or("").trim();
    let valid = if returns == "integer" {
        is_integer_literal(last)
    } else {
        is_float_literal(last)
    };
    if valid { "ok" } else { "TYPE_MISMATCH" }
}

fn is_integer_literal(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let start = usize::from(b[0] == b'+' || b[0] == b'-');
    start < b.len() && b[start..].iter().all(|c| c.is_ascii_digit())
}

fn is_float_literal(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = usize::from(b[0] == b'+' || b[0] == b'-');
    if i >= b.len() {
        return false;
    }
    let mut int_digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        int_digits += 1;
        i += 1;
    }
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            frac_digits += 1;
            i += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

pub fn trigger_fires(trigger: &HostTaskTrigger, output: &str) -> bool {
    let text = output.trim();
    match trigger.match_kind.as_str() {
        "include" => text.contains(&trigger.value),
        "exclude" => !text.contains(&trigger.value),
        "equal" => text == trigger.value,
        "not-equal" => text != trigger.value,
        _ => false,
    }
}

/// Newest copies stay; only names this program wrote are candidates.
pub fn retain(dir: &Path, keep: usize) -> io::Result<Vec<String>> {
    let mut copies: Vec<String> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| is_stamp_filename(name))
        .collect();
    copies.sort();
    let remove_count = copies.len().saturating_sub(keep);
    let removed: Vec<String> = copies.into_iter().take(remove_count).collect();
    for name in &removed {
        fs::remove_file(dir.join(name))?;
    }
    Ok(removed)
}

fn append_record(file: &Path, record: &serde_json::Value) -> io::Result<()> {
    let existing = match fs::read_to_string(file) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let mut lines: Vec<String> = existing
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    lines.push(
        serde_json::to_string(record).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
    );
    let start = lines.len().saturating_sub(RECORDS_MAX);
    let payload = format!("{}\n", lines[start..].join("\n"));
    let next = PathBuf::from(format!("{}.next", file.display()));
    write_file_600(&next, payload.as_bytes())?;
    fs::rename(&next, file)
}

fn open_log(file: &Path) -> io::Result<File> {
    if let Ok(meta) = fs::metadata(file)
        && meta.len() > LOG_MAX as u64
    {
        let data = fs::read(file)?;
        let keep_from = data.len().saturating_sub(LOG_MAX / 2);
        write_file_600(file, &data[keep_from..])?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(file)
}

struct CaptureSink {
    file: File,
    written: usize,
    truncated_marker_written: bool,
    body_active: bool,
    body_kept: Vec<u8>,
}

impl CaptureSink {
    fn new(file: File) -> Self {
        Self {
            file,
            written: 0,
            truncated_marker_written: false,
            body_active: false,
            body_kept: Vec::new(),
        }
    }

    fn mark_body_start(&mut self) {
        self.body_active = true;
    }

    fn write(&mut self, chunk: &[u8]) {
        if self.written < LOG_MAX {
            let allow = chunk.len().min(LOG_MAX - self.written);
            let _ = self.file.write_all(&chunk[..allow]);
            self.written = self.written.saturating_add(chunk.len());
            if self.written >= LOG_MAX && !self.truncated_marker_written {
                self.truncated_marker_written = true;
                let _ = self.file.write_all(b"\n[output truncated]\n");
            }
        }
        if self.body_active {
            if chunk.len() >= OUTPUT_MAX {
                self.body_kept.clear();
                self.body_kept
                    .extend_from_slice(&chunk[chunk.len() - OUTPUT_MAX..]);
            } else {
                let overflow = (self.body_kept.len() + chunk.len()).saturating_sub(OUTPUT_MAX);
                if overflow > 0 {
                    self.body_kept.drain(..overflow);
                }
                self.body_kept.extend_from_slice(chunk);
            }
        }
    }

    fn body_output(&self) -> String {
        String::from_utf8_lossy(&self.body_kept).into_owned()
    }

    fn finish(mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn errno_code_name(err: &io::Error) -> &'static str {
    match err.raw_os_error() {
        Some(libc::ENOENT) => "ENOENT",
        Some(libc::EACCES) => "EACCES",
        Some(libc::EPERM) => "EPERM",
        Some(libc::ENOEXEC) => "ENOEXEC",
        Some(libc::ENOTDIR) => "ENOTDIR",
        Some(libc::E2BIG) => "E2BIG",
        _ => "SPAWN_ERROR",
    }
}

async fn run_argv(argv: &[String], sink: &mut CaptureSink) -> i32 {
    if argv.is_empty() {
        sink.write(b"could not start : ENOENT\n");
        return 127;
    }
    let mut cmd = TokioCommand::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(SANITIZED_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            sink.write(
                format!("could not start {}: {}\n", argv[0], errno_code_name(&err)).as_bytes(),
            );
            return 127;
        }
    };

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut out_buf = [0u8; 8192];
    let mut err_buf = [0u8; 8192];

    while stdout.is_some() || stderr.is_some() {
        tokio::select! {
            res = async {
                match stdout.as_mut() {
                    Some(s) => s.read(&mut out_buf).await,
                    None => std::future::pending().await,
                }
            }, if stdout.is_some() => {
                match res {
                    Ok(0) | Err(_) => stdout = None,
                    Ok(n) => sink.write(&out_buf[..n]),
                }
            }
            res = async {
                match stderr.as_mut() {
                    Some(s) => s.read(&mut err_buf).await,
                    None => std::future::pending().await,
                }
            }, if stderr.is_some() => {
                match res {
                    Ok(0) | Err(_) => stderr = None,
                    Ok(n) => sink.write(&err_buf[..n]),
                }
            }
        }
    }

    match child.wait().await {
        Ok(status) => status
            .code()
            .unwrap_or_else(|| if status.signal().is_some() { 128 } else { 1 }),
        Err(_) => 1,
    }
}

struct EmptyBody;

impl Body for EmptyBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        true
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(0)
    }
}

async fn run_url(url_str: &str, sink: &mut CaptureSink) -> i32 {
    let fut = run_url_inner(url_str);
    match tokio::time::timeout(StdDuration::from_millis(URL_TIMEOUT_MS), fut).await {
        Ok(Ok((status, body_text))) => {
            sink.write(format!("HTTP {status}\n").as_bytes());
            let truncated: String = body_text.chars().take(OUTPUT_MAX).collect();
            sink.write(truncated.as_bytes());
            if (200..=299).contains(&status) { 0 } else { 1 }
        }
        Ok(Err(_)) => {
            sink.write(b"request failed: TypeError\n");
            1
        }
        Err(_) => {
            sink.write(b"request failed: TimeoutError\n");
            1
        }
    }
}

async fn run_url_inner(url_str: &str) -> Result<(u16, String), String> {
    let mut current = Url::parse(url_str).map_err(|e| e.to_string())?;
    for _ in 0..10 {
        if current.scheme() == "https" {
            return run_https_via_curl(current.as_str()).await;
        }
        if current.scheme() != "http" {
            return Err("unsupported scheme".to_string());
        }
        let host = current
            .host_str()
            .ok_or_else(|| "missing host".to_string())?
            .to_string();
        let port = current.port_or_known_default().unwrap_or(80);
        let addr = format!("{host}:{port}");
        let stream = TcpStream::connect(&addr).await.map_err(|e| e.to_string())?;
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| e.to_string())?;
        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut path = current.path().to_string();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(q) = current.query() {
            path.push('?');
            path.push_str(q);
        }
        let host_header = match current.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        let req = Request::builder()
            .method("GET")
            .uri(&path)
            .header("host", host_header)
            .header("connection", "close")
            .body(EmptyBody)
            .map_err(|e| e.to_string())?;

        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok())
        {
            current = current.join(loc).map_err(|e| e.to_string())?;
            drop(resp);
            let _ = conn_task.await;
            continue;
        }

        let mut body = resp.into_body();
        let mut collected = Vec::new();
        while collected.len() < OUTPUT_MAX * 4 {
            match poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        let remain = (OUTPUT_MAX * 4).saturating_sub(collected.len());
                        let take = data.len().min(remain);
                        collected.extend_from_slice(&data[..take]);
                    }
                }
                Some(Err(e)) => {
                    let _ = conn_task.await;
                    return Err(e.to_string());
                }
                None => break,
            }
        }
        let _ = conn_task.await;
        let text = String::from_utf8_lossy(&collected).into_owned();
        return Ok((status, text));
    }
    Err("too many redirects".to_string())
}

async fn run_https_via_curl(url_str: &str) -> Result<(u16, String), String> {
    let marker = "__XP_HTTP_STATUS__:";
    let mut cmd = TokioCommand::new("/usr/bin/curl");
    cmd.args([
        "--silent",
        "--show-error",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--location",
        "--max-redirs",
        "10",
        "--max-time",
        "60",
        "--write-out",
        &format!("\n{marker}%{{http_code}}"),
        "--",
        url_str,
    ])
    .env_clear()
    .envs(SANITIZED_ENV)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let out = cmd.output().await.map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some(pos) = stdout.rfind(marker) {
        let code_str = stdout[pos + marker.len()..].trim();
        let code = code_str.parse::<u16>().map_err(|e| e.to_string())?;
        if code == 0 {
            return Err("curl connection failed".to_string());
        }
        let body = stdout[..pos].strip_suffix('\n').unwrap_or(&stdout[..pos]);
        return Ok((code, body.to_string()));
    }
    Err("curl did not emit status".to_string())
}

pub async fn run_main(
    id: &str,
    options: &mut HostTaskOptions,
) -> Result<i32, Box<dyn std::error::Error>> {
    if !is_valid_task_id(id) {
        return Ok(2);
    }
    let spec_path = options.tasks_dir.join(format!("{id}.json"));
    let spec: HostTaskSpec = serde_json::from_str(&fs::read_to_string(spec_path)?)?;
    ensure_dir_700(&options.logs_dir)?;

    let log_file = open_log(&options.logs_dir.join(format!("{id}.log")))?;
    let started_at = (options.now)();
    let stamp = stamp_of(started_at);
    let mut sink = CaptureSink::new(log_file);

    sink.write(format!("=== {} {}\n", iso_utc_millis(started_at), spec.name).as_bytes());
    sink.mark_body_start();

    let mut code: i32 = 0;
    if let Some(ref refuse) = spec.refuse {
        sink.write(format!("refused: {refuse}\n").as_bytes());
        code = 1;
    }
    if let Some(ref ret) = spec.retention {
        ensure_dir_700(Path::new(&ret.dir))?;
    }

    for step in &spec.steps {
        if code != 0 {
            break;
        }
        if let Some(ref url) = step.url {
            code = run_url(url, &mut sink).await;
        } else if let Some(ref argv) = step.argv {
            let mut resolved: Vec<String> = if spec.stamped {
                argv.iter().map(|v| v.replace("{stamp}", &stamp)).collect()
            } else {
                argv.clone()
            };
            // Open until the step ends, so the name `/proc` gives it stays the same folder.
            let _open = match &step.folder {
                None => None,
                Some(path) => match safe_path::folder(Path::new(path), false) {
                    Ok(dir) => {
                        let at = format!("/proc/{}/fd/{}", std::process::id(), dir.as_raw_fd());
                        for arg in &mut resolved {
                            *arg = arg.replace("{folder}", &at);
                        }
                        Some(dir)
                    }
                    Err(e) => {
                        sink.write(format!("could not open {path}: {e}\n").as_bytes());
                        code = 1;
                        break;
                    }
                },
            };
            code = run_argv(&resolved, &mut sink).await;
        }
    }

    let output = sink.body_output();
    let mut removed = Vec::new();
    if let Some(ref ret) = spec.retention {
        let ret_dir = Path::new(&ret.dir);
        if code != 0 {
            let prefix = format!("{stamp}.");
            if let Ok(entries) = fs::read_dir(ret_dir) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str()
                        && name.starts_with(&prefix)
                    {
                        let _ = fs::remove_file(ret_dir.join(name));
                    }
                }
            }
        } else {
            removed = retain(ret_dir, ret.keep)?;
        }
    }

    let result = if code != 0 {
        "failed"
    } else {
        return_result(&spec.returns, &output)
    };

    let mut fired = Vec::new();
    if code == 0 {
        for trigger in &spec.triggers {
            let fires = trigger_fires(trigger, &output);
            let started = if fires {
                (options.start)(&trigger.target)
            } else {
                false
            };
            if fires {
                fired.push(trigger.id.clone());
            }
            let trig_record = serde_json::json!({
                "at": iso_utc_millis((options.now)()),
                "task": id,
                "fired": fires,
                "started": started,
            });
            append_record(
                &options.logs_dir.join(format!("{}.runs", trigger.id)),
                &trig_record,
            )?;
        }
    }

    if result == "TYPE_MISMATCH" {
        sink.write(format!("TYPE_MISMATCH: declared {}\n", spec.returns).as_bytes());
    }
    sink.write(format!("=== exit {code} result {result}\n").as_bytes());
    sink.finish()?;

    let ended_at = (options.now)();
    let run_record = serde_json::json!({
        "at": iso_utc_millis(started_at),
        "endedAt": iso_utc_millis(ended_at),
        "code": code,
        "result": result,
        "fired": fired,
        "removed": removed.len(),
    });
    append_record(&options.logs_dir.join(format!("{id}.runs")), &run_record)?;

    if result != "ok" && spec.alert {
        let mail = format!(
            "Subject: xPanel task failed: {}\n\nThe task {} ended with {} (exit {}) at {}.\n",
            spec.name,
            spec.name,
            result,
            code,
            iso_utc_millis((options.now)())
        );
        (options.sendmail)(&mail);
    }

    Ok(if result == "ok" { 0 } else { 1 })
}

pub fn cli_main() -> i32 {
    let id = std::env::args().nth(1).unwrap_or_default();
    if !is_valid_task_id(&id) {
        return 2;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 70;
    };
    let mut options = HostTaskOptions::default();
    rt.block_on(run_main(&id, &mut options)).unwrap_or(70)
}
