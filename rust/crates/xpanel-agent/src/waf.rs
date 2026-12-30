//! The nginx edge WAF: the saved server-wide lists and limits, the per-domain ModSecurity
//! switches and the deployed custom rules become the edge settings the compiler renders.
//!
//! ModSecurity is rendered only when the policy asks for it, the nginx ModSecurity module is
//! installed and a ModSecurity engine configuration exists; otherwise its state is `host_gated`
//! with the missing piece named, and no ModSecurity directive reaches nginx. `nginx -t` checks
//! every generation before it goes live.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, XpanelError};
use xpanel_os::SupportedOs;
use xpanel_os::types::{
    EdgeExtras, ModsecurityRuleEngine, ModsecuritySettings, RatePer, RuleException, SiteRules,
    VendorRuleFile, WafGlobalPolicy, WafRateLimit, WafSitePolicy,
};
use xpanel_os::web::{MODSEC_VENDOR_DIR, modsec_rule_ids, modsec_rule_problem};
use xpanel_state::paths::server_file;
use xpanel_state::types::{
    AttackMode, SecFloodPolicy, SecRecord, SecWafPolicy, SecWafSites, StoredFirewallState,
    WafException, WafLevel,
};

use crate::state_store::read_json_if_exists;
use crate::waf_vendors::Vendors;

/// The custom rule store `/host/security-tools/waf-rules` keeps.
pub const RULES_STATE: &str = "server/security-tools/waf-rules.json";
const MAX_RULES: usize = 500;

/// Where each OS family installs the nginx connector, its engine configuration and a rule set.
pub struct ModsecPaths {
    pub nginx_module: &'static str,
    /// The first one that exists. The connector ships one that is written for it.
    pub engine_conf: &'static [&'static str],
    pub crs_dir: &'static str,
    pub crs_setup: &'static str,
}

pub fn modsec_paths(family: OsFamily) -> ModsecPaths {
    match family {
        OsFamily::Debian => ModsecPaths {
            nginx_module: "/usr/lib/nginx/modules/ngx_http_modsecurity_module.so",
            engine_conf: &[
                "/etc/nginx/modsecurity.conf",
                "/etc/modsecurity/modsecurity.conf",
            ],
            crs_dir: "/usr/share/modsecurity-crs",
            crs_setup: "/etc/modsecurity/crs/crs-setup.conf",
        },
        OsFamily::Rhel => ModsecPaths {
            nginx_module: "/usr/lib64/nginx/modules/ngx_http_modsecurity_module.so",
            engine_conf: &["/etc/nginx/modsecurity.conf"],
            crs_dir: "/usr/share/mod_modsecurity_crs",
            crs_setup: "/etc/httpd/modsecurity.d/crs-setup.conf",
        },
    }
}

/// What the host offers ModSecurity; tests answer with fixed paths.
pub trait Probe {
    fn file(&self, path: &str) -> bool;
    fn dir(&self, path: &str) -> bool;
    /// `*.conf` names in a directory, in load order.
    fn rule_files(&self, dir: &str) -> Vec<String>;
}

pub struct HostProbe;

impl Probe for HostProbe {
    fn file(&self, path: &str) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
    }
    fn dir(&self, path: &str) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
    }
    fn rule_files(&self, dir: &str) -> Vec<String> {
        crate::waf_vendors::rule_files(Path::new(dir))
    }
}

/// The edge settings of one generation.
pub struct EdgeWaf {
    pub flood: SecFloodPolicy,
    pub attack: Option<AttackMode>,
    pub extras: EdgeExtras,
    /// Per-domain site policy, keyed by domain name.
    pub sites: BTreeMap<String, WafSitePolicy>,
    /// `verified` when ModSecurity is rendered, `off` when the policy turns it off, otherwise
    /// `host_gated` with the reason.
    pub modsecurity: Value,
}

fn read_state<T: serde::de::DeserializeOwned>(root: &Path, rel: &str) -> Result<Option<T>> {
    read_json_if_exists::<T>(&root.join(rel)).map_err(|_| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("saved security configuration {rel} is unreadable; review it before applying"),
        )
    })
}

/// The ModSecurity state on this host for the saved policy, and the settings to render.
pub(crate) fn modsecurity_for(
    enabled: bool,
    family: OsFamily,
    probe: &dyn Probe,
    rules: &Value,
    vendors: &Vendors,
) -> (Option<ModsecuritySettings>, Value) {
    if !enabled {
        return (None, json!({ "state": "off", "reason": null }));
    }
    let paths = modsec_paths(family);
    if !probe.file(paths.nginx_module) {
        return (
            None,
            json!({ "state": "host_gated", "reason": "nginx-modsecurity-module-missing",
                    "message": "ModSecurity is not installed on this server" }),
        );
    }
    let Some(engine_conf) = paths.engine_conf.iter().find(|p| probe.file(p)) else {
        return (
            None,
            json!({ "state": "host_gated", "reason": "modsecurity-engine-config-missing",
                    "message": "the ModSecurity settings file is missing; install the package again" }),
        );
    };
    let crs = probe.dir(paths.crs_dir) && probe.file(paths.crs_setup);
    let crs_disabled = &vendors.crs_disabled_files;
    let crs_files = (crs && !crs_disabled.is_empty()).then(|| {
        probe
            .rule_files(&format!("{}/rules", paths.crs_dir))
            .into_iter()
            .filter(|n| !crs_disabled.contains(n))
            .collect()
    });
    let vendor_files: Vec<VendorRuleFile> = vendors
        .vendors
        .iter()
        .filter(|v| v.enabled)
        .flat_map(|v| {
            probe
                .rule_files(&format!("{MODSEC_VENDOR_DIR}/{}", v.id))
                .into_iter()
                .filter(|name| !v.disabled_files.contains(name))
                .map(|file| VendorRuleFile {
                    vendor: v.id.clone(),
                    archive_sha256: v.archive_sha256.clone(),
                    file,
                })
        })
        .collect();
    let rule_engine = match rules["deployedEngine"].as_str() {
        Some("On") => ModsecurityRuleEngine::On,
        _ => ModsecurityRuleEngine::DetectionOnly,
    };
    let custom: Vec<String> = rules["deployed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["enabled"] == json!(true))
        .filter_map(|r| r["text"].as_str().map(str::to_owned))
        .collect();
    (
        Some(ModsecuritySettings {
            engine_conf: (*engine_conf).to_owned(),
            crs_dir: crs.then(|| paths.crs_dir.to_owned()),
            crs_setup: crs.then(|| paths.crs_setup.to_owned()),
            rule_engine,
            crs_files,
            vendor_files: (!vendor_files.is_empty()).then_some(vendor_files),
            custom_rules: (!custom.is_empty()).then_some(custom),
        }),
        json!({ "state": "verified", "reason": null }),
    )
}

/// Whether nginx loads the rules now, and in which mode: read from its files, not from saved state.
pub fn nginx_uses_rules(main: &str) -> bool {
    main.lines()
        .any(|l| l.trim_start().starts_with("modsecurity_rules_file "))
}

pub fn running_mode(rules_main: &str) -> Option<&str> {
    rules_main
        .lines()
        .find_map(|l| l.strip_prefix("SecRuleEngine "))
}

/// Keep the stricter rate and burst from the two policies. A previously configured
/// WAF limit must never be relaxed by turning on automatic traffic management.
fn request_limit(waf: &SecWafPolicy, flood: &SecFloodPolicy) -> Option<WafRateLimit> {
    let (requests, burst) = match (waf.requests_per_second, flood.web_requests_per_second) {
        (None, None) => return None,
        (Some(rate), None) => (rate, waf.burst.unwrap_or_default()),
        (None, Some(rate)) => (rate, flood.web_request_burst.unwrap_or_default()),
        (Some(w), Some(f)) => (
            w.min(f),
            waf.burst
                .unwrap_or_default()
                .min(flood.web_request_burst.unwrap_or_default()),
        ),
    };
    Some(WafRateLimit {
        requests,
        per: RatePer::Second,
        burst,
        nodelay: Some(!flood.adaptive),
    })
}

/// The attack mode while it lasts; its record stays until the minute it is found to be over.
pub fn active_attack(root: &Path) -> Result<Option<AttackMode>> {
    let now = xpanel_os::time_util::now_epoch_millis();
    Ok(read_state::<AttackMode>(root, "server/attack-mode.json")?
        .filter(|mode| mode.until_ms > now))
}

/// What the administrator and the accounts chose for each site.
pub(crate) fn site_choices(root: &Path) -> Result<SecWafSites> {
    Ok(
        read_state::<SecRecord<SecWafSites>>(root, "server/sec-waf-sites.json")?
            .map(|r| r.policy)
            .unwrap_or_default(),
    )
}

/// Reads the saved WAF, flood, site switch and custom rule state for `domains` (name, account).
pub fn read_edge_waf(
    root: &Path,
    os: &SupportedOs,
    probe: &dyn Probe,
    domains: &[(String, String)],
) -> Result<EdgeWaf> {
    let waf = read_state::<SecRecord<SecWafPolicy>>(root, "server/sec-waf.json")?
        .map(|r| r.policy)
        .unwrap_or_default();
    let flood = read_state::<SecRecord<SecFloodPolicy>>(root, "server/sec-flood.json")?
        .map(|r| r.policy)
        .unwrap_or_default();
    let flood = xpanel_state::validate::validate_stored_flood_policy(&flood)?;
    let attack = active_attack(root)?;
    let flood = if attack.is_some() {
        flood.under_attack()
    } else {
        flood.effective()
    };
    let trusted = read_state::<StoredFirewallState>(root, "server/firewall.json")?
        .map(|f| f.trusted)
        .unwrap_or_default();
    let rate_limit = request_limit(&waf, &flood);
    let chosen = site_choices(root)?;
    let sensors = crate::waf_sensor::read(root)?;
    let fronts = crate::cloudflare_waf::read(root)?;
    let rules = read_state::<Value>(root, RULES_STATE)?.unwrap_or(Value::Null);
    let vendors: Vendors =
        read_state(root, &server_file(crate::waf_vendors::FILE))?.unwrap_or_default();
    let (modsec, modsecurity) =
        modsecurity_for(waf.modsecurity, os.family, probe, &rules, &vendors);
    let cookies_guarded = xpanel_os::profiles::guards_cookies(&os.version_id);
    let mut sites = BTreeMap::new();
    for (name, account_id) in domains {
        // A choice saved for a domain that later moved to another account is not inherited.
        let own = chosen.of(name, account_id);
        let level = chosen.level(name, account_id);
        let sensor = (level == Some(WafLevel::Adaptive))
            .then(|| sensors.of(name, account_id).cloned().unwrap_or_default());
        let rules = match level {
            None | Some(WafLevel::Off) => None,
            Some(WafLevel::Watch) => Some(SiteRules::Watch),
            Some(WafLevel::Normal) => Some(SiteRules::Stop),
            Some(WafLevel::Strict) => Some(SiteRules::Strict),
            Some(WafLevel::Adaptive) => sensor.as_ref().map(|s| s.rules()),
        };
        let left_out: BTreeSet<&WafException> = own
            .into_iter()
            .flat_map(|s| &s.exceptions)
            .chain(sensor.iter().flat_map(|s| &s.open))
            .collect();
        sites.insert(
            name.clone(),
            WafSitePolicy {
                rate_limit: rate_limit.clone(),
                conn_limit: flood.web_connections_per_address,
                modsecurity: level.map(|level| level != WafLevel::Off),
                rules,
                rule_exceptions: left_out
                    .into_iter()
                    .map(|e| RuleException {
                        rule: e.rule,
                        path: e.path.clone(),
                        field: e.field.clone(),
                    })
                    .collect(),
                holds_visitors: sensor.is_some(),
                guard_cookies: cookies_guarded
                    && own.and_then(|s| s.cookies).unwrap_or(chosen.cookies),
                only_through_front: fronts.only_through(name),
                open_to_programs: attack
                    .as_ref()
                    .is_some_and(|a| a.open_sites.iter().any(|site| site == name)),
                ..Default::default()
            },
        );
    }
    Ok(EdgeWaf {
        extras: EdgeExtras {
            waf: Some(WafGlobalPolicy {
                deny_ips: waf.deny_ips,
                deny_paths: waf.deny_paths,
                deny_user_agents: waf.deny_user_agents,
                trusted_ips: trusted,
                deny_status: Some(waf.denied_response),
                sign_in_per_minute: flood.sign_in_per_minute,
                close_slow: flood.enabled && flood.network_reviewed,
                check_visitors: attack.as_ref().is_some_and(|a| a.check_visitors),
                fronts: fronts.networks(),
            }),
            modsecurity: modsec,
            ..Default::default()
        },
        flood,
        attack,
        sites,
        modsecurity,
    })
}

fn invalid(message: &str) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::Validation, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

fn rule_list(value: &Value, what: &str) -> Result<Vec<Value>> {
    let list = value
        .as_array()
        .filter(|l| l.len() <= MAX_RULES)
        .ok_or_else(|| invalid(&format!("{what} are a list of at most 500 rules")))?;
    let mut ids = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(list.len());
    for rule in list {
        let obj = rule
            .as_object()
            .filter(|o| {
                o.len() == 4
                    && ["id", "text", "note", "enabled"]
                        .iter()
                        .all(|k| o.contains_key(*k))
            })
            .ok_or_else(|| {
                invalid("a rule needs an id from 1 to 99999, text, a note and enabled")
            })?;
        let id = obj["id"]
            .as_u64()
            .filter(|i| (1..=99_999).contains(i))
            .ok_or_else(|| {
                invalid("a rule needs an id from 1 to 99999, text, a note and enabled")
            })?;
        let text = obj["text"]
            .as_str()
            .filter(|t| (1..=8192).contains(&t.chars().count()))
            .ok_or_else(|| invalid("a rule is at most 8192 characters"))?;
        if let Some(problem) = modsec_rule_problem(text) {
            let mut e = invalid("this rule cannot be loaded");
            e.detail.insert("reason".to_owned(), json!(problem));
            e.detail.insert("ruleId".to_owned(), json!(id));
            return Err(e);
        }
        if modsec_rule_ids(text) != [id as u32] {
            return Err(invalid("the rule text must carry exactly its own id"));
        }
        let note = obj["note"]
            .as_str()
            .filter(|n| n.chars().count() <= 256 && !n.chars().any(char::is_control))
            .ok_or_else(|| invalid("the note is at most 256 characters on one line"))?;
        let enabled = obj["enabled"]
            .as_bool()
            .ok_or_else(|| invalid("enabled must be true or false"))?;
        if !ids.insert(id) {
            return Err(invalid("rule ids must be distinct"));
        }
        out.push(json!({ "id": id, "text": text, "note": note, "enabled": enabled }));
    }
    Ok(out)
}

fn engine(value: &Value) -> Result<&'static str> {
    match value.as_str() {
        Some("On") => Ok("On"),
        Some("DetectionOnly") => Ok("DetectionOnly"),
        _ => Err(invalid("the rule engine must be On or DetectionOnly")),
    }
}

/// Exactly engine, deployedEngine, staged and deployed, each rule checked as nginx would load it.
pub fn parse_rules(value: &Value) -> Result<Value> {
    let obj = value
        .as_object()
        .filter(|o| {
            o.len() == 4
                && ["engine", "deployedEngine", "staged", "deployed"]
                    .iter()
                    .all(|k| o.contains_key(*k))
        })
        .ok_or_else(|| {
            invalid("WAF rules need exactly engine, deployedEngine, staged and deployed")
        })?;
    Ok(json!({
        "engine": engine(&obj["engine"])?,
        "deployedEngine": engine(&obj["deployedEngine"])?,
        "staged": rule_list(&obj["staged"], "staged rules")?,
        "deployed": rule_list(&obj["deployed"], "deployed rules")?,
    }))
}

pub fn default_rules() -> Value {
    json!({ "engine": "DetectionOnly", "deployedEngine": "DetectionOnly", "staged": [], "deployed": [] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_http_limits_respect_stricter_waf_and_zero_burst() {
        let adaptive = SecFloodPolicy {
            network_reviewed: true,
            enabled: true,
            adaptive: true,
            ..Default::default()
        }
        .effective();
        let mut waf = SecWafPolicy::default();
        let rate = request_limit(&waf, &adaptive).unwrap();
        assert_eq!(
            (rate.requests, rate.burst, rate.nodelay),
            (45, 90, Some(false))
        );
        waf.requests_per_second = Some(15);
        let rate = request_limit(&waf, &adaptive).unwrap();
        assert_eq!((rate.requests, rate.burst), (15, 0));
        waf.requests_per_second = Some(60);
        waf.burst = Some(20);
        let rate = request_limit(&waf, &adaptive).unwrap();
        assert_eq!((rate.requests, rate.burst), (45, 20));
        let off = SecFloodPolicy::default();
        let rate = request_limit(&waf, &off).unwrap();
        assert_eq!(
            (rate.requests, rate.burst, rate.nodelay),
            (60, 20, Some(true))
        );
        assert!(request_limit(&SecWafPolicy::default(), &off).is_none());
    }

    #[test]
    fn each_site_gets_its_own_level_cookies_and_exceptions() {
        let dir = crate::test_dir::TestDir::new("xpanel-edge-waf");
        std::fs::create_dir_all(dir.join("server")).unwrap();
        let exception = json!({ "rule": 942100, "path": "/cart", "field": "ARGS:note" });
        let policy = json!({ "adaptive": true, "cookies": true, "sites": {
            "own.example": { "accountId": "a", "modsecurity": true, "level": "strict", "cookies": false, "exceptions": [exception] },
            "off.example": { "accountId": "a", "modsecurity": false },
            "moved.example": { "accountId": "before", "modsecurity": false, "exceptions": [exception] },
        } });
        let record = json!({ "version": 1, "policy": policy, "updatedAt": "2026-01-01T00:00:00Z" });
        std::fs::write(
            dir.join("server/sec-waf-sites.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let os = |id, family, version: &str| SupportedOs {
            family,
            id,
            version_id: version.to_owned(),
            major: version.split('.').next().unwrap().parse().unwrap(),
            codename: String::new(),
        };
        let sites = ["own.example", "off.example", "moved.example", "new.example"]
            .map(|name| (name.to_owned(), "a".to_owned()));
        let probe = Fake {
            files: vec![],
            dirs: vec![],
        };
        let new_system = os(xpanel_os::SupportedOsId::Ubuntu, OsFamily::Debian, "24.04");
        let edge = read_edge_waf(&dir, &new_system, &probe, &sites).unwrap();
        let of = |name: &str| {
            let site = &edge.sites[name];
            (site.rules, site.holds_visitors, site.guard_cookies)
        };
        assert_eq!(of("own.example"), (Some(SiteRules::Strict), false, false));
        assert_eq!(of("off.example"), (None, false, true));
        // A sensor that measured nothing yet writes attacks down and stops none.
        for name in ["moved.example", "new.example"] {
            assert_eq!(of(name), (Some(SiteRules::Watch), true, true), "{name}");
            assert!(edge.sites[name].rule_exceptions.is_empty());
        }
        let left_out = &edge.sites["own.example"].rule_exceptions;
        assert_eq!(left_out.len(), 1);
        assert_eq!(left_out[0].field.as_deref(), Some("ARGS:note"));
        let old_system = os(xpanel_os::SupportedOsId::Ubuntu, OsFamily::Debian, "22.04");
        let edge = read_edge_waf(&dir, &old_system, &probe, &sites).unwrap();
        assert!(edge.sites.values().all(|site| !site.guard_cookies));
    }

    struct Fake {
        files: Vec<&'static str>,
        dirs: Vec<&'static str>,
    }

    impl Probe for Fake {
        fn file(&self, path: &str) -> bool {
            self.files.contains(&path)
        }
        fn dir(&self, path: &str) -> bool {
            self.dirs.contains(&path)
        }
        fn rule_files(&self, _dir: &str) -> Vec<String> {
            vec!["REQUEST-901.conf".to_owned(), "REQUEST-942.conf".to_owned()]
        }
    }

    fn rule(id: u32) -> Value {
        json!({ "id": id, "text": format!("SecRule ARGS \"@contains evil\" \"id:{id},phase:2,deny\""), "note": "", "enabled": true })
    }

    #[test]
    fn modsecurity_needs_the_module_and_an_engine_configuration() {
        let rules = json!({ "engine": "On", "deployedEngine": "DetectionOnly", "staged": [], "deployed": [rule(10001)] });
        let none = Fake {
            files: vec![],
            dirs: vec![],
        };
        let (settings, state) =
            modsecurity_for(true, OsFamily::Debian, &none, &rules, &Vendors::default());
        assert!(settings.is_none());
        assert_eq!(state["state"], json!("host_gated"));
        assert_eq!(state["reason"], json!("nginx-modsecurity-module-missing"));

        let module_only = Fake {
            files: vec!["/usr/lib/nginx/modules/ngx_http_modsecurity_module.so"],
            dirs: vec![],
        };
        let (_, state) = modsecurity_for(
            true,
            OsFamily::Debian,
            &module_only,
            &rules,
            &Vendors::default(),
        );
        assert_eq!(state["reason"], json!("modsecurity-engine-config-missing"));

        let vendors: Vendors = serde_json::from_value(json!({
            "crsDisabledFiles": ["REQUEST-942.conf"],
            "vendors": [
                { "id": "ex", "name": "Example", "description": "", "version": "1",
                  "enabled": true, "autoUpdate": false, "disabledFiles": ["REQUEST-901.conf"] },
                { "id": "off", "name": "Off", "description": "", "version": "1",
                  "enabled": false, "autoUpdate": false, "disabledFiles": [] },
            ],
        }))
        .unwrap();
        let host = Fake {
            files: vec![
                "/usr/lib/nginx/modules/ngx_http_modsecurity_module.so",
                "/etc/modsecurity/modsecurity.conf",
                "/etc/modsecurity/crs/crs-setup.conf",
            ],
            dirs: vec!["/usr/share/modsecurity-crs"],
        };
        let (settings, state) = modsecurity_for(true, OsFamily::Debian, &host, &rules, &vendors);
        assert_eq!(state["state"], json!("verified"));
        let s = settings.unwrap();
        assert_eq!(s.engine_conf, "/etc/modsecurity/modsecurity.conf");
        assert_eq!(s.rule_engine, ModsecurityRuleEngine::DetectionOnly);
        assert_eq!(s.crs_files, Some(vec!["REQUEST-901.conf".to_owned()]));
        assert_eq!(s.custom_rules.as_ref().map(Vec::len), Some(1));
        let loaded = s.vendor_files.unwrap();
        assert!(
            loaded
                .iter()
                .all(|f| f.vendor == "ex" && f.file == "REQUEST-942.conf")
        );
        assert_eq!(loaded.len(), 1);

        let (settings, state) =
            modsecurity_for(false, OsFamily::Debian, &host, &rules, &Vendors::default());
        assert!(settings.is_none());
        assert_eq!(state["state"], json!("off"));
    }

    #[test]
    fn custom_rules_are_checked_as_the_typescript_did() {
        let ok = json!({ "engine": "On", "deployedEngine": "DetectionOnly", "staged": [rule(10001)], "deployed": [] });
        assert_eq!(parse_rules(&ok).unwrap()["staged"][0]["id"], json!(10001));
        let wrong_id = json!({ "engine": "On", "deployedEngine": "DetectionOnly",
            "staged": [{ "id": 5, "text": "SecRule ARGS \"x\" \"id:6,deny\"", "note": "", "enabled": true }], "deployed": [] });
        assert_eq!(
            parse_rules(&wrong_id).unwrap_err().code,
            ErrorCode::Validation
        );
        let include = json!({ "engine": "On", "deployedEngine": "DetectionOnly",
            "staged": [{ "id": 7, "text": "Include /etc/passwd", "note": "", "enabled": true }], "deployed": [] });
        let err = parse_rules(&include).unwrap_err();
        assert_eq!(err.detail["reason"], json!("forbidden_directive"));
        // A comment may name any directive; a continued line may not, even when it looks like one.
        assert_eq!(
            modsec_rule_problem("# SecGeoLookupDb /x\nSecMarker A\n"),
            None
        );
        for hidden in [
            "SecAction \"id:7,\\\n# exec:/bin/x\"",
            "SecAction \"id:7,ex\\\nec:/bin/x\"",
            "# a comment \\\nInclude /etc/passwd",
        ] {
            assert_eq!(modsec_rule_problem(hidden), Some("forbidden_directive"));
        }
        let dup = json!({ "engine": "On", "deployedEngine": "DetectionOnly", "staged": [rule(9), rule(9)], "deployed": [] });
        assert!(parse_rules(&dup).is_err());
        let extra = json!({ "engine": "On", "deployedEngine": "DetectionOnly", "staged": [], "deployed": [], "x": 1 });
        assert!(parse_rules(&extra).is_err());
        assert!(parse_rules(&json!({ "engine": "Off", "deployedEngine": "DetectionOnly", "staged": [], "deployed": [] })).is_err());
    }
}
