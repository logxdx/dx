//! Japan's Diet: the House of Representatives' Internet TV (shugiintv.go.jp) — today's live proceedings (the top
//! page, as a playlist), one live room or proceeding (`index.php?room_id=roomNN`, `?live_deli_id=<n>`) and the video
//! library (`index.php?ex=VL&...&deli_id=<n>`, with the speakers as chapters) — and the House of Councillors' archive
//! (`webtv.sangiin.go.jp/webtv/detail.php?sid=<n>`). Both play through the mediasp.jp player, whose page names the
//! HLS link (or, live, the channel info that does); the old pages' links are read too.

use super::common::cap;
use crate::extract::util::{html_unescape, url_join};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

const SHUGIIN: &str = "https://www.shugiintv.go.jp";

enum Kind {
    LiveIndex,
    Room(String),
    LiveDeli(String),
    Vod(String),
    Sangiin(String),
    SangiinIndex,
}

fn kind(url: &str) -> Option<Kind> {
    let shu = r"^https?://(?:www\.)?shugiintv\.go\.jp/(?:jp/|en/)?";
    if let Some(id) = cap(&format!(r"{shu}index\.php\?ex=VL(?:&[^=]+=[^&]*)*&deli_id=(\d+)"), url, "") {
        return Some(Kind::Vod(id));
    }
    if let Some(id) = cap(&format!(r"{shu}index\.php\?(?:[^#]*&)?room_id=(room\d+)"), url, "") {
        return Some(Kind::Room(id));
    }
    if let Some(id) = cap(&format!(r"{shu}index\.php\?(?:[^#]*&)?live_deli_id=(\d+)"), url, "") {
        return Some(Kind::LiveDeli(id));
    }
    if crate::extract::util::regex_cached(r"^https?://(?:www\.)?shugiintv\.go\.jp/(?:(?:jp|en)(?:/index\.php)?|index\.php)?/?(?:#.*)?$").ok()?.is_match(url) {
        return Some(Kind::LiveIndex);
    }
    if let Some(id) = cap(r"^https?://www\.webtv\.sangiin\.go\.jp/webtv/detail\.php\?sid=(\d+)", url, "") {
        return Some(Kind::Sangiin(id));
    }
    crate::extract::util::regex_cached(r"^https?://www\.webtv\.sangiin\.go\.jp/webtv/index\.php").ok()?.is_match(url).then_some(Kind::SangiinIndex)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// `令和5年3月24日` / `2022年3月23日（水）` -> `YYYYMMDD`.
fn japanese_date(text: &str) -> Option<String> {
    let t: String = text.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}').collect();
    let t = t.replace("元年", "1年");
    let c = crate::extract::util::regex_cached(r"(明治|大正|昭和|平成|令和)?(\d+)年(\d+)月(\d+)日").ok()?.captures(&t)?;
    let mut y: i32 = c[2].parse().ok()?;
    if let Some(era) = c.get(1) {
        // Year 1 of an era is the year it began (令和元年 = 2019).
        y += match era.as_str() {
            "明治" => 1867,
            "大正" => 1911,
            "昭和" => 1925,
            "平成" => 1988,
            _ => 2018,
        };
    }
    Some(format!("{y:04}{:02}{:02}", c[3].parse::<u32>().ok()?, c[4].parse::<u32>().ok()?))
}

/// `1時間2分3秒` / `02分` -> seconds.
fn japanese_duration(text: &str) -> Option<f64> {
    let t: String = text.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}').collect();
    let c = crate::extract::util::regex_cached(r"(?:(\d+)日間?)?(?:(\d+)時間?)?(?:(\d+)分)?(?:(\d+)秒)?").ok()?.captures(&t)?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
    let s = n(4) + n(3) * 60.0 + n(2) * 3600.0 + n(1) * 86400.0;
    (s > 0.0).then_some(s)
}

fn strip_tags(s: &str) -> String {
    let s = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(s, "").into_owned()).unwrap_or_else(|_| s.to_string());
    html_unescape(s.trim())
}

/// What a mediasp.jp player page says: (HLS link, is live, poster).
async fn mediasp(http: &Http, player: &str, referer: &str) -> Result<(String, bool, Option<String>)> {
    let player = html_unescape(player);
    let player = if player.starts_with("//") { format!("https:{player}") } else { player };
    let (_, js) = http.get_text(&player, &[("Referer", referer)]).await?;
    let live = js.contains("isLive:!0");
    let poster = cap(r#"posterImage:"([^"]+)""#, &js, "");
    if let Some(u) = cap(r#"video_info:\[\{[^\]]*?url:"(https?://[^"]+)""#, &js, "") {
        return Ok((u, live, poster));
    }
    // A live channel: its channel info names the manifest next to it.
    let info_url = cap(r#"channel_info:\{url:"(https?://[^"]+)""#, &js, "").ok_or_else(|| ExtractError::unavailable("mediasp: the player has no stream (the proceeding may not have started)"))?;
    let info = http.get_json(&info_url, &[("Referer", referer)]).await?;
    if info["status"]["output"].as_str().is_some_and(|o| o != "active") {
        return Err(ExtractError::unavailable("This proceeding is not being broadcast right now"));
    }
    let manifest = info["manifest"].as_str().unwrap_or("index.m3u8");
    Ok((url_join(&info_url, manifest), true, poster))
}

/// The page's mediasp player link: the one next to `deli` in the list when given, else the page's player script.
fn player_link(html: &str, deli: Option<&str>) -> Option<String> {
    if let Some(d) = deli {
        let re = format!(r#"live_deli_id={d}"[^>]*data-msp-src="([^"]+)""#);
        if let Some(p) = cap(&re, html, "") {
            return Some(p);
        }
    }
    cap(r#"<script[^>]+src="((?:https?:)?//public\.mediasp\.jp/v1/player\?[^"]+)""#, html, "")
        .or_else(|| cap(r#"data-msp-src="((?:https?:)?//public\.mediasp\.jp/v1/player\?[^"]+)""#, html, ""))
        .or_else(|| cap(r#""player_src":"((?:[^"\\]|\\.)+)""#, html, "").and_then(|s| serde_json::from_str::<String>(&format!("\"{s}\"")).ok()))
}

/// Today's live proceedings on the top page: (live_deli_id, title).
fn live_rooms(html: &str) -> Vec<(String, String)> {
    let re = crate::extract::util::regex_cached(r#"(?s)<a[^>]+class="[^"]*play_live[^"]*"[^>]+href="[^"]*\?live_deli_id=(\d+)"[^>]*>(.+?)</a>"#).expect("valid regex");
    let mut out: Vec<(String, String)> = Vec::new();
    for c in re.captures_iter(html) {
        if !out.iter().any(|(i, _)| *i == c[1]) {
            out.push((c[1].to_string(), strip_tags(&c[2])));
        }
    }
    // The old page's rooms.
    let old = crate::extract::util::regex_cached(r#"(?s)<a\s+href="[^"]+\?room_id=(room\d+)"\s*class="play_live".+?class="s12_14">(.+?)</td>"#).expect("valid regex");
    for c in old.captures_iter(html) {
        out.push((c[1].to_string(), strip_tags(&c[2])));
    }
    out
}

/// The library page's speakers as chapters (start from each link's `time=`; the last ends after its duration).
fn vod_chapters(html: &str) -> Vec<Chapter> {
    let re = crate::extract::util::regex_cached(r#"(?s)<li class="sp-row">.*?time=([\d.]+)">[^<]*</a><a[^>]+class="sp-nm[^"]*"[^>]*>(.+?)</a>(?:<span class="sp-dur">([^<]*)</span>)?"#).expect("valid regex");
    let mut ch: Vec<(f64, String, Option<f64>)> = re
        .captures_iter(html)
        .filter_map(|c| Some((c[1].parse().ok()?, strip_tags(&c[2]), c.get(3).and_then(|d| japanese_duration(d.as_str())))))
        .collect();
    if ch.is_empty() {
        // The old page: `<A HREF="...time=N" class="play_vod">name</A>`.
        let old = crate::extract::util::regex_cached(r#"(?i)<A\s+HREF="([^"]+?)"\s*class="play_vod">([^<].*?)</A>"#).expect("valid regex");
        ch = old
            .captures_iter(html)
            .filter_map(|c| Some((cap(r"time=([\d.]+)", &c[1], "")?.parse().ok()?, strip_tags(&c[2]), None)))
            .collect();
    }
    let mut out = Vec::new();
    for (i, (start, title, dur)) in ch.iter().enumerate() {
        let end = match ch.get(i + 1) {
            Some((next, _, _)) => *next,
            None => dur.map(|d| start + d).unwrap_or(*start),
        };
        out.push(Chapter { start_time: *start, end_time: end, title: title.clone() });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::SangiinIndex => Err(ExtractError::new(
            "UNSUPPORTED_URL",
            "Sangiin: copy the link from the button below the video description, or the URL of the frame showing the video",
        )),
        Kind::LiveIndex => {
            let (_, html) = http.get_text(&format!("{SHUGIIN}/index.php"), &[]).await?;
            let entries: Vec<Entry> = live_rooms(&html)
                .into_iter()
                .map(|(id, title)| Entry {
                    url: if id.starts_with("room") { format!("{SHUGIIN}/index.php?room_id={id}") } else { format!("{SHUGIIN}/index.php?live_deli_id={id}") },
                    id: Some(id),
                    title: Some(title),
                    ..Default::default()
                })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("Shugiin: no proceedings are being broadcast right now"));
            }
            Ok(Extracted::Playlist(Playlist {
                id: "shugiintv-live".into(),
                title: "All proceedings for today".into(),
                extractor: "ShugiinItvLive".into(),
                webpage_url: url.to_string(),
                entries,
                ..Default::default()
            }))
        }
        Kind::Room(id) | Kind::LiveDeli(id) => {
            let page = if id.starts_with("room") { format!("{SHUGIIN}/index.php?room_id={id}") } else { format!("{SHUGIIN}/index.php?live_deli_id={id}") };
            let (_, html) = http.get_text(&page, &[]).await?;
            let deli = (!id.starts_with("room")).then_some(id.as_str());
            let (m3u8, poster) = match player_link(&html, deli) {
                Some(p) => {
                    let (u, _, poster) = mediasp(http, &p, &page).await?;
                    (u, poster)
                }
                // The old live rooms' fixed links.
                None if id.starts_with("room") => (format!("https://hlslive.shugiintv.go.jp/{id}/amlst:{id}/playlist.m3u8"), None),
                None => return Err(ExtractError::unavailable("Shugiin: this proceeding is not being broadcast")),
            };
            let title = live_rooms(&html).into_iter().find(|(i, _)| *i == id).map(|(_, t)| t).unwrap_or_else(|| format!("衆議院インターネット審議中継 {id}"));
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title,
                extractor: "ShugiinItvLiveRoom".into(),
                webpage_url: url.to_string(),
                thumbnail: poster,
                is_live: Some(true),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
        Kind::Vod(id) => {
            let page = format!("{SHUGIIN}/index.php?ex=VL&media_type=&deli_id={id}");
            let (_, html) = http.get_text(&page, &[]).await?;
            let (m3u8, poster) = match cap(r#"id="vtag_src_base_vod"\s*value="(http.+?\.m3u8)""#, &html, "") {
                Some(u) => (u.replacen("http://", "https://", 1), None),
                None => {
                    let p = player_link(&html, None).ok_or_else(|| ExtractError::unavailable("Shugiin: no video for this proceeding"))?;
                    let (u, _, poster) = mediasp(http, &p, &page).await?;
                    (u, poster)
                }
            };
            let title = cap(r#"<h2 class="v-meta-ttl">(.+?)</h2>"#, &html, "")
                .or_else(|| cap(r"<td\s+align=.left.>(.+)\s*\(\d+分\)", &html, ""))
                .map(|t| strip_tags(&t))
                .unwrap_or_else(|| format!("衆議院 {id}"));
            let date = cap(r#"<span class="v-meta-date">([^<]+)</span>"#, &html, "")
                .or_else(|| cap(r"開会日</td>\s*<td.+?/td>\s*<TD>(.+?)</TD>", &html, ""))
                .and_then(|d| japanese_date(&d));
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title,
                extractor: "ShugiinItvVod".into(),
                webpage_url: url.to_string(),
                upload_date: date,
                thumbnail: poster,
                chapters: vod_chapters(&html),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
        Kind::Sangiin(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let dd = |label: &str| cap(&format!(r"<dt[^>]*>\s*{label}\s*</dt>\s*<dd[^>]*>\s*(.+?)\s*</dd>"), &html, "").map(|s| strip_tags(&s));
            let date = dd("開会日");
            let name = dd("会議名");
            let live = dd("公報掲載時刻").is_some();
            let description = cap(r"(?s)会議の経過\s*</h3>\s*<span[^>]*>(.+?)</span>", &html, "")
                .map(|s| strip_tags(&crate::extract::util::regex_cached(r"(?i)<br\s*/?>").map(|r| r.replace_all(&s, "\n").into_owned()).unwrap_or(s)));
            let (m3u8, poster, is_live) = match cap(r#"var\s+videopath\s*=\s*["']([^"']+)["']"#, &html, "") {
                Some(u) => (u, None, live),
                None => {
                    let p = player_link(&html, None).ok_or_else(|| ExtractError::unavailable("Sangiin: no video on this page"))?;
                    let (u, l, poster) = mediasp(http, &p, url).await?;
                    (u, poster, live || l)
                }
            };
            let title = [date.clone(), name].into_iter().flatten().collect::<Vec<_>>().join(" ");
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: if title.is_empty() { format!("参議院 {id}") } else { title },
                extractor: "Sangiin".into(),
                webpage_url: url.to_string(),
                description,
                upload_date: date.and_then(|d| japanese_date(&d)),
                thumbnail: poster,
                is_live: is_live.then_some(true),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let k = |u| match kind(u) {
            Some(Kind::LiveIndex) => "index".to_string(),
            Some(Kind::Room(i)) => format!("room:{i}"),
            Some(Kind::LiveDeli(i)) => format!("live:{i}"),
            Some(Kind::Vod(i)) => format!("vod:{i}"),
            Some(Kind::Sangiin(i)) => format!("san:{i}"),
            Some(Kind::SangiinIndex) => "sanidx".to_string(),
            None => String::new(),
        };
        assert_eq!(k("https://www.shugiintv.go.jp/jp/index.php"), "index");
        assert_eq!(k("https://www.shugiintv.go.jp/en"), "index");
        assert_eq!(k("https://www.shugiintv.go.jp/index.php"), "index");
        assert_eq!(k("https://www.shugiintv.go.jp/jp/index.php?room_id=room01"), "room:room01");
        assert_eq!(k("https://www.shugiintv.go.jp/index.php?live_deli_id=56639"), "live:56639");
        assert_eq!(k("https://www.shugiintv.go.jp/jp/index.php?ex=VL&media_type=&deli_id=53846"), "vod:53846");
        assert_eq!(k("https://www.shugiintv.go.jp/en/index.php?ex=VL&media_type=&deli_id=53846"), "vod:53846");
        assert_eq!(k("https://www.shugiintv.go.jp/index.php?ex=VL&deli_id=56661"), "vod:56661");
        assert_eq!(k("https://www.webtv.sangiin.go.jp/webtv/detail.php?sid=7052"), "san:7052");
        assert_eq!(k("https://www.webtv.sangiin.go.jp/webtv/index.php"), "sanidx");
        assert_eq!(k("https://www.shugiintv.go.jp/index.php?ex=ML"), "");
    }

    #[test]
    fn dates_and_chapters() {
        assert_eq!(japanese_date("令和5年3月24日").as_deref(), Some("20230324"));
        assert_eq!(japanese_date("2022年3月23日（水）").as_deref(), Some("20220323"));
        assert_eq!(japanese_date("令和元年5月1日").as_deref(), Some("20190501"));
        assert_eq!(japanese_duration("1時間 2分"), Some(3720.0));
        assert_eq!(japanese_duration("02分"), Some(120.0));
        let html = r#"<li class="sp-row"><a class="sp-time play_vod" href="/index.php?ex=VL&media_type=&deli_id=53846&time=1790.0">18時 00分</a><a class="sp-nm play_vod" href="/index.php?ex=VL&media_type=&deli_id=53846&time=1790.0">細田博之(衆議院議長)</a><span class="sp-dur">02分</span></li>
<li class="sp-row"><a class="sp-time play_vod" href="/index.php?ex=VL&media_type=&deli_id=53846&time=2662.5">18時 14分</a><a class="sp-nm play_vod" href="/index.php?ex=VL&media_type=&deli_id=53846&time=2662.5">山東昭子(参議院議長)</a><span class="sp-dur">04分</span></li>"#;
        let c = vod_chapters(html);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].start_time, c[0].end_time, c[0].title.as_str()), (1790.0, 2662.5, "細田博之(衆議院議長)"));
        assert_eq!(c[1].end_time, 2662.5 + 240.0);
    }

    #[test]
    fn pages() {
        let idx = r#"<a class="name play_live" href="/index.php?live_deli_id=56639" data-msp-src="https://public.mediasp.jp/v1/player?channel_hash=a&amp;live_hash=b">本会議</a>"#;
        assert_eq!(live_rooms(idx), vec![("56639".to_string(), "本会議".to_string())]);
        assert_eq!(player_link(idx, Some("56639")).as_deref(), Some("https://public.mediasp.jp/v1/player?channel_hash=a&amp;live_hash=b"));
        let vod = r#"<script type="application/json" id="msp-vod-data">{"deli_id":"53846","player_src":"https:\/\/public.mediasp.jp\/v1\/player?hash=x&forward_sec=10"}</script>"#;
        assert_eq!(player_link(vod, None).as_deref(), Some("https://public.mediasp.jp/v1/player?hash=x&forward_sec=10"));
    }
}
