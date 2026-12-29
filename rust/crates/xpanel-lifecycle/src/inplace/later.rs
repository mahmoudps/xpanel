//! What a visitor gets while no site answers, on the way there and on the way back: "later", by
//! HTTPS under the certificate the site had. The copies of the certificates and their keys lie in
//! [`CONVERTING_SITES`] until the accounts are served, or xPanel's nginx stopped on the way back.

use std::fs;
use std::path::Path;

use serde_json::Value;
use xpanel_os::validate::is_domain_name;
use xpanel_os::web::{CONVERTING_FILE, CONVERTING_SITES};

use super::checks::read_certificate;
use super::live::read_job;
use super::model::{Account, Host};
use super::parts::RunCtx;
use super::system::{exists, private_dir, run, unit_state, write_private};
use crate::error::{LifecycleError, Result};

/// Read by the settings of nginx's package. xPanel's own read this folder too, and have the same
/// lines: [`hand_over`] takes the file away before they come.
const PACKAGE_FILE: &str = "/etc/nginx/conf.d/xpanel-later.conf";

/// Settings that hold the servers alone, for nginx to try. The sites' settings end in `.conf`.
const TRIAL: &str = "/etc/nginx/xpanel-converting.d/trial";

const NGINX: &str = "nginx.service";

/// A certificate with its chain, and its key.
struct Pair {
    domain: String,
    certificate: String,
    key: String,
}

/// The certificates the old panel served, as the stage read them.
fn pairs(host: &dyn Host, run: &RunCtx, accounts: &[Account]) -> Vec<Pair> {
    let mut out = Vec::new();
    for account in accounts {
        let Ok(Some(job)) = read_job(host, run, &account.user) else {
            continue;
        };
        let plan = fs::read(host.path(&job.plan)).unwrap_or_default();
        let plan: Value = serde_json::from_slice(&plan).unwrap_or_default();
        for pair in plan["certificatePairs"].as_array().into_iter().flatten() {
            let text = |key: &str| pair[key].as_str().map(str::to_owned);
            if let (Some(domain), Some(certificate), Some(key)) =
                (text("domain"), text("fullchainPem"), text("privateKeyPem"))
            {
                out.push(Pair {
                    domain,
                    certificate,
                    key,
                });
            }
        }
    }
    out
}

fn listen(host: &dyn Host, more: &str) -> String {
    let mut lines = format!("    listen 443 ssl{more};\n");
    if exists(host, Path::new("/proc/net/if_inet6")) {
        lines.push_str(&format!("    listen [::]:443 ssl{more};\n"));
    }
    lines
}

/// The files of the certificate `n`, below [`CONVERTING_SITES`].
fn files(n: usize) -> [String; 3] {
    ["conf", "crt", "key"].map(|end| format!("{CONVERTING_SITES}/{n}.{end}"))
}

/// Has nginx, where it runs, answer 503 by HTTPS too, for the names of the sites' certificates. It
/// refuses every other name, and so those of a certificate it cannot load. Laid already, nothing
/// changes. A failure leaves the answer on port 80 as it is and ends nothing.
pub fn answer_https(host: &dyn Host, run: &RunCtx, accounts: &[Account]) -> Result<()> {
    let runs = unit_state(host, NGINX).is_ok_and(|unit| unit.running());
    if !runs || exists(host, Path::new(PACKAGE_FILE)) {
        return Ok(());
    }
    let pairs = pairs(host, run, accounts);
    if pairs.is_empty() {
        return Ok(());
    }
    let laid = lay_all(host, &pairs).and_then(|servers| match servers {
        Some(servers) => read_them(host, &servers).map(|()| true),
        None => Ok(false),
    });
    load(host, laid)
}

/// Has the package's settings read the servers laid.
fn read_them(host: &dyn Host, servers: &str) -> Result<()> {
    let file = host.path(Path::new(PACKAGE_FILE));
    let staged = host.path(Path::new(TRIAL));
    write_private(&staged, servers.as_bytes())?;
    let moved = fs::create_dir_all(file.parent().unwrap_or(&file))
        .and_then(|()| fs::rename(&staged, &file));
    moved.map_err(LifecycleError::io_with(format!("write {PACKAGE_FILE}")))
}

/// Has xPanel's nginx, where it runs, say "later" again before a return takes the sites from it:
/// each of them answers until its server goes. What a run that stopped earlier laid stays.
pub fn answer_return(host: &dyn Host, run: &RunCtx, accounts: &[Account]) -> Result<()> {
    if !unit_state(host, NGINX).is_ok_and(|unit| unit.running()) {
        return Ok(());
    }
    mark(host)?;
    if exists(host, Path::new(CONVERTING_SITES)) {
        return Ok(());
    }
    let pairs = pairs(host, run, accounts);
    if pairs.is_empty() {
        return Ok(());
    }
    let laid = lay_all(host, &pairs).map(|servers| servers.is_some());
    load(host, laid)
}

/// Has nginx load what was `laid`, or takes it away where nothing was or nginx refuses it.
fn load(host: &dyn Host, laid: Result<bool>) -> Result<()> {
    if laid.is_ok_and(|laid| laid) && run(host, &["nginx", "-t"])?.ok() {
        run(host, &["systemctl", "reload", NGINX])?;
        return Ok(());
    }
    take_away(host)
}

/// Lays the servers of `pairs` that nginx loads. Returns the lines with which other settings than
/// xPanel's read them, or nothing where it loads none.
fn lay_all(host: &dyn Host, pairs: &[Pair]) -> Result<Option<String>> {
    private_dir(host, Path::new(CONVERTING_SITES))?;
    let mut laid = Vec::new();
    for (n, pair) in pairs.iter().enumerate() {
        if lay(host, n, pair)? {
            laid.push(n);
        }
    }
    // The default server names a certificate that is never there, which nginx looks for at a
    // visitor's connection only: older than 1.19.4, it has no word to refuse a name.
    let listen = listen(host, " default_server");
    let servers = format!(
        "server_names_hash_bucket_size 512;
server_names_hash_max_size 16384;
server {{
{listen}    server_name _;
    ssl_certificate /nonexistent/$connection.crt;
    ssl_certificate_key /nonexistent/$connection.key;
    return 444;
}}
include {CONVERTING_SITES}/*.conf;
"
    );
    // Tried apart from the settings nginx runs with, which are to hold after a restart too.
    let whole = format!("events {{}}\nhttp {{\n{servers}}}\n");
    write_private(&host.path(Path::new(TRIAL)), whole.as_bytes())?;
    loop {
        let tried = run(host, &["nginx", "-t", "-c", TRIAL])?;
        if tried.ok() {
            break;
        }
        let said = String::from_utf8_lossy(&tried.stderr);
        let error = said.lines().find(|l| l.contains("[emerg]")).unwrap_or("");
        let named = |n: &usize| files(*n).iter().any(|f| error.contains(f.as_str()));
        let Some(at) = laid.iter().position(named) else {
            return Ok(None);
        };
        for file in files(laid.remove(at)) {
            remove(host, Path::new(&file))?;
        }
    }
    remove(host, Path::new(TRIAL))?;
    Ok((!laid.is_empty()).then_some(servers))
}

/// Lays the files of one pair, unless nginx would ask for the key's password or no name is left.
fn lay(host: &dyn Host, n: usize, pair: &Pair) -> Result<bool> {
    if pair.key.contains("ENCRYPTED") {
        return Ok(false);
    }
    let certificate = pair.certificate.as_bytes();
    let mut names = read_certificate(host, certificate).map_or(Vec::new(), |(names, _)| names);
    if names.is_empty() {
        names.push(pair.domain.to_ascii_lowercase());
    }
    names.retain(|n| is_domain_name(n.strip_prefix("*.").unwrap_or(n)));
    if names.is_empty() {
        return Ok(false);
    }
    let [settings, crt, key] = files(n);
    let (listen, names) = (listen(host, ""), names.join(" "));
    let server = format!(
        "server {{
{listen}    server_name {names};
    ssl_certificate {crt};
    ssl_certificate_key {key};
    add_header Retry-After 120 always;
    return 503;
}}
"
    );
    for (file, text) in [
        (&crt, certificate),
        (&key, pair.key.as_bytes()),
        (&settings, server.as_bytes()),
    ] {
        write_private(&host.path(Path::new(file)), text)?;
    }
    Ok(true)
}

fn remove(host: &dyn Host, path: &Path) -> Result<bool> {
    let real = host.path(path);
    let gone = match fs::symlink_metadata(&real) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(&real),
        Ok(_) => fs::remove_file(&real),
        Err(e) => Err(e),
    };
    match gone {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(LifecycleError::io(format!("remove {}", path.display()), e)),
    }
}

/// Has xPanel's default site say "later" for each name no site answers.
fn mark(host: &dyn Host) -> Result<()> {
    let file = host.path(Path::new(CONVERTING_FILE));
    if !file.parent().is_some_and(Path::is_dir) {
        return Ok(());
    }
    fs::write(&file, "").map_err(LifecycleError::io_with(format!("write {CONVERTING_FILE}")))
}

/// Leaves the sites to xPanel's settings, which read [`CONVERTING_FILE`] and [`CONVERTING_SITES`]
/// themselves. The nginx that runs answers on until they are laid.
pub fn hand_over(host: &dyn Host) -> Result<()> {
    mark(host)?;
    remove(host, Path::new(PACKAGE_FILE)).map(|_| ())
}

/// Takes away what was laid for HTTPS, the keys with it, and says whether there was anything. An
/// nginx that runs answers with it until it reads its settings again.
pub fn drop_keys(host: &dyn Host) -> Result<bool> {
    // First the file that reads the others: nginx may start at any moment in between.
    let mut gone = false;
    for path in [PACKAGE_FILE, CONVERTING_SITES] {
        gone |= remove(host, Path::new(path))?;
    }
    Ok(gone)
}

fn take_away(host: &dyn Host) -> Result<()> {
    if drop_keys(host)? {
        run(host, &["systemctl", "reload", NGINX])?;
    }
    Ok(())
}

/// The names no site answers are the server's own again.
pub fn unmark(host: &dyn Host) -> Result<()> {
    remove(host, Path::new(CONVERTING_FILE)).map(|_| ())
}

/// Ends the answer "later": the sites are served.
pub fn end(host: &dyn Host) -> Result<()> {
    take_away(host)?;
    unmark(host)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;
    use crate::inplace::model::Output;
    use crate::inplace::panels::fixture::{Fixture, account};

    fn said(status: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn ctx() -> RunCtx {
        RunCtx {
            id: "r".into(),
            snapshot: "/s".into(),
            quarantine: "/q".into(),
            work: "/w".into(),
            dry_run: false,
        }
    }

    /// A server whose nginx runs, with the certificates of bob's stage: a good one, one with
    /// another's key, one with a password on its key and one for a name that is none.
    fn server() -> Fixture {
        let mut fx = Fixture::new();
        fx.answer(
            &["systemctl", "show"],
            "LoadState=loaded\nActiveState=active\nUnitFileState=enabled\n",
        )
        .answer(&["systemctl"], "")
        .answer_with(&["openssl"], |_, pem| {
            let pem = String::from_utf8_lossy(pem.expect("a certificate")).into_owned();
            let names = match pem.as_str() {
                "BAD NAME" => "DNS:bob.example;return",
                "WITHOUT NAMES" => "",
                _ => "DNS:Bob.example, DNS:*.bob.example",
            };
            said(
                0,
                &format!("X509v3 Subject Alternative Name:\n    {names}\n"),
                "",
            )
        });
        let job = json!({
            "plan": "/w/accounts/bob/read/plan.json", "run": "r", "panel": "cpanel",
            "account": "bob", "user": "bob", "uid": 20004, "gid": 20004, "home": "/srv/bob",
            "snapshot": "/s/accounts/bob", "work": "/w/accounts/bob",
        });
        fx.dir("/etc/nginx")
            .file("/w/accounts/bob/job.json", &job.to_string());
        let pair = |domain: &str, certificate: &str, key: &str| json!({ "domain": domain, "fullchainPem": certificate, "privateKeyPem": key });
        let read = json!({ "certificatePairs": [
            pair("bob.example", "CERT", "KEY"),
            pair("other.example", "WITHOUT NAMES", "KEY OF ANOTHER"),
            pair("locked.example", "CERT", "ENCRYPTED KEY"),
            pair("bob.example", "BAD NAME", "KEY"),
        ] });
        fx.file("/w/accounts/bob/read/plan.json", &read.to_string());
        fx
    }

    fn text(fx: &Fixture, path: &str) -> Option<String> {
        fs::read_to_string(fx.path(Path::new(path))).ok()
    }

    #[test]
    fn the_sites_say_later_under_their_own_certificates_and_no_other_does() {
        let mut fx = server();
        let refused = files(1)[2].clone();
        let there = fx.path(Path::new(&refused));
        let why = format!("nginx: [emerg] SSL_CTX_use_PrivateKey(\"{refused}\") failed\n");
        fx.answer_with(&["nginx"], move |_, _| {
            said(i32::from(there.exists()), "", &why)
        });
        answer_https(&fx, &ctx(), &[account("bob")]).expect("laid");
        let site = text(&fx, &files(0)[0]).expect("the site's server");
        assert!(
            site.contains("server_name bob.example *.bob.example;"),
            "{site}"
        );
        assert!(site.contains("add_header Retry-After 120 always;"));
        for n in 1..4 {
            assert!(files(n).iter().all(|f| text(&fx, f).is_none()), "{n}");
        }
        let key = fs::metadata(fx.path(Path::new(&files(0)[2]))).expect("the key");
        let folder = fs::metadata(fx.path(Path::new(CONVERTING_SITES))).expect("the folder");
        assert_eq!(key.permissions().mode() & 0o777, 0o600);
        assert_eq!(folder.permissions().mode() & 0o777, 0o700);
        assert!(text(&fx, PACKAGE_FILE).is_some());
        let last = fx.calls().last().cloned().expect("a call");
        assert_eq!(last, ["systemctl", "reload", NGINX]);

        // A second time nothing changes. xPanel's settings get the sites without the package's
        // lines, and the end leaves no key behind.
        let calls = fx.calls().len();
        answer_https(&fx, &ctx(), &[account("bob")]).expect("laid already");
        hand_over(&fx).expect("handed over");
        assert!(fx.calls()[calls..].iter().all(|c| c[1] == "show"));
        assert!(text(&fx, PACKAGE_FILE).is_none());
        assert!(text(&fx, &files(0)[0]).is_some());
        assert!(text(&fx, CONVERTING_FILE).is_some());
        end(&fx).expect("gone");
        assert!(!fx.path(Path::new(CONVERTING_SITES)).exists());
        assert!(text(&fx, CONVERTING_FILE).is_none());

        // On the way back xPanel's settings read them again, without the package's lines.
        answer_return(&fx, &ctx(), &[account("bob")]).expect("laid again");
        assert!(text(&fx, CONVERTING_FILE).is_some());
        assert!(text(&fx, &files(0)[2]).is_some());
        assert!(text(&fx, &files(1)[2]).is_none() && text(&fx, TRIAL).is_none());
        assert!(text(&fx, PACKAGE_FILE).is_none());
        let last = fx.calls().last().cloned().expect("a call");
        assert_eq!(last, ["systemctl", "reload", NGINX]);
    }

    #[test]
    fn a_return_whose_certificates_nginx_refuses_says_later_by_http_all_the_same() {
        let mut fx = server();
        fx.answer_with(&["nginx"], |_, _| {
            said(1, "", "nginx: [emerg] bind() failed\n")
        });
        answer_return(&fx, &ctx(), &[account("bob")]).expect("without them");
        assert!(text(&fx, CONVERTING_FILE).is_some());
        assert!(!fx.path(Path::new(CONVERTING_SITES)).exists());

        // An nginx that does not run has nobody to answer.
        let mut fx = server();
        let stopped = "LoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\n";
        fx.first(&["systemctl", "show"], said(0, stopped, ""));
        answer_return(&fx, &ctx(), &[account("bob")]).expect("nothing");
        assert!(text(&fx, CONVERTING_FILE).is_none());
    }

    #[test]
    fn settings_nginx_does_not_take_go_again() {
        let mut fx = server();
        fx.answer_with(&["nginx"], |_, _| {
            said(1, "", "nginx: [emerg] bind() failed\n")
        });
        answer_https(&fx, &ctx(), &[account("bob")]).expect("without it");
        assert!(text(&fx, PACKAGE_FILE).is_none());
        assert!(!fx.path(Path::new(CONVERTING_SITES)).exists());
    }
}
