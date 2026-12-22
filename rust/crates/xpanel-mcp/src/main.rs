//! `xpanel-mcp`: the MCP server over stdio, for an agent running on the server itself.
//!
//! It speaks to the API through the command line's local socket, so the caller is the operating
//! system user that starts it: root reaches the server surface, an account's user its account.
//! Root may act as an account (`account --user=<name>`) or a reseller (`server --reseller=<name>`)
//! exactly as `xuapi` and `xwhmapi` allow. Messages are newline-delimited JSON on stdin and
//! stdout; diagnostics go to stderr.

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use xpanel_cli::{
    ActAs, ActAsKind, CliApiCommand, CliApiMethod, CliCall, send_unix_http_request, socket_path_for,
};
use xpanel_contract::AccessView;
use xpanel_mcp::{Dispatch, PARSE_ERROR, Reply, Server, ToolMode, error};

const USAGE: &str = "usage: xpanel-mcp [account [--user=<name>] | server [--reseller=<name>]] [--tools=catalog|operations]";

struct Options {
    command: CliApiCommand,
    act_as: Option<ActAs>,
    mode: ToolMode,
}

fn parse_options(args: &[String], is_root: bool) -> Result<Options, String> {
    let mut command = None;
    let mut act_as = None;
    let mut mode = ToolMode::Catalog;
    for arg in args {
        if let Some(raw) = arg.strip_prefix("--tools=") {
            mode = ToolMode::parse(raw).ok_or("--tools is catalog or operations")?;
        } else if let Some(name) = arg.strip_prefix("--user=") {
            act_as = Some(ActAs {
                kind: ActAsKind::User,
                name: name.to_owned(),
            });
        } else if let Some(name) = arg.strip_prefix("--reseller=") {
            act_as = Some(ActAs {
                kind: ActAsKind::Reseller,
                name: name.to_owned(),
            });
        } else if command.is_none() && (arg == "account" || arg == "server") {
            command = Some(if arg == "server" {
                CliApiCommand::Xwhmapi
            } else {
                CliApiCommand::Xuapi
            });
        } else {
            return Err(format!("unknown argument {arg}"));
        }
    }
    let command = command.unwrap_or(if is_root {
        CliApiCommand::Xwhmapi
    } else {
        CliApiCommand::Xuapi
    });
    // The API checks the name and who may act as whom; this only keeps each option to its surface.
    match (&act_as, command) {
        (Some(a), CliApiCommand::Xuapi) if a.kind != ActAsKind::User => {
            return Err("--reseller belongs to the server surface".into());
        }
        (Some(a), CliApiCommand::Xwhmapi) if a.kind != ActAsKind::Reseller => {
            return Err("--user belongs to the account surface".into());
        }
        _ => {}
    }
    Ok(Options {
        command,
        act_as,
        mode,
    })
}

struct SocketDispatch {
    socket: PathBuf,
    command: CliApiCommand,
    act_as: Option<ActAs>,
}

impl Dispatch for SocketDispatch {
    async fn call(&self, method: &str, path: &str, body: Option<Map<String, Value>>) -> Reply {
        let Some(method) = CliApiMethod::parse(method) else {
            return Reply {
                status: 405,
                body: Value::Null,
            };
        };
        let call = CliCall {
            command: self.command,
            act_as: self.act_as.clone(),
            method,
            path: path.to_owned(),
            body,
            // A tool answers once: a call that starts a job returns the job, as `--no-wait` does.
            wait: false,
            json: false,
            watch: false,
        };
        match send_unix_http_request(&self.socket, &call).await {
            Ok(res) => Reply {
                status: res.status,
                body: serde_json::from_slice(&res.body).unwrap_or_else(|_| {
                    Value::String(String::from_utf8_lossy(&res.body).into_owned())
                }),
            },
            Err(err) => Reply {
                status: 503,
                body: serde_json::json!({
                    "code": "SERVICE_UNAVAILABLE",
                    "detail": err.message,
                    "unknownOutcome": method != CliApiMethod::Get,
                }),
            },
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    // SAFETY: geteuid has no preconditions and always succeeds on Linux.
    let is_root = unsafe { libc::geteuid() } == 0;
    let options = match parse_options(&args, is_root) {
        Ok(o) => o,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let socket_dir = std::env::var("XPANEL_CLI_SOCKET_DIR").ok();
    let dispatch = SocketDispatch {
        socket: socket_path_for(options.command, socket_dir.as_deref()),
        command: options.command,
        act_as: options.act_as,
    };
    let reply = dispatch.call("GET", "/api/access", None).await;
    let body = reply.body.get("data").cloned().unwrap_or(reply.body);
    let access: AccessView = match serde_json::from_value(body.clone()) {
        Ok(a) if reply.status == 200 => a,
        _ => {
            eprintln!(
                "xpanel-mcp: the API refused this caller ({}): {body}",
                reply.status
            );
            return ExitCode::from(3);
        }
    };
    eprintln!(
        "xpanel-mcp: serving {} as {:?} {} on the {} surface",
        access.operations().count(),
        access.role,
        access.username,
        access.surface.as_str(),
    );
    let server = Server {
        access: &access,
        mode: options.mode,
        dispatch: &dispatch,
    };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message).await,
            Err(_) => Some(error(
                Value::Null,
                PARSE_ERROR,
                "the message is not JSON",
                None,
            )),
        };
        if let Some(answer) = answer {
            let mut out = answer.to_string();
            out.push('\n');
            if stdout.write_all(out.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_surface_follows_the_caller_and_options_stay_on_theirs() {
        assert_eq!(
            parse_options(&[], true).unwrap().command,
            CliApiCommand::Xwhmapi
        );
        assert_eq!(
            parse_options(&[], false).unwrap().command,
            CliApiCommand::Xuapi
        );
        let o = parse_options(
            &args(&["account", "--user=alice", "--tools=operations"]),
            true,
        )
        .unwrap();
        assert_eq!(
            (o.command, o.mode),
            (CliApiCommand::Xuapi, ToolMode::Operations)
        );
        assert_eq!(
            o.act_as.map(|a| a.header_value()).as_deref(),
            Some("user:alice")
        );
        assert!(parse_options(&args(&["server", "--user=alice"]), true).is_err());
        assert!(parse_options(&args(&["account", "--reseller=r"]), true).is_err());
        assert!(parse_options(&args(&["--tools=all"]), true).is_err());
        assert!(parse_options(&args(&["delete"]), true).is_err());
    }
}
