//! Sport5 (`vod.sport5.co.il/?...Vi=<id>`, `sport5.co.il/articles.aspx?...docID=<id>`): the page's `clipId` names a
//! clip whose metadata XML lists the MP4 files, posters and categories. Blocked outside Israel (Akamai answers
//! "Access Denied").

use super::common::cap;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};

fn media_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www|vod)?\.sport5\.co\.il/.*\b(?:Vi|docID)=(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

fn geo(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        ExtractError::new("GEO_BLOCKED", "Sport5: this video is only available in Israel")
    } else {
        e
    }
}

/// The clip's metadata XML: (title, description, duration, thumbnails, categories, formats).
fn parse_metadata(xml: &str) -> Result<(String, Option<String>, Option<f64>, Vec<Thumbnail>, Vec<String>, Vec<Format>)> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("Sport5: bad metadata ({e})")))?;
    let root = doc.root_element();
    fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
        n.children().find(|c| c.has_tag_name(name))
    }
    fn text(n: roxmltree::Node, name: &str) -> Option<String> {
        child(n, name).and_then(|c| c.text()).map(|t| t.trim().to_string())
    }
    if let Some(err) = child(root, "Error") {
        return Err(ExtractError::unavailable(format!(
            "Sport5 returned error: {} - {}",
            text(err, "Name").unwrap_or_default(),
            text(err, "Description").unwrap_or_default()
        )));
    }
    let title = text(root, "Title").unwrap_or_default();
    let description = text(root, "Description").filter(|d| !d.is_empty());
    let duration = text(root, "Duration").and_then(|d| d.parse().ok());
    let attr = |n: roxmltree::Node, a: &str| n.attribute(a).and_then(|v| v.parse::<u32>().ok());
    let thumbs = child(root, "PosterLinks")
        .map(|p| {
            p.children()
                .filter(|c| c.has_tag_name("PosterIMG"))
                .filter_map(|c| Some(Thumbnail { url: c.text()?.trim().to_string(), width: attr(c, "width"), height: attr(c, "height") }))
                .collect()
        })
        .unwrap_or_default();
    let cats = child(root, "Categories")
        .map(|c| c.children().filter(|x| x.has_tag_name("Category")).filter_map(|x| x.attribute("name").map(str::to_string)).collect())
        .unwrap_or_default();
    let formats = child(root, "PlaybackLinks")
        .map(|p| {
            p.children()
                .filter(|c| c.has_tag_name("FileURL"))
                .filter_map(|c| {
                    let u = c.text()?.trim().to_string();
                    let mut f = Format::http(&format!("http-{}", attr(c, "bitrate").unwrap_or(0)), &u, "mp4");
                    f.tbr = attr(c, "bitrate").map(f64::from);
                    f.width = attr(c, "width");
                    f.height = attr(c, "height");
                    Some(f)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok((title, description, duration, thumbs, cats, formats))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mid = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(geo)?;
    let id = cap(r"clipId=([\w-]+)", &html, "").ok_or_else(|| ExtractError::unavailable(format!("Sport5: no video on page {mid}")))?;
    let (_, xml) = http.get_text(&format!("http://sport5-metadata-rr-d.nsacdn.com/vod/vod/{id}/HDS/metadata.xml"), &[]).await.map_err(geo)?;
    let (title, description, duration, thumbnails, tags, formats) = parse_metadata(&xml)?;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Sport5: this clip has no video files"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: if title.is_empty() { id } else { title },
        extractor: "Sport5".into(),
        webpage_url: url.to_string(),
        description,
        duration,
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        tags,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(media_id("http://vod.sport5.co.il/?Vc=147&Vi=176331&Page=1").as_deref(), Some("176331"));
        assert_eq!(media_id("http://www.sport5.co.il/articles.aspx?FolderID=3075&docID=176372&lang=HE").as_deref(), Some("176372"));
        assert!(!matches("https://www.sport5.co.il/"));
    }

    #[test]
    fn metadata() {
        let xml = r#"<Metadata><Title>GOALS</Title><Description>d</Description><Duration>90</Duration>
            <PosterLinks><PosterIMG width="640" height="360">https://p/1.jpg</PosterIMG></PosterLinks>
            <Categories><Category name="Football"/></Categories>
            <PlaybackLinks><FileURL bitrate="800" width="640" height="360">https://v/1.mp4</FileURL></PlaybackLinks></Metadata>"#;
        let (t, d, dur, th, c, f) = parse_metadata(xml).unwrap();
        assert_eq!((t.as_str(), d.as_deref(), dur), ("GOALS", Some("d"), Some(90.0)));
        assert_eq!(th[0].width, Some(640));
        assert_eq!(c, vec!["Football".to_string()]);
        assert_eq!(f[0].height, Some(360));
        let err = parse_metadata("<M><Error><Name>N</Name><Description>D</Description></Error></M>").unwrap_err();
        assert!(err.message.contains("N - D"));
    }
}
