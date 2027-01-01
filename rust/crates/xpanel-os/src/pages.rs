//! The pages the panel's own ports answer with where neither the panel nor a service has one:
//! refused, missing and failed requests, and the panel while it is closed. One frame draws them
//! and the few pages the API makes itself. It names no product, asks for no other file and runs no
//! script, so it also serves while everything behind nginx is away.
//!
//! nginx reads the pages of the statuses from the release: `apps/ui/public/_pages` holds them as
//! this module writes them.

use xpanel_core::i18n::{Locale, msgid, translator};

use crate::validate::page_text_escape;

/// Where nginx finds the pages, below the root of the built interface.
const FOLDER: &str = "/_pages";
/// The headers of every page: nothing loads, nothing is kept, no other site frames it.
pub const PAGE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// What no page of the panel asks a browser for.
pub const PERMISSIONS_POLICY: &str = "camera=(), geolocation=(), microphone=(), payment=(), usb=()";

const STYLE: &str = include_str!("pages.css");

/// The line drawing at the head of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Symbol {
    /// Nothing is there.
    Missing,
    /// It does not open for this reader.
    Locked,
    /// Later it does.
    Wait,
    /// Something is wrong with what was sent or made.
    Fault,
    /// It worked, or it waits for a button.
    Ready,
}

impl Symbol {
    fn paths(self) -> &'static str {
        match self {
            Self::Missing => r#"<circle cx="11" cy="11" r="7"/><path d="m20 20-4-4M8.5 11h5"/>"#,
            Self::Locked => {
                r#"<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>"#
            }
            Self::Wait => r#"<circle cx="12" cy="12" r="8"/><path d="M12 7.5V12l3 2"/>"#,
            Self::Fault => r#"<path d="M12 4 3 20h18zM12 10v4M12 17v.01"/>"#,
            Self::Ready => {
                r#"<circle cx="12" cy="12" r="8"/><path d="m8.5 12.5 2.5 2.5 4.5-5.5"/>"#
            }
        }
    }
}

/// What a page says in one language. `body` and `action` are HTML.
pub struct Words {
    pub locale: Locale,
    pub title: String,
    pub body: String,
    pub action: String,
}

/// A page in the languages of `words`: the first one shows, and a link in it leads to the other.
/// `code` is the HTTP status a reader can name to the administrator.
pub fn page(
    symbol: Symbol,
    code: Option<u16>,
    reload_secs: Option<u32>,
    words: &[Words],
) -> String {
    let direction = |locale: Locale| if locale == Locale::Ar { "rtl" } else { "ltr" };
    let first = &words[0];
    let refresh = reload_secs
        .map(|secs| format!("<meta http-equiv=\"refresh\" content=\"{secs}\">\n"))
        .unwrap_or_default();
    let code = code
        .map(|code| format!("<p class=\"code\"><bdi dir=\"ltr\">HTTP {code}</bdi></p>\n"))
        .unwrap_or_default();
    let article = |shown: bool, one: &Words| {
        let lang = one.locale.as_str();
        let other = words.iter().find(|w| w.locale != one.locale);
        let switch = other
            .map(|w| {
                let (lang, dir) = (w.locale.as_str(), direction(w.locale));
                let name = if w.locale == Locale::Ar { "العربية" } else { "English" };
                format!("<a class=\"switch\" href=\"#{lang}\" lang=\"{lang}\" dir=\"{dir}\">{name}</a>\n")
            })
            .unwrap_or_default();
        format!(
            "<article id=\"{lang}\" lang=\"{lang}\" dir=\"{}\"{}>\n<div class=\"head\"><svg viewBox=\"0 0 24 24\" aria-hidden=\"true\">{}</svg>{switch}</div>\n<h1>{}</h1>\n{}{}{code}</article>\n",
            direction(one.locale),
            if shown { "" } else { " class=\"other\"" },
            symbol.paths(),
            page_text_escape(&one.title),
            one.body,
            one.action,
        )
    };
    // The one that waits stands first: only what follows an element can hide while it is the target.
    let articles: String = words[1..]
        .iter()
        .map(|w| article(false, w))
        .chain([article(true, first)])
        .collect();
    format!(
        "<!doctype html>\n<html lang=\"{}\" dir=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<meta name=\"robots\" content=\"noindex\">\n{refresh}<title>{}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n<main>\n{articles}</main>\n</body>\n</html>\n",
        first.locale.as_str(),
        direction(first.locale),
        page_text_escape(&first.title),
    )
}

/// A paragraph of a page in the reader's language. `code` replaces `{name}` with a command.
pub fn paragraph(locale: Locale, text: &str, code: &[(&str, &str)]) -> String {
    let mut html = page_text_escape(&translator(locale).t(text));
    for (name, command) in code {
        let shown = format!("<code dir=\"ltr\">{}</code>", page_text_escape(command));
        html = html.replace(&format!("[{name}]"), &shown);
    }
    format!("<p>{html}</p>\n")
}

/// The page of a public link, in the reader's language first. `button` sends the page's address back
/// as a POST: a program that only follows links changes nothing.
pub fn link_page(
    symbol: Symbol,
    code: Option<u16>,
    locale: Locale,
    title: &str,
    text: Option<&str>,
    button: Option<&str>,
) -> String {
    let other = if locale == Locale::Ar {
        Locale::En
    } else {
        Locale::Ar
    };
    let words = [locale, other].map(|locale| Words {
        locale,
        title: translator(locale).t(title),
        body: text.map(|text| paragraph(locale, text, &[])).unwrap_or_default(),
        action: button
            .map(|name| {
                let name = page_text_escape(&translator(locale).t(name));
                format!("<form method=\"post\"><button class=\"button\" type=\"submit\">{name}</button></form>\n")
            })
            .unwrap_or_default(),
    });
    page(symbol, code, None, &words)
}

/// The page a website shows a visitor while the server is under attack, `first` its language. It
/// works out an answer that takes a program longer than it is worth, and opens the site.
pub fn visitor_page(first: Locale) -> String {
    let other = if first == Locale::Ar {
        Locale::En
    } else {
        Locale::Ar
    };
    let words = [first, other].map(|locale| Words {
        locale,
        title: translator(locale).t(msgid("One moment, we are checking your browser")),
        body: paragraph(
            locale,
            msgid("This website is protecting itself from an attack. It opens by itself in a few seconds, and you will not be asked again for some hours."),
            &[],
        ),
        action: format!(
            "<noscript>{}</noscript>\n",
            paragraph(
                locale,
                msgid("Turn on JavaScript and cookies in your browser to open the website."),
                &[],
            )
        ),
    });
    page(Symbol::Wait, None, None, &words).replace(
        "</body>",
        &format!(
            "<script>\n{}</script>\n</body>",
            include_str!("visitor_check.js")
        ),
    )
}

/// The page that signs a person in to WordPress from a link of the panel, and says why when it
/// cannot. Its script reads the language and the secret from the link.
pub fn site_sign_in_page(locales: [Locale; 2]) -> String {
    let words = locales.map(|locale| Words {
        locale,
        title: translator(locale).t(msgid("Opening WordPress")),
        body: paragraph(locale, msgid("You are being signed in. This takes a few seconds."), &[]),
        action: format!(
            "<div class=\"failed\" role=\"alert\" data-title=\"{}\" hidden>{}</div>\n<noscript>{}</noscript>\n",
            page_text_escape(&translator(locale).t(msgid("WordPress was not opened"))),
            paragraph(
                locale,
                msgid("Close this page and open WordPress from the panel again."),
                &[],
            ),
            paragraph(locale, msgid("Turn on JavaScript in your browser to be signed in."), &[]),
        ),
    });
    page(Symbol::Wait, None, None, &words).replace(
        "</body>",
        &format!(
            "<script>\n{}</script>\n</body>",
            include_str!("site_sign_in.js")
        ),
    )
}

/// The one thing to do next.
#[derive(Clone, Copy)]
enum Next {
    Start,
    Again,
}

struct Status {
    code: u16,
    symbol: Symbol,
    title: &'static str,
    text: &'static [&'static str],
    next: Next,
}

const CLOSED_TITLE: &str = msgid("The panel is closed for a moment");
const CLOSED_TEXT: [&str; 2] = [
    msgid(
        "It is starting, or the server is being updated or recovered. This page tries again every 10 seconds. Websites and mail do not depend on the panel.",
    ),
    msgid(
        "For the server's administrator: if it stays closed for 15 minutes, run [status] as root on the server. If an update was cut, [recover] shows how it ends.",
    ),
];
const COMMANDS: [(&str, &str); 2] = [
    ("status", "xpanel-ctl status"),
    ("recover", "xpanel-ctl recover"),
];

const STATUSES: [Status; 13] = [
    Status {
        code: 400,
        symbol: Symbol::Fault,
        title: msgid("The request could not be read"),
        text: &[msgid(
            "The browser sent something the server does not understand. Open the address again. If this page stays, delete the cookies of this address.",
        )],
        next: Next::Start,
    },
    Status {
        code: 401,
        symbol: Symbol::Locked,
        title: msgid("Sign-in is needed"),
        text: &[msgid(
            "This address asks for a user name and a password before it opens.",
        )],
        next: Next::Again,
    },
    Status {
        code: 403,
        symbol: Symbol::Locked,
        title: msgid("Access is not allowed"),
        text: &[msgid(
            "The server does not open this address for you. Ask its administrator for access.",
        )],
        next: Next::Again,
    },
    Status {
        code: 404,
        symbol: Symbol::Missing,
        title: msgid("Page not found"),
        text: &[msgid(
            "There is nothing at this address. Check how it is written, or go on from the start page.",
        )],
        next: Next::Start,
    },
    Status {
        code: 405,
        symbol: Symbol::Fault,
        title: msgid("This cannot be done here"),
        text: &[msgid(
            "The address exists, but it does not take this kind of request.",
        )],
        next: Next::Start,
    },
    Status {
        code: 413,
        symbol: Symbol::Fault,
        title: msgid("The file is too large"),
        text: &[msgid(
            "What you sent is larger than the server takes at once. Choose a smaller file, or send it in parts.",
        )],
        next: Next::Again,
    },
    Status {
        code: 414,
        symbol: Symbol::Fault,
        title: msgid("The address is too long"),
        text: &[msgid("Shorten it, or go on from the start page.")],
        next: Next::Start,
    },
    Status {
        code: 421,
        symbol: Symbol::Missing,
        title: msgid("No service under this name"),
        text: &[msgid(
            "This port answers only the names of this server that use the service. Check the name in the address.",
        )],
        next: Next::Again,
    },
    Status {
        code: 429,
        symbol: Symbol::Wait,
        title: msgid("Too many requests"),
        text: &[msgid("Wait a minute, then try again.")],
        next: Next::Again,
    },
    Status {
        code: 500,
        symbol: Symbol::Fault,
        title: msgid("The page could not be made"),
        text: &[msgid(
            "Something failed on the server. Try again. If it happens again, tell the server's administrator the address and the time.",
        )],
        next: Next::Again,
    },
    Status {
        code: 502,
        symbol: Symbol::Wait,
        title: CLOSED_TITLE,
        text: &CLOSED_TEXT,
        next: Next::Again,
    },
    Status {
        code: 503,
        symbol: Symbol::Wait,
        title: CLOSED_TITLE,
        text: &CLOSED_TEXT,
        next: Next::Again,
    },
    Status {
        code: 504,
        symbol: Symbol::Wait,
        title: msgid("The answer takes too long"),
        text: &[msgid(
            "The server may still finish what you asked for. Look at the result before you do it again.",
        )],
        next: Next::Again,
    },
];

fn status_words(status: &Status, locale: Locale) -> Words {
    let t = translator(locale);
    let (href, label) = match status.next {
        Next::Start => ("/", msgid("Open the start page")),
        Next::Again => ("", msgid("Try again")),
    };
    Words {
        locale,
        title: t.t(status.title),
        body: status
            .text
            .iter()
            .map(|text| paragraph(locale, text, &COMMANDS))
            .collect(),
        action: format!(
            "<p><a class=\"button\" href=\"{href}\">{}</a></p>\n",
            page_text_escape(&t.t(label))
        ),
    }
}

/// Every page of a status, by its path below the root of the built interface.
pub fn status_pages() -> Vec<(String, String)> {
    let mut pages = Vec::new();
    for status in &STATUSES {
        for [first, other] in [[Locale::En, Locale::Ar], [Locale::Ar, Locale::En]] {
            let words = [first, other].map(|locale| status_words(status, locale));
            // The panel is back by itself, and its page leads there.
            let reload = matches!(status.code, 502 | 503).then_some(10);
            pages.push((
                format!("{FOLDER}/{}/{}.html", first.as_str(), status.code),
                page(status.symbol, Some(status.code), reload, &words),
            ));
        }
    }
    pages
}

/// The `error_page` lines of the panel's servers. nginx takes them from the server only where a
/// location has none of its own, so such a location repeats them.
pub fn nginx_error_pages(indent: &str) -> String {
    let codes: Vec<String> = STATUSES.iter().map(|s| s.code.to_string()).collect();
    format!(
        "{indent}error_page {} {FOLDER}/en/$status.html;\n{indent}error_page 494 =400 {FOLDER}/en/$status.html;\n",
        codes.join(" ")
    )
}

/// What a server of nginx needs to answer with these pages; `ui` is the built interface.
pub fn nginx_page_server(ui: &str) -> String {
    format!(
        "{}    location ^~ {FOLDER}/ {{
        internal;
        root {ui};
        if ($http_accept_language ~* \"^ar\") {{ rewrite ^{FOLDER}/en/(.*)$ {FOLDER}/ar/$1 last; }}
        add_header Cache-Control \"no-store\" always;
        add_header Vary \"Accept-Language\" always;
        add_header X-Content-Type-Options nosniff always;
        add_header Referrer-Policy \"no-referrer\" always;
        add_header Permissions-Policy \"{PERMISSIONS_POLICY}\" always;
        add_header Cross-Origin-Opener-Policy \"same-origin\" always;
        add_header Cross-Origin-Resource-Policy \"same-origin\" always;
        add_header Content-Security-Policy \"{PAGE_CSP}\" always;
    }}
",
        nginx_error_pages("    ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// `XPANEL_WRITE_PAGES=1 cargo test -p xpanel-os pages` writes the files nginx serves.
    #[test]
    fn the_served_pages_are_the_ones_this_module_makes() {
        let public = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../apps/ui/public");
        for (path, html) in status_pages() {
            let file = public.join(path.trim_start_matches('/'));
            if std::env::var_os("XPANEL_WRITE_PAGES").is_some() {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, &html).unwrap();
            }
            assert!(
                std::fs::read_to_string(&file).is_ok_and(|saved| saved == html),
                "{path} is out of date: run XPANEL_WRITE_PAGES=1 cargo test -p xpanel-os pages"
            );
        }
    }

    #[test]
    fn each_page_speaks_both_languages_and_asks_for_nothing_else() {
        for (path, html) in status_pages() {
            let first = if path.contains("/ar/") { "ar" } else { "en" };
            assert!(html.contains(&format!("<html lang=\"{first}\"")), "{path}");
            for lang in ["en", "ar"] {
                assert_eq!(html.matches(&format!("<article id=\"{lang}\"")).count(), 1);
                assert_eq!(html.matches(&format!("href=\"#{lang}\"")).count(), 1);
            }
            for outside in [
                "src=", "url(", "<script", "<link", "http://", "https://", "Panel<", "[status]",
            ] {
                assert!(!html.contains(outside), "{path} holds {outside}");
            }
            assert!(html.len() < 8 * 1024, "{path} has {} bytes", html.len());
        }
    }

    #[test]
    fn every_text_has_its_arabic() {
        let missing = xpanel_core::i18n::untranslated_marked_messages(include_str!("pages.rs"));
        assert!(missing.is_empty(), "{missing:#?}");
    }
}
