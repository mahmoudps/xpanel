//! Panel binding: the public port and host name of each entry point (`xpanel`, `xwhm`,
//! `xmail`), kept root-only in `/etc/xpanel/management-access.json`.
//!
//! A move can lock the operator out, so it runs as a trial. The new ports are opened in the
//! firewall first (the compiler accepts every port of the saved binding plus its `open` list).
//! The agent then stages `management-access.next.json` and starts
//! `xpanel-management-tls.service`, whose lifecycle renders the management nginx for the new
//! binding. Unless a session on the new binding confirms within [`TRIAL_SECS`], the agent
//! stages the previous binding the same way. The deadline lives in the staged and the saved
//! file, so a restarted agent arms the revert again ([`arm_after_restart`]).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::validation::is_public_ip;
use xpanel_core::{ErrorCode, Result, StoredMessage, XpanelError};
use xpanel_lifecycle::tls::{
    ManagementAccess, ManagementAccessHosts, ManagementAccessPorts, PATH_ACCESS, PATH_ACCESS_NEXT,
    PATH_CONFIG, validate_management_access, validate_management_tls_config,
};

use xpanel_os::mail::{MailTls, mail_hostname_tls};
use xpanel_os::time_util::now_epoch_millis;
use xpanel_os::types::Certificate;

use crate::error::{host_gated, xpanel_err, xpanel_err_detail};
use crate::executor::CommandResult;
use crate::firewall_plan::PanelPorts;
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::{StateSnapshot, is_valid_domain_name};
use crate::routes::AgentAppState;
use crate::selinux;

/// How long a moved panel waits for a session on the new binding to keep it.
pub const TRIAL_SECS: i64 = 120;
pub const START_REBIND: [&str; 4] = [
    "/usr/bin/systemctl",
    "start",
    "--no-block",
    "xpanel-management-tls.service",
];
const ENTRY_POINTS: [&str; 3] = ["xpanel", "xwhm", "xmail"];
/// Below 1024 every port is an assigned well-known service port (RFC 6335).
const FIRST_UNPRIVILEGED_PORT: u16 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    pub deadline: String,
    pub previous: ManagementAccess,
}

/// The saved (or staged) binding with the ports kept open beside it: the old ports through a
/// trial, the new ones before a move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessFile {
    pub schema_version: u32,
    pub ports: ManagementAccessPorts,
    pub hosts: ManagementAccessHosts,
    #[serde(default)]
    pub open: Vec<u16>,
    #[serde(default)]
    pub trial: Option<Trial>,
}

impl AccessFile {
    fn new(binding: &ManagementAccess, open: Vec<u16>, trial: Option<Trial>) -> Self {
        Self {
            schema_version: 1,
            ports: binding.ports.clone(),
            hosts: binding.hosts.clone(),
            open,
            trial,
        }
    }

    pub fn binding(&self) -> ManagementAccess {
        ManagementAccess {
            ports: self.ports.clone(),
            hosts: self.hosts.clone(),
        }
    }

    fn render(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}

fn review() -> XpanelError {
    xpanel_err(
        ErrorCode::PreconditionFailed,
        "the management access file requires review; reset it with this command: xpanel-ctl tls access reset",
    )
}

/// The binding grammar is the lifecycle's own: distinct ports outside its reserved set and
/// distinct lowercase host names.
pub fn parse_binding(value: &Value) -> Result<ManagementAccess> {
    let raw =
        json!({ "schemaVersion": 1, "ports": value.get("ports"), "hosts": value.get("hosts") });
    validate_management_access(&raw).map_err(|e| xpanel_err(ErrorCode::Validation, e.to_string()))
}

/// A missing file is the default binding; an unreadable one refuses every change.
pub fn parse_access(text: Option<&str>) -> Result<AccessFile> {
    let Some(text) = text else {
        return Ok(AccessFile::new(
            &ManagementAccess::default(),
            Vec::new(),
            None,
        ));
    };
    let value: Value = serde_json::from_str(text).map_err(|_| review())?;
    validate_management_access(&value).map_err(|_| review())?;
    let file: AccessFile = serde_json::from_value(value).map_err(|_| review())?;
    if let Some(trial) = &file.trial {
        deadline_of(trial).ok_or_else(review)?;
        validate_management_access(&json!({ "schemaVersion": 1, "ports": trial.previous.ports, "hosts": trial.previous.hosts }))
            .map_err(|_| review())?;
    }
    if file.open.contains(&0) {
        return Err(review());
    }
    Ok(file)
}

fn deadline_of(trial: &Trial) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(&trial.deadline, &Rfc3339).ok()
}

fn ports_of(p: &ManagementAccessPorts) -> [(&'static str, u16); 3] {
    [("xpanel", p.xpanel), ("xwhm", p.xwhm), ("xmail", p.xmail)]
}

/// The ports the firewall accepts for each panel. The ones kept open through a move count as the
/// administration's: a door the operator closed must not cut the move off.
pub(crate) fn firewall_ports(access: &AccessFile) -> PanelPorts {
    PanelPorts {
        admin: access
            .open
            .iter()
            .copied()
            .chain([access.ports.xwhm])
            .collect(),
        panel: [access.ports.xpanel].into(),
        webmail: [access.ports.xmail].into(),
    }
}

fn saved() -> Result<AccessFile> {
    let text = match std::fs::read_to_string(PATH_ACCESS) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(review()),
    };
    parse_access(text.as_deref())
}

/// The firewall ports of the saved binding on this host, read by the compiler.
pub(crate) fn saved_firewall_ports() -> Result<PanelPorts> {
    Ok(firewall_ports(&saved()?))
}

/// Where the account panel answers: `panelHost`, null while it has no name of its own, and
/// `panelPort`.
pub fn account_panel_address() -> Result<Value> {
    let config = std::fs::read_to_string(PATH_CONFIG).ok();
    Ok(account_address(&saved()?, config.as_deref()))
}

/// The name administrators open xWHM at: its own host name, else the management certificate's.
pub fn panel_domain() -> Option<String> {
    saved().ok()?.hosts.xwhm.or_else(|| {
        std::fs::read_to_string(PATH_CONFIG)
            .ok()
            .as_deref()
            .and_then(hostname_in)
    })
}

/// `https://<name>:<port>` of xWHM and of xPanel, for the links in messages; `None` while the
/// server has no name.
pub(crate) fn panel_links() -> (Option<String>, Option<String>) {
    let Ok(access) = saved() else {
        return (None, None);
    };
    let config = std::fs::read_to_string(PATH_CONFIG).ok();
    let account = account_address(&access, config.as_deref());
    let link = |host: &str, port: u16| format!("https://{host}:{port}");
    (
        panel_domain().map(|host| link(&host, access.ports.xwhm)),
        account["panelHost"]
            .as_str()
            .map(|host| link(host, access.ports.xpanel)),
    )
}

fn account_address(access: &AccessFile, config: Option<&str>) -> Value {
    let host = config.and_then(hostname_in).map(|managed| {
        let own = access.hosts.xpanel.clone();
        own.unwrap_or(managed)
    });
    json!({ "panelHost": host, "panelPort": access.ports.xpanel })
}

/// The server's name in the management TLS config.
fn hostname_in(config: &str) -> Option<String> {
    let config: Value = serde_json::from_str(config).ok()?;
    config["hostname"].as_str().map(str::to_owned)
}

/// Local TCP ports in LISTEN state from `ss -H -l -t -n`.
pub fn listening_ports(stdout: &str) -> BTreeSet<u16> {
    stdout
        .lines()
        .filter_map(|l| l.split_whitespace().nth(3))
        .filter_map(|local| local.rsplit_once(':'))
        .filter_map(|(_, port)| port.parse().ok())
        .collect()
}

pub fn ss_argv() -> Vec<String> {
    let bin = ["/usr/bin/ss", "/usr/sbin/ss"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or("/usr/sbin/ss");
    [bin, "-H", "-l", "-t", "-n"].map(str::to_owned).to_vec()
}

/// What the binding routes need from the host; tests script it and record every call.
pub trait BindingHost: Sync {
    fn read(&self, path: &str) -> impl Future<Output = Option<String>> + Send;
    fn write(&self, path: &str, content: String) -> impl Future<Output = Result<()>> + Send;
    fn remove(&self, path: &str) -> impl Future<Output = ()> + Send;
    fn run(&self, argv: Vec<String>) -> impl Future<Output = CommandResult> + Send;
    /// Compiles and applies the generation, whose firewall follows the saved access file.
    fn apply_firewall(&self) -> impl Future<Output = Result<()>> + Send;
}

impl BindingHost for AgentAppState {
    async fn read(&self, path: &str) -> Option<String> {
        self.executor.read_file(path).await.ok().flatten()
    }

    async fn write(&self, path: &str, content: String) -> Result<()> {
        self.executor
            .write_file(path, &content, 0o600, "root", "root")
            .await
    }

    async fn remove(&self, path: &str) {
        let _ = tokio::fs::remove_file(path).await;
    }

    async fn run(&self, argv: Vec<String>) -> CommandResult {
        self.executor
            .run_command(&argv)
            .await
            .unwrap_or_else(|e| CommandResult {
                ok: false,
                code: -1,
                stdout: String::new(),
                stderr: e.message,
            })
    }

    async fn apply_firewall(&self) -> Result<()> {
        self.reconciler
            .reconcile_async(
                false,
                "panel-binding",
                crate::ports::LiveEventScope::default(),
            )
            .await?;
        Ok(())
    }
}

async fn read_access<H: BindingHost>(host: &H) -> Result<AccessFile> {
    parse_access(host.read(PATH_ACCESS).await.as_deref())
}

fn refused(code: ErrorCode, message: impl Into<String>, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

fn conflict(message: impl Into<String>, reason: &str) -> XpanelError {
    refused(ErrorCode::Conflict, message, reason)
}

/// An entry point, the name it answers to and its public port.
type Listener = (&'static str, String, u16);

fn named(binding: &ManagementAccess, hostname: &str) -> [Listener; 3] {
    let host = |own: &Option<String>| own.clone().unwrap_or_else(|| hostname.to_owned());
    let ManagementAccess { ports, hosts } = binding;
    [
        ("xpanel", host(&hosts.xpanel), ports.xpanel),
        ("xwhm", host(&hosts.xwhm), ports.xwhm),
        ("xmail", host(&hosts.xmail), ports.xmail),
    ]
}

fn origins(binding: &ManagementAccess, hostname: &str) -> Value {
    named(binding, hostname)
        .into_iter()
        .map(|(id, host, port)| (id.to_owned(), json!(format!("https://{host}:{port}"))))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The saved panel listeners and the address of this server nginx answers for them on.
pub fn listeners() -> Result<(IpAddr, [Listener; 3])> {
    let config = std::fs::read_to_string(PATH_CONFIG)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .and_then(|config| validate_management_tls_config(&config).ok());
    let address = config
        .as_ref()
        .and_then(|c| c.addresses.first()?.parse().ok());
    match (config, address) {
        (Some(config), Some(address)) => {
            Ok((address, named(&saved()?.binding(), &config.hostname)))
        }
        _ => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "operation unavailable",
        )),
    }
}

/// The management hostname; without the management TLS config the panel cannot move.
async fn management_hostname<H: BindingHost>(host: &H) -> Result<String> {
    let config = host.read(PATH_CONFIG).await.ok_or_else(|| {
        host_gated(
            "management TLS is not prepared on this server, so the panel address cannot move",
        )
    })?;
    hostname_in(&config).ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "management-tls.json has no hostname",
        )
    })
}

async fn ensure_not_applying<H: BindingHost>(host: &H) -> Result<()> {
    if host.read(PATH_ACCESS_NEXT).await.is_some() {
        return Err(conflict(
            "a panel address change is still being applied",
            "panel_binding_applying",
        ));
    }
    Ok(())
}

async fn start_rebind<H: BindingHost>(host: &H, next: &AccessFile) -> Result<()> {
    host.write(PATH_ACCESS_NEXT, next.render()).await?;
    let started = host.run(START_REBIND.map(str::to_owned).to_vec()).await;
    if !started.ok {
        host.remove(PATH_ACCESS_NEXT).await;
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the panel address change could not start",
            &[("stateChanged", json!(false))],
        ));
    }
    Ok(())
}

/// `GET /host/panel-access`.
pub async fn observe<H: BindingHost>(host: &H) -> Result<Value> {
    let access = read_access(host).await?;
    Ok(json!({
        "available": host.read(PATH_CONFIG).await.is_some(),
        "binding": access.binding(),
        "open": access.open,
        "trial": access.trial,
        "applying": host.read(PATH_ACCESS_NEXT).await.is_some(),
    }))
}

/// The entry point and public port the request that asks for a change arrived on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CallerPath {
    pub listener: String,
    pub port: u16,
}

pub fn parse_caller(body: &Value) -> Result<CallerPath> {
    let caller: CallerPath = body
        .get("caller")
        .cloned()
        .and_then(|c| serde_json::from_value(c).ok())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the caller's entry point and port are required",
            )
        })?;
    if !ENTRY_POINTS.contains(&caller.listener.as_str()) {
        return Err(xpanel_err(ErrorCode::Validation, "unknown entry point"));
    }
    Ok(caller)
}

fn port_of(ports: &ManagementAccessPorts, listener: &str) -> u16 {
    ports_of(ports)
        .into_iter()
        .find(|(n, _)| *n == listener)
        .map_or(0, |(_, p)| p)
}

/// Gives nginx the new ports where SELinux enforces; without the label it cannot bind them.
async fn label_ports<H: BindingHost>(host: &H, ports: &[u16]) -> Result<()> {
    let enforce = host.read(selinux::ENFORCE).await;
    if ports.is_empty() || !selinux::enforces(enforce.as_deref()) {
        return Ok(());
    }
    let refuse = |message: &str| {
        refused(
            ErrorCode::PreconditionFailed,
            message,
            "selinux_port_refused",
        )
    };
    let listed = host
        .run(selinux::PORT_LIST.map(str::to_owned).to_vec())
        .await;
    if !listed.ok {
        return Err(refuse("the SELinux port labels could not be read"));
    }
    for port in ports {
        if let Some(argv) = selinux::label_argv(&listed.stdout, "http_port_t", *port)
            && !host.run(argv).await.ok
        {
            return Err(refuse(
                "SELinux refused the new panel port, so nothing moved",
            ));
        }
    }
    Ok(())
}

/// The order of a certificate for `body.name`: a name that points to this server, or an address of
/// it. `saved` is the panel's TLS configuration, `own` the server's public addresses.
fn certificate_argv(body: &Value, saved: Option<&str>, own: &[String]) -> Result<Vec<String>> {
    let invalid = |message: &str| refused(ErrorCode::Validation, message, "panel_certificate");
    let name = body["name"].as_str().unwrap_or_default().trim();
    let name = name.to_ascii_lowercase();
    if body["acceptTerms"] != true {
        return Err(invalid(
            "accept the terms of service of Let's Encrypt to get the certificate",
        ));
    }
    let saved = saved.and_then(|text| serde_json::from_str::<Value>(text).ok());
    let saved = saved.and_then(|v| serde_json::from_value(v["addresses"].clone()).ok());
    let mut addresses: Vec<String> = saved.unwrap_or_else(|| own.to_vec());
    if own.contains(&name) && !addresses.contains(&name) {
        addresses.insert(0, name.clone());
    }
    addresses.truncate(4);
    let config = validate_management_tls_config(&json!({
        "schemaVersion": 1, "hostname": name, "addresses": addresses, "acceptAcmeTerms": true,
    }))
    .map_err(|_| {
        invalid("enter a full name that points to this server, such as panel.example.com, or the public IPv4 address of this server")
    })?;
    let mut argv = [crate::inplace_migration::CTL, "tls", "apply"]
        .map(str::to_owned)
        .to_vec();
    argv.push(format!("--management-hostname={}", config.hostname));
    let addresses = config.addresses.iter();
    argv.extend(addresses.map(|a| format!("--management-address={a}")));
    argv.push("--accept-acme-terms".to_owned());
    Ok(argv)
}

/// `POST /host/panel-access/certificate`: orders a certificate for the panel's name or address and
/// moves the panel there once it is issued. A refused order leaves the panel where it is.
pub async fn request_certificate(
    state: &AgentAppState,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    ensure_not_applying(state).await?;
    let pool = crate::autossl::open_store(state).get_ip_pool()?;
    let own = pool
        .into_iter()
        .map(|ip| ip.public_address.unwrap_or(ip.address));
    let own: Vec<String> = own.filter(|address| is_public_ip(address)).collect();
    let argv = certificate_argv(body, state.read(PATH_CONFIG).await.as_deref(), &own)?;
    let title = || StoredMessage::new("Order the certificate of the panel", json!({}));
    let plan = JobPlan {
        kind: "panel.certificate".to_owned(),
        summary: title(),
        account_id: None,
        detail: json!({ "name": body["name"] }),
        steps: vec![JobStep::new("panel-certificate", title(), argv, 720)],
        on_failure: vec![],
        verify: None,
    };
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": job }))
}

/// `POST /host/panel-access/apply`: checks the binding, opens its ports, stages it and starts
/// the trial that reverts at `now + TRIAL_SECS` unless confirmed.
pub async fn apply<H: BindingHost>(
    host: &H,
    binding: &ManagementAccess,
    caller: &CallerPath,
    now: OffsetDateTime,
) -> Result<Value> {
    let hostname = management_hostname(host).await?;
    ensure_not_applying(host).await?;
    let saved_text = host.read(PATH_ACCESS).await;
    let access = parse_access(saved_text.as_deref())?;
    if access.trial.is_some() {
        return Err(conflict(
            "confirm or revert the waiting change first",
            "trial_active",
        ));
    }
    let current = access.binding();
    if *binding == current {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the binding is unchanged",
        ));
    }
    for (name, port) in ports_of(&binding.ports) {
        if port < FIRST_UNPRIVILEGED_PORT {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                format!(
                    "port {port} of {name} is a well-known service port; choose 1024 or higher"
                ),
                &[("reason", json!("well_known_port")), ("port", json!(port))],
            ));
        }
    }
    // The session that asks must still reach this panel through its own entry point.
    if port_of(&current.ports, &caller.listener) != caller.port {
        return Err(refused(
            ErrorCode::SelfLockout,
            "this session does not reach the panel through its saved address, so a move cannot be checked",
            "drops_current_access",
        ));
    }
    if let Some((name, _)) = ports_of(&binding.ports)
        .into_iter()
        .find(|(n, p)| *p == caller.port && *n != caller.listener)
    {
        return Err(refused(
            ErrorCode::SelfLockout,
            format!(
                "port {} would serve {name} and cut off this session",
                caller.port
            ),
            "drops_current_access",
        ));
    }
    let ours: BTreeSet<u16> = ports_of(&current.ports)
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    let listing = host.run(ss_argv()).await;
    if !listing.ok {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the listening ports could not be read, so nothing moved",
        ));
    }
    let in_use = listening_ports(&listing.stdout);
    let new_ports: Vec<u16> = ports_of(&binding.ports)
        .into_iter()
        .map(|(_, p)| p)
        .filter(|p| !ours.contains(p))
        .collect();
    if let Some(port) = new_ports.iter().find(|p| in_use.contains(p)) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            format!("port {port} is in use on this server"),
            &[
                ("reason", json!("PORT_IN_USE")),
                ("port", json!(port)),
                ("stateChanged", json!(false)),
            ],
        ));
    }

    label_ports(host, &new_ports).await?;

    // The new ports are open before anything moves; a refused firewall leaves the panel as is.
    host.write(
        PATH_ACCESS,
        AccessFile::new(&current, new_ports, None).render(),
    )
    .await?;
    if let Err(e) = host.apply_firewall().await {
        match &saved_text {
            Some(text) => host.write(PATH_ACCESS, text.clone()).await?,
            None => host.remove(PATH_ACCESS).await,
        }
        return Err(xpanel_err_detail(
            ErrorCode::ConfigTestFailed,
            format!(
                "the firewall could not open the new ports, so nothing moved: {}",
                e.message
            ),
            &[
                ("reason", json!("firewall_not_applied")),
                ("stateChanged", json!(false)),
            ],
        ));
    }

    let deadline = (now + time::Duration::seconds(TRIAL_SECS))
        .format(&Rfc3339)
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the trial deadline could not be formatted",
            )
        })?;
    let old_ports = ours.into_iter().collect();
    let next = AccessFile::new(
        binding,
        old_ports,
        Some(Trial {
            deadline: deadline.clone(),
            previous: current,
        }),
    );
    start_rebind(host, &next).await?;
    Ok(
        json!({ "outcome": "applying", "deadline": deadline, "origins": origins(binding, &hostname) }),
    )
}

/// `POST /host/panel-access/confirm`: only a session on the new binding keeps it.
pub async fn confirm<H: BindingHost>(host: &H, caller: &CallerPath) -> Result<Value> {
    ensure_not_applying(host).await?;
    let access = read_access(host).await?;
    if access.trial.is_none() {
        return Err(conflict("no panel address change is waiting", "no_trial"));
    }
    if port_of(&access.ports, &caller.listener) != caller.port {
        return Err(conflict(
            "confirm from the new panel address",
            "confirm_from_new_binding",
        ));
    }
    host.write(
        PATH_ACCESS,
        AccessFile::new(&access.binding(), Vec::new(), None).render(),
    )
    .await?;
    // The old ports close with the next generation; the binding is kept either way.
    let reconcile = match host.apply_firewall().await {
        Ok(()) => json!({ "status": "applied" }),
        Err(e) => json!({ "status": "failed", "message": e.message }),
    };
    Ok(json!({ "outcome": "confirmed", "reconcile": reconcile }))
}

/// `POST /host/panel-access/revert`: stages the previous binding now.
pub async fn revert<H: BindingHost>(host: &H) -> Result<Value> {
    ensure_not_applying(host).await?;
    let access = read_access(host).await?;
    let Some(trial) = access.trial else {
        return Err(conflict("no panel address change is waiting", "no_trial"));
    };
    start_rebind(host, &AccessFile::new(&trial.previous, Vec::new(), None)).await?;
    Ok(json!({ "outcome": "reverting" }))
}

/// Reverts a trial whose deadline passed: an address nobody confirmed never becomes permanent.
/// A staged move the lifecycle never took is withdrawn instead.
pub async fn revert_expired<H: BindingHost>(
    host: &H,
    now: OffsetDateTime,
) -> Result<Option<&'static str>> {
    if let Some(staged) = host.read(PATH_ACCESS_NEXT).await {
        let expired = parse_access(Some(&staged))?
            .trial
            .as_ref()
            .and_then(deadline_of)
            .is_some_and(|d| d <= now);
        if expired {
            host.remove(PATH_ACCESS_NEXT).await;
            return Ok(Some("withdrawn"));
        }
        return Ok(None);
    }
    let access = read_access(host).await?;
    match access.trial {
        Some(trial) if deadline_of(&trial).is_some_and(|d| d <= now) => {
            start_rebind(host, &AccessFile::new(&trial.previous, Vec::new(), None)).await?;
            Ok(Some("reverting"))
        }
        _ => Ok(None),
    }
}

/// The trial deadline of the staged or the saved file, if a trial is running.
pub async fn pending_deadline<H: BindingHost>(host: &H) -> Option<OffsetDateTime> {
    for path in [PATH_ACCESS_NEXT, PATH_ACCESS] {
        if let Some(text) = host.read(path).await {
            return parse_access(Some(&text))
                .ok()?
                .trial
                .as_ref()
                .and_then(deadline_of);
        }
    }
    None
}

/// Sleeps until `deadline`, then reverts if the trial is still unconfirmed.
pub fn schedule_revert(state: Arc<AgentAppState>, deadline: OffsetDateTime) {
    tokio::spawn(async move {
        let wait = (deadline - OffsetDateTime::now_utc()).max(time::Duration::ZERO);
        tokio::time::sleep(wait.try_into().unwrap_or_default()).await;
        match revert_expired(&*state, OffsetDateTime::now_utc()).await {
            Ok(Some(outcome)) => tracing::warn!(outcome, "unconfirmed panel binding reverted"),
            Ok(None) => {}
            Err(e) => tracing::error!(error = %e.message, "panel binding revert failed"),
        }
    });
}

/// Arms the revert of a trial a previous run of the agent left running; a passed deadline
/// reverts at once.
pub async fn arm_after_restart(state: Arc<AgentAppState>) {
    if let Some(deadline) = pending_deadline(&*state).await {
        schedule_revert(state, deadline);
    }
}

/// The names of the sites here that a certificate covers, each with the one that lasts longest. A
/// certificate answers only for the names of the account that holds it.
fn certified_names(
    snapshot: &StateSnapshot,
    now_ms: i64,
    whole: impl Fn(&str) -> bool,
) -> BTreeMap<String, MailTls> {
    let holders: BTreeMap<&str, &str> = snapshot
        .domains
        .iter()
        .map(|d| (d.name.as_str(), d.account_id.as_str()))
        .collect();
    let holder = |name: &str| {
        let host = name.strip_prefix("*.").unwrap_or(name);
        let above = std::iter::successors(Some(host), |n| n.split_once('.').map(|(_, rest)| rest));
        above.filter_map(|n| holders.get(n).copied()).next()
    };
    let mut certs = crate::compiler::to_os_certificates(&snapshot.certificates);
    certs.retain(|c| whole(&c.id));
    let mut names = BTreeMap::new();
    for name in certs.iter().flat_map(|c| &c.names) {
        let name = name.to_ascii_lowercase();
        let host = name.strip_prefix("*.").unwrap_or(&name);
        let Some(account) = holder(&name).filter(|_| is_valid_domain_name(host).is_ok()) else {
            continue;
        };
        let own: Vec<Certificate> = certs
            .iter()
            .filter(|c| c.account_id.as_deref().is_none_or(|a| a == account))
            .cloned()
            .collect();
        if let Some(tls) = mail_hostname_tls(&name, &own, None, now_ms) {
            names.insert(name, tls);
        }
    }
    names
}

/// The servers of the panel's ports for the names of the sites here.
pub(crate) fn site_names(snapshot: &StateSnapshot) -> Option<String> {
    let site = std::fs::read_to_string(crate::service_detail::MANAGEMENT_INGRESS_CONF).ok()?;
    let whole = crate::autossl::pair_on_disk;
    let names = certified_names(snapshot, now_epoch_millis(), whole);
    xpanel_os::panel_names::render(&site, &names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn the_panels_ports_take_the_certificate_of_each_site_here() {
        use crate::mail_certificate::tests::{ALICE, BOB, snapshot};
        let [a, b, lost] = [
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        ];
        let state = snapshot(&[
            (a, Some(ALICE), &["a.test", "WWW.a.test", "b.test"]),
            (b, Some(BOB), &["*.b.test", "elsewhere.test"]),
            (lost, Some(BOB), &["b.test"]),
        ]);
        let found = certified_names(&state, 1_800_000_000_000, |id| id != lost);
        let found: Vec<(&str, bool)> = found
            .iter()
            .map(|(name, tls)| (name.as_str(), tls.cert_file.contains(a)))
            .collect();
        // Not a site of another account, one that is not here, or one whose files are lost.
        assert_eq!(
            found,
            [("*.b.test", false), ("a.test", true), ("www.a.test", true)]
        );
        // Expired ones answer nothing.
        assert!(certified_names(&state, 2_000_000_000_000, |_| true).is_empty());
    }

    #[derive(Default)]
    struct FakeHost {
        files: Mutex<BTreeMap<String, String>>,
        argv: Mutex<Vec<Vec<String>>>,
        listening: String,
        firewall_fails: bool,
        firewall_runs: Mutex<Vec<BTreeSet<u16>>>,
    }

    impl BindingHost for FakeHost {
        async fn read(&self, path: &str) -> Option<String> {
            self.files.lock().unwrap().get(path).cloned()
        }
        async fn write(&self, path: &str, content: String) -> Result<()> {
            self.files.lock().unwrap().insert(path.to_owned(), content);
            Ok(())
        }
        async fn remove(&self, path: &str) {
            self.files.lock().unwrap().remove(path);
        }
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            let stdout = if argv[0].ends_with("/ss") {
                self.listening.clone()
            } else {
                String::new()
            };
            self.argv.lock().unwrap().push(argv);
            CommandResult {
                ok: true,
                code: 0,
                stdout,
                stderr: String::new(),
            }
        }
        async fn apply_firewall(&self) -> Result<()> {
            let saved = self.files.lock().unwrap().get(PATH_ACCESS).cloned();
            let ports = firewall_ports(&parse_access(saved.as_deref())?).all();
            self.firewall_runs.lock().unwrap().push(ports);
            if self.firewall_fails {
                return Err(xpanel_err(ErrorCode::ConfigTestFailed, "nft refused"));
            }
            Ok(())
        }
    }

    fn host() -> FakeHost {
        let h = FakeHost {
            listening: "LISTEN 0 511 0.0.0.0:2083 0.0.0.0:*\nLISTEN 0 511 [::]:2087 [::]:*\nLISTEN 0 128 127.0.0.1:3306 0.0.0.0:*\n".into(),
            ..FakeHost::default()
        };
        h.files.lock().unwrap().insert(
            PATH_CONFIG.into(),
            r#"{"schemaVersion":1,"hostname":"panel.example.com"}"#.into(),
        );
        h
    }

    fn binding(xpanel: u16, xwhm: u16, xmail: u16) -> ManagementAccess {
        parse_binding(&json!({
            "ports": { "xpanel": xpanel, "xwhm": xwhm, "xmail": xmail },
            "hosts": { "xpanel": null, "xwhm": null, "xmail": null },
        }))
        .unwrap()
    }

    fn whm(port: u16) -> CallerPath {
        CallerPath {
            listener: "xwhm".into(),
            port,
        }
    }

    fn t0() -> OffsetDateTime {
        OffsetDateTime::parse("2026-12-16T10:00:00Z", &Rfc3339).unwrap()
    }

    fn saved(h: &FakeHost, path: &str) -> AccessFile {
        parse_access(h.files.lock().unwrap().get(path).map(String::as_str)).unwrap()
    }

    #[test]
    fn the_account_panel_answers_on_its_own_name() {
        let config = r#"{"hostname":"panel.example.com"}"#;
        let mut access = parse_access(None).unwrap();
        let address = |a: &AccessFile, c| account_address(a, c);
        assert_eq!(
            address(&access, Some(config)),
            json!({ "panelHost": "panel.example.com", "panelPort": 2083 })
        );
        access.hosts.xpanel = Some("my.example.com".into());
        assert_eq!(
            address(&access, Some(config))["panelHost"],
            "my.example.com"
        );
        assert_eq!(address(&access, None)["panelHost"], Value::Null);
    }

    #[tokio::test]
    async fn a_move_opens_the_new_ports_then_stages_a_trial_and_starts_the_lifecycle() {
        let h = host();
        let out = apply(&h, &binding(2083, 8443, 2096), &whm(2087), t0())
            .await
            .unwrap();
        assert_eq!(out["outcome"], "applying");
        assert_eq!(out["deadline"], "2026-12-16T10:02:00Z");
        assert_eq!(out["origins"]["xwhm"], "https://panel.example.com:8443");
        // The firewall ran with the old and the new ports before anything moved.
        assert_eq!(
            h.firewall_runs.lock().unwrap()[0],
            BTreeSet::from([2083, 2087, 2096, 8443])
        );
        let next = saved(&h, PATH_ACCESS_NEXT);
        assert_eq!(next.ports.xwhm, 8443);
        assert_eq!(next.open, vec![2083, 2087, 2096]);
        let trial = next.trial.unwrap();
        assert_eq!(trial.previous, ManagementAccess::default());
        let argv = h.argv.lock().unwrap();
        assert_eq!(argv[0][1..], ["-H", "-l", "-t", "-n"]);
        assert_eq!(
            argv.last().unwrap(),
            &START_REBIND.map(str::to_owned).to_vec()
        );
        let mode_text = h.files.lock().unwrap()[PATH_ACCESS_NEXT].clone();
        assert!(mode_text.contains("\"schemaVersion\": 1"), "{mode_text}");
    }

    #[test]
    fn the_panel_gets_a_certificate_for_its_name_or_for_an_address_of_the_server() {
        let own = ["203.0.113.9".to_owned()];
        let saved = r#"{"hostname":"panel.example.com","addresses":["203.0.113.7"]}"#;
        let ask = |name: &str, saved: Option<&str>| {
            let body = json!({ "name": name, "acceptTerms": true });
            certificate_argv(&body, saved, &own).map(|argv| argv[3..].join(" "))
        };
        assert_eq!(
            ask(" Panel.Example.com", Some(saved)).unwrap(),
            "--management-hostname=panel.example.com --management-address=203.0.113.7 --accept-acme-terms"
        );
        assert_eq!(
            ask("203.0.113.9", Some(saved)).unwrap(),
            "--management-hostname=203.0.113.9 --management-address=203.0.113.9 --management-address=203.0.113.7 --accept-acme-terms"
        );
        assert_eq!(
            ask("203.0.113.9", None).unwrap(),
            "--management-hostname=203.0.113.9 --management-address=203.0.113.9 --accept-acme-terms"
        );
        for other in [
            "203.0.113.8",
            "panel",
            "",
            "--x.example.com",
            "a.example.com b",
        ] {
            assert!(ask(other, Some(saved)).is_err(), "{other}");
        }
        let unread = json!({ "name": "panel.example.com" });
        assert!(certificate_argv(&unread, Some(saved), &own).is_err());
    }

    #[tokio::test]
    async fn a_new_port_gets_its_selinux_label_first() {
        let h = host();
        let enforce = (selinux::ENFORCE.to_owned(), "1".to_owned());
        h.files.lock().unwrap().extend([enforce]);
        apply(&h, &binding(2083, 8443, 2096), &whm(2087), t0())
            .await
            .unwrap();
        let argv = h.argv.lock().unwrap();
        assert_eq!(argv[1], selinux::PORT_LIST);
        assert_eq!(
            argv[2][2..],
            ["-a", "-t", "http_port_t", "-p", "tcp", "8443"]
        );
        assert_eq!(argv.len(), 4);
    }

    #[tokio::test]
    async fn refusals_leave_every_file_untouched() {
        let h = host();
        let in_use = apply(&h, &binding(3306, 2087, 2096), &whm(2087), t0())
            .await
            .unwrap_err();
        assert_eq!(in_use.detail["reason"], "PORT_IN_USE");
        let reserved = parse_binding(&json!({
            "ports": { "xpanel": 443, "xwhm": 2087, "xmail": 2096 },
            "hosts": { "xpanel": null, "xwhm": null, "xmail": null },
        }));
        assert_eq!(reserved.unwrap_err().code, ErrorCode::Validation);
        let low = apply(&h, &binding(993, 2087, 2096), &whm(2087), t0())
            .await
            .unwrap_err();
        assert_eq!(low.detail["reason"], "well_known_port");
        let swap = apply(&h, &binding(2087, 2083, 2096), &whm(2087), t0())
            .await
            .unwrap_err();
        assert_eq!(swap.detail["reason"], "drops_current_access");
        let elsewhere = apply(&h, &binding(2083, 8443, 2096), &whm(9999), t0())
            .await
            .unwrap_err();
        assert_eq!(elsewhere.detail["reason"], "drops_current_access");
        let files = h.files.lock().unwrap();
        assert!(!files.contains_key(PATH_ACCESS) && !files.contains_key(PATH_ACCESS_NEXT));
        assert!(h.firewall_runs.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_firewall_restores_the_saved_binding() {
        let h = FakeHost {
            firewall_fails: true,
            ..host()
        };
        let err = apply(&h, &binding(2083, 8443, 2096), &whm(2087), t0())
            .await
            .unwrap_err();
        assert_eq!(err.detail["reason"], "firewall_not_applied");
        let files = h.files.lock().unwrap();
        assert!(!files.contains_key(PATH_ACCESS) && !files.contains_key(PATH_ACCESS_NEXT));
    }

    #[tokio::test]
    async fn only_a_session_on_the_new_binding_confirms() {
        let h = host();
        apply(&h, &binding(2083, 8443, 2096), &whm(2087), t0())
            .await
            .unwrap();
        let staged = h.files.lock().unwrap().remove(PATH_ACCESS_NEXT).unwrap();
        // The lifecycle consumed the staged file.
        h.files.lock().unwrap().insert(PATH_ACCESS.into(), staged);
        let old = confirm(&h, &whm(2087)).await.unwrap_err();
        assert_eq!(old.detail["reason"], "confirm_from_new_binding");
        let out = confirm(&h, &whm(8443)).await.unwrap();
        assert_eq!(out["outcome"], "confirmed");
        let kept = saved(&h, PATH_ACCESS);
        assert_eq!(
            (kept.ports.xwhm, kept.open.len(), kept.trial),
            (8443, 0, None)
        );
        assert_eq!(
            h.firewall_runs.lock().unwrap().last().unwrap(),
            &BTreeSet::from([2083, 2096, 8443])
        );
        assert!(
            revert_expired(&h, t0() + time::Duration::hours(1))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_unconfirmed_trial_reverts_after_its_deadline() {
        let h = host();
        apply(&h, &binding(2083, 8443, 2096), &whm(2087), t0())
            .await
            .unwrap();
        let staged = h.files.lock().unwrap().remove(PATH_ACCESS_NEXT).unwrap();
        h.files.lock().unwrap().insert(PATH_ACCESS.into(), staged);
        let starts = || {
            h.argv
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a[..] == START_REBIND.map(str::to_owned))
                .count()
        };
        assert_eq!(
            pending_deadline(&h).await,
            Some(t0() + time::Duration::seconds(TRIAL_SECS))
        );
        assert!(
            revert_expired(&h, t0() + time::Duration::seconds(119))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(starts(), 1);
        assert_eq!(
            revert_expired(&h, t0() + time::Duration::seconds(120))
                .await
                .unwrap(),
            Some("reverting")
        );
        assert_eq!(starts(), 2);
        let back = saved(&h, PATH_ACCESS_NEXT);
        assert_eq!(
            (back.binding(), back.trial),
            (ManagementAccess::default(), None)
        );
        // A second tick while the lifecycle runs does nothing.
        assert!(
            revert_expired(&h, t0() + time::Duration::hours(1))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_staged_move_the_lifecycle_never_took_is_withdrawn() {
        let h = host();
        apply(&h, &binding(2083, 8443, 2096), &whm(2087), t0())
            .await
            .unwrap();
        assert_eq!(
            revert_expired(&h, t0() + time::Duration::seconds(121))
                .await
                .unwrap(),
            Some("withdrawn")
        );
        assert!(!h.files.lock().unwrap().contains_key(PATH_ACCESS_NEXT));
    }

    #[test]
    fn ss_listing_ports_are_parsed() {
        let ports = listening_ports(
            "LISTEN 0 4096 *:80 *:*\nLISTEN 0 128 127.0.0.53%lo:53 0.0.0.0:*\nLISTEN 0 511 [::1]:8080 [::]:*\n",
        );
        assert_eq!(ports, BTreeSet::from([53, 80, 8080]));
    }
}
