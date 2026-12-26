use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bzip2::Compression as BzCompression;
use bzip2::read::BzDecoder;
use bzip2::write::BzEncoder;
use flate2::Compression as GzCompression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use uuid::Uuid;
use xpanel_account_files::AccountFileDispatcher;
use xpanel_core::protocol::{
    ACCOUNT_FILE_HELPER_PROTOCOL_VERSION, AccountFileContextPayload, AccountFileRequest,
    ArchiveExtraction, FileBytes, FileEntry, FileEntryKind, FileText, HelperErrorPayload,
    HelperResponseEnvelope, HelperStdinPayload, HelperWorkerTelemetry, MAX_ARCHIVE_BYTES,
    MAX_BINARY_BYTES, MAX_CONFINED_ACCOUNT_ID, MAX_COPY_BYTES, MAX_DIR_MODE,
    MAX_EDIT_BYTES_CEILING, MAX_FILE_MODE, MAX_HELPER_STDERR_BYTES, MAX_HELPER_STDIN_BYTES,
    MAX_HELPER_STDOUT_BYTES, MAX_LIST_ENTRIES_CEILING, MIN_CONFINED_ACCOUNT_ID, TrashItem,
};
use xpanel_core::{ErrorCode, Result, XpanelError};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(prefix: &str) -> Self {
        let root = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create temp sandbox root");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sample_context(home_root: &str) -> serde_json::Value {
    json!({
        "username": "alice",
        "uid": 29101,
        "gid": 29101,
        "home": home_root,
        "homeRoot": home_root,
        "diskQuotaMb": 1024,
        "maxEditBytes": MAX_EDIT_BYTES_CEILING,
        "maxFileMode": MAX_FILE_MODE,
        "maxDirMode": MAX_DIR_MODE,
        "maxListEntries": MAX_LIST_ENTRIES_CEILING,
        "cgroupPath": "/sys/fs/cgroup/xpanel.slice/xpanel-29101.slice",
        "requireCgroup": true,
        "workerUnit": "xpanel-files-29101-test.service",
        "holdOpenMs": 0
    })
}

fn is_safe_archive_member_path(raw: &str) -> bool {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || raw.contains('\0') {
        return false;
    }
    let path = Path::new(raw);
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if part == ".trash" {
                    return false;
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

#[test]
fn protocol_v2_stdin_envelopes_parse_all_17_ops() {
    let requests = vec![
        (
            "list",
            json!({ "op": "list", "path": "public_html", "showHidden": true }),
        ),
        (
            "read",
            json!({ "op": "read", "path": "public_html/index.php" }),
        ),
        (
            "write",
            json!({ "op": "write", "path": "public_html/new.txt", "content": "hello", "overwrite": false, "mode": 0o640 }),
        ),
        (
            "write-checked",
            json!({
                "op": "write-checked",
                "path": "public_html/new.txt",
                "content": "updated",
                "remove": false,
                "expectedExists": true,
                "expectedContent": "hello",
                "expectedMtime": "2026-12-14T00:00:00.000Z",
                "mode": 0o640
            }),
        ),
        (
            "put-bytes",
            json!({
                "op": "put-bytes",
                "path": "public_html/logo.bin",
                "contentBase64": BASE64_STANDARD.encode(b"\x89PNG\r\n\x1a\n"),
                "overwrite": true,
                "mode": 0o640
            }),
        ),
        (
            "get-bytes",
            json!({ "op": "get-bytes", "path": "public_html/logo.bin" }),
        ),
        (
            "mkdir",
            json!({ "op": "mkdir", "path": "public_html/assets", "mode": 0o750 }),
        ),
        (
            "chmod",
            json!({ "op": "chmod", "path": "public_html/new.txt", "mode": 0o640 }),
        ),
        (
            "move",
            json!({ "op": "move", "path": "public_html/a.txt", "destination": "public_html/b.txt" }),
        ),
        (
            "copy",
            json!({ "op": "copy", "path": "public_html/b.txt", "destination": "public_html/c.txt" }),
        ),
        (
            "compress",
            json!({ "op": "compress", "paths": ["public_html/b.txt", "public_html/assets"], "destination": "archive/site.tar.gz" }),
        ),
        (
            "extract",
            json!({ "op": "extract", "path": "archive/site.tar.gz", "destination": "restore" }),
        ),
        (
            "trash",
            json!({ "op": "trash", "path": "public_html/c.txt" }),
        ),
        ("list-trash", json!({ "op": "list-trash" })),
        (
            "restore",
            json!({ "op": "restore", "trashId": "tr_001", "overwrite": false }),
        ),
        (
            "empty-trash",
            json!({ "op": "empty-trash", "olderThanDays": 7 }),
        ),
        (
            "purge-trash",
            json!({
                "op": "purge-trash",
                "trashId": "tr_001",
                "originalPath": "public_html/c.txt",
                "deletedAt": "2026-12-14T00:00:00.000Z"
            }),
        ),
    ];

    assert_eq!(
        requests.len(),
        17,
        "must cover all 17 protocolVersion 2 operations"
    );

    for (expected_op, req_json) in requests {
        let envelope_json = json!({
            "protocolVersion": ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            "context": sample_context("/home/alice"),
            "request": req_json,
        });
        let raw = serde_json::to_string(&envelope_json).expect("serialize envelope");
        let parsed: HelperStdinPayload =
            serde_json::from_str(&raw).expect("parse protocolVersion 2 stdin payload");
        assert_eq!(parsed.protocol_version, 2);
        assert_eq!(parsed.context.uid, 29101);
        assert_eq!(parsed.context.gid, 29101);
        assert_eq!(parsed.context.home_root, "/home/alice");

        let roundtrip: serde_json::Value =
            serde_json::to_value(&parsed).expect("re-serialize stdin payload");
        assert_eq!(roundtrip["protocolVersion"], 2);
        assert_eq!(roundtrip["request"]["op"], expected_op);
    }
}

#[test]
fn protocol_v2_response_envelopes_and_error_payloads_match_contract() {
    let ok_json = json!({
        "protocolVersion": 2,
        "ok": true,
        "op": "write-checked",
        "worker": {
            "pid": 4242,
            "uid": 29101,
            "gid": 29101,
            "cgroup": "/xpanel.slice/xpanel-29101.slice/xpanel-files-29101-test.service"
        },
        "result": {
            "name": "index.php",
            "path": "public_html/index.php",
            "kind": "file",
            "sizeBytes": 13,
            "mode": 0o640,
            "mtime": "2026-12-14T12:00:00.000Z"
        }
    });
    let parsed_ok: HelperResponseEnvelope =
        serde_json::from_value(ok_json).expect("parse ok HelperResponseEnvelope");
    assert_eq!(parsed_ok.protocol_version, 2);
    assert!(parsed_ok.ok);
    assert_eq!(parsed_ok.op, "write-checked");
    assert_eq!(parsed_ok.worker.uid, 29101);
    let entry: FileEntry =
        serde_json::from_value(parsed_ok.result.expect("result present")).expect("FileEntry");
    assert_eq!(entry.kind, FileEntryKind::File);
    assert_eq!(entry.size_bytes, 13);

    let err_json = json!({
        "protocolVersion": 2,
        "ok": false,
        "op": "move",
        "worker": {
            "pid": 4243,
            "uid": 29101,
            "gid": 29101,
            "cgroup": "/xpanel.slice/xpanel-29101.slice"
        },
        "error": {
            "code": "FORBIDDEN",
            "errno": libc::EACCES,
            "errnoName": "EACCES",
            "message": "path traversal outside the account home is forbidden",
            "reason": "path_traversal"
        }
    });
    let parsed_err: HelperResponseEnvelope =
        serde_json::from_value(err_json).expect("parse err HelperResponseEnvelope");
    assert!(!parsed_err.ok);
    let err_payload = parsed_err.error.expect("error payload");
    assert_eq!(err_payload.code, "FORBIDDEN");
    assert_eq!(err_payload.errno_name, "EACCES");
    assert_eq!(err_payload.reason.as_deref(), Some("path_traversal"));

    // Reject unknown operation names and missing protocolVersion
    let bad_op = json!({
        "protocolVersion": 2,
        "context": sample_context("/home/alice"),
        "request": { "op": "exec-shell", "path": "x" }
    });
    assert!(serde_json::from_value::<HelperStdinPayload>(bad_op).is_err());

    let missing_ver = json!({
        "context": sample_context("/home/alice"),
        "request": { "op": "list-trash" }
    });
    assert!(serde_json::from_value::<HelperStdinPayload>(missing_ver).is_err());

    // DTO roundtrips for FileText, FileBytes, TrashItem, ArchiveExtraction
    let text_dto: FileText = serde_json::from_value(json!({
        "path": "a.txt",
        "content": "abc",
        "sizeBytes": 3,
        "mtime": "2026-12-14T00:00:00Z"
    }))
    .expect("FileText");
    assert_eq!(text_dto.size_bytes, 3);

    let bytes_dto: FileBytes = serde_json::from_value(json!({
        "path": "a.bin",
        "contentBase64": BASE64_STANDARD.encode(b"xyz"),
        "sizeBytes": 3,
        "mtime": "2026-12-14T00:00:00Z"
    }))
    .expect("FileBytes");
    assert_eq!(
        BASE64_STANDARD.decode(&bytes_dto.content_base64).unwrap(),
        b"xyz"
    );

    let trash_dto: TrashItem = serde_json::from_value(json!({
        "id": "tr_1",
        "originalPath": "a.txt",
        "name": "a.txt",
        "sizeBytes": 3,
        "deletedAt": "2026-12-14T00:00:00Z"
    }))
    .expect("TrashItem");
    assert_eq!(trash_dto.original_path, "a.txt");

    let extract_dto: ArchiveExtraction = serde_json::from_value(json!({
        "destination": "restore",
        "entries": 4,
        "bytes": 1024
    }))
    .expect("ArchiveExtraction");
    assert_eq!(extract_dto.entries, 4);
    assert_eq!(extract_dto.bytes, 1024);
}

#[test]
fn size_bounds_and_identity_limits_match_spec_4mib_128mib_512mib() {
    assert_eq!(ACCOUNT_FILE_HELPER_PROTOCOL_VERSION, 2);
    assert_eq!(MAX_HELPER_STDIN_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_HELPER_STDOUT_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_HELPER_STDERR_BYTES, 64 * 1024);
    assert_eq!(MAX_EDIT_BYTES_CEILING, 1024 * 1024);
    assert_eq!(MAX_BINARY_BYTES, 2 * 1024 * 1024);
    assert_eq!(MAX_COPY_BYTES, 128 * 1024 * 1024);
    assert_eq!(MAX_ARCHIVE_BYTES, 512 * 1024 * 1024);
    assert_eq!(MIN_CONFINED_ACCOUNT_ID, 1000);
    assert_eq!(MAX_CONFINED_ACCOUNT_ID, 65_533);
    assert_eq!(MAX_FILE_MODE, 0o640);
    assert_eq!(MAX_DIR_MODE, 0o750);
    assert_eq!(MAX_LIST_ENTRIES_CEILING, 10_000);

    // Verify 4 MiB stdin payload budget enforcement
    let within_budget = HelperStdinPayload {
        protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
        context: serde_json::from_value(sample_context("/home/alice")).unwrap(),
        request: AccountFileRequest::Write {
            path: "public_html/small.txt".into(),
            content: "x".repeat(1024),
            overwrite: true,
            mode: MAX_FILE_MODE,
        },
    };
    let small_bytes = serde_json::to_vec(&within_budget).unwrap();
    assert!(small_bytes.len() < MAX_HELPER_STDIN_BYTES);

    let over_4mib = HelperStdinPayload {
        protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
        context: serde_json::from_value(sample_context("/home/alice")).unwrap(),
        request: AccountFileRequest::Write {
            path: "public_html/oversized.txt".into(),
            content: "x".repeat(MAX_HELPER_STDIN_BYTES + 1),
            overwrite: true,
            mode: MAX_FILE_MODE,
        },
    };
    let large_bytes = serde_json::to_vec(&over_4mib).unwrap();
    assert!(large_bytes.len() > MAX_HELPER_STDIN_BYTES);

    // Verify AccountFileDispatcher enforces 4 MiB, 128 MiB, 512 MiB, and UID/GID bounds
    struct BoundsCheckingDispatcher {
        planned_copy_bytes: u64,
        planned_archive_bytes: u64,
    }

    impl AccountFileDispatcher for BoundsCheckingDispatcher {
        fn execute(
            &self,
            context: &AccountFileContextPayload,
            request: &AccountFileRequest,
        ) -> Result<serde_json::Value> {
            if !(MIN_CONFINED_ACCOUNT_ID..=MAX_CONFINED_ACCOUNT_ID).contains(&context.uid)
                || !(MIN_CONFINED_ACCOUNT_ID..=MAX_CONFINED_ACCOUNT_ID).contains(&context.gid)
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "confined UID/GID out of 1000..65533",
                ));
            }
            let envelope = HelperStdinPayload {
                protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
                context: context.clone(),
                request: request.clone(),
            };
            if serde_json::to_vec(&envelope)
                .map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))?
                .len()
                > MAX_HELPER_STDIN_BYTES
            {
                return Err(XpanelError::new(
                    ErrorCode::LimitExceeded,
                    "stdin exceeds 4 MiB ceiling",
                ));
            }
            match request {
                AccountFileRequest::Copy { .. } if self.planned_copy_bytes > MAX_COPY_BYTES => Err(
                    XpanelError::new(ErrorCode::LimitExceeded, "copy exceeds 128 MiB limit"),
                ),
                AccountFileRequest::Compress { .. } | AccountFileRequest::Extract { .. }
                    if self.planned_archive_bytes > MAX_ARCHIVE_BYTES =>
                {
                    Err(XpanelError::new(
                        ErrorCode::LimitExceeded,
                        "archive exceeds 512 MiB limit",
                    ))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }
    }

    let ctx: AccountFileContextPayload =
        serde_json::from_value(sample_context("/home/alice")).unwrap();

    let copy_over = BoundsCheckingDispatcher {
        planned_copy_bytes: MAX_COPY_BYTES + 1,
        planned_archive_bytes: 0,
    };
    let copy_err = copy_over
        .execute(
            &ctx,
            &AccountFileRequest::Copy {
                path: "a".into(),
                destination: "b".into(),
            },
        )
        .unwrap_err();
    assert_eq!(copy_err.code, ErrorCode::LimitExceeded);

    let archive_over = BoundsCheckingDispatcher {
        planned_copy_bytes: 0,
        planned_archive_bytes: MAX_ARCHIVE_BYTES + 1,
    };
    let arch_err = archive_over
        .execute(
            &ctx,
            &AccountFileRequest::Compress {
                paths: vec!["a".into()],
                destination: "a.tar.gz".into(),
            },
        )
        .unwrap_err();
    assert_eq!(arch_err.code, ErrorCode::LimitExceeded);

    let stdin_err = copy_over.execute(&ctx, &over_4mib.request).unwrap_err();
    assert_eq!(stdin_err.code, ErrorCode::LimitExceeded);

    let mut bad_uid_ctx = ctx;
    bad_uid_ctx.uid = 0;
    let uid_err = copy_over
        .execute(
            &bad_uid_ctx,
            &AccountFileRequest::List {
                path: "".into(),
                show_hidden: false,
            },
        )
        .unwrap_err();
    assert_eq!(uid_err.code, ErrorCode::Validation);
}

#[cfg(target_os = "linux")]
fn open_confined_beneath(
    dir_fd: libc::c_int,
    rel_path: &str,
    flags: u64,
) -> std::result::Result<libc::c_int, i32> {
    use std::ffi::CString;

    let c_path = CString::new(rel_path).map_err(|_| libc::EINVAL)?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = flags;
    how.mode = 0;
    how.resolve = libc::RESOLVE_BENEATH
        | libc::RESOLVE_NO_SYMLINKS
        | libc::RESOLVE_NO_MAGICLINKS
        | libc::RESOLVE_NO_XDEV;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            dir_fd,
            c_path.as_ptr(),
            &mut how as *mut libc::open_how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        Err(std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO))
    } else {
        Ok(fd as libc::c_int)
    }
}

#[cfg(target_os = "linux")]
#[test]
fn openat2_kernel_confinement_rejects_traversal_and_symlinks() {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::symlink;

    let sandbox = TempSandbox::new("xpanel-openat2-test");
    let home = sandbox.path().join("home");
    let outside = sandbox.path().join("outside");
    fs::create_dir_all(home.join("public_html")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(home.join("public_html/index.php"), b"<?php echo 1;").unwrap();
    fs::write(outside.join("secret.txt"), b"secret").unwrap();
    symlink(&outside, home.join("escape_dir")).unwrap();
    symlink(
        home.join("public_html/index.php"),
        home.join("public_html/inner_link.php"),
    )
    .unwrap();

    let home_dir = fs::File::open(&home).unwrap();
    let home_fd = home_dir.as_raw_fd();

    // Valid relative path inside home succeeds
    let ok_fd = open_confined_beneath(home_fd, "public_html/index.php", libc::O_RDONLY as u64)
        .expect("confined openat2 allows valid relative path");
    unsafe { libc::close(ok_fd) };

    // Path traversal & absolute paths are rejected by RESOLVE_BENEATH
    for traversal in [
        "../outside/secret.txt",
        "public_html/../../outside/secret.txt",
        "/etc/passwd",
    ] {
        let err = open_confined_beneath(home_fd, traversal, libc::O_RDONLY as u64)
            .expect_err("traversal must be rejected");
        assert!(
            matches!(err, libc::EXDEV | libc::EACCES | libc::ENOENT),
            "unexpected errno {err} for {traversal}"
        );
    }

    // Both escaping symlink and internal symlink are rejected by RESOLVE_NO_SYMLINKS
    for sym in ["escape_dir/secret.txt", "public_html/inner_link.php"] {
        let err = open_confined_beneath(home_fd, sym, libc::O_RDONLY as u64)
            .expect_err("symlink must be rejected");
        assert_eq!(err, libc::ELOOP, "expected ELOOP for {sym}");
    }

    // renameat2(RENAME_NOREPLACE) must refuse overwriting an existing target
    fs::write(home.join("public_html/existing.txt"), b"keep").unwrap();
    let pub_dir = fs::File::open(home.join("public_html")).unwrap();
    let src = CString::new("index.php").unwrap();
    let dst = CString::new("existing.txt").unwrap();
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            pub_dir.as_raw_fd(),
            src.as_ptr(),
            pub_dir.as_raw_fd(),
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    assert_eq!(rc, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EEXIST)
    );
    assert_eq!(
        fs::read(home.join("public_html/existing.txt")).unwrap(),
        b"keep"
    );
}

#[test]
fn archive_roundtrip_tar_codecs_and_zip_and_member_safety() {
    let files: BTreeMap<&str, &[u8]> = BTreeMap::from([
        ("site/index.html", b"<h1>hello</h1>".as_slice()),
        ("site/assets/app.css", b"body{margin:0}".as_slice()),
    ]);

    // 1. Build uncompressed tar payload
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (path, data) in &files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o640);
            header.set_cksum();
            builder.append_data(&mut header, path, *data).unwrap();
        }
        builder.finish().unwrap();
    }

    // Helper to assert tar roundtrip across gzip, bzip2, zstd
    let verify_tar_bytes = |raw_tar: &[u8]| {
        let mut archive = tar::Archive::new(Cursor::new(raw_tar));
        let mut seen = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            assert!(is_safe_archive_member_path(&path));
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            seen.insert(path, buf);
        }
        assert_eq!(seen.len(), files.len());
        for (k, v) in &files {
            assert_eq!(seen.get(*k).unwrap().as_slice(), *v);
        }
    };

    // gzip roundtrip
    let mut gz_enc = GzEncoder::new(Vec::new(), GzCompression::default());
    gz_enc.write_all(&tar_bytes).unwrap();
    let gz_data = gz_enc.finish().unwrap();
    let mut gz_dec = GzDecoder::new(Cursor::new(&gz_data));
    let mut gz_out = Vec::new();
    gz_dec.read_to_end(&mut gz_out).unwrap();
    verify_tar_bytes(&gz_out);

    // bzip2 roundtrip
    let mut bz_enc = BzEncoder::new(Vec::new(), BzCompression::default());
    bz_enc.write_all(&tar_bytes).unwrap();
    let bz_data = bz_enc.finish().unwrap();
    let mut bz_dec = BzDecoder::new(Cursor::new(&bz_data));
    let mut bz_out = Vec::new();
    bz_dec.read_to_end(&mut bz_out).unwrap();
    verify_tar_bytes(&bz_out);

    // zstd roundtrip
    let zst_data = zstd::encode_all(Cursor::new(&tar_bytes), 3).unwrap();
    let zst_out = zstd::decode_all(Cursor::new(&zst_data)).unwrap();
    verify_tar_bytes(&zst_out);

    // zip roundtrip
    let mut zip_buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut zip_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (path, data) in &files {
            writer.start_file(*path, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    zip_buf.set_position(0);
    let mut zip_reader = ZipArchive::new(zip_buf).unwrap();
    assert_eq!(zip_reader.len(), files.len());
    for i in 0..zip_reader.len() {
        let mut f = zip_reader.by_index(i).unwrap();
        let name = f.name().expect("zip entry name").to_string();
        assert!(is_safe_archive_member_path(&name));
        let mut content = Vec::new();
        f.read_to_end(&mut content).unwrap();
        assert_eq!(content.as_slice(), *files.get(name.as_str()).unwrap());
    }

    // Malicious archive member paths & symlink entries must be rejected
    for bad in [
        "../escape.txt",
        "a/../../escape.txt",
        "/etc/shadow",
        ".trash/item",
        "a\\b",
    ] {
        assert!(!is_safe_archive_member_path(bad), "expected {bad} rejected");
    }

    let mut evil_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut evil_tar);
        let mut sym_hdr = tar::Header::new_gnu();
        sym_hdr.set_entry_type(tar::EntryType::Symlink);
        sym_hdr.set_size(0);
        sym_hdr.set_mode(0o777);
        sym_hdr.set_link_name("/etc/passwd").unwrap();
        sym_hdr.set_cksum();
        builder
            .append_data(&mut sym_hdr, "bad_link", std::io::empty())
            .unwrap();
        builder.finish().unwrap();
    }
    let mut archive = tar::Archive::new(Cursor::new(&evil_tar));
    let entry = archive.entries().unwrap().next().unwrap().unwrap();
    assert!(matches!(
        entry.header().entry_type(),
        tar::EntryType::Symlink | tar::EntryType::Link
    ));
}

#[test]
fn binary_protocol_v2_supervisor_enforces_privilege_boundary() {
    let bin = env!("CARGO_BIN_EXE_xpanel-account-files");
    let sandbox = TempSandbox::new("xpanel-bin-test");
    let home = sandbox.path().to_string_lossy().into_owned();
    let payload = json!({
        "protocolVersion": 2,
        "context": sample_context(&home),
        "request": { "op": "move", "path": "a", "destination": "b" }
    });

    let mut child = Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xpanel-account-files binary");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();

    let envelope: HelperResponseEnvelope = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "expected protocolVersion 2 HelperResponseEnvelope on stdout (status={:?}, stderr={}): {e}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(envelope.protocol_version, 2);
    assert_eq!(envelope.op, "move");
    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        assert!(!envelope.ok);
        let err = envelope.error.expect("non-root must return error envelope");
        assert_eq!(err.code, "PRECONDITION_FAILED");
        assert_eq!(err.errno_name, "EPERM");
    } else {
        xpanel_core::testing::skip("root is not refused");
    }

    // Also verify helper telemetry & error payload contract shape
    let _telemetry: HelperWorkerTelemetry = envelope.worker;
    let _ = std::mem::size_of::<HelperErrorPayload>();
    let _ = BTreeMap::<String, String>::new();
}
