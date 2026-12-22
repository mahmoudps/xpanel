//! The real-IP rules nginx serves, read back from the main configuration the generation wrote:
//! the active trusted-proxy policy `/host/trusted-proxies` reports. Saving a policy changes
//! nothing here; only an applied generation does.

use serde_json::{Value, json};
use xpanel_os::web::{TrustedProxyPolicy, parse_trusted_proxy_policy};
use xpanel_state::validate::panel_config_revision;

/// The revision of an active policy, which the API compares before it applies another.
pub fn active_revision(policy: &TrustedProxyPolicy) -> String {
    panel_config_revision("trusted-proxies-active", &json!(policy))
}

/// `nginx_conf` is the text of the main nginx configuration, `None` when it could not be read.
pub fn observe(nginx_conf: Option<&str>) -> Value {
    let unavailable = |reason: &str| json!({ "state": "unavailable", "active": Value::Null, "activation": "unavailable", "reason": reason });
    let Some(text) = nginx_conf else {
        return unavailable("nginx_config_unreadable");
    };
    let mut cidrs = Vec::new();
    let mut header = None;
    for line in text.lines().map(str::trim) {
        if let Some(v) = line
            .strip_prefix("set_real_ip_from ")
            .and_then(|v| v.strip_suffix(';'))
        {
            cidrs.push(v.trim().to_string());
        } else if let Some(v) = line
            .strip_prefix("real_ip_header ")
            .and_then(|v| v.strip_suffix(';'))
        {
            header = Some(v.trim().to_string());
        }
    }
    let policy = TrustedProxyPolicy {
        cidrs,
        header: header.unwrap_or_else(|| "X-Forwarded-For".to_string()),
    };
    match parse_trusted_proxy_policy(&policy, &[]) {
        Ok(active) => json!({
            "state": "read",
            "active": { "policy": active, "cidrs": active.cidrs, "header": active.header, "revision": active_revision(&active) },
            "activation": "available",
            "reason": Value::Null,
        }),
        // Rules xPanel would never render: someone else edited the file.
        Err(_) => unavailable("nginx_real_ip_unrecognized"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_rules_nginx_serves() {
        let none = observe(Some(
            "http {\n    # real client IP: TCP peer (no trusted proxies configured)\n}\n",
        ));
        assert_eq!(none["state"], "read");
        assert_eq!(none["active"]["cidrs"], json!([]));
        let some = observe(Some(
            "http {\n    set_real_ip_from 203.0.113.0/24;\n    set_real_ip_from 198.51.100.0/24;\n    real_ip_header X-Forwarded-For;\n    real_ip_recursive off;\n}\n",
        ));
        assert_eq!(
            some["active"]["cidrs"],
            json!(["198.51.100.0/24", "203.0.113.0/24"])
        );
        assert_eq!(
            some["active"]["revision"],
            json!(active_revision(&TrustedProxyPolicy {
                cidrs: vec!["198.51.100.0/24".into(), "203.0.113.0/24".into()],
                header: "X-Forwarded-For".into(),
            }))
        );
        // A single address is saved, rendered and read back without its prefix.
        let policy = parse_trusted_proxy_policy(
            &TrustedProxyPolicy {
                cidrs: vec![
                    "203.0.113.7/32".into(),
                    "198.51.100.7".into(),
                    "2001:DB8::7/128".into(),
                ],
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        assert_eq!(policy.cidrs, ["198.51.100.7", "2001:db8::7", "203.0.113.7"]);
        let conf = xpanel_os::web::render_trusted_proxy_real_ip(&policy).unwrap();
        assert_eq!(observe(Some(&conf))["active"]["policy"], json!(policy));
        assert_eq!(observe(None)["state"], "unavailable");
        assert_eq!(
            observe(Some("set_real_ip_from 10.0.0.0/8;\n"))["reason"],
            "nginx_real_ip_unrecognized"
        );
    }
}
