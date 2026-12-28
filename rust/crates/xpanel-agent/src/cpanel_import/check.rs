//! Reads a panel backup from a path with no server running: `xpanel-agent read-backup <file>`.
//! The in-place converter runs it to prove a backup readable before it changes the server.

use super::*;

/// The size, plan and unmapped items of the backup at `path`, read with the import's own
/// limits and written nowhere. No password hash is part of the answer.
pub fn check_file(path: &Path) -> Result<Value> {
    let bytes = crate::peer_auth::open_nofollow_readonly(path)?
        .metadata()
        .map_err(io_err)?
        .len();
    let mut read = formats::read_path(path, None, Limits::default(), None, &now_iso())?;
    source_php::settle(&mut read, &Value::Null);
    source_php::encoded(&mut read, &Value::Null);
    source_php::phtml(&mut read, None);
    source_php::connections(&mut read, &Value::Null, None);
    drop_hashes(&mut read.plan);
    Ok(json!({ "bytes": bytes, "plan": read.plan, "unmapped": read.unmapped }))
}

/// A hash is for the import alone: it goes from every list of the plan before the plan is shown.
fn drop_hashes(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("authString");
            map.values_mut().for_each(drop_hashes);
        }
        Value::Array(list) => list.iter_mut().for_each(drop_hashes),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_read_from_its_path_and_shown_without_a_password_hash() {
        let hash = format!("$6$salt${}", "a".repeat(86));
        let files: [(&str, Vec<u8>); 6] = [
            ("cpmove-bob/cp/bob", b"USER=bob\nDNS=bob.example\nPLAN=basic\n".to_vec()),
            ("cpmove-bob/userdata/main", b"---\nmain_domain: bob.example\n".to_vec()),
            (
                "cpmove-bob/userdata/bob.example",
                b"---\ndocumentroot: /home/bob/public_html\nhomedir: /home/bob\nphpversion: ea-php82\nservername: bob.example\n".to_vec(),
            ),
            ("cpmove-bob/shadow", hash.clone().into_bytes()),
            (
                "cpmove-bob/homedir/etc/bob.example/passwd",
                b"info:x:1:1::/home/bob/mail/bob.example/info:/home/bob\n".to_vec(),
            ),
            (
                "cpmove-bob/homedir/etc/bob.example/shadow",
                format!("info:{hash}:19000::::::\n").into_bytes(),
            ),
        ];
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (name, data) in &files {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(data.len() as u64);
            tar.append_data(&mut header, name, data.as_slice()).unwrap();
        }
        let dir = std::env::temp_dir().join(format!("xp-check-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("cpmove-bob.tar.gz");
        std::fs::write(&path, tar.into_inner().unwrap().finish().unwrap()).unwrap();

        let read = check_file(&path).unwrap();
        assert_eq!(read["plan"]["account"]["username"], "bob");
        assert_eq!(read["plan"]["account"]["primaryDomain"], "bob.example");
        assert_eq!(read["plan"]["domains"][0]["phpVersion"], "8.2");
        assert_eq!(read["plan"]["mailboxes"][0]["address"], "info@bob.example");
        assert!(read["bytes"].as_u64().unwrap() > 0);
        // The account and its mailbox carried a hash the import keeps; none of it is shown.
        assert_eq!(read["plan"]["account"]["passwordResetRequired"], false);
        assert!(!read.to_string().contains("authString"));
        assert!(!read.to_string().contains(&"a".repeat(86)));

        let whole = std::fs::read(&path).unwrap();
        // A gzip of bytes no tar header holds: the reader's own words would quote them.
        let mut noise = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut noise, &[0xb7; 4096]).unwrap();
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(whole.as_slice())
            .read_to_end(&mut plain)
            .unwrap();
        for (bytes, message) in [
            (
                plain[..plain.len() / 4].to_vec(),
                "the archive ends too early: it was not copied in full",
            ),
            (
                b"not an archive".to_vec(),
                "the archive is not a .tar, .tar.gz or .tar.zst file",
            ),
            (noise.finish().unwrap(), "the archive is damaged"),
            (
                whole[..whole.len() / 2].to_vec(),
                "the archive ends too early: it was not copied in full",
            ),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(check_file(&path).unwrap_err().message, message);
        }
        assert!(check_file(&dir.join("missing.tar.gz")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
