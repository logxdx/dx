//! Baidu Video (`v.baidu.com/<type>/<id>.htm`): a show's page on Baidu's video portal, a playlist of its episodes
//! (each one a link to the site that hosts it, such as iQiyi), through the portal's app API.

use crate::extract::util::{host, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

pub fn matches(url: &str) -> bool {
    show(url).is_some()
}

/// (category as the API names it, show id).
fn show(url: &str) -> Option<(String, String)> {
    if !url.starts_with("http") || host(url) != "v.baidu.com" {
        return None;
    }
    let p = path_parts(url);
    let [kind, file] = p.as_slice() else { return None };
    let id = file.strip_suffix(".htm").or_else(|| file.strip_suffix(".html"))?;
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_lowercase()) || id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let category = match kind.as_str() {
        "show" => "tvshow",
        "tv" => "tvplay",
        k => k,
    };
    Some((category.to_string(), id.to_string()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (category, id) = show(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = |path: &str| format!("http://app.video.baidu.com/{path}/?worktype=adnative{category}&id={id}");
    let detail = http.get_json(&api("xqinfo"), &[]).await?;
    let title = jstr(&detail, &["title"]).ok_or_else(|| ExtractError::unavailable(format!("Baidu Video has no show {id}")))?;
    let episodes = http.get_json(&api("xqsingle"), &[]).await?;
    let entries: Vec<Entry> = episodes["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Entry { url: jstr(e, &["url"]).filter(|u| u.starts_with("http"))?, title: jstr(e, &["title"]), ..Default::default() })
        })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("Baidu Video lists no episodes for this show"));
    }
    Ok(Extracted::Playlist(Playlist {
        id,
        title,
        extractor: "BaiduVideo".into(),
        webpage_url: url.split('#').next().unwrap_or(url).to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::show;

    #[test]
    fn links() {
        assert_eq!(show("http://v.baidu.com/comic/1069.htm?frp=bdbrand&q=x"), Some(("comic".into(), "1069".into())));
        assert_eq!(show("http://v.baidu.com/show/11595.htm?frp=bdbrand"), Some(("tvshow".into(), "11595".into())));
        assert_eq!(show("http://v.baidu.com/tv/123.htm"), Some(("tvplay".into(), "123".into())));
        assert_eq!(show("http://v.baidu.com/comic/abc.htm"), None);
        assert_eq!(show("http://www.baidu.com/comic/1069.htm"), None);
    }
}
