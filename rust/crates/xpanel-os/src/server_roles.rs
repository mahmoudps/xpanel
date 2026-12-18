//! cPanel Server Profile and the DNS and FTP server selection: which service roles this server
//! runs. The API saves and reviews the choice; the agent's generation starts or stops the daemons
//! of the roles it manages.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use xpanel_core::{ErrorCode, Result, XpanelError};

/// Every role in display order.
pub const SERVER_ROLES: [&str; 7] = ["web", "mail", "spam", "dns", "ftp", "mysql", "postgresql"];

/// A profile's roles that always run and those the operator may add.
pub fn profile_roles(profile: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match profile {
        "full" => (
            &["web", "mail", "spam", "dns", "ftp", "mysql"][..],
            &["postgresql"][..],
        ),
        "dns-only" => (&["dns"][..], &["mail", "mysql"][..]),
        "mail-only" => (&["mail", "spam"][..], &["dns", "mysql"][..]),
        "database" => (&["mysql"][..], &["postgresql", "dns"][..]),
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerRoleState {
    pub profile: String,
    pub optional: Vec<String>,
    pub dns_server: String,
    pub ftp_server: String,
}

impl Default for ServerRoleState {
    fn default() -> Self {
        Self {
            profile: "full".to_string(),
            optional: Vec::new(),
            dns_server: "powerdns".to_string(),
            ftp_server: "pure-ftpd".to_string(),
        }
    }
}

fn invalid(message: &str, reason: &str) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::Validation, message);
    err.detail
        .insert("reason".to_string(), serde_json::json!(reason));
    err
}

/// PowerDNS and Pure-FTPd are the only daemons, each with a disable choice.
pub fn validate_server_roles(s: &ServerRoleState) -> Result<ServerRoleState> {
    let (_, allowed) = profile_roles(&s.profile)
        .ok_or_else(|| invalid("unknown server profile", "profile_unknown"))?;
    let chosen: BTreeSet<&str> = s.optional.iter().map(String::as_str).collect();
    if chosen.len() != s.optional.len() || chosen.iter().any(|r| !allowed.contains(r)) {
        return Err(invalid(
            "this profile does not offer that optional role",
            "optional_role_invalid",
        ));
    }
    if !matches!(s.dns_server.as_str(), "powerdns" | "disabled")
        || !matches!(s.ftp_server.as_str(), "pure-ftpd" | "disabled")
    {
        return Err(invalid("unknown daemon choice", "daemon_choice_invalid"));
    }
    Ok(ServerRoleState {
        profile: s.profile.clone(),
        optional: SERVER_ROLES
            .iter()
            .filter(|r| chosen.contains(*r))
            .map(|r| (*r).to_string())
            .collect(),
        dns_server: s.dns_server.clone(),
        ftp_server: s.ftp_server.clone(),
    })
}

/// The roles that run under `s`, in display order.
pub fn effective_roles(s: &ServerRoleState) -> Vec<&'static str> {
    let (enabled, _) = profile_roles(&s.profile).unwrap_or((&[], &[]));
    SERVER_ROLES
        .iter()
        .copied()
        .filter(|r| enabled.contains(r) || s.optional.iter().any(|o| o == r))
        .filter(|r| !(*r == "dns" && s.dns_server == "disabled"))
        .filter(|r| !(*r == "ftp" && s.ftp_server == "disabled"))
        .collect()
}

/// `(role, "enable" | "disable")` for every role that changes between two states.
pub fn role_changes(
    from: &ServerRoleState,
    to: &ServerRoleState,
) -> Vec<(&'static str, &'static str)> {
    let (before, after) = (effective_roles(from), effective_roles(to));
    SERVER_ROLES
        .iter()
        .filter_map(|r| match (before.contains(r), after.contains(r)) {
            (false, true) => Some((*r, "enable")),
            (true, false) => Some((*r, "disable")),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(profile: &str, optional: &[&str], dns: &str, ftp: &str) -> ServerRoleState {
        ServerRoleState {
            profile: profile.to_string(),
            optional: optional.iter().map(|s| (*s).to_string()).collect(),
            dns_server: dns.to_string(),
            ftp_server: ftp.to_string(),
        }
    }

    #[test]
    fn profiles_daemon_choices_and_changes() {
        let full = ServerRoleState::default();
        assert_eq!(
            effective_roles(&full),
            ["web", "mail", "spam", "dns", "ftp", "mysql"]
        );
        let dns_only = validate_server_roles(&state(
            "dns-only",
            &["mysql", "mail"],
            "powerdns",
            "pure-ftpd",
        ))
        .unwrap();
        assert_eq!(dns_only.optional, ["mail", "mysql"]);
        assert_eq!(effective_roles(&dns_only), ["mail", "dns", "mysql"]);
        assert_eq!(
            role_changes(&full, &dns_only),
            [("web", "disable"), ("spam", "disable"), ("ftp", "disable")]
        );
        let no_ftp = state("full", &[], "powerdns", "disabled");
        assert_eq!(role_changes(&full, &no_ftp), [("ftp", "disable")]);
        for bad in [
            state("cloud", &[], "powerdns", "pure-ftpd"),
            state("full", &["dns"], "powerdns", "pure-ftpd"),
            state(
                "full",
                &["postgresql", "postgresql"],
                "powerdns",
                "pure-ftpd",
            ),
            state("full", &[], "bind", "pure-ftpd"),
        ] {
            assert!(validate_server_roles(&bad).is_err(), "{bad:?}");
        }
    }
}
