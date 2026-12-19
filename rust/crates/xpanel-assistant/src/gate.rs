//! What the assistant may do with one tool call: run it, turn it into a proposal a person
//! approves, or refuse it. The server still authorizes every call it does run; this gate only
//! narrows what the model can reach on its own.

use serde::{Deserialize, Serialize};

/// How a run works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Questions and explanations; read tools only.
    Chat,
    /// Read-only diagnostics that end in findings with evidence.
    Investigate,
    /// Investigate, then propose changes; each change waits for approval unless allow-listed.
    Fix,
    /// A scheduled investigation; only allow-listed low-risk changes run on their own.
    Autorun,
}

impl Mode {
    pub const ALL: [Self; 4] = [Self::Chat, Self::Investigate, Self::Fix, Self::Autorun];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Investigate => "investigate",
            Self::Fix => "fix",
            Self::Autorun => "autorun",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == raw)
    }

    /// Whether the model is offered the `change` tool at all.
    pub const fn may_change(self) -> bool {
        matches!(self, Self::Fix | Self::Autorun)
    }
}

/// How much harm one call can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Read,
    /// A change an operator may allow-list to run without approval.
    Write,
    /// A change that can lock people out or widen access (firewall, SSH, sign-in, panel
    /// binding, credentials, packages): always a proposal.
    Sensitive,
    /// Removes, replaces or stops something: always a proposal.
    Destructive,
}

/// Path words that make a write sensitive.
const SENSITIVE_WORDS: &[&str] = &[
    "firewall",
    "csf",
    "ssh",
    "sshd",
    "binding",
    "bind",
    "password",
    "passwords",
    "passwd",
    "root",
    "token",
    "tokens",
    "mfa",
    "totp",
    "2fa",
    "auth",
    "login",
    "sign-in",
    "acl",
    "acls",
    "reseller",
    "resellers",
    "privileges",
    "grants",
    "sudo",
    "shell",
    "terminal",
    "keys",
    "key",
    "secret",
    "secrets",
    "credentials",
    "certificate",
    "lifecycle",
    "upgrade",
    "install",
    "packages",
    "updates",
    "network",
    "ips",
    "ip",
    "nameservers",
    "cluster",
    "nodes",
    "transfers",
    "migrations",
];

/// The risk of an operation from its contract effect (`read`, `write`, `destructive`) and path.
pub fn risk_of(effect: &str, path: &str) -> Risk {
    match effect {
        "read" => Risk::Read,
        "write" => {
            let sensitive = path
                .split(['/', '{', '}', '_', '.'])
                .flat_map(|seg| std::iter::once(seg).chain(seg.split('-')))
                .any(|w| SENSITIVE_WORDS.contains(&w.to_ascii_lowercase().as_str()));
            if sensitive {
                Risk::Sensitive
            } else {
                Risk::Write
            }
        }
        _ => Risk::Destructive,
    }
}

/// An operation the assistant must never call, whatever its token allows: its own settings,
/// proposals and runs, and the API's own developer shell.
pub fn forbidden(path: &str) -> bool {
    path.starts_with("/api/server/assistant")
        || path.starts_with("/api/server/ops-assistant")
        || path.ends_with("/developer/call")
}

/// What happens to one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Run,
    Propose,
    Refuse(&'static str),
}

/// The one rule: reads run; in Fix and Autorun an allow-listed `Write` runs and every other
/// change becomes a proposal; Chat and Investigate never change anything.
pub fn decide(mode: Mode, risk: Risk, allow_listed: bool) -> Decision {
    match (risk, mode.may_change()) {
        (Risk::Read, _) => Decision::Run,
        (_, false) => Decision::Refuse("this run only reads; changes need a Fix run"),
        (Risk::Write, true) if allow_listed => Decision::Run,
        (_, true) => Decision::Propose,
    }
}

/// Whether an operation may stand on the allow-list: only a plain `Write`.
pub fn allow_listable(risk: Risk, path: &str) -> bool {
    risk == Risk::Write && !forbidden(path)
}
