//! WHM mail campaign files, shared by the panel (which saves them) and the agent (which sends).
//!
//! `server/mail/marketing.json` is the saved workspace the panel changes under a revision. The
//! agent changes it only for what sending decides: a campaign that finished or started on its
//! schedule, an address a bounce suppressed, a recipient who unsubscribed.
//! `server/mail/marketing-run.json` holds counters and flow positions, written by the agent only.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::StateStore;
use crate::validate::panel_config_revision;

pub const FILE: &str = "mail/marketing.json";
pub const RUN_FILE: &str = "mail/marketing-run.json";
/// Public, outside `/api/`: a one-click unsubscribe is a form POST the API routes refuse.
pub const UNSUBSCRIBE_PATH: &str = "/mail/unsubscribe";
/// Message-ID local part of campaign (`c`) and flow (`f`) mail: delivery results are read back
/// from the mail log by it, and it does not count against outbound limits.
pub const MESSAGE_PREFIX: &str = "xpm-";
pub const MAX_SUPPRESSED: usize = 50_000;
pub const MAX_FLOW_RUNS: usize = 20_000;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Subscriber {
    pub address: String,
    pub groups: Vec<String>,
    pub status: String,
    pub added_at: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Suppressed {
    pub address: String,
    pub reason: String,
    pub at: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Campaign {
    pub id: String,
    pub name: String,
    pub from_address: String,
    pub from_name: String,
    pub subject: String,
    pub group_id: String,
    pub template_id: String,
    pub rate_per_minute: u64,
    pub scheduled_at: Option<String>,
    pub status: String,
    pub created_at: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Step {
    Send { template_id: String },
    Delay { minutes: u64 },
    Webhook { url: String },
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Flow {
    pub id: String,
    pub name: String,
    pub group_id: String,
    pub from_address: String,
    pub from_name: String,
    pub steps: Vec<Step>,
    pub enabled: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct MarketingFile {
    pub version: u8,
    /// The panel address unsubscribe links point at, saved when sending is first started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub groups: Vec<Group>,
    pub subscribers: Vec<Subscriber>,
    pub suppressed: Vec<Suppressed>,
    pub templates: Vec<Template>,
    pub campaigns: Vec<Campaign>,
    pub flows: Vec<Flow>,
}

/// The saved workspace and its revision; an empty one when nothing is saved yet.
pub fn read(store: &StateStore) -> Result<(MarketingFile, String)> {
    let raw = store.server_settings().read_value_if_exists(FILE)?;
    let revision = panel_config_revision("mail-marketing", raw.as_ref().unwrap_or(&Value::Null));
    let file = match raw {
        None => MarketingFile {
            version: 1,
            origin: None,
            groups: vec![],
            subscribers: vec![],
            suppressed: vec![],
            templates: vec![],
            campaigns: vec![],
            flows: vec![],
        },
        Some(v) => serde_json::from_value::<MarketingFile>(v)
            .ok()
            .filter(|f| f.version == 1)
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "saved campaign data requires review",
                )
            })?,
    };
    Ok((file, revision))
}

pub fn html_value(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn fill(text: &str, address: &str, unsubscribe: &str) -> String {
    text.replace("{address}", address)
        .replace("{unsubscribeUrl}", unsubscribe)
}

/// One message for one recipient: `subject`, `text` and, for an HTML template, `html`. Every
/// message carries the unsubscribe link: a template without one gets it as a footer.
pub fn render(t: &Template, subject: &str, to: &str, unsubscribe: &str) -> Value {
    let with_link = |body: &str, footer: &str| {
        if body.contains("{unsubscribeUrl}") {
            body.to_owned()
        } else {
            format!("{body}{footer}")
        }
    };
    let subject = if subject.is_empty() {
        &t.subject
    } else {
        subject
    };
    let mut out = json!({
        "subject": fill(subject, to, unsubscribe).replace(['\r', '\n'], " "),
        "text": fill(&with_link(&t.text, "\n\n{unsubscribeUrl}"), to, unsubscribe),
    });
    if !t.html.is_empty() {
        out["html"] = json!(fill(
            &with_link(
                &t.html,
                "<p><a href=\"{unsubscribeUrl}\">{unsubscribeUrl}</a></p>"
            ),
            &html_value(to),
            &html_value(unsubscribe),
        ));
    }
    out
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
pub struct Counters {
    pub sent: u64,
    pub failed: u64,
    pub skipped: u64,
    pub delivered: u64,
    pub bounced: u64,
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CampaignRun {
    #[serde(flatten)]
    pub counters: Counters,
    pub position: u64,
    /// The last address handled: the audience is sorted, so someone leaving mid-send does not
    /// shift who comes next.
    pub cursor: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FlowRun {
    #[serde(flatten)]
    pub counters: Counters,
    pub webhooks: u64,
    /// Members of the flow's group already seen while it is on; a member not in this list joined
    /// since and starts the flow. `None` until the first tick after the flow was turned on.
    #[serde(default)]
    pub members: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FlowEntry {
    pub flow_id: String,
    pub address: String,
    pub step: usize,
    pub due_at: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct MarketingRun {
    pub version: u8,
    pub campaigns: BTreeMap<String, CampaignRun>,
    pub flows: BTreeMap<String, FlowRun>,
    pub runs: Vec<FlowEntry>,
    pub sequence: u64,
}

impl Default for MarketingRun {
    fn default() -> Self {
        Self {
            version: 1,
            campaigns: BTreeMap::new(),
            flows: BTreeMap::new(),
            runs: Vec::new(),
            sequence: 0,
        }
    }
}

/// The run file; an empty one when it is missing or not readable.
pub fn read_run(store: &StateStore) -> MarketingRun {
    store
        .server_settings()
        .read_value_if_exists(RUN_FILE)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<MarketingRun>(v).ok())
        .filter(|r| r.version == 1)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(text: &str, html: &str) -> Template {
        Template {
            id: "t".into(),
            name: "T".into(),
            subject: "Hi {address}".into(),
            text: text.into(),
            html: html.into(),
        }
    }

    #[test]
    fn every_message_carries_the_unsubscribe_link() {
        let m = render(
            &template("Hello", "<b>x</b>"),
            "",
            "a@b.test",
            "https://u/x?a&b",
        );
        assert_eq!(m["subject"], "Hi a@b.test");
        assert_eq!(m["text"], "Hello\n\nhttps://u/x?a&b");
        assert_eq!(
            m["html"],
            "<b>x</b><p><a href=\"https://u/x?a&amp;b\">https://u/x?a&amp;b</a></p>"
        );
        let m = render(
            &template("Bye {unsubscribeUrl}", ""),
            "S\r\nBcc: x",
            "a@b.test",
            "U",
        );
        assert_eq!(
            (m["subject"].as_str(), m["text"].as_str()),
            (Some("S  Bcc: x"), Some("Bye U"))
        );
        assert!(m.get("html").is_none());
    }
}
