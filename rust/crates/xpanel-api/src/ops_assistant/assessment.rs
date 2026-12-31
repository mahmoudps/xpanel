use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xpanel_core::Locale;

// This is the entire interpreter boundary. No free text, identities, paths or control handles.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Endpoint {
    pub observed_at: Option<i64>,
    pub https: Option<bool>,
    /// Whether the certificate verifies for the listener's name against this server's authorities.
    pub trusted: Option<bool>,
    pub starts_at: Option<i64>,
    pub expires_at: Option<i64>,
}

impl Endpoint {
    /// Whether its certificate, which ends at `end`, should have been renewed by now. The one of an
    /// address lives six days and is renewed in its last half.
    fn ends_soon(&self, end: i64, now: i64) -> bool {
        let life = self.starts_at.map_or(i64::MAX, |start| end - start);
        end - now <= (14 * DAY).min(life / 4)
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub(super) struct Summary {
    pub measured_at: i64,
    pub xpanel: Endpoint,
    pub xwhm: Endpoint,
    pub xmail: Endpoint,
    pub resources_at: Option<i64>,
    pub disk_percent: Option<u8>,
    pub memory_percent: Option<u8>,
    pub api_responding: Option<bool>,
    pub agent_listening: Option<bool>,
    pub backup_at: Option<i64>,
}

pub(super) trait Interpreter {
    fn explain(&self, summary: &Summary) -> Result<String, ()>;
}

pub(super) struct Local(pub Locale);

impl Interpreter for Local {
    fn explain(&self, summary: &Summary) -> Result<String, ()> {
        let reasons = checks(summary, summary.measured_at);
        let (en, ar) = if reasons["agent"] == "down" {
            (
                "The API answered but the agent socket has no listener. Host operations may be unavailable.",
                "استجابت الواجهة البرمجية لكن مقبس الوكيل لا يستمع. قد تتعذّر عمليات الخادم.",
            )
        } else if reasons["disk"] == "high" {
            (
                "Low free space can interrupt writes and backups. Review the largest directories first.",
                "قد يؤدي نقص المساحة إلى توقف الكتابة والنسخ الاحتياطي. راجع أكبر المجلدات أولًا.",
            )
        } else if reasons["memory"] == "high" {
            (
                "This sample shows memory pressure. Check whether it persists before changing services.",
                "تشير العينة إلى ارتفاع استهلاك الذاكرة. تحقق من استمراره قبل تغيير الخدمات.",
            )
        } else if reasons
            .values()
            .any(|r| matches!(*r, "expired" | "expiring" | "untrusted" | "down"))
        {
            (
                "Check affected endpoints and certificate renewal before users lose access.",
                "راجع عناوين اللوحات المتأثرة وتجديد شهاداتها لتفادي انقطاع وصول المستخدمين.",
            )
        } else if reasons["backup"] != "ok" {
            (
                "There is no recent confirmed backup run. Check the schedule and last run before starting another.",
                "لا يوجد تشغيل ناجح مؤكّد للنسخ الاحتياطي خلال آخر 24 ساعة. راجع الجدول وآخر تشغيل قبل بدء نسخة جديدة.",
            )
        } else if reasons.values().any(|r| *r != "ok") {
            (
                "Some checks lack current evidence. Review those measurements before making changes.",
                "بعض الفحوصات تفتقر إلى قياسات حديثة. راجع القياسات الناقصة قبل إجراء تغييرات.",
            )
        } else {
            (
                "No alert thresholds were reached at measurement time.",
                "لم تتجاوز القياسات حدود التنبيه عند تسجيلها.",
            )
        };
        Ok(if self.0 == Locale::Ar { ar } else { en }.to_owned())
    }
}

type Checks = BTreeMap<&'static str, &'static str>;

pub(super) struct Assessment {
    pub overall: &'static str,
    pub checks: Checks,
    pub explanation: Option<String>,
}

const DAY: i64 = 86_400;
fn age(now: i64, at: Option<i64>, limit: i64) -> &'static str {
    match at {
        Some(t) if t > 0 && t <= now => {
            if now - t > limit {
                "stale"
            } else {
                "ok"
            }
        }
        _ => "unknown",
    }
}

fn checks(s: &Summary, now: i64) -> Checks {
    let measured = age(now, Some(s.measured_at), 300);
    let status = |flag| match flag {
        Some(true) => "ok",
        Some(false) => "down",
        None => "unknown",
    };
    let tls = |endpoint: &Endpoint| {
        let freshness = age(now, endpoint.observed_at, 300);
        if freshness != "ok" {
            return freshness;
        }
        match (endpoint.https, endpoint.expires_at, endpoint.trusted) {
            (Some(false), ..) => "down",
            (_, Some(t), _) if t <= now => "expired",
            (Some(true), _, Some(false)) => "untrusted",
            (Some(true), Some(t), Some(true)) if endpoint.ends_soon(t, now) => "expiring",
            (Some(true), Some(_), Some(true)) => "ok",
            _ => "unknown",
        }
    };
    let usage = |percent: Option<u8>| match percent {
        None | Some(101..) => "unknown",
        Some(value) => match age(now, s.resources_at, 300) {
            "ok" if value >= 90 => "high",
            freshness => freshness,
        },
    };
    let mut result = BTreeMap::from([
        ("xpanel", tls(&s.xpanel)),
        ("xwhm", tls(&s.xwhm)),
        ("xmail", tls(&s.xmail)),
        ("disk", usage(s.disk_percent)),
        ("memory", usage(s.memory_percent)),
        ("api", status(s.api_responding)),
        ("agent", status(s.agent_listening)),
        ("backup", age(now, s.backup_at, DAY)),
    ]);
    if measured != "ok" {
        for reason in result.values_mut() {
            *reason = measured;
        }
    }
    result
}

pub(super) fn assess(summary: &Summary, now: i64, interpreter: &dyn Interpreter) -> Assessment {
    let checks = checks(summary, now);
    let overall = if (checks["disk"] == "high" && summary.disk_percent.is_some_and(|n| n >= 98))
        || checks.values().any(|r| matches!(*r, "down" | "expired"))
    {
        "critical"
    } else if checks
        .values()
        .any(|r| matches!(*r, "expiring" | "untrusted" | "high"))
    {
        "attention"
    } else if checks.values().any(|r| *r != "ok") {
        "incomplete"
    } else {
        "ok"
    };
    let explanation = interpreter
        .explain(summary)
        .ok()
        .filter(|s| !s.trim().is_empty() && s.len() <= 2048);
    Assessment {
        checks,
        overall,
        explanation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture() -> Value {
        serde_json::from_str(include_str!(
            "../../../../../tests/ui/fixtures/ops-assistant.json"
        ))
        .unwrap()
    }

    #[test]
    fn offline_example_matches_local_rules_and_excludes_extra_fields() {
        let data = fixture();
        let s: Summary = serde_json::from_value(data["summary"].clone()).unwrap();
        let result = assess(&s, s.measured_at, &Local(Locale::En));
        assert_eq!(json!(result.checks), data["checks"]);
        assert_eq!(result.overall, data["overall"]);
        assert_eq!(json!(s), data["summary"]);
        for key in ["logs", "password", "key", "email", "customer", "actions"] {
            let mut value = json!(s);
            value[key] = json!("excluded");
            assert!(serde_json::from_value::<Summary>(value).is_err());
        }
        let mut nested = json!(s);
        nested["xmail"]["subject"] = json!("excluded");
        assert!(serde_json::from_value::<Summary>(nested).is_err());
    }

    #[test]
    fn each_listener_is_graded_by_the_request_the_host_made_to_it() {
        let now = 1_797_681_600;
        let seen = |https: Value, trusted: Value, expires: Value| -> Endpoint {
            serde_json::from_value(json!({
                "observedAt": now, "https": https, "trusted": trusted, "expiresAt": expires,
            }))
            .unwrap()
        };
        let year = || json!(now + 365 * DAY);
        let mut s: Summary = serde_json::from_value(fixture()["summary"].clone()).unwrap();
        s.disk_percent = Some(40);
        for endpoint in [&mut s.xpanel, &mut s.xwhm, &mut s.xmail] {
            *endpoint = seen(json!(true), json!(true), year());
        }
        let healthy = assess(&s, now, &Local(Locale::En));
        assert_eq!(healthy.overall, "ok", "{:?}", healthy.checks);
        for (endpoint, reason, overall) in [
            (
                seen(json!(false), json!(null), json!(null)),
                "down",
                "critical",
            ),
            // Expiry fails the trust check too, and is the finding to name.
            (
                seen(json!(true), json!(false), json!(now - 1)),
                "expired",
                "critical",
            ),
            (
                seen(json!(true), json!(false), year()),
                "untrusted",
                "attention",
            ),
            (
                seen(json!(true), json!(true), json!(now + DAY)),
                "expiring",
                "attention",
            ),
            (
                seen(json!(true), json!(null), json!(null)),
                "unknown",
                "incomplete",
            ),
            (Endpoint::default(), "unknown", "incomplete"),
        ] {
            s.xmail = endpoint;
            let result = assess(&s, now, &Local(Locale::En));
            assert_eq!(result.checks["xmail"], reason);
            assert_eq!(result.overall, overall, "{reason}");
            assert_eq!(result.checks["xpanel"], "ok");
        }
    }

    #[test]
    fn unavailable_interpreter_never_changes_local_evidence() {
        struct Offline;
        impl Interpreter for Offline {
            fn explain(&self, _: &Summary) -> Result<String, ()> {
                Err(())
            }
        }
        let mut s: Summary = serde_json::from_value(fixture()["summary"].clone()).unwrap();
        let now = s.measured_at;
        s.disk_percent = Some(99);
        assert_eq!(assess(&s, now, &Offline).overall, "critical");
        s.disk_percent = Some(89);
        assert_eq!(assess(&s, now, &Offline).overall, "ok");
        assert_eq!(assess(&s, now + 301, &Offline).overall, "incomplete");
        s.resources_at = Some(now - 301);
        s.xwhm.expires_at = None;
        s.xmail.observed_at = Some(now + 1);
        s.backup_at = Some(now - DAY - 1);
        s.agent_listening = None;
        let result = assess(&s, now, &Offline);
        assert_eq!(result.overall, "incomplete");
        assert!(result.explanation.is_none());
        for key in ["memory", "disk", "backup"] {
            assert_eq!(result.checks[key], "stale");
        }
        for key in ["agent", "xwhm", "xmail"] {
            assert_eq!(result.checks[key], "unknown");
        }
        for (left, seen) in [(3 * DAY, "ok"), (DAY, "expiring")] {
            s.xpanel.expires_at = Some(now + left);
            s.xpanel.starts_at = Some(now + left - 160 * 3600);
            assert_eq!(assess(&s, now, &Offline).checks["xpanel"], seen);
        }
        s.xpanel.starts_at = None;
        s.xpanel.expires_at = Some(now + 14 * DAY);
        s.xwhm.https = Some(false);
        s.xmail.observed_at = Some(now);
        s.xmail.expires_at = Some(now);
        let result = assess(&s, now, &Offline);
        assert_eq!(result.overall, "critical");
        assert_eq!(result.checks["xpanel"], "expiring");
        assert_eq!(result.checks["xmail"], "expired");
        assert_eq!(result.checks["xwhm"], "down");
    }
}
