//! ZDF (`zdf.de/video/.../<canonical>`, `zdf.de/play/...`, old `.../<id>.html` links) and its sister sites
//! `zdfheute.de` and `logo.de`. The video's media list comes from the GraphQL API with the token the Android app
//! uses; each stream's PTMD document lists the MP4/WebM files and the HLS ladder, with subtitles. News clips on the
//! sister sites aren't in GraphQL and come from the app's document API instead. Many films play only in Germany
//! (or Germany, Austria and Switzerland): those answer GEO_BLOCKED from elsewhere.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Protocol, Result, Subtitle, Thumbnail};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    canonical(url).is_some()
}

fn canonical(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let last = p.last()?;
    let id = match h.as_str() {
        "zdf.de" if matches!(p.first().map(String::as_str), Some("video" | "play")) && p.len() >= 2 => last.clone(),
        "zdf.de" | "zdfheute.de" | "logo.de" => last.strip_suffix(".html")?.to_string(),
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(id)
}

const QUERY: &str = "query VideoByCanonical($canonical: String!) { videoByCanonical(canonical: $canonical) { canonical title \
leadParagraph editorialDate teaser { description image { list } } episodeInfo { episodeNumber seasonNumber } \
smartCollection { canonical title } currentMedia { nodes { ptmdTemplate ... on VodMedia { duration aspectRatio \
vodMediaType label } ... on LiveMedia { start stop encryption liveMediaType label } id } } } }";

/// `16:9` as a width/height ratio.
fn aspect(s: &str) -> Option<f64> {
    let (w, h) = s.split_once(':')?;
    Some(w.trim().parse::<f64>().ok()? / h.trim().parse::<f64>().ok()?)
}

fn iso3(lang: &str) -> String {
    match lang {
        "de" => "deu".into(),
        "en" => "eng".into(),
        "fr" => "fra".into(),
        l => l.to_string(),
    }
}

/// Formats from one PTMD document. `dgs`: the German Sign Language version. Files already seen are skipped.
fn ptmd_formats(ptmd: &Value, dgs: bool, ratio: Option<f64>, seen: &mut Vec<String>) -> Vec<Format> {
    let mut out = Vec::new();
    for prio in ptmd["priorityList"].as_array().into_iter().flatten() {
        for form in prio["formitaeten"].as_array().into_iter().flatten() {
            let ftype = jstr(form, &["type"]).unwrap_or_default();
            let mime = jstr(form, &["mimeType"]).unwrap_or_default().to_ascii_lowercase();
            for q in form["qualities"].as_array().into_iter().flatten() {
                for t in q["audio"]["tracks"].as_array().into_iter().flatten() {
                    let Some(u) = jstr(t, &["uri"]).filter(|u| u.starts_with("http")) else { continue };
                    if seen.contains(&u) {
                        continue;
                    }
                    seen.push(u.clone());
                    let class = jstr(t, &["class"]).unwrap_or_else(|| "main".into());
                    let lang = iso3(&jstr(t, &["language"]).unwrap_or_else(|| "deu".into()).to_ascii_lowercase());
                    let mut f = if mime.contains("mpegurl") || u.contains(".m3u8") {
                        Format::hls(&format!("hls{}", if dgs { "-dgs" } else { "" }), &u)
                    } else if u.ends_with(".mp4") || u.ends_with(".webm") {
                        let ext = if u.ends_with(".webm") { "webm" } else { "mp4" };
                        let quality = jstr(q, &["quality"]).unwrap_or_default();
                        let mut f = Format::http(&format!("http-{ext}-{quality}{}", if dgs { "-dgs" } else { "" }), &u, ext);
                        f.height = jnum(q, &["highestVerticalResolution"]).map(|h| h as u32);
                        f.width = f.height.zip(ratio).map(|(h, r)| (h as f64 * r).round() as u32);
                        if let Some(c) = jstr(q, &["mimeCodec"]) {
                            let (v, a) = crate::extract::util::split_codecs(&c);
                            f.vcodec = v;
                            f.acodec = a;
                        }
                        f.filesize = jnum(t, &["filesize"]).map(|n| n as u64);
                        f.tbr = regex::Regex::new(r"_(\d+)k_").unwrap().captures(&u).and_then(|c| c[1].parse().ok());
                        f.format_note = Some(ftype.clone());
                        f
                    } else {
                        continue;
                    };
                    // The main German soundtrack first; audio description and sign language after it.
                    let mut pref = if dgs { -10 } else { 0 };
                    if class == "ad" {
                        pref -= 5;
                    } else if lang != "deu" {
                        pref -= 2;
                    }
                    f.preference = Some(pref);
                    f.language = Some(if class == "ad" { format!("{lang}-ad") } else { lang });
                    out.push(f);
                }
            }
        }
    }
    out
}

fn ptmd_subtitles(ptmd: &Value, subs: &mut BTreeMap<String, Vec<Subtitle>>) {
    for c in ptmd["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["uri"]) else { continue };
        let lang = jstr(c, &["language"]).unwrap_or_else(|| "deu".into());
        let ext = if u.ends_with(".vtt") || jstr(c, &["format"]).as_deref() == Some("webvtt") { "vtt" } else { "ttml" };
        let list = subs.entry(lang).or_default();
        if !list.iter().any(|s| s.url == u) {
            list.push(Subtitle { url: u, ext: ext.into(), name: jstr(c, &["class"]) });
        }
    }
}

async fn token(http: &Http) -> Result<String> {
    let t: Value = http.get_json("https://zdf-prod-futura.zdf.de/mediathekV2/token", &[]).await?;
    match (jstr(&t, &["type"]), jstr(&t, &["token"])) {
        (Some(ty), Some(tok)) => Ok(format!("{ty} {tok}")),
        _ => Err(ExtractError::parse("ZDF: no API token")),
    }
}

/// Formats, subtitles, duration and geo area of the PTMD documents at `urls` (`(url, is_sign_language)`).
async fn from_ptmd(
    http: &Http,
    auth: &str,
    urls: &[(String, bool)],
    ratio: Option<f64>,
) -> Result<(Vec<Format>, BTreeMap<String, Vec<Subtitle>>, Option<f64>, Option<String>)> {
    let mut formats = Vec::new();
    let mut subs = BTreeMap::new();
    let mut seen = Vec::new();
    let mut duration = None;
    let mut geo = None;
    for (u, dgs) in urls {
        let p: Value = http.get_json(u, &[("Api-Auth", auth)]).await?;
        duration = duration.or_else(|| jnum(&p, &["attributes", "duration", "value"]).map(|ms| ms / 1000.0));
        geo = geo.or_else(|| jstr(&p, &["attributes", "geoLocation", "value"]));
        formats.extend(ptmd_formats(&p, *dgs, ratio, &mut seen));
        ptmd_subtitles(&p, &mut subs);
    }
    Ok((formats, subs, duration, geo))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = canonical(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = token(http).await?;
    let body = json!({"operationName": "VideoByCanonical", "query": QUERY, "variables": {"canonical": id}});
    let gql = http
        .post_json("https://api.zdf.de/graphql", &body, &[("Api-Auth", &auth), ("Apollo-Require-Preflight", "true")])
        .await?;
    let v = &gql["data"]["videoByCanonical"];
    let mut m = Media { id: id.clone(), extractor: "zdf".into(), webpage_url: url.split(['?', '#']).next().unwrap_or(url).into(), ..Default::default() };
    let (formats, subs, duration, geo);
    if v.is_object() {
        let mut ptmd_urls = Vec::new();
        let mut ratio = None;
        let mut is_live = false;
        for n in v["currentMedia"]["nodes"].as_array().into_iter().flatten() {
            let Some(t) = jstr(n, &["ptmdTemplate"]) else { continue };
            let u = format!("https://api.zdf.de{}", t.replace("{playerId}", "android_native_6"));
            ptmd_urls.push((u, jstr(n, &["vodMediaType"]).as_deref() == Some("DGS")));
            is_live |= n.get("liveMediaType").is_some();
            ratio = ratio.or_else(|| jstr(n, &["aspectRatio"]).and_then(|a| aspect(&a)));
            if jstr(n, &["encryption"]).is_some_and(|e| !e.is_empty() && e != "none") {
                return Err(ExtractError::drm("ZDF"));
            }
        }
        (formats, subs, duration, geo) = from_ptmd(http, &auth, &ptmd_urls, ratio).await?;
        m.title = jstr(v, &["title"]).unwrap_or(id.clone());
        m.description = jstr(v, &["leadParagraph"]).or_else(|| jstr(v, &["teaser", "description"]));
        m.timestamp = jstr(v, &["editorialDate"]).and_then(|s| unix_from_iso(&s));
        m.channel = jstr(v, &["smartCollection", "title"]);
        m.is_live = Some(is_live);
        if let Some(list) = v["teaser"]["image"]["list"].as_object() {
            let re = regex::Regex::new(r"(\d+)x(\d+)").unwrap();
            for (k, u) in list {
                let Some(u) = u.as_str() else { continue };
                let c = re.captures(k);
                let dim = |i: usize| c.as_ref().and_then(|c| c[i].parse().ok());
                m.thumbnails.push(Thumbnail { url: u.into(), width: dim(1), height: dim(2) });
            }
            m.thumbnails.sort_by_key(|t| t.width.unwrap_or(0) * t.height.unwrap_or(0));
        }
    } else {
        // zdfheute.de and logo.de clips: the app's document API.
        let d: Value = http.get_json(&format!("https://zdf-prod-futura.zdf.de/mediathekV2/document/{id}"), &[("Api-Auth", &auth)]).await?;
        let doc = &d["document"];
        let ptmd = jstr(doc, &["streamApiUrlAndroid"])
            .or_else(|| jstr(doc, &["streams", "0", "streamApiUrlAndroid"]))
            .ok_or_else(|| ExtractError::unavailable("ZDF: no video at this address"))?;
        (formats, subs, duration, geo) = from_ptmd(http, &auth, &[(ptmd, false)], None).await?;
        m.title = jstr(doc, &["titel"]).unwrap_or(id.clone());
        m.description = jstr(doc, &["beschreibung"]);
        m.timestamp = jstr(&d, &["meta", "editorialDate"]).and_then(|s| unix_from_iso(&s));
        if let Some(list) = doc["teaserBild"].as_object() {
            for t in list.values() {
                let Some(u) = jstr(t, &["url"]) else { continue };
                m.thumbnails.push(Thumbnail { url: u, width: jnum(t, &["width"]).map(|n| n as u32), height: jnum(t, &["height"]).map(|n| n as u32) });
            }
            m.thumbnails.sort_by_key(|t| t.width.unwrap_or(0) * t.height.unwrap_or(0));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ZDF: no streams for this video (expired or not yet online)"));
    }
    // Files limited to Germany (`de`) or Germany, Austria and Switzerland (`dach`) are refused (403) elsewhere.
    if geo.as_deref().is_some_and(|g| g != "none" && !g.is_empty()) {
        if let Some(f) = formats.iter().find(|f| f.protocol == Protocol::Https) {
            if let Err(e) = http.probe(&f.url, &[("Range", "bytes=0-0")]).await {
                if e.code == "HTTP_FORBIDDEN" {
                    let area = if geo.as_deref() == Some("dach") { "Germany, Austria and Switzerland" } else { "Germany" };
                    return Err(ExtractError::new("GEO_BLOCKED", format!("ZDF: this video plays only in {area} (try --proxy)")));
                }
            }
        }
    }
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = duration;
    m.thumbnail = m.thumbnails.last().map(|t| t.url.clone());
    // The same rendition can come from two CDNs: keep the ids unique.
    let mut formats = formats;
    for i in 1..formats.len() {
        let base = formats[i].format_id.clone();
        let mut n = 2;
        while formats[..i].iter().any(|f| f.format_id == formats[i].format_id) {
            formats[i].format_id = format!("{base}-{n}");
            n += 1;
        }
    }
    m.formats = formats;
    m.subtitles = subs;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_ptmd() {
        assert_eq!(
            canonical("https://www.zdf.de/video/dokus/ein-tag-im-juli---ahrtalflut-2021-movie-100/terra-x-history-ein-tag-im-juli-ahrtalflut-2021-100").as_deref(),
            Some("terra-x-history-ein-tag-im-juli-ahrtalflut-2021-100")
        );
        assert_eq!(canonical("https://www.zdfheute.de/video/buhrufe-fuer-jd-vance-video-100.html").as_deref(), Some("buhrufe-fuer-jd-vance-video-100"));
        assert_eq!(canonical("https://www.zdf.de/serien/die-bergretter"), None);
        let p = serde_json::json!({"priorityList": [{"formitaeten": [
            {"type": "h264_aac_mp4_http_na_na", "mimeType": "video/mp4", "qualities": [{"quality": "fhd", "highestVerticalResolution": 1080, "mimeCodec": "avc1.64002a, mp4a.40.2",
              "audio": {"tracks": [{"class": "main", "language": "deu", "uri": "https://x/a_6628k_p61v17.mp4", "filesize": 10}]}}]},
            {"type": "h264_aac_ts_http_m3u8_http", "mimeType": "application/x-mpegURL", "qualities": [{"quality": "auto",
              "audio": {"tracks": [{"class": "ad", "language": "deu", "uri": "https://x/master.m3u8"}]}}]}]}],
            "captions": [{"format": "webvtt", "language": "deu", "uri": "https://x/s.vtt"}]});
        let f = ptmd_formats(&p, false, aspect("16:9"), &mut Vec::new());
        assert_eq!((f[0].width, f[0].height, f[0].tbr), (Some(1920), Some(1080), Some(6628.0)));
        assert_eq!(f[0].vcodec.as_deref(), Some("avc1.64002a"));
        assert_eq!((f[1].protocol, f[1].preference), (Protocol::M3u8, Some(-5)));
        let mut s = BTreeMap::new();
        ptmd_subtitles(&p, &mut s);
        assert_eq!(s["deu"][0].ext, "vtt");
    }
}
