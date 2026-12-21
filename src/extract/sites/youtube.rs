//! YouTube: videos, shorts, live, music, playlists, channels and `ytsearchN:` searches.
//!
//! Video formats come from the InnerTube `player` API with clients that hand out plain stream URLs (no signature
//! cipher, no JavaScript): iOS, visionOS and Android VR, tried in turn, like yt-dlp's JS-less path. Listings come from
//! the page's `ytInitialData` plus `browse` continuations.

use crate::extract::util::{find_objects_with, jnum, jpath, json_after, jstr, ju64, mime_ext, split_codecs};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Protocol, Result, Subtitle, Thumbnail};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const PLAYER_API: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const BROWSE_API: &str = "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false";
const NEXT_API: &str = "https://www.youtube.com/youtubei/v1/search?prettyPrint=false";
const WEB_VERSION: &str = "2.20251212.01.00";

/// An InnerTube client that returns stream URLs without a cipher. Values follow yt-dlp's `INNERTUBE_CLIENTS`.
struct Client {
    name: &'static str,
    id: &'static str,
    version: &'static str,
    user_agent: &'static str,
    extra: fn() -> Value,
}

const CLIENTS: &[Client] = &[
    // visionOS first, as yt-dlp does without a JavaScript runtime: plain URLs that need no PO token.
    Client {
        name: "VISIONOS",
        id: "101",
        version: "1.02",
        user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        extra: || json!({"deviceMake":"Apple","deviceModel":"RealityDevice17,1","osName":"visionOS","osVersion":"26.5.23O471"}),
    },
    Client {
        name: "ANDROID_VR",
        id: "28",
        version: "1.65.10",
        user_agent: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        extra: || json!({"deviceMake":"Oculus","deviceModel":"Quest 3","androidSdkVersion":32,"osName":"Android","osVersion":"12L"}),
    },
    // Last: without a PO token its HTTPS URLs stop serving after a few hundred kilobytes (yt-dlp marks them
    // "PO token required"), so it only helps when the others give nothing. 20.03.02, not yt-dlp's newer 21.x:
    // from 21.x on, iOS answers with SABR streaming only (no plain URLs).
    Client {
        name: "IOS",
        id: "5",
        version: "20.03.02",
        user_agent: "com.google.ios.youtube/20.03.02 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        extra: || json!({"deviceMake":"Apple","deviceModel":"iPhone16,2","osName":"iPhone","osVersion":"18.3.2.22D82"}),
    },
];

pub fn matches(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    url.starts_with("ytsearch")
        || h == "youtube.com"
        || h.ends_with(".youtube.com")
        || h == "youtu.be"
        || h == "youtube-nocookie.com"
        || h.ends_with(".youtube-nocookie.com")
}

fn is_id(s: &str) -> bool {
    s.len() == 11 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The video id in a YouTube link, if it names one video.
pub fn video_id(url: &str) -> Option<String> {
    if is_id(url) {
        return Some(url.to_string());
    }
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_start_matches("www.");
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
    if host == "youtu.be" {
        return segs.first().filter(|s| is_id(s)).map(|s| s.to_string());
    }
    if let Some(v) = u.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.into_owned()) {
        if is_id(&v) {
            return Some(v);
        }
    }
    match segs.as_slice() {
        [kind, id, ..] if matches!(*kind, "shorts" | "live" | "embed" | "v" | "e") && is_id(id) => Some(id.to_string()),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(q) = url.strip_prefix("ytsearch") {
        let (n, query) = q.split_once(':').ok_or_else(|| ExtractError::parse("ytsearch needs `ytsearch:query`"))?;
        let n = match n {
            "" => 1,
            "all" => 1000,
            n => n.parse().map_err(|_| ExtractError::parse(format!("bad search count `{n}`")))?,
        };
        return search(http, query, n).await.map(Extracted::Playlist);
    }
    let list = crate::extract::util::query_param(url, "list");
    if let Some(id) = video_id(url) {
        return video(http, &id).await.map(Extracted::Video);
    }
    if let Some(list) = list {
        return playlist(http, &list).await.map(Extracted::Playlist);
    }
    channel(http, url).await.map(Extracted::Playlist)
}

/// Text of a YouTube text object: `simpleText`, `runs[].text`, or a view-model `content`.
fn text(v: &Value) -> Option<String> {
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        let s: String = runs.iter().filter_map(|r| r.get("text").and_then(Value::as_str)).collect();
        return (!s.is_empty()).then_some(s);
    }
    v.get("content").and_then(Value::as_str).map(str::to_string).or_else(|| v.as_str().map(str::to_string))
}

/// The visitor id YouTube's pages hand a new browser session (`VISITOR_DATA`), read once per run. Player requests
/// that carry it are answered as a normal session's; without it this network's requests from the app clients get
/// "Sign in to confirm you're not a bot". yt-dlp sends it the same way (from the watch page's ytcfg).
async fn visitor_data(http: &Http, id: &str) -> Option<String> {
    static CACHE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    if let Some(v) = CACHE.lock().ok().and_then(|c| c.clone()) {
        return Some(v);
    }
    let (_, page) = http.get_text(&format!("https://www.youtube.com/watch?v={id}&hl=en"), &[("Accept-Language", "en-US,en;q=0.9")]).await.ok()?;
    let v = page.split("\"VISITOR_DATA\":\"").nth(1)?.split('"').next()?.to_string();
    if v.is_empty() {
        return None;
    }
    if let Ok(mut c) = CACHE.lock() {
        *c = Some(v.clone());
    }
    Some(v)
}

async fn player(http: &Http, id: &str) -> Result<(Value, &'static Client)> {
    let mut last_reason = String::from("no client could play this video");
    let mut login = false;
    let visitor = visitor_data(http, id).await;
    for c in CLIENTS {
        let mut client = json!({"clientName": c.name, "clientVersion": c.version, "hl": "en", "gl": "US", "timeZone": "UTC", "utcOffsetMinutes": 0});
        if let (Value::Object(m), Value::Object(extra)) = (&mut client, (c.extra)()) {
            m.extend(extra);
        }
        if let (Value::Object(m), Some(v)) = (&mut client, &visitor) {
            m.insert("visitorData".into(), json!(v));
        }
        let body = json!({
            "context": {"client": client},
            "videoId": id,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "playbackContext": {"contentPlaybackContext": {"html5Preference": "HTML5_PREF_WANTS"}},
        });
        let mut headers = vec![
            ("X-YouTube-Client-Name", c.id),
            ("X-YouTube-Client-Version", c.version),
            ("User-Agent", c.user_agent),
            ("Origin", "https://www.youtube.com"),
        ];
        if let Some(v) = &visitor {
            headers.push(("X-Goog-Visitor-Id", v.as_str()));
        }
        let resp = match http.post_json(PLAYER_API, &body, &headers).await {
            Ok(r) => r,
            Err(e) => {
                last_reason = e.message;
                continue;
            }
        };
        let status = jstr(&resp, &["playabilityStatus", "status"]).unwrap_or_default();
        let reason = jstr(&resp, &["playabilityStatus", "reason"]).unwrap_or_default();
        // Usable only with plain URLs (or an HLS manifest): a SABR-only answer needs YouTube's own player protocol.
        let sd = resp.get("streamingData");
        let has_streams = sd.is_some_and(|sd| {
            sd.get("hlsManifestUrl").is_some()
                || ["formats", "adaptiveFormats"]
                    .iter()
                    .any(|k| sd.get(*k).and_then(Value::as_array).is_some_and(|a| a.iter().any(|f| f.get("url").is_some())))
        });
        match status.as_str() {
            "OK" if has_streams => return Ok((resp, c)),
            "OK" => last_reason = format!("the {} client got no direct stream URLs", c.name),
            "LOGIN_REQUIRED" => {
                login = true;
                last_reason = reason;
            }
            "ERROR" => return Err(ExtractError::unavailable(if reason.is_empty() { "Video unavailable".into() } else { reason })),
            _ => last_reason = if reason.is_empty() { status } else { reason },
        }
    }
    Err(if login { ExtractError::login(last_reason) } else { ExtractError::unavailable(last_reason) })
}

async fn video(http: &Http, id: &str) -> Result<Media> {
    let (resp, client) = player(http, id).await?;
    let vd = resp.get("videoDetails").cloned().unwrap_or(Value::Null);
    let sd = resp.get("streamingData").cloned().unwrap_or(Value::Null);
    let duration = jnum(&vd, &["lengthSeconds"]).filter(|d| *d > 0.0);
    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".to_string(), client.user_agent.to_string());

    let mut formats = Vec::new();
    // (format, adaptive?): `formats` are progressive files with picture and sound, `adaptiveFormats` one of the two.
    let raw: Vec<(&Value, bool)> = [("formats", false), ("adaptiveFormats", true)]
        .iter()
        .filter_map(|(k, adaptive)| sd.get(*k).and_then(Value::as_array).map(|a| a.iter().map(move |f| (f, *adaptive))))
        .flatten()
        .collect();
    for (f, adaptive) in raw {
        let Some(url) = f.get("url").and_then(Value::as_str) else { continue };
        let itag = jstr(f, &["itag"]).unwrap_or_default();
        let mime = jstr(f, &["mimeType"]).unwrap_or_default();
        let codecs = mime.split("codecs=").nth(1).unwrap_or("").trim_matches(|c| c == '"' || c == ' ');
        let (mut vcodec, mut acodec) = split_codecs(codecs);
        let is_audio = mime.starts_with("audio/");
        if is_audio {
            vcodec = Some("none".into());
        } else if adaptive {
            acodec = Some("none".into());
        }
        let ext = mime_ext(&mime).unwrap_or(if is_audio { "m4a" } else { "mp4" }).to_string();
        let ext = if ext == "webm" && is_audio { "webm".to_string() } else { ext };
        let drc = f.get("isDrc").and_then(Value::as_bool).unwrap_or(false);
        let track = f.get("audioTrack");
        let lang_id = track.and_then(|t| jstr(t, &["id"])).map(|s| s.split('.').next().unwrap_or("").to_string());
        let original = track.and_then(|t| t.get("audioIsDefault")).and_then(Value::as_bool).unwrap_or(true);
        let mut format_id = itag.clone();
        if let Some(l) = lang_id.as_deref().filter(|l| !l.is_empty()) {
            format_id = format!("{format_id}-{l}");
        }
        if drc {
            format_id = format!("{format_id}-drc");
        }
        let hdr = jstr(f, &["colorInfo", "transferCharacteristics"]).map(|t| {
            if t.contains("2084") {
                "HDR10".to_string()
            } else if t.contains("HLG") {
                "HLG".to_string()
            } else {
                "SDR".to_string()
            }
        });
        let mut note = jstr(f, &["qualityLabel"]).or_else(|| jstr(f, &["audioQuality"]).map(|q| q.replace("AUDIO_QUALITY_", "").to_lowercase()));
        if let Some(name) = track.and_then(|t| jstr(t, &["displayName"])) {
            note = Some(format!("{}{name}", note.map(|n| format!("{n}, ")).unwrap_or_default()));
        }
        if drc {
            note = Some(format!("{}DRC", note.map(|n| format!("{n}, ")).unwrap_or_default()));
        }
        formats.push(Format {
            format_id,
            url: url.to_string(),
            ext,
            protocol: Protocol::Https,
            vcodec,
            acodec,
            width: ju64(f, &["width"]).map(|n| n as u32),
            height: ju64(f, &["height"]).map(|n| n as u32),
            fps: jnum(f, &["fps"]),
            tbr: jnum(f, &["averageBitrate"]).or_else(|| jnum(f, &["bitrate"])).map(|b| b / 1000.0),
            abr: if is_audio { jnum(f, &["averageBitrate"]).or_else(|| jnum(f, &["bitrate"])).map(|b| b / 1000.0) } else { None },
            asr: ju64(f, &["audioSampleRate"]).map(|n| n as u32),
            filesize: ju64(f, &["contentLength"]),
            language: lang_id.filter(|l| !l.is_empty()),
            format_note: note,
            dynamic_range: hdr,
            // DRC audio and dubbed tracks rank below the original mix, as in yt-dlp.
            preference: Some(if drc { -2 } else if !original { -1 } else { 0 }),
            http_headers: headers.clone(),
            ..Default::default()
        });
    }
    if let Some(hls) = jstr(&sd, &["hlsManifestUrl"]) {
        formats.push(Format {
            format_id: "hls".into(),
            url: hls,
            ext: "mp4".into(),
            protocol: Protocol::M3u8,
            preference: Some(-5),
            http_headers: headers.clone(),
            ..Default::default()
        });
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("YouTube returned no playable formats (DRM or a sign-in wall)"));
    }

    let (subtitles, automatic_captions) = captions(&resp);
    let mut thumbnails: Vec<Thumbnail> = jpath(&vd, &["thumbnail", "thumbnails"])
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    Some(Thumbnail {
                        url: jstr(t, &["url"])?,
                        width: ju64(t, &["width"]).map(|n| n as u32),
                        height: ju64(t, &["height"]).map(|n| n as u32),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    thumbnails.push(Thumbnail { url: format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"), width: Some(1280), height: Some(720) });
    let micro = resp.pointer("/microformat/playerMicroformatRenderer").cloned().unwrap_or(Value::Null);
    let upload_date = jstr(&micro, &["uploadDate"])
        .or_else(|| jstr(&micro, &["publishDate"]))
        .and_then(|d| crate::extract::util::date_from_iso(&d));

    Ok(Media {
        id: id.to_string(),
        title: jstr(&vd, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "youtube".into(),
        webpage_url: format!("https://www.youtube.com/watch?v={id}"),
        uploader: jstr(&vd, &["author"]),
        uploader_id: jstr(&micro, &["ownerProfileUrl"]).and_then(|u| u.rsplit('/').next().map(str::to_string)),
        channel: jstr(&vd, &["author"]),
        channel_id: jstr(&vd, &["channelId"]),
        upload_date,
        duration,
        description: jstr(&vd, &["shortDescription"]),
        view_count: ju64(&vd, &["viewCount"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        is_live: vd.get("isLive").and_then(Value::as_bool).or(Some(false)),
        tags: vd
            .get("keywords")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        formats,
        subtitles,
        automatic_captions,
        http_headers: headers,
        ..Default::default()
    })
}

type SubMap = BTreeMap<String, Vec<Subtitle>>;

fn captions(resp: &Value) -> (SubMap, SubMap) {
    let mut subs = SubMap::new();
    let mut auto = SubMap::new();
    let Some(r) = resp.pointer("/captions/playerCaptionsTracklistRenderer") else { return (subs, auto) };
    let tracks = r.get("captionTracks").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut asr_base = None;
    for t in &tracks {
        let (Some(base), Some(lang)) = (jstr(t, &["baseUrl"]), jstr(t, &["languageCode"])) else { continue };
        let base = base.replace("&fmt=srv3", "");
        let name = t.get("name").and_then(text);
        let entry = |fmt: &str| Subtitle { url: format!("{base}&fmt={fmt}"), ext: fmt.to_string(), name: name.clone() };
        let list = vec![entry("vtt"), entry("srv3"), entry("json3")];
        if jstr(t, &["kind"]).as_deref() == Some("asr") {
            asr_base = Some(base.clone());
            auto.insert(lang, list);
        } else {
            subs.insert(lang, list);
        }
    }
    // Machine translations of the spoken-language track, as yt-dlp lists them.
    if let Some(base) = asr_base.or_else(|| tracks.first().and_then(|t| jstr(t, &["baseUrl"]))) {
        for l in r.get("translationLanguages").and_then(Value::as_array).into_iter().flatten() {
            if let Some(code) = jstr(l, &["languageCode"]) {
                auto.entry(code.clone()).or_insert_with(|| {
                    vec![Subtitle {
                        url: format!("{base}&fmt=vtt&tlang={code}"),
                        ext: "vtt".into(),
                        name: l.get("languageName").and_then(text),
                    }]
                });
            }
        }
    }
    (subs, auto)
}

/// The video entries anywhere inside a page's data, in order, without repeats.
fn collect_entries(data: &Value, out: &mut Vec<Entry>, seen: &mut std::collections::HashSet<String>) {
    match data {
        Value::Object(m) => {
            for (k, v) in m {
                let entry = match k.as_str() {
                    "playlistVideoRenderer" | "videoRenderer" | "gridVideoRenderer" | "compactVideoRenderer" | "playlistPanelVideoRenderer" => {
                        jstr(v, &["videoId"]).map(|id| Entry {
                            url: format!("https://www.youtube.com/watch?v={id}"),
                            title: v.get("title").and_then(text),
                            duration: jnum(v, &["lengthSeconds"]).or_else(|| {
                                v.get("lengthText").and_then(text).and_then(|t| crate::extract::util::parse_duration(&t))
                            }),
                            uploader: v
                                .get("shortBylineText")
                                .or_else(|| v.get("ownerText"))
                                .or_else(|| v.get("longBylineText"))
                                .and_then(text),
                            id: Some(id),
                        })
                    }
                    "reelItemRenderer" => jstr(v, &["videoId"]).map(|id| Entry {
                        url: format!("https://www.youtube.com/shorts/{id}"),
                        title: v.get("headline").and_then(text),
                        id: Some(id),
                        ..Default::default()
                    }),
                    "shortsLockupViewModel" => {
                        jstr(v, &["onTap", "innertubeCommand", "reelWatchEndpoint", "videoId"]).map(|id| Entry {
                            url: format!("https://www.youtube.com/shorts/{id}"),
                            title: jstr(v, &["overlayMetadata", "primaryText", "content"]),
                            id: Some(id),
                            ..Default::default()
                        })
                    }
                    "lockupViewModel" if jstr(v, &["contentType"]).as_deref() == Some("LOCKUP_CONTENT_TYPE_VIDEO") => {
                        jstr(v, &["contentId"]).map(|id| Entry {
                            url: format!("https://www.youtube.com/watch?v={id}"),
                            title: jstr(v, &["metadata", "lockupMetadataViewModel", "title", "content"]),
                            id: Some(id),
                            ..Default::default()
                        })
                    }
                    _ => None,
                };
                match entry {
                    Some(e) => {
                        if seen.insert(e.id.clone().unwrap_or_default()) {
                            out.push(e);
                        }
                    }
                    None => collect_entries(v, out, seen),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect_entries(v, out, seen)),
        _ => {}
    }
}

fn continuation(data: &Value) -> Option<String> {
    let mut found = Vec::new();
    find_objects_with(data, "continuationCommand", &mut found);
    found.iter().rev().find_map(|o| jstr(o, &["continuationCommand", "token"]))
}

fn web_context(version: &str) -> Value {
    json!({"client": {"clientName": "WEB", "clientVersion": version, "hl": "en", "gl": "US"}})
}

/// Reads a listing page and follows its continuations until `limit` entries.
async fn listing(http: &Http, page_url: &str, limit: usize) -> Result<(Value, Vec<Entry>)> {
    let (_, html) = http.get_text(page_url, &[("Cookie", "SOCS=CAI; CONSENT=YES+")]).await?;
    let data = json_after(&html, "var ytInitialData = ")
        .or_else(|| json_after(&html, "window[\"ytInitialData\"] = "))
        .or_else(|| json_after(&html, "ytInitialData = "))
        .ok_or_else(|| ExtractError::parse("YouTube page without ytInitialData"))?;
    if let Some(alert) = data.pointer("/alerts/0/alertRenderer").and_then(|a| a.get("text")).and_then(text) {
        if data.get("contents").is_none() {
            return Err(ExtractError::unavailable(alert));
        }
    }
    let version = crate::extract::util::json_after(&html, "ytcfg.set(")
        .and_then(|c| jstr(&c, &["INNERTUBE_CLIENT_VERSION"]))
        .unwrap_or_else(|| WEB_VERSION.to_string());
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    collect_entries(&data, &mut entries, &mut seen);
    let mut token = continuation(&data);
    let is_search = page_url.contains("/results?");
    while let Some(t) = token.take() {
        if entries.len() >= limit {
            break;
        }
        let api = if is_search { NEXT_API } else { BROWSE_API };
        let body = json!({"context": web_context(&version), "continuation": t});
        let more = http
            .post_json(api, &body, &[("X-YouTube-Client-Name", "1"), ("X-YouTube-Client-Version", &version), ("Origin", "https://www.youtube.com")])
            .await?;
        let before = entries.len();
        collect_entries(&more, &mut entries, &mut seen);
        if entries.len() == before {
            break;
        }
        token = continuation(&more);
    }
    entries.truncate(limit);
    Ok((data, entries))
}

async fn playlist(http: &Http, list: &str) -> Result<Playlist> {
    let url = format!("https://www.youtube.com/playlist?list={list}");
    let (data, entries) = listing(http, &url, usize::MAX).await?;
    let title = data
        .pointer("/metadata/playlistMetadataRenderer/title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| data.pointer("/header/playlistHeaderRenderer/title").and_then(text))
        .or_else(|| data.pointer("/microformat/microformatDataRenderer/title").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| list.to_string());
    if entries.is_empty() {
        return Err(ExtractError::unavailable("this playlist is empty, private or doesn't exist"));
    }
    Ok(Playlist {
        id: list.to_string(),
        title,
        extractor: "youtube:playlist".into(),
        webpage_url: url,
        uploader: data.pointer("/header/playlistHeaderRenderer/ownerText").and_then(text),
        entries,
    })
}

/// A channel or handle link: its Videos tab unless the link names another tab (shorts, streams, playlists).
async fn channel(http: &Http, url: &str) -> Result<Playlist> {
    let u = url::Url::parse(url).map_err(|_| ExtractError::unsupported(url))?;
    let segs: Vec<String> = u.path_segments().map(|s| s.filter(|p| !p.is_empty()).map(str::to_string).collect()).unwrap_or_default();
    let base_len = match segs.first().map(String::as_str) {
        Some(s) if s.starts_with('@') => 1,
        Some("channel" | "c" | "user") if segs.len() >= 2 => 2,
        _ => return Err(ExtractError::unsupported(url)),
    };
    let base = format!("https://www.youtube.com/{}", segs[..base_len].join("/"));
    let tab = segs.get(base_len).cloned().unwrap_or_else(|| "videos".into());
    let page = format!("{base}/{tab}");
    let (data, entries) = listing(http, &page, usize::MAX).await?;
    let name = data
        .pointer("/metadata/channelMetadataRenderer/title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| segs[base_len - 1].clone());
    let id = data
        .pointer("/metadata/channelMetadataRenderer/externalId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| segs[base_len - 1].clone());
    Ok(Playlist {
        id,
        title: format!("{name} - {}", capitalize(&tab)),
        extractor: "youtube:tab".into(),
        webpage_url: page,
        uploader: Some(name),
        entries,
    })
}

async fn search(http: &Http, query: &str, n: usize) -> Result<Playlist> {
    let q: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    // sp=EgIQAQ%3D%3D keeps results to videos.
    let page = format!("https://www.youtube.com/results?search_query={q}&sp=EgIQAQ%253D%253D");
    let (_, entries) = listing(http, &page, n).await?;
    Ok(Playlist {
        id: query.to_string(),
        title: query.to_string(),
        extractor: "youtube:search".into(),
        webpage_url: page,
        uploader: None,
        entries,
    })
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_video_ids() {
        for u in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10",
            "https://youtu.be/dQw4w9WgXcQ?si=x",
            "https://youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=RD",
            "dQw4w9WgXcQ",
        ] {
            assert_eq!(video_id(u).as_deref(), Some("dQw4w9WgXcQ"), "{u}");
        }
        assert_eq!(video_id("https://www.youtube.com/playlist?list=PL123"), None);
        assert_eq!(video_id("https://www.youtube.com/@Blender"), None);
        assert!(matches("ytsearch5:rust"));
        assert!(matches("https://m.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!matches("https://notyoutube.com/watch"));
    }

    #[test]
    fn collects_listing_entries() {
        let data = serde_json::json!({"contents":[
            {"playlistVideoRenderer":{"videoId":"aaaaaaaaaaa","title":{"runs":[{"text":"One"}]},"lengthSeconds":"61"}},
            {"richItemRenderer":{"content":{"videoRenderer":{"videoId":"bbbbbbbbbbb","title":{"simpleText":"Two"}}}}},
            {"lockupViewModel":{"contentType":"LOCKUP_CONTENT_TYPE_VIDEO","contentId":"ccccccccccc","metadata":{"lockupMetadataViewModel":{"title":{"content":"Three"}}}}},
            {"playlistVideoRenderer":{"videoId":"aaaaaaaaaaa"}},
            {"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"TOK"}}}}
        ]});
        let mut out = Vec::new();
        collect_entries(&data, &mut out, &mut Default::default());
        let ids: Vec<_> = out.iter().map(|e| e.id.clone().unwrap()).collect();
        assert_eq!(ids, ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"]);
        assert_eq!(out[0].duration, Some(61.0));
        assert_eq!(out[2].title.as_deref(), Some("Three"));
        assert_eq!(continuation(&data).as_deref(), Some("TOK"));
    }
}
