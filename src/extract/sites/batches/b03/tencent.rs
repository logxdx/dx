//! Tencent Video (`v.qq.com`), WeTV (`wetv.vip`) and iflix (`iflix.com`): episodes through the players' `getvinfo`
//! API, signed with the `cKey` the web player computes in the open (AES-CBC of a checksummed payload), in every quality
//! the API offers; series pages as lists of episodes. DRM-only episodes answer DRM_PROTECTED, VIP-only ones
//! LOGIN_REQUIRED.

use super::common::{next_data, now, rand_str};
use crate::extract::util::{host, html_title, jnum, jstr, ju64, meta, path_parts, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Site {
    Vqq,
    WeTv,
    Iflix,
}

impl Site {
    fn api(self) -> &'static str {
        match self {
            Site::Vqq => "https://h5vv6.video.qq.com/getvinfo",
            Site::WeTv => "https://play.wetv.vip/getvinfo",
            Site::Iflix => "https://vplay.iflix.com/getvinfo",
        }
    }
    fn platform(self) -> &'static str {
        match self {
            Site::Vqq => "10901",
            Site::WeTv => "4830201",
            Site::Iflix => "330201",
        }
    }
    fn host(self) -> &'static str {
        match self {
            Site::Vqq => "v.qq.com",
            Site::WeTv => "wetv.vip",
            Site::Iflix => "www.iflix.com",
        }
    }
    fn referer(self) -> &'static str {
        match self {
            Site::Vqq => "v.qq.com",
            Site::WeTv => "wetv.vip",
            Site::Iflix => "www.iflix.com",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Site::Vqq => "vqq",
            Site::WeTv => "wetv",
            Site::Iflix => "iflix",
        }
    }
}

const APP_VERSION: &str = "3.5.57";

#[derive(Debug, PartialEq)]
enum Kind {
    /// (series id if any, video id)
    Episode(Option<String>, String),
    Series(String),
}

fn word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The `\w+` id at the start of a slug like `air11ooo2rdsdi3-Cute-Programmer`.
fn slug_id(seg: &str) -> Option<String> {
    let id = seg.split('-').next()?;
    word(id).then(|| id.to_string())
}

fn kind(url: &str) -> Option<(Site, Kind)> {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "v.qq.com" => {
            if p.first().map(String::as_str) != Some("x") {
                return None;
            }
            match p.as_slice() {
                [_, page, id] if page == "page" => {
                    let id = id.strip_suffix(".html").unwrap_or(id);
                    word(id).then(|| (Site::Vqq, Kind::Episode(None, id.to_string())))
                }
                [_, cover, series] if cover == "cover" => {
                    let s = series.strip_suffix(".html")?;
                    word(s).then(|| (Site::Vqq, Kind::Series(s.to_string())))
                }
                [_, cover, series, id] if cover == "cover" && word(series) => {
                    let id = id.strip_suffix(".html").unwrap_or(id);
                    word(id).then(|| (Site::Vqq, Kind::Episode(Some(series.clone()), id.to_string())))
                }
                _ => None,
            }
        }
        "wetv.vip" | "iflix.com" => {
            let site = if h == "wetv.vip" { Site::WeTv } else { Site::Iflix };
            let i = p.iter().position(|s| s == "play")?;
            match &p[i + 1..] {
                [series] => Some((site, Kind::Series(slug_id(series)?))),
                [series, ep, ..] => Some((site, Kind::Episode(Some(slug_id(series)?), slug_id(ep)?))),
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// AES-128-CBC, the plaintext padded with spaces to whole blocks (yt-dlp's `padding_mode='whitespace'`).
fn aes_cbc_spaces(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    let aes = aes::Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    let mut out = Vec::with_capacity(data.len() + 16);
    for chunk in data.chunks(16) {
        let mut block = [b' '; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        for k in 0..16 {
            block[k] ^= prev[k];
        }
        let mut b = GenericArray::from(block);
        aes.encrypt_block(&mut b);
        prev.copy_from_slice(&b);
        out.extend_from_slice(&b);
    }
    out
}

const CKEY_KEY: [u8; 16] = *b"Ok\xda\xa3\x9e/\x8c\xb0\x7f^r-\x9e\xde\xf3\x14";
const CKEY_IV: [u8; 16] = *b"\x01PJ\xf3V\xe6\x19\xcf.B\xbb\xa6\x8c?p\xf9";

/// The player's `cKey` (encryptVer 8.1) for `video_id` played on `url`.
fn ckey(site: Site, video_id: &str, url: &str, guid: &str, ua: &str, ts: u64) -> String {
    let url48: String = url.chars().take(48).collect();
    let ua48: String = ua.to_lowercase().chars().take(48).collect();
    let payload = format!(
        "{video_id}|{ts}|mg3c3b04ba|{APP_VERSION}|{guid}|{}|{url48}|{ua48}||Mozilla|Netscape|Windows x86_64|00|",
        site.platform()
    );
    let sum: u64 = payload.chars().map(|c| c as u64).sum();
    let plain = format!("|{sum}|{payload}");
    aes_cbc_spaces(plain.as_bytes(), &CKEY_KEY, &CKEY_IV).iter().map(|b| format!("{b:02X}")).collect()
}

async fn vinfo(http: &Http, site: Site, url: &str, vid: &str, cid: &str, subs: &str, defn: &str) -> Result<Value> {
    const ALNUM: &str = "0123456789abcdefghijklmnopqrstuvwxyz";
    let guid = rand_str(ALNUM, 16);
    let key = ckey(site, vid, url, &guid, &http.user_agent, now());
    let flowid = rand_str(ALNUM, 32);
    let q: Vec<(&str, &str)> = vec![
        ("vid", vid),
        ("cid", cid),
        ("cKey", &key),
        ("encryptVer", "8.1"),
        ("spcaptiontype", if subs == "vtt" { "1" } else { "0" }),
        ("sphls", "2"),
        ("dtype", "3"),
        ("defn", defn),
        ("spsrt", "2"),
        ("sphttps", "1"),
        ("otype", "json"),
        ("spwm", "1"),
        ("hevclv", "28"),
        ("drm", "40"),
        ("spvideo", "4"),
        ("spsfrhdr", "100"),
        ("host", site.host()),
        ("referer", site.referer()),
        ("ehost", url),
        ("appVer", APP_VERSION),
        ("platform", site.platform()),
        ("guid", &guid),
        ("flowid", &flowid),
    ];
    let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(q).finish();
    let (_, text) = super::common::get_text_retry(http, &format!("{}?{query}", site.api()), &[("Referer", url)]).await?;
    let v = crate::extract::util::json_after(&text, "QZOutputJson=")
        .ok_or_else(|| ExtractError::parse(format!("{}: getvinfo answered no JSON", site.name())))?;
    check(&v)?;
    Ok(v)
}

fn check(v: &Value) -> Result<()> {
    let code = jstr(v, &["code"]).unwrap_or_default();
    let Some(msg) = jstr(v, &["msg"]) else { return Ok(()) };
    if code == "0.0" {
        return Ok(());
    }
    if msg.contains("您所在区域暂无此内容版权") || msg.contains("not available in your area") {
        return Err(ExtractError::new("GEO_BLOCKED", format!("Tencent: {msg}")));
    }
    // 83.x errors: the vid is VIP/paid content the guest can't play.
    let em = ju64(v, &["em"]).unwrap_or(0);
    if msg.to_lowercase().contains("vip") || matches!(em, 80 | 83 | 85) || code.starts_with("83.") || msg.contains("付费") || msg.contains("会员") {
        return Err(ExtractError::login(format!("Tencent: {msg} (VIP or paid content; pass --cookies of a signed-in session)")));
    }
    Err(ExtractError::unavailable(format!("Tencent said: {msg}")))
}

struct Got {
    formats: Vec<Format>,
    subtitles: BTreeMap<String, Vec<Subtitle>>,
    drm: bool,
}

fn parse_vinfo(v: &Value, got: &mut Got) {
    let vi = &v["vl"]["vi"][0];
    if vi.is_null() {
        return;
    }
    let br = vi["br"].clone();
    let fi = v["fl"]["fi"].as_array().into_iter().flatten().find(|f| f["br"] == br).cloned().unwrap_or_default();
    let has_drm = fi["drm"].as_i64().unwrap_or(0) != 0 || vi["drm"].as_i64().unwrap_or(0) != 0;
    if has_drm {
        got.drm = true;
    } else {
        let name = jstr(&fi, &["name"]).unwrap_or_else(|| "hls".into());
        // Every `ui` is the same file on another CDN: the first one is enough.
        let ui = &vi["ul"]["ui"][0];
        if let (Some(base), false) = (jstr(ui, &["url"]), got.formats.iter().any(|f| f.format_id == name)) {
            let hls = !ui["hls"].is_null() || base.contains(".m3u8");
            let mut f = if hls {
                let pt = jstr(ui, &["hls", "pt"]).unwrap_or_default();
                Format::hls(&name, &format!("{base}{pt}"))
            } else {
                let fname = jstr(vi, &["fn"]).unwrap_or_default();
                let vkey = jstr(vi, &["fvkey"]).unwrap_or_default();
                Format::http(&name, &format!("{base}{fname}?vkey={vkey}"), "mp4")
            };
            f.width = ju64(vi, &["vw"]).filter(|w| *w > 0).map(|w| w as u32);
            f.height = ju64(vi, &["vh"]).filter(|h| *h > 0).map(|h| h as u32);
            f.fps = jnum(&fi, &["vfps"]).filter(|x| *x > 0.0);
            f.tbr = jnum(&fi, &["bandwidth"]).filter(|x| *x > 0.0).map(|b| b / 1000.0 + jnum(&fi, &["audiobandwidth"]).unwrap_or(0.0) / 1000.0);
            f.format_note = jstr(&fi, &["sname"]);
            f.dynamic_range = Some(if name == "hdr10" { "HDR10".into() } else { "SDR".into() });
            got.formats.push(f);
        }
    }
    for s in v["sfl"]["fi"].as_array().into_iter().flatten() {
        let (Some(lang), Some(u)) = (jstr(s, &["lang"]), jstr(s, &["url"])) else { continue };
        let ext = if u.contains(".vtt") { "vtt" } else if u.contains(".m3u8") { continue } else { "srt" };
        let list = got.subtitles.entry(lang.to_lowercase()).or_default();
        if !list.iter().any(|x| x.url == u) {
            list.push(Subtitle { url: u, ext: ext.into(), name: jstr(s, &["name"]) });
        }
    }
}

fn clean_title(t: &str) -> Option<String> {
    let re = Regex::new(r"\s*[_\-]\s*(?:Watch online|Watch HD Video Online|WeTV|腾讯视频|(?:高清)?1080P在线观看平台).*?$").unwrap();
    let t = re.replace(t, "").trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// WeTV/iflix pages keep their data in `__NEXT_DATA__` as a JSON string.
fn wetv_meta(page: &str) -> Value {
    next_data(page)
        .and_then(|n| jstr(&n, &["props", "pageProps", "data"]))
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn vqq_meta(page: &str) -> Value {
    super::common::js_after(page, r"<script[^>]*>[^<]*window\.__(?:pinia|PINIA__)\s*=").unwrap_or_default()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, k) = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    match k {
        Kind::Episode(series, vid) => episode(http, site, url, series.as_deref().unwrap_or(""), &vid).await,
        Kind::Series(id) => series(http, site, url, &id).await,
    }
}

async fn episode(http: &Http, site: Site, url: &str, cid: &str, vid: &str) -> Result<Extracted> {
    let page = super::common::get_text_retry(http, url, &[]).await.map(|(_, p)| p).unwrap_or_default();
    let md = if site == Site::Vqq { vqq_meta(&page) } else { wetv_meta(&page) };
    let first = vinfo(http, site, url, vid, cid, "srt", "hd").await?;
    let mut got = Got { formats: Vec::new(), subtitles: BTreeMap::new(), drm: false };
    parse_vinfo(&first, &mut got);
    let mut names: Vec<String> = first["fl"]["fi"].as_array().into_iter().flatten().filter_map(|f| jstr(f, &["name"])).collect();
    if names.is_empty() {
        names = vec!["shd".into(), "fhd".into()];
    }
    for q in names.iter().filter(|q| !matches!(q.as_str(), "ld" | "sd" | "hd")) {
        match vinfo(http, site, url, vid, cid, "vtt", q).await {
            Ok(v) => parse_vinfo(&v, &mut got),
            Err(e) if e.code == "LOGIN_REQUIRED" => {} // a VIP-only quality
            Err(e) => return Err(e),
        }
    }
    if got.formats.is_empty() {
        return Err(if got.drm {
            ExtractError::drm(site.name())
        } else {
            ExtractError::login(format!("{}: no free stream for this episode (VIP only?); pass --cookies of a signed-in session", site.name()))
        });
    }
    let ld = super::common::ld_with(&page, "TVEpisode", vid);
    let generic = |t: &String| t.trim() == "腾讯视频" || t.trim().is_empty();
    let title = jstr(&ld, &["name"])
        .or_else(|| jstr(&md, &["global", "videoInfo", "title"]))
        .or_else(|| meta(&page, &["og:title"]).filter(|t| !generic(t)).and_then(|t| clean_title(&t)))
        .or_else(|| html_title(&page).filter(|t| !generic(t)).and_then(|t| clean_title(&t)))
        .or_else(|| jstr(&md, &["coverInfo", "title"]))
        .or_else(|| jstr(&first, &["vl", "vi", "0", "ti"]))
        .unwrap_or_else(|| vid.to_string());
    let description = jstr(&ld, &["description"])
        .or_else(|| meta(&page, &["og:description", "description"]))
        .or_else(|| jstr(&md, &["global", "videoInfo", "desc"]))
        .or_else(|| jstr(&md, &["coverInfo", "description"]));
    let thumbnail = jstr(&ld, &["image"])
        .or_else(|| meta(&page, &["og:image"]))
        .or_else(|| jstr(&md, &["global", "videoInfo", "pic160x90"]))
        .or_else(|| jstr(&md, &["coverInfo", "pic"]));
    let duration = jnum(&first, &["vl", "vi", "0", "td"]).filter(|d| *d > 0.0);
    let ts = jstr(&ld, &["datePublished"]).and_then(|d| crate::extract::util::unix_from_iso(&d));
    let series_ld = super::common::ld_with(&page, "TVSeries", cid);
    Ok(Extracted::Video(Media {
        id: vid.to_string(),
        title,
        extractor: format!("{}:episode", site.name()),
        webpage_url: url.split('#').next().unwrap_or(url).to_string(),
        description,
        thumbnail: thumbnail.map(|t| crate::extract::util::abs_url(&t)),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        playlist: jstr(&series_ld, &["name"]).or_else(|| jstr(&md, &["coverInfo", "title"])),
        playlist_id: (!cid.is_empty()).then(|| cid.to_string()),
        playlist_index: ju64(&ld, &["episodeNumber"]).or_else(|| ju64(&md, &["videoInfo", "episode"])).map(|e| e as usize),
        formats: got.formats,
        subtitles: got.subtitles,
        http_headers: BTreeMap::from([("Referer".to_string(), url.to_string())]),
        ..Default::default()
    }))
}

async fn series(http: &Http, site: Site, url: &str, id: &str) -> Result<Extracted> {
    // v.qq.com pages are an app (the episode list comes from an API), so only WeTV/iflix need the page itself.
    let page = match super::common::get_text_retry(http, url, &[]).await {
        Ok((_, p)) => p,
        Err(_) if site == Site::Vqq => String::new(),
        Err(e) => return Err(e),
    };
    let mut paths: Vec<String> = Vec::new();
    let mut titles: std::collections::HashMap<String, (Option<String>, Option<f64>)> = std::collections::HashMap::new();
    let md;
    if site == Site::Vqq {
        md = vqq_meta(&page);
        let re = Regex::new(r#"<div[^>]+data-vid="([^"]+)"[^>]+class="[^"]+episode-item-rect--number"#).unwrap();
        paths.extend(re.captures_iter(&page).map(|c| format!("/x/cover/{id}/{}.html", &c[1])));
        if paths.is_empty() {
            // The page is an app now: its episode list comes from the PageServer API, 30 episodes a tab.
            for (vid, title, dur) in vqq_episode_list(http, id).await? {
                titles.insert(vid.clone(), (title, dur));
                paths.push(format!("/x/cover/{id}/{vid}.html"));
            }
        }
    } else {
        md = wetv_meta(&page);
        paths.extend(md["videoList"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["vid"])).map(|v| format!("/play/{id}/{v}")));
        if paths.is_empty() {
            let re = Regex::new(&format!(r#"href="((?:https?://[^/"]+)?/(?:[^"]+/)?play/{id}/[^"]+)""#)).unwrap();
            paths.extend(re.captures_iter(&page).map(|c| c[1].to_string()));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let entries: Vec<Entry> = paths
        .into_iter()
        .filter_map(|p| {
            let u = url_join(url, &p);
            let vid = kind(&u).and_then(|(_, k)| if let Kind::Episode(_, v) = k { Some(v) } else { None })?;
            if !seen.insert(vid.clone()) {
                return None;
            }
            let (title, duration) = titles.get(&vid).cloned().unwrap_or_default();
            Some(Entry { id: Some(vid), url: u, title, duration, ..Default::default() })
        })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable(format!("{}: no episodes found for {id}", site.name())));
    }
    let title = jstr(&super::common::ld_with(&page, "TVSeries", id), &["name"])
        .or_else(|| jstr(&md, &["coverInfo", "title"]))
        .or_else(|| meta(&page, &["og:title"]))
        .and_then(|t| clean_title(&t))
        .filter(|t| t != "腾讯视频")
        .or_else(|| entries[0].title.as_deref().map(|t| Regex::new(r"\s*第\d+集$").unwrap().replace(t, "").into_owned()))
        .unwrap_or_else(|| id.to_string());
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title,
        extractor: format!("{}:series", site.name()),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

/// A v.qq.com series' episodes (vid, title, seconds), trailers left out.
async fn vqq_episode_list(http: &Http, cid: &str) -> Result<Vec<(String, Option<String>, Option<f64>)>> {
    const API: &str = "https://pbaccess.video.qq.com/trpc.universal_backend_service.page_server_rpc.PageServer/GetPageData?video_appid=3000010&vplatform=2";
    let page = |ctx: &str| {
        serde_json::json!({"page_params": {
            "req_from": "web_vsite", "page_id": "vsite_episode_list", "page_type": "detail_operation", "id_type": "1",
            "page_size": "", "cid": cid, "vid": "", "lid": "", "page_num": "", "page_context": ctx, "detail_page_type": "1",
        }, "has_cache": 1})
    };
    let h = [("Referer", "https://v.qq.com/"), ("Origin", "https://v.qq.com")];
    let mut out = Vec::new();
    let mut add = |v: &Value| {
        let md = &v["data"]["module_list_datas"][0]["module_datas"][0];
        for it in md["item_data_lists"]["item_datas"].as_array().into_iter().flatten() {
            let p = &it["item_params"];
            let Some(vid) = jstr(p, &["vid"]) else { continue };
            if jstr(p, &["is_trailer"]).as_deref() == Some("1") || out.iter().any(|(v, _, _)| *v == vid) {
                continue;
            }
            out.push((vid, jstr(p, &["play_title"]), jnum(p, &["duration"])));
        }
        jstr(md, &["module_params", "tabs"]).and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default()
    };
    let first = super::common::post_json_retry(http, API, &page(""), &h).await?;
    let tabs = add(&first);
    for tab in tabs.as_array().into_iter().flatten().filter(|t| t["selected"].as_bool() != Some(true)) {
        let Some(ctx) = jstr(tab, &["page_context"]) else { continue };
        let v = super::common::post_json_retry(http, API, &page(&ctx), &h).await?;
        add(&v);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://v.qq.com/x/page/q326831cny0.html"), Some((Site::Vqq, Kind::Episode(None, "q326831cny0".into()))));
        assert_eq!(
            kind("https://v.qq.com/x/cover/mzc00200p29k31e/s0043cwsgj0.html"),
            Some((Site::Vqq, Kind::Episode(Some("mzc00200p29k31e".into()), "s0043cwsgj0".into())))
        );
        assert_eq!(kind("https://v.qq.com/x/cover/7ce5noezvafma27.html"), Some((Site::Vqq, Kind::Series("7ce5noezvafma27".into()))));
        assert_eq!(
            kind("https://wetv.vip/en/play/air11ooo2rdsdi3-Cute-Programmer/v0040pr89t9-EP1-Cute-Programmer"),
            Some((Site::WeTv, Kind::Episode(Some("air11ooo2rdsdi3".into()), "v0040pr89t9".into())))
        );
        assert_eq!(kind("https://wetv.vip/play/air11ooo2rdsdi3-Cute-Programmer"), Some((Site::WeTv, Kind::Series("air11ooo2rdsdi3".into()))));
        assert_eq!(
            kind("https://www.iflix.com/en/play/daijrxu03yypu0s/a0040kvgaza"),
            Some((Site::Iflix, Kind::Episode(Some("daijrxu03yypu0s".into()), "a0040kvgaza".into())))
        );
        assert_eq!(kind("https://www.iflix.com/play/0s682hc45t0ohll"), Some((Site::Iflix, Kind::Series("0s682hc45t0ohll".into()))));
        assert_eq!(kind("https://v.qq.com/"), None);
        assert_eq!(kind("https://wetv.vip/en"), None);
    }

    #[test]
    fn ckey_matches_ytdlp() {
        // yt-dlp: TencentBaseIE._get_ckey with time 1700000000, guid "abcdefghijklmnop", UA "Mozilla/5.0 Test".
        let k = ckey(Site::Vqq, "q326831cny0", "https://v.qq.com/x/page/q326831cny0.html", "abcdefghijklmnop", "Mozilla/5.0 Test", 1_700_000_000);
        assert_eq!(k, "212AF6B50E4C69510F30D644B000E6ABEB6568CC0E46B81EC35D49067DEA71A54593035EC78CDAB7AFC47C32F5F3D03BE2C6FE340D3EB4C3E66165624603794A8E969ACEDC40AC609E226687A034ACA205BF9F0F461E0FB5423FBFC12356A4216DE5349239DB53877CBD1A0D45CF71AD50CB69494A8536FA608B1F560530269386A2197302CE069E841440E858D4984796F9873E5D05AC19C1CF4D838427C401EE97B6D1CFF5AB27CD45C3A99F0FAAC6");
    }

    #[test]
    fn titles() {
        assert_eq!(clean_title("EP1: Cute Programmer - Watch HD Video Online - WeTV").as_deref(), Some("EP1: Cute Programmer"));
        assert_eq!(clean_title("鸡毛飞上天 第01集_腾讯视频").as_deref(), Some("鸡毛飞上天 第01集"));
    }
}
