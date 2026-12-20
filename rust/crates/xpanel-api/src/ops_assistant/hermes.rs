//! One advisory exchange with the AI provider the operator connected. It receives a closed summary,
//! numbers and the operator's action choices. It never receives a command channel.
use super::{MAX_ACTIONS, Summary, evidence::Evidence, unavailable};
use crate::{
    AppState, assistant,
    routes::ApiError,
    session::{now_ms, parse_iso_ms},
};
use serde_json::{Map, Value, json};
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

/// Text a history row can show: short, visible and without direction or format marks.
fn plain(text: &str) -> bool {
    text.len() <= 2048
        && !text.trim().is_empty()
        && !has_control_chars(text)
        && !text
            .chars()
            .any(|c| matches!(c, '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}'))
}

// An instance name can hold an account, so those units stay on the server.
fn offered(id: &str) -> bool {
    !id.contains('@')
}

fn facts(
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
    let choices: Map<_, _> = actions
        .iter()
        .zip(effects)
        .filter(|(id, _)| offered(id))
        .map(|(id, effect)| (id.clone(), json!(effect)))
        .collect();
    Some(json!({
        "summary": summary, "host": host, "signals": evidence.signals,
        "actions": choices, "language": locale.as_str()
    }))
}

/// The provider that answered and its review, or why there is none.
pub(super) async fn advise(
    state: &AppState,
    principal: &str,
    summary: &Summary,
    evidence: &Evidence,
    actions: &[String],
    effects: &[&str],
    locale: Locale,
) -> Result<assistant::Consulted, ApiError> {
    let facts = facts(summary, evidence, actions, effects, locale).ok_or_else(unavailable)?;
    let names: Vec<_> = actions
        .iter()
        .map(String::as_str)
        .filter(|id| offered(id))
        .collect();
    let mut reply = assistant::consult(state, principal, &facts, &names)
        .await
        .ok_or_else(unavailable)?;
    reply.answer = reply.answer.and_then(|(text, action)| {
        if plain(&text) {
            Ok((text, action))
        } else {
            Err("invalid")
        }
    });
    Ok(reply)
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
    fn a_review_text_is_short_visible_and_has_no_direction_marks() {
        assert!(plain("المراجعة"));
        assert!(plain(&"ن".repeat(1024)));
        for text in [
            &"ن".repeat(1025),
            "  ",
            "x\n",
            "a\u{061c}",
            "a\u{202e}",
            "a\u{2067}",
            "a\u{200b}",
        ] {
            assert!(!plain(text), "{text:?}");
        }
    }

    #[test]
    fn the_request_holds_numbers_and_choices_without_instance_names() {
        let summary = summary();
        let actions = vec!["mail-check".into(), "restart:worker@alice.service".into()];
        let host = json!({"logicalCpus":4, "missingMetrics":18});
        let mut evidence = Evidence {
            host: host.clone(),
            ..Evidence::default()
        };
        evidence
            .signals
            .insert("mail-check".into(), json!({"messages":3,"ageSeconds":1}));
        let effects = ["automatic", "approval"];
        assert_eq!(
            facts(&summary, &evidence, &actions, &effects, Locale::Ar),
            Some(json!({
                "summary":summary,"host":host,"signals":evidence.signals,
                "actions":{"mail-check":"automatic"},"language":"ar"
            }))
        );
        assert!(facts(&summary, &evidence, &actions, &effects[..1], Locale::En).is_none());
        evidence.host = json!({"logicalCpus":4,"missingMetrics":18,"extra":"private"});
        assert!(facts(&summary, &evidence, &actions, &effects, Locale::En).is_none());
    }
}
