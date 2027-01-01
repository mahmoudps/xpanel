//! MTA-STS (RFC 8461): the policy by which a domain says that its mail servers speak TLS with a
//! trusted certificate. Read from other domains before mail goes to them, written for our own.

use crate::mail_policy::is_host;

/// Where a policy lies on `mta-sts.<domain>`.
pub const PATH: &str = "/.well-known/mta-sts.txt";
/// The queue folder Postfix's programs run in, some of them locked into it.
pub const QUEUE: &str = "/var/spool/postfix";
/// The socket Postfix asks for the policy of a domain, in its queue folder. systemd holds it, so
/// that a question finds somebody whatever the agent does: without an answer all mail would wait.
pub const SOCKET: &str = "xpanel/mail-tls.sock";
/// Where the agent answers what comes in there.
pub const AGENT_SOCKET: &str = "xpanel/mail-tls-agent.sock";
/// The policies of other domains the agent holds, by domain, in the same folder.
pub const KEPT: &str = "xpanel/mail-tls.json";
/// The same as a lookup table of Postfix.
pub const POSTFIX_MAP: &str = "socketmap:unix:xpanel/mail-tls.sock:mta-sts";
/// The largest policy that is read: RFC 8461 3.3 asks senders to bound it and names 64 kB.
pub const MAX_BYTES: u64 = 64 * 1024;
/// RFC 8461 3.2: the longest time a policy may hold, one year.
pub const MAX_AGE: u32 = 31_557_600;
pub const MAX_MX: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Enforce,
    Testing,
    None,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Testing => "testing",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub mode: Mode,
    /// Names of mail servers; `*.` in front stands for one label.
    pub mx: Vec<String>,
    /// Seconds a sender keeps the policy.
    pub max_age: u32,
}

impl Policy {
    /// A policy file. The first value of a key counts, unknown keys are passed over (RFC 8461 3.2).
    pub fn parse(text: &str) -> Option<Self> {
        let (mut version, mut mode, mut max_age) = (None, None, None);
        let mut mx = Vec::new();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                if line.trim().is_empty() {
                    continue;
                }
                return None;
            };
            let value = value.trim();
            match key.trim() {
                "version" => _ = version.get_or_insert(value == "STSv1"),
                "mode" => {
                    let read = match value {
                        "enforce" => Mode::Enforce,
                        "testing" => Mode::Testing,
                        "none" => Mode::None,
                        _ => return None,
                    };
                    mode.get_or_insert(read);
                }
                "max_age" => {
                    let digits = value.len() <= 10 && value.bytes().all(|b| b.is_ascii_digit());
                    let read = value.parse::<u64>().ok().filter(|_| digits)?;
                    max_age.get_or_insert(read.min(MAX_AGE.into()) as u32);
                }
                "mx" => {
                    let name = value.trim_end_matches('.').to_ascii_lowercase();
                    let bare = name.strip_prefix("*.").unwrap_or(&name);
                    if !is_host(bare) || mx.len() == MAX_MX {
                        return None;
                    }
                    mx.push(name);
                }
                _ => {}
            }
        }
        let policy = Self {
            mode: mode?,
            mx,
            max_age: max_age?,
        };
        (version == Some(true) && (policy.mode == Mode::None || !policy.mx.is_empty()))
            .then_some(policy)
    }

    /// The file this server answers with, in the line ends the standard asks for.
    pub fn text(&self) -> String {
        let mut lines = vec![
            "version: STSv1".to_owned(),
            format!("mode: {}", self.mode.as_str()),
        ];
        lines.extend(self.mx.iter().map(|name| format!("mx: {name}")));
        lines.push(format!("max_age: {}", self.max_age));
        lines.iter().map(|line| format!("{line}\r\n")).collect()
    }

    /// Whether the policy names this mail server.
    pub fn names(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.mx.iter().any(|name| match name.strip_prefix("*.") {
            Some(parent) => host.split_once('.').is_some_and(|(_, rest)| rest == parent),
            None => *name == host,
        })
    }

    /// Postfix's TLS policy for a domain with this one, `None` when mail goes as without it.
    pub fn postfix(&self) -> Option<String> {
        if self.mode != Mode::Enforce {
            return None;
        }
        let names = self.mx.iter().map(|n| n.strip_prefix('*').unwrap_or(n));
        let names = names.collect::<Vec<_>>().join(":");
        Some(format!("secure match={names} servername=hostname"))
    }
}

/// A policy of another domain as this server keeps it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    pub id: String,
    pub policy: Policy,
    /// Seconds since 1970.
    pub fetched_at: i64,
}

impl Kept {
    pub fn ends(&self) -> i64 {
        self.fetched_at + i64::from(self.policy.max_age)
    }
}

/// The domain Postfix asks about. A next hop in brackets or with a port is a relay an administrator
/// named, not the domain of a recipient.
pub fn asked_domain(key: &str) -> Option<String> {
    let name = key.trim_end_matches('.').to_ascii_lowercase();
    is_host(&name).then_some(name)
}

/// The id in the `_mta-sts` record of a domain. Several records, or one without an id, are none
/// (RFC 8461 3.1).
pub fn record_id(records: &[String]) -> Option<&str> {
    let mut found = records.iter().filter_map(|r| {
        let mut fields = r.split(';').map(str::trim);
        (fields.next() == Some("v=STSv1")).then_some(fields)
    });
    let mut fields = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let id = fields.find_map(|f| f.strip_prefix("id="))?.trim();
    let valid = (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric());
    valid.then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enforced(mx: &[&str]) -> Policy {
        Policy {
            mode: Mode::Enforce,
            mx: mx.iter().map(|m| (*m).to_owned()).collect(),
            max_age: 86_400,
        }
    }

    #[test]
    fn a_policy_reads_back_as_it_is_written() {
        let policy = enforced(&["mx1.example.test", "*.mail.example.test"]);
        let text = policy.text();
        assert_eq!(
            text,
            "version: STSv1\r\nmode: enforce\r\nmx: mx1.example.test\r\nmx: *.mail.example.test\r\nmax_age: 86400\r\n"
        );
        assert_eq!(Policy::parse(&text), Some(policy));
    }

    #[test]
    fn a_policy_that_does_not_hold_is_none() {
        let good =
            "version: STSv1\nmode: enforce\nmx: MX.example.test\nmax_age: 604800\nother: x\n";
        assert_eq!(Policy::parse(good).unwrap().mx, ["mx.example.test"]);
        let long = Policy::parse("version: STSv1\nmode: none\nmax_age: 9999999999\n");
        assert_eq!(long.unwrap().max_age, MAX_AGE);
        for text in [
            "",
            "<html>",
            "mode: enforce\nmx: a.test\nmax_age: 1\n",
            "version: STSv2\nmode: enforce\nmx: a.test\nmax_age: 1\n",
            "version: STSv1\nmode: strict\nmx: a.test\nmax_age: 1\n",
            "version: STSv1\nmode: enforce\nmax_age: 1\n",
            "version: STSv1\nmode: enforce\nmx: a.test\n",
            "version: STSv1\nmode: enforce\nmx: a.test\nmax_age: -1\n",
            // What Postfix would read as another rule never gets that far.
            "version: STSv1\nmode: enforce\nmx: a.test servername=x\nmax_age: 1\n",
            "version: STSv1\nmode: enforce\nmx: *\nmax_age: 1\n",
        ] {
            assert_eq!(Policy::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_wildcard_stands_for_one_label() {
        let policy = enforced(&["*.example.test", "mx.other.test"]);
        assert!(policy.names("mx.example.test.") && policy.names("MX.other.test"));
        assert!(!policy.names("a.mx.example.test") && !policy.names("example.test"));
        assert_eq!(
            policy.postfix().as_deref(),
            Some("secure match=.example.test:mx.other.test servername=hostname")
        );
        let testing = Policy {
            mode: Mode::Testing,
            ..policy
        };
        assert_eq!(testing.postfix(), None);
    }

    #[test]
    fn only_the_domain_of_a_recipient_is_asked_about() {
        assert_eq!(
            asked_domain("Example.Test.").as_deref(),
            Some("example.test")
        );
        for key in [
            "[mx.example.test]",
            "[mx.example.test]:587",
            "example.test:25",
            "localhost",
            "a b.test",
            "",
        ] {
            assert_eq!(asked_domain(key), None, "{key}");
        }
    }

    #[test]
    fn one_record_with_an_id_counts() {
        let of = |records: &[&str]| {
            let records: Vec<String> = records.iter().map(|r| (*r).to_owned()).collect();
            record_id(&records).map(str::to_owned)
        };
        assert_eq!(
            of(&["v=spf1 -all", "v=STSv1; id=20260101T1;"]).as_deref(),
            Some("20260101T1")
        );
        assert_eq!(of(&["v=STSv1; id=a", "v=STSv1; id=b"]), None);
        assert_eq!(of(&["v=STSv1;"]), None);
        assert_eq!(of(&["v=STSv1; id=a-b"]), None);
    }
}
