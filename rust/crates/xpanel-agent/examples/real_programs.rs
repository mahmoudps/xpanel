//! `--configure` renders the server of `tests/full_server` for the system this runs on, writes its
//! files where they belong and lets the programs of that system read them: the checks the agent
//! runs before it activates a change, with nothing on their error output. `--ask` then gives the
//! running name server and the package manager to the agent's own code. Both change the host, so
//! `scripts/real-programs.sh` runs them in a container of each supported system.

#[path = "../tests/full_server/mod.rs"]
mod full_server;

use std::collections::BTreeSet;

use xpanel_agent::directory_privacy;
use xpanel_agent::dns_host::{self, DnssecRequest, DnssecView};
use xpanel_agent::executor::{HostAction, LinuxHostExecutor};
use xpanel_agent::opendkim;
use xpanel_agent::system_updates::{APT_UPGRADE, list_updates, reboot_required};
use xpanel_os::SupportedOs;
use xpanel_os::os_release::{classify_release, read_os_release};
use xpanel_os::web::{DEFAULT_TLS_CERT, DEFAULT_TLS_KEY, cert_paths};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let os = classify_release(&read_os_release().unwrap()).unwrap();
    match args[..] {
        ["--disposable-host", "--configure", php] => configure(&os, php).await,
        ["--disposable-host", "--ask"] => ask(&os).await,
        ["--disposable-host", "--answer-postfix"] => answer_postfix().await,
        _ => panic!(
            "in a container: --disposable-host --configure PHP_VERSION, --ask or --answer-postfix"
        ),
    }
}

/// The agent's answers to Postfix about other mail domains, until it is stopped.
async fn answer_postfix() {
    println!("{}", xpanel_agent::mta_sts::tick().await.unwrap());
    std::future::pending::<()>().await;
}

async fn configure(os: &SupportedOs, php: &str) {
    let server = full_server::Server::with_php(php);
    let compiled = server.compile(os);
    drop(server);
    assert_eq!(compiled.part_failures, Default::default());

    let executor = LinuxHostExecutor::default();
    for action in &compiled.pre_actions {
        let of_files = matches!(
            action,
            HostAction::EnsureGroup { .. }
                | HostAction::EnsureUser { .. }
                | HostAction::EnsureDir { .. }
        );
        if of_files {
            let done = executor.run_action(action).await;
            done.unwrap_or_else(|e| panic!("{action:?}: {}", e.message));
        }
    }
    let (cert, key) = cert_paths(full_server::SECURE_CERTIFICATE).unwrap();
    for (from, to) in [(DEFAULT_TLS_CERT, cert), (DEFAULT_TLS_KEY, key)] {
        std::fs::create_dir_all(std::path::Path::new(&to).parent().unwrap()).unwrap();
        std::fs::copy(from, to).unwrap();
    }
    for f in &compiled.files {
        // Docker mounts these two, so no file can be renamed over them.
        if ["/etc/hostname", "/etc/hosts"].contains(&f.path.as_str()) {
            std::fs::write(&f.path, &f.content).unwrap();
            continue;
        }
        let wrote = executor.write_file(&f.path, &f.content, f.mode, &f.owner, &f.group);
        let wrote = wrote.await;
        wrote.unwrap_or_else(|e| panic!("{}: {}", f.path, e.message));
    }
    println!("ok {} files written", compiled.files.len());
    let signed = ["alice.example.com".to_owned()];
    opendkim::ensure_signing(&executor, &signed).await.unwrap();
    // The script puts it into a folder beside lines of the account that let everybody in.
    let block = directory_privacy::render_block("/home/bob", "public_html/staff", "Staff", true);
    std::fs::write("/root/password-block", block.join("\n") + "\n").unwrap();

    let mut failed = BTreeSet::new();
    for test in &compiled.tests {
        let said = executor.run_test(test).await.unwrap();
        println!("{} {}", if said.ok { "ok" } else { "FAILED" }, test.name);
        // A newer nginx prints this note for each `listen ... http2` line and reads it as before.
        let note = "the \"listen ... http2\" directive is deprecated";
        let clean =
            said.ok && !(said.stderr.lines()).any(|l| l.contains("warn") && !l.contains(note));
        if !clean {
            println!("{}\n{}{}", test.argv.join(" "), said.stdout, said.stderr);
            failed.insert(&test.name);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

async fn ask(os: &SupportedOs) {
    let executor = LinuxHostExecutor::default();
    let zone = "alice.example.com";
    let signed = |view: &DnssecView| view.signing == "signed" && !view.keys[0].ds.is_empty();
    for algorithm in &dns_host::ALGORITHMS {
        for split in [false, true] {
            let enable = DnssecRequest::Enable { algorithm, split };
            let nsec3 = DnssecRequest::Nsec {
                nsec3: true,
                opt_out: false,
            };
            for request in [enable, nsec3] {
                let done = dns_host::run_dnssec_change(&executor, zone, &request).await;
                let (view, _) = done.unwrap_or_else(|e| panic!("{request:?}: {}", e.message));
                assert!(signed(&view), "{request:?}: {view:?}");
            }
            let done = dns_host::run_dnssec_change(&executor, zone, &DnssecRequest::Disable).await;
            let (view, _) = done.unwrap();
            assert!(
                view.keys.is_empty() && view.signing == "unsigned",
                "{view:?}"
            );
        }
        println!("ok DNSSEC on and off with {}", algorithm.name);
    }

    let restart = reboot_required(&executor, os.family).await;
    let updates = list_updates(&executor, os.family, APT_UPGRADE)
        .await
        .unwrap();
    assert!(restart.is_some() && updates.holds.is_some());
    for package in &updates.packages {
        let known = package["candidate"].is_string() && package["held"].is_boolean();
        assert!(known, "{package}");
    }
    let count = updates.packages.len();
    println!(
        "ok package manager: {count} updates, restart needed: {}",
        restart.unwrap()
    );
}
