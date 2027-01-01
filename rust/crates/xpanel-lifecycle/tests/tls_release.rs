use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use ed25519_dalek::SigningKey;
use flate2::Compression;
use flate2::write::GzEncoder;
use hmac::{Hmac, KeyInit, Mac};
use nix::unistd::{getgid, getuid};
use pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rand::RngExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tar::{Builder as TarBuilder, EntryType as TarEntryType, Header as TarHeader};
use uuid::Uuid;

use xpanel_lifecycle::release::{
    APACHE_MODULE, DEFAULT_HMAC_KEY_ID, DEFAULT_PUBLISHER_KEY_ID, FILE_RULES, INSTALLER_SCRIPTS,
    LICENSE_FILES, PHP_SOURCE_FILES, PackageReleaseOptions, PreparedFact, REQUIRED_RUST_BINARIES,
    ReleaseManifest, RetentionFacts, RetentionHost, SETUP_FILES, SITE_SENDMAIL, StagingFact,
    TransitionFact, extract_authenticated_release, package_release, place_release,
    plan_release_retention, prune_releases_with_host, verify_release_archive,
};
use xpanel_lifecycle::tls::{
    ManagementAccess, ManagementAccessHosts, ManagementAccessPorts, ManagementTlsConfig,
    ManagementTlsState, detect_nginx_http2_style, render_management_challenge,
    render_management_nginx, run_tls_command,
};
use xpanel_lifecycle::transition::{
    LifecyclePaths, newest_journals, recover, rollback, settle_host_files, upgrade,
    write_writer_barrier,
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
    for bin in REQUIRED_RUST_BINARIES.iter().chain([
        &APACHE_MODULE,
        &SITE_SENDMAIL,
        &FILE_RULES,
        &SETUP_FILES[0],
    ]) {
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

    for rel in LICENSE_FILES {
        write_file(&root.join(rel), rel.as_bytes(), 0o644);
    }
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
    for rel in LICENSE_FILES {
        assert!(dest.join(rel).is_file(), "{rel}");
    }
    let api_mode = fs::metadata(dest.join("rust/bin/xpanel-api"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(api_mode, 0o755);

    // The same release again is found there; another content of the same version changes nothing.
    assert!(!place_release(&verified, &dest, &hmac_key).unwrap());
    let api = dest.join("rust/bin/xpanel-api");
    let (packed, inode) = (fs::read(&api).unwrap(), fs::metadata(&api).unwrap().ino());
    fs::write(&api, b"another program").unwrap();
    let refused = place_release(&verified, &dest, &hmac_key).unwrap_err();
    assert_eq!(refused.code(), "RELEASE_FOLDER_DIFFERS");
    assert!(refused.message().contains("0.1.83"), "{refused}");
    assert!(
        refused.message().ends_with("rust/bin/xpanel-api"),
        "{refused}"
    );
    assert_eq!(fs::read(&api).unwrap(), b"another program");
    fs::write(&api, packed).unwrap();
    assert!(!place_release(&verified, &dest, &hmac_key).unwrap());
    assert_eq!(fs::metadata(&api).unwrap().ino(), inode);
    let elsewhere = tmp.path().join("empty");
    fs::create_dir(&elsewhere).unwrap();
    assert!(place_release(&verified, &elsewhere, &hmac_key).unwrap());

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
    // Each port knows the main name and leads any other one, and plain HTTP, to it.
    let servers: Vec<&str> = conf.split("\nserver {").skip(1).collect();
    for port in [2083, 2087, 2096] {
        let to = format!("307 https://panel.example.com:{port}$request_uri;");
        let [any, main] = servers
            .iter()
            .filter(|s| s.contains(&format!("listen 198.51.100.10:{port} ssl")))
            .collect::<Vec<_>>()[..]
        else {
            panic!("two servers on {port}");
        };
        assert!(any.contains("ssl default_server;\n    server_name _;"));
        assert!(
            any.contains(&format!("location / {{ return {to} }}")),
            "{any}"
        );
        assert!(main.contains("ssl;\n    server_name panel.example.com;"));
        // Only xMail shows pictures of other servers, and only the setup program its own page.
        let pictures = main.contains("img-src 'self' https: data: blob:;");
        assert_eq!(pictures, port == 2096, "{port}");
        assert!(main.contains("location = /setup.html {\n        return 404;"));
        assert!(main.contains(&format!(
            "if ($called != \"panel.example.com:{port}\") {{ return {to} }}"
        )));
        for server in [any, main] {
            assert!(
                server.contains(&format!("error_page 497 ={to}")),
                "{server}"
            );
        }
        assert!(!any.contains("Strict-Transport-Security"));
    }
    // Without a port the name of each panel leads to its own, and so do the paths of the main one.
    for (name, port) in [("", 2083), ("whm.", 2087), ("mail.", 2096)] {
        let server = format!("server_name {name}panel.example.com;");
        let web: Vec<_> = servers
            .iter()
            .filter(|s| s.contains(&server) && s.contains("listen 443"))
            .collect();
        assert_eq!(web.len(), 1, "{server}");
        let to = format!("return 307 https://panel.example.com:{port}$request_uri;");
        assert!(web[0].contains(&to), "{}", web[0]);
        let paths = web[0].matches("location ~ ^/(?:").count();
        assert_eq!(paths, if name.is_empty() { 3 } else { 0 });
    }
    assert!(
        conf.contains(
            "location ~ ^/(?:whm)(?:/|$) { return 307 https://panel.example.com:2087/; }"
        )
    );
    // Whatever nginx answers itself is a page of the panel.
    for server in &servers {
        assert!(
            server.contains("    error_page 400 401 403 404"),
            "{server}"
        );
        assert!(server.contains("    location ^~ /_pages/ {\n        internal;"));
    }
    // nginx takes the pages of the server only where a location names none itself.
    for location in conf
        .split("\n    location ")
        .filter(|l| l.contains("error_page 403 = @gate_proxy;"))
    {
        assert!(
            location.contains("        error_page 400 401 403 404"),
            "{location}"
        );
    }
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
    // A gate that cannot be asked gives nginx's own 500: every page behind it answers with the
    // page for a closed panel, which has a location of its own without the gate.
    assert_eq!(
        conf.matches("auth_request /_xpanel_gate;").count(),
        conf.matches("error_page 500 =503 /_pages/en/$status.html;")
            .count()
    );
    assert!(conf.contains("location ^~ /assets/ {"));
    assert!(conf.contains("location ^~ /fonts/ {"));
    assert!(conf.contains("location /api/ {"));
    assert!(conf.contains("location = /login/handoff {"));
    // What only this server's own web servers ask is closed to a visitor on every panel port.
    let inner = "location ~ ^/api/(?:internal|dav)/ {\n        return 404;\n    }";
    assert_eq!(conf.matches(inner).count(), 3);
    // The gate hears the visitor's address from nginx alone, as every other request does.
    let own = "proxy_set_header X-Forwarded-For $remote_addr;";
    let asks = conf.matches("proxy_set_header X-Forwarded-For").count();
    assert_eq!(conf.matches(own).count(), asks);
    assert_eq!(
        conf.matches("proxy_set_header X-Real-IP $remote_addr;")
            .count(),
        asks
    );
    assert!(conf.contains("location ~ ^/(?:login/temporary|api/account/git/webhook)/ {"));
    // The public unsubscribe page skips the panel gate, reaches the API and leaves no token in
    // the access log.
    let unsubscribe = conf
        .split("location ~ ^/(?:share/|mail/unsubscribe$) {")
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
    // Every document and asset the panel serves itself carries the same set of headers.
    let policies = conf.matches("add_header Content-Security-Policy").count();
    assert!(policies > 0);
    // A page may talk to its own address and to no other host.
    let own = "connect-src 'self' wss://$host:$server_port; ";
    let named = conf.matches(own).count();
    assert!(named > 0);
    assert_eq!(conf.matches("connect-src").count(), named);
    for header in [
        r#"add_header Permissions-Policy "camera=(), geolocation=(), microphone=(), payment=(), usb=()" always;"#,
        r#"add_header Cross-Origin-Opener-Policy "same-origin" always;"#,
        r#"add_header Cross-Origin-Resource-Policy "same-origin" always;"#,
    ] {
        assert_eq!(conf.matches(header).count(), policies, "{header}");
    }
    // Each listener falls back to its own shell; a path with a dot is a file or a 404, and only
    // after the API and the credential links took theirs.
    for shell in [
        "try_files $uri /index.html =404;",
        "try_files $uri /xwhm.html /index.html =404;",
        "try_files $uri /xmail.html /index.html =404;",
    ] {
        assert_eq!(conf.matches(shell).count(), 1, "{shell}");
    }
    // A form of a page goes to its own address, or to the ports of the names it hands a sign-in to.
    let named = format!("'self' https://{}:*", state.config.hostname);
    for (shell, forms) in [
        ("$uri /index.html", named.as_str()),
        ("$uri /xwhm.html", named.as_str()),
        ("$uri /xmail.html", "'self'"),
    ] {
        let mut servers = conf.split("\nserver {");
        let server = servers.find(|s| s.contains(shell)).unwrap();
        let policies = server.split("frame-ancestors 'self'; form-action ").skip(1);
        let said: Vec<_> = policies.map(|p| p.split(';').next().unwrap()).collect();
        assert!(!said.is_empty(), "{shell}");
        assert!(said.iter().all(|p| *p == forms), "{shell}: {said:?}");
    }
    let files = r"location ~ ^/(?!api/).*\. {";
    assert_eq!(conf.matches(files).count(), 3);
    assert!(conf.find("location ~ ^/(?:share/|") < conf.find(files));

    // A panel with a name of its own answers under no other, and nothing tells that name.
    let mut own = state.clone();
    own.access.as_mut().unwrap().hosts.xwhm = Some("admin.example.net".to_string());
    let own = render_management_nginx("/opt/xpanel/current", &own).unwrap();
    let any = own
        .split("\nserver {")
        .find(|s| s.contains(":2087 ssl default_server;"))
        .unwrap();
    assert!(any.contains("location / { return 403; }"), "{any}");
    assert!(!any.contains("admin.example.net"), "{any}");
    assert!(own.contains(r#"if ($called != "admin.example.net:2087") { return 403; }"#));
    assert!(!own.contains("(?:whm)"));

    // xPanel under a name of its own: phpMyAdmin has a port of that name.
    let mut own_xpanel = state.clone();
    own_xpanel.access.as_mut().unwrap().hosts.xpanel = Some("cp.example.net".to_string());
    let own_xpanel = render_management_nginx("/opt/xpanel/current", &own_xpanel).unwrap();
    let forms = "form-action 'self' https://cp.example.net:* https://panel.example.com:*;";
    for shell in ["$uri /index.html", "$uri /xwhm.html"] {
        let mut servers = own_xpanel.split("\nserver {");
        assert!(servers.find(|s| s.contains(shell)).unwrap().contains(forms));
    }

    // The agent's servers for the names of the sites are read from this text.
    let tls = xpanel_os::mail::MailTls {
        cert_file: "/s/fullchain.pem".into(),
        key_file: "/s/privkey.pem".into(),
    };
    let sites = std::collections::BTreeMap::from([("shop.example".to_owned(), tls)]);
    for (conf, ports) in [(&conf, &[2083, 2087, 2096][..]), (&own, &[2083, 2096])] {
        let names = xpanel_os::panel_names::render(conf, &sites).unwrap();
        for port in [2083, 2087, 2096] {
            let line = format!("    listen 198.51.100.10:{port} ssl;\n");
            assert_eq!(names.contains(&line), ports.contains(&port), "{names}");
        }
        assert!(names.contains("https://panel.example.com:$server_port$request_uri"));
        assert!(!xpanel_os::panel_names::left_behind(&names, conf));
    }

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
    for (name, port) in [("", 2083), ("whm.", 2087), ("mail.", 2096)] {
        let server = challenge
            .split("server {")
            .find(|s| s.contains(&format!("server_name {name}panel.example.com;")))
            .unwrap();
        assert!(server.contains(&format!(
            "307 https://panel.example.com:{port}$request_uri;"
        )));
    }

    // Plan CLI subcommand validation
    let planned = run_tls_command(&[
        "plan".to_string(),
        "--management-hostname=panel.example.com".to_string(),
        "--management-address=198.51.100.10".to_string(),
        "--accept-acme-terms".to_string(),
        "--json".to_string(),
    ])
    .expect("tls plan succeeds");
    assert_eq!(planned["ok"], Value::Bool(true));
    assert_eq!(
        planned["origins"]["XPANEL_WHM_PUBLIC_ORIGIN"],
        Value::String("https://panel.example.com:2087".to_string())
    );

    assert!(
        run_tls_command(&[
            "plan".to_string(),
            "--management-hostname=panel.example.com".to_string(),
            "--management-address=127.0.0.1".to_string(),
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
                database: Some("pre-0.1.83-a.db".to_string()),
            },
            TransitionFact {
                id: Uuid::new_v4().to_string(),
                phase: "publishing".to_string(),
                selected: None,
                previous: "0.1.83".to_string(),
                target: "0.1.84".to_string(),
                database: Some("pre-0.1.84-b.db".to_string()),
            },
            TransitionFact {
                id: Uuid::new_v4().to_string(),
                phase: "published".to_string(),
                selected: Some("previous".to_string()),
                previous: "0.1.82".to_string(),
                target: "0.1.86".to_string(),
                database: Some("pre-0.1.86-c.db".to_string()),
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
        databases: ["83-a", "84-b", "86-c", "70-d"]
            .map(|v| format!("pre-0.1.{v}.db"))
            .to_vec(),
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
        // The copies the running release and an update under way go back to.
        "pre-0.1.83-a.db",
        "pre-0.1.84-b.db",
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
    assert!(remove_names.contains(&"pre-0.1.86-c.db"));
    assert!(remove_names.contains(&"pre-0.1.70-d.db"));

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
        "var/lib/xpanel-lifecycle/backups",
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
            db_backup_path: "/var/lib/xpanel-lifecycle/backups/pre-0.1.83-a.db".to_owned(),
            db_backup_sha256: "c".repeat(64),
            recovery: None,
            error: None,
            created_at: "2026-12-18T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-18T00:00:00.000Z".to_owned(),
        })
        .unwrap()
        .as_bytes(),
        0o600,
    );

    let copies = r.join("var/lib/xpanel-lifecycle/backups");
    for name in ["pre-0.1.83-a.db", "pre-0.1.82-b.db", "kept-by-hand.db"] {
        write_file(&copies.join(name), b"db", 0o600);
    }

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
    assert!(copies.join("pre-0.1.83-a.db").exists());
    assert!(copies.join("kept-by-hand.db").exists());
    assert!(!copies.join("pre-0.1.82-b.db").exists());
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

#[test]
fn a_release_without_one_of_the_license_files_is_refused() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let tmp = TempDir::new("xpanel-release-license");
    let (hmac_key, _, _) = make_keys(&tmp.path().join("keys"));
    for (at, missing) in LICENSE_FILES.iter().enumerate() {
        assert!(repository.join(missing).is_file(), "{missing}");
        let src = tmp.path().join(format!("src-{at}"));
        populate_clean_rust_source(&src);
        fs::remove_file(src.join(missing)).expect("take the file away");
        let refused = package_release(&PackageReleaseOptions {
            source_root: src,
            output_dir: tmp.path().join(format!("out-{at}")),
            version: "0.1.83".to_string(),
            hmac_key_file: hmac_key.clone(),
            hmac_key_id: DEFAULT_HMAC_KEY_ID.to_string(),
            ed25519_key_file: None,
            ed25519_key_id: None,
            allow_dirty: true,
        })
        .expect_err(missing);
        assert_eq!(refused.code(), "LICENSE_FILE_MISSING");
    }
}

#[test]
fn the_release_carries_everything_the_build_of_php_5_4_reads() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/php-source");
    let mut found: Vec<String> = fs::read_dir(folder)
        .expect("read the folder of the build")
        .map(|entry| {
            format!(
                "scripts/php-source/{}",
                entry.unwrap().file_name().display()
            )
        })
        .filter(|path| !INSTALLER_SCRIPTS.contains(&path.as_str()))
        .collect();
    found.sort();
    assert_eq!(found, PHP_SOURCE_FILES);
}

/// A server under `root` that runs the first of `versions` and holds all of them, its management
/// pages served from the running release.
fn server_with_releases(root: &Path, versions: &[&str]) -> LifecyclePaths {
    let paths = LifecyclePaths {
        opt_root: root.join("opt/xpanel"),
        lifecycle_root: root.join("var/lib/xpanel-lifecycle"),
        control_db: root.join("var/lib/xpanel/control.db"),
        state_dir: root.join("var/lib/xpanel/state"),
        runtime_dir: root.join("run/xpanel"),
        lifecycle_runtime_dir: root.join("run/xpanel-lifecycle"),
        etc_dir: root.join("etc/xpanel"),
        systemd_dir: root.join("etc/systemd/system"),
        nginx_conf_dir: root.join("etc/nginx/conf.d"),
        nginx_mgmt_dir: root.join("etc/nginx/xpanel-management"),
        sieve_exec_dir: root.join("usr/local/sbin/xpanel-sieve-execute"),
        host_task_bin: root.join("usr/local/sbin/xpanel-host-task"),
        usr_local_bin: root.join("usr/local/bin"),
        os_release_path: root.join("etc/os-release"),
        execute_host_commands: false,
    };
    let src = root.join("src");
    populate_clean_rust_source(&src);
    let (hmac_key, ed_priv, keys_file) = make_keys(&paths.etc_dir);
    for version in versions {
        let receipt = package_release(&PackageReleaseOptions {
            source_root: src.clone(),
            output_dir: root.join("out"),
            version: (*version).to_owned(),
            hmac_key_file: hmac_key.clone(),
            hmac_key_id: DEFAULT_HMAC_KEY_ID.to_string(),
            ed25519_key_file: Some(ed_priv.clone()),
            ed25519_key_id: Some(DEFAULT_PUBLISHER_KEY_ID.to_string()),
            allow_dirty: true,
        })
        .unwrap();
        let verified = verify_release_archive(
            &receipt.archive_path,
            &receipt.manifest_path,
            &hmac_key,
            &keys_file,
            None,
        )
        .unwrap();
        extract_authenticated_release(&verified, &paths.releases_dir().join(version)).unwrap();
    }
    let running = versions[0];
    let release_root = paths.releases_dir().join(running);
    std::os::unix::fs::symlink(&release_root, paths.current_link()).unwrap();
    for dir in [
        &paths.state_dir,
        &paths.nginx_conf_dir,
        &paths.usr_local_bin,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    xpanel_db::Db::open_pre_migration(&paths.control_db)
        .unwrap()
        .migrate()
        .unwrap();

    let config = json!({
        "schemaVersion": 1,
        "hostname": "panel.example.com",
        "addresses": ["198.51.100.10"],
        "acceptAcmeTerms": true,
    });
    write_file(
        &paths.management_tls_path(),
        config.to_string().as_bytes(),
        0o600,
    );
    let pages = render_management_nginx(
        paths.current_link().to_str().unwrap(),
        &ManagementTlsState {
            config: serde_json::from_value(config).unwrap(),
            access: None,
            certificate_generation: "a".repeat(64),
            http2: NginxHttp2Style::Directive,
            spa_listeners: vec!["xpanel".into(), "xwhm".into(), "xmail".into()],
        },
    )
    .unwrap();
    write_file(&management_site(&paths), pages.as_bytes(), 0o644);

    let runtime = json!({ "mode": "rust-native", "target": "linux-x64", "version": running });
    let digests = json!({
        "version": running,
        "releaseRoot": release_root,
        "archivePath": "",
        "archiveSha256": "a".repeat(64),
        "manifestSha256": "b".repeat(64),
    });
    let with = |more: Value| {
        let mut all = digests.as_object().unwrap().clone();
        all.extend(more.as_object().unwrap().clone());
        Value::Object(all)
    };
    let now = "2026-12-25T00:00:00.000Z";
    for (path, receipt) in [
        (
            paths.bootstrap_path(),
            with(
                json!({ "schemaVersion": 2, "status": "active", "controlDbSchemaVersion": 1,
                         "runtime": runtime, "createdAt": now }),
            ),
        ),
        (
            paths.installation_path(),
            json!({ "schemaVersion": 2, "product": "xpanel", "status": "active",
                    "officialReference": null, "lastLifecycleReference": null, "createdAt": now,
                    "source": with(json!({ "root": "/opt/xpanel", "controlDbSchemaVersion": 1 })),
                    "runtime": runtime, "writerProtocol": "lifecycle-admission-v1",
                    "units": [], "files": [] }),
        ),
        (
            paths.coordinator_path(),
            json!({ "schemaVersion": 2, "product": "xpanel", "unit": "xpanel-lifecycle.service",
                    "createdAt": now, "runtime": runtime, "helper": digests, "files": [] }),
        ),
        (
            paths.head_path(),
            json!({ "schemaVersion": 2, "issuerId": Uuid::new_v4(), "sequence": 1,
                    "phase": "retired", "operationId": Uuid::new_v4(), "reference": null,
                    "kind": "install", "requestFingerprint": "c".repeat(64), "updatedAt": now }),
        ),
    ] {
        write_file(&path, receipt.to_string().as_bytes(), 0o600);
    }
    for key in [paths.launcher_key_path(), paths.launcher_pub_path()] {
        write_file(&key, b"key", 0o600);
    }
    paths
}

/// Makes an installed release one that knows only `names`, its inventory signed again.
fn know_only(paths: &LifecyclePaths, version: &str, names: &str) {
    let root = paths.releases_dir().join(version);
    let path = root.join("release-manifest.json");
    let mut manifest: ReleaseManifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut files = manifest.files.iter_mut();
    let list = files.find(|f| f.path == "rust/state-keys.txt").unwrap();
    fs::write(root.join(&list.path), names).unwrap();
    let bytes = names.len() as u64;
    manifest.total_unpacked_bytes = manifest.total_unpacked_bytes - list.bytes + bytes;
    list.bytes = bytes;
    list.sha256 = hex::encode(Sha256::digest(names));
    // What is signed is the manifest without its last two fields.
    let whole = serde_json::to_string(&manifest).unwrap();
    let core = format!("{}}}", whole.split_once(r#","payloadSha256":"#).unwrap().0);
    let key = fs::read(paths.release_hmac_key_path()).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
    mac.update(core.as_bytes());
    manifest.signature.mac = hex::encode(mac.finalize().into_bytes());
    manifest.payload_sha256 = hex::encode(Sha256::digest(&core));
    manifest.signature.payload_sha256 = manifest.payload_sha256.clone();
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
}

fn management_site(paths: &LifecyclePaths) -> PathBuf {
    paths.nginx_conf_dir.join("xpanel-management.conf")
}

/// Every record that names the running release agrees on `version`, and the pages are served from
/// the link to it.
fn assert_runs(paths: &LifecyclePaths, version: &str) {
    let root = paths.releases_dir().join(version);
    assert_eq!(fs::read_link(paths.current_link()).unwrap(), root);
    let pages = fs::read_to_string(management_site(paths)).unwrap();
    let served = format!("root {}/apps/ui/dist;", paths.current_link().display());
    assert!(pages.contains(&served), "{served} is served");
    let receipt =
        |path: PathBuf| -> Value { serde_json::from_slice(&fs::read(path).unwrap()).unwrap() };
    assert_eq!(receipt(paths.bootstrap_path())["version"], version);
    assert_eq!(
        receipt(paths.installation_path())["source"]["version"],
        version
    );
    assert_eq!(
        receipt(paths.coordinator_path())["helper"]["version"],
        version
    );
    assert!(!paths.barrier_path().exists());
}

#[test]
fn a_rollback_serves_the_pages_of_the_release_it_returns_to() {
    let tmp = TempDir::new("xpanel-release-rollback");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    let domain = "accounts/alice/domains/example.test.json";
    write_file(
        &paths.state_dir.join(domain),
        br#"{"name":"example.test","wildcardDocRoot":"any"}"#,
        0o640,
    );
    write_file(
        &paths
            .state_dir
            .join("accounts/alice/databases/mariadb/my-shop.json"),
        br#"{"name":"my-shop"}"#,
        0o600,
    );
    // Both releases know the setting and take the name: each carries the list of what it knows.
    let plan = rollback(&paths, "0.1.9", false).unwrap();
    assert_eq!(plan.details["settingsDropped"], json!([]));
    assert_runs(&paths, "0.1.10");

    let done = rollback(&paths, "0.1.9", true).unwrap();
    assert_eq!(done.code, "ROLLBACK_COMMITTED");
    assert_runs(&paths, "0.1.9");
    upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();
    assert_runs(&paths, "0.1.10");
}

/// The renewal of a release that wants an email address in the certificate settings goes on after a
/// return to it, and the newer release still reads them.
#[test]
fn a_rollback_puts_the_email_back_for_a_release_that_wants_one() {
    let tmp = TempDir::new("xpanel-release-rollback-email");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    let file = paths.management_tls_path();
    let save = |settings: &Value| write_file(&file, settings.to_string().as_bytes(), 0o600);
    let settings = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
    let there_and_back = || {
        rollback(&paths, "0.1.9", true).unwrap();
        let left = settings();
        upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();
        assert_runs(&paths, "0.1.10");
        left
    };
    let saved = settings();
    assert_eq!(
        there_and_back(),
        saved,
        "both releases read them as they are"
    );

    let known: String = xpanel_state::state_keys::STATE_KEYS
        .lines()
        .filter(|line| !line.starts_with("value:certificate-without-email"))
        .map(|line| format!("{line}\n"))
        .collect();
    know_only(&paths, "0.1.9", &known);
    // That release takes no address under a top domain in punycode.
    for (hostname, address) in [
        ("panel.example.com", "root@panel.example.com"),
        ("panel.example.xn--p1ai", "root@localhost.localdomain"),
    ] {
        let mut wanted = saved.clone();
        wanted["hostname"] = json!(hostname);
        save(&wanted);
        wanted["acmeEmail"] = json!(address);
        assert_eq!(there_and_back(), wanted);
    }
    // One it saved itself stays as it is.
    let mut own = saved;
    own["acmeEmail"] = json!("ops@example.com");
    save(&own);
    assert_eq!(there_and_back(), own);
}

/// The API of a release that wants three names does not start with one, and its own site has three.
#[test]
fn a_rollback_gives_the_panels_their_three_names_back_for_a_release_that_wants_them() {
    let tmp = TempDir::new("xpanel-release-rollback-names");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    let env = paths.etc_dir.join("api.env");
    write_file(&env, b"XPANEL_HOST=127.0.0.1\n", 0o640);
    assert!(settle_host_files(&paths).unwrap(), "the API starts again");
    let hosts = || {
        let saved = fs::read_to_string(&env).unwrap();
        assert!(saved.starts_with("XPANEL_HOST=127.0.0.1\n"));
        let origins = saved.lines().filter_map(|l| l.split_once("=https://"));
        let site = fs::read_to_string(management_site(&paths)).unwrap();
        let hosts: Vec<String> = origins.map(|(_, address)| address.to_owned()).collect();
        for address in &hosts {
            assert!(
                site.contains(&format!("if ($called != \"{address}\")")),
                "{address}"
            );
        }
        hosts
    };
    let one = [
        "panel.example.com:2083",
        "panel.example.com:2087",
        "panel.example.com:2096",
    ];
    assert_eq!(hosts(), one);

    let known: String = xpanel_state::state_keys::STATE_KEYS
        .lines()
        .filter(|line| !line.starts_with("value:panels-on-one-name"))
        .map(|line| format!("{line}\n"))
        .collect();
    know_only(&paths, "0.1.9", &known);
    rollback(&paths, "0.1.9", true).unwrap();
    assert_eq!(
        hosts(),
        [
            "panel.example.com:2083",
            "whm.panel.example.com:2087",
            "mail.panel.example.com:2096"
        ]
    );
    upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();
    assert_eq!(hosts(), one);
}

/// A release without levels refuses a record that has one: it gets the numbers of the level, and a
/// rollback that fails leaves the record as it was.
#[test]
fn a_rollback_writes_the_flood_limits_out_for_a_release_without_levels() {
    let tmp = TempDir::new("xpanel-release-rollback-flood");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    let file = paths.state_dir.join("server/sec-flood.json");
    let limits = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
    let saved = json!({ "version": 1, "updatedAt": "2026-12-30T00:00:00.000Z", "policy": {
        "enabled": true, "networkReviewed": true, "adaptive": true, "level": "strict",
        "pingPerSecond": 7, "blockMinutes": 5,
        "udpPacketsPerSecond": null, "webRequestsPerSecond": null, "webRequestBurst": null,
        "connectionsPerAddress": null, "newConnectionsPerSecond": null,
        "newConnectionsBurst": null, "webConnectionsPerAddress": null,
    } });
    write_file(&file, saved.to_string().as_bytes(), 0o600);
    rollback(&paths, "0.1.9", true).unwrap();
    assert_eq!(limits(), saved, "both releases read it as it is");
    upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();

    let known: String = xpanel_state::state_keys::STATE_KEYS
        .lines()
        .filter(|line| !line.starts_with("server/sec-flood.json:level"))
        .map(|line| format!("{line}\n"))
        .collect();
    know_only(&paths, "0.1.9", &known);
    let plan = rollback(&paths, "0.1.9", false).unwrap();
    assert_eq!(plan.details["settingsDropped"][0]["setting"], "level");

    // The step after the limits fails.
    let tls = paths.management_tls_path();
    let settings = fs::read(&tls).unwrap();
    write_file(&tls, b"{", 0o600);
    rollback(&paths, "0.1.9", true).unwrap_err();
    assert_runs(&paths, "0.1.10");
    assert_eq!(limits(), saved);

    write_file(&tls, &settings, 0o600);
    rollback(&paths, "0.1.9", true).unwrap();
    assert_runs(&paths, "0.1.9");
    let mut older = saved;
    older["policy"] = json!({
        "enabled": true, "networkReviewed": true, "adaptive": true, "pingPerSecond": 7,
        "udpPacketsPerSecond": 60, "webRequestsPerSecond": 20, "webRequestBurst": 40,
        "connectionsPerAddress": 120, "newConnectionsPerSecond": 30, "newConnectionsBurst": 60,
        "webConnectionsPerAddress": 50,
    });
    assert_eq!(limits(), older);

    // Limits that never had a level stay as that release saved them.
    upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();
    older["policy"]["pingPerSecond"] = Value::Null;
    write_file(&file, older.to_string().as_bytes(), 0o600);
    rollback(&paths, "0.1.9", true).unwrap();
    assert_eq!(limits(), older);
}

/// Up to 0.1.283 a release reads no branding without the switch that hid the credit line.
#[test]
fn a_rollback_puts_the_credit_switch_back_for_a_release_that_must_find_it() {
    let tmp = TempDir::new("xpanel-release-rollback-branding");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    let file = paths.state_dir.join("server/panel/branding.json");
    let there_and_back = || {
        rollback(&paths, "0.1.9", true).unwrap();
        upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();
    };
    there_and_back();
    assert!(!file.exists(), "a server without branding gets none");

    let saved = json!({ "version": 1, "companyName": "Olive Hosting", "defaultTheme": "dark" });
    write_file(&file, saved.to_string().as_bytes(), 0o600);
    let branding = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
    there_and_back();
    assert_eq!(branding(), saved, "both releases read it as it is");

    let known = format!("{}hidePoweredBy\n", xpanel_state::state_keys::STATE_KEYS);
    know_only(&paths, "0.1.9", &known);
    there_and_back();
    let mut older = saved;
    older["hidePoweredBy"] = json!(false);
    assert_eq!(branding(), older);

    older["hidePoweredBy"] = json!(true);
    write_file(&file, older.to_string().as_bytes(), 0o600);
    there_and_back();
    assert_eq!(branding(), older, "what that release saved stays");
}

#[test]
fn a_rollback_that_fails_leaves_the_release_that_ran() {
    let tmp = TempDir::new("xpanel-release-rollback-fails");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    // Two old records for one new path stop the move of the state layout, after the services did.
    let old = paths.state_dir.join("extended");
    write_file(&old.join("resolvers.json"), b"{}", 0o640);
    write_file(&old.join("server/resolvers.json"), b"{}", 0o640);
    let err = rollback(&paths, "0.1.9", true).unwrap_err();
    assert_eq!(err.code(), "UPGRADE_STATE_LAYOUT_FAILED", "{err}");
    assert_runs(&paths, "0.1.10");
    fs::remove_dir_all(&old).unwrap();
    rollback(&paths, "0.1.9", true).unwrap();
    assert_runs(&paths, "0.1.9");
}

#[test]
fn the_journals_tell_how_each_change_ended_and_why_one_was_undone() {
    let tmp = TempDir::new("xpanel-release-journals");
    let paths = server_with_releases(tmp.path(), &["0.1.9", "0.1.10"]);
    let told = || -> Vec<(String, Option<String>)> {
        newest_journals(&paths, 10)
            .into_iter()
            .map(|j| {
                assert_eq!(j.phase, "published");
                (j.selected.unwrap(), j.error)
            })
            .collect()
    };
    assert!(told().is_empty());

    let tls = paths.management_tls_path();
    let settings = fs::read(&tls).unwrap();
    write_file(&tls, b"{", 0o600);
    let failed = upgrade(&paths, None, Some("0.1.10"), None, true).unwrap_err();
    assert_runs(&paths, "0.1.9");
    let undone = ("previous".to_owned(), Some(failed.reason()));
    assert_eq!(told(), std::slice::from_ref(&undone));

    write_file(&tls, &settings, 0o600);
    let done = upgrade(&paths, None, Some("0.1.10"), None, true).unwrap();
    assert_eq!(told(), [("target".to_owned(), None), undone.clone()]);
    assert_eq!(newest_journals(&paths, 1).len(), 1);

    // The same change as a power cut leaves it: under its barrier, before the head was written.
    let id = done.details["operationId"].as_str().unwrap();
    let file = paths.transitions_dir().join(format!("{id}.json"));
    let mut journal: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    journal["phase"] = json!("publishing");
    write_file(&file, journal.to_string().as_bytes(), 0o600);
    write_file(
        &paths.head_path(),
        journal["recovery"]["head"].to_string().as_bytes(),
        0o600,
    );
    write_writer_barrier(&paths, id, None, "upgrade", &"d".repeat(64), 2).unwrap();
    recover(&paths, true).unwrap();
    assert_runs(&paths, "0.1.9");
    let cut = ("previous".to_owned(), Some("interrupted by restart".into()));
    assert_eq!(told(), [cut, undone]);
}

#[test]
fn a_panel_site_is_brought_up_to_date_and_never_made_from_the_settings_alone() {
    let tmp = TempDir::new("xpanel-release-site");
    let paths = server_with_releases(tmp.path(), &["0.1.10"]);
    let site = management_site(&paths);
    let made = fs::read_to_string(&site).unwrap();
    write_file(&site, format!("{made}# older\n").as_bytes(), 0o644);
    settle_host_files(&paths).unwrap();
    assert_eq!(fs::read_to_string(&site).unwrap(), made);

    // The settings of another server, brought back here, name its address and its files.
    fs::remove_file(&site).unwrap();
    settle_host_files(&paths).unwrap();
    assert!(!site.exists());
}

#[test]
fn an_update_never_leads_to_an_older_release() {
    let tmp = TempDir::new("xpanel-release-older");
    let paths = server_with_releases(tmp.path(), &["0.1.10", "0.1.9"]);
    for apply in [false, true] {
        let err = upgrade(&paths, None, Some("0.1.9"), None, apply).unwrap_err();
        assert_eq!(err.code(), "UPGRADE_OLDER_RELEASE");
        assert!(err.to_string().contains("rollback-release"), "{err}");
    }
    assert_runs(&paths, "0.1.10");
}
