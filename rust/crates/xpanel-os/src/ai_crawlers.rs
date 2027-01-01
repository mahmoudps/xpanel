//! The crawlers that collect pages to train AI models, by the name each one sends. The one list of
//! the product: nginx, the API and the pages read it from here.
//!
//! Not in it, because refusing them takes a site out of answers that name it: the crawlers of AI
//! search (`OAI-SearchBot`, `Claude-SearchBot`, `PerplexityBot`), the readers that fetch a page
//! because a person asked (`ChatGPT-User`, `Claude-User`, `Perplexity-User`), and the general
//! crawlers of search engines (`Googlebot`, `Applebot`).

#[derive(serde::Serialize)]
pub struct AiCrawler {
    /// The word in `User-Agent`.
    pub name: &'static str,
    pub operator: &'static str,
    /// Where the operator says so; `None` where it publishes no page that could be read.
    pub page: Option<&'static str>,
}

const fn crawler(
    name: &'static str,
    operator: &'static str,
    page: Option<&'static str>,
) -> AiCrawler {
    AiCrawler {
        name,
        operator,
        page,
    }
}

pub const AI_CRAWLERS: [AiCrawler; 8] = [
    crawler(
        "GPTBot",
        "OpenAI",
        Some("https://developers.openai.com/api/docs/bots"),
    ),
    crawler(
        "ClaudeBot",
        "Anthropic",
        Some("https://support.claude.com/en/articles/8896518"),
    ),
    crawler(
        "CCBot",
        "Common Crawl",
        Some("https://commoncrawl.org/ccbot"),
    ),
    crawler(
        "meta-externalagent",
        "Meta",
        Some("https://developers.facebook.com/docs/sharing/webmasters/web-crawlers"),
    ),
    crawler(
        "Amazonbot",
        "Amazon",
        Some("https://developer.amazon.com/amazonbot"),
    ),
    crawler(
        "MistralAI-Training",
        "Mistral AI",
        Some("https://docs.mistral.ai/robots"),
    ),
    crawler("AI2Bot", "Ai2", Some("https://allenai.org/crawler")),
    crawler("Bytespider", "ByteDance", None),
];

/// Words of `robots.txt` that no request carries, so a server cannot refuse them: the usual crawler
/// of the operator fetches the page, and the word decides what the page is used for.
pub const ROBOTS_ONLY: [&str; 2] = ["Google-Extended", "Applebot-Extended"];

/// The list as the API gives it.
pub fn listed() -> serde_json::Value {
    serde_json::json!({ "blocked": AI_CRAWLERS, "robotsOnly": ROBOTS_ONLY })
}

/// The pattern nginx compares with `User-Agent`.
pub fn pattern() -> String {
    let names: Vec<&str> = AI_CRAWLERS.iter().map(|c| c.name).collect();
    format!("~*\\b(?:{})\\b", names.join("|"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pattern_takes_training_crawlers_and_leaves_visitors_and_search() {
        let pattern = pattern();
        let taken = regex::RegexBuilder::new(pattern.strip_prefix("~*").unwrap())
            .case_insensitive(true)
            .build()
            .unwrap();
        for agent in [
            "Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko; compatible; GPTBot/1.2; +https://openai.com/gptbot)",
            "CCBot/2.0 (https://commoncrawl.org/faq/)",
            "meta-externalagent/1.1 (+https://developers.facebook.com/docs/sharing/webmasters/crawler)",
            "mozilla/5.0 (compatible; claudebot/1.0)",
        ] {
            assert!(taken.is_match(agent), "{agent}");
        }
        for agent in [
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/140.0 Safari/537.36",
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            "Mozilla/5.0 (compatible; OAI-SearchBot/1.0; +https://openai.com/searchbot)",
            "Mozilla/5.0 (compatible; ChatGPT-User/1.0; +https://openai.com/bot)",
            "Mozilla/5.0 (compatible; Claude-SearchBot/1.0)",
            "facebookexternalhit/1.1",
            "",
        ] {
            assert!(!taken.is_match(agent), "{agent}");
        }
    }
}
