//! Everyday server commands of `xwhmapi`: `<noun> <verb> [<target>] [key=value ...]`.
//!
//! Each one names an API call and the values it sends unless given; the API still
//! authorizes and validates every call, so a command adds no power the API lacks.

use crate::functions::{CliApiCommand, CliApiMethod};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliCommand {
    pub noun: &'static str,
    pub verb: &'static str,
    pub method: CliApiMethod,
    pub path: &'static str,
    /// The parameter the bare word after the verb fills; a list when it ends in `[]`.
    pub target: Option<&'static str>,
    /// Parameters sent when not given, as `(key, JSON value)`.
    pub defaults: &'static [(&'static str, &'static str)],
    pub summary: &'static str,
}

const fn c(
    noun: &'static str,
    verb: &'static str,
    method: CliApiMethod,
    path: &'static str,
    target: Option<&'static str>,
    defaults: &'static [(&'static str, &'static str)],
    summary: &'static str,
) -> CliCommand {
    CliCommand {
        noun,
        verb,
        method,
        path,
        target,
        defaults,
        summary,
    }
}

use CliApiMethod::{Delete, Get, Post};

pub const XWHMAPI_COMMANDS: &[CliCommand] = &[
    c(
        "server",
        "status",
        Get,
        "/api/server/overview",
        None,
        &[],
        "Show the server's health, load and counts",
    ),
    c(
        "config",
        "check",
        Get,
        "/api/server/drift",
        None,
        &[],
        "Compare the running services with the saved configuration",
    ),
    c(
        "config",
        "apply",
        Post,
        "/api/server/reconcile",
        None,
        &[],
        "Write the saved configuration to the services again",
    ),
    c(
        "service",
        "list",
        Get,
        "/api/server/services",
        None,
        &[],
        "List the server's services and their state",
    ),
    c(
        "service",
        "web-status",
        Get,
        "/api/server/services/web-status",
        None,
        &[],
        "Show Apache workers and nginx connection counters",
    ),
    c(
        "service",
        "restart",
        Post,
        "/api/server/services/{id}/restart",
        Some("id"),
        &[],
        "Restart one service",
    ),
    c(
        "account",
        "list",
        Get,
        "/api/accounts",
        None,
        &[],
        "List the hosting accounts",
    ),
    c(
        "account",
        "show",
        Get,
        "/api/accounts/{id}",
        Some("id"),
        &[],
        "Show one account",
    ),
    c(
        "account",
        "suspend",
        Post,
        "/api/accounts/{id}/suspend",
        Some("id"),
        &[],
        "Suspend one account",
    ),
    c(
        "account",
        "unsuspend",
        Post,
        "/api/accounts/{id}/unsuspend",
        Some("id"),
        &[],
        "Bring a suspended account back",
    ),
    c(
        "account",
        "check",
        Get,
        "/api/accounts/health",
        None,
        &[],
        "Check the accounts' saved state and their files on the host",
    ),
    c(
        "account",
        "repair",
        Post,
        "/api/accounts/repair/run",
        Some("accounts[]"),
        &[("fixes", r#"["ownership","rerender"]"#)],
        "Repair an account's file ownership and configuration",
    ),
    c(
        "ssl",
        "renew",
        Post,
        "/api/server/ssl/autossl/run",
        None,
        &[],
        "Issue and renew the certificates that are due",
    ),
    c(
        "login",
        "create",
        Post,
        "/api/server/panel-access/temporary-logins",
        None,
        &[("lifetimeMinutes", "15"), ("note", r#""command line""#)],
        "Make a one-time root sign-in link",
    ),
    c(
        "login",
        "list",
        Get,
        "/api/server/panel-access/temporary-logins",
        None,
        &[],
        "List the sign-in links",
    ),
    c(
        "login",
        "revoke",
        Delete,
        "/api/server/panel-access/temporary-logins/{id}",
        Some("id"),
        &[],
        "Revoke a sign-in link",
    ),
    c(
        "token",
        "create",
        Post,
        "/api/auth/api-tokens",
        Some("name"),
        &[("expiresInDays", "90")],
        "Make an API token with your role; give scopes:=[..], accounts:=[..] to narrow it",
    ),
    c(
        "token",
        "list",
        Get,
        "/api/auth/api-tokens",
        None,
        &[],
        "List the API tokens",
    ),
    c(
        "token",
        "revoke",
        Post,
        "/api/auth/api-tokens/{id}/revoke",
        Some("id"),
        &[],
        "Revoke an API token",
    ),
    c(
        "node",
        "list",
        Get,
        "/api/server/nodes",
        None,
        &[],
        "List the linked servers",
    ),
    c(
        "node",
        "invite",
        Post,
        "/api/server/nodes/invitations",
        None,
        &[],
        "Make a one-time link code for another server",
    ),
    c(
        "node",
        "link",
        Post,
        "/api/server/nodes/link",
        Some("code"),
        &[],
        "Link to the server that made the code; give label= and role=web|dns|mail|db|all",
    ),
];

pub fn commands_for(command: CliApiCommand) -> &'static [CliCommand] {
    match command {
        CliApiCommand::Xwhmapi => XWHMAPI_COMMANDS,
        CliApiCommand::Xuapi => &[],
    }
}

pub fn find_command(command: CliApiCommand, noun: &str, verb: &str) -> Option<&'static CliCommand> {
    commands_for(command)
        .iter()
        .find(|entry| entry.noun == noun && entry.verb == verb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::functions::find_function;

    #[test]
    fn every_command_is_unique_standard_and_shadows_no_function() {
        let kebab =
            |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
        for (i, cmd) in XWHMAPI_COMMANDS.iter().enumerate() {
            assert!(
                kebab(cmd.noun) && kebab(cmd.verb),
                "{} {}",
                cmd.noun,
                cmd.verb
            );
            assert!(cmd.path.starts_with("/api/"), "{}", cmd.path);
            assert!(
                XWHMAPI_COMMANDS[..i]
                    .iter()
                    .all(|o| (o.noun, o.verb) != (cmd.noun, cmd.verb)),
                "{} {} twice",
                cmd.noun,
                cmd.verb
            );
            assert!(find_function(CliApiCommand::Xwhmapi, cmd.noun, cmd.verb).is_none());
            for (_, json) in cmd.defaults {
                serde_json::from_str::<serde_json::Value>(json).expect("default is JSON");
            }
            let placeholder = cmd
                .path
                .split('{')
                .nth(1)
                .map(|s| s.split('}').next().unwrap_or(""));
            if let Some(name) = placeholder {
                assert_eq!(
                    cmd.target,
                    Some(name),
                    "{} {} fills {{{name}}}",
                    cmd.noun,
                    cmd.verb
                );
            }
        }
    }
}
