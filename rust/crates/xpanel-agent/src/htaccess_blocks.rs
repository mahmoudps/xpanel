//! The panel's marked blocks inside an account `.htaccess`: `# BEGIN xPanel <name>` to
//! `# END xPanel <name>`, each owned by one feature. Everything outside a block is the
//! account's own text and is kept byte for byte.

use std::collections::BTreeMap;

/// Every marked block name the panel owns inside a `.htaccess`.
pub const MANAGED_BLOCKS: [&str; 9] = [
    "error-pages",
    "indexes",
    "mime-types",
    "handlers",
    "hotlink",
    "redirects",
    "directory-privacy",
    "leech-protection",
    SITE_RULES,
];

/// The block in which a site below another site's folder starts its rules anew.
pub const SITE_RULES: &str = "site-rules";

struct Record {
    text: String,
    eol: String,
}

/// A `.htaccess` split into records with the panel's marked blocks located.
pub struct Htaccess {
    records: Vec<Record>,
    eol: String,
    blocks: BTreeMap<&'static str, (usize, usize)>,
    /// The first marker problem and its line; a file with one is not changed.
    pub conflict: Option<(&'static str, usize)>,
    /// The first line of a top-level access rule (Require, Allow, Auth...) outside the blocks.
    pub access_rules: usize,
    /// The first line of an access rule in an `<If>` section outside the blocks: Apache reads
    /// those sections last.
    pub conditional_access: usize,
    /// The first line of a `Satisfy` outside the blocks, in whatever section.
    pub satisfy: usize,
    /// Whether the account's own lines ask for a password.
    pub asks_password: bool,
    /// The first line of a `RewriteEngine off` outside the blocks, which voids a block's rewrites.
    pub rewrite_disabled: usize,
    /// Non-empty lines outside every block: the account's own text.
    pub unmanaged_lines: usize,
}

/// The lines of that block: `rewrite` ends the rewrites of the outer folder, and `access` lets
/// everyone in where that folder does not. Beside the `protection` of the site's own folder the
/// second waits as a comment: Apache lets in whom any `Require` of one file lets in.
pub fn site_rules(rewrite: bool, access: bool, protection: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if rewrite {
        lines.extend([
            "<IfModule mod_rewrite.c>",
            "RewriteEngine On",
            "</IfModule>",
        ]);
    }
    if access {
        lines.push(match protection {
            true => "# Require all granted",
            false => "Require all granted",
        });
    }
    lines.into_iter().map(str::to_owned).collect()
}

fn split_records(content: &str) -> Vec<Record> {
    let mut out = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let eol_len = if rest[end..].starts_with("\r\n") {
            2
        } else if end < rest.len() {
            1
        } else {
            0
        };
        out.push(Record {
            text: rest[..end].to_owned(),
            eol: rest[end..end + eol_len].to_owned(),
        });
        rest = &rest[end + eol_len..];
    }
    out
}

fn is_access_rule(trimmed: &str) -> bool {
    let word: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        word.as_str(),
        "require" | "order" | "allow" | "deny" | "satisfy"
    ) || word.starts_with("auth")
}

impl Htaccess {
    /// Markers must be exact and at the top level; anything else is a conflict to review.
    pub fn parse(content: &str) -> Htaccess {
        let records = split_records(content);
        let mut blocks = BTreeMap::new();
        let mut open: Option<(&'static str, usize)> = None;
        let mut stack: Vec<String> = Vec::new();
        let (mut conflict, mut access_rules, mut rewrite_disabled) = (None, 0, 0);
        let (mut conditional_access, mut satisfy, mut asks_password) = (0, 0, false);
        let mut unmanaged_lines = 0;
        for (index, rec) in records.iter().enumerate() {
            let line = index + 1;
            let continued = index > 0 && records[index - 1].text.ends_with('\\');
            let text = rec.text.as_str();
            let marker = text
                .strip_prefix("# BEGIN xPanel ")
                .map(|n| (true, n))
                .or_else(|| text.strip_prefix("# END xPanel ").map(|n| (false, n)));
            let name = marker.and_then(|(_, n)| MANAGED_BLOCKS.iter().copied().find(|b| *b == n));
            let lower = text.trim_start().to_ascii_lowercase();
            let marker_like = lower.starts_with('#') && {
                let after = lower[1..].trim_start();
                after.starts_with("begin xpanel") || after.starts_with("end xpanel")
            };
            if marker_like && name.is_none() {
                conflict = Some(("marker_malformed", line));
            } else if let (Some((begin, _)), Some(name)) = (marker, name) {
                if begin {
                    if open.is_some() {
                        conflict = Some(("marker_nested", line));
                    } else if blocks.contains_key(name) {
                        conflict = Some(("marker_duplicate", line));
                    } else if !stack.is_empty() || continued {
                        conflict = Some(("marker_scope", line));
                    } else {
                        open = Some((name, index));
                    }
                } else if open.map(|(n, _)| n) != Some(name) {
                    conflict = Some(("marker_unbalanced", line));
                } else if continued {
                    conflict = Some(("marker_scope", line));
                } else {
                    let start = open.take().map(|(_, s)| s).unwrap_or(index);
                    blocks.insert(name, (start, index));
                }
            } else if open.is_none() {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    unmanaged_lines += 1;
                }
                if trimmed.starts_with("</") {
                    stack.pop();
                } else if trimmed.starts_with('<')
                    && trimmed[1..].starts_with(|c: char| c.is_ascii_alphabetic())
                {
                    let kind: String = trimmed[1..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphabetic())
                        .collect();
                    stack.push(kind.to_ascii_lowercase());
                }
                // Files sections merge after the directory; same-level access rules combine
                // with a block's own and could open the folder.
                if access_rules == 0
                    && is_access_rule(trimmed)
                    && !stack.iter().any(|k| k == "files" || k == "filesmatch")
                {
                    access_rules = line;
                }
                if conditional_access == 0
                    && is_access_rule(trimmed)
                    && (stack.iter()).any(|k| ["if", "elseif", "else"].contains(&k.as_str()))
                {
                    conditional_access = line;
                }
                let lower = trimmed.to_ascii_lowercase();
                let mut words = lower.split_whitespace();
                match (words.next(), words.next()) {
                    (Some("satisfy"), _) if satisfy == 0 => satisfy = line,
                    (Some("authtype"), Some(kind)) => {
                        asks_password |= kind.trim_matches('"') != "none";
                    }
                    _ => {}
                }
                if rewrite_disabled == 0
                    && lower
                        .strip_prefix("rewriteengine")
                        .filter(|r| r.starts_with(char::is_whitespace))
                        .is_some_and(|r| {
                            let r = r.trim_start();
                            r.starts_with("off")
                                && !r[3..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
                        })
                {
                    rewrite_disabled = line;
                }
            }
            if conflict.is_some() {
                break;
            }
        }
        if conflict.is_none()
            && let Some((_, start)) = open
        {
            conflict = Some(("marker_unbalanced", start + 1));
        }
        let eol = records
            .iter()
            .find(|r| !r.eol.is_empty())
            .map(|r| r.eol.clone())
            .unwrap_or_else(|| "\n".to_owned());
        Htaccess {
            records,
            eol,
            blocks,
            conflict,
            access_rules,
            conditional_access,
            satisfy,
            asks_password,
            rewrite_disabled,
            unmanaged_lines,
        }
    }

    /// The lines between one block's markers, or None when the file has no such block.
    pub fn block_lines(&self, name: &str) -> Option<Vec<&str>> {
        self.blocks.get(name).map(|&(s, e)| {
            self.records[s + 1..e]
                .iter()
                .map(|r| r.text.as_str())
                .collect()
        })
    }

    /// The site's own rules as they read with the folder's protection on or off, none where the file
    /// has no such block, or None when someone edited the block.
    pub fn site_rules(&self, protection: bool) -> Option<Vec<String>> {
        let lines = self.block_lines(SITE_RULES).unwrap_or_default();
        let has = |end: &str| lines.iter().any(|l| l.ends_with(end));
        let (rewrite, access) = (has("RewriteEngine On"), has("Require all granted"));
        [true, false]
            .iter()
            .any(|on| site_rules(rewrite, access, *on) == lines)
            .then(|| site_rules(rewrite, access, protection))
    }

    /// The account's own text: what lies outside every block.
    pub fn own_text(&self) -> String {
        let outside = |i: &usize| !self.blocks.values().any(|(s, e)| (s..=e).contains(&i));
        (0..self.records.len())
            .filter(outside)
            .map(|i| format!("{}{}", self.records[i].text, self.records[i].eol))
            .collect()
    }

    /// The names of the blocks the file holds, sorted.
    pub fn names(&self) -> Vec<&'static str> {
        self.blocks.keys().copied().collect()
    }

    /// The 1-based line of one block's begin marker.
    pub fn block_line(&self, name: &str) -> Option<usize> {
        self.blocks.get(name).map(|&(s, _)| s + 1)
    }

    /// Replaces, inserts (top of file) or removes one block; every other byte stays as it was.
    pub fn with_block(&self, name: &str, body: &[String]) -> String {
        let join = |recs: &[Record]| -> String {
            recs.iter()
                .map(|r| format!("{}{}", r.text, r.eol))
                .collect()
        };
        let mut lines = Vec::new();
        if !body.is_empty() {
            lines.push(format!("# BEGIN xPanel {name}"));
            lines.extend(body.iter().cloned());
            lines.push(format!("# END xPanel {name}"));
        }
        match self.blocks.get(name) {
            Some(&(s, e)) => {
                let middle = if lines.is_empty() {
                    String::new()
                } else {
                    lines.join(&self.eol) + &self.records[e].eol
                };
                join(&self.records[..s]) + &middle + &join(&self.records[e + 1..])
            }
            None if lines.is_empty() => join(&self.records),
            None => lines.join(&self.eol) + &self.eol + &join(&self.records),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_block_is_replaced_alone_and_the_rest_is_kept() {
        let original = "Options -Indexes\r\n# BEGIN xPanel hotlink\r\nRewriteEngine On\r\n# END xPanel hotlink\r\nHeader set X 1";
        let doc = Htaccess::parse(original);
        assert_eq!(doc.conflict, None);
        assert_eq!(doc.block_lines("hotlink"), Some(vec!["RewriteEngine On"]));
        assert_eq!(doc.block_lines("indexes"), None);
        let added = doc.with_block("indexes", &["Options +Indexes".to_owned()]);
        assert_eq!(
            added,
            format!(
                "# BEGIN xPanel indexes\r\nOptions +Indexes\r\n# END xPanel indexes\r\n{original}"
            )
        );
        let removed = Htaccess::parse(&added).with_block("hotlink", &[]);
        assert!(
            !removed.contains("hotlink") && removed.ends_with("Options -Indexes\r\nHeader set X 1")
        );
        assert_eq!(doc.with_block("redirects", &[]), original);
        assert_eq!(
            Htaccess::parse(&added).own_text(),
            "Options -Indexes\r\nHeader set X 1"
        );
    }

    #[test]
    fn broken_markers_are_conflicts() {
        for (text, code) in [
            ("# BEGIN xPanel hotlink\n", "marker_unbalanced"),
            ("# begin xpanel hotlinks\n", "marker_malformed"),
            (
                "<IfModule x>\n# BEGIN xPanel hotlink\n# END xPanel hotlink\n</IfModule>\n",
                "marker_scope",
            ),
            (
                "# BEGIN xPanel hotlink\n# BEGIN xPanel indexes\n",
                "marker_nested",
            ),
        ] {
            assert_eq!(
                Htaccess::parse(text).conflict.map(|c| c.0),
                Some(code),
                "{text}"
            );
        }
        assert_eq!(Htaccess::parse("Require all denied\n").access_rules, 1);
        let doc = Htaccess::parse(
            "<Files x>\n satisfy any\n</Files>\n<If \"true\">\nRequire all granted\n</If>\nAuthType None\n",
        );
        assert_eq!((doc.satisfy, doc.conditional_access), (2, 5));
        assert!(!doc.asks_password);
        let doc = Htaccess::parse(
            "# BEGIN xPanel hotlink\nSatisfy All\n# END xPanel hotlink\nAuthType \"Basic\"\n",
        );
        assert_eq!((doc.satisfy, doc.conditional_access), (0, 0));
        assert!(doc.asks_password);
        assert_eq!(
            Htaccess::parse("#\nRewriteEngine  Off\n").rewrite_disabled,
            2
        );
    }
}
