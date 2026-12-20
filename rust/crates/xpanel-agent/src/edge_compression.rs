//! The response compression an account's sites get while it saves no choice of its own, read from
//! the main nginx configuration in use.

use serde_json::{Value, json};
use xpanel_core::Result;

use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

/// The server-wide gzip policy of `nginx.conf`; `None` when the panel did not write the file.
fn policy(conf: &str) -> Option<Value> {
    if !conf.starts_with("# Managed by xPanel.") {
        return None;
    }
    let directive = |name: &str| {
        conf.lines().find_map(|line| {
            line.trim()
                .strip_prefix(name)?
                .strip_prefix(' ')?
                .strip_suffix(';')
        })
    };
    if directive("gzip") != Some("on") {
        return Some(json!({ "compression": "off", "types": [], "minLength": null }));
    }
    // nginx always compresses text/html besides the listed types.
    let types: Vec<&str> = std::iter::once("text/html")
        .chain(directive("gzip_types").unwrap_or_default().split(' '))
        .filter(|t| !t.is_empty())
        .collect();
    Some(json!({
        "compression": "on",
        "types": types,
        "minLength": directive("gzip_min_length").and_then(|v| v.parse::<u64>().ok()),
    }))
}

pub fn view(state: &AgentAppState, acc: &AccountRecord) -> Result<Value> {
    let profile = xpanel_os::profiles::profile_for_supported_os(&state.os)?;
    let policy = std::fs::read_to_string(format!("{}/nginx.conf", profile.paths.nginx_root))
        .ok()
        .and_then(|conf| policy(&conf));
    let domains: Vec<Value> = state
        .store
        .list_domains(Some(&acc.account.id))?
        .iter()
        .map(|d| {
            json!({
                "name": d.name, "redirect": d.redirect.is_some(),
                "suspended": d.suspended,
            })
        })
        .collect();
    Ok(json!({
        "state": if policy.is_some() { "read" } else { "unavailable" },
        "policy": policy,
        "domains": domains,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_comes_from_the_panels_own_configuration() {
        let head = "# Managed by xPanel. Changes are overwritten.\nhttp {\n";
        let on = format!(
            "{head}    gzip on;\n    gzip_comp_level 1;\n    gzip_min_length 1024;\n    gzip_types text/css image/svg+xml;\n}}"
        );
        assert_eq!(
            policy(&on),
            Some(json!({
                "compression": "on", "types": ["text/html", "text/css", "image/svg+xml"],
                "minLength": 1024,
            }))
        );
        let off = policy(&format!("{head}    gzip off;\n}}")).unwrap();
        assert_eq!(off["compression"], "off");
        assert_eq!(policy("http { gzip on; }"), None);
    }
}
