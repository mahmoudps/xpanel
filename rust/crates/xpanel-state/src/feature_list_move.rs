//! One-time translation of keys written by the feature editor, imports and mailbox policies.
//! Current reads and writes only accept account feature ids and namespaced plugin keys.

use std::collections::BTreeSet;
use xpanel_core::catalog::{ACCOUNT_FEATURES, Catalog, Surface, is_account_feature};

pub(crate) fn account_keys(saved: &[String]) -> Vec<String> {
    let mut keys = BTreeSet::new();
    for key in saved {
        let id = key.as_str();
        if is_account_feature(id) || id.starts_with("plugin:") {
            keys.insert(id.to_owned());
            continue;
        }
        let targets: &[&str] = match id {
            "popaccts (Email Accounts)" | "email" | "email_accounts" => &["email-accounts"],
            "Forwarder Manager" | "email_forwarders" => &["forwarders"],
            "emaildomainfwd (Email Domain Forwarding)" => &["domain-forwarders"],
            "changemx (Email Routing)" => &["email-routing"],
            "Autoresponders" => &["autoresponders"],
            "Mailing Lists" | "mailing_lists" => &["mailing-lists"],
            "Email Trace" | "email.trace" => &["track-delivery"],
            "Email Filtering Manager" | "email_filters" => &["email-filters"],
            "emailauth (Email Deliverability)" => &["email-deliverability"],
            "spamassassin, spambox (Apache SpamAssassin, Spam Box)" | "spam_filters" => {
                &["spam-filters"]
            }
            "Encryption (PGP/GPG)" => &["email-encryption"],
            "boxtrapper (BoxTrapper)" => &["sender-verification"],
            "Configure Greylisting" => &["greylisting"],
            "emailarchive (Email Archiving)" => &["email-archive"],
            "Calendars and Contacts" | "email.calendars_contacts" => {
                &["calendars-contacts-config", "calendars-contacts-management"]
            }
            "email_disk_usage (Email Disk Usage)" | "email.disk_usage" => &["email-disk-usage"],
            "email.read" => &["webmail-read"],
            "email.send" => &["webmail-send"],
            "Error Log" => &["errors"],
            "Raw Access Logs" => &["raw-access"],
            "Awstats" => &["web-stats-awstats"],
            "Analog Stats" => &["web-stats-analog"],
            "Webalizer" => &["web-stats-webalizer", "web-stats-ftp"],
            "Metrics Editor" => &["metrics-editor"],
            "SSH Access & Terminal" => &["ssh-access", "terminal"],
            "ssh" => &["terminal"],
            "IP Blocker" => &["ip-blocker"],
            "SSL/TLS" => &["ssl-private-keys", "ssl-csrs", "ssl-certificates"],
            "sslinstall (SSL Host Installer)" | "AutoSSL" => &["ssl-install"],
            "apitokens (Manage API Tokens)" => &["api-tokens"],
            "Hotlink Protection" => &["hotlink-protection"],
            "Leech Protect" => &["leech-protection"],
            "ModSecurity Domain Manager" => &["modsecurity"],
            "modules-php-pear" => &["php-pear-packages"],
            "modules-perl" => &["perl-modules"],
            _ => {
                if let Some(tool) = Catalog::embedded().tool_by_id(id)
                    && tool.surface == Surface::Xpanel
                    && let Some(feature) = &tool.feature_key
                {
                    keys.insert(feature.clone());
                }
                for feature in ACCOUNT_FEATURES.iter().filter(|f| f.cpanel.contains(key)) {
                    keys.insert(feature.key.clone());
                }
                continue;
            }
        };
        keys.extend(targets.iter().map(|k| (*k).to_owned()));
    }
    keys.into_iter().collect()
}
