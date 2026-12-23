//! iQiyi: the mainland site (`iqiyi.com/...html`, `pps.tv`: the tmts API, signed with an MD5 the old player computed
//! in the open; mainland China only) and the international iQ.com (`iq.com/play/...`, `iq.com/album/...`).
//!
//! iQ.com's stream requests are signed by `cmd5x`, an obfuscated function of its player JavaScript that yt-dlp runs
//! in PhantomJS; dx has no JavaScript engine, so an iQ.com video answers with that reason (its album pages list their
//! episodes).

use super::common::{cap, md5_hex, next_data, now_millis, search, search_html};
use crate::extract::util::{jstr, parse_duration, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::Value;

enum Kind {
    Iqiyi,
    IqPlay(String),
    IqAlbum(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = cap(r"^https?://(?:www\.)?iq\.com/play/(?:[\w%-]*-)?(\w+)", url, "") {
        return Some(Kind::IqPlay(id));
    }
    if let Some(id) = cap(r"^https?://(?:www\.)?iq\.com/album/(?:[\w%-]*-)?(\w+)", url, "") {
        return Some(Kind::IqAlbum(id));
    }
    super::common::is_match(r"^https?://(?:(?:[^./]+\.)?iqiyi\.com|www\.pps\.tv)/.+\.html", url).then_some(Kind::Iqiyi)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Iqiyi => iqiyi(http, url).await,
        Kind::IqPlay(id) => iq_play(http, url, &id).await,
        Kind::IqAlbum(id) => iq_album(http, url, &id).await,
    }
}

/// The tmts API's `sc`: MD5 of the time in ms, the player key and the tvid.
fn tmts_sc(tm: u128, tvid: &str) -> String {
    md5_hex(format!("{tm}d5fb4bd9d50c4be6948c97edd7254b0e{tvid}").as_bytes())
}

/// Quality order of the tmts `vd` ids (yt-dlp's `_FORMATS_MAP`).
fn vd_quality(vd: &str) -> i32 {
    match vd {
        "96" => 1,
        "1" => 2,
        "2" => 3,
        "21" => 4,
        "4" | "17" => 5,
        "5" => 6,
        "18" => 7,
        _ => -1,
    }
}

async fn iqiyi(http: &Http, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let tvid = search(&page, &[r#"data-(?:player|shareplattrigger)-tvid\s*=\s*['"](\d+)"#, r#""tvId"\s*:\s*(\d+)"#]);
    let Some(tvid) = tvid else {
        return iqiyi_playlist(http, url, &page).await;
    };
    let vid = search(&page, &[r#"data-(?:player|shareplattrigger)-videoid\s*=\s*['"]([a-f\d]+)"#, r#""vid"\s*:\s*"([a-f\d]+)""#])
        .ok_or_else(|| ExtractError::parse("iQiyi: no video id in the page"))?;
    let mut formats = Vec::new();
    for _ in 0..3 {
        let tm = now_millis();
        let api = format!(
            "http://cache.m.iqiyi.com/jp/tmts/{tvid}/{vid}/?tvid={tvid}&vid={vid}&src=76f90cbd92f94a2e925d83e8ccd22cb7&sc={}&t={tm}",
            tmts_sc(tm, &tvid)
        );
        let (_, body) = http.get_text(&api, &[]).await?;
        let raw: Value = serde_json::from_str(body.trim().trim_start_matches("var tvInfoJs="))
            .map_err(|e| ExtractError::parse(format!("iQiyi: tmts answer not JSON ({e})")))?;
        match jstr(&raw, &["code"]).as_deref() {
            Some("A00000") => {}
            Some("A00111") | Some("A00110") => {
                return Err(ExtractError::new("GEO_BLOCKED", "iQiyi: this video is only available in mainland China"))
            }
            c => return Err(ExtractError::unavailable(format!("iQiyi: unable to load the video (error {})", c.unwrap_or("?")))),
        }
        for s in raw["data"]["vidl"].as_array().into_iter().flatten() {
            let Some(m3u) = jstr(s, &["m3utx"]) else { continue };
            let vd = jstr(s, &["vd"]).unwrap_or_default();
            let mut f = Format::hls(&vd, &m3u);
            f.preference = Some(vd_quality(&vd));
            formats.push(f);
        }
        if !formats.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("iQiyi gave no stream"));
    }
    let title = search_html(
        &page,
        &[
            r#"(?s)id="widget-videotitle"[^>]*>(.*?)</"#,
            r#"(?s)class="mod-play-tit"[^>]*>\s*(?:<[^>]+>\s*)*([^<]+)"#,
            r#"<span[^>]+data-videochanged-title="word"[^>]*>([^<]+)</span>"#,
        ],
    )
    .or_else(|| crate::extract::util::meta(&page, &["og:title"]))
    .unwrap_or_else(|| vid.clone());
    Ok(Extracted::Video(crate::extract::Media {
        id: vid,
        title,
        extractor: "iqiyi".into(),
        webpage_url: url.to_string(),
        formats,
        ..Default::default()
    }))
}

async fn iqiyi_playlist(http: &Http, url: &str, page: &str) -> Result<Extracted> {
    let re = crate::extract::util::regex_cached(r#"<a[^>]+class="site-piclist_pic_link"[^>]+href="(https?://www\.iqiyi\.com/.+?\.html)""#).expect("re");
    let mut entries: Vec<Entry> = re.captures_iter(page).map(|c| Entry { url: c[1].to_string(), ..Default::default() }).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("iQiyi: no video in this page (the site may need mainland China)"));
    }
    let album = search(page, &[r"albumId\s*:\s*(\d+),"]).ok_or_else(|| ExtractError::parse("iQiyi: no album id"))?;
    for n in 2..200 {
        let Ok((_, body)) = http.get_text(&format!("http://cache.video.qiyi.com/jp/avlist/{album}/{n}/50/"), &[]).await else { break };
        let Ok(v) = serde_json::from_str::<Value>(body.trim().trim_start_matches("var tvInfoJs=")) else { break };
        let list = v["data"]["vlist"].as_array().cloned().unwrap_or_default();
        entries.extend(list.iter().filter_map(|i| jstr(i, &["vurl"])).map(|u| Entry { url: u, ..Default::default() }));
        if list.len() < 50 {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: album.clone(),
        title: search_html(page, &[r#"data-share-title="([^"]+)""#]).unwrap_or(album),
        extractor: "iqiyi".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

async fn iq_page(http: &Http, url: &str) -> Result<Value> {
    let (_, page) = http.get_text(url, &[]).await?;
    next_data(&page).ok_or_else(|| ExtractError::parse("iQ.com: no page data"))
}

async fn iq_play(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let nd = iq_page(http, url).await?;
    let v = &nd["props"]["initialState"]["play"]["curVideoInfo"];
    if jstr(v, &["tvId"]).is_none() {
        return Err(ExtractError::unavailable(format!("iQ.com: video {id} not found, or not offered in your region")));
    }
    let name = jstr(v, &["name"]).unwrap_or_else(|| id.to_string());
    let vip = v["vipInfo"].as_object().is_some_and(|o| !o.is_empty()) || jstr(v, &["payMark"]).is_some_and(|p| p != "0");
    if vip {
        return Err(ExtractError::login(format!("iQ.com: \"{name}\" is for VIP members (use --cookies from a signed-in VIP session)")));
    }
    let dur = jstr(v, &["len"]).and_then(|l| parse_duration(&l));
    let up = jstr(v, &["isoUploadDate"]).and_then(|t| unix_from_iso(&t)).map(crate::extract::util::date_from_unix);
    Err(ExtractError::new(
        "EXTRACT_FAILED",
        format!(
            "iQ.com: \"{name}\"{}{} found, but its stream requests are signed by the player's obfuscated JavaScript (cmd5x), which dx can't run",
            dur.map(|d| format!(", {}s", d as u64)).unwrap_or_default(),
            up.map(|d| format!(", {d}")).unwrap_or_default(),
        ),
    ))
}

async fn iq_album(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let nd = iq_page(http, url).await?;
    let a = &nd["props"]["initialState"]["album"]["videoAlbumInfo"];
    if jstr(a, &["videoType"]).as_deref() == Some("singleVideo") {
        return Ok(Extracted::Url { url: format!("https://www.iq.com/play/{id}") });
    }
    let album_num = jstr(a, &["albumId"]).ok_or_else(|| ExtractError::unavailable("iQ.com: album not found, or not offered in your region"))?;
    let mode = jstr(&nd, &["props", "initialProps", "pageProps", "modeCode"]).unwrap_or_else(|| "intl".into());
    let lang = jstr(&nd, &["props", "initialProps", "pageProps", "langCode"]).unwrap_or_else(|| "en_us".into());
    let mut entries = Vec::new();
    for r in a["totalPageRange"].as_array().into_iter().flatten() {
        let (Some(from), Some(to)) = (jstr(r, &["from"]), jstr(r, &["to"])) else { continue };
        let api = format!(
            "https://pcw-api.iq.com/api/episodeListSource/{album_num}?platformId=3&modeCode={mode}&langCode={lang}&endOrder={to}&startOrder={from}"
        );
        // An empty answer (204) when the region may not see the album.
        let Ok((_, body)) = http.get_text(&api, &[]).await else { continue };
        let Ok(page) = serde_json::from_str::<Value>(&body) else { continue };
        for e in page["data"]["epg"].as_array().into_iter().flatten() {
            let Some(loc) = jstr(e, &["playLocSuffix"]).or_else(|| jstr(e, &["qipuIdStr"])) else { continue };
            entries.push(Entry {
                url: format!("https://www.iq.com/play/{loc}"),
                id: jstr(e, &["qipuIdStr"]),
                title: jstr(e, &["name"]),
                ..Default::default()
            });
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::new("GEO_BLOCKED", "iQ.com: this album lists no episodes in your region"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(a, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "iq.com:album".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert!(matches!(kind("http://www.iqiyi.com/v_19rrojlavg.html"), Some(Kind::Iqiyi)));
        assert!(matches!(kind("http://www.iqiyi.com/w_19rt6o8t9p.html"), Some(Kind::Iqiyi)));
        assert!(matches!(kind("http://www.pps.tv/w_19rrbav0ph.html"), Some(Kind::Iqiyi)));
        assert!(matches!(kind("https://www.iq.com/play/one-piece-episode-1000-1ma1i6ferf4"), Some(Kind::IqPlay(i)) if i == "1ma1i6ferf4"));
        assert!(matches!(kind("https://www.iq.com/album/one-piece-1999-1bk9icvr331"), Some(Kind::IqAlbum(i)) if i == "1bk9icvr331"));
        assert!(kind("https://www.iqiyi.com/").is_none());
    }

    #[test]
    fn sign() {
        assert_eq!(tmts_sc(1, "2"), md5_hex(b"1d5fb4bd9d50c4be6948c97edd7254b0e2"));
        assert_eq!(vd_quality("18"), 7);
    }
}
