//! The lines an administrator of a cPanel server wrote for an account's sites in Apache's own
//! configuration (`userdata/std|ssl/<version>/<user>[/<site>]/*.conf`). cPanel's archive has none of
//! them. The review reads them, and the restore puts them before the `.htaccess` of the site.

use super::web_config::{self, Site};
use super::*;
use crate::cpanel_fetch::{WEB_USERDATA_DIR, web_file};

/// What [`settle`] needs of the account: the site of each folder of the administrator's files, by
/// cPanel's name for it, and the folders whose `.htaccess` the import does not write.
pub(super) fn to_json(s: &ReadState) -> Value {
    json!({ "sites": s.host_sites, "closed": s.closed_htaccess })
}

/// Gives the plan the lines of `files` by the folder they are for (`siteLines`), and names in the
/// review what this server has no place for.
pub(super) fn settle(read: &mut ReadResult, files: &Value) {
    let plan = read.plan.as_object_mut();
    let known = plan.and_then(|p| p.remove("hostLines")).unwrap_or_default();
    let texts: Vec<(&str, &str)> = files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| Some((f["path"].as_str()?, f["text"].as_str()?)))
        .collect();
    if texts.is_empty() {
        return;
    }
    // nginx has no file in a site's folder that could take its lines.
    let of_nginx = |path: &str| !path.starts_with(WEB_USERDATA_DIR);
    let nginx: BTreeSet<&str> = texts
        .iter()
        .filter(|(path, _)| of_nginx(path))
        .filter_map(|(path, _)| Some(web_file(path)?.1))
        .collect();
    note_web_files(read, &json!(nginx));

    let domains = read.plan["domains"].as_array().cloned().unwrap_or_default();
    let place = |d: &Value| {
        let text = |key: &str| Some(d[key].as_str()?.to_owned());
        Some((text("name")?, text("docRoot")?))
    };
    let places: Vec<(String, String)> = domains.iter().filter_map(place).collect();
    let mut sites = BTreeMap::<&str, Site>::new();
    let source = web_config::Source {
        include: &|_| None,
        own: &|_| false,
    };
    for (path, text) in texts.iter().filter(|(path, _)| !of_nginx(path)) {
        let Some((_, name)) = web_file(path) else {
            continue;
        };
        let secure = path[WEB_USERDATA_DIR.len()..].starts_with("/ssl/");
        // A file beside the folders of the sites counts for all of them.
        let vhost = name.split_once('/').map(|(vhost, _)| vhost);
        let block = web_config::apache(text, &source);
        for (of, domain) in known["sites"].as_object().into_iter().flatten() {
            if vhost.is_some_and(|v| !v.eq_ignore_ascii_case(of)) {
                continue;
            }
            let Some(domain) = domains.iter().find(|d| d["name"] == *domain) else {
                continue;
            };
            let name = domain["name"].as_str().unwrap_or_default();
            let mut names = vec![name.to_owned(), format!("www.{name}")];
            let aliases = domains
                .iter()
                .filter(|d| d["kind"] == "alias" && d["parent"] == name);
            names.extend(aliases.filter_map(|d| Some(d["name"].as_str()?.to_owned())));
            let mut site = web_config::apache_site(&block, &names, &source);
            site.set_secure(secure);
            sites.entry(name).or_default().add(site);
        }
    }
    let mut lines = BTreeMap::<&str, String>::new();
    for (name, mut site) in sites {
        let Some((_, folder)) = places.iter().find(|(n, _)| n == name) else {
            continue;
        };
        let inner: Vec<&str> = places
            .iter()
            .filter(|(_, own)| formats::under(own, folder).is_some())
            .map(|(name, _)| name.as_str())
            .collect();
        // The rules of a site that shares its folder stay with its own names.
        let beside: Vec<&str> = places
            .iter()
            .filter(|(n, own)| own == folder && !site.names.contains(n))
            .map(|(name, _)| name.as_str())
            .collect();
        site.names.extend(beside.iter().map(|n| (*n).to_owned()));
        if site.force_https
            && let Some(all) = read.plan["domains"].as_array_mut()
            && let Some(domain) = all.iter_mut().find(|d| d["name"] == name)
        {
            domain["forceHttps"] = json!(true);
        }
        let closed = known["closed"]
            .as_array()
            .is_some_and(|c| c.contains(&json!(folder)));
        let own = if closed {
            Vec::new()
        } else {
            site.take_htaccess()
        };
        for (code, message) in site.named(name) {
            read.note("skipped", code, message);
        }
        applications::add(read, name, &site);
        if own.is_empty() {
            continue;
        }
        if let Some((code, message)) =
            web_config::spread(name, &[&inner[..], &beside].concat(), &own)
        {
            read.note("partial", code, message);
        }
        let own = web_config::lead_past(own, &inner).join("\n");
        let held = lines.get(folder.as_str()).map_or("", String::as_str);
        if held.contains(&own) {
            continue;
        }
        if (held.len() + own.len()) as u64 >= HTACCESS_CAP {
            read.note(
                "skipped",
                "web-config-not-imported",
                format!("the settings that the old server's administrator wrote for {name} are longer than the .htaccess of a site can be here ({} KiB); set up here what the site needs of them", HTACCESS_CAP >> 10),
            );
            continue;
        }
        let all = lines.entry(folder).or_default();
        all.push_str(&own);
        all.push('\n');
    }
    if !lines.is_empty() {
        let lines = lines
            .into_iter()
            .map(|(folder, lines)| json!({ "folder": folder, "lines": lines }));
        read.plan["siteLines"] = lines.collect();
    }
}

/// The `siteLines` of a restore request, by folder.
pub(super) fn parse(list: &[Value]) -> Result<BTreeMap<String, String>> {
    let one = |item: &Value| {
        let folder = formats::home_rel(&format!("/h/{}", item["folder"].as_str()?), "/h")?;
        let lines = item["lines"].as_str()?;
        let plain = !lines
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t');
        (plain && lines.len() as u64 <= HTACCESS_CAP).then(|| (folder, lines.to_owned()))
    };
    list.iter()
        .map(|item| one(item).ok_or_else(|| invalid("invalid site lines")))
        .collect()
}

/// `bytes` of the `.htaccess` of `folder` after the lines that are for it.
pub(super) fn prepend(s: &mut ReadState, folder: &str, bytes: Vec<u8>) -> Vec<u8> {
    match s.site_lines.remove(folder) {
        Some(lines) => [web_config::HEAD.as_bytes(), lines.as_bytes(), &bytes].concat(),
        None => bytes,
    }
}

/// The `.htaccess` of each folder that has lines and had no such file.
pub(super) fn made(s: &mut ReadState) -> Result<Vec<UserIniFile>> {
    let mtime = std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs();
    let folders: Vec<String> = s.site_lines.keys().cloned().collect();
    let mut out = Vec::new();
    for folder in folders {
        let rel = formats::join(&folder, ".htaccess");
        let entry = HomeEntry {
            kind: Kind::File,
            path: &rel,
            rel: &rel,
            mode: 0o644,
            mtime,
            size: 0,
            link: None,
        };
        let body = htaccess_for_here(s, &entry, None, &mut std::io::empty())?;
        out.push(UserIniFile {
            rel,
            mode: 0o644,
            mtime,
            body: body.unwrap_or_default(),
            made: true,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_longer_than_an_htaccess_are_named_and_not_written() {
        let mut read = ReadResult {
            plan: json!({
                "domains": [{ "name": "a.example", "kind": "addon", "docRoot": "www" }],
                "hostLines": { "sites": { "a.example": "a.example" }, "closed": [] },
                "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let text: String = (0..3000)
            .map(|n| format!("Header set X-Shop-{n} \"value {n} of the shop\"\n"))
            .collect();
        let path = format!("{WEB_USERDATA_DIR}/std/2_4/bob/a.example/own.conf");
        settle(&mut read, &json!([{ "path": path, "text": text }]));
        assert!(read.plan["siteLines"].is_null());
        assert!(
            read.unmapped
                .iter()
                .any(|n| n["code"] == "web-config-not-imported"
                    && n["message"].as_str().unwrap().contains("(64 KiB)")),
            "{:?}",
            read.unmapped
        );
    }

    #[test]
    fn a_rule_stays_with_the_scheme_and_the_names_it_was_written_for() {
        let domain = |name: &str, folder: &str| json!({ "name": name, "kind": "addon", "docRoot": folder, "forceHttps": false });
        let mut read = ReadResult {
            plan: json!({
                "domains": [domain("a.example", "www"), domain("b.example", "www"), domain("c.example", "c")],
                "hostLines": { "sites": { "a.example": "a.example", "c.example": "c.example" }, "closed": [] },
                "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let file = |path: &str, text: &str| json!({ "path": format!("{WEB_USERDATA_DIR}/{path}/own.conf"), "text": text });
        let both = "RewriteRule ^/both$ /new [R=301,L]\n";
        settle(
            &mut read,
            &json!([
                file(
                    "std/2_4/bob/a.example",
                    "RewriteRule ^/old$ /new [R=301,L]\nHeader set X-A 1\n"
                ),
                file(
                    "ssl/2_4/bob/a.example",
                    "RewriteRule ^/safe$ /new [R=301,L]\n"
                ),
                file(
                    "std/2_4/bob/c.example",
                    &format!("Redirect / https://c.example/\n{both}")
                ),
                file("ssl/2_4/bob/c.example", both),
            ]),
        );
        let forced = |n: usize| read.plan["domains"][n]["forceHttps"] == true;
        assert_eq!([0, 1, 2].map(forced), [false, false, true]);
        let lines = |n: usize| read.plan["siteLines"][n]["lines"].as_str().unwrap();
        let (c, a) = (lines(0), lines(1));
        // The same line for both schemes needs no condition.
        assert!(
            c.contains("RewriteRule ^/?both$ /new") && !c.contains("%{HTTPS}"),
            "{c}"
        );
        let after = |rule: &str| {
            a[..a.find(rule).unwrap()]
                .rsplit("RewriteRule")
                .next()
                .unwrap()
        };
        assert!(
            after("RewriteRule ^/?old$").contains("RewriteCond %{HTTPS} !on\n"),
            "{a}"
        );
        assert!(
            after("RewriteRule ^/?safe$").contains("RewriteCond %{HTTPS} on\n"),
            "{a}"
        );
        assert_eq!(a.matches("RewriteCond %{HTTP_HOST}").count(), 2, "{a}");
        assert!(
            read.plan["warnings"]
                .to_string()
                .contains("b.example lies in"),
            "{}",
            read.plan
        );
    }
}
