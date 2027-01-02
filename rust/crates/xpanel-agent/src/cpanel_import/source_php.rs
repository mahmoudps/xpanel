//! The PHP version each site of a cPanel account ran on. MultiPHP names a version only for a site
//! that does not take the server's default. On CloudLinux the account may choose another one in PHP
//! Selector, which decides for the sites that take the default and do not run on PHP-FPM.

use super::*;

/// The account's CloudLinux folder in its home.
pub(super) const SELECTOR_DIR: &str = ".cl.selector";
/// The program of PHP Selector. It says that the server is CloudLinux, whose newest release keeps the
/// name of the system below it in `os-release`.
pub(crate) const SELECTOR: &str = "/usr/bin/selectorctl";
/// The choice in place of a version: the server's own PHP.
const NATIVE: &str = "native";

/// What the account's own records say of its PHP.
#[derive(Debug, Default)]
pub(super) struct SourcePhp {
    /// The sites on PHP-FPM, by the name of their userdata file.
    pub(super) fpm: BTreeSet<String>,
    /// The PHP settings of each of those sites' own pool, by the name of its userdata file.
    pub(super) pools: BTreeMap<String, BTreeMap<String, String>>,
    /// What each of those pools allowed.
    pub(super) sizes: BTreeMap<String, PhpPool>,
    /// The same by domain, for the plan.
    pub(super) own: BTreeMap<String, BTreeMap<String, String>>,
    /// The domains whose version PHP Selector does not change.
    pub(super) fixed: BTreeSet<String>,
    /// The domains that name one of CloudLinux's own packages (`alt-php74`).
    pub(super) alt: BTreeSet<String>,
    /// The version of each domain that names one only by a line of its `.htaccess`, without that line.
    pub(super) without_alt: BTreeMap<String, Option<String>>,
    /// The package whose PHP a folder of the home runs by a line of its `.htaccess`.
    pub(super) folders: BTreeMap<String, String>,
    /// The folders whose `.htaccess` switched PHP off, and the other endings some of them ran.
    pub(super) off: Vec<String>,
    pub(super) others: Vec<String>,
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
    /// template is the server's own. Answers with the settings of the pool that are not kept.
    pub(super) fn note_pool(&mut self, site: &str, text: &str) -> Vec<String> {
        self.fpm.insert(site.to_owned());
        let lines = parse_yaml(text).unwrap_or_default();
        let size = self.sizes.entry(site.to_owned()).or_default();
        let limits = lines
            .iter()
            .filter(|(key, _)| key.starts_with("pm_") || *key == "request_terminate_timeout")
            .filter_map(|(key, value)| match value {
                Yaml::Str(v) if !v.is_empty() => {
                    let kept = size.set(&key.replacen("pm_", "pm.", 1), v);
                    (!kept).then(|| format!("{key} {v}"))
                }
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

    /// The package that `counts` of the nearest folder on the way up from `folder` that names one.
    pub(super) fn package_of(
        &self,
        folder: &str,
        counts: impl Fn(&str) -> bool,
    ) -> Option<&String> {
        let mut at = Some(folder);
        while let Some(folder) = at {
            if let Some(package) = self.folders.get(folder).filter(|p| counts(p)) {
                return Some(package);
            }
            at = match folder.rsplit_once('/') {
                Some((above, _)) => Some(above),
                None => (!folder.is_empty()).then_some(""),
            };
        }
        None
    }

    /// For [`settle`], which knows the source server's own versions.
    pub(super) fn to_json(&self) -> Value {
        json!({ "fixed": self.fixed, "selected": self.selected, "options": self.options, "own": self.own, "alt": self.alt, "withoutAlt": self.without_alt, "folders": self.folders })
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

/// Whether `package` is one of CloudLinux's own (`alt-php74`).
pub(super) fn is_alt(package: &str) -> bool {
    package.starts_with("alt-")
}

/// The versions the source server gives a site that names none, and whether it has PHP Selector with
/// a version to choose. `files` is cPanel's `php.conf` followed by PHP Selector's `selector.conf`,
/// which lists its versions, its `defaults.cfg` and the path of [`SELECTOR`], each empty where the
/// server has it not. A server without CloudLinux can hold those files too.
pub(crate) fn server_versions(files: &str) -> Value {
    let lists = |l: &str| {
        l.starts_with("php ")
            && l.split_whitespace()
                .last()
                .is_some_and(|w| w.starts_with('/'))
    };
    let default = files
        .lines()
        .find_map(|l| l.strip_prefix("default:"))
        .and_then(|v| php_version_hint(Some(v)));
    let selector = files.lines().any(|l| l == SELECTOR) && files.lines().any(lists);
    json!({ "default": default, "selector": selector, "selected": selected(files) })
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
    // A server without PHP Selector followed neither the choice nor a folder's line for one of
    // CloudLinux's packages, whichever server they came from.
    let unused = default.is_some() && server["selector"] != true;
    let mut folders = source["folders"].clone();
    let mut left = Vec::new();
    if unused {
        if let Some(chosen) = version(&source["selected"]) {
            left.push(format!("PHP {chosen} in {SELECTOR_DIR}/defaults.cfg"));
        }
        if let Some(folders) = folders.as_object_mut() {
            folders.retain(|folder, package| {
                let Some(package) = package.as_str().filter(|p| is_alt(p)) else {
                    return true;
                };
                let file = format!("{folder}/.htaccess");
                left.push(format!("{package} in {}", file.trim_start_matches('/')));
                false
            });
        }
    }
    let chosen = if source["selected"].is_null() {
        &server["selected"]
    } else {
        &source["selected"]
    };
    let chosen = version(chosen).filter(|_| !unused);
    let listed =
        |list: &str, name: &Value| source[list].as_array().is_some_and(|l| l.contains(name));
    let options_of = |v: &str| source["options"][v].as_object().filter(|o| !o.is_empty());
    let options = chosen.as_deref().and_then(options_of);
    let mut unsure = Vec::new();
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        // An alias serves its parent's site.
        let alias = d["kind"] == "alias";
        let site = if alias { &d["parent"] } else { &d["name"] };
        let (fixed, mut alt) = (listed("fixed", site), listed("alt", site));
        let mut named = version(&d["phpVersion"]);
        let without = site.as_str().and_then(|n| source["withoutAlt"].get(n));
        if let Some(without) = without.filter(|_| unused) {
            alt = false;
            named = version(without);
        }
        let own = named.is_some() && default.is_some() && named != default;
        let runs = match &chosen {
            Some(c) if !fixed && !own && (named.is_none() || default.is_some()) => {
                alt = true;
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
        if alt {
            d["phpAlt"] = json!(true);
            if let Some(options) = runs.as_deref().and_then(options_of) {
                d["phpIni"] = json!(options);
            }
        }
        d["phpVersion"] = json!(runs);
        if !alias
            && let Some(own) = d["name"].as_str().and_then(|n| source["own"].get(n))
            && own.is_object()
        {
            d["phpIni"] = own.clone();
        }
    }
    note_folders(read, &folders);
    if !left.is_empty() {
        read.note(
            "skipped",
            "php-selector-unused",
            format!(
                "these files choose a PHP version of CloudLinux, which the old server does not have, so nothing there followed them and each site keeps the version it ran on: {}",
                clip(&left.join(", "), 800)
            ),
        );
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

/// Names the folders below a site that ran another version than the site, each by the package of its
/// `.htaccess`: a site has one version here.
fn note_folders(read: &mut ReadResult, folders: &Value) {
    let domains = read.plan["domains"].as_array().cloned().unwrap_or_default();
    let mut other = Vec::new();
    for (folder, package) in folders.as_object().into_iter().flatten() {
        let serves = |d: &&Value| {
            let root = d["docRoot"].as_str().unwrap_or_default();
            folder == root || formats::under(folder, root).is_some()
        };
        let depth = |d: &&Value| d["docRoot"].as_str().map_or(0, str::len);
        let Some(site) = domains.iter().filter(serves).max_by_key(depth) else {
            continue;
        };
        let ran = php_version_hint(package.as_str());
        if site["docRoot"] != **folder
            && site["phpVersion"].is_string()
            && site["phpVersion"].as_str() != ran.as_deref()
        {
            let runs = site["phpVersion"].as_str().unwrap_or_default();
            other.push(format!(
                "{folder} (PHP {}, here {runs})",
                ran.unwrap_or_default()
            ));
        }
    }
    if !other.is_empty() {
        read.note(
            "review",
            "php-version-differs",
            format!(
                "these folders chose a PHP version of their own at the source, and here each runs the version of its site: {}; make a subdomain for a folder that needs its old version",
                clip(&other.join(", "), 800)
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
        "short_open_tag" => "Off",
        "allow_url_fopen" | "file_uploads" => "On",
        // PHP ships with an empty list.
        "disable_functions" | "disable_classes" => "",
        // `E_ALL & ~E_DEPRECATED & ~E_STRICT`, and since PHP 8.4 without the last. A site whose
        // server hid more would print notices into its pages.
        "error_reporting" => return !["", "22527", "24575"].contains(&value),
        // Empty is a value too: the browser then takes the one a page names itself.
        "default_charset" => return !value.eq_ignore_ascii_case("UTF-8"),
        _ => "UTC",
    };
    !value.is_empty() && value != shipped
}

/// What the old server set for every site on `version`. `php` is what it said of each version;
/// CloudLinux's own package of a version is `alt-<version>` there.
pub(super) fn server_wide(
    php: &Value,
    version: &str,
    alt: bool,
    upload_mb: u64,
) -> BTreeMap<String, String> {
    let (own, of_alt) = (
        php[version].as_object(),
        php[format!("alt-{version}")].as_object(),
    );
    let said = if alt { of_alt.or(own) } else { own.or(of_alt) };
    said.into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .filter(|(key, value)| changed(key, value, upload_mb))
        .collect()
}

/// Gives each site what its old server set for every site on that PHP version ([`server_wide`]),
/// where the site has no value of its own. A site's own list of functions it may not call adds to
/// the server's, as in PHP-FPM.
pub(super) fn inherit(read: &mut ReadResult, php: &Value, upload_mb: u64) {
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        let alt = d
            .as_object_mut()
            .is_some_and(|d| d.remove("phpAlt").is_some());
        let Some(version) = d["phpVersion"].as_str().filter(|_| d["kind"] != "alias") else {
            continue;
        };
        for (key, value) in server_wide(php, version, alt, upload_mb) {
            let own = d["phpIni"][&key].as_str();
            let value = match own {
                None => value,
                Some(own) if key == "disable_functions" => format!("{own},{value}"),
                Some(_) => continue,
            };
            d["phpIni"][key] = json!(value);
        }
    }
}

/// The settings that decide how PHP reads a program and what its texts and times mean.
const OF_CODE: [&str; 3] = ["short_open_tag", "default_charset", "date.timezone"];

/// Whether a program that stands after `before` in a shell command is run by the shell itself or by a
/// tool that hands on its words, such as `flock`. Behind any other program it is that one's argument,
/// which may have to stay one word.
fn runs_here(before: &str) -> bool {
    /// The tool, its options with a value of their own, and the words before the command.
    const TOOLS: [(&str, &str, usize); 11] = [
        ("env", "uC", 0),
        ("exec", "a", 0),
        ("flock", "wE", 1),
        ("ionice", "cn", 0),
        ("nice", "n", 0),
        ("nohup", "", 0),
        ("setsid", "", 0),
        ("stdbuf", "ioe", 0),
        ("sudo", "ugC", 0),
        ("time", "", 0),
        ("timeout", "ks", 1),
    ];
    let start = before.rfind([';', '&', '|', '(', '`', '\n']);
    let own = &before[start.map_or(0, |at| at + 1)..];
    // `sh -c "php …"`
    if let Some(shell) = own.strip_suffix(['"', '\'']) {
        return shell.trim_end().ends_with(" -c");
    }
    let mut words = own.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if matches!(word, "then" | "do" | "else" | "if" | "while" | "!" | "{") || word.contains('=')
        {
            continue;
        }
        let name = word.rsplit('/').next().unwrap_or(word);
        let Some((_, valued, count)) = TOOLS.iter().find(|(tool, ..)| *tool == name) else {
            return false;
        };
        while let Some(option) = words.next_if(|w| w.starts_with('-')) {
            let letter = option.strip_prefix('-').filter(|l| l.len() == 1);
            if letter.is_some_and(|l| valued.contains(l)) {
                words.next();
            }
        }
        words.by_ref().take(*count).for_each(drop);
    }
    true
}

/// Gives the tasks that run PHP what the old server's `php.ini` said of [`OF_CODE`]: the command
/// line reads neither a site's settings nor its `.user.ini`, so code after `<?` would be printed and
/// not run.
pub(super) fn task_settings(
    read: &mut ReadResult,
    php: &Value,
    os: &xpanel_os::types::XpanelOsProfile,
) {
    for here in os.php_versions() {
        let of_here = |v: &&String| {
            xpanel_os::validate::nearest_php_version(v, os.php_versions().iter().copied())
                == Some(*here)
        };
        let said = php[*here].as_object().or_else(|| {
            let versions = php.as_object()?;
            versions[versions.keys().find(of_here)?].as_object()
        });
        let (Some(said), Ok(program)) = (said, os.php_binary(here)) else {
            continue;
        };
        let plain = |c: char| c.is_ascii_alphanumeric() || "_-+./".contains(c);
        let options: String = OF_CODE
            .iter()
            .filter_map(|key| Some((key, said.get(*key)?.as_str()?)))
            .filter(|(key, value)| changed(key, value, 0) && value.chars().all(plain))
            .map(|(key, value)| format!("-d {key}={value} "))
            .collect();
        for job in read.plan["cronJobs"].as_array_mut().into_iter().flatten() {
            let command = job["command"].as_str().unwrap_or_default();
            let named = format!("{program} ");
            let mut here = String::new();
            let mut rest = command;
            while let Some(at) = rest.find(&named) {
                let (before, after) = rest.split_at(at + named.len());
                here.push_str(before);
                if runs_here(&here[..here.len() - named.len()]) {
                    here.push_str(&options);
                }
                rest = after;
            }
            here.push_str(rest);
            job["command"] = here.into();
        }
    }
}

/// The encoded files of each encoder for the plan: their number and the topmost folders that hold any.
pub(super) fn encoded_folders(files: &BTreeMap<(&'static str, String), u64>) -> Value {
    let mut found: BTreeMap<&str, (Vec<&str>, u64)> = BTreeMap::new();
    for ((encoder, folder), number) in files {
        let (folders, all) = found.entry(encoder).or_default();
        *all += number;
        let within = |top: &&str| *top == "." || Path::new(folder).starts_with(top);
        if !folders.iter().any(within) {
            folders.push(folder);
        }
    }
    json!(found)
}

/// An ending that not every panel gave to PHP. This server runs it as `.php`.
pub(super) const PHTML: &str = ".phtml";

/// Names the `.phtml` files of the sites where the old server did not run them (`ran`): what went out
/// as text there, also what a stranger once uploaded, runs here.
pub(super) fn phtml(read: &mut ReadResult, ran: Option<bool>) {
    let found = read.plan.as_object_mut().and_then(|p| p.remove("phtml"));
    let Some(found) = found.filter(|f| ran == Some(false) && f[PHTML].is_array()) else {
        return;
    };
    let folders: Vec<&str> = found[PHTML][0]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    read.note(
        "review",
        "phtml-runs-here",
        format!(
            "the old server sent .phtml files as text, and this server runs them as PHP; look through them before the site is served here, since a visitor may have uploaded one: {} (files: {})",
            clip(&folders.join(", "), 600),
            found[PHTML][1]
        ),
    );
}

/// The PHP versions of the sites that get ionCube's Loader with the account: it has files that need
/// it, and the source did not say that no PHP there runs them.
fn ioncube_versions(read: &ReadResult, facts: &Value) -> BTreeSet<String> {
    let refused = facts["loaders"]
        .as_array()
        .is_some_and(|l| l.iter().all(|name| name != php_directives::IONCUBE));
    if refused || read.plan["phpEncoded"][php_directives::IONCUBE].is_null() {
        return BTreeSet::new();
    }
    let domains = read.plan["domains"].as_array().into_iter().flatten();
    domains
        .filter_map(|d| d["phpVersion"].as_str())
        .filter(|version| v::ioncube_loader_made_for(version))
        .map(str::to_owned)
        .collect()
}

/// Names the encoded PHP files that no loader comes with the account for ([`extensions`], which runs
/// first). `facts` is what the source server said, or null: it knows whether a PHP program there runs
/// them. In doubt the files of Zend Guard ran there, since nobody makes its loader for a PHP version
/// that is still maintained.
pub(super) fn encoded(read: &mut ReadResult, facts: &Value) {
    let loader_comes = !ioncube_versions(read, facts).is_empty();
    let found = read
        .plan
        .as_object_mut()
        .and_then(|p| p.remove("phpEncoded"));
    let loaders = facts["loaders"].as_array();
    for (encoder, found) in found.iter().filter_map(Value::as_object).flatten() {
        if loader_comes && encoder == php_directives::IONCUBE {
            continue;
        }
        let ran = loaders.map_or(encoder == php_directives::ZEND_GUARD, |l| {
            l.iter().any(|name| name == encoder)
        });
        let folders: Vec<&str> = found[0]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let (folders, files) = (clip(&folders.join(", "), 600), &found[1]);
        let message = if ran || loaders.is_none() {
            format!(
                "PHP code in {folders} is encoded with {encoder} (files: {files}); it runs only with that encoder's loader, which this server does not have, so pages that use it stop working"
            )
        } else {
            format!(
                "PHP code in {folders} is encoded with {encoder} (files: {files}); the old server does not run it either"
            )
        };
        let code = if ran {
            "php-encoded-unrunnable"
        } else {
            "php-encoded"
        };
        read.note("partial", code, message);
    }
}

/// Tools of a developer: they slow a site down and none needs them.
const DEBUGGERS: &[&str] = &[
    "blackfire",
    "newrelic",
    "pcov",
    "tideways",
    "tideways_xhprof",
    "uopz",
    "xdebug",
    "xhprof",
];

/// `phpExtensions` of the plan: for each PHP version its sites ran on, the extensions of the old
/// server's PHP that not every PHP has, and ionCube's Loader where files of the account need it. The
/// API installs those this server lacks with the version.
pub(crate) fn extensions(read: &mut ReadResult, facts: &Value) {
    let newest = v::SUPPORTED_PHP_VERSIONS
        .last()
        .copied()
        .unwrap_or_default();
    let ran: BTreeSet<&str> = read.plan["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["phpVersion"].as_str())
        .collect();
    let ioncube = ioncube_versions(read, facts);
    let mut out = serde_json::Map::new();
    for version in ran {
        let mut names: BTreeSet<&str> = facts["phpModules"][version]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|m| !v::php_module_standard(newest, m) && !DEBUGGERS.contains(m))
            // The web server's own part, and a loader, which is named with the files that need it.
            .filter(|m| !matches!(*m, "litespeed" | "sourceguardian"))
            .collect();
        if ioncube.contains(version) {
            names.insert(v::IONCUBE_LOADER);
        }
        if !names.is_empty() {
            out.insert(version.to_owned(), json!(names));
        }
    }
    read.plan["phpExtensions"] = Value::Object(out);
}

/// Names the sites whose PHP code signs in to MySQL without a character set: it gets the one of the
/// server, so its letters come out wrong where the old server had another one than `here`.
pub(super) fn connections(read: &mut ReadResult, facts: &Value, here: Option<&str>) {
    let found = read
        .plan
        .as_object_mut()
        .and_then(|p| p.remove("phpNoCharset"));
    let sites: Vec<&str> = found
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let (Some(there), Some(here)) = (facts["databaseCharset"].as_str(), here) else {
        return;
    };
    // `utf8mb4` reads all that `utf8` wrote.
    let same = there == here || (there.starts_with("utf8") && here == "utf8mb4");
    if sites.is_empty() || same {
        return;
    }
    read.note(
        "partial",
        "database-connection-charset",
        Notice::with(
            format!(
                "PHP code in {} opens its database without naming a character set; the old server then used {there}, this one uses {here}, so letters other than English ones can come out wrong until the code runs this after it connects:",
                clip(&sites.join(", "), 600)
            ),
            &[format!("SET NAMES {there};")],
            100,
        ),
    );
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

    #[test]
    fn phtml_files_are_named_only_where_the_old_server_sent_them_as_text() {
        let named = |ran: Option<bool>| {
            let mut read = ReadResult {
                plan: json!({ "phtml": { ".phtml": [["public_html/up", "public_html/img"], 3] }, "warnings": [] }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            phtml(&mut read, ran);
            assert!(read.plan.get("phtml").is_none());
            read.unmapped
        };
        let said = named(Some(false));
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0]["code"], "phtml-runs-here");
        let said = said[0]["message"].as_str().unwrap();
        assert!(
            said.ends_with(": public_html/up, public_html/img (files: 3)"),
            "{said}"
        );
        assert!(named(Some(true)).is_empty());
        // Nobody could be asked: an archive says nothing about its server.
        assert!(named(None).is_empty());
    }

    #[test]
    fn encoded_code_is_named_by_what_the_old_server_did_with_it() {
        let named = |facts: Value| {
            let mut read = ReadResult {
                plan: json!({
                    "phpEncoded": { "Zend Guard": [["public_html/old"], 193], "ionCube": [["."], 1] },
                    "warnings": [],
                }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            encoded(&mut read, &facts);
            assert!(read.plan.get("phpEncoded").is_none());
            read.unmapped
                .iter()
                .map(|u| {
                    (
                        u["code"].as_str().unwrap().to_owned(),
                        u["message"].to_string(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let codes = |facts: Value| named(facts).into_iter().map(|(c, _)| c).collect::<Vec<_>>();
        // Nobody could be asked.
        assert_eq!(
            codes(Value::Null),
            ["php-encoded-unrunnable", "php-encoded"]
        );
        assert_eq!(
            codes(json!({ "loaders": ["ionCube"] })),
            ["php-encoded", "php-encoded-unrunnable"]
        );
        let dead = named(json!({ "loaders": [] }));
        assert!(
            dead.iter().all(
                |(code, said)| code == "php-encoded" && said.contains("does not run it either")
            ),
            "{dead:?}"
        );
        assert!(
            dead[0]
                .1
                .contains("public_html/old is encoded with Zend Guard (files: 193)")
        );
        assert!(dead[1].1.contains("PHP code in . is"));
    }

    #[test]
    fn files_of_ioncube_bring_its_loader_for_the_versions_it_is_made_for() {
        let read = |encoded: Value, facts: Value| {
            let mut read = ReadResult {
                plan: json!({ "phpEncoded": encoded, "domains": [
                    { "name": "a.example", "phpVersion": "8.3" }, { "name": "b.example", "phpVersion": "8.0" },
                    { "name": "static.example", "phpVersion": null },
                ] }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            extensions(&mut read, &facts);
            super::encoded(&mut read, &facts);
            (read.plan["phpExtensions"].clone(), read.unmapped.len())
        };
        let files = json!({ "ionCube": [["public_html/billing"], 636] });
        let there = json!({ "loaders": ["ionCube"], "phpModules": { "8.3": ["core", "imagick"] } });
        let comes = json!({ "8.3": ["imagick", "ioncube_loader"] });
        assert_eq!(read(files.clone(), there.clone()), (comes, 0));
        // An archive says nothing about its server, whose sites may have run them.
        let asked_nobody = read(files.clone(), Value::Null);
        assert_eq!(asked_nobody, (json!({ "8.3": ["ioncube_loader"] }), 0));
        // The old server did not run them, or has none: nothing comes for them.
        assert_eq!(read(files, json!({ "loaders": [] })), (json!({}), 1));
        assert_eq!(read(Value::Null, there).0, json!({ "8.3": ["imagick"] }));
    }

    #[test]
    fn a_connection_that_names_no_character_set_is_named_where_the_servers_differ() {
        let named = |there: Value, here: Option<&str>| {
            let mut read = ReadResult {
                plan: json!({ "phpNoCharset": ["public_html"], "warnings": [] }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            connections(&mut read, &json!({ "databaseCharset": there }), here);
            assert!(read.plan.get("phpNoCharset").is_none());
            read.unmapped.first().map(whole)
        };
        let said = named(json!("latin1"), Some("utf8mb4")).unwrap();
        assert!(
            said.contains("in public_html opens") && said.ends_with("\nSET NAMES latin1;"),
            "{said}"
        );
        assert_eq!(named(json!("utf8mb4"), Some("utf8mb4")), None);
        assert_eq!(named(json!("utf8mb3"), Some("utf8mb4")), None);
        assert_eq!(named(Value::Null, Some("utf8mb4")), None);
        assert_eq!(named(json!("latin1"), None), None);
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
        let server = json!({ "default": "7.4", "selector": true, "selected": null });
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
        let everybody = json!({ "default": "7.4", "selector": true, "selected": "7.2" });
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
        let server = json!({ "default": "7.4", "selector": true, "selected": null });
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
    fn the_source_server_names_its_versions_and_its_selector() {
        let conf = "---\ndefault: ea-php74\nea-php74: suphp\n";
        let list = "php 5.4 5.4.45 /opt/alt/php54/usr/bin/php-cgi\n";
        let set = "[global]\nselector=enabled\n[versions]\nphp=5.4\n[php5.4]\nmodules=json\n";
        for (files, selector) in [
            (format!("{conf}{list}{set}{SELECTOR}\n"), true),
            // Files another server left, and the program without a version to choose.
            (format!("{conf}{list}{set}"), false),
            (format!("{conf}{set}{SELECTOR}\n"), false),
        ] {
            assert_eq!(
                server_versions(&files),
                json!({ "default": "7.4", "selector": selector, "selected": "5.4" })
            );
        }
        assert_eq!(
            server_versions(""),
            json!({ "default": null, "selector": false, "selected": null })
        );
    }

    #[test]
    fn a_choice_of_cloudlinux_counts_only_where_the_old_server_has_it() {
        let mut php = account("[versions]\nphp = 5.6\n");
        php.folders.insert("alt".to_owned(), "alt-php72".to_owned());
        php.folders.insert(String::new(), "alt-php56".to_owned());
        php.fixed.insert("default.example".to_owned());
        php.alt.insert("default.example".to_owned());
        php.without_alt.insert("default.example".to_owned(), None);
        let (ran, codes) = runs(
            &php,
            json!({ "default": "7.4", "selector": false, "selected": null }),
        );
        assert_eq!(
            ran,
            versions([
                Some("7.4"),
                Some("7.4"),
                Some("8.1"),
                Some("7.4"),
                Some("7.4")
            ])
        );
        assert_eq!(codes, ["php-selector-unused"]);
        // A server whose own files could not be read says nothing against the choice.
        let (_, codes) = runs(
            &php,
            json!({ "default": null, "selector": false, "selected": null }),
        );
        assert!(
            !codes.contains(&"php-selector-unused".to_owned()),
            "{codes:?}"
        );
    }

    #[test]
    fn a_site_takes_what_its_old_server_set_for_every_site() {
        let os = xpanel_os::profiles::detect_os().unwrap();
        let [php82, php74] = ["8.2", "7.4"].map(|v| os.php_binary(v).unwrap());
        let mut read = ReadResult {
            plan: json!({ "domains": [
                { "name": "plain.example", "kind": "primary", "phpVersion": "8.2" },
                { "name": "own.example", "kind": "addon", "phpVersion": "8.2", "phpIni": { "memory_limit": "64M", "disable_functions": "mail" } },
                { "name": "alias.example", "kind": "alias", "phpVersion": "8.2" },
                { "name": "other.example", "kind": "addon", "phpVersion": "7.4" },
                { "name": "static.example", "kind": "addon", "phpVersion": null },
            ], "cronJobs": [
                { "schedule": "@daily", "command": format!("cd a && {php82} -q b.php") },
                { "schedule": "@daily", "command": format!("{php74} b.php") },
                { "schedule": "@daily", "command": format!("/usr/bin/flock -n -w 5 run.lock nice -n 5 {php82} b.php; sh -c '{php82} c.php'") },
                { "schedule": "@daily", "command": format!("A=1 flock -n run.lock /home/a/runner.sh {php82} /home/a 12") },
            ] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let php = json!({ "8.2": {
            "memory_limit": "257M", "max_execution_time": "300", "max_input_time": "60", "max_input_vars": "1000",
            "date.timezone": "PRC", "upload_max_filesize": "50M", "post_max_size": "2G", "session.gc_maxlifetime": "1440",
            "short_open_tag": "On", "default_charset": "", "allow_url_fopen": "Off", "file_uploads": "On", "error_reporting": "22519",
            "disable_functions": "exec,show_source", "disable_classes": "",
        }, "7.4": { "memory_limit": "128M", "date.timezone": "UTC", "short_open_tag": "Off", "default_charset": "UTF-8", "error_reporting": "22527" } });
        inherit(&mut read, &php, 128);
        let ini = |n: usize| read.plan["domains"][n]["phpIni"].clone();
        assert_eq!(
            ini(0),
            json!({ "memory_limit": "257M", "max_execution_time": "300", "date.timezone": "PRC", "post_max_size": "2G",
                "short_open_tag": "On", "default_charset": "", "allow_url_fopen": "Off", "error_reporting": "22519",
                "disable_functions": "exec,show_source" })
        );
        assert_eq!(ini(1)["memory_limit"], "64M");
        // PHP-FPM adds a pool's list to that of its server.
        assert_eq!(ini(1)["disable_functions"], "mail,exec,show_source");
        assert_eq!(ini(1)["date.timezone"], "PRC");
        assert!((2..5).all(|n| ini(n).as_object().is_none_or(|o| o.is_empty())));
        task_settings(&mut read, &php, &os);
        let command = |n: usize| read.plan["cronJobs"][n]["command"].as_str().unwrap();
        assert_eq!(
            command(0),
            format!(
                "cd a && {php82} -d short_open_tag=On -d default_charset= -d date.timezone=PRC -q b.php"
            )
        );
        assert_eq!(command(1), format!("{php74} b.php"));
        let options = "-d short_open_tag=On -d default_charset= -d date.timezone=PRC";
        assert_eq!(
            command(2),
            format!(
                "/usr/bin/flock -n -w 5 run.lock nice -n 5 {php82} {options} b.php; sh -c '{php82} {options} c.php'"
            )
        );
        // That program counts its arguments.
        assert_eq!(
            command(3),
            format!("A=1 flock -n run.lock /home/a/runner.sh {php82} /home/a 12")
        );
        let before = read.plan.clone();
        inherit(&mut read, &Value::Null, 128);
        assert_eq!(read.plan, before);
    }

    #[test]
    fn a_site_on_a_package_of_cloudlinux_takes_the_settings_of_that_package() {
        let mut php = account("");
        php.note("alt_php74.cfg", "max_input_vars = 9000\n");
        php.fixed.insert("default.example".to_owned());
        php.alt.insert("default.example".to_owned());
        let mut read = ReadResult {
            plan: json!({
                "domains": [
                    { "name": "default.example", "kind": "addon", "phpVersion": "7.4" },
                    { "name": "fpm.example", "kind": "addon", "phpVersion": "7.4" },
                    { "name": "old.example", "kind": "addon", "phpVersion": "5.4" },
                ],
                "phpSource": php.to_json(),
                "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        settle(&mut read, &json!({ "default": "8.1", "selected": null }));
        let said = json!({ "7.4": { "memory_limit": "256M" }, "alt-7.4": { "memory_limit": "512M" }, "alt-5.4": { "memory_limit": "64M" } });
        inherit(&mut read, &said, 128);
        let ini: Vec<&Value> = (0..3).map(|n| &read.plan["domains"][n]["phpIni"]).collect();
        assert_eq!(
            *ini[0],
            json!({ "max_input_vars": "9000", "memory_limit": "512M" })
        );
        assert_eq!(*ini[1], json!({ "memory_limit": "256M" }));
        assert_eq!(*ini[2], json!({ "memory_limit": "64M" }));
        assert!(!read.plan.to_string().contains("phpAlt"));
    }

    #[test]
    fn the_extensions_a_sites_php_had_beyond_every_php_go_with_the_plan() {
        let mut read = ReadResult {
            plan: json!({ "domains": [
                { "name": "old.example", "phpVersion": "5.6" }, { "name": "new.example", "phpVersion": "8.3" },
                { "name": "static.example", "phpVersion": null },
            ] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let facts = json!({ "phpModules": {
            "5.6": ["core", "mysqli", "mysql", "mcrypt", "xdebug", "sourceguardian"],
            "7.4": ["imagick"], "8.3": ["core", "curl", "sodium"],
        } });
        extensions(&mut read, &facts);
        // mysql is part of PHP 5 and gone from later versions, which its site may get here.
        assert_eq!(
            read.plan["phpExtensions"],
            json!({ "5.6": ["mcrypt", "mysql"] })
        );
        extensions(&mut read, &Value::Null);
        assert_eq!(read.plan["phpExtensions"], json!({}));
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
