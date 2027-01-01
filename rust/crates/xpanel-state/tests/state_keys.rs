//! The packed list of setting names follows the types, and names what an older release drops.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use xpanel_state::state_keys::{
    STATE_KEYS, UnknownSetting, names_beside_fields, settings_unknown_to, values_refused_by,
};

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn camel(field: &str) -> String {
    let mut words = field.split('_');
    let mut out = words.next().unwrap_or_default().to_owned();
    for word in words {
        let mut letters = word.chars();
        if let Some(first) = letters.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(letters);
        }
    }
    out
}

#[test]
fn the_list_holds_every_saved_field_and_rule() {
    let krate = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_sources(&krate.join("src"), &mut files);
    rust_sources(&krate.parent().unwrap().join("xpanel-os/src"), &mut files);
    let saved =
        regex::Regex::new(r"(?s)derive\([^)]*\bDeserialize\b[^)]*\).*?\{\n(.*?)\n\}").unwrap();
    let field = regex::Regex::new(r"(?m)^\s+(?:pub(?:\([a-z]+\))? )?([a-z][a-z0-9_]*): ").unwrap();
    let rename = regex::Regex::new(r#"rename = "([^"]+)""#).unwrap();
    let marks: BTreeMap<&str, &str> = STATE_KEYS
        .lines()
        .map(|line| (line.trim_end_matches(" +"), line))
        .collect();
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    let mut add = |name: String| {
        let line = marks
            .get(name.as_str())
            .map_or_else(|| format!("{name} +"), |line| (*line).to_owned());
        lines.insert(name, line);
    };
    names_beside_fields().map(str::to_owned).for_each(&mut add);
    for file in files {
        let text = fs::read_to_string(file).unwrap();
        let source: String = saved
            .captures_iter(&text)
            .map(|c| format!("{}\n", &c[1]))
            .collect();
        let fields = field.captures_iter(&source).map(|c| camel(&c[1]));
        let renamed = rename.captures_iter(&source).map(|c| c[1].to_owned());
        fields.chain(renamed).for_each(&mut add);
    }
    let list: String = lines.values().map(|line| format!("{line}\n")).collect();
    if std::env::var_os("XPANEL_WRITE_STATE_KEYS").is_some() {
        fs::write(krate.join("state-keys.txt"), &list).unwrap();
        return;
    }
    assert!(
        list == STATE_KEYS,
        "state-keys.txt is out of date: run XPANEL_WRITE_STATE_KEYS=1 cargo test -p xpanel-state --test state_keys"
    );
}

/// The alerts have had a `level` all along; the flood limits got theirs later.
#[test]
fn a_name_other_records_had_before_is_new_in_the_file_that_got_it() {
    let root = std::env::temp_dir().join(format!("xpanel-state-level-{}", std::process::id()));
    fs::create_dir_all(root.join("server/alerting")).unwrap();
    let limits = r#"{"policy":{"enabled":true,"level":"strict","blockMinutes":30}}"#;
    fs::write(root.join("server/sec-flood.json"), limits).unwrap();
    fs::write(root.join("server/alerting/last.json"), r#"{"level":"x"}"#).unwrap();
    let dropped = |setting: &str| UnknownSetting {
        setting: setting.to_owned(),
        files: 1,
        examples: vec!["server/sec-flood.json".to_owned()],
    };
    assert_eq!(
        settings_unknown_to(&root, None).unwrap(),
        [dropped("blockMinutes"), dropped("level")]
    );
    assert!(
        settings_unknown_to(&root, Some(STATE_KEYS))
            .unwrap()
            .is_empty()
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_setting_the_older_release_does_not_know_is_named_with_its_files() {
    let root = std::env::temp_dir().join(format!("xpanel-state-keys-{}", std::process::id()));
    let file = "accounts/alice/domains/example.test.json";
    fs::create_dir_all(root.join("accounts/alice/domains")).unwrap();
    fs::write(
        root.join(file),
        r#"{"name":"example.test","wildcardDocRoot":"any"}"#,
    )
    .unwrap();
    let dropped = vec![UnknownSetting {
        setting: "wildcardDocRoot".to_owned(),
        files: 1,
        examples: vec![file.to_owned()],
    }];
    assert_eq!(settings_unknown_to(&root, None).unwrap(), dropped);
    let without: String = STATE_KEYS
        .lines()
        .filter(|line| !line.starts_with("wildcardDocRoot"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(settings_unknown_to(&root, Some(&without)).unwrap(), dropped);
    assert_eq!(settings_unknown_to(&root, Some(STATE_KEYS)).unwrap(), []);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_value_the_older_release_refuses_is_named_with_its_file() {
    let root = std::env::temp_dir().join(format!("xpanel-state-values-{}", std::process::id()));
    let save = |rel: &str, text: &str| {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let shop = "xn--bcher-laden-thb.test";
    // What the older release reads too, and what it does not check.
    save(
        "accounts/alice/domains/xn--bcher-kva.test.json",
        r#"{"name":"xn--bcher-kva.test","docRoot":"/home/alice/my-shop.test","php":{"ini":{"default_charset":"UTF-8"}}}"#,
    );
    save(
        "accounts/alice/databases/mariadb/alice_shop.json",
        r#"{"id":"1-2","name":"alice_shop"}"#,
    );
    save(
        "accounts/alice/databases/postgresql/my-shop.json",
        r#"{"name":"my-shop"}"#,
    );
    save(
        "accounts/alice/zones/alice.test.json",
        &format!(r#"{{"name":"alice.test","records":[{{"name":"a","content":"{shop}"}}]}}"#),
    );
    save(
        "server/transfers/cpanel-imports.json",
        &format!(r#"{{"imports":[{{"primaryDomain":"{shop}"}}]}}"#),
    );
    assert!(values_refused_by(&root, None).unwrap().is_empty());

    save(
        "accounts/bob/account.json",
        &format!(r#"{{"primaryDomain":"bob.test","contactEmail":"bob@{shop}"}}"#),
    );
    save(
        "accounts/bob/databases/mariadb/users/shop.old.json",
        r#"{"name":"shop.old"}"#,
    );
    save(
        "accounts/bob/domains/bob.test.json",
        r#"{"name":"bob.test","php":{"ini":{"default_charset":""}}}"#,
    );
    save(
        "server/certificates/1.json",
        &format!(r#"{{"names":["bob.test","*.{shop}"]}}"#),
    );
    save(
        "server/ops-domain-forwards.json",
        &format!(r#"{{"forwards":[{{"domain":"{shop}"}}]}}"#),
    );
    save(
        "server/alerting/channels.json",
        r#"{"channels":[{"name":"ntfy","type":"email"},{"name":"Phone","type":"ntfy"}]}"#,
    );
    let refused = [
        format!("accounts/bob/account.json: contactEmail \"bob@{shop}\""),
        "accounts/bob/databases/mariadb/users/shop.old.json: name \"shop.old\"".to_owned(),
        "accounts/bob/domains/bob.test.json: default_charset \"\"".to_owned(),
        "server/alerting/channels.json: type \"ntfy\"".to_owned(),
        format!("server/certificates/1.json: names \"*.{shop}\""),
        format!("server/ops-domain-forwards.json: domain \"{shop}\""),
    ];
    let sorted = |known| {
        let mut found = values_refused_by(&root, known).unwrap();
        found.sort();
        found
    };
    assert_eq!(sorted(None), refused);
    let without: String = STATE_KEYS
        .lines()
        .filter(|line| !line.starts_with("value:database-name"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(sorted(Some(&without)), refused[1..2]);
    assert!(sorted(Some(STATE_KEYS)).is_empty());
    fs::remove_dir_all(&root).unwrap();
}
