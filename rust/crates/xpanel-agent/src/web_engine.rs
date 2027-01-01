//! The web engine handoff of one generation. Apache and OpenLiteSpeed listen on the same loopback
//! backend port, so the generation that switches the engine stops one before it starts the other.
//! When that generation fails afterwards, its files are restored and the engine that was running
//! before it runs again.

use std::collections::BTreeSet;

use crate::account_units::account_unit;
use crate::dns_host::HostRun;
use crate::executor::HostAction;

const SYSTEMCTL: &str = "/usr/bin/systemctl";
const NFT: &str = "/usr/sbin/nft";
/// The steps that make a running service read its files.
const AGAIN: [&str; 5] = [
    "restart",
    "reload",
    "try-restart",
    "reload-or-restart",
    "try-reload-or-restart",
];

fn systemctl(args: &[&str]) -> Vec<String> {
    std::iter::once(SYSTEMCTL)
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

fn units<'a>(
    actions: &'a [HostAction],
    verb: &'a str,
    backends: &'a [&str],
) -> impl Iterator<Item = &'a String> {
    actions.iter().filter_map(move |a| match a {
        HostAction::Systemd { verb: v, unit } if v == verb && backends.contains(&unit.as_str()) => {
            Some(unit)
        }
        _ => None,
    })
}

/// The web backends to keep when the generation fails: those its post-actions stop that run before
/// it or, when it stops none, those it starts that already start with the server.
pub async fn running_before<R: HostRun>(
    run: &R,
    post_actions: &[HostAction],
    backends: &[&str],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (verb, held) in [("stop", "is-active"), ("start", "is-enabled")] {
        for unit in units(post_actions, verb, backends) {
            if !out.contains(unit) && run.run(systemctl(&[held, "--quiet", "--", unit])).await.ok {
                out.push(unit.clone());
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// After a failed generation: stops the backend it started and starts the backends it stopped
/// that ran before. `attempted` is the post-actions that ran, the failing one included. True
/// when every backend that ran before is active again.
pub async fn restore<R: HostRun>(
    run: &R,
    attempted: &[HostAction],
    backends: &[&str],
    running_before: &[String],
) -> bool {
    let stopped: Vec<&String> = units(attempted, "stop", backends)
        .filter(|u| running_before.contains(u))
        .collect();
    for unit in units(attempted, "start", backends).filter(|u| !running_before.contains(u)) {
        // With no backend to bring back, one that runs serves the sites. One that does not would
        // be started again and again by systemd.
        if stopped.is_empty()
            && run
                .run(systemctl(&["is-active", "--quiet", "--", unit]))
                .await
                .ok
        {
            continue;
        }
        run.run(systemctl(&["stop", "--", unit])).await;
        run.run(systemctl(&["disable", "--", unit])).await;
        run.run(systemctl(&["reset-failed", "--", unit])).await;
    }
    let mut ok = true;
    for unit in stopped {
        run.run(systemctl(&["enable", "--", unit])).await;
        run.run(systemctl(&["start", "--", unit])).await;
        ok &= run
            .run(systemctl(&["is-active", "--quiet", "--", unit]))
            .await
            .ok;
    }
    ok
}

/// Before a failed generation's new unit files are removed: stops and disables their units, which
/// would otherwise run on, enabled, without a file. True when each stopped.
pub async fn stop_created<R: HostRun>(run: &R, created: &[String]) -> bool {
    if created.is_empty() {
        return true;
    }
    let with = |verb: &[&'static str]| {
        let names = created.iter().map(String::as_str);
        systemctl(&verb.iter().copied().chain(names).collect::<Vec<_>>())
    };
    let stopped = run.run(with(&["disable", "--now", "--"])).await.ok;
    // One that failed would stay in the list of failed units without a file.
    run.run(with(&["reset-failed", "--"])).await;
    stopped
}

/// The units whose files a failed switch restored: names of unit files directly under
/// `/etc/systemd/system`.
pub fn unit_names<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<String> {
    paths
        .filter_map(|p| p.strip_prefix("/etc/systemd/system/"))
        .filter(|n| {
            !n.contains('/')
                && [".service", ".socket", ".timer", ".slice"]
                    .iter()
                    .any(|s| n.ends_with(s))
        })
        .map(str::to_owned)
        .collect()
}

/// After a failed switch restores unit files and systemd reads them: restarts every restored unit
/// the attempted post-actions (re)started, so each runs its restored file again. False when one of them does not come back, but for a unit of one account: that
/// one must not hold every later change.
pub async fn restart_restored<R: HostRun>(
    run: &R,
    attempted: &[HostAction],
    restored: &[String],
) -> bool {
    let mut ok = true;
    let mut done: Vec<&String> = Vec::new();
    for a in attempted {
        if let HostAction::Systemd { verb, unit } = a
            && matches!(
                verb.as_str(),
                "start" | "restart" | "reload" | "try-restart" | "reload-or-restart"
            )
            && restored.contains(unit)
            && !done.contains(&unit)
        {
            done.push(unit);
            run.run(systemctl(&["restart", "--", unit])).await;
            ok &= run
                .run(systemctl(&["is-active", "--quiet", "--", unit]))
                .await
                .ok
                || account_unit(unit).is_some();
        }
    }
    ok
}

/// After a failed switch put the files back: does the steps of `unit_states::way_back`. False when
/// one fails, but for a unit of one account: that one must not hold every later change.
pub async fn bring_back<R: HostRun>(run: &R, steps: &[HostAction]) -> bool {
    let mut ok = true;
    for step in steps {
        let HostAction::Systemd { verb, unit } = step else {
            continue;
        };
        let done = match verb.as_str() {
            "enable" => run.run(systemctl(&["enable", "--no-reload", "--", unit])),
            verb => run.run(systemctl(&[verb, "--", unit])),
        }
        .await;
        if !done.ok {
            tracing::warn!(unit, verb, error = %done.stderr.trim(), "a unit the refused change ended did not come back");
            ok &= account_unit(unit).is_some();
        }
    }
    ok
}

/// After the files are back: the services all accounts share run on with the refused ones until
/// they read them again, so each step of theirs that was attempted is done again.
/// `services` are the units the files put back belong to.
pub async fn reload_restored<R: HostRun>(
    run: &R,
    attempted: &[HostAction],
    put_back: &BTreeSet<&str>,
    services: &BTreeSet<String>,
) {
    for action in attempted {
        let (verb, unit) = match action {
            HostAction::Systemd { verb, unit }
                if AGAIN.contains(&verb.as_str()) && services.contains(&full_name(unit)) =>
            {
                (verb.as_str(), unit)
            }
            HostAction::RestartOnChange { unit, inputs }
                if account_unit(unit).is_none() && read_any(inputs, put_back) =>
            {
                ("restart", unit)
            }
            // The live rules, with the bans that go in after them.
            HostAction::Exec { argv, .. }
                if argv.first().is_some_and(|program| program == NFT)
                    && put_back.contains("/etc/nftables.conf") =>
            {
                let done = run.run(argv.clone()).await;
                if !done.ok {
                    tracing::warn!(error = %done.stderr.trim(), "the firewall rules from before the refused change were not loaded");
                }
                continue;
            }
            _ => continue,
        };
        let done = run.run(systemctl(&[verb, "--", unit])).await;
        if !done.ok {
            tracing::warn!(unit, error = %done.stderr.trim(), "a service did not take its files from before the refused change");
        }
    }
}

fn read_any(inputs: &[String], put_back: &BTreeSet<&str>) -> bool {
    inputs.iter().any(|p| put_back.contains(p.as_str()))
}

pub(crate) fn full_name(unit: &str) -> String {
    if unit.contains('.') {
        unit.to_owned()
    } else {
        format!("{unit}.service")
    }
}

/// The PHP pools of accounts that were restarted on a file that was put back since.
pub fn pools_to_restart(attempted: &[HostAction], put_back: &BTreeSet<&str>) -> Vec<String> {
    attempted
        .iter()
        .filter_map(|action| match action {
            HostAction::RestartOnChange { unit, inputs }
                if account_unit(unit).is_some() && read_any(inputs, put_back) =>
            {
                Some(unit.clone())
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::web_backend_actions;
    use crate::executor::CommandResult;
    use std::sync::Mutex;
    use xpanel_core::{Engine, OsFamily};
    use xpanel_os::{SupportedOs, SupportedOsId, profile_for_supported_os};

    /// systemd as a set of active units; every call is recorded.
    #[derive(Default)]
    struct Systemd {
        active: Mutex<BTreeSet<String>>,
        enabled: Mutex<BTreeSet<String>>,
        /// A unit whose start fails, as an engine with a broken configuration does.
        broken: Option<&'static str>,
        calls: Mutex<Vec<String>>,
    }

    impl HostRun for Systemd {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            self.calls.lock().unwrap().push(argv[1..].join(" "));
            let unit = argv.last().cloned().unwrap_or_default();
            let mut active = self.active.lock().unwrap();
            let mut enabled = self.enabled.lock().unwrap();
            let ok = match argv[1].as_str() {
                "is-active" => active.contains(&unit),
                "is-enabled" => enabled.contains(&unit),
                "enable" => {
                    enabled.insert(unit);
                    true
                }
                "disable" => {
                    enabled.remove(&unit);
                    true
                }
                "start" | "restart" if self.broken == Some(unit.as_str()) => false,
                "start" | "reload" | "restart" => {
                    active.insert(unit);
                    true
                }
                "stop" => {
                    active.remove(&unit);
                    true
                }
                _ => true,
            };
            CommandResult {
                ok,
                code: i32::from(!ok),
                stdout: String::new(),
                stderr: String::new(),
            }
        }
        async fn read(&self, _path: &str) -> Option<String> {
            None
        }
    }

    impl Systemd {
        async fn apply(&self, actions: &[HostAction]) -> usize {
            for (i, a) in actions.iter().enumerate() {
                if let HostAction::Systemd { verb, unit } = a
                    && !self.run(systemctl(&[verb, "--", unit])).await.ok
                {
                    return i;
                }
            }
            actions.len()
        }
    }

    const BACKENDS: [&str; 2] = ["apache2", "lshttpd"];

    fn switch_to_ols() -> Vec<HostAction> {
        backend(Engine::Openlitespeed, |_| true)
    }

    fn backend(engine: Engine, installed: impl Fn(&str) -> bool) -> Vec<HostAction> {
        let os = profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        })
        .unwrap();
        web_backend_actions(engine, &os, installed)
    }

    #[tokio::test]
    async fn the_units_a_refused_change_ended_come_back() {
        let host = Systemd {
            broken: Some("xpanel-caldav-a.service"),
            ..Systemd::default()
        };
        let step = |verb: &str, unit: &str| HostAction::Systemd {
            verb: verb.to_owned(),
            unit: unit.to_owned(),
        };
        let mut steps = vec![
            step("enable", "xpanel-cron-a-1.timer"),
            step("start", "xpanel-cron-a-1.timer"),
            step("start", "xpanel-caldav-a.service"),
        ];
        // What one account's unit does must not hold every later change; a shared one does.
        assert!(bring_back(&host, &steps).await);
        assert!(
            host.active
                .lock()
                .unwrap()
                .contains("xpanel-cron-a-1.timer")
        );
        assert!(
            host.enabled
                .lock()
                .unwrap()
                .contains("xpanel-cron-a-1.timer")
        );
        let host = Systemd {
            broken: Some("pure-ftpd"),
            ..Systemd::default()
        };
        steps.push(step("start", "pure-ftpd"));
        assert!(!bring_back(&host, &steps).await);
    }

    #[tokio::test]
    async fn a_failed_generation_stops_the_units_it_created() {
        let host = Systemd::default();
        let created = ["xpanel-a.service".to_owned(), "xpanel-b.timer".to_owned()];
        assert!(stop_created(&host, &[]).await);
        assert!(stop_created(&host, &created).await);
        assert_eq!(
            host.calls.lock().unwrap().as_slice(),
            [
                "disable --now -- xpanel-a.service xpanel-b.timer",
                "reset-failed -- xpanel-a.service xpanel-b.timer"
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_switch_restarts_restored_units_on_their_restored_files() {
        let pool = "xpanel-php-fpm-alice-8.3.service";
        let actions = vec![
            HostAction::SystemdDaemonReload,
            HostAction::Systemd {
                verb: "restart".to_owned(),
                unit: "xpanel-app-alice-shop.service".to_owned(),
            },
            HostAction::Systemd {
                verb: "restart".to_owned(),
                unit: pool.to_owned(),
            },
        ];
        let host = Systemd::default();
        let restored = unit_names(
            [
                "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
                "/etc/systemd/system/xpanel-app-alice-shop.service",
                "/etc/xpanel/accounts/alice/php-fpm/8.3.conf",
                "/etc/systemd/system/x.service.d/override.conf",
            ]
            .into_iter(),
        );
        assert_eq!(
            restored,
            [pool, "xpanel-app-alice-shop.service"].map(str::to_owned)
        );
        assert!(restart_restored(&host, &actions, &restored).await);
        assert_eq!(
            host.calls.lock().unwrap().as_slice(),
            [
                "restart -- xpanel-app-alice-shop.service",
                "is-active --quiet -- xpanel-app-alice-shop.service",
                format!("restart -- {pool}").as_str(),
                format!("is-active --quiet -- {pool}").as_str(),
            ]
        );
        // A restored unit the server shares that still does not start is reported; one of a
        // single account is not, and nothing restored needs no call.
        let shared = "xpanel-mcp.service";
        for (unit, came_back) in [(shared, false), (pool, true)] {
            let broken = Systemd {
                broken: Some(unit),
                ..Default::default()
            };
            let restarted = [HostAction::Systemd {
                verb: "restart".to_owned(),
                unit: unit.to_owned(),
            }];
            assert_eq!(
                restart_restored(&broken, &restarted, &[unit.to_owned()]).await,
                came_back
            );
        }
        let idle = Systemd::default();
        assert!(restart_restored(&idle, &actions, &[]).await);
        assert!(idle.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_change_reaches_the_processes_again_after_its_files_are_back() {
        let systemd = |verb: &str, unit: &str| HostAction::Systemd {
            verb: verb.to_owned(),
            unit: unit.to_owned(),
        };
        let input = |user: &str| format!("/etc/xpanel/accounts/{user}/php-fpm/8.3.pool.conf");
        let unit = |user: &str| format!("xpanel-php-fpm-{user}-8.3.service");
        let pool = |user: &str| HostAction::RestartOnChange {
            unit: unit(user),
            inputs: vec![input(user)],
        };
        let status = "/etc/apache2/conf-enabled/xpanel-status.conf";
        let attempted = [
            pool("alice"),
            pool("bob"),
            pool("carol"),
            systemd("start", "apache2"),
            systemd("reload", "apache2"),
            HostAction::RestartOnChange {
                unit: "apache2.service".to_owned(),
                inputs: vec![status.to_owned()],
            },
            systemd("reload-or-restart", "nginx"),
            systemd("reload-or-restart", "dovecot"),
            systemd("start", "mariadb"),
        ];
        let (alice, carol) = (input("alice"), input("carol"));
        let put_back = BTreeSet::from([alice.as_str(), carol.as_str(), "/etc/nginx/x.conf"]);
        assert_eq!(
            pools_to_restart(&attempted, &put_back),
            [unit("alice"), unit("carol")]
        );
        let host = Systemd::default();
        let services = BTreeSet::from(["nginx.service".to_owned(), "apache2.service".to_owned()]);
        reload_restored(&host, &attempted, &put_back, &services).await;
        assert_eq!(
            host.calls.lock().unwrap().as_slice(),
            ["reload -- apache2", "reload-or-restart -- nginx"]
        );
        // The live firewall rules are the refused ones too.
        let load = ["/usr/sbin/nft", "-f", "/etc/nftables.conf"].map(str::to_owned);
        let rules = [HostAction::Exec {
            argv: load.to_vec(),
            run_as_user: None,
        }];
        for (file, calls) in [("/etc/nftables.conf", 1), (status, 0)] {
            let host = Systemd::default();
            reload_restored(&host, &rules, &BTreeSet::from([file]), &BTreeSet::new()).await;
            assert_eq!(host.calls.lock().unwrap().len(), calls);
        }
        let host = Systemd::default();
        reload_restored(
            &host,
            &attempted,
            &BTreeSet::from([status]),
            &BTreeSet::new(),
        )
        .await;
        assert_eq!(
            host.calls.lock().unwrap().as_slice(),
            ["restart -- apache2.service"]
        );
    }

    #[tokio::test]
    async fn a_switch_that_fails_to_start_openlitespeed_brings_apache_back() {
        let actions = switch_to_ols();
        let host = Systemd {
            active: Mutex::new(BTreeSet::from(["apache2".to_string()])),
            broken: Some("lshttpd"),
            ..Default::default()
        };
        let before = running_before(&host, &actions, &BACKENDS).await;
        assert_eq!(before, ["apache2"]);
        let failed_at = host.apply(&actions).await;
        assert!(host.active.lock().unwrap().is_empty(), "Apache stopped");
        assert!(restore(&host, &actions[..=failed_at], &BACKENDS, &before).await);
        assert_eq!(
            *host.active.lock().unwrap(),
            BTreeSet::from(["apache2".to_string()])
        );
        assert_eq!(
            host.calls.lock().unwrap().as_slice(),
            [
                "is-active --quiet -- apache2",
                "stop -- apache2",
                "disable -- apache2",
                "enable -- lshttpd",
                "start -- lshttpd",
                "stop -- lshttpd",
                "disable -- lshttpd",
                "reset-failed -- lshttpd",
                "enable -- apache2",
                "start -- apache2",
                "is-active --quiet -- apache2",
            ]
        );
    }

    #[tokio::test]
    async fn a_backend_that_did_not_start_is_left_as_it_was_when_no_other_was_stopped() {
        let actions = backend(Engine::Apache, |_| false);
        for enabled in [false, true] {
            let host = Systemd {
                broken: Some("apache2"),
                ..Default::default()
            };
            if enabled {
                host.run(systemctl(&["enable", "--", "apache2"])).await;
            }
            let before = running_before(&host, &actions, &BACKENDS).await;
            let failed_at = host.apply(&actions).await;
            host.calls.lock().unwrap().clear();
            assert!(restore(&host, &actions[..=failed_at], &BACKENDS, &before).await);
            assert_eq!(host.enabled.lock().unwrap().contains("apache2"), enabled);
            let stopped = host
                .calls
                .lock()
                .unwrap()
                .contains(&"stop -- apache2".to_owned());
            assert_eq!(stopped, !enabled);
        }
    }

    #[tokio::test]
    async fn a_generation_failing_before_the_handoff_or_on_a_stopped_engine_changes_no_unit() {
        let actions = switch_to_ols();
        // The config test failed: no post-action ran.
        let host = Systemd {
            active: Mutex::new(BTreeSet::from(["apache2".to_string()])),
            ..Default::default()
        };
        let before = running_before(&host, &actions, &BACKENDS).await;
        assert!(restore(&host, &[], &BACKENDS, &before).await);
        assert_eq!(host.calls.lock().unwrap().len(), 1);
        // OpenLiteSpeed already serves; Apache was not running, so nothing comes back.
        let steady = Systemd {
            active: Mutex::new(BTreeSet::from(["lshttpd".to_string()])),
            ..Default::default()
        };
        let before = running_before(&steady, &actions, &BACKENDS).await;
        assert!(before.is_empty());
        assert!(restore(&steady, &actions, &BACKENDS, &before).await);
        assert_eq!(
            *steady.active.lock().unwrap(),
            BTreeSet::from(["lshttpd".to_string()])
        );
    }

    #[test]
    fn the_engine_runs_reloaded_and_the_other_engine_stops_only_when_installed() {
        let actions = switch_to_ols();
        let verbs: Vec<String> = actions
            .iter()
            .map(|a| match a {
                HostAction::Systemd { verb, unit } => format!("{verb} {unit}"),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            verbs,
            [
                "stop apache2",
                "disable apache2",
                "enable lshttpd",
                "start lshttpd",
                "reload lshttpd"
            ]
        );
        let os = profile_for_supported_os(&SupportedOs {
            family: OsFamily::Rhel,
            id: SupportedOsId::Almalinux,
            version_id: "9.4".to_string(),
            major: 9,
            codename: String::new(),
        })
        .unwrap();
        let apache = web_backend_actions(Engine::Apache, &os, |_| false);
        assert_eq!(
            apache.len(),
            3,
            "no stop of an engine that is not installed"
        );
        assert!(
            matches!(&apache[2], HostAction::Systemd { verb, unit } if verb == "reload" && unit == "httpd")
        );
    }

    /// An account with one PHP site on an OpenLiteSpeed server.
    fn one_site() -> crate::ports::StateSnapshot {
        use crate::ports::{
            AccountRecord, DomainPhpConfig, DomainRecord, ExtendedAccountFields, FeatureListRecord,
            PlanRecord, ServerRecord, ServerSettingsRecord, StateSnapshot,
        };
        use std::collections::BTreeMap;
        use xpanel_core::{
            Account, AccountStatus, ApacheMpm, DomainKind, Limit, PhpHandler, PlanCaps,
            ResourceLimits, ShellAccess, SiteType,
        };
        let b = Limit::Bounded;
        StateSnapshot {
            server: Some(ServerRecord {
                settings: ServerSettingsRecord {
                    hostname: "srv.example.test".to_string(),
                    nameservers: vec!["ns1.example.test".to_string()],
                    admin_email: Some("ops@example.test".to_string()),
                    engine: Engine::Openlitespeed,
                    apache_mpm: ApacheMpm::Itk,
                    panel_port: 2087,
                    ssh_port: 22,
                    nginx: None,
                    apache: None,
                    backend_port: 8080,
                    backend_tls_port: 8443,
                    default_site: None,
                    default_php_version: Some("8.3".to_string()),
                    php_function_exceptions: Vec::new(),
                    php_ini: BTreeMap::from([(
                        "8.3".to_string(),
                        BTreeMap::from([("memory_limit".to_string(), "256M".to_string())]),
                    )]),
                    php_pool_defaults: None,
                    web: None,
                    ssh: None,
                    ftp: None,
                    edge: None,
                    default_ttl: None,
                    host_tuning: None,
                },
            }),
            plans: vec![PlanRecord {
                id: "p1".to_string(),
                name: "Standard".to_string(),
                owner_id: None,
                feature_list_id: "fl1".to_string(),
                resources: ResourceLimits {
                    disk_mb: b(4096),
                    bandwidth_mb_month: b(40960),
                    io_read_bps: Limit::Unlimited,
                    io_write_bps: Limit::Unlimited,
                    io_read_iops: Limit::Unlimited,
                    io_write_iops: Limit::Unlimited,
                    memory_mb: b(1024),
                    max_processes: b(64),
                    cpu_percent: b(200),
                },
                caps: PlanCaps {
                    addon_domains: b(5),
                    alias_domains: b(5),
                    subdomains: b(10),
                    mailboxes: b(10),
                    forwarders: b(10),
                    mailing_lists: b(2),
                    ftp_accounts: b(5),
                    databases: b(5),
                    php_workers: b(4),
                },
                enforce_bandwidth: true,
                shell: Some(ShellAccess::None),
            }],
            feature_lists: vec![FeatureListRecord {
                id: "fl1".to_string(),
                name: "default".to_string(),
                owner_id: None,
                disabled: Vec::new(),
            }],
            accounts: vec![AccountRecord {
                account: Account {
                    id: "11111111-1111-4111-8111-111111111111".to_string(),
                    username: "alice".to_string(),
                    uid: 20003,
                    gid: 20003,
                    home: "/home/alice".to_string(),
                    primary_domain: "alice.example.test".to_string(),
                    plan_id: "p1".to_string(),
                    owner_id: None,
                    status: AccountStatus::Active,
                    suspend_reason: None,
                    contact_email: "alice@example.test".to_string(),
                    ipv4: "192.0.2.10".to_string(),
                    ipv6: None,
                    shell: ShellAccess::None,
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                },
                extra: ExtendedAccountFields {
                    limits: serde_json::from_value(
                        serde_json::json!({ "caps": { "phpWorkers": 6 } }),
                    )
                    .expect("limits"),
                    ..Default::default()
                },
            }],
            domains: vec![DomainRecord {
                id: "55555555-5555-4555-8555-555555555555".to_string(),
                account_id: "11111111-1111-4111-8111-111111111111".to_string(),
                name: "alice.example.test".to_string(),
                kind: DomainKind::Primary,
                parent_id: None,
                doc_root: "/home/alice/public_html".to_string(),
                site_type: SiteType::Php,
                upstream: None,
                redirect: None,
                // Saved for Apache: OpenLiteSpeed serves it with lsphp.
                php: Some(DomainPhpConfig {
                    handler: PhpHandler::Fpm,
                    version: "8.3".to_string(),
                    fpm: xpanel_os::FpmSettings {
                        max_children: 8,
                        ..Default::default()
                    },
                    ini: BTreeMap::new(),
                    disabled_functions: Vec::new(),
                    slow_log_seconds: None,
                }),
                wildcard: false,
                wildcard_doc_root: None,
                certificate_id: None,
                suspended: false,
                expires_at: None,
                path_quota_mb: None,
                index_files: None,
                ipv4: None,
                ipv6: None,
                proxy: None,
                force_https: None,
                site: None,
            }],
            ..Default::default()
        }
    }

    fn ubuntu() -> SupportedOs {
        SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        }
    }

    #[test]
    fn a_pool_is_as_large_as_the_largest_of_its_sites_asks_for() {
        let mut snap = one_site();
        let mut shop = snap.domains[0].clone();
        shop.id = "66666666-6666-4666-8666-666666666666".to_string();
        shop.name = "shop.example.test".to_string();
        shop.kind = xpanel_core::DomainKind::Addon;
        shop.doc_root = "/home/alice/shop".to_string();
        let mut size = |sites: [u32; 2], engine| {
            for (site, workers) in [&mut snap.domains[0], &mut shop].into_iter().zip(sites) {
                site.php.as_mut().unwrap().fpm.max_children = workers;
            }
            snap.domains.truncate(1);
            snap.domains.push(shop.clone());
            snap.server.as_mut().unwrap().settings.engine = engine;
            let compiled = crate::reconciler::compile_desired_generation_for_root(
                &snap,
                &ubuntu(),
                None,
                None,
            )
            .expect("compile");
            let (path, key) = match engine {
                Engine::Openlitespeed => ("/usr/local/lsws/conf/httpd_config.conf", "maxConns"),
                _ => (
                    "/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf",
                    "pm.max_children =",
                ),
            };
            let file = compiled.files.iter().find(|f| f.path == path).unwrap();
            let mut lines = file.content.lines().map(str::trim);
            let of_alice = lines.find_map(|l| l.strip_prefix(key)).unwrap();
            of_alice.trim().parse::<u32>().unwrap()
        };
        for engine in [Engine::Apache, Engine::Openlitespeed] {
            assert_eq!(size([3, 5], engine), 5, "{engine:?}");
            assert_eq!(size([5, 3], engine), 5, "{engine:?}");
            // The account's own limit holds the pool, whatever its sites ask for.
            assert_eq!(size([3, 9], engine), 6, "{engine:?}");
        }
    }

    #[test]
    fn an_openlitespeed_generation_renders_lsphp_sites_tests_the_config_and_runs_no_fpm() {
        let snap = one_site();
        let os = ubuntu();
        let compiled =
            crate::reconciler::compile_desired_generation_for_root(&snap, &os, None, None)
                .expect("compile");
        let file = |path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .unwrap_or_else(|| panic!("{path} missing"))
        };
        let server = file("/usr/local/lsws/conf/httpd_config.conf");
        assert_eq!((server.mode, server.owner.as_str()), (0o644, "root"));
        for line in [
            "  address                 127.0.0.1:8080",
            "  map                     alice.example.test alice.example.test, www.alice.example.test",
            "extprocessor lsphp-alice-83 {",
            "  extUser                 alice",
            // The account's own limit: the plan's is 4, and the site was saved with 8.
            "  maxConns                6",
            "virtualhost alice.example.test {",
        ] {
            assert!(
                server.content.lines().any(|l| l == line),
                "{line}\n{}",
                server.content
            );
        }
        let vhconf = file("/usr/local/lsws/conf/vhosts/alice.example.test/vhconf.conf");
        assert!(vhconf.content.contains("lsapi:lsphp-alice-83 php"));
        // The server php.ini reaches the site, which has no pool file under OpenLiteSpeed.
        assert!(vhconf.content.contains("php_value memory_limit \"256M\""));
        assert!(
            compiled
                .files
                .iter()
                .all(|f| !f.path.contains("php-fpm") && !f.path.starts_with("/etc/apache2/"))
        );
        assert!(
            compiled
                .tests
                .iter()
                .any(|t| t.name == "openlitespeed"
                    && t.argv == ["/usr/local/lsws/bin/lshttpd", "-t"])
        );
        assert!(!compiled.tests.iter().any(|t| t.name == "apache"));
        // Its workers read the web folders and only pass the ones above them.
        let alice = &snap.accounts[0].account;
        let access = |roots: &[&str]| {
            crate::compiler::engine_access(alice, roots.iter().map(|r| r.to_string()))
        };
        assert!(
            compiled
                .pre_actions
                .contains(&access(&["/home/alice/public_html"]))
        );
        let HostAction::LetEngineRead { above, folders, .. } = access(&[
            "/home/alice/public_html",
            "/home/alice/public_html/blog",
            "/home/alice/sites/shop",
            "/home/alice",
            "/home/alicia/public_html",
        ]) else {
            panic!()
        };
        assert_eq!(above, ["/home/alice", "/home/alice/sites"]);
        assert_eq!(
            folders,
            [
                "/home/alice/public_html",
                "/home/alice/public_html/blog",
                "/home/alice/sites/shop"
            ]
        );
        let reload = compiled.post_actions.iter().position(|a| {
            matches!(a,
            HostAction::Systemd { verb, unit } if verb == "reload" && unit == "lshttpd")
        });
        let start = compiled.post_actions.iter().position(|a| {
            matches!(a,
            HostAction::Systemd { verb, unit } if verb == "start" && unit == "lshttpd")
        });
        assert!(
            start.is_some() && start < reload,
            "{:?}",
            compiled.post_actions
        );
    }
}
