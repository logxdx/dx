//! Subtitles an HLS master playlist lists (`#EXT-X-MEDIA:TYPE=SUBTITLES`). Broadcasters often put a whole WebVTT
//! file behind a one-segment playlist; those come back as plain subtitle files. Subtitles cut into many segments are
//! left out (they'd need joining).

use super::util::{url_ext, url_join};
use super::{Http, Subtitle};
use std::collections::BTreeMap;

/// One `#EXT-X-MEDIA` subtitle rendition: (language, name, absolute playlist URL, forced).
pub fn subtitle_renditions(master: &str, base: &str) -> Vec<(String, Option<String>, String, bool)> {
    let attr = |line: &str, key: &str| -> Option<String> {
        let re = regex::Regex::new(&format!(r#"(?:^|[:,]){key}=(?:"([^"]*)"|([^,]*))"#)).ok()?;
        let c = re.captures(line)?;
        c.get(1).or(c.get(2)).map(|m| m.as_str().to_string())
    };
    master
        .lines()
        .filter(|l| l.starts_with("#EXT-X-MEDIA:") && l.contains("TYPE=SUBTITLES"))
        .filter_map(|l| {
            let uri = attr(l, "URI")?;
            let lang = attr(l, "LANGUAGE").unwrap_or_else(|| "und".into());
            let forced = attr(l, "FORCED").as_deref() == Some("YES");
            Some((lang, attr(l, "NAME"), url_join(base, &uri), forced))
        })
        .collect()
}

/// The single file a one-segment media playlist points at.
pub fn single_segment(playlist: &str, base: &str) -> Option<String> {
    let segs: Vec<&str> = playlist.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    (segs.len() == 1).then(|| url_join(base, segs[0]))
}

/// The subtitles of the HLS master playlist at `url`; empty when there are none or it can't be read.
pub async fn subtitles(http: &Http, url: &str, headers: &[(&str, &str)]) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let Ok((base, master)) = http.get_text(url, headers).await else { return out };
    for (lang, name, uri, forced) in subtitle_renditions(&master, &base) {
        let file = if matches!(url_ext(&uri).as_deref(), Some("vtt" | "webvtt" | "srt" | "ttml")) {
            Some(uri)
        } else {
            match http.get_text(&uri, headers).await {
                Ok((b, pl)) => single_segment(&pl, &b),
                Err(_) => None,
            }
        };
        let Some(file) = file else { continue };
        let ext = match url_ext(&file).as_deref() {
            Some("srt") => "srt",
            Some("ttml" | "xml") => "ttml",
            _ => "vtt",
        };
        let key = if forced { format!("{lang}-forced") } else { lang };
        let list = out.entry(key).or_default();
        if !list.iter().any(|s| s.url == file) {
            list.push(Subtitle { url: file, ext: ext.into(), name });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renditions_and_segments() {
        let m = "#EXTM3U\n#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",LANGUAGE=\"en\",NAME=\"English\",FORCED=NO,URI=\"subs/en.m3u8\"\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",LANGUAGE=\"fr\",URI=\"a.m3u8\"\n";
        let r = subtitle_renditions(m, "https://cdn.x/v/master.m3u8");
        assert_eq!(r, vec![("en".to_string(), Some("English".to_string()), "https://cdn.x/v/subs/en.m3u8".to_string(), false)]);
        let pl = "#EXTM3U\n#EXT-X-TARGETDURATION:645\n#EXTINF:645,\nen.vtt\n#EXT-X-ENDLIST\n";
        assert_eq!(single_segment(pl, "https://cdn.x/v/subs/en.m3u8").as_deref(), Some("https://cdn.x/v/subs/en.vtt"));
        assert_eq!(single_segment("#EXTM3U\na.vtt\nb.vtt\n", "https://cdn.x/"), None);
    }
}
