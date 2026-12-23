//! href.li (`href.li/?<link>`), the referrer-hiding redirect Tumblr and WordPress put in front of outbound links: the
//! link after `?` is handed to whichever dx extractor takes it.

pub fn target(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://href.li/?").or_else(|| url.strip_prefix("http://href.li/?"))?;
    let rest = rest.trim();
    if rest.starts_with("http://") || rest.starts_with("https://") {
        return Some(rest.to_string());
    }
    // An encoded target (`href.li/?https%3A%2F%2F...`).
    let dec = url::form_urlencoded::parse(format!("u={rest}").as_bytes()).next().map(|(_, v)| v.into_owned())?;
    (dec.starts_with("http://") || dec.starts_with("https://")).then_some(dec)
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(_http: &crate::extract::Http, url: &str) -> crate::extract::Result<crate::extract::Extracted> {
    let url = target(url).ok_or_else(|| crate::extract::ExtractError::unsupported(url))?;
    Ok(crate::extract::Extracted::Url { url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let u = "https://href.li/?https://www.reddit.com/r/cats/comments/12bluel/my_cat_helps_me_with_water/?utm_source=share&utm_medium=android_app";
        assert_eq!(
            target(u).as_deref(),
            Some("https://www.reddit.com/r/cats/comments/12bluel/my_cat_helps_me_with_water/?utm_source=share&utm_medium=android_app")
        );
        assert_eq!(target("https://href.li/?https%3A%2F%2Fyoutu.be%2Fabc").as_deref(), Some("https://youtu.be/abc"));
        assert!(target("https://href.li/").is_none());
        assert!(target("https://href.li/?nothing").is_none());
    }
}
