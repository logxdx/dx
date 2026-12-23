//! Helpers shared by this batch's sites: regex lookups, HTML to text, loose date parsing, picking one item of a page
//! that holds several (`#dx-item=<id>` in the link).

use crate::extract::util::unix_from_iso;

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| crate::extract::util::regex_cached(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Every first capture group of `pat` in `text`, in order, without repeats.
pub fn search_all(text: &str, pat: &str) -> Vec<String> {
    let Ok(re) = crate::extract::util::regex_cached(pat) else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(text) {
        if let Some(m) = c.get(1) {
            let s = m.as_str().to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

/// Text of an HTML fragment (tags dropped, entities decoded); None when nothing is left.
pub fn clean(s: &str) -> Option<String> {
    let t = crate::extract::sites::feed::clean_html(s);
    (!t.trim().is_empty()).then(|| t.trim().to_string())
}

/// Seconds since 1970 of the dates sites print: ISO 8601, `2020.10.30 19:30`, `2020/10/30 19:30`, `30.10.2020 19:30`
/// and `30.10.2020` (read as UTC when they carry no zone, as yt-dlp's `unified_timestamp` does).
pub fn loose_ts(s: &str) -> Option<i64> {
    let s = s.trim();
    let re = crate::extract::util::regex_cached(r"^(\d{1,2})[./](\d{1,2})[./](\d{4})(?:[ T,]+(\d{1,2}):(\d{2})(?::(\d{2}))?)?").ok()?;
    if let Some(c) = re.captures(s) {
        let g = |i: usize| c.get(i).map(|m| m.as_str().to_string());
        let iso = format!(
            "{}-{:0>2}-{:0>2}T{:0>2}:{:0>2}:{:0>2}Z",
            g(3)?,
            g(2)?,
            g(1)?,
            g(4).unwrap_or_else(|| "0".into()),
            g(5).unwrap_or_else(|| "0".into()),
            g(6).unwrap_or_else(|| "0".into())
        );
        return unix_from_iso(&iso);
    }
    let re = crate::extract::util::regex_cached(r"^(\d{4})[./-](\d{1,2})[./-](\d{1,2})(.*)$").ok()?;
    let c = re.captures(s)?;
    let rest = c[4].trim_start_matches([' ', 'T']);
    let iso = format!("{}-{:0>2}-{:0>2}{}", &c[1], &c[2], &c[3], if rest.is_empty() { String::new() } else { format!("T{rest}") });
    unix_from_iso(&iso)
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), crate::extract::util::enc(id))
}

/// The page without an item id, and the item id when there is one.
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once(ITEM) {
        Some((base, id)) => {
            let id = url::form_urlencoded::parse(format!("i={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), id.filter(|i| !i.is_empty()))
        }
        None => (url.split('#').next().unwrap_or(url).to_string(), None),
    }
}

/// Format ids made unique (`hls`, `hls-2`, ...), keeping the first one as it is.
pub fn unique_ids(formats: &mut [crate::extract::Format]) {
    for i in 1..formats.len() {
        let base = formats[i].format_id.clone();
        let mut n = 2;
        while formats[..i].iter().any(|f| f.format_id == formats[i].format_id) {
            formats[i].format_id = format!("{base}-{n}");
            n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_items() {
        assert_eq!(loose_ts("2020.10.30 19:30"), Some(1604086200));
        assert_eq!(loose_ts("2020/10/30 19:30"), Some(1604086200));
        assert_eq!(loose_ts("30.10.2020 19:30"), Some(1604086200));
        assert_eq!(loose_ts("2024-09-12T12:12:00Z"), Some(1726143120));
        let l = item_link("https://a.b/c#x", "12 3");
        assert_eq!(split_item(&l), ("https://a.b/c".into(), Some("12 3".into())));
        assert_eq!(clean("<p>a &amp; b</p>").as_deref(), Some("a & b"));
        assert_eq!(search_all("x1 x2 x1", r"x(\d)"), vec!["1", "2"]);
    }
}
