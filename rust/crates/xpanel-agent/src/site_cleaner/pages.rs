//! A few pages of a website before and after a change, compared by what a visitor would notice.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::ports::{AccountRecord, DomainRecord, StateSnapshot};

const PAGES: usize = 5;
const PAGE_MAX: u64 = 2 << 20;
const WAIT: Duration = Duration::from_secs(20);
/// A page with fewer letters says little; its length is not compared.
const LETTERS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Page {
    path: String,
    status: u16,
    letters: usize,
    /// PHP or WordPress says on the page that it failed.
    broken: bool,
}

fn expression(text: &str) -> Regex {
    Regex::new(text).expect("the expression is valid")
}

/// How many letters a visitor reads on a page.
fn letters(html: &str) -> usize {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| {
        expression(r"(?is)<script\b.*?</script>|<style\b.*?</style>|<!--.*?-->|<[^>]*>")
    });
    let text = HIDDEN.replace_all(html, " ");
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

fn is_broken(html: &str) -> bool {
    static SAYS: LazyLock<Regex> = LazyLock::new(|| {
        expression(
            r"(?i)(?:fatal|parse) error(?:</b>)?:|there has been a critical error on this website|error establishing a database connection",
        )
    });
    SAYS.is_match(html)
}

/// Pages of the same website that its first page leads to.
fn links(html: &str, domain: &str) -> Vec<String> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| expression(r#"(?i)<a\b[^>]*?\bhref\s*=\s*["']([^"'#?]+)["']"#));
    let mut found = Vec::new();
    for link in LINK.captures_iter(html) {
        let link = &link[1];
        let own = ["https://", "http://", "//"].iter().find_map(|scheme| {
            let rest = link.strip_prefix(scheme)?;
            let host = rest.split('/').next()?;
            (host.trim_start_matches("www.") == domain).then(|| &rest[host.len()..])
        });
        let path = own.unwrap_or(link);
        let plain = path.starts_with('/')
            && !path.starts_with("//")
            && path.len() > 1
            && !path.contains("/wp-")
            && path.bytes().all(|b| b.is_ascii_graphic());
        if plain && !found.iter().any(|f| f == path) {
            found.push(path.to_owned());
        }
        if found.len() + 1 >= PAGES {
            break;
        }
    }
    found
}

/// Asks this server for one page. HTTP/1.0 has no parts of a body to put together.
pub(super) async fn get(domain: &str, port: u16, path: &str) -> Option<(u16, String)> {
    let request = format!(
        "GET {path} HTTP/1.0\r\nHost: {domain}\r\nX-Forwarded-Proto: https\r\n\
         User-Agent: Mozilla/5.0 (compatible; xPanel)\r\nCache-Control: no-cache\r\n\
         Connection: close\r\n\r\n"
    );
    let exchange = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        stream.write_all(request.as_bytes()).await?;
        let mut answer = Vec::new();
        stream.take(PAGE_MAX).read_to_end(&mut answer).await?;
        Ok::<_, std::io::Error>(answer)
    };
    let answer = tokio::time::timeout(WAIT, exchange).await.ok()?.ok()?;
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer.split_once("\r\n\r\n")?;
    let status = head.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()?;
    Some((status, body.to_owned()))
}

fn page(path: &str, status: u16, html: &str) -> Page {
    Page {
        path: path.to_owned(),
        status,
        letters: letters(html),
        broken: is_broken(html),
    }
}

/// The first page and a few it leads to; none when the website cannot be asked here.
pub(super) async fn read(
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
) -> Vec<Page> {
    let Some(port) = crate::site_health::port(snapshot, acc, domain) else {
        return Vec::new();
    };
    let Some((status, html)) = get(&domain.name, port, "/").await else {
        return Vec::new();
    };
    let mut pages = vec![page("/", status, &html)];
    for path in links(&html, &domain.name) {
        if let Some((status, html)) = get(&domain.name, port, &path).await {
            pages.push(page(&path, status, &html));
        }
    }
    pages
}

/// The same pages again, and the first of them that is worse than before.
pub(super) async fn worse(
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
    before: &[Page],
) -> Option<String> {
    let port = crate::site_health::port(snapshot, acc, domain)?;
    for was in before {
        let now = get(&domain.name, port, &was.path).await;
        let now = now.map(|(status, html)| page(&was.path, status, &html));
        if now.is_none_or(|now| is_worse(was, &now)) {
            return Some(was.path.clone());
        }
    }
    None
}

fn is_worse(was: &Page, now: &Page) -> bool {
    (was.status < 400 && now.status >= 400)
        || (was.status < 500 && now.status >= 500)
        || (now.broken && !was.broken)
        || (was.letters >= LETTERS && now.letters < was.letters / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_that_fails_or_loses_its_text_is_worse() {
        let long = format!(
            "<p>{}</p><script>{}</script>",
            "word ".repeat(100),
            "x".repeat(999)
        );
        let was = page("/", 200, &long);
        assert_eq!((was.letters, was.broken), (400, false));
        assert!(!is_worse(
            &was,
            &page("/", 200, &long.replacen("word", "other", 9))
        ));
        for (status, html) in [
            (500, long.as_str()),
            (404, long.as_str()),
            (200, "<b>Fatal error</b>: Uncaught"),
            (200, "<p>short</p>"),
        ] {
            assert!(is_worse(&was, &page("/", status, html)), "{status} {html}");
        }
        let empty = page("/", 200, "<p>a</p>");
        assert!(!is_worse(&empty, &page("/", 200, "")));
    }

    #[test]
    fn only_pages_of_the_same_website_are_read() {
        let html = r#"<a class="x" href="https://www.a.test/about/">a</a><a href='/shop'>s</a>
            <a href="/shop">s</a><a href="https://b.test/x">b</a><a href="/wp-admin/">w</a>
            <a href="mailto:a@a.test">m</a><a href="/q?a=1">q</a><a href="//c.test/">c</a>"#;
        assert_eq!(links(html, "a.test"), ["/about/", "/shop"]);
        let many: String = (0..20).map(|n| format!("<a href=\"/{n}\">")).collect();
        assert_eq!(links(&many, "a.test").len(), PAGES - 1);
    }
}
