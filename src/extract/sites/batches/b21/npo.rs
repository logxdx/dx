//! NPO, Dutch public broadcasting. Programmes play through NPO Start's player API: a product id (PRID, such as
//! `VPWON_1220719`) gets a player token, and the token a stream link (HLS, else DASH). Pages handled:
//!
//! - NPO Start: an episode (`npo.nl/start/serie/<series>/<season>/<episode>[/afspelen]`, `npo.nl/start/video/<slug>`)
//!   and a series or one of its seasons (`npo.nl/start/serie/<series>[/<season>]`) as a playlist;
//! - older links that end in a PRID (`npo.nl/.../<PRID>`, `npostart.nl/...`, `ntr.nl/...`, `zapp.nl/...`,
//!   `npo3.nl/...`, `omroepwnl.nl/video/fragment/<slug>__<PRID>`);
//! - live channels (`npo.nl/live/<channel>`, `npostart.nl/live`), radio stations and fragments (`npo.nl/radio/...`);
//! - pages of NPO broadcasters that embed a programme or list several: SchoolTV, Het Klokhuis, VPRO / 2Doc,
//!   WNL, Andere Tijden.
//!
//! Much of the catalogue plays only in the Netherlands (GEO_BLOCKED from elsewhere) and some of it only with
//! Widevine (DRM_PROTECTED).

use super::common::{search, search_all};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta, path_parts, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::{json, Value};

const API: &str = "https://npo.nl/start/api/domain";

#[derive(Debug, PartialEq)]
enum Kind {
    /// An NPO Start programme page: its slug.
    Episode(String),
    /// An NPO Start series page: (series slug, season slug).
    Series(String, Option<String>),
    /// A link ending in a product id.
    Prid(String),
    Live(Option<String>),
    Radio(String),
    RadioFragment(String),
    /// A broadcaster page that embeds one programme (SchoolTV, Het Klokhuis).
    Embed(&'static str),
    /// A broadcaster page that lists programmes (VPRO, WNL, Andere Tijden).
    List(&'static str),
}

fn is_prid(s: &str) -> bool {
    crate::extract::util::regex_cached(r"^[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*_[A-Z0-9]*\d[A-Z0-9]*$").map(|r| r.is_match(s)).unwrap_or(false)
}

fn re_match(p: &str, url: &str) -> bool {
    crate::extract::util::regex_cached(p).map(|r| r.is_match(url)).unwrap_or(false)
}

fn kind(url: &str) -> Option<Kind> {
    let h = crate::extract::util::host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match (h.as_str(), p.as_slice()) {
        ("npo.nl", ["start", "serie", _, _, episode, ..]) if *episode != "afspelen" => return Some(Kind::Episode(episode.to_string())),
        ("npo.nl", ["start", "serie", series, season]) => return Some(Kind::Series(series.to_string(), Some(season.to_string()))),
        ("npo.nl", ["start", "serie", series]) => return Some(Kind::Series(series.to_string(), None)),
        ("npo.nl", ["start", "video", slug, ..]) => return Some(Kind::Episode(slug.to_string())),
        ("npo.nl" | "npostart.nl", ["live"]) | ("npo.nl", ["start", "live"]) => {
            return Some(Kind::Live(crate::extract::util::query_param(url, "channel")));
        }
        ("npo.nl" | "npostart.nl", ["live", ch, ..]) => return Some(Kind::Live(Some(ch.to_string()))),
        ("npo.nl", ["radio", _, "fragment", id, ..]) if id.chars().all(|c| c.is_ascii_digit()) => return Some(Kind::RadioFragment(id.to_string())),
        ("npo.nl", ["radio", st, ..]) => return Some(Kind::Radio(st.to_string())),
        _ => {}
    }
    if re_match(r"^https?://(?:www\.)?schooltv\.nl/video(?:-item)?/[^/?#&]+", url) {
        return Some(Kind::Embed("schooltv"));
    }
    if re_match(r"^https?://(?:www\.)?hetklokhuis\.nl/(?:(?:[^/]+/)+\d+/[^/?#&]+|kijken/\d+-[^/?#&]+)", url) {
        return Some(Kind::Embed("hetklokhuis"));
    }
    if re_match(r"^https?://(?:www\.)?(?:(?:tegenlicht\.)?vpro|2doc)\.nl/(?:[^/]+/)*[^/]+\.html", url) {
        return Some(Kind::List("vpro"));
    }
    if re_match(r"^https?://(?:www\.)?omroepwnl\.nl/video/detail/[^/]+__\d+", url) {
        return Some(Kind::List("wnl"));
    }
    if re_match(r"^https?://(?:www\.)?anderetijden\.nl/programma/(?:[^/]+/)+[^/?#&]+", url) {
        return Some(Kind::List("anderetijden"));
    }
    let legacy = crate::extract::util::regex_cached(
        r"^https?://(?:www\.)?(?:npo\.nl/(?:[^/]+/)*|(?:ntr|npostart)\.nl/(?:[^/]+/){2,}|omroepwnl\.nl/video/fragment/[^/]+__|(?:zapp|npo3)\.nl/(?:[^/]+/){2,})([^/?#]+)",
    )
    .ok()?;
    let id = legacy.captures(url)?[1].to_string();
    is_prid(&id).then_some(Kind::Prid(id))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The streams of a product: (formats, subtitles, the stream answer's metadata).
async fn streams(http: &Http, prid: &str, referer: &str) -> Result<(Vec<Format>, Vec<(String, Subtitle)>, Value)> {
    let t = http.get_json(&format!("{API}/player-token?productId={prid}"), &[]).await?;
    let jwt = jstr(&t, &["jwt"]).ok_or_else(|| ExtractError::parse("NPO: no player token"))?;
    let mut formats = Vec::new();
    let mut subs = Vec::new();
    let mut metadata = Value::Null;
    let mut drm = false;
    for profile in ["hls", "dash"] {
        let body = json!({"profileName": profile, "drmType": "widevine", "referrerUrl": referer});
        let r = match http.post_json("https://prod.npoplayer.nl/stream-link", &body, &[("Authorization", &jwt)]).await {
            Ok(r) => r,
            Err(e) if e.code == "GEO_BLOCKED" || e.code == "HTTP_FORBIDDEN" => {
                return Err(ExtractError::new("GEO_BLOCKED", "NPO: this programme plays only in the Netherlands (try --proxy)"));
            }
            Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("NPO: this programme is not (or no longer) online")),
            Err(e) if formats.is_empty() && profile == "dash" => return Err(e),
            Err(_) => continue,
        };
        if metadata.is_null() {
            metadata = r["metadata"].clone();
        }
        for s in r["assets"]["subtitles"].as_array().into_iter().flatten() {
            let Some(u) = jstr(s, &["location"]).or_else(|| jstr(s, &["url"])).filter(|u| u.starts_with("http")) else { continue };
            let lang = jstr(s, &["iso"]).or_else(|| jstr(s, &["language"])).unwrap_or_else(|| "nl".into());
            if !subs.iter().any(|(_, x): &(String, Subtitle)| x.url == u) {
                let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
                subs.push((lang, Subtitle { url: u, ext, name: jstr(s, &["name"]) }));
            }
        }
        let st = &r["stream"];
        let Some(u) = jstr(st, &["streamURL"]) else { continue };
        if st["drm"].is_object() || jstr(st, &["drm"]).is_some() {
            drm = true;
            continue;
        }
        formats.push(if profile == "hls" { Format::hls("hls", &u) } else { Format::dash("dash", &u) });
        // One clear stream is enough; DASH is asked only when HLS is missing or encrypted.
        break;
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("NPO") } else { ExtractError::unavailable("NPO: no stream for this programme") });
    }
    Ok((formats, subs, metadata))
}

/// A programme by product id, with what `detail` (NPO Start's programme record, when known) adds.
async fn programme(http: &Http, prid: &str, page: &str, detail: Option<&Value>, extractor: &str) -> Result<Extracted> {
    let (formats, subs, md) = streams(http, prid, page).await?;
    let mut m = Media {
        id: prid.to_string(),
        title: jstr(&md, &["title"]).unwrap_or_else(|| prid.to_string()),
        extractor: extractor.into(),
        webpage_url: page.into(),
        description: jstr(&md, &["description"]),
        duration: jnum(&md, &["duration"]).filter(|d| *d > 0.0),
        thumbnail: jstr(&md, &["poster"]).filter(|u| u.starts_with("http")),
        uploader: jstr(&md, &["omroep"]).or_else(|| jstr(&md, &["broadcaster"])),
        is_live: Some(prid.starts_with("LI_")),
        formats,
        ..Default::default()
    };
    if let Some(d) = detail {
        if let Some(t) = jstr(d, &["title"]) {
            m.title = t;
        }
        m.description = jstr(d, &["synopsis", "long"]).or_else(|| jstr(d, &["synopsis", "short"])).or(m.description);
        m.duration = jnum(d, &["durationInSeconds"]).filter(|x| *x > 0.0).or(m.duration);
        m.timestamp = jnum(d, &["firstBroadcastDate"]).or_else(|| jnum(d, &["publishedDateTime"])).map(|t| t as i64);
        m.upload_date = m.timestamp.map(date_from_unix);
        m.channel = jstr(d, &["series", "title"]);
        m.channel_id = jstr(d, &["series", "slug"]);
    }
    for (lang, s) in subs {
        m.subtitles.entry(lang).or_default().push(s);
    }
    Ok(Extracted::Video(m))
}

async fn series(http: &Http, url: &str, slug: &str, season: Option<&str>) -> Result<Extracted> {
    let s = http.get_json(&format!("{API}/series-detail?slug={slug}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("NPO: no such series"),
        _ => e,
    })?;
    let ty = jstr(&s, &["type"]).unwrap_or_default();
    let seasons = http.get_json(&format!("{API}/series-seasons?slug={slug}&type={ty}"), &[]).await?;
    let mut entries = Vec::new();
    for se in seasons.as_array().into_iter().flatten() {
        let (Some(guid), Some(sslug)) = (jstr(se, &["guid"]), jstr(se, &["slug"])) else { continue };
        if season.is_some_and(|want| want != sslug) {
            continue;
        }
        // A season NPO doesn't list (403) is skipped.
        let Ok(progs) = http.get_json(&format!("{API}/programs-by-season?guid={guid}"), &[]).await else { continue };
        for p in progs.as_array().into_iter().flatten() {
            let Some(pslug) = jstr(p, &["slug"]) else { continue };
            entries.push(Entry {
                url: format!("https://npo.nl/start/serie/{slug}/{sslug}/{pslug}/afspelen"),
                id: jstr(p, &["productId"]),
                title: jstr(p, &["title"]),
                duration: jnum(p, &["durationInSeconds"]),
                uploader: None,
            });
        }
    }
    let title = jstr(&s, &["title"]).unwrap_or_else(|| slug.to_string());
    Ok(Extracted::Playlist(Playlist {
        id: match season {
            Some(se) => format!("{slug}-{se}"),
            None => slug.to_string(),
        },
        title: match season {
            Some(se) => format!("{title} - {se}"),
            None => title,
        },
        extractor: "NPO".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

/// Product ids of the live channels (`npo-1` .. `npo-3`).
fn live_prid(ch: &str) -> Option<&'static str> {
    match ch.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "npo1" | "nl1" => Some("LI_NL1_4188102"),
        "npo2" | "nl2" => Some("LI_NL2_4188105"),
        "npo3" | "nl3" => Some("LI_NL3_4188107"),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Episode(slug) => {
            let d = http.get_json(&format!("{API}/program-detail?slug={slug}"), &[]).await?;
            let prid = jstr(&d, &["productId"]).ok_or_else(|| ExtractError::unavailable("NPO: no such programme"))?;
            programme(http, &prid, url, Some(&d), "NPO").await
        }
        Kind::Series(slug, season) => series(http, url, &slug, season.as_deref()).await,
        Kind::Prid(prid) => programme(http, &prid, url, None, "NPO").await,
        Kind::Live(ch) => {
            let ch = ch.unwrap_or_else(|| "npo-1".into());
            let prid = match live_prid(&ch) {
                Some(p) => p.to_string(),
                None => {
                    let (_, page) = http.get_text(url, &[]).await?;
                    search(&page, &[r#"media-id="([^"]+)""#, r#"data-prid="([^"]+)""#]).ok_or_else(|| ExtractError::unavailable("NPO: unknown live channel"))?
                }
            };
            let mut r = programme(http, &prid, url, None, "npo.nl:live").await?;
            if let Extracted::Video(m) = &mut r {
                m.is_live = Some(true);
            }
            Ok(r)
        }
        Kind::Radio(st) => {
            let (_, page) = http.get_text(url, &[]).await?;
            let title = search(&page, &[r"data-channel\s*=\s*'([^']+)'"]).map(|t| html_unescape(&t)).unwrap_or_else(|| st.clone());
            let raw = search(&page, &[r"data-streams\s*=\s*'([^']+)'"]).ok_or_else(|| ExtractError::unavailable("NPO Radio: no stream on this page"))?;
            let s: Value = serde_json::from_str(&html_unescape(&raw)).map_err(|_| ExtractError::parse("NPO Radio: bad stream data"))?;
            let u = jstr(&s, &["url"]).ok_or_else(|| ExtractError::unavailable("NPO Radio: no stream"))?;
            let codec = jstr(&s, &["codec"]).unwrap_or_else(|| "mp3".into());
            Ok(Extracted::Video(Media {
                id: st,
                title,
                extractor: "npo.nl:radio".into(),
                webpage_url: url.into(),
                is_live: Some(true),
                formats: vec![Format::http(&codec, &u, &codec).audio_only(&codec)],
                ..Default::default()
            }))
        }
        Kind::RadioFragment(id) => {
            let (_, page) = http.get_text(url, &[]).await?;
            let title = search(&page, &[&format!(r#"href="/radio/[^/]+/fragment/{id}" title="([^"]+)""#)]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone());
            let u = search(&page, &[r"data-streams='([^']+)'"]).ok_or_else(|| ExtractError::unavailable("NPO Radio: no audio on this page"))?;
            let u = html_unescape(&u);
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp3".into());
            Ok(Extracted::Video(Media {
                id,
                title,
                extractor: "npo.nl:radio:fragment".into(),
                webpage_url: url.into(),
                formats: vec![Format::http(&ext, &u, &ext).audio_only(&ext)],
                ..Default::default()
            }))
        }
        Kind::Embed(name) => {
            let (_, page) = http.get_text(url, &[]).await?;
            // The first programme id the page names (a series id, `POMS_S_...`, is not a programme).
            let prid = [
                r#"data-mid="([^"]+)""#,
                r#"data-mid='([^']+)'"#,
                r#"\\?"poms_mid\\?"\s*:\s*\\?"([A-Za-z0-9_]+)"#,
                r#"&quot;media-id&quot;:&quot;([A-Za-z0-9_]+)&quot;"#,
                r#"\\?"media-id\\?"\s*:\s*\\?"([A-Za-z0-9_]+)"#,
            ]
            .iter()
            .flat_map(|p| search_all(&page, p))
            .find(|id| !id.starts_with("POMS_S_"))
                .ok_or_else(|| ExtractError::unavailable(format!("{name}: no programme on this page")))?;
            let mut r = programme(http, &prid, url, None, name).await?;
            if let Extracted::Video(m) = &mut r {
                // "Ademhaling | Schooltv" and the programme's own title: "Ademhaling: <title>".
                if let Some(t) = meta(&page, &["og:title"]).map(|t| t.split(" | ").next().unwrap_or(&t).trim().to_string()).filter(|t| !t.is_empty()) {
                    m.title = if m.title == m.id || m.title == t { t } else { format!("{t}: {}", m.title) };
                }
            }
            Ok(r)
        }
        Kind::List(name) => {
            let (_, page) = http.get_text(url, &[]).await?;
            let (entry_pat, title_pats): (&str, Vec<&str>) = match name {
                "vpro" => (
                    r#"data-media-id="([^"]+)""#,
                    vec![
                        r#"<h1[^>]+class=["'][^"']*\bmedia-platform-title\b[^"']*["'][^>]*>([^<]+)"#,
                        r#"<h5[^>]+class=["'][^"']*\bmedia-platform-subtitle\b[^"']*["'][^>]*>([^<]+)"#,
                    ],
                ),
                "wnl" => (r#"<a[^>]+href="([^"]+)"[^>]+class="js-mid"[^>]*>Deel \d+"#, vec![r#"(?s)<h1[^>]+class="subject"[^>]*>(.+?)</h1>"#]),
                _ => (
                    r#"<figure[^>]+class=["']episode-container\s+episode-page["'][^>]+data-(?:prid|mid)=["'](.+?)["']"#,
                    vec![r#"(?s)<h1[^>]+class=["'][^"']*\bpage-title\b[^"']*["'][^>]*>(.+?)</h1>"#],
                ),
            };
            let entries: Vec<Entry> = search_all(&page, entry_pat)
                .into_iter()
                .map(|v| {
                    let u = if v.starts_with("http") || v.starts_with('/') { url_join(url, &v) } else { format!("https://www.npo.nl/{v}") };
                    Entry { url: u, id: (!v.contains('/')).then_some(v), ..Default::default() }
                })
                .collect();
            let title = search(&page, &title_pats)
                .and_then(|t| super::common::clean(&t))
                .or_else(|| meta(&page, &["og:title"]))
                .unwrap_or_else(|| path_parts(url).last().cloned().unwrap_or_default());
            Ok(Extracted::Playlist(Playlist {
                id: path_parts(url).last().map(|s| s.trim_end_matches(".html").to_string()).unwrap_or_default(),
                title,
                extractor: name.into(),
                webpage_url: url.into(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("http://www.npo.nl/nieuwsuur/22-06-2014/VPWON_1220719"), Some(Kind::Prid("VPWON_1220719".into())));
        assert_eq!(kind("http://www.npo.nl/de-nieuwe-mens-deel-1/21-07-2010/WO_VPRO_043706"), Some(Kind::Prid("WO_VPRO_043706".into())));
        assert_eq!(kind("http://www.ntr.nl/Aap-Poot-Pies/27/detail/Aap-poot-pies/VPWON_1233944#content"), Some(Kind::Prid("VPWON_1233944".into())));
        assert_eq!(kind("http://www.omroepwnl.nl/video/fragment/vandaag-de-dag-verkiezingen__POMS_WNL_853698"), Some(Kind::Prid("POMS_WNL_853698".into())));
        assert_eq!(kind("http://www.npo.nl/jouw-stad-rotterdam/29-01-2017/RBX_FUNX_6683215/RBX_FUNX_7601437"), Some(Kind::Prid("RBX_FUNX_7601437".into())));
        assert_eq!(kind("http://www.zapp.nl/de-bzt-show/gemist/KN_1687547"), Some(Kind::Prid("KN_1687547".into())));
        assert_eq!(kind("https://www.npo3.nl/3onderzoekt/16-09-2015/VPWON_1239870"), Some(Kind::Prid("VPWON_1239870".into())));
        assert_eq!(kind("https://www.npostart.nl/broodje-gezond-ei/28-05-2018/KN_1698996"), Some(Kind::Prid("KN_1698996".into())));
        assert_eq!(kind("https://npo.nl/KN_1698996"), Some(Kind::Prid("KN_1698996".into())));
        assert_eq!(
            kind("https://npo.nl/start/serie/nos-journaal/seizoen-344/nos-journaal_37316/afspelen"),
            Some(Kind::Episode("nos-journaal_37316".into()))
        );
        assert_eq!(kind("https://npo.nl/start/serie/nos-journaal"), Some(Kind::Series("nos-journaal".into(), None)));
        assert_eq!(kind("https://npo.nl/start/serie/nos-journaal/seizoen-344"), Some(Kind::Series("nos-journaal".into(), Some("seizoen-344".into()))));
        assert_eq!(kind("http://www.npo.nl/live/npo-1"), Some(Kind::Live(Some("npo-1".into()))));
        assert_eq!(kind("http://www.npo.nl/live"), Some(Kind::Live(None)));
        assert_eq!(kind("https://www.npostart.nl/live/npo-1"), Some(Kind::Live(Some("npo-1".into()))));
        assert_eq!(kind("http://www.npo.nl/radio/radio-1"), Some(Kind::Radio("radio-1".into())));
        assert_eq!(kind("http://www.npo.nl/radio/radio-5/fragment/174356"), Some(Kind::RadioFragment("174356".into())));
        assert_eq!(kind("http://www.schooltv.nl/video/ademhaling-de-hele-dag/"), Some(Kind::Embed("schooltv")));
        assert_eq!(kind("https://schooltv.nl/video-item/ademhaling-de-hele-dag"), Some(Kind::Embed("schooltv")));
        assert_eq!(kind("http://hetklokhuis.nl/tv-uitzending/3471/Zwaartekrachtsgolven"), Some(Kind::Embed("hetklokhuis")));
        assert_eq!(kind("https://hetklokhuis.nl/kijken/2849-kat"), Some(Kind::Embed("hetklokhuis")));
        assert_eq!(kind("http://tegenlicht.vpro.nl/afleveringen/2012-2013/de-toekomst-komt-uit-afrika.html"), Some(Kind::List("vpro")));
        assert_eq!(kind("http://www.2doc.nl/speel~VARA_101375237~mh17-het-verdriet-van-nederland~.html"), Some(Kind::List("vpro")));
        assert_eq!(kind("http://www.omroepwnl.nl/video/detail/vandaag-de-dag-6-mei__060515"), Some(Kind::List("wnl")));
        assert_eq!(kind("http://anderetijden.nl/programma/1/Andere-Tijden/aflevering/676/Duitse-soldaten"), Some(Kind::List("anderetijden")));
        assert!(!matches("https://npo.nl/start"));
        assert!(!matches("https://www.npo.nl/over-npo"));
        assert!(is_prid("POW_00529679") && is_prid("LI_NL1_4188102") && !is_prid("nieuwsuur"));
    }
}
