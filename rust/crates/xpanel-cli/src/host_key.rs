//! The SSH host key of a source server. Root confirms it once, by comparing it on the source; the
//! import it was confirmed for keeps its fingerprint, and the next command for the same host and
//! port sends that one. The server checks it on every connection.

use crate::{
    CliApiMethod, CliCall, CliIo, CliResponse, CliTransportError, CliUsageError, OrderedParams,
    Stopped, send,
};
use serde_json::{Value, json};
use std::future::Future;

const IMPORTS: &str = "/api/transfers/sessions";
pub(crate) const FETCH: &str = "/api/transfers/cpanel-imports/ssh";

/// What to do when the source shows another key than the confirmed one.
pub(crate) const CHANGED: &str = "the source shows another SSH host key than the one confirmed \
    before; nothing was changed. If its administrator changed the key, read the new fingerprint on \
    the source itself (ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub) and run the command again \
    with hostKeyFingerprint=<that fingerprint>";

/// Whether the API refused a call because the source shows another host key.
pub(crate) fn is_refused(status: u16, answer: &Value) -> bool {
    status == 403
        && answer["message"]
            .as_str()
            .is_some_and(|why| why.contains("SSH host key"))
}

/// Whether `import` was fetched from the source at `host` and `port`.
pub(crate) fn is_from(import: &Value, host: &Value, port: &Value) -> bool {
    import["ssh"]["host"] == *host && import["ssh"]["port"] == *port
}

/// Puts the fingerprint to trust into `params` unless one is given, with the host and the port as
/// the server keeps them.
pub(crate) async fn confirm<I, T, Fut>(
    call: &CliCall,
    params: &mut OrderedParams,
    io: &mut I,
    transport: &mut T,
) -> Result<(), Stopped>
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
{
    let host = params
        .get("host")
        .and_then(Value::as_str)
        .map(|host| host.trim().to_ascii_lowercase())
        .filter(|host| !host.is_empty())
        .ok_or_else(|| CliUsageError::new("host=<value> is required"))?;
    let port = params
        .get("port")
        .and_then(|port| port.as_u64().or_else(|| port.as_str()?.parse().ok()))
        .ok_or_else(|| CliUsageError::new("port= must be 1 to 65535"))?;
    params.insert("host".to_owned(), json!(host));
    params.insert("port".to_owned(), json!(port));
    if params.has("hostKeyFingerprint") {
        return Ok(());
    }

    let imports = CliCall {
        method: CliApiMethod::Get,
        path: IMPORTS.to_owned(),
        ..call.clone()
    };
    let imports = send(transport, imports).await?;
    // The list is newest first, so a key given on purpose after a change is the one found.
    let known = imports["cpanelImports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|import| is_from(import, &json!(host), &json!(port)))
        .find_map(|import| import["ssh"]["hostKeyFingerprint"].as_str());
    if let Some(known) = known {
        params.insert("hostKeyFingerprint".to_owned(), json!(known));
        return Ok(());
    }

    let scan = CliCall {
        method: CliApiMethod::Post,
        path: FETCH.to_owned(),
        body: json!({ "host": host, "port": port }).as_object().cloned(),
        ..call.clone()
    };
    let shown = send(transport, scan).await?;
    let key = &shown["hostKeys"][0];
    let (Some(kind), Some(fingerprint)) = (key["type"].as_str(), key["fingerprint"].as_str())
    else {
        return Err(CliUsageError::new(format!("{host} showed no SSH host key")).into());
    };
    let file = ["ecdsa", "rsa"]
        .into_iter()
        .find(|name| kind.contains(name))
        .unwrap_or("ed25519");
    let compare = format!("ssh-keygen -lf /etc/ssh/ssh_host_{file}_key.pub");
    let question = format!(
        "The SSH host key of {host}, port {port}, was not confirmed here before:\n\n  \
         {fingerprint}  ({kind})\n\nCompare it with what this command prints on {host} itself:\n\n  \
         {compare}\n\nType yes if they are the same: "
    );
    match io.ask(&question) {
        Some(answer) if answer.trim() == "yes" => {
            params.insert("hostKeyFingerprint".to_owned(), json!(fingerprint));
            Ok(())
        }
        Some(_) => {
            Err(CliUsageError::new("the host key was not confirmed; nothing was changed").into())
        }
        None => Err(CliUsageError::new(format!(
            "the SSH host key of {host}, port {port}, was not confirmed here before, and there is \
             no terminal to ask on. Compare {fingerprint} ({kind}) with what `{compare}` prints on \
             {host} itself; if they are the same, add hostKeyFingerprint={fingerprint}"
        ))
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{MockIo, s};
    use crate::{CliApiCommand, EXIT_OK, EXIT_REFUSED, EXIT_USAGE, run_cli_api};

    const SHOWN: &str = "SHA256:shown";

    /// Runs the command with a reader who types `typed` and an API that answers `answers` in turn;
    /// the calls come with their bodies.
    async fn run(
        argv: &[&str],
        typed: Option<&'static str>,
        answers: Vec<(u16, Value)>,
    ) -> (i32, MockIo, Vec<(String, Value)>) {
        let mut io = MockIo::new(None, None);
        io.typed = typed;
        let mut calls = Vec::new();
        let mut answers = answers.into_iter();
        let transport = |call: CliCall| {
            calls.push((
                format!("{} {}", call.method.as_str(), call.path),
                call.body.map_or(Value::Null, Value::Object),
            ));
            let (status, body) = answers.next().expect("no more replies");
            std::future::ready(Ok(CliResponse {
                status,
                content_type: "application/json".to_owned(),
                body: body.to_string().into_bytes(),
            }))
        };
        let exit = run_cli_api(CliApiCommand::Xwhmapi, &s(argv), &mut io, transport).await;
        assert_eq!(answers.next(), None, "a call was not made");
        (exit, io, calls)
    }

    fn import(host: &str, port: u16, fingerprint: &str) -> Value {
        json!({ "ssh": { "host": host, "port": port, "hostKeyFingerprint": fingerprint } })
    }

    fn imports(list: &[Value]) -> (u16, Value) {
        (200, json!({ "cpanelImports": list }))
    }

    fn scan() -> (u16, Value) {
        let keys = json!([{ "type": "ecdsa-sha2-nistp256", "fingerprint": SHOWN }]);
        (200, json!({ "hostKeys": keys, "stateChanged": false }))
    }

    #[tokio::test]
    async fn a_key_confirmed_for_an_earlier_import_from_the_same_host_and_port_is_sent() {
        let known = imports(&[
            json!({ "origin": "upload" }),
            import("old.example", 22, "SHA256:other-port"),
            import("old.example", 2222, "SHA256:newest"),
            import("old.example", 2222, "SHA256:before"),
        ]);
        let listed = (200, json!({ "accounts": [] }));
        let argv = ["import", "accounts", "Old.example", "port=2222"];
        let (exit, io, calls) = run(&argv, None, vec![known, listed]).await;
        assert_eq!((exit, io.stderr.as_str()), (EXIT_OK, ""));
        assert_eq!(calls[0].0, "GET /api/transfers/sessions");
        assert_eq!(
            calls[1],
            (
                "POST /api/transfers/cpanel-imports/ssh/accounts".to_owned(),
                json!({ "host": "old.example", "port": 2222, "hostKeyFingerprint": "SHA256:newest" })
            )
        );
    }

    #[tokio::test]
    async fn an_unknown_key_is_sent_only_after_the_reader_typed_yes() {
        let argv = ["import", "accounts", "old.example"];
        let elsewhere = || imports(&[import("new.example", 22, "SHA256:elsewhere")]);
        let answers = vec![elsewhere(), scan(), (200, json!({ "accounts": [] }))];
        let (exit, io, calls) = run(&argv, Some("yes"), answers).await;
        assert_eq!(exit, EXIT_OK);
        assert_eq!(
            calls[1],
            (
                "POST /api/transfers/cpanel-imports/ssh".to_owned(),
                json!({ "host": "old.example", "port": 22 })
            )
        );
        assert_eq!(calls[2].1["hostKeyFingerprint"], SHOWN);
        for part in [
            SHOWN,
            "ssh-keygen -lf /etc/ssh/ssh_host_ecdsa_key.pub",
            "Type yes",
        ] {
            assert!(io.stderr.contains(part), "{}", io.stderr);
        }

        for typed in ["", "y", "no", "yes please"] {
            let (exit, io, _) = run(&argv, Some(typed), vec![elsewhere(), scan()]).await;
            assert_eq!(exit, EXIT_USAGE);
            assert!(io.stderr.contains("not confirmed; nothing was changed"));
        }

        // Without a terminal nobody is asked, and the parameter to add is said.
        let (exit, io, _) = run(&argv, None, vec![elsewhere(), scan()]).await;
        assert_eq!(exit, EXIT_USAGE);
        assert!(io.stderr.contains("add hostKeyFingerprint=SHA256:shown"));
    }

    #[tokio::test]
    async fn a_changed_key_stays_refused_and_nobody_is_asked_for_the_new_one() {
        let known = imports(&[import("old.example", 22, "SHA256:before")]);
        let why = "the source SSH host key does not match the confirmed fingerprint";
        let refused = (403, json!({ "code": "FORBIDDEN", "message": why }));
        let argv = ["import", "accounts", "old.example"];
        let (exit, io, _) = run(&argv, Some("yes"), vec![known, refused]).await;
        assert_eq!(exit, EXIT_REFUSED);
        assert!(io.stdout_str().contains(why));
        assert!(!io.stderr.contains("Type yes"));
        let hint = "run the command again with hostKeyFingerprint=<that fingerprint>";
        assert!(io.stderr.contains(hint), "{}", io.stderr);
    }

    #[tokio::test]
    async fn a_fetch_sends_the_digest_of_the_review_it_reads() {
        let fetch = [
            "import",
            "fetch",
            "alice",
            "host=old.example",
            "hostKeyFingerprint=SHA256:given",
            "targetUsername=shop",
        ];
        let review = |blocking| (200, json!({ "digest": "d1", "blocking": blocking }));
        let path = "POST /api/transfers/cpanel-imports/ssh";
        let mut body = json!({ "cpanelUser": "alice", "host": "old.example", "port": 22,
            "hostKeyFingerprint": "SHA256:given", "targetUsername": "shop" });
        let answers = vec![review(json!([])), (201, json!({}))];
        let (exit, _, calls) = run(&fetch, None, answers).await;
        assert_eq!(exit, EXIT_OK);
        assert_eq!(calls[0], (path.to_owned(), body.clone()));
        body["reviewDigest"] = json!("d1");
        assert_eq!(calls[1], (path.to_owned(), body));

        // A review that blocks is refused with what blocks, and nothing is fetched.
        let why = "these transfer checks do not allow the fetch yet: this server needs 9 GiB";
        let refused = (412, json!({ "message": why, "stateChanged": false }));
        let answers = vec![review(json!(["stagingSpace"])), refused];
        let (exit, io, calls) = run(&fetch, None, answers).await;
        assert_eq!((exit, calls.len()), (EXIT_REFUSED, 2));
        assert!(io.stdout_str().contains(why));

        let given = [&fetch[..], &["reviewDigest=mine"]].concat();
        let (_, _, calls) = run(&given, None, vec![(201, json!({}))]).await;
        assert_eq!(calls[0].1["reviewDigest"], "mine");
    }
}
