//! What Tab offers after `xwhmapi` and `xuapi`: their commands, options and parameters, and the names
//! on this server that a value can have, read from the API with the caller's own rights.

use crate::commands::{CliCommand, Take, commands_for, commands_of, find_command, moves_server};
use crate::{
    ActAs, ActAsKind, CliApiCommand, CliApiMethod, CliCall, CliIo, CliResponse, CliTransportError,
    OrderedParams, functions_for, import_server, send, substitute_path_placeholders,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;
use xpanel_core::completion::{Typed, shell_word};

/// Without an answer of the API in this time, Tab offers nothing.
const PATIENCE: Duration = Duration::from_secs(3);
const OPTIONS: [&str; 3] = ["--help ", "--json ", "--no-wait "];

enum Offer {
    Words(Vec<String>),
    /// The names of entries the API lists, each after what is typed `before` it.
    Names {
        before: String,
        names: Names,
    },
}

struct Names {
    command: CliApiCommand,
    from: &'static str,
    /// The list in the answer; every list in it when empty.
    list: &'static str,
    /// An entry is named by the first of these values it has.
    by: Vec<String>,
}

fn pointers(by: &[&str]) -> Vec<String> {
    by.iter().map(ToString::to_string).collect()
}

fn accounts() -> Names {
    Names {
        command: CliApiCommand::Xwhmapi,
        from: "/api/accounts",
        list: "/accounts",
        by: pointers(&["/username", "/id"]),
    }
}

fn resellers() -> Names {
    Names {
        from: "/api/resellers",
        list: "/resellers",
        by: pointers(&["/username"]),
        ..accounts()
    }
}

/// The names the value `key` of a command can have, where the server has a list of them.
fn names_of(command: CliApiCommand, cmd: &CliCommand, key: &str) -> Option<Names> {
    let entry = cmd.takes.iter().find_map(|take| match *take {
        Take::Entry {
            given,
            from,
            list,
            by,
            ..
        } if given == key => Some(Names {
            command,
            from,
            list,
            by: pointers(by),
        }),
        _ => None,
    });
    if entry.is_some() {
        return entry;
    }
    let target = cmd.target.map(|target| target.trim_end_matches("[]")) == Some(key);
    // The target of these is a name the server does not have yet.
    if target && matches!(cmd.verb, "create" | "add") {
        return None;
    }
    if command == CliApiCommand::Xwhmapi
        && (matches!(key, "account" | "accounts") || (target && cmd.noun == "account"))
    {
        return Some(accounts());
    }
    let list = target.then(|| find_command(command, cmd.noun, "list"))??;
    Some(Names {
        command,
        from: list.path,
        list: "",
        by: pointers(&[&format!("/{key}"), "/name", "/id"]),
    })
}

/// The parameters a command's own text names, as they are typed, with the values it gives for each:
/// `kind=subdomain|alias` has two, `password=@-` one, and `plan=` none.
fn described(cmd: &CliCommand) -> Vec<(String, Vec<&'static str>)> {
    let mut found: Vec<(String, Vec<&str>)> = Vec::new();
    for word in cmd.summary.split([' ', ';', ',', '(', ')']) {
        let Some((key, value)) = word.split_once('=') else {
            continue;
        };
        let name = key.trim_end_matches(':');
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let plain = |v: &&str| {
            *v == "@-" || !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        let values = value.trim_end_matches('.').split('|').filter(plain);
        let key = format!("{key}=");
        match found.iter_mut().find(|(known, _)| *known == key) {
            Some((_, known)) => known.extend(values),
            None => found.push((key, values.collect())),
        }
    }
    found
}

/// What may stand after a command and its target: the parameters not given yet.
fn parameters(cmd: Option<&CliCommand>, path: &str, given: &[&str]) -> Vec<String> {
    let mut offers: Vec<String> = Vec::new();
    match cmd {
        Some(cmd) => {
            for (key, values) in described(cmd) {
                offers.push(if values == ["@-"] {
                    format!("{key}@- ")
                } else {
                    key
                });
            }
            for take in cmd.takes {
                if let Take::As { given, .. } | Take::Entry { given, .. } = take
                    && cmd.target != Some(given)
                {
                    offers.push(format!("{given}="));
                }
            }
        }
        // A function's path names what it needs.
        None => offers.extend(path.split('{').skip(1).filter_map(|rest| {
            let name = rest.split_once('}')?.0;
            Some(format!("{}=", name.trim_start_matches('*')))
        })),
    }
    let name = |word: &str| word.split([':', '=']).next().map(str::to_owned);
    offers.retain(|offer| given.iter().all(|word| name(word) != name(offer)));
    offers.sort();
    offers.dedup();
    offers
}

/// The first or the second word: a noun and its verb, `list`, or a function's module and name. The
/// functions, which have modules named like the nouns, come only where no command fits.
fn command_words(command: CliApiCommand, first: Option<&str>, word: &str) -> Vec<String> {
    let functions = functions_for(command);
    let commands: BTreeSet<&str> = match first {
        None => (commands_for(command).iter().map(|cmd| cmd.noun))
            .chain(["list"])
            .collect(),
        Some("list") => functions.iter().map(|f| f.module).collect(),
        Some(noun) => (commands_of(command, noun).iter())
            .map(|cmd| cmd.verb)
            .collect(),
    };
    let fits = commands.iter().any(|name| name.starts_with(word));
    let method = first.and_then(CliApiMethod::parse);
    let others: BTreeSet<&str> = match first {
        _ if fits => BTreeSet::new(),
        None => (functions.iter())
            .flat_map(|f| [f.module, f.method.as_str()])
            .collect(),
        Some(_) if method.is_some() => (functions.iter())
            .filter(|f| Some(f.method) == method)
            .map(|f| f.path)
            .collect(),
        Some(module) => (functions.iter())
            .filter(|f| f.module == module)
            .map(|f| f.fn_name)
            .collect(),
    };
    (commands.iter().chain(&others))
        .map(|name| match name.split_once('{') {
            // The rest of a path is the reader's to fill.
            Some((path, _)) => path.to_owned(),
            None => format!("{name} "),
        })
        .collect()
}

fn offer(command: CliApiCommand, typed: &Typed, acting: &str) -> Offer {
    let rest: Vec<&str> = (typed.before.iter().map(String::as_str))
        .filter(|word| !word.starts_with("--"))
        .collect();
    let [first, second, given @ ..] = &rest[..] else {
        if !typed.word.starts_with('-') {
            let words = command_words(command, rest.first().copied(), &typed.word);
            return Offer::Words(words);
        }
        return option(None, typed, acting);
    };
    let cmd = find_command(command, first, second);
    if typed.word.starts_with('-') {
        return option(cmd, typed, acting);
    }
    if let Some((key, _)) = typed.word.split_once('=') {
        let before = format!("{key}=");
        let Some(cmd) = cmd else {
            return Offer::Words(Vec::new());
        };
        if let Some(names) = names_of(command, cmd, key) {
            return Offer::Names { before, names };
        }
        let values = (described(cmd).into_iter())
            .find(|(known, _)| *known == before)
            .map_or(Vec::new(), |(_, values)| values);
        return Offer::Words(values.iter().map(|v| format!("{before}{v} ")).collect());
    }
    if let Some(cmd) = cmd
        && let Some(target) = cmd.target.filter(|_| given.is_empty())
    {
        return match names_of(command, cmd, target.trim_end_matches("[]")) {
            Some(names) => Offer::Names {
                before: String::new(),
                names,
            },
            None => Offer::Words(Vec::new()),
        };
    }
    let function = (functions_for(command).iter())
        .find(|f| cmd.is_none() && f.module == *first && f.fn_name == *second);
    Offer::Words(parameters(cmd, function.map_or("", |f| f.path), given))
}

fn option(cmd: Option<&CliCommand>, typed: &Typed, acting: &str) -> Offer {
    let names = match typed.word.split_once('=').map(|(name, _)| name) {
        Some("--user") => Some(accounts()),
        Some("--reseller") => Some(resellers()),
        _ => None,
    };
    if let Some(names) = names.filter(|_| typed.word.starts_with(acting)) {
        return Offer::Names {
            before: acting.to_owned(),
            names,
        };
    }
    let mut offers: Vec<String> = OPTIONS.map(str::to_owned).to_vec();
    if !typed.before.iter().any(|word| word.starts_with(acting)) {
        offers.push(acting.to_owned());
    }
    if cmd.is_some_and(moves_server) {
        offers.extend(import_server::options());
    }
    Offer::Words(offers)
}

/// The lines bash reads for what is `typed`.
pub async fn complete<I, T, Fut>(
    command: CliApiCommand,
    typed: &Typed,
    io: &I,
    transport: &mut T,
) -> String
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
{
    let (acting, kind) = match command {
        CliApiCommand::Xuapi => ("--user=", ActAsKind::User),
        CliApiCommand::Xwhmapi => ("--reseller=", ActAsKind::Reseller),
    };
    let (before, names) = match offer(command, typed, acting) {
        Offer::Words(words) => return typed.answer(words),
        Offer::Names { before, names } => (before, names),
    };
    let act_as = (typed.before.iter())
        .find_map(|word| word.strip_prefix(acting))
        .map(|name| ActAs {
            kind,
            name: name.to_owned(),
        });
    // A list may be that of the account the line names.
    let mut params = OrderedParams::new();
    for word in &typed.before {
        if let Some((key, value)) = word.split_once('=') {
            let key = if key == "account" { "accountId" } else { key };
            params.insert(key.to_owned(), value.into());
        }
    }
    let path = substitute_path_placeholders(
        names.from,
        names.command,
        act_as.as_ref(),
        &mut params,
        &mut || io.default_account(),
    );
    let Ok(path) = path else {
        return String::new();
    };
    let call = CliCall {
        command: names.command,
        act_as: act_as.filter(|_| names.command == command),
        method: CliApiMethod::Get,
        path,
        body: None,
        wait: false,
        json: false,
        watch: false,
    };
    let Ok(Ok(answer)) = tokio::time::timeout(PATIENCE, send(transport, call)).await else {
        return String::new();
    };
    let lists: Vec<&Value> = match (names.list, &answer) {
        ("", Value::Object(all)) => all.values().collect(),
        (list, _) => answer.pointer(list).into_iter().collect(),
    };
    let found: BTreeSet<String> = (lists.iter())
        .filter_map(|list| list.as_array())
        .flatten()
        .filter_map(|entry| (names.by.iter()).find_map(|by| entry.pointer(by)?.as_str()))
        .map(|name| format!("{before}{} ", shell_word(name)))
        .collect();
    typed.answer(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::MockIo;
    use serde_json::json;
    use std::cell::RefCell;

    /// What Tab offers at the end of `line`, and the calls it made for it.
    async fn tab(command: CliApiCommand, line: &str) -> (Vec<String>, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let word = line.rsplit(' ').next().unwrap_or("");
        let typed = Typed::read(line, line.len(), command.as_str(), word);
        let mut transport = |call: CliCall| {
            let act_as = call.act_as.map_or(String::new(), |a| a.header_value());
            calls
                .borrow_mut()
                .push(format!("{} {} {act_as}", call.command.as_str(), call.path));
            let body = match call.path.as_str() {
                "/api/accounts" => {
                    json!({"accounts": [{"id": "a1", "username": "alice"}, {"id": "a2", "username": "bob"}]})
                }
                "/api/plans" => {
                    json!({"plans": [{"id": "p1", "name": "Big one"}, {"id": "p2", "name": "Small"}]})
                }
                "/api/server/services" => json!({"services": [{"id": "nginx"}, {"id": "mariadb"}]}),
                "/api/databases" | "/api/databases?accountId=alice" => {
                    json!({"databases": [{"id": "d1", "name": "alice_shop"}]})
                }
                "/api/jobs" => json!({"jobs": [{"id": "j1", "kind": "x"}], "total": 1}),
                other => panic!("{other}"),
            };
            std::future::ready(Ok(CliResponse {
                status: 200,
                content_type: "application/json".to_owned(),
                body: body.to_string().into_bytes(),
            }))
        };
        let answer = complete(command, &typed, &MockIo::new(None, None), &mut transport).await;
        let lines = answer.lines().map(str::to_owned).collect();
        (lines, calls.into_inner())
    }

    #[tokio::test]
    async fn tab_goes_from_the_noun_to_the_last_parameter() {
        let whm = CliApiCommand::Xwhmapi;
        let all = tab(whm, "xwhmapi ").await.0;
        assert!(
            ["account ", "plan ", "list "]
                .iter()
                .all(|w| all.contains(&(*w).to_owned()))
        );
        assert!(!all.contains(&"accounts ".to_owned()), "{all:?}");
        assert_eq!(tab(whm, "xwhmapi acc").await.0, ["account "]);
        assert_eq!(tab(whm, "xwhmapi accounts").await.0, ["accounts "]);
        assert_eq!(
            tab(whm, "xwhmapi account s").await.0,
            ["set-limits ", "set-password ", "show ", "suspend "]
        );
        let (names, calls) = tab(whm, "xwhmapi account suspend ").await;
        assert_eq!(names, ["alice ", "bob "]);
        assert_eq!(calls, ["xwhmapi /api/accounts "]);
        assert_eq!(tab(whm, "xwhmapi account create ").await, (vec![], vec![]));
        let keys = tab(whm, "xwhmapi account create carol plan=Small ").await.0;
        assert_eq!(keys, ["domain=", "password=@- "]);
        assert_eq!(
            tab(whm, "xwhmapi account create carol plan=").await.0,
            ["plan=Big\\ one ", "plan=Small "]
        );
        let kinds = tab(whm, "xwhmapi domain create a.example kind=").await.0;
        assert_eq!(kinds, ["kind=addon ", "kind=subdomain ", "kind=alias "]);
        assert_eq!(tab(whm, "xwhmapi service restart n").await.0, ["nginx "]);
        assert_eq!(tab(whm, "xwhmapi job watch ").await.0, ["j1 "]);
        let paths = tab(whm, "xwhmapi GET /api/plan").await.0;
        assert!(paths.contains(&"/api/plans ".to_owned()), "{paths:?}");
    }

    #[tokio::test]
    async fn names_come_from_the_account_the_line_acts_for() {
        let account = CliApiCommand::Xuapi;
        let (users, calls) = tab(account, "xuapi --user=a").await;
        assert_eq!(
            (users, calls),
            (
                vec!["--user=alice ".into()],
                vec!["xwhmapi /api/accounts ".into()]
            )
        );
        let (names, calls) = tab(account, "xuapi --user=alice database delete ").await;
        assert_eq!(names, ["alice_shop "]);
        assert_eq!(calls, ["xuapi /api/databases user:alice"]);
        let options = tab(
            CliApiCommand::Xwhmapi,
            "xwhmapi import server old.example --a",
        )
        .await
        .0;
        assert_eq!(options, ["--all ", "--account="]);
    }

    #[test]
    fn every_command_can_be_completed() {
        for command in [CliApiCommand::Xwhmapi, CliApiCommand::Xuapi] {
            for cmd in commands_for(command) {
                let line = format!("{} {} {} x ", command.as_str(), cmd.noun, cmd.verb);
                let typed = Typed::read(&line, line.len(), command.as_str(), "");
                let Offer::Words(words) = offer(command, &typed, "--user=") else {
                    panic!("{line}");
                };
                for word in words {
                    let key = word.split([':', '=']).next().unwrap_or("");
                    assert!(word.contains('=') && !key.is_empty(), "{line}: {word}");
                }
            }
        }
    }
}
