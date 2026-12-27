//! The PHP version each site of a cPanel account ran on. MultiPHP names a version only for a site
//! that does not take the server's default. On CloudLinux the account may choose another one in PHP
//! Selector, which decides for the sites that take the default and do not run on PHP-FPM.

use super::*;

/// The account's CloudLinux folder in its home.
pub(super) const SELECTOR_DIR: &str = ".cl.selector";
/// The choice in place of a version: the server's own PHP.
const NATIVE: &str = "native";

/// What the account's own records say of its PHP.
#[derive(Debug, Default)]
pub(super) struct SourcePhp {
    /// The sites on PHP-FPM, by the name of their userdata file.
    pub(super) fpm: BTreeSet<String>,
    /// The PHP settings of each of those sites' own pool, by the name of its userdata file.
    pub(super) pools: BTreeMap<String, BTreeMap<String, String>>,
    /// The same by domain, for the plan.
    pub(super) own: BTreeMap<String, BTreeMap<String, String>>,
    /// The domains whose version PHP Selector does not change.
    pub(super) fixed: BTreeSet<String>,
    /// The version chosen in PHP Selector, or [`NATIVE`].
    selected: Option<String>,
    /// The account's own PHP settings, by the version they are for.
    options: BTreeMap<String, BTreeMap<String, String>>,
}

impl SourcePhp {
    /// A file of [`SELECTOR_DIR`].
    pub(super) fn note(&mut self, name: &str, text: &str) {
        if name == "defaults.cfg" {
            self.selected = selected(text);
        } else if let Some(v) = name
            .strip_prefix("alt_")
            .and_then(|n| n.strip_suffix(".cfg"))
            .and_then(|n| php_version_hint(Some(n)))
        {
            self.options
                .insert(v, text.lines().filter_map(setting).collect());
        }
    }

    /// The pool file of `site`: cPanel writes a setting as `php_admin_value_memory_limit` with
    /// its name for PHP-FPM and its value below. One that names a path of the server through a
    /// template is the server's own. Answers with the limits of the pool itself.
    pub(super) fn note_pool(&mut self, site: &str, text: &str) -> Vec<String> {
        self.fpm.insert(site.to_owned());
        let lines = parse_yaml(text).unwrap_or_default();
        let limits = lines
            .iter()
            .filter(|(key, _)| key.starts_with("pm_"))
            .filter_map(|(key, value)| match value {
                Yaml::Str(v) if !v.is_empty() => Some(format!("{key} {v}")),
                _ => None,
            })
            .collect();
        let settings: BTreeMap<String, String> = lines
            .into_iter()
            .filter_map(|(key, value)| {
                let key = [
                    "php_admin_value_",
                    "php_admin_flag_",
                    "php_value_",
                    "php_flag_",
                ]
                .iter()
                .find_map(|kind| key.strip_prefix(kind))?
                .to_owned();
                let value = match value {
                    Yaml::Str(v) => v,
                    Yaml::Map(m) => m.into_iter().find(|(k, _)| k == "value")?.1,
                    Yaml::List(_) => return None,
                };
                (!value.is_empty() && !value.contains("[%")).then_some((key, value))
            })
            .collect();
        if !settings.is_empty() {
            self.pools.insert(site.to_owned(), settings);
        }
        limits
    }

    /// For [`settle`], which knows the source server's own versions.
    pub(super) fn to_json(&self) -> Value {
        json!({ "fixed": self.fixed, "selected": self.selected, "options": self.options, "own": self.own })
    }
}

fn setting(line: &str) -> Option<(String, String)> {
    let (key, value) = line.trim().split_once('=')?;
    (!key.starts_with([';', '#', '['])).then(|| {
        let value = value.trim().trim_matches(['"', '\'']);
        (key.trim().to_owned(), value.to_owned())
    })
}

/// The `php` of a PHP Selector `defaults.cfg`: a version or [`NATIVE`].
fn selected(text: &str) -> Option<String> {
    let (_, value) = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "php")?;
    match value.trim() {
        NATIVE => Some(NATIVE.to_owned()),
        v => php_version_hint(Some(&format!("php{v}"))),
    }
}

/// The versions the source server gives a site that names none, from cPanel's `php.conf` followed
/// by the server's own PHP Selector `defaults.cfg`, each empty where the file does not exist.
pub(crate) fn server_versions(files: &str) -> Value {
    let default = files
        .lines()
        .find_map(|l| l.strip_prefix("default:"))
        .and_then(|v| php_version_hint(Some(v)));
    json!({ "default": default, "selected": selected(files) })
}

/// Gives each domain of the plan the version it ran on, and one that ran on the account's choice in
/// PHP Selector the settings the account made for that version. `server` is [`server_versions`] of the
/// source, or null where only an archive is at hand.
pub(super) fn settle(read: &mut ReadResult, server: &Value) {
    let Some(source) = read
        .plan
        .as_object_mut()
        .and_then(|p| p.remove("phpSource"))
    else {
        return;
    };
    let version = |v: &Value| {
        v.as_str()
            .and_then(|v| php_version_hint(Some(&format!("php{v}"))))
    };
    let default = version(&server["default"]);
    let chosen = if source["selected"].is_null() {
        &server["selected"]
    } else {
        &source["selected"]
    };
    let chosen = version(chosen);
    let is_fixed = |name: &Value| source["fixed"].as_array().is_some_and(|l| l.contains(name));
    let options = chosen
        .as_ref()
        .and_then(|c| source["options"][c].as_object())
        .filter(|o| !o.is_empty());
    let mut unsure = Vec::new();
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        // An alias serves its parent's site.
        let alias = d["kind"] == "alias";
        let fixed = is_fixed(if alias { &d["parent"] } else { &d["name"] });
        let named = version(&d["phpVersion"]);
        let own = named.is_some() && default.is_some() && named != default;
        let runs = match &chosen {
            Some(c) if !fixed && !own && (named.is_none() || default.is_some()) => {
                if let Some(options) = options {
                    d["phpIni"] = json!(options);
                }
                Some(c.clone())
            }
            Some(c) if !fixed && !own && named.as_ref() != Some(c) => {
                if !alias {
                    unsure.extend(d["name"].as_str().map(str::to_owned));
                }
                named
            }
            _ => named.or_else(|| default.clone()),
        };
        d["phpVersion"] = json!(runs);
        if !alias
            && let Some(own) = d["name"].as_str().and_then(|n| source["own"].get(n))
            && own.is_object()
        {
            d["phpIni"] = own.clone();
        }
    }
    let Some(chosen) = chosen else { return };
    if !unsure.is_empty() {
        read.note(
            "partial",
            "php-selector-unsure",
            format!(
                "the account chose PHP {chosen} in PHP Selector, which the old server used only for a site on its own default version; this archive does not name that default, so check {} on the old server",
                clip(&unsure.join(", "), 400)
            ),
        );
    }
    if !unsure.is_empty() && options.is_some() {
        read.note(
            "partial",
            "php-selector-options",
            format!(
                "the account's own settings for PHP {chosen} stay in {SELECTOR_DIR}/alt_php{}.cfg, which PHP does not read here; set the ones its sites need under PHP settings",
                chosen.replace('.', "")
            ),
        );
    }
}

/// Whether the old server changed `key` for all its sites: `value` is not what PHP ships with. An
/// upload counts only above `upload_mb`, which every site has here.
fn changed(key: &str, value: &str, upload_mb: u64) -> bool {
    let shipped = match key {
        "post_max_size" | "upload_max_filesize" => {
            return xpanel_os::validate::parse_ini_size(value)
                .is_none_or(|bytes| bytes == 0 || bytes > upload_mb * 1024 * 1024);
        }
        "memory_limit" => "128M",
        "max_execution_time" => "30",
        "max_input_time" => "60",
        "max_input_vars" => "1000",
        "session.gc_maxlifetime" => "1440",
        _ => "UTC",
    };
    !value.is_empty() && value != shipped
}

/// Gives each site what its old server set for every site on that PHP version, where the site has
/// no value of its own. `php` is what the server said of each version.
pub(super) fn inherit(read: &mut ReadResult, php: &Value, upload_mb: u64) {
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        let said = d["phpVersion"].as_str().and_then(|v| php[v].as_object());
        let Some(said) = said.filter(|_| d["kind"] != "alias") else {
            continue;
        };
        for (key, value) in said {
            let differs = value.as_str().is_some_and(|v| changed(key, v, upload_mb));
            if differs && d["phpIni"][key].is_null() {
                d["phpIni"][key] = value.clone();
            }
        }
    }
}

/// Gives a task that runs the old server's plain `php` the program of the same version here, and
/// this server's default where the version is unknown or not installed. `said` is the version behind
/// each of its names there; `here` answers with this server's program of a version.
pub(super) fn tasks(read: &mut ReadResult, said: &Value, here: impl Fn(&str) -> Option<String>) {
    static PATH: OnceLock<Regex> = OnceLock::new();
    static NAME: OnceLock<Regex> = OnceLock::new();
    let path = re(
        &PATH,
        r"(^|[\s;&|('\x22=`])(/usr/(?:local/)?bin/php)($|[\s;&|)'\x22`])",
    );
    // Without a folder it is a command only where one begins.
    let name = re(&NAME, r"(^|[;&|(`]\s*)php(\s)");
    let of = |at: &str| said[at].as_str().and_then(&here);
    let plain = ["/usr/bin/php", "/usr/local/bin/php"]
        .into_iter()
        .find(|at| said[at].is_string())
        .and_then(of);
    for job in read.plan["cronJobs"].as_array_mut().into_iter().flatten() {
        let Some(command) = job["command"].as_str() else {
            continue;
        };
        let command = path.replace_all(command, |c: &regex::Captures<'_>| {
            let program = of(&c[2]).unwrap_or_else(|| crate::compiler::PHP_COMMAND.to_owned());
            format!("{}{program}{}", &c[1], &c[3])
        });
        let command = match &plain {
            Some(program) => name.replace_all(&command, format!("${{1}}{program}${{2}}")),
            None => command.as_ref().into(),
        };
        job["command"] = json!(command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The version of each domain with the memory limit it takes along, and the codes named.
    fn carried(php: &SourcePhp, server: Value) -> (Vec<(Value, Value)>, Vec<String>) {
        let domain = |name: &str, kind: &str, version: Option<&str>| json!({ "name": name, "kind": kind, "parent": if kind == "alias" { json!("inherits.example") } else { Value::Null }, "phpVersion": version });
        let mut read = ReadResult {
            plan: json!({
                "domains": [
                    domain("inherits.example", "primary", None),
                    domain("default.example", "addon", Some("7.4")),
                    domain("other.example", "addon", Some("8.1")),
                    domain("fpm.example", "addon", Some("7.4")),
                    domain("alias.example", "alias", None),
                ],
                "phpSource": php.to_json(),
                "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        settle(&mut read, &server);
        assert!(read.plan.get("phpSource").is_none());
        let versions = read.plan["domains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d["phpVersion"].clone(), d["phpIni"]["memory_limit"].clone()))
            .collect();
        let codes = read
            .unmapped
            .iter()
            .map(|u| u["code"].as_str().unwrap().to_owned())
            .collect();
        (versions, codes)
    }

    fn runs(php: &SourcePhp, server: Value) -> (Vec<Option<String>>, Vec<String>) {
        let (domains, codes) = carried(php, server);
        let version = |(v, _): &(Value, Value)| v.as_str().map(str::to_owned);
        (domains.iter().map(version).collect(), codes)
    }

    fn account(defaults: &str) -> SourcePhp {
        let mut php = SourcePhp::default();
        php.fixed.insert("fpm.example".to_owned());
        php.note("defaults.cfg", defaults);
        php.note(
            "alt_php56.cfg",
            "; the account's own\nmemory_limit = 256M\n",
        );
        php.note("alt_php72.cfg", "[php]\n;nothing\n");
        php
    }

    fn versions(list: [Option<&str>; 5]) -> Vec<Option<String>> {
        list.map(|v| v.map(str::to_owned)).to_vec()
    }

    #[test]
    fn the_selector_decides_only_for_sites_on_the_default_of_the_source() {
        let server = json!({ "default": "7.4", "selected": null });
        // Both forms CloudLinux writes, with the sections around them.
        for text in [
            "[versions]\nphp = 5.6\n\n[php56]\nmodules = json\n",
            "[versions]\nphp=5.6\n",
        ] {
            let (ran, codes) = runs(&account(text), server.clone());
            assert_eq!(
                ran,
                versions([
                    Some("5.6"),
                    Some("5.6"),
                    Some("8.1"),
                    Some("7.4"),
                    Some("5.6")
                ])
            );
            assert_eq!(codes.len(), 0);
        }
        // `native` is the server's own version, also where the server chose one for everybody.
        let everybody = json!({ "default": "7.4", "selected": "7.2" });
        let own = [
            Some("7.4"),
            Some("7.4"),
            Some("8.1"),
            Some("7.4"),
            Some("7.4"),
        ];
        let (ran, codes) = runs(&account("[versions]\nphp = native\n"), everybody.clone());
        assert_eq!((ran, codes.len()), (versions(own), 0));
        let (ran, _) = runs(&account(""), everybody);
        assert_eq!(
            ran,
            versions([
                Some("7.2"),
                Some("7.2"),
                Some("8.1"),
                Some("7.4"),
                Some("7.2")
            ])
        );
        // No choice: a site that names no version ran on the default of its server.
        assert_eq!(runs(&account(""), server), (versions(own), Vec::new()));
    }

    #[test]
    fn the_settings_of_the_selector_go_with_the_sites_it_decides_for() {
        let server = json!({ "default": "7.4", "selected": null });
        let (domains, _) = carried(&account("[versions]\nphp = 5.6\n"), server.clone());
        let limits: Vec<_> = domains.iter().map(|(_, limit)| limit.as_str()).collect();
        assert_eq!(
            limits,
            [Some("256M"), Some("256M"), None, None, Some("256M")]
        );
        // The file of the version chosen sets nothing.
        let (domains, _) = carried(&account("[versions]\nphp = 7.2\n"), server);
        assert!(domains.iter().all(|(_, limit)| limit.is_null()));
        assert_eq!(setting("; memory_limit = 1M"), None);
        assert_eq!(setting("[php]"), None);
        assert_eq!(
            setting("date.timezone = \"Asia/Gaza\""),
            Some(("date.timezone".to_owned(), "Asia/Gaza".to_owned()))
        );
    }

    #[test]
    fn an_archive_alone_keeps_the_named_versions_and_says_which_to_check() {
        let (ran, codes) = runs(&account("[versions]\nphp = 5.6\n"), Value::Null);
        assert_eq!(
            ran,
            versions([
                Some("5.6"),
                Some("7.4"),
                Some("8.1"),
                Some("7.4"),
                Some("5.6")
            ])
        );
        assert_eq!(codes, ["php-selector-unsure", "php-selector-options"]);
        let named = [None, Some("7.4"), Some("8.1"), Some("7.4"), None];
        assert_eq!(
            runs(&account(""), Value::Null),
            (versions(named), Vec::new())
        );
    }

    #[test]
    fn the_source_server_names_its_versions_in_two_files() {
        assert_eq!(
            server_versions(
                "---\ndefault: ea-php74\nea-php74: suphp\n[global]\nselector=enabled\n[versions]\nphp=5.4\n[php5.4]\nmodules=json\n"
            ),
            json!({ "default": "7.4", "selected": "5.4" })
        );
        assert_eq!(
            server_versions(""),
            json!({ "default": null, "selected": null })
        );
    }

    #[test]
    fn a_site_takes_what_its_old_server_set_for_every_site() {
        let mut read = ReadResult {
            plan: json!({ "domains": [
                { "name": "plain.example", "kind": "primary", "phpVersion": "8.2" },
                { "name": "own.example", "kind": "addon", "phpVersion": "8.2", "phpIni": { "memory_limit": "64M" } },
                { "name": "alias.example", "kind": "alias", "phpVersion": "8.2" },
                { "name": "other.example", "kind": "addon", "phpVersion": "7.4" },
                { "name": "static.example", "kind": "addon", "phpVersion": null },
            ] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let php = json!({ "8.2": {
            "memory_limit": "257M", "max_execution_time": "300", "max_input_time": "60", "max_input_vars": "1000",
            "date.timezone": "PRC", "upload_max_filesize": "50M", "post_max_size": "2G", "session.gc_maxlifetime": "1440",
        }, "7.4": { "memory_limit": "128M", "date.timezone": "UTC" } });
        inherit(&mut read, &php, 128);
        let ini = |n: usize| read.plan["domains"][n]["phpIni"].clone();
        assert_eq!(
            ini(0),
            json!({ "memory_limit": "257M", "max_execution_time": "300", "date.timezone": "PRC", "post_max_size": "2G" })
        );
        assert_eq!(ini(1)["memory_limit"], "64M");
        assert_eq!(ini(1)["date.timezone"], "PRC");
        assert!((2..5).all(|n| ini(n).as_object().is_none_or(|o| o.is_empty())));
        let before = read.plan.clone();
        inherit(&mut read, &Value::Null, 128);
        assert_eq!(read.plan, before);
    }

    #[test]
    fn a_task_runs_the_version_the_plain_name_had_at_the_source() {
        let ran = |said: Value, command: &str| {
            let mut read = ReadResult {
                plan: json!({ "cronJobs": [{ "schedule": "@daily", "command": command }] }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            tasks(&mut read, &said, |v| {
                (v != "8.5").then(|| format!("/here/php{v}"))
            });
            read.plan["cronJobs"][0]["command"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let both = json!({ "/usr/bin/php": "7.4", "/usr/local/bin/php": "8.3" });
        assert_eq!(
            ran(
                both.clone(),
                "cd /home/bob/php && php artisan x; /usr/local/bin/php y"
            ),
            "cd /home/bob/php && /here/php7.4 artisan x; /here/php8.3 y"
        );
        let same = "echo php is; /usr/bin/php8.3 x; /home/bob/usr/bin/php y; phpize z";
        assert_eq!(ran(both, same), same);
        // A version this server does not have, and a backup file, which says none.
        let newer = json!({ "/usr/bin/php": "8.5" });
        for said in [newer, Value::Null] {
            assert_eq!(
                ran(said, "/usr/bin/php -q x && php y"),
                "/usr/local/bin/php -q x && php y"
            );
        }
    }
}
