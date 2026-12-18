//! Site Publisher: a one-page site from a fixed template, written as `index.html` into a
//! domain's served document root. Every file operation runs as the account through the confined
//! file helper. Before the page is written, each existing index file (`index.html`,
//! `index.htm`, `index.php`) moves to the account trash; a rollback trashes the published page
//! and restores them. The root-owned journal records the trash ids of the last publication.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::i18n::{Locale, translator};
use xpanel_core::{DomainKind, ErrorCode, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::ports::{AccountRecord, DomainRecord};
use crate::staging::StagingFiles;

pub const TEMPLATES: [&str; 3] = ["coming-soon", "maintenance", "business-card"];
pub const INDEXES: [&str; 3] = ["index.html", "index.htm", "index.php"];
/// The helper's largest file mode: the account and its web server group read the page.
const PAGE_MODE: u32 = 0o640;

/// One publication at a time on this host, so two requests never interleave file moves.
static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

fn inspect(message: &str) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::ServiceUnavailable, message);
    e.detail.insert("stateChanged".to_owned(), json!(true));
    e.detail
        .insert("verificationRequired".to_owned(), json!(true));
    e
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub template: &'static str,
    pub lang: Locale,
    pub title: String,
    pub message: String,
    pub email: String,
    pub phone: String,
}

fn draft_text(value: &Value, limit: usize, multiline: bool) -> Result<String> {
    let s = value
        .as_str()
        .ok_or_else(|| unchanged(ErrorCode::Validation, "site publisher text is invalid"))?;
    let bad = s.chars().any(|c| {
        (c.is_control() && !(multiline && matches!(c, '\n' | '\t' | '\r')))
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    if s.chars().count() > limit || bad {
        return Err(unchanged(
            ErrorCode::Validation,
            "site publisher text is invalid",
        ));
    }
    Ok(s.trim().to_owned())
}

fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    let Some((_, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !local.is_empty()
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b))
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        && domain.starts_with(|c: char| c.is_ascii_alphanumeric())
        && (2..=63).contains(&tld.len())
        && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

/// The draft takes exactly its six fields: a built-in template, a language and the texts.
pub fn parse_draft(value: &Value) -> Result<Draft> {
    let o = value.as_object().filter(|o| {
        o.len() == 6
            && ["template", "lang", "title", "message", "email", "phone"]
                .iter()
                .all(|k| o.contains_key(*k))
    });
    let template = o
        .and_then(|o| o["template"].as_str())
        .and_then(|t| TEMPLATES.iter().find(|x| **x == t).copied());
    let lang = o.and_then(|o| match o["lang"].as_str() {
        Some("en") => Some(Locale::En),
        Some("ar") => Some(Locale::Ar),
        _ => None,
    });
    let (Some(o), Some(template), Some(lang)) = (o, template, lang) else {
        return Err(unchanged(
            ErrorCode::Validation,
            "choose a built-in template and language",
        ));
    };
    let draft = Draft {
        template,
        lang,
        title: draft_text(&o["title"], 120, false)?,
        message: draft_text(&o["message"], 2000, true)?,
        email: draft_text(&o["email"], 254, false)?,
        phone: draft_text(&o["phone"], 40, false)?,
    };
    let phone_ok = draft.phone.is_empty()
        || draft
            .phone
            .bytes()
            .all(|b| b.is_ascii_digit() || b"+() .-".contains(&b));
    if draft.title.is_empty()
        || draft.message.is_empty()
        || !(draft.email.is_empty() || is_email(&draft.email))
        || !phone_ok
    {
        return Err(unchanged(
            ErrorCode::Validation,
            "enter a title, message and valid optional contact details",
        ));
    }
    Ok(draft)
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn template_label(template: &str) -> &'static str {
    match template {
        "coming-soon" => "Coming soon",
        "maintenance" => "Under maintenance",
        _ => "Welcome",
    }
}

const STYLE: &str = "html{font-family:system-ui,sans-serif;color:#172436;background:#f4f7fa}body{margin:0;min-height:100vh;display:grid;place-items:center}main{box-sizing:border-box;width:min(42rem,calc(100% - 32px));padding:24px;border:1px solid #d8e1eb;border-radius:16px;background:#fff}small{color:#45617f}h1{font-size:clamp(2rem,6vw,3rem);line-height:1.2;margin:32px 0 0}p{white-space:pre-wrap;line-height:1.65;margin:8px 0 0;overflow-wrap:anywhere}address{font-style:normal;display:grid;gap:16px;margin-block-start:24px}a{color:#185e99}bdi{unicode-bidi:isolate}@media(max-width:600px){main{padding:16px}}";

/// The page of a draft and its SHA-256. Every user value is HTML-escaped; the page loads
/// nothing and runs no script.
pub fn render(draft: &Draft) -> (String, String) {
    let label = escape(&translator(draft.lang).t(template_label(draft.template)));
    let title = escape(&draft.title);
    let mut contact = String::new();
    if !draft.email.is_empty() {
        let email = escape(&draft.email);
        contact.push_str(&format!(
            "<a href=\"mailto:{email}\"><bdi dir=\"ltr\">{email}</bdi></a>"
        ));
    }
    if !draft.phone.is_empty() {
        contact.push_str(&format!(
            "<span><bdi dir=\"ltr\">{}</bdi></span>",
            escape(&draft.phone)
        ));
    }
    let address = if contact.is_empty() {
        String::new()
    } else {
        format!("<address>{contact}</address>")
    };
    let html = format!(
        "<!doctype html>\n<html lang=\"{lang}\" dir=\"{dir}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src &#39;none&#39;; style-src &#39;unsafe-inline&#39;; base-uri &#39;none&#39;; form-action &#39;none&#39;\">\
         <title>{title}</title><style>{STYLE}</style></head><body><main><small>{label}</small>\
         <h1>{title}</h1><p>{message}</p>{address}</main></body></html>\n",
        lang = draft.lang.as_str(),
        dir = if draft.lang == Locale::Ar {
            "rtl"
        } else {
            "ltr"
        },
        message = escape(&draft.message),
    );
    let hash = sha256_hex(html.as_bytes());
    (html, hash)
}

/// The domain and its served document root, relative to the account home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub account_id: String,
    pub domain_id: String,
    pub domain_name: String,
    pub path: String,
}

/// An owned, active, file-backed domain whose served root is a folder inside the account home.
pub fn target(acc: &AccountRecord, domain_id: &str, domains: &[DomainRecord]) -> Result<Target> {
    let a = &acc.account;
    let d = domains
        .iter()
        .find(|d| d.id == domain_id && d.account_id == a.id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "domain not found"))?;
    let file_backed = matches!(
        d.site_type,
        xpanel_core::SiteType::Static | xpanel_core::SiteType::Php
    );
    if d.suspended
        || d.kind == DomainKind::Alias
        || !file_backed
        || d.redirect.is_some()
        || d.upstream.is_some()
    {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "choose an active file-backed domain",
        ));
    }
    let served = match d.site.as_ref().and_then(|s| s.run_directory.as_ref()) {
        Some(run) => format!("{}/{run}", d.doc_root),
        None => d.doc_root.clone(),
    };
    let path = served
        .strip_prefix(&format!("{}/", a.home))
        .filter(|rel| {
            rel.split('/').all(|p| {
                !p.is_empty()
                    && !matches!(p, "." | ".." | ".trash" | ".xpanel")
                    && !p.chars().any(|c| c.is_control() || c == '\\')
            })
        })
        .ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "the document root must be a separate folder inside the account home",
            )
        })?;
    Ok(Target {
        account_id: a.id.clone(),
        domain_id: d.id.clone(),
        domain_name: d.name.clone(),
        path: path.to_owned(),
    })
}

/// The last publication: what it wrote and where the index files it replaced went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Journal {
    pub domain_id: String,
    pub path: String,
    pub created_at: String,
    /// `published` or `restored`.
    pub status: String,
    pub published_hash: String,
    /// `(index name, trash id)` of each file moved to the trash before publishing.
    pub trashed: Vec<(String, String)>,
}

/// The three index files: their bytes, or `None` when missing.
async fn snapshot<F: StagingFiles>(files: &F, target: &Target) -> Result<Vec<Option<Vec<u8>>>> {
    let mut out = Vec::with_capacity(INDEXES.len());
    for name in INDEXES {
        match files.read(&format!("{}/{name}", target.path)).await {
            Ok(bytes) => out.push(Some(bytes)),
            Err(e) if e.code == ErrorCode::NotFound => out.push(None),
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn hashes(snap: &[Option<Vec<u8>>]) -> Vec<Option<String>> {
    snap.iter()
        .map(|f| f.as_ref().map(|b| sha256_hex(b)))
        .collect()
}

fn revision(target: &Target, snap: &[Option<Vec<u8>>], journal: Option<&Journal>) -> String {
    let payload = json!({ "target": target, "files": hashes(snap), "journal": journal });
    sha256_hex(payload.to_string().as_bytes())
}

/// The published page is still the only index, so the replaced files can come back.
fn intact(snap: &[Option<Vec<u8>>], journal: Option<&Journal>) -> bool {
    let h = hashes(snap);
    journal.is_some_and(|j| {
        j.status == "published"
            && h[0].as_deref() == Some(j.published_hash.as_str())
            && h[1..].iter().all(Option::is_none)
    })
}

pub fn view(
    target: &Target,
    snap: &[Option<Vec<u8>>],
    journal: Option<&Journal>,
    status: &str,
) -> Value {
    let files: Vec<Value> = INDEXES
        .iter()
        .zip(snap)
        .map(|(name, f)| {
            json!({
                "name": name,
                "exists": f.is_some(),
                "hash": f.as_ref().map(|b| sha256_hex(b)),
                "sizeBytes": f.as_ref().map_or(0, Vec::len),
            })
        })
        .collect();
    json!({
        "context": target,
        "revision": revision(target, snap, journal),
        "files": files,
        "recovery": {
            "status": journal.map_or("none", |j| j.status.as_str()),
            "createdAt": journal.map(|j| &j.created_at),
        },
        "capabilities": { "canPublish": true, "canRollback": intact(snap, journal) },
        "application": { "status": status, "nativeQualified": false },
    })
}

pub(crate) async fn read<F: StagingFiles>(
    files: &F,
    target: &Target,
    journal: Option<&Journal>,
) -> Result<Value> {
    let snap = snapshot(files, target).await?;
    Ok(view(target, &snap, journal, "read"))
}

fn expected_revision(body: &Value, keys: usize) -> Result<&str> {
    body.as_object()
        .filter(|o| o.len() == keys)
        .and_then(|o| o.get("expectedRevision"))
        .and_then(Value::as_str)
        .filter(|r| crate::crypto_util::is_hex_64(r))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                "site publisher changes require the captured revision",
            )
        })
}

/// Puts trashed files back after a failed step; a file that cannot come back needs inspection.
async fn put_back<F: StagingFiles>(
    files: &F,
    trashed: &[(String, String)],
    cause: XpanelError,
) -> XpanelError {
    for (_, id) in trashed.iter().rev() {
        if files.restore(id).await.is_err() {
            return inspect(
                "the publication failed and a replaced index file is still in the account trash",
            );
        }
    }
    cause
}

/// Publishes the draft: trashes the current index files, writes `index.html`, reads it back.
/// Returns the view and the new journal, which the caller saves.
pub(crate) async fn publish<F: StagingFiles>(
    files: &F,
    target: &Target,
    journal: Option<&Journal>,
    body: &Value,
    now: &str,
) -> Result<(Value, Journal)> {
    let expected = expected_revision(body, 2)?;
    let draft = parse_draft(&body["draft"])?;
    let (html, hash) = render(&draft);
    let _writer = WRITER.lock().await;
    let before = snapshot(files, target).await?;
    if revision(target, &before, journal) != expected {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the index files changed; reload before publishing",
        ));
    }
    let mut trashed = Vec::new();
    for (name, file) in INDEXES.iter().zip(&before) {
        if file.is_some() {
            match files.trash(&format!("{}/{name}", target.path)).await {
                Ok(id) => trashed.push(((*name).to_owned(), id)),
                Err(e) => return Err(put_back(files, &trashed, e).await),
            }
        }
    }
    if let Err(e) = files
        .put(
            &format!("{}/index.html", target.path),
            html.as_bytes(),
            PAGE_MODE,
        )
        .await
    {
        return Err(put_back(files, &trashed, e).await);
    }
    let next = Journal {
        domain_id: target.domain_id.clone(),
        path: target.path.clone(),
        created_at: now.to_owned(),
        status: "published".to_owned(),
        published_hash: hash,
        trashed,
    };
    let after = snapshot(files, target).await?;
    if !intact(&after, Some(&next)) {
        return Err(inspect("the published page could not be verified"));
    }
    Ok((view(target, &after, Some(&next), "published"), next))
}

/// Takes the published page back: it moves to the trash and the replaced index files return.
pub(crate) async fn rollback<F: StagingFiles>(
    files: &F,
    target: &Target,
    journal: Option<&Journal>,
    body: &Value,
) -> Result<(Value, Journal)> {
    let expected = expected_revision(body, 1)?;
    let _writer = WRITER.lock().await;
    let before = snapshot(files, target).await?;
    if revision(target, &before, journal) != expected {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the index files changed; reload before recovery",
        ));
    }
    let journal = journal
        .filter(|_| intact(&before, journal))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Conflict,
                "there is no publication whose page is still in place to take back",
            )
        })?;
    files.trash(&format!("{}/index.html", target.path)).await?;
    for (_, id) in &journal.trashed {
        if files.restore(id).await.is_err() {
            return Err(inspect(
                "the published page is in the trash, but a replaced index file could not be restored",
            ));
        }
    }
    let after = snapshot(files, target).await?;
    let back = INDEXES
        .iter()
        .zip(&after)
        .all(|(name, f)| f.is_some() == journal.trashed.iter().any(|(n, _)| n == name));
    if !back {
        return Err(inspect("the restored index files could not be verified"));
    }
    let restored = Journal {
        status: "restored".to_owned(),
        ..journal.clone()
    };
    Ok((
        view(target, &after, Some(&restored), "rolled_back"),
        restored,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::staging::tests::{MemFiles, account, domain};

    const DOM: &str = "55555555-5555-4555-8555-555555555555";

    fn draft() -> Value {
        json!({ "template": "coming-soon", "lang": "ar", "title": "<b>Alice</b>",
                "message": "Back \"soon\"\n& more", "email": "info@alice.example.test", "phone": "+1 (555) 010" })
    }

    fn alice_target() -> Target {
        let domains = [domain(
            DOM,
            "alice.example.test",
            "primary",
            "/home/alice/public_html",
        )];
        target(&account(), DOM, &domains).unwrap()
    }

    #[test]
    fn drafts_are_strict_and_every_value_is_escaped() {
        let d = parse_draft(&draft()).unwrap();
        let (html, hash) = render(&d);
        assert_eq!(hash, sha256_hex(html.as_bytes()));
        assert!(html.contains("<html lang=\"ar\" dir=\"rtl\">"));
        assert!(
            html.contains("<small>قريباً</small>"),
            "the label comes from the catalog"
        );
        assert!(html.contains("<h1>&lt;b&gt;Alice&lt;/b&gt;</h1>"));
        assert!(html.contains("<p>Back &quot;soon&quot;\n&amp; more</p>"));
        assert!(!html.contains("<b>") && !html.contains("<script"));
        for bad in [
            json!({ "template": "custom" }),
            {
                let mut v = draft();
                v["template"] = json!("blog");
                v
            },
            {
                let mut v = draft();
                v["email"] = json!("no-at-sign");
                v
            },
            {
                let mut v = draft();
                v["title"] = json!("a\u{202e}b");
                v
            },
            {
                let mut v = draft();
                v["extra"] = json!(1);
                v
            },
        ] {
            assert_eq!(parse_draft(&bad).unwrap_err().code, ErrorCode::Validation);
        }
    }

    #[test]
    fn only_owned_file_backed_roots_inside_the_home_are_targets() {
        let t = alice_target();
        assert_eq!(t.path, "public_html");
        let acc = account();
        let foreign: DomainRecord = serde_json::from_value(json!({
            "id": DOM, "accountId": "22222222-2222-4222-8222-222222222222", "name": "bob.example.test",
            "kind": "primary", "docRoot": "/home/bob/public_html", "siteType": "php",
        }))
        .unwrap();
        assert_eq!(
            target(&acc, DOM, &[foreign]).unwrap_err().code,
            ErrorCode::NotFound
        );
        let home = [domain(DOM, "alice.example.test", "primary", "/home/alice")];
        assert_eq!(
            target(&acc, DOM, &home).unwrap_err().code,
            ErrorCode::PreconditionFailed
        );
        let alias = [domain(
            DOM,
            "alice.example.test",
            "alias",
            "/home/alice/public_html",
        )];
        assert!(target(&acc, DOM, &alias).is_err());
    }

    #[tokio::test]
    async fn publish_trashes_old_indexes_and_rollback_brings_them_back() {
        let files = MemFiles::with(&[
            ("public_html/index.php", "<?php echo 1;"),
            ("public_html/index.htm", "old"),
        ]);
        let t = alice_target();
        let first = read(&files, &t, None).await.unwrap();
        assert_eq!(first["files"][2]["exists"], json!(true));
        let stale = json!({ "expectedRevision": "0".repeat(64), "draft": draft() });
        let err = publish(&files, &t, None, &stale, "2026-12-16T00:00:00Z")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        let body = json!({ "expectedRevision": first["revision"], "draft": draft() });
        let (view, journal) = publish(&files, &t, None, &body, "2026-12-16T00:00:00Z")
            .await
            .unwrap();
        assert_eq!(view["application"]["status"], json!("published"));
        assert_eq!(view["capabilities"]["canRollback"], json!(true));
        assert!(
            files
                .content("public_html/index.html")
                .unwrap()
                .contains("&lt;b&gt;")
        );
        assert_eq!(
            files.content("public_html/index.php"),
            None,
            "moved to the trash"
        );
        assert_eq!(journal.trashed.len(), 2);

        let body = json!({ "expectedRevision": view["revision"] });
        let (view, journal) = rollback(&files, &t, Some(&journal), &body).await.unwrap();
        assert_eq!(view["application"]["status"], json!("rolled_back"));
        assert_eq!(journal.status, "restored");
        assert_eq!(
            files.content("public_html/index.php").as_deref(),
            Some("<?php echo 1;")
        );
        assert_eq!(files.content("public_html/index.html"), None);
        let body = json!({ "expectedRevision": view["revision"] });
        let err = rollback(&files, &t, Some(&journal), &body)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict, "nothing left to take back");
    }
}
