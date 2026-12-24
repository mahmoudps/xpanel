use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ed25519_dalek::SigningKey;
use flate2::Compression;
use flate2::write::GzEncoder;
use nix::unistd::{getgid, getuid};
use pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rand::RngExt;
use serde_json::{Value, json};
use tar::{Builder as TarBuilder, EntryType as TarEntryType, Header as TarHeader};
use uuid::Uuid;

use xpanel_lifecycle::release::{
    APACHE_MODULE, DEFAULT_HMAC_KEY_ID, DEFAULT_PUBLISHER_KEY_ID, INSTALLER_SCRIPTS,
    PackageReleaseOptions, PreparedFact, REQUIRED_RUST_BINARIES, RetentionFacts, RetentionHost,
    SETUP_FILES, StagingFact, TransitionFact, extract_authenticated_release, package_release,
    plan_release_retention, prune_releases_with_host, verify_release_archive,
};
use xpanel_lifecycle::tls::{
    ManagementAccess, ManagementAccessHosts, ManagementAccessPorts, ManagementTlsConfig,
    ManagementTlsState, detect_nginx_http2_style, render_management_challenge,
    render_management_nginx, run_tls_command,
};
use xpanel_os::NginxHttp2Style;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_file(path: &Path, bytes: &[u8], mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, bytes).expect("write test file");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod test file");
}

fn make_keys(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let hmac_path = dir.join("release-hmac.key");
    write_file(
        &hmac_path,
        b"0123456789abcdef0123456789abcdef0123456789abcdef",
        0o600,
    );

    let mut seed = [0u8; 32];
    rand::rng().fill(&mut seed);
    let sk = SigningKey::from_bytes(&seed);
    let vk = sk.verifying_key();
    let priv_pem = sk.to_pkcs8_pem(LineEnding::LF).expect("encode privkey pem");
    let pub_pem = vk
        .to_public_key_pem(LineEnding::LF)
        .expect("encode pubkey pem");

    let ed_priv_path = dir.join("publisher-ed25519.pem");
    write_file(&ed_priv_path, priv_pem.as_bytes(), 0o600);

    let keys_path = dir.join("release-keys.json");
    let keys_doc = json!({
        "schemaVersion": 1,
        "keys": [{
            "keyId": DEFAULT_PUBLISHER_KEY_ID,
            "algorithm": "ed25519",
            "publicKey": pub_pem,
        }]
    });
    write_file(
        &keys_path,
        serde_json::to_string_pretty(&keys_doc).unwrap().as_bytes(),
        0o644,
    );

    (hmac_path, ed_priv_path, keys_path)
}

fn populate_clean_rust_source(root: &Path) {
    let elf_stub = b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00rust-bin-stub";
    for bin in REQUIRED_RUST_BINARIES
        .iter()
        .chain([&APACHE_MODULE, &SETUP_FILES[0]])
    {
        write_file(&root.join(bin), elf_stub, 0o755);
    }
    write_file(
        &root.join(SETUP_FILES[1]),
        b"<!doctype html><title>Install xPanel</title>\n",
        0o644,
    );

    write_file(
        &root.join("apps/ui/dist/index.html"),
        b"<!doctype html><html><body><div id=\"root\"></div></body></html>\n",
        0o644,
    );
    write_file(
        &root.join("apps/ui/dist/assets/index-abc123.js"),
        b"console.log('xpanel-ui');\n",
        0o644,
    );
    write_file(
        &root.join("apps/ui/dist/assets/style-abc123.css"),
        b"body{margin:0;}\n",
        0o644,
    );
    write_file(
        &root.join("apps/ui/dist/fonts/plex/IBMPlexSans-Regular.woff2"),
        b"wOF2fontstub",
        0o644,
    );

    write_file(
        &root.join("deploy/systemd/xpanel-agent.service"),
        b"[Unit]\nDescription=xPanel Agent\n\n[Service]\nType=simple\nUser=root\nGroup=xpanel-agent\nSupplementaryGroups=xpanel\nRuntimeDirectory=xpanel\nRuntimeDirectoryMode=0750\nRuntimeDirectoryPreserve=no\nEnvironment=XPANEL_ENV=production\nEnvironment=MALLOC_ARENA_MAX=2\nExecStart=/opt/xpanel/current/rust/bin/xpanel-agent\nUMask=0007\n",
        0o644,
    );
    write_file(
        &root.join("deploy/systemd/xpanel-api.service"),
        b"[Unit]\nDescription=xPanel API\n\n[Service]\nType=simple\nUser=xpanel\nGroup=xpanel\nSupplementaryGroups=xpanel-agent\nEnvironment=XPANEL_ENV=production\nEnvironment=MALLOC_ARENA_MAX=2\nExecStart=/opt/xpanel/current/rust/bin/xpanel-api\nUMask=0007\nNoNewPrivileges=yes\n",
        0o644,
    );
    write_file(
        &root.join("deploy/systemd/xpanel-lifecycle.service"),
        b"[Unit]\nDescription=xPanel native lifecycle coordinator\nRequires=xpanel-lifecycle.socket\n\n[Service]\nType=simple\nUser=root\nGroup=root\nEnvironment=XPANEL_ENV=production\nExecStart=/opt/xpanel/current/rust/bin/xpanel-lifecycle\nRuntimeDirectory=xpanel-lifecycle\nRuntimeDirectoryMode=0700\nRuntimeDirectoryPreserve=yes\nUMask=0077\n",
        0o644,
    );
    write_file(
        &root.join("deploy/systemd/xpanel-lifecycle.socket"),
        b"[Unit]\nDescription=xPanel native lifecycle coordinator socket\n\n[Socket]\nListenStream=/run/xpanel-lifecycle/upgrade.sock\nSocketUser=root\nSocketGroup=root\nSocketMode=0600\nDirectoryMode=0700\nAccept=no\nService=xpanel-lifecycle.service\n\n[Install]\nWantedBy=sockets.target\n",
        0o644,
    );
    write_file(
        &root.join("deploy/systemd/xpanel-maintenance.timer"),
        b"[Unit]\nDescription=xPanel maintenance timer\n\n[Timer]\nOnCalendar=daily\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n",
        0o644,
    );
    write_file(
        &root.join("deploy/systemd/xpanel-accounts.slice"),
        b"[Unit]\nDescription=xPanel accounts cgroup slice\n\n[Slice]\nCPUAccounting=yes\nMemoryAccounting=yes\n",
        0o644,
    );

    for (name, sql) in xpanel_db::EMBEDDED_MIGRATION_SQLS {
        write_file(
            &root.join("rust/crates/xpanel-db/src/migrations").join(name),
            sql.as_bytes(),
            0o644,
        );
    }
}

#[test]
fn package_verify_and_extract_rust_native_release() {
    let tmp = TempDir::new("xpanel-release-test");
    let src = tmp.path().join("src");
    let out = tmp.path().join("out");
    let keys_dir = tmp.path().join("keys");
    let dest = tmp.path().join("extracted");

    populate_clean_rust_source(&src);
    let (hmac_key, ed_priv, keys_file) = make_keys(&keys_dir);

    let receipt = package_release(&PackageReleaseOptions {
        source_root: src,
        output_dir: out,
        version: "0.1.83".to_string(),
        hmac_key_file: hmac_key.clone(),
        hmac_key_id: DEFAULT_HMAC_KEY_ID.to_string(),
        ed25519_key_file: Some(ed_priv),
        ed25519_key_id: Some(DEFAULT_PUBLISHER_KEY_ID.to_string()),
        allow_dirty: true,
    })
    .expect("package_release succeeds");

    assert_eq!(receipt.version, "0.1.83");
    assert_eq!(receipt.schema_version, 2);
    assert_eq!(receipt.runtime.execution_mode, "rust-native");
    assert_eq!(receipt.runtime.target, "linux-x64");
    assert!(receipt.archive_path.is_file());
    assert!(receipt.manifest_path.is_file());

    let verified = verify_release_archive(
        &receipt.archive_path,
        &receipt.manifest_path,
        &hmac_key,
        &keys_file,
        Some(&receipt.archive_sha256),
    )
    .expect("verify_release_archive succeeds");

    assert_eq!(verified.manifest.schema_version, 2);
    let embedded = xpanel_db::embedded_migrations().unwrap();
    assert_eq!(
        verified.manifest.control_db_schema_version as usize,
        xpanel_db::latest_schema_version(&embedded)
    );
    assert_eq!(verified.manifest.runtime.execution_mode, "rust-native");
    let socket_unit = verified
        .manifest
        .systemd_units
        .iter()
        .find(|u| u.name == "xpanel-lifecycle.socket")
        .expect("xpanel-lifecycle.socket metadata recorded");
    assert!(socket_unit.exec_start.is_empty());
    let lifecycle_unit = verified
        .manifest
        .systemd_units
        .iter()
        .find(|u| u.name == "xpanel-lifecycle.service")
        .expect("xpanel-lifecycle.service metadata recorded");
    assert_eq!(
        lifecycle_unit.exec_start,
        "/opt/xpanel/current/rust/bin/xpanel-lifecycle"
    );

    extract_authenticated_release(&verified, &dest).expect("extract succeeds");
    assert!(dest.join("rust/bin/xpanel-api").is_file());
    assert!(dest.join("apps/ui/dist/index.html").is_file());
    assert!(dest.join("release-manifest.json").is_file());
    let api_mode = fs::metadata(dest.join("rust/bin/xpanel-api"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(api_mode, 0o755);

    let paths = xpanel_lifecycle::transition::LifecyclePaths {
        etc_dir: keys_dir,
        execute_host_commands: false,
        ..Default::default()
    };
    let artifact = xpanel_lifecycle::transition::ArtifactInput {
        path: receipt.archive_path.clone(),
        expected_archive_sha256: receipt.archive_sha256.clone(),
        signing_key_path: hmac_key.clone(),
        key_id: DEFAULT_HMAC_KEY_ID.to_string(),
    };
    let verify = || xpanel_lifecycle::transition::verify_install_source(&paths, &artifact, &dest);
    verify().expect("signed extracted tree matches embedded migrations");
    let tool = dest.join("rust/bin/xpanel-mcp");
    let original = fs::read(&tool).unwrap();
    write_file(&tool, &original, 0o644);
    assert!(verify().is_err());
    write_file(&tool, &vec![0; original.len()], 0o755);
    assert!(verify().is_err());
    write_file(&tool, &original, 0o755);
    let extra = dest.join("rust/bin/.unexpected");
    write_file(&extra, b"extra", 0o644);
    assert!(verify().is_err());
    fs::remove_file(extra).unwrap();
    fs::remove_file(&tool).unwrap();
    assert!(verify().is_err());
    std::os::unix::fs::symlink(dest.join("rust/bin/xpanel-api"), &tool).unwrap();
    assert!(verify().is_err());

    // Wrong expected SHA-256 fails closed.
    let bad_sha = "f".repeat(64);
    assert!(
        verify_release_archive(
            &receipt.archive_path,
            &receipt.manifest_path,
            &hmac_key,
            &keys_file,
            Some(&bad_sha),
        )
        .is_err()
    );

    // Wrong HMAC key fails closed.
    let wrong_hmac = tmp.path().join("wrong-hmac.key");
    write_file(
        &wrong_hmac,
        b"wrong-key-wrong-key-wrong-key-wrong-key!",
        0o600,
    );
    assert!(
        verify_release_archive(
            &receipt.archive_path,
            &receipt.manifest_path,
            &wrong_hmac,
            &keys_file,
            None,
        )
        .is_err()
    );
}

type RawTarEntry<'a> = (&'a str, TarEntryType, u32, &'a [u8], Option<&'a str>);

fn build_raw_tar_gz(path: &Path, entries: &[RawTarEntry<'_>]) {
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = TarBuilder::new(enc);
    for (name, ty, mode, body, link) in entries {
        let mut header = TarHeader::new_gnu();
        header.set_entry_type(*ty);
        header.set_mode(*mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("root").unwrap();
        header.set_groupname("root").unwrap();
        header.set_size(if *ty == TarEntryType::Regular {
            body.len() as u64
        } else {
            0
        });
        if let Some(target) = link {
            builder.append_link(&mut header, *name, *target).unwrap();
        } else {
            // Write raw header path bytes directly so traversal paths like `../x` can be tested.
            let name_bytes = name.as_bytes();
            let raw_hdr = header.as_mut_bytes();
            let copy_len = name_bytes.len().min(100);
            raw_hdr[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
            header.set_cksum();
            let data: &[u8] = if *ty == TarEntryType::Regular {
                body
            } else {
                &[]
            };
            builder.append(&header, data).unwrap();
        }
    }
    let enc = builder.into_inner().unwrap();
    let gz = enc.finish().unwrap();
    let mut f = fs::File::create(path).unwrap();
    f.write_all(&gz).unwrap();
}

#[test]
fn rejects_forbidden_js_ts_node_modules_and_traversal_in_archives() {
    let tmp = TempDir::new("xpanel-reject-test");
    let keys_dir = tmp.path().join("keys");
    let (hmac_key, _, keys_file) = make_keys(&keys_dir);

    let dummy_manifest = tmp.path().join("dummy.manifest.json");
    write_file(
        &dummy_manifest,
        serde_json::to_string(&json!({
            "version": "0.1.83",
            "schemaVersion": 2,
            "sha256": "0".repeat(64),
            "bytes": 1,
            "keyId": DEFAULT_PUBLISHER_KEY_ID,
            "signature": "0".repeat(128),
        }))
        .unwrap()
        .as_bytes(),
        0o644,
    );

    let forbidden_cases: Vec<RawTarEntry<'_>> = vec![
        (
            "apps/api/src/main.ts",
            TarEntryType::Regular,
            0o644,
            b"export {}",
            None,
        ),
        (
            "scripts/helper.mjs",
            TarEntryType::Regular,
            0o644,
            b"export {}",
            None,
        ),
        (
            "foo.js",
            TarEntryType::Regular,
            0o644,
            b"console.log(1)",
            None,
        ),
        (
            "helpers/account-files/main.c",
            TarEntryType::Regular,
            0o644,
            b"int main(){}",
            None,
        ),
        (
            "node_modules/pkg/index.txt",
            TarEntryType::Regular,
            0o644,
            b"x",
            None,
        ),
        (
            ".node-version",
            TarEntryType::Regular,
            0o644,
            b"26.12.1\n",
            None,
        ),
        (
            "../etc/passwd",
            TarEntryType::Regular,
            0o644,
            b"root:x:0:0",
            None,
        ),
        (
            "apps/ui/dist/link",
            TarEntryType::Symlink,
            0o777,
            b"",
            Some("/etc/passwd"),
        ),
        (
            "apps/ui/dist/writable.html",
            TarEntryType::Regular,
            0o664,
            b"hi",
            None,
        ),
        (
            "rust/bin/setuid-bin",
            TarEntryType::Regular,
            0o4755,
            b"\x7fELF",
            None,
        ),
    ];

    for (idx, case) in forbidden_cases.iter().enumerate() {
        let arc_path = tmp.path().join(format!("bad-{idx}.tar.gz"));
        build_raw_tar_gz(&arc_path, &[*case]);
        let res = verify_release_archive(&arc_path, &dummy_manifest, &hmac_key, &keys_file, None);
        assert!(
            res.is_err(),
            "expected archive case {} ({}) to be rejected",
            idx,
            case.0
        );
    }
}

#[test]
fn nginx_http2_detection_and_management_rendering() {
    assert_eq!(
        detect_nginx_http2_style("nginx version: nginx/1.24.0 (Ubuntu)\n"),
        Some(NginxHttp2Style::Listen)
    );
    assert_eq!(
        detect_nginx_http2_style("nginx version: nginx/1.25.0\n"),
        Some(NginxHttp2Style::Listen)
    );
    assert_eq!(
        detect_nginx_http2_style("nginx version: nginx/1.25.1\n"),
        Some(NginxHttp2Style::Directive)
    );
    assert_eq!(
        detect_nginx_http2_style(
            "nginx version: nginx/1.26.2\nconfigure arguments: --with-http_v2_module\n"
        ),
        Some(NginxHttp2Style::Directive)
    );
    assert_eq!(detect_nginx_http2_style("not nginx"), None);

    let state = ManagementTlsState {
        config: ManagementTlsConfig {
            schema_version: 1,
            hostname: "panel.example.com".to_string(),
            addresses: vec!["198.51.100.10".to_string()],
            acme_email: "ops@example.com".to_string(),
            accept_acme_terms: true,
        },
        access: Some(ManagementAccess {
            ports: ManagementAccessPorts {
                xpanel: 2083,
                xwhm: 2087,
                xmail: 2096,
            },
            hosts: ManagementAccessHosts {
                xpanel: None,
                xwhm: None,
                xmail: None,
            },
        }),
        certificate_generation: "a".repeat(64),
        http2: NginxHttp2Style::Directive,
        spa_listeners: vec!["xpanel".into(), "xwhm".into(), "xmail".into()],
    };

    let conf =
        render_management_nginx("/opt/xpanel/current", &state).expect("render directive nginx");
    assert!(conf.contains("root /opt/xpanel/current/apps/ui/dist;"));
    assert!(conf.contains("listen 443 ssl;\n    http2 on;"));
    assert!(conf.contains("listen 198.51.100.10:2083 ssl;"));
    assert!(conf.contains("listen 198.51.100.10:2087 ssl;"));
    assert!(conf.contains("listen 198.51.100.10:2096 ssl;"));
    // Each panel port keeps its own body limit, so the http block's, the largest upload to a site,
    // never stops a panel upload.
    for block in conf
        .split("\nserver {")
        .filter(|b| b.contains("location /api/"))
    {
        let own = block
            .find("\n    client_max_body_size 128m;")
            .expect("its own body limit");
        assert!(
            own < block.find("location").unwrap(),
            "for the whole server"
        );
    }
    assert_eq!(conf.matches("client_max_body_size").count(), 3);
    assert!(conf.contains("location = /_xpanel_gate {"));
    assert!(conf.contains("auth_request /_xpanel_gate;"));
    assert!(conf.contains("error_page 403 = @gate_proxy;"));
    assert!(conf.contains("location @gate_proxy {"));
    assert!(conf.contains("location ^~ /assets/ {"));
    assert!(conf.contains("location ^~ /fonts/ {"));
    assert!(conf.contains("location /api/ {"));
    assert!(conf.contains("location = /login/handoff {"));
    assert!(conf.contains("location ~ ^/(?:share|login/temporary|api/account/git/webhook)/ {"));
    // The public unsubscribe page skips the panel gate, reaches the API and leaves no token in
    // the access log.
    let unsubscribe = conf
        .split("location = /mail/unsubscribe {")
        .nth(1)
        .and_then(|rest| rest.split("\n    }").next())
        .expect("the unsubscribe location");
    assert!(unsubscribe.contains("auth_request off;"), "{unsubscribe}");
    assert!(unsubscribe.contains("access_log off;"), "{unsubscribe}");
    assert!(
        unsubscribe.contains("proxy_pass http://127.0.0.1:12083;"),
        "{unsubscribe}"
    );
    assert!(conf.contains("location = /nic/update {"));
    assert!(conf.contains("location ^~ /hook/ {"));
    assert!(conf.contains("location ^~ /branding/ {"));
    assert!(conf.contains("Content-Security-Policy"));
    // Each listener falls back to its own shell; a path with a dot is a file or a 404, and only
    // after the API and the credential links took theirs.
    for shell in [
        "try_files $uri /index.html =404;",
        "try_files $uri /xwhm.html /index.html =404;",
        "try_files $uri /xmail.html /index.html =404;",
    ] {
        assert_eq!(conf.matches(shell).count(), 1, "{shell}");
    }
    let files = r"location ~ ^/(?!api/).*\. {";
    assert_eq!(conf.matches(files).count(), 3);
    assert!(conf.find("location ~ ^/(?:share|") < conf.find(files));

    let listen_http2 = ManagementTlsState {
        http2: NginxHttp2Style::Listen,
        ..state.clone()
    };
    let listen_conf =
        render_management_nginx("/opt/xpanel/current", &listen_http2).expect("render listen nginx");
    assert!(listen_conf.contains("listen 443 ssl http2;"));
    assert!(!listen_conf.contains("http2 on;"));

    let challenge = render_management_challenge(&state).expect("render challenge");
    assert!(challenge.contains(r#"location ~ "^/\.well-known/acme-challenge/"#));
    assert!(challenge.contains("whm.panel.example.com:2087"));
    assert!(challenge.contains("mail.panel.example.com:2096"));

    // Plan CLI subcommand validation
    let planned = run_tls_command(&[
        "plan".to_string(),
        "--management-hostname=panel.example.com".to_string(),
        "--management-address=198.51.100.10".to_string(),
        "--acme-email=ops@example.com".to_string(),
        "--accept-acme-terms".to_string(),
        "--json".to_string(),
    ])
    .expect("tls plan succeeds");
    assert_eq!(planned["ok"], Value::Bool(true));
    assert_eq!(
        planned["origins"]["XPANEL_WHM_PUBLIC_ORIGIN"],
        Value::String("https://whm.panel.example.com:2087".to_string())
    );

    assert!(
        run_tls_command(&[
            "plan".to_string(),
            "--management-hostname=panel.example.com".to_string(),
            "--management-address=127.0.0.1".to_string(),
            "--acme-email=ops@example.com".to_string(),
            "--accept-acme-terms".to_string(),
        ])
        .is_err()
    );
}

#[test]
fn release_retention_keep_set_and_host_pruning() {
    let now_ms = 2_000_000_000_000i64;
    let facts = RetentionFacts {
        current: "0.1.83".to_string(),
        transitions: vec![
            TransitionFact {
                id: Uuid::new_v4().to_string(),
                phase: "published".to_string(),
                selected: Some("target".to_string()),
                previous: "0.1.82".to_string(),
                target: "0.1.83".to_string(),
            },
            TransitionFact {
                id: Uuid::new_v4().to_string(),
                phase: "publishing".to_string(),
                selected: None,
                previous: "0.1.83".to_string(),
                target: "0.1.84".to_string(),
            },
            TransitionFact {
                id: Uuid::new_v4().to_string(),
                phase: "published".to_string(),
                selected: Some("previous".to_string()),
                previous: "0.1.82".to_string(),
                target: "0.1.86".to_string(),
            },
        ],
        helper: Some("0.1.81".to_string()),
        prepared: vec![PreparedFact {
            name: "a".repeat(64),
            version: "0.1.85".to_string(),
            complete: true,
            marker: false,
        }],
        units: vec!["0.1.80".to_string()],
        processes: vec!["0.1.78".to_string()],
        releases: vec![
            "0.1.77".to_string(),
            "0.1.78".to_string(),
            "0.1.80".to_string(),
            "0.1.81".to_string(),
            "0.1.82".to_string(),
            "0.1.83".to_string(),
            "0.1.84".to_string(),
            "0.1.85".to_string(),
            "0.1.86".to_string(),
            "0.2.0".to_string(),
        ],
        staging: vec![
            StagingFact {
                name: "recent-stage".to_string(),
                changed_ms: now_ms - 60_000,
            },
            StagingFact {
                name: "stale-stage".to_string(),
                changed_ms: now_ms - 3_600_000,
            },
        ],
        now_ms,
    };

    let plan = plan_release_retention(&facts);
    let kept_names: Vec<&str> = plan.kept.iter().map(|k| k.name.as_str()).collect();
    for expected in [
        "0.2.0",
        "0.1.85",
        "0.1.84",
        "0.1.83",
        "0.1.82",
        "0.1.81",
        "0.1.80",
        "0.1.78",
        "recent-stage",
    ] {
        assert!(
            kept_names.contains(&expected),
            "expected {expected} to be kept"
        );
    }
    assert!(!kept_names.contains(&"0.1.77"));
    let remove_names: Vec<&str> = plan.remove.iter().map(|r| r.name.as_str()).collect();
    assert!(remove_names.contains(&"0.1.77"));
    // A newer release the host already left is not a staged one.
    assert!(remove_names.contains(&"0.1.86"));
    assert!(remove_names.contains(&"stale-stage"));

    // Test end-to-end host pruning on a temp host fixture.
    let tmp = TempDir::new("xpanel-prune-host");
    let r = tmp.path();
    for dir in [
        "opt/xpanel/releases/0.1.77",
        "opt/xpanel/releases/0.1.82",
        "opt/xpanel/releases/0.1.83",
        "var/lib/xpanel-lifecycle/installation-transitions",
        "var/lib/xpanel-lifecycle/prepared",
        "var/lib/xpanel-lifecycle/release-retention",
        "etc/systemd/system",
        "run/systemd/system",
        "run/systemd/transient",
    ] {
        fs::create_dir_all(r.join(dir)).unwrap();
        fs::set_permissions(r.join(dir), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::set_permissions(r.join("opt"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(r.join("opt/xpanel"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(
        r.join("opt/xpanel/releases"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::set_permissions(r.join("var"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(r.join("var/lib"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(
        r.join("var/lib/xpanel-lifecycle"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    write_file(&r.join("opt/xpanel/releases/0.1.77/marker"), b"old", 0o644);
    write_file(&r.join("opt/xpanel/releases/0.1.82/marker"), b"prev", 0o644);
    write_file(&r.join("opt/xpanel/releases/0.1.83/marker"), b"cur", 0o644);

    std::os::unix::fs::symlink(
        r.join("opt/xpanel/releases/0.1.83"),
        r.join("opt/xpanel/current"),
    )
    .unwrap();

    write_file(
        &r.join("var/lib/xpanel-lifecycle/HEAD"),
        serde_json::to_string(&json!({ "schemaVersion": 2, "phase": "idle" }))
            .unwrap()
            .as_bytes(),
        0o600,
    );
    write_file(
        &r.join("var/lib/xpanel-lifecycle/installation.json"),
        serde_json::to_string(&json!({ "status": "active", "source": { "version": "0.1.83" } }))
            .unwrap()
            .as_bytes(),
        0o600,
    );
    write_file(
        &r.join("var/lib/xpanel-lifecycle/bootstrap.json"),
        serde_json::to_string(&json!({
            "version": "0.1.83",
            "releaseRoot": "/opt/xpanel/releases/0.1.83"
        }))
        .unwrap()
        .as_bytes(),
        0o600,
    );
    let tx_id = Uuid::new_v4().to_string();
    write_file(
        &r.join(format!(
            "var/lib/xpanel-lifecycle/installation-transitions/{tx_id}.json"
        )),
        // The record as the upgrade writes it.
        serde_json::to_string(&xpanel_lifecycle::transition::TransitionJournal {
            schema_version: 2,
            kind: "xpanel-installation-transition".to_owned(),
            operation_id: tx_id.clone(),
            phase: "published".to_owned(),
            selected: Some("target".to_owned()),
            previous_version: "0.1.82".to_owned(),
            previous_target: "/opt/xpanel/releases/0.1.82".to_owned(),
            target_version: "0.1.83".to_owned(),
            target_root: "/opt/xpanel/releases/0.1.83".to_owned(),
            target_archive_sha256: "a".repeat(64),
            target_manifest_sha256: "b".repeat(64),
            db_backup_path: "/var/lib/xpanel-lifecycle/backups/control.db".to_owned(),
            db_backup_sha256: "c".repeat(64),
            recovery: None,
            created_at: "2026-12-18T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-18T00:00:00.000Z".to_owned(),
        })
        .unwrap()
        .as_bytes(),
        0o600,
    );

    let host = RetentionHost {
        root: r.to_path_buf(),
        uid: getuid().as_raw(),
        gid: getgid().as_raw(),
        now_ms,
        process_releases: Some(Vec::new()),
        mounts: Some(Vec::new()),
    };

    let dry = prune_releases_with_host(&host, true, "operator").expect("dry-run prune");
    assert_eq!(
        dry["code"],
        Value::String("RELEASE_RETENTION_PLANNED".to_string())
    );
    assert!(r.join("opt/xpanel/releases/0.1.77").exists());

    // A request in the API or agent holds the writer lock shared: the prune waits for it.
    let lock_file = fs::File::create(r.join("var/lib/xpanel-lifecycle/writer.lock")).unwrap();
    let reader = nix::fcntl::Flock::lock(lock_file, nix::fcntl::FlockArg::LockShared).unwrap();
    let release_reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(reader);
    });
    let applied = prune_releases_with_host(&host, false, "operator").expect("apply prune");
    release_reader.join().unwrap();
    assert_eq!(
        applied["code"],
        Value::String("RELEASE_RETENTION_PRUNED".to_string())
    );
    assert!(!r.join("opt/xpanel/releases/0.1.77").exists());
    assert!(r.join("opt/xpanel/releases/0.1.82").exists());
    assert!(r.join("opt/xpanel/releases/0.1.83").exists());
}

#[test]
fn systemd_unit_contract_validates_service_socket_timer_and_slice() {
    let cases: &[(&str, &str, &[u8])] = &[
        (
            "deploy/systemd/xpanel-lifecycle.socket",
            "socket missing [Socket] header",
            b"[Unit]\nDescription=bad socket\n",
        ),
        (
            "deploy/systemd/xpanel-lifecycle.socket",
            "socket with NODE_ENV=",
            b"[Socket]\nEnvironment=NODE_ENV=production\nListenStream=/run/x.sock\n",
        ),
        (
            "deploy/systemd/xpanel-maintenance.timer",
            "timer with /apps/ path",
            b"[Timer]\nOnCalendar=daily\nDescription=/apps/api\n",
        ),
        (
            "deploy/systemd/xpanel-accounts.slice",
            "slice with ExecStartPre chown",
            b"[Slice]\nExecStartPre=/bin/chown root /tmp/x\n",
        ),
        (
            "deploy/systemd/xpanel-custom.service",
            "service targeting outside rust/bin",
            b"[Service]\nExecStart=/usr/bin/python3 /opt/xpanel/tool.py\n",
        ),
        (
            "deploy/systemd/xpanel-lifecycle.service",
            "lifecycle service violating umask",
            b"[Service]\nUser=root\nGroup=root\nExecStart=/opt/xpanel/current/rust/bin/xpanel-lifecycle\nRuntimeDirectory=xpanel-lifecycle\nRuntimeDirectoryMode=0700\nRuntimeDirectoryPreserve=yes\nUMask=0022\n",
        ),
    ];

    for (idx, (unit_rel, label, body)) in cases.iter().enumerate() {
        let tmp = TempDir::new(&format!("xpanel-unit-reject-{idx}"));
        let src = tmp.path().join("src");
        let out = tmp.path().join("out");
        let keys_dir = tmp.path().join("keys");
        populate_clean_rust_source(&src);
        let (hmac_key, ed_priv, _) = make_keys(&keys_dir);
        write_file(&src.join(unit_rel), body, 0o644);

        let res = package_release(&PackageReleaseOptions {
            source_root: src,
            output_dir: out,
            version: "0.1.83".to_string(),
            hmac_key_file: hmac_key,
            hmac_key_id: DEFAULT_HMAC_KEY_ID.to_string(),
            ed25519_key_file: Some(ed_priv),
            ed25519_key_id: Some(DEFAULT_PUBLISHER_KEY_ID.to_string()),
            allow_dirty: true,
        });
        assert!(res.is_err(), "expected rejection for case: {label}");
    }
}

#[test]
fn the_release_carries_every_script_the_installer_sources_or_runs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    // Every scripts/<name>.sh named by a packaged script, whether sourced from $SCRIPT_DIR or run from the release.
    for packaged in INSTALLER_SCRIPTS {
        let text = fs::read_to_string(root.join(packaged)).expect("read a packaged script");
        for (at, _) in text.match_indices(".sh") {
            let start = text[..at]
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .map_or(0, |i| i + 1);
            let name = &text[start..at];
            let before = &text[..start];
            if name.is_empty()
                || !(before.ends_with("scripts/") || before.ends_with("$SCRIPT_DIR/"))
            {
                continue;
            }
            let path = format!("scripts/{name}.sh");
            assert!(
                INSTALLER_SCRIPTS.contains(&path.as_str()),
                "{packaged} names {path}, which the release does not carry"
            );
        }
    }
}
