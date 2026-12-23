//! ViMP, the video platform many universities and companies host (Videocampus Sachsen, TU Dortmund, Uni Freiburg,
//! ...; yt-dlp's instance list): videos (`<host>/video/<slug>/<32-hex id>`, `/category/video/...`, `/m/<temp id>`,
//! `/media/embed?key=<id>`) as the HLS stream and the `getMedium` MP4, and albums, categories, channels and tags as
//! playlists read from the site's paged box list.

use super::common::{find_all, search, search_html};
use crate::extract::util::{html_title, html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};
use std::collections::HashSet;

/// yt-dlp's ViMP instances (`host` or `host/path` the platform is installed under).
const INSTANCES: &[&str] = &[
    "bergauf.tv",
    "campus.demo.vimp.com",
    "corporate.demo.vimp.com",
    "dancehalldatabase.com",
    "drehzahl.tv",
    "educhannel.hs-gesundheit.de",
    "emedia.ls.haw-hamburg.de",
    "globale-evolution.net",
    "hohu.tv",
    "htvideos.hightechhigh.org",
    "k210039.vimp.mivitec.net",
    "media.cmslegal.com",
    "media.fh-swf.de",
    "media.hs-furtwangen.de",
    "media.hwr-berlin.de",
    "mediathek.dkfz.de",
    "mediathek.htw-berlin.de",
    "mediathek.polizei-bw.de",
    "medien.hs-merseburg.de",
    "medienportal.hsbi.de", // Where www.hsbi.de/medienportal now redirects.
    "mitmedia.manukau.ac.nz",
    "mportal.europa-uni.de",
    "pacific.demo.vimp.com",
    "slctv.com",
    "streaming.prairiesouth.ca",
    "tube.isbonline.cn",
    "univideo.uni-kassel.de",
    "ursula2.genetics.emory.edu",
    "ursulablicklevideoarchiv.com",
    "v.agrarumweltpaedagogik.at",
    "video.eplay-tv.de",
    "video.fh-dortmund.de",
    "video.hs-nb.de",
    "video.hs-offenburg.de",
    "video.hs-pforzheim.de",
    "video.hspv.nrw.de",
    "video.irtshdf.fr",
    "video.pareygo.de",
    "video.tu-dortmund.de",
    "video.tu-freiberg.de",
    "videocampus.sachsen.de",
    "videoportal.uni-freiburg.de",
    "videoportal.vm.uni-freiburg.de",
    "videos.duoc.cl",
    "videos.uni-paderborn.de",
    "vimp-bemus.udk-berlin.de",
    "vimp.aekwl.de",
    "vimp.hs-mittweida.de",
    "vimp.landesfilmdienste.de",
    "vimp.oth-regensburg.de",
    "vimp.ph-heidelberg.de",
    "vimp.sma-events.com",
    "vimp.weka-fachmedien.de",
    "vimpdesk.com",
    "webtv.univ-montp3.fr",
    "www.b-tu.de/media",
    "www.bergauf.tv",
    "www.bigcitytv.de",
    "www.cad-videos.de",
    "www.drehzahl.tv",
    "www.hohu.tv",
    "www.hsbi.de/medienportal",
    "www.logistic.tv",
    "www.orvovideo.com",
    "www.printtube.co.uk",
    "www.rwe.tv",
    "www.salzi.tv",
    "www.signtube.co.uk",
    "www.twb-power.com",
    "www.wenglor-media.com",
    "www2.univ-sba.dz",
];

const PAGE_SIZE: usize = 10;

#[derive(Debug, PartialEq)]
enum Kind {
    /// `/m/<temp id>`: the page names the real id.
    Temp,
    /// `/video/<slug>/<id>`.
    Video { id: String },
    /// `/media/embed?key=<id>`.
    Embed { id: String },
    /// mode (`album`, `category`, `channel`, `tag`), name (category/channel slug), id.
    List { mode: &'static str, name: String, id: String },
}

/// The instance (`https://host[/path]`) and the path after it.
fn split(url: &str) -> Option<(String, &str)> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let lower = rest.to_ascii_lowercase();
    let inst = INSTANCES.iter().find(|i| lower.starts_with(&format!("{i}/")))?;
    Some((format!("https://{inst}"), &rest[inst.len() + 1..]))
}

fn is_hex(s: &str, n: Option<usize>) -> bool {
    !s.is_empty() && n.is_none_or(|n| s.len() == n) && s.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn is_word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

fn digits(s: &str) -> Option<String> {
    let d: String = s.chars().take_while(char::is_ascii_digit).collect();
    (!d.is_empty()).then_some(d)
}

fn kind(url: &str) -> Option<(String, Kind)> {
    let (base, path) = split(url)?;
    let path_only = path.split(['?', '#']).next().unwrap_or("");
    let p: Vec<&str> = path_only.split('/').collect();
    let k = match p.as_slice() {
        ["m", tmp, ..] if tmp.chars().take_while(|c| c.is_ascii_hexdigit()).count() > 0 => Kind::Temp,
        // Albums list their videos as `album/video/<slug>/<id>/<album id>`.
        ["video", slug, id, ..] | ["category" | "album", "video", slug, id, ..] if is_word(slug) && id.get(..32).is_some_and(|h| is_hex(h, Some(32))) => {
            Kind::Video { id: id[..32].to_string() }
        }
        ["media", embed, ..] if embed.starts_with("embed") => {
            let key = search(path, &[r"[?&]key=([0-9a-f]{32})"])?;
            Kind::Embed { id: key }
        }
        ["album", "view", "aid", id, ..] => Kind::List { mode: "album", name: String::new(), id: digits(id)? },
        [mode @ ("category" | "channel"), name, id, ..] if is_word(name) => {
            Kind::List { mode: if *mode == "category" { "category" } else { "channel" }, name: name.to_string(), id: digits(id)? }
        }
        ["tag", id, ..] => Kind::List { mode: "tag", name: String::new(), id: digits(id)? },
        _ => return None,
    };
    Some((base, k))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, k) = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    match k {
        Kind::List { mode, name, id } => playlist(http, url, &base, mode, &name, &id).await,
        k => video(http, url, &base, k).await,
    }
}

/// The page, and the instance base it now lives under (an instance that moved, such as `www.hsbi.de/medienportal`
/// to `medienportal.hsbi.de`, redirects its pages; its API calls must go to the new place too).
async fn page(http: &Http, url: &str, base: &str) -> (String, String) {
    let Ok((final_url, html)) = http.get_text(url, &[]).await else { return (String::new(), base.to_string()) };
    let strip = |u: &str| u.split(['?', '#']).next().unwrap_or(u).to_string();
    let tail = split(url).map(|(_, p)| format!("/{}", strip(p))).unwrap_or_default();
    let fin = strip(&final_url);
    let new_base = match fin.strip_suffix(tail.as_str()) {
        Some(b) if tail.len() > 1 && b.starts_with("http") && !b.is_empty() => b.trim_end_matches('/').to_string(),
        _ => base.to_string(),
    };
    (html, new_base)
}

async fn video(http: &Http, url: &str, base: &str, k: Kind) -> Result<Extracted> {
    let (html, base) = page(http, url, base).await;
    let base = base.as_str();
    let (id, embed) = match &k {
        Kind::Video { id } => (id.clone(), false),
        Kind::Embed { id } => (id.clone(), true),
        _ => {
            let host = regex::escape(base.trim_start_matches("https://"));
            let id = search(&html, &[&format!(r#"src="https?://{host}/media/embed.*?[?&]key=([0-9a-f]+)&?"#)])
                .ok_or_else(|| ExtractError::unavailable("ViMP: no video on this page (it may be private or expired)"))?;
            (id, false)
        }
    };
    let piwik = search_html(&html, &[r#"<video-js[^>]* data-piwik-title="([^"<]+)""#]);
    let (title, description, thumbnail) = if embed {
        (piwik, None, None)
    } else {
        (
            piwik.or_else(|| meta(&html, &["og:title", "twitter:title", "title"]).map(|t| html_unescape(&t))),
            meta(&html, &["og:description", "twitter:description", "description"])
                .map(|t| html_unescape(super::common::strip_tags(&html_unescape(&t)).trim()))
                .filter(|t| !t.is_empty()),
            meta(&html, &["og:image", "twitter:image"]),
        )
    };
    let mut formats = Vec::new();
    let hls = format!("{base}/media/hlsMedium/key/{id}/format/auto/ext/mp4/learning/0/path/m3u8");
    match http.get_text(&hls, &[]).await {
        Ok((_, body)) if body.trim_start().starts_with("#EXTM3U") => formats.push(Format::hls("hls", &hls)),
        Ok(_) => {}
        Err(e) if e.code == "NOT_FOUND" || e.message.contains("answered 500") => {}
        Err(e) => return Err(e),
    }
    formats.push(Format::http("mp4", &format!("{base}/getMedium/{id}.mp4"), "mp4"));
    Ok(Extracted::Video(Media {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "ViMP".into(),
        webpage_url: url.to_string(),
        description,
        thumbnail,
        formats,
        ..Default::default()
    }))
}

async fn playlist(http: &Http, url: &str, base: &str, mode: &str, name: &str, id: &str) -> Result<Extracted> {
    let (html, base) = page(http, url, base).await;
    let base = base.as_str();
    let title = meta(&html, &["title"]).map(|t| html_unescape(&t)).or_else(|| html_title(&html));
    let url_part = match mode {
        "album" => format!("aid/{id}"),
        "category" => format!("category/{name}/category_id/{id}"),
        "channel" => format!("title/{name}/channel/{id}"),
        _ => format!("tag/{id}"),
    };
    let context = match mode {
        "album" => "4",
        "category" => "1",
        _ => "0",
    };
    let mode_key = format!("vars[{mode}]");
    let per_page = PAGE_SIZE.to_string();
    let form = [
        ("vars[mode]", mode),
        (mode_key.as_str(), id),
        ("vars[context]", context),
        ("vars[context_id]", id),
        ("vars[layout]", "thumb"),
        ("vars[per_page][thumb]", per_page.as_str()),
    ];
    let origin = crate::extract::util::origin(base).unwrap_or_else(|| base.to_string());
    let prefix = base.strip_prefix(&origin).unwrap_or("");
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    // Page 0 and page 1 are the same list on ViMP; pages end when one brings nothing new.
    for page in 1..=500 {
        let api = format!("{base}/media/ajax/component/boxList/{url_part}?page={page}&page_only=1");
        let body = http.post_form(&api, &form, &[("X-Requested-With", "XMLHttpRequest")]).await?;
        let mut new = 0;
        for path in find_all(&body, r#""([^"]*/video/[^"]+)""#) {
            let path = html_unescape(&path);
            let link = if path.starts_with("http") {
                path
            } else if !prefix.is_empty() && path.starts_with(&format!("{prefix}/")) {
                format!("{origin}{path}")
            } else {
                format!("{base}{path}")
            };
            if seen.insert(link.clone()) {
                new += 1;
                entries.push(Entry { url: link, ..Default::default() });
            }
        }
        if new == 0 {
            break;
        }
    }
    let pid = format!("{mode}-{id}");
    Ok(Extracted::Playlist(Playlist {
        title: title.unwrap_or_else(|| pid.clone()),
        id: pid,
        extractor: "ViMP:Playlist".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let k = |u: &str| kind(u).map(|(b, k)| (b, k));
        assert_eq!(
            k("https://videocampus.sachsen.de/video/Was-ist-selbstgesteuertes-Lernen/fc99c527e4205b121cb7c74433469262"),
            Some(("https://videocampus.sachsen.de".into(), Kind::Video { id: "fc99c527e4205b121cb7c74433469262".into() }))
        );
        assert_eq!(
            k("https://videocampus.sachsen.de/category/video/Tutorial-zur-Nutzung-von-Adobe-Connect-aus-Veranstalter-Sicht/09d4ed029002eb1bdda610f1103dd54c/100")
                .map(|x| x.1),
            Some(Kind::Video { id: "09d4ed029002eb1bdda610f1103dd54c".into() })
        );
        assert_eq!(k("https://videocampus.sachsen.de/m/e0d6c8ce6e394c188f1342f1ab7c50ed").map(|x| x.1), Some(Kind::Temp));
        assert_eq!(
            k("https://videocampus.sachsen.de/media/embed?key=fc99c527e4205b121cb7c74433469262").map(|x| x.1),
            Some(Kind::Embed { id: "fc99c527e4205b121cb7c74433469262".into() })
        );
        assert_eq!(
            k("https://vimp.oth-regensburg.de/channel/Designtheorie-1-SoSe-2020/3").map(|x| x.1),
            Some(Kind::List { mode: "channel", name: "Designtheorie-1-SoSe-2020".into(), id: "3".into() })
        );
        assert_eq!(
            k("https://www.hsbi.de/medienportal/album/view/aid/208"),
            Some(("https://www.hsbi.de/medienportal".into(), Kind::List { mode: "album", name: String::new(), id: "208".into() }))
        );
        assert_eq!(
            k("https://videocampus.sachsen.de/category/online-tutorials-onyx/91").map(|x| x.1),
            Some(Kind::List { mode: "category", name: "online-tutorials-onyx".into(), id: "91".into() })
        );
        assert_eq!(k("https://videocampus.sachsen.de/tag/26902").map(|x| x.1), Some(Kind::List { mode: "tag", name: String::new(), id: "26902".into() }));
        assert!(k("https://www2.univ-sba.dz/video/Presentation-de-la-Faculte/0183356e41af7bfb83d7667b20d9b6a3").is_some());
        assert_eq!(
            k("https://medienportal.hsbi.de/album/video/kg-praktikum-video-1-4/84210cce81f54bc3274ad474d1bf2281/208").map(|x| x.1),
            Some(Kind::Video { id: "84210cce81f54bc3274ad474d1bf2281".into() })
        );
        assert!(k("https://example.com/video/x/fc99c527e4205b121cb7c74433469262").is_none());
        assert!(k("https://videocampus.sachsen.de/").is_none());
        assert!(k("https://www.hsbi.de/video/x/fc99c527e4205b121cb7c74433469262").is_none());
    }
}
