//! What the handler lines of a cPanel account's `.htaccess` files say of PHP. cPanel gives a site
//! that does not run on PHP-FPM its version by such a line, a customer can write one by hand, and
//! the line wins over cPanel's own record. The same lines switch PHP off in a folder of uploads, or
//! give it files that do not end in `.php`.

use super::php_directives::{php_module, runs_php};
use super::*;

/// The lines a folder gets where its old server ran no PHP: the site's PHP would answer there.
const OFF: &str = "\n# The old server ran no PHP in this folder\n<FilesMatch \"\\.ph(p|tml)$\">\nRequire all denied\n</FilesMatch>\n";

/// Whether PHP does not run under `handler`. One of an unknown name can be a PHP of the
/// customer's own (`php5-cgi`, `fcgid-script`), so it says nothing.
fn stops_php(handler: &str) -> bool {
    ["cgi-script", "default-handler"]
        .iter()
        .any(|h| handler.eq_ignore_ascii_case(h))
}

/// The handler lines of one folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Handlers {
    /// The version its PHP ran on, as cPanel names it (`ea-php81`, `alt-php74`).
    pub(super) package: Option<String>,
    /// PHP did not run here.
    pub(super) off: bool,
    /// The other endings that ran as PHP, such as `html`.
    pub(super) others: Vec<String>,
}

/// `ea-php81` of `application/x-httpd-ea-php81___lsphp`; None for a handler that names no version.
fn package(handler: &str) -> Option<String> {
    static NAMED: OnceLock<Regex> = OnceLock::new();
    let found = re(&NAMED, r"(?i)(ea-|alt-)?php-?(\d)\.?(\d)").captures(handler)?;
    let kind = found.get(1).map_or("ea-", |k| k.as_str());
    Some(format!(
        "{}php{}{}",
        kind.to_lowercase(),
        &found[2],
        &found[3]
    ))
}

/// The endings after the first word of `rest`, as Apache compares them.
fn endings<'a>(words: impl Iterator<Item = &'a str>) -> Vec<String> {
    words
        .map(|w| {
            w.trim_matches('"')
                .trim_start_matches('.')
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Reads one `.htaccess`. A line counts where it holds for the whole folder, and a `SetHandler`
/// also in a section for the PHP files; the last one wins.
pub(super) fn read(text: &str) -> Handlers {
    let mut said = Handlers::default();
    // Each open section: whether its lines hold for the folder, and whether it names PHP files.
    let mut open: Vec<(bool, bool)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with("</") {
            open.pop();
            continue;
        }
        if let Some(section) = line.strip_prefix('<') {
            let (name, arg) = section
                .trim_end_matches('>')
                .split_once(char::is_whitespace)
                .unwrap_or((section, ""));
            let files =
                name.eq_ignore_ascii_case("filesmatch") || name.eq_ignore_ascii_case("files");
            let taken =
                name.eq_ignore_ascii_case("ifmodule") && !arg.starts_with('!') && !php_module(arg);
            open.push((taken, files && arg.to_ascii_lowercase().contains("php")));
            continue;
        }
        let whole = open.iter().all(|(taken, _)| *taken);
        let of_php = open.iter().all(|(taken, php)| *taken || *php);
        let mut words = line.split_ascii_whitespace();
        match words
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "sethandler" if of_php => {
                let handler = words.next().unwrap_or_default();
                if runs_php(handler) {
                    said.package = package(handler).or(said.package);
                    said.off = false;
                } else if whole && stops_php(handler) {
                    said.off = true;
                }
            }
            "addhandler" if whole => {
                let handler = words.next().unwrap_or_default();
                let mut of = endings(words);
                let php = of.iter().any(|e| e == "php");
                if runs_php(handler) {
                    if php {
                        said.package = package(handler).or(said.package);
                        said.off = false;
                    }
                    of.retain(|e| !e.starts_with("ph") && !said.others.contains(e));
                    said.others.append(&mut of);
                } else {
                    said.off |= php && stops_php(handler);
                }
            }
            "removehandler" if whole => {
                let gone = endings(words);
                said.others.retain(|e| !gone.contains(e));
                said.off |= gone.iter().any(|e| e == "php");
            }
            _ => {}
        }
    }
    said
}

/// The `.htaccess` of `folder` for this server, after noting what its handlers say.
pub(super) fn note(s: &mut ReadState, folder: &str, bytes: Vec<u8>) -> Vec<u8> {
    let said = read(&String::from_utf8_lossy(&bytes));
    if let Some(package) = said.package {
        s.php.folders.insert(folder.to_owned(), package);
    }
    if !said.others.is_empty() && s.php.others.len() < PHP_NAMED {
        let endings: Vec<String> = said.others.iter().map(|e| format!(".{e}")).collect();
        let named = format!("{} in {folder}", clip(&endings.join(" "), 80));
        s.php.others.push(named);
    }
    // Under PHP-FPM these lines did nothing.
    if !said.off || s.on_fpm(folder) || bytes.ends_with(OFF.as_bytes()) {
        return bytes;
    }
    if s.php.off.len() < PHP_NAMED {
        s.php.off.push(folder.to_owned());
    }
    [bytes.as_slice(), OFF.as_bytes()].concat()
}

/// What the review says of the folders [`note`] saw.
pub(super) fn notices(s: &mut ReadState) {
    let list = |names: &[String]| clip(&names.join(", "), 600);
    if !s.php.off.is_empty() {
        let message = format!(
            "the old server ran no PHP in these folders, and this server refuses the PHP files there: {}",
            list(&s.php.off)
        );
        s.warn("htaccess-php-off", message, None);
    }
    if !s.php.others.is_empty() {
        let message = format!(
            "the old server ran files with these endings as PHP; this server runs .php and .phtml and sends the others as they are, with any PHP code in them, so rename the ones that hold code before the site is served: {}",
            list(&s.php.others)
        );
        s.warn("php-other-endings", message, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handler_lines_of_a_folder_say_its_version_and_where_php_was_off() {
        let said = |package: Option<&str>, off: bool, others: &[&str]| Handlers {
            package: package.map(str::to_owned),
            off,
            others: others.iter().map(|o| (*o).to_owned()).collect(),
        };
        for (text, want) in [
            // cPanel's own block, and the one CloudLinux documents.
            (
                "# php -- BEGIN cPanel-generated handler, do not edit\n<IfModule mime_module>\n  AddHandler application/x-httpd-ea-php81 .php .php8 .phtml\n</IfModule>\n",
                said(Some("ea-php81"), false, &[]),
            ),
            (
                "<FilesMatch \"\\.(php4|php5|php|phtml)$\">\nSetHandler application/x-httpd-alt-php74___lsphp\n</FilesMatch>\n",
                said(Some("alt-php74"), false, &[]),
            ),
            (
                "AddHandler application/x-httpd-php56 .php .HTML htm\n",
                said(Some("ea-php56"), false, &["html", "htm"]),
            ),
            (
                "AddHandler application/x-httpd-php .php\n",
                said(None, false, &[]),
            ),
            // Folders of uploads.
            ("RemoveHandler .php .phtml\n", said(None, true, &[])),
            (
                "Options -ExecCGI\nAddHandler cgi-script .php .pl\n",
                said(None, true, &[]),
            ),
            ("SetHandler none\n", said(None, false, &[])),
            (
                "AddHandler php5-cgi .php\nAction php5-cgi /cgi-bin/php5.cgi\n",
                said(None, false, &[]),
            ),
            ("SetHandler default-handler\n", said(None, true, &[])),
            // The last line wins, and one for other files or another server says nothing.
            (
                "RemoveHandler .php\nAddHandler application/x-httpd-ea-php74 .php\n",
                said(Some("ea-php74"), false, &[]),
            ),
            (
                "<Files up.cgi>\nSetHandler cgi-script\n</Files>\n<IfModule mod_php5.c>\nRemoveHandler .php\n</IfModule>\nAddHandler cgi-script .pl\n",
                said(None, false, &[]),
            ),
        ] {
            assert_eq!(read(text), want, "{text}");
        }
    }
}
