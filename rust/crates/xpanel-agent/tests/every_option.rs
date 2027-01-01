//! What the configuration of a server with every option set holds. `scripts/real-programs.sh` gives
//! the same configuration to the programs of each supported system.

mod full_server;

use std::sync::LazyLock;

use full_server::{ALIASES, Server, alias_name};
use xpanel_agent::reconciler::CompiledGeneration;
use xpanel_os::account_config;
use xpanel_os::os_release::{classify_release, parse_os_release, supported_os_matrix};
use xpanel_os::{SupportedOs, SupportedOsId};

fn system(id: SupportedOsId, version: &str) -> SupportedOs {
    let id = serde_json::to_string(&id).unwrap();
    let release = parse_os_release(&format!("ID={id}\nVERSION_ID={version}\n")).unwrap();
    classify_release(&release).unwrap()
}

static FULL: LazyLock<CompiledGeneration> =
    LazyLock::new(|| Server::with_php("8.3").compile(&system(SupportedOsId::Debian, "13")));

fn file(path: &str) -> &'static str {
    let mut files = FULL.files.iter();
    let file = files.find(|f| f.path == path);
    &file
        .unwrap_or_else(|| panic!("{path} is not rendered"))
        .content
}

/// What nginx reads into one buffer: a word, a quoted text or a comment.
fn nginx_pieces(conf: &str) -> Vec<&str> {
    let bytes = conf.as_bytes();
    let mut pieces = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        match bytes[at] {
            b if b.is_ascii_whitespace() || b";{}".contains(&b) => {
                at += 1;
                continue;
            }
            b'#' => at += conf[at..].find('\n').unwrap_or(conf.len() - at),
            quote @ (b'"' | b'\'') => {
                at += 1;
                while bytes[at] != quote {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
            }
            _ => {
                while !bytes[at].is_ascii_whitespace() && bytes[at] != b';' {
                    at += 1;
                }
            }
        }
        pieces.push(&conf[start..at]);
    }
    pieces
}

#[test]
fn the_longest_text_of_every_option_fits_what_nginx_reads() {
    assert_eq!(alias_name(0).len(), 249);
    assert_eq!(FULL.part_failures, Default::default());
    let sites = file(&account_config::nginx_site("alice"));
    let mut longest: Vec<&str> = nginx_pieces(sites);
    longest.sort_by_key(|piece| std::cmp::Reverse(piece.len()));
    // Each option is in the file at its full length.
    for (what, text) in [
        ("the stopped page", "&#38;".repeat(600)),
        ("a header of a proxy", "\\\"".repeat(512)),
        ("a redirect", "'".repeat(2000)),
        ("the last alias", alias_name(ALIASES - 1)),
        ("an extension of a deny rule", format!("{:0>16}", 15)),
        ("a response header", "'".repeat(1024)),
        ("a cache path", "\\\\.".repeat(252)),
    ] {
        assert!(sites.contains(&text), "{what} is not in the site file");
    }
    // nginx refuses its whole configuration for one piece of 4096 bytes.
    let (length, start) = (longest[0].len(), &longest[0][..200]);
    assert!(length < 4096, "{length} bytes: {start}");
}

/// Options of a site and of the server, each with the line its value gives on Debian.
#[test]
fn every_option_is_in_the_configuration_it_is_saved_for() {
    let sites = account_config::nginx_site("alice");
    let sites = sites.as_str();
    let site = account_config::part_dir("alice", account_config::Part::Apache);
    let site = format!("{site}/site-alice.example.com.conf");
    let nginx = "/etc/nginx/nginx.conf";
    let apache = "/etc/apache2/sites-enabled/000-xpanel-base.conf";
    let last = "/etc/apache2/sites-enabled/zzz-xpanel-post-vhost.conf";
    let kernel = xpanel_os::host_tuning::SYSCTL_PATH;
    let id = xpanel_os::web::site_zone_id("alice.example.com");
    let of_site = format!("limit_conn xps_s_{id} 65535;");
    let of_visitor = format!("limit_conn xps_i_{id} 65535;");
    let deny = format!("if ($uri ~* \"^/{:0>3}", 19);
    let header = format!("add_header X{:0>63} \"'", 31);
    let hidden = format!("proxy_hide_header X{:0>63};", 31);
    let uncached = format!("if ($uri ~ \"^/{:0>3}", 63);
    let options: &[(&str, &str, &str)] = &[
        (
            "openBasedir",
            &site,
            "PHP_ADMIN_VALUE \"open_basedir=/home/alice/public_html:",
        ),
        ("siteConnections", sites, &of_site),
        ("ipConnections", sites, &of_visitor),
        ("rateKbPerConnection", sites, "limit_rate 10485760k;"),
        ("denyRules", sites, &deny),
        ("customHeaders", sites, &header),
        ("customHeaders of the program", sites, &hidden),
        ("cacheBypassPaths", sites, &uncached),
        (
            "cacheBypassPaths in the cache",
            sites,
            "$upstream_http_set_cookie $xpanel_nocache_path;",
        ),
        ("stoppedMessage", sites, "return 503 "),
        ("redirect", sites, "return 302 "),
        ("redirect with keepPath", sites, "return 301 "),
        ("clientMaxBodyMb", nginx, "client_max_body_size 321m;"),
        ("tlsProtocols", nginx, "ssl_protocols TLSv1.3;"),
        ("tlsCiphers", nginx, "ssl_ciphers HIGH:!aNULL:!SHA1;"),
        ("gzip", nginx, "gzip_comp_level 3;"),
        ("nginxHttp", nginx, "large_client_header_buffers 4 16k;"),
        ("workerConnections", nginx, "worker_connections 4096;"),
        ("apachePreMain", apache, "ListenBacklog 1024"),
        ("apachePreVhost", apache, "FileETag None"),
        ("apachePostVhost", last, "TraceEnable Off"),
        ("timeoutSec", apache, "Timeout 77\n"),
        ("rlimitMemMb", apache, "RLimitMEM 4294967296\n"),
        ("rlimitCpuSec", apache, "RLimitCPU 240\n"),
        (
            "directoryIndex",
            apache,
            "DirectoryIndex start.php start.html\n",
        ),
        ("somaxconn", kernel, "net.core.somaxconn = 2048"),
    ];
    for (option, path, line) in options {
        assert!(
            file(path).contains(line),
            "{option}: {line} is not in {path}"
        );
    }
    // One access log each: the site without visitor details, and one with them.
    for (site, format) in [("quiet", "xpanel_usage"), ("wild", "xpanel_metrics")] {
        let log = format!("{site}.example.com");
        let mut lines = file(sites)
            .lines()
            .filter(|l| l.contains("access_log ") && l.contains(&log));
        let log = lines.next().unwrap();
        assert!(log.ends_with(&format!(" {format};")), "{log}");
    }
}

#[test]
fn the_mail_tools_of_an_account_reach_the_mail_programs() {
    let devices = file("/etc/dovecot/xpanel/app-passwords.passwd");
    assert!(
        devices.contains("\ninfo@alice.example.com/f62dc90f"),
        "{devices}"
    );
    let boxes = file("/etc/dovecot/xpanel/domains/alice.example.com.passwd");
    let line = |login: &str| boxes.lines().find(|l| l.starts_with(login)).unwrap();
    assert!(line("info@").starts_with("info@alice.example.com:*LOCKED*:"));
    assert!(line("info@").contains("userdb_namespace+=share1,share2 "));
    assert!(line("team@").contains("{SHA512-CRYPT}") && !line("team@").contains("share1"));
    let mut rules = FULL.files.iter();
    let rules = rules.find(|f| f.path.starts_with("/etc/dovecot/xpanel/shares/"));
    let rules = &rules.expect("the rules of info").content;
    assert!(
        rules.contains("\"Shared.team") && rules.contains(".Contracts\" anyone lr\n"),
        "{rules}"
    );
    let senders = file("/etc/postfix/xpanel/sender_logins");
    let of = |login: &str| senders.lines().find(|l| l.starts_with(login)).unwrap();
    assert!(
        of("team@").ends_with(",info@alice.example.com"),
        "{senders}"
    );
    assert!(!of("boss@").contains("info@"), "{senders}");

    // The footer comes before the signature, and only over mail that leaves.
    let footers: serde_json::Value =
        serde_json::from_str(file("/etc/postfix/xpanel/footers.json")).unwrap();
    assert_eq!(
        footers["alice.example.com"],
        "Alice <Ltd> & Sons\nشركة أليس"
    );
    let (main, master) = (file("/etc/postfix/main.cf"), file("/etc/postfix/master.cf"));
    let order = "local:xpanel/footers.sock,local:opendkim/opendkim.sock";
    let packed = |text: &str| text.replace(", ", ",").replace(' ', "");
    assert!(packed(master).contains(order), "{master}");
    let arriving = main
        .lines()
        .find(|l| l.starts_with("smtpd_milters"))
        .unwrap();
    assert!(!arriving.contains("footers"), "{arriving}");
    for service in ["footers", "tls"] {
        let socket = file(&format!("/etc/systemd/system/xpanel-mail-{service}.socket"));
        assert!(socket.contains("SocketMode=0660"), "{socket}");
    }
    // Postfix asks the socket systemd holds, and nothing of the agent has to run for that.
    assert!(
        main.contains("socketmap:unix:xpanel/mail-tls.sock:mta-sts"),
        "{main}"
    );

    let sites = file(&account_config::nginx_site("alice"));
    // No certificate here covers the policy's own name, so its site is not served.
    assert!(!sites.contains("mta-sts.alice.example.com"), "{sites}");
}

/// A message saved before the limit takes the site files of its own account only.
#[test]
fn a_saved_message_nginx_cannot_read_is_one_accounts_failure() {
    let server = Server::with_php("8.3");
    server.write_stopped_message(&"&".repeat(1000));
    let compiled = server.compile(&system(SupportedOsId::Debian, "13"));
    let failed: Vec<_> = compiled.part_failures.into_list().collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].username, "alice");
    let paths: Vec<_> = compiled.files.iter().map(|f| f.path.as_str()).collect();
    assert!(!paths.contains(&account_config::nginx_site("alice").as_str()));
    assert!(paths.contains(&account_config::nginx_site("bob").as_str()));
}

#[test]
fn every_supported_system_renders_every_option() {
    let server = Server::with_php("8.3");
    for os in supported_os_matrix() {
        for version in &os.versions {
            let compiled = server.compile(&system(os.id, version));
            assert_eq!(
                compiled.part_failures,
                Default::default(),
                "{} {version}",
                os.name
            );
        }
    }
}
