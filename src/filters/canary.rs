//! Canaries: a short fixed set of requests every new engine is tried on before it goes live.
//!
//! A list can change in a way that still parses and still has plenty of rules, yet no longer blocks
//! the ads everybody knows, or suddenly blocks plain pages. The shape checks can't see that; these can.
//! Each "must block" canary belongs to one list and is only tried when that list is in the engine, so
//! switching EasyList off never fails a rebuild. The "must not block" canaries are tried on every engine,
//! custom lists included.

use adblock::request::Request;
use adblock::Engine;

pub struct Canary {
    /// The list that must block it, or `None` for a request no engine may block.
    pub list: Option<&'static str>,
    pub url: &'static str,
    pub source: &'static str,
    pub kind: &'static str,
    pub block: bool,
}

pub const CANARIES: &[Canary] = &[
    // Google's ad script, loaded by a third-party page: the best known ad request on the web.
    Canary {
        list: Some("easylist"),
        url: "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
        source: "https://www.example.com/article",
        kind: "script",
        block: true,
    },
    // Google Analytics, loaded by a third-party page: the best known tracker.
    Canary {
        list: Some("easyprivacy"),
        url: "https://www.google-analytics.com/analytics.js",
        source: "https://www.example.com/article",
        kind: "script",
        block: true,
    },
    // StevenBlack's hosts list is ad and malware servers by name; Google's ad server is on it.
    Canary {
        list: Some("stevenblack"),
        url: "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
        source: "https://www.example.com/article",
        kind: "script",
        block: true,
    },
    // Plain pages and a site's own files must always load.
    Canary {
        list: None,
        url: "https://www.wikipedia.org/",
        source: "https://www.wikipedia.org/",
        kind: "document",
        block: false,
    },
    Canary {
        list: None,
        url: "https://en.wikipedia.org/wiki/Main_Page",
        source: "https://en.wikipedia.org/wiki/Main_Page",
        kind: "document",
        block: false,
    },
    Canary {
        list: None,
        url: "https://www.example.com/static/app.js",
        source: "https://www.example.com/",
        kind: "script",
        block: false,
    },
    Canary {
        list: None,
        url: "https://upload.wikimedia.org/wikipedia/commons/a/a9/Example.jpg",
        source: "https://en.wikipedia.org/wiki/Example",
        kind: "image",
        block: false,
    },
];

/// Tries every canary that applies to an engine built from `lists` (list ids). Returns the first one
/// that failed, in plain words for the debug log.
pub fn run(engine: &Engine, lists: &[&str]) -> Result<(), String> {
    for c in CANARIES {
        if let Some(list) = c.list {
            if !lists.contains(&list) {
                continue;
            }
        }
        let req = Request::new(c.url, c.source, c.kind, "GET")
            .map_err(|_| format!("canary address {} can't be read", c.url))?;
        let blocked = engine.check_network_request(&req).should_block();
        if blocked != c.block {
            return Err(if c.block {
                format!(
                    "{} no longer blocks {}",
                    c.list.unwrap_or("the lists"),
                    c.url
                )
            } else {
                format!("the lists block {}", c.url)
            });
        }
    }
    Ok(())
}
