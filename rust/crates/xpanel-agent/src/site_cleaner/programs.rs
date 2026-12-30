//! The WordPress programs of a website: which versions it runs, and which are published now.

use serde::{Deserialize, Serialize};
use xpanel_core::Result;
use xpanel_core::protocol::AccountFileRequest;

use super::originals::{Software, is_plain, newest};
use super::{helper, joined};
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

/// Files of a plugin that are asked for its version, when its main file has another name.
const PLUGIN_FILES: usize = 20;
const PLUGINS: usize = 100;

/// A WordPress in a website's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Install {
    /// Its folder inside the website's, empty for the folder itself.
    pub path: String,
    pub software: Software,
}

/// A WordPress or one of its plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Program {
    pub root: String,
    /// The folder of the WordPress inside `root`.
    pub install: String,
    /// The plugin's name in the directory of plugins; nothing for WordPress itself.
    pub slug: Option<String>,
    pub name: String,
    pub version: String,
    /// The version its publisher gives now; nothing for a program that is not published there.
    pub newest: Option<String>,
}

impl Program {
    pub(super) fn is_old(&self) -> bool {
        self.newest
            .as_ref()
            .is_some_and(|newest| version_key(newest) > version_key(&self.version))
    }

    /// Its folder inside the home.
    pub(super) fn folder(&self) -> String {
        let install = joined(&self.root, &self.install);
        match &self.slug {
            Some(slug) => format!("{install}/wp-content/plugins/{slug}"),
            None => install,
        }
    }
}

/// `6.10` after `6.9`: the numbers of a version, compared one by one. A number that is missing
/// counts as nothing, so `6.9` and `6.9.0` are the same.
pub(super) fn version_key(version: &str) -> Vec<u64> {
    let digits = |part: &str| {
        let end = part.find(|c: char| !c.is_ascii_digit());
        part[..end.unwrap_or(part.len())].parse().unwrap_or(0)
    };
    let mut key: Vec<u64> = version.split(['.', '-']).map(digits).collect();
    while key.last() == Some(&0) {
        key.pop();
    }
    key
}

/// The name and version of the comment a plugin starts with.
fn header(source: &str) -> Option<(String, String)> {
    let head: String = source.chars().take(8192).collect();
    let field = |wanted: &str| {
        head.lines().find_map(|line| {
            let line = line.trim_start_matches([' ', '\t', '*', '/', '#']);
            let (name, value) = line.split_once(':')?;
            let same = name.trim().eq_ignore_ascii_case(wanted);
            same.then(|| value.trim().chars().take(100).collect::<String>())
        })
    };
    let version = field("Version").filter(|v| is_plain(v))?;
    Some((field("Plugin Name")?, version))
}

/// The name and version of the plugin in `folder` of the home.
pub(super) async fn plugin(
    state: &AgentAppState,
    acc: &AccountRecord,
    folder: &str,
    slug: &str,
) -> Option<(String, String)> {
    let read = async |name: &str| {
        let path = format!("{folder}/{name}");
        let text = helper(state, acc, AccountFileRequest::Read { path }).await;
        header(text.ok()?["content"].as_str()?)
    };
    if let Some(found) = read(&format!("{slug}.php")).await {
        return Some(found);
    }
    for name in names(state, acc, folder, "file")
        .await
        .unwrap_or_default()
        .iter()
        .filter(|n| n.ends_with(".php"))
        .take(PLUGIN_FILES)
    {
        if let Some(found) = read(name).await {
            return Some(found);
        }
    }
    None
}

/// The version a program has now; nothing when it is not there or does not tell.
pub(super) async fn installed(
    state: &AgentAppState,
    acc: &AccountRecord,
    program: &Program,
) -> Option<String> {
    let folder = program.folder();
    if let Some(slug) = &program.slug {
        return Some(plugin(state, acc, &folder, slug).await?.1);
    }
    let path = format!("{folder}/wp-includes/version.php");
    let text = helper(state, acc, AccountFileRequest::Read { path }).await;
    core_version(text.ok()?["content"].as_str()?)
}

/// `$wp_version = '6.8.1';` of a `version.php`.
fn core_version(source: &str) -> Option<String> {
    let mut lines = source.lines().map(str::trim);
    let line = lines.find(|l| l.starts_with("$wp_version"))?;
    let value = line.split_once('=')?.1.trim_end_matches(';').trim();
    let value = value.trim_matches(['\'', '"']);
    is_plain(value).then(|| value.to_owned())
}

/// The names of one kind in a folder of the home.
pub(super) async fn names(
    state: &AgentAppState,
    acc: &AccountRecord,
    folder: &str,
    kind: &str,
) -> Result<Vec<String>> {
    let request = AccountFileRequest::List {
        path: folder.to_owned(),
        show_hidden: false,
    };
    let list = helper(state, acc, request).await?;
    let entries = list.as_array().into_iter().flatten();
    let names = entries
        .filter(|e| e["kind"] == kind)
        .filter_map(|e| e["name"].as_str().map(str::to_owned));
    Ok(names.collect())
}

/// A WordPress and its plugins.
pub(super) async fn of(
    state: &AgentAppState,
    acc: &AccountRecord,
    root: &str,
    install: &Install,
) -> Vec<Program> {
    let mut all = Vec::new();
    if let Software::WordPress { version, .. } = &install.software {
        all.push(Program {
            root: root.to_owned(),
            install: install.path.clone(),
            slug: None,
            name: "WordPress".to_owned(),
            version: version.clone(),
            newest: newest(None).await,
        });
    }
    let folder = format!("{}/wp-content/plugins", joined(root, &install.path));
    let slugs = names(state, acc, &folder, "directory").await;
    for slug in slugs
        .unwrap_or_default()
        .into_iter()
        .filter(|s| is_plain(s))
        .take(PLUGINS)
    {
        if let Some((name, version)) = plugin(state, acc, &format!("{folder}/{slug}"), &slug).await
        {
            all.push(Program {
                root: root.to_owned(),
                install: install.path.clone(),
                newest: newest(Some(&slug)).await,
                slug: Some(slug),
                name,
                version,
            });
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_says_its_name_and_version_in_its_first_comment() {
        let own = "<?php\n/**\n * Plugin Name: Forms\n * Version: 5.9.8\n */";
        assert_eq!(header(own), Some(("Forms".to_owned(), "5.9.8".to_owned())));
        assert_eq!(header("<?php\n// Version: 5"), None);
        assert_eq!(header("/* Plugin Name: a\nVersion: ../5 */"), None);
    }

    #[test]
    fn versions_are_compared_number_by_number() {
        let old = |version: &str, newest: Option<&str>| {
            let program = Program {
                root: "www".to_owned(),
                install: String::new(),
                slug: Some("forms".to_owned()),
                name: "Forms".to_owned(),
                version: version.to_owned(),
                newest: newest.map(str::to_owned),
            };
            assert_eq!(program.folder(), "www/wp-content/plugins/forms");
            program.is_old()
        };
        assert!(old("6.9", Some("6.10")) && old("6.9", Some("6.9.1")));
        for same in [Some("6.9"), Some("6.9.0"), Some("6.8.5"), None] {
            assert!(!old("6.9", same), "{same:?}");
        }
    }

    #[test]
    fn a_wordpress_tells_its_version_in_one_line() {
        let source = "<?php\n/** @global string $wp_version */\n$wp_version = '6.8.1';\n";
        assert_eq!(core_version(source).as_deref(), Some("6.8.1"));
        assert_eq!(core_version("$wp_version = '../x';"), None);
        assert_eq!(core_version("<?php"), None);
    }
}
