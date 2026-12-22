//! Everyday commands of `xwhmapi` and `xuapi`: `<noun> <verb> [<target>] [key=value ...]`.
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

use CliApiMethod::{Delete, Get, Post, Put};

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
    c(
        "alert",
        "list",
        Get,
        "/api/alerting/alerts",
        None,
        &[],
        "List the open alerts and the newest resolved ones",
    ),
    c(
        "alert",
        "acknowledge",
        Post,
        "/api/alerting/alerts/{id}/acknowledge",
        Some("id"),
        &[],
        "Acknowledge an alert, which stops its escalation",
    ),
    c(
        "alert",
        "resolve",
        Post,
        "/api/alerting/alerts/{id}/resolve",
        Some("id"),
        &[],
        "Resolve an alert by hand",
    ),
    c(
        "alert",
        "evaluate",
        Post,
        "/api/alerting/evaluate",
        None,
        &[],
        "Evaluate every alert rule now and deliver what it finds",
    ),
    c(
        "alert-rule",
        "list",
        Get,
        "/api/alerting/rules",
        None,
        &[],
        "List the alert rules, their thresholds and severities",
    ),
    c(
        "alert-rule",
        "save",
        Put,
        "/api/alerting/rules",
        None,
        &[],
        "Save which rules run, their thresholds and severities; give rules:=<json>",
    ),
    c(
        "alert-channel",
        "list",
        Get,
        "/api/alerting/channels",
        None,
        &[],
        "List the alert channels and whether each can send",
    ),
    c(
        "alert-channel",
        "create",
        Post,
        "/api/alerting/channels",
        None,
        &[],
        "Add a channel; give name=, type=, settings:=<json> and secret=@-",
    ),
    c(
        "alert-channel",
        "update",
        Put,
        "/api/alerting/channels/{id}",
        Some("id"),
        &[],
        "Change a channel; give every field as on create, and secret=@- only to replace it",
    ),
    c(
        "alert-channel",
        "delete",
        Delete,
        "/api/alerting/channels/{id}",
        Some("id"),
        &[],
        "Delete an alert channel and its secret",
    ),
    c(
        "alert-channel",
        "test",
        Post,
        "/api/alerting/channels/{id}/test",
        Some("id"),
        &[],
        "Send a test message on a channel and show each result",
    ),
    c(
        "alert-policy",
        "show",
        Get,
        "/api/alerting/policy",
        None,
        &[],
        "Show the quiet hours, the escalation delay and the muted rules",
    ),
    c(
        "alert-policy",
        "save",
        Put,
        "/api/alerting/policy",
        None,
        &[],
        "Save quiet:=<json or null>, escalateAfterMinutes:=<minutes or null> and muted:=<json>",
    ),
    c(
        "alert-delivery",
        "list",
        Get,
        "/api/alerting/deliveries",
        None,
        &[],
        "List the delivery log, newest first",
    ),
    c(
        "job",
        "list",
        Get,
        "/api/jobs",
        None,
        &[],
        "List the jobs, newest first",
    ),
    c(
        "job",
        "watch",
        Get,
        "/api/jobs/{id}",
        Some("id"),
        &[],
        "Follow a job's progress until it ends",
    ),
    c(
        "job",
        "log",
        Get,
        "/api/jobs/{id}/log",
        Some("id"),
        &[],
        "Show a job's log",
    ),
    c(
        "job",
        "stop",
        Post,
        "/api/jobs/{id}/cancel",
        Some("id"),
        &[],
        "Stop a job where it can stop safely; it reports how it ended",
    ),
];

/// Everyday account commands of `xuapi`, in the same form.
pub const XUAPI_COMMANDS: &[CliCommand] = &[
    c(
        "alert",
        "list",
        Get,
        "/api/account/alerting/alerts",
        None,
        &[],
        "List the open alerts and the newest resolved ones",
    ),
    c(
        "alert",
        "acknowledge",
        Post,
        "/api/account/alerting/alerts/{id}/acknowledge",
        Some("id"),
        &[],
        "Acknowledge an alert, which stops its escalation",
    ),
    c(
        "alert",
        "resolve",
        Post,
        "/api/account/alerting/alerts/{id}/resolve",
        Some("id"),
        &[],
        "Resolve an alert by hand",
    ),
    c(
        "alert-rule",
        "list",
        Get,
        "/api/account/alerting/rules",
        None,
        &[],
        "List the alert rules, their thresholds and severities",
    ),
    c(
        "alert-channel",
        "list",
        Get,
        "/api/account/alerting/channels",
        None,
        &[],
        "List the alert channels and whether each can send",
    ),
    c(
        "alert-channel",
        "create",
        Post,
        "/api/account/alerting/channels",
        None,
        &[],
        "Add a channel; give name=, type=, settings:=<json> and secret=@-",
    ),
    c(
        "alert-channel",
        "update",
        Put,
        "/api/account/alerting/channels/{id}",
        Some("id"),
        &[],
        "Change a channel; give every field as on create, and secret=@- only to replace it",
    ),
    c(
        "alert-channel",
        "delete",
        Delete,
        "/api/account/alerting/channels/{id}",
        Some("id"),
        &[],
        "Delete an alert channel and its secret",
    ),
    c(
        "alert-channel",
        "test",
        Post,
        "/api/account/alerting/channels/{id}/test",
        Some("id"),
        &[],
        "Send a test message on a channel and show each result",
    ),
    c(
        "alert-policy",
        "show",
        Get,
        "/api/account/alerting/policy",
        None,
        &[],
        "Show the quiet hours, the escalation delay and the muted rules",
    ),
    c(
        "alert-policy",
        "save",
        Put,
        "/api/account/alerting/policy",
        None,
        &[],
        "Save quiet:=<json or null>, escalateAfterMinutes:=<minutes or null> and muted:=<json>",
    ),
    c(
        "alert-delivery",
        "list",
        Get,
        "/api/account/alerting/deliveries",
        None,
        &[],
        "List the delivery log, newest first",
    ),
    c(
        "job",
        "list",
        Get,
        "/api/account/jobs",
        None,
        &[],
        "List the jobs, newest first",
    ),
    c(
        "job",
        "watch",
        Get,
        "/api/account/jobs/{id}",
        Some("id"),
        &[],
        "Follow a job's progress until it ends",
    ),
    c(
        "job",
        "log",
        Get,
        "/api/account/jobs/{id}/log",
        Some("id"),
        &[],
        "Show a job's log",
    ),
    c(
        "job",
        "stop",
        Post,
        "/api/account/jobs/{id}/cancel",
        Some("id"),
        &[],
        "Stop a job where it can stop safely; it reports how it ended",
    ),
];

pub fn commands_for(command: CliApiCommand) -> &'static [CliCommand] {
    match command {
        CliApiCommand::Xwhmapi => XWHMAPI_COMMANDS,
        CliApiCommand::Xuapi => XUAPI_COMMANDS,
    }
}

/// Whether the command follows the job it reads until the job ends, as a call that starts one.
pub fn follows_job(cmd: &CliCommand) -> bool {
    cmd.noun == "job" && cmd.verb == "watch"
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
        for (command, list) in [
            (CliApiCommand::Xwhmapi, XWHMAPI_COMMANDS),
            (CliApiCommand::Xuapi, XUAPI_COMMANDS),
        ] {
            for (i, cmd) in list.iter().enumerate() {
                assert!(
                    kebab(cmd.noun) && kebab(cmd.verb),
                    "{} {}",
                    cmd.noun,
                    cmd.verb
                );
                assert!(cmd.path.starts_with("/api/"), "{}", cmd.path);
                assert!(
                    list[..i]
                        .iter()
                        .all(|o| (o.noun, o.verb) != (cmd.noun, cmd.verb)),
                    "{} {} twice",
                    cmd.noun,
                    cmd.verb
                );
                assert!(find_function(command, cmd.noun, cmd.verb).is_none());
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
}
