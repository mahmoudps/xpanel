//! The OWASP Core Rule Set that ships with the panel. The distributions freeze the edition they
//! had on their first day, and Enterprise Linux packages none for nginx; here every system has
//! the same long-term edition, and its files are managed as every other file of the web server.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::LazyLock;

use xpanel_os::RenderedFile;
use xpanel_os::web::OWASP_DIR;

pub const VERSION: &str = "4.25.3";
/// `coreruleset-4.25.3-minimal.tar.gz` as the project signed and published it.
const ARCHIVE: &[u8] = include_bytes!("owasp-crs-4.25.3.tar.gz");
/// The set does nothing without this file: whoever leaves it out leaves the whole set out.
pub const FIRST_FILE: &str = "REQUEST-901-INITIALIZATION.conf";

/// The rule that keeps the other rules out of XML attributes unless a site asks for them. The
/// engines before 3.0.16 cannot read it, and no supported system has a newer one.
const ATTRIBUTE_GATE: &str = "\"id:901181,";

/// Does once, here, what the gate does at each request: the rules of its tags lose the target.
fn without_the_gate(files: &mut BTreeMap<String, String>) {
    let gate = files.get(FIRST_FILE).and_then(|text| {
        let block = text.split("\n\n").find(|b| b.contains(ATTRIBUTE_GATE))?;
        Some(block.to_owned())
    });
    let gate = gate.expect("the shipped rules have the gate");
    let tags: Vec<String> = gate
        .split("ctl:ruleRemoveTargetByTag=")
        .skip(1)
        .filter_map(|part| Some(format!("tag:'{}'", part.split(';').next()?)))
        .collect();
    for text in files.values_mut() {
        let blocks: Vec<String> = text
            .split("\n\n")
            .filter(|block| !block.contains(ATTRIBUTE_GATE))
            .map(|block| {
                if tags.iter().any(|tag| block.contains(tag)) {
                    block.replace("|XML://@*", "")
                } else {
                    block.to_owned()
                }
            })
            .collect();
        *text = blocks.join("\n\n");
    }
}

/// The rules that judge an answer stay out. nginx has sent the head of an answer before they can
/// speak, so all they do is cut the connection: a page with one warning of PHP would come empty.
const ANSWER_RULES: &str = "RESPONSE-";

/// File name to content: the setup, the rules and the lists they read.
static FILES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let mut files = BTreeMap::new();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(ARCHIVE));
    for entry in archive.entries().expect("the shipped rules are an archive") {
        let mut entry = entry.expect("the shipped archive is whole");
        let path = entry.path().map(|p| p.into_owned()).unwrap_or_default();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let name = match name {
            "crs-setup.conf.example" => "crs-setup.conf",
            _ if path.parent().is_some_and(|p| p.ends_with("rules")) => name,
            _ => continue,
        };
        let used = name.ends_with(".conf") && !name.starts_with(ANSWER_RULES);
        if used || name.ends_with(".data") {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .expect("the shipped rules are text");
            files.insert(name.to_owned(), text);
        }
    }
    without_the_gate(&mut files);
    let rules: String = files.values().map(String::as_str).collect();
    files.retain(|name, _| name.ends_with(".conf") || rules.contains(&format!("File {name}")));
    files
});

/// The rule files, in the order they load.
pub fn rule_files() -> Vec<String> {
    FILES
        .keys()
        .filter(|name| name.starts_with("REQUEST-"))
        .cloned()
        .collect()
}

pub fn texts() -> impl Iterator<Item = &'static str> {
    FILES.values().map(String::as_str)
}

pub fn rendered() -> Vec<RenderedFile> {
    FILES
        .iter()
        .map(|(name, content)| RenderedFile {
            path: format!("{OWASP_DIR}/{name}"),
            content: content.clone(),
            mode: 0o644,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_rules_are_the_signed_ones_without_what_old_engines_refuse() {
        assert_eq!(
            crate::crypto_util::sha256_hex(ARCHIVE),
            "1cadbaa1fd9b916d0f55a7645a64912695bbfaa9468700c41e4dae01c96dc3c7"
        );
        let names = rule_files();
        assert_eq!(names.first().map(String::as_str), Some(FIRST_FILE));
        assert_eq!(names.len(), 18);
        assert!(texts().all(|text| !text.contains("phase:4,deny")));
        // The Java rules have no tag of the gate and keep looking into attributes.
        for (name, text) in FILES.iter() {
            assert!(!text.contains("ByTag=") || !text.contains(";XML://@*"));
            let reads = text.contains("|XML://@*");
            assert_eq!(reads, name.starts_with("REQUEST-944"), "{name}");
        }
        let first = &FILES[FIRST_FILE];
        for kept in ["id:901180", "id:901200", VERSION] {
            assert!(first.contains(kept), "{kept}");
        }
        assert!(FILES["crs-setup.conf"].contains("id:900990"));
        // Every list a rule reads is there.
        for text in texts() {
            for list in text.split("\"@pmFromFile ").skip(1) {
                let name = list.split(['"', ' ']).next().unwrap_or("");
                assert!(FILES.contains_key(name), "{name}");
            }
        }
    }
}
