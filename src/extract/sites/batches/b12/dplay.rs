//! Discovery's "disco-api" sites: DPlay and discovery+ (Nordics, Spain, Italy, India, UK and the US), the US networks'
//! TV Everywhere sites (Discovery, TLC, HGTV, Food Network, Travel Channel, Cooking Channel, Animal Planet, ID,
//! Science, Discovery Life, AHC, Destination America), and the German sites (HGTV, TLC, DMAX). One base: an anonymous
//! token (or the `st` cookie of a signed-in session), the video's metadata and its playback info. Most full episodes
//! need a subscription (LOGIN_REQUIRED) and the US sites answer only US visitors (GEO_BLOCKED).

use super::common::random_hex;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const CLIENT_VER: &str = "27.43.0";
const PATH: &str = r"/(?P<id>[^/]+/[^/?#]+)";

/// How a site's API wants its headers.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Style {
    /// DPlay: a token without a device id, and the old playback endpoint.
    DPlay,
    /// discovery+ and the US networks: `realm=..,siteLookupKey=<product>`, `WEB:UNKNOWN:<client>:<ver>`.
    Plus,
    /// The German sites: `realm=..`, `Alps:HyogaPlayer:0.0.0`.
    Alps,
    /// discovery+ India.
    India,
}

#[derive(Clone, Debug)]
struct Site {
    name: &'static str,
    host: String,
    realm: String,
    country: String,
    product: String,
    /// The product named in `x-disco-client` (discovery+ sends `dplus_us` for every country).
    client: String,
    style: Style,
}

/// (extractor name, URL pattern without the trailing path, product, API host).
const US_SITES: &[(&str, &str, &str, &str)] = &[
    ("GoDiscovery", r"(?:(?:go|play)\.)?discovery\.com/video", "dsc", "us1-prod-direct.go.discovery.com"),
    ("TravelChannel", r"(?:(?:watch|play)\.)?travelchannel\.com/video", "trav", "us1-prod-direct.watch.travelchannel.com"),
    ("CookingChannel", r"(?:(?:watch|play)\.)?cookingchanneltv\.com/video", "cook", "us1-prod-direct.watch.cookingchanneltv.com"),
    ("HGTVUsa", r"(?:(?:watch|play)\.)?hgtv\.com/video", "hgtv", "us1-prod-direct.watch.hgtv.com"),
    ("FoodNetwork", r"(?:(?:watch|play)\.)?foodnetwork\.com/video", "food", "us1-prod-direct.watch.foodnetwork.com"),
    ("DestinationAmerica", r"(?:(?:www|play)\.)?destinationamerica\.com/video", "dam", "us1-prod-direct.destinationamerica.com"),
    ("InvestigationDiscovery", r"(?:(?:www|play)\.)?investigationdiscovery\.com/video", "ids", "us1-prod-direct.investigationdiscovery.com"),
    ("AmHistoryChannel", r"(?:(?:www|play)\.)?ahctv\.com/video", "ahc", "us1-prod-direct.ahctv.com"),
    ("ScienceChannel", r"(?:(?:www|play)\.)?sciencechannel\.com/video", "sci", "us1-prod-direct.sciencechannel.com"),
    ("DiscoveryLife", r"(?:(?:www|play)\.)?discoverylife\.com/video", "dlf", "us1-prod-direct.discoverylife.com"),
    ("AnimalPlanet", r"(?:(?:www|play)\.)?animalplanet\.com/video", "apl", "us1-prod-direct.animalplanet.com"),
    ("TLC", r"(?:(?:go|play)\.)?tlc\.com/video", "tlc", "us1-prod-direct.tlc.com"),
];

fn us_res() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| US_SITES.iter().map(|(_, p, _, _)| Regex::new(&format!(r"^https?://{p}{PATH}")).unwrap()).collect())
}

fn rx(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn dplay_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(
        &RE,
        &format!(
            r"^https?://(?P<domain>(?:www\.)?(?P<host>d(?:play\.(?P<country>dk|fi|jp|se|no)|iscoveryplus\.(?P<plus_country>dk|es|fi|it|se|no)))|(?P<subdomain_country>es|it)\.dplay\.com)/[^/]+{PATH}"
        ),
    )
}
fn hgtv_de_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, &format!(r"^https?://de\.hgtv\.com/sendungen{PATH}"))
}
fn plus_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, &format!(r"^https?://(?:www\.)?discoveryplus\.com/(?:(?P<country>[a-z]{{2}})/)?video(?:/sport|/olympics)?{PATH}"))
}
fn plus_italy_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, &format!(r"^https?://(?:www\.)?discoveryplus\.com/it/video(?:/sport|/olympics)?{PATH}"))
}
fn plus_india_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, &format!(r"^https?://(?:www\.)?discoveryplus\.in/videos?{PATH}"))
}
fn networks_de_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, r"^https?://(?:www\.)?(?P<domain>(?:tlc|dmax)\.de)/(?:programme|show|sendungen)/(?P<programme>[^/?#]+)/(?:video/)?(?P<alternate_id>[^/?#]+)")
}
fn italy_show_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, r"^https?://(?:www\.)?discoveryplus\.it/programmi/(?P<show_name>[^/?#]+)/?(?:[?#]|$)")
}
fn india_show_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, r"^https?://(?:www\.)?discoveryplus\.in/show/(?P<show_name>[^/?#]+)/?(?:[?#]|$)")
}

pub fn matches(url: &str) -> bool {
    italy_show_re().is_match(url)
        || india_show_re().is_match(url)
        || dplay_re().is_match(url)
        || hgtv_de_re().is_match(url)
        || plus_italy_re().is_match(url)
        || plus_re().captures(url).is_some_and(|c| c.name("country").map(|m| m.as_str()) != Some("it"))
        || plus_india_re().is_match(url)
        || networks_de_re().is_match(url)
        || us_res().iter().any(|r| r.is_match(url))
}

/// The site and video path (`<show>/<video>`) a link names.
fn site_of(url: &str) -> Option<(Site, String)> {
    let mk = |name: &'static str, host: &str, realm: &str, country: &str, product: &str, client: &str, style: Style| Site {
        name,
        host: host.into(),
        realm: realm.into(),
        country: country.into(),
        product: product.into(),
        client: client.into(),
        style,
    };
    if let Some(c) = dplay_re().captures(url) {
        let domain = c["domain"].trim_start_matches("www.").to_string();
        let country = c.name("country").or(c.name("subdomain_country")).or(c.name("plus_country")).map(|m| m.as_str()).unwrap_or("se");
        let host = if domain.starts_with('d') { format!("disco-api.{domain}") } else { "eu2-prod.disco-api.com".into() };
        return Some((mk("DPlay", &host, &format!("dplay{country}"), country, "", "", Style::DPlay), c["id"].to_string()));
    }
    if let Some(c) = hgtv_de_re().captures(url) {
        return Some((mk("HGTVDe", "eu1-prod.disco-api.com", "hgtv", "de", "hgtv", "", Style::Alps), c["id"].to_string()));
    }
    if let Some(c) = plus_italy_re().captures(url) {
        return Some((mk("DiscoveryPlusItaly", "eu1-prod-direct.discoveryplus.com", "dplay", "it", "dplus_it", "dplus_us", Style::Plus), c["id"].to_string()));
    }
    if let Some(c) = plus_re().captures(url) {
        let country = c.name("country").map(|m| m.as_str()).unwrap_or("us");
        let (host, realm) = if matches!(country, "br" | "ca" | "us") {
            ("us1-prod-direct.discoveryplus.com", "go")
        } else {
            ("eu1-prod-direct.discoveryplus.com", "dplay")
        };
        return Some((mk("DiscoveryPlus", host, realm, country, &format!("dplus_{country}"), "dplus_us", Style::Plus), c["id"].to_string()));
    }
    if let Some(c) = plus_india_re().captures(url) {
        return Some((mk("DiscoveryPlusIndia", "ap2-prod-direct.discoveryplus.in", "dplusindia", "in", "dplus-india", "dplus-india", Style::India), c["id"].to_string()));
    }
    for (i, r) in us_res().iter().enumerate() {
        if let Some(c) = r.captures(url) {
            let (name, _, product, host) = US_SITES[i];
            return Some((mk(name, host, "go", "us", product, product, Style::Plus), c["id"].to_string()));
        }
    }
    None
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = italy_show_re().captures(url) {
        let show = ShowSite {
            base: "https://disco-api.discoveryplus.it/",
            domain: "https://www.discoveryplus.it/",
            client: "WEB:UNKNOWN:dplay-client:2.6.0",
            realm: "dplayit",
            route: "programmi",
            name: "DiscoveryPlusItalyShow",
        };
        return show_playlist(http, url, &show, &c["show_name"]).await;
    }
    if let Some(c) = india_show_re().captures(url) {
        let show = ShowSite {
            base: "https://ap2-prod-direct.discoveryplus.in/",
            domain: "https://www.discoveryplus.in/",
            client: "WEB:UNKNOWN:dplus-india:prod",
            realm: "dplusindia",
            route: "show",
            name: "DiscoveryPlusIndiaShow",
        };
        return show_playlist(http, url, &show, &c["show_name"]).await;
    }
    if let Some(c) = networks_de_re().captures(url) {
        let domain = c["domain"].to_string();
        let display_id = format!("{}/{}", &c["programme"], &c["alternate_id"]);
        let meta_url = format!(
            "https://de-api.loma-cms.com/feloma/videos/{}/?environment={}&v=2&filter%5Bshow.slug%5D={}",
            &c["alternate_id"],
            domain.split('.').next().unwrap_or(""),
            &c["programme"]
        );
        let meta = http.get_json(&meta_url, &[]).await.unwrap_or(Value::Null);
        let video_id = jstr(&meta, &["uid"]).filter(|u| u.len() >= 7).map(|u| u[u.len() - 7..].to_string()).unwrap_or(display_id.clone());
        let site = Site {
            name: "DiscoveryNetworksDe",
            host: "eu1-prod.disco-api.com".into(),
            realm: domain.replace('.', ""),
            country: "de".into(),
            product: String::new(),
            client: String::new(),
            style: Style::Alps,
        };
        return disco_info(http, url, &site, &video_id).await.map(Extracted::Video);
    }
    let (site, display_id) = site_of(url).ok_or_else(|| ExtractError::unsupported(url))?;
    disco_info(http, url, &site, &display_id).await.map(Extracted::Video)
}

/// The `st` cookie of a signed-in session for `base`, if one was given.
fn st_cookie(http: &Http, base: &str) -> Option<String> {
    let header = http.cookie_header(base)?;
    header.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("st=")).filter(|v| !v.is_empty()).map(str::to_string)
}

async fn token(http: &Http, base: &str, realm: &str, device_id: bool) -> Result<String> {
    if let Some(st) = st_cookie(http, base) {
        return Ok(st);
    }
    let mut url = format!("{base}token?realm={realm}");
    if device_id {
        url.push_str(&format!("&deviceId={}", random_hex(32)));
    }
    let v = http.get_json(&url, &[]).await.map_err(|e| match e.code {
        "HTTP_STATUS" | "NETWORK" => ExtractError::unavailable(format!("discovery: the {realm} API didn't answer ({})", e.message)),
        _ => e,
    })?;
    jstr(&v, &["data", "attributes", "token"]).ok_or_else(|| ExtractError::parse("discovery: no API token"))
}

fn headers(site: &Site, tok: &str, referer: &str) -> Vec<(String, String)> {
    let mut h = vec![("Authorization".to_string(), format!("Bearer {tok}")), ("Referer".to_string(), referer.to_string())];
    match site.style {
        Style::DPlay => {}
        Style::Plus => {
            h.push(("x-disco-params".into(), format!("realm={},siteLookupKey={}", site.realm, site.product)));
            h.push(("x-disco-client".into(), format!("WEB:UNKNOWN:{}:{CLIENT_VER}", site.client)));
        }
        Style::Alps => {
            h.push(("x-disco-params".into(), format!("realm={}", site.realm)));
            h.push(("x-disco-client".into(), "Alps:HyogaPlayer:0.0.0".into()));
        }
        Style::India => {
            h.push(("x-disco-params".into(), format!("realm={}", site.realm)));
            h.push(("x-disco-client".into(), format!("WEB:UNKNOWN:{}:17.0.0", site.product)));
        }
    }
    h
}

/// The error a disco-api error answer stands for.
fn api_error(site: &str, v: &Value, country: &str) -> ExtractError {
    let e = &v["errors"][0];
    let code = jstr(e, &["code"]).unwrap_or_default();
    let detail = jstr(e, &["detail"]).unwrap_or_default();
    match code.as_str() {
        "access.denied.geoblocked" => ExtractError::new("GEO_BLOCKED", format!("{site}: this video plays only in {}", country.to_uppercase())),
        "access.denied.missingpackage" | "invalid.token" => {
            ExtractError::login(format!("{site}: this video is only for subscribers (sign in and pass --cookies)"))
        }
        // Videos outside the visitor's market are "filtered by validator".
        "not.found" if detail.contains("filtered by validator") => {
            ExtractError::new("GEO_BLOCKED", format!("{site}: this video isn't offered in your country (it plays only in {})", country.to_uppercase()))
        }
        "not.found" => ExtractError::unavailable(format!("{site}: {detail}")),
        _ => ExtractError::unavailable(format!("{site}: {}", if detail.is_empty() { code } else { detail })),
    }
}

/// A request whose error answers carry a JSON explanation: (status, body).
async fn call(http: &Http, url: &str, hs: &[(String, String)], body: Option<&Value>) -> Result<(u16, Value)> {
    let mut req = match body {
        Some(b) => http.client().post(url).header("Content-Type", "application/json").body(b.to_string()),
        None => http.client().get(url),
    };
    req = req.header("User-Agent", &http.user_agent).header("Accept", "application/json");
    for (k, v) in hs {
        req = req.header(k.as_str(), v.as_str());
    }
    let r = req.send().await.map_err(|e| ExtractError::new("NETWORK", format!("discovery: {e}")))?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    match serde_json::from_str(&text) {
        Ok(v) => Ok((status, v)),
        Err(_) if status >= 400 => Err(ExtractError::new("HTTP_STATUS", format!("{url} answered {status}"))),
        Err(e) => Err(ExtractError::parse(format!("{url}: not JSON ({e})"))),
    }
}

async fn disco_info(http: &Http, url: &str, site: &Site, display_id: &str) -> Result<Media> {
    let base = format!("https://{}/", site.host);
    let tok = token(http, &base, &site.realm, site.style != Style::DPlay).await?;
    let hs = headers(site, &tok, url);
    let q = "fields%5Bchannel%5D=name&fields%5Bimage%5D=height,src,width&fields%5Bshow%5D=name&fields%5Btag%5D=name&fields%5Bvideo%5D=description,episodeNumber,name,publishStart,seasonNumber,videoDuration&include=images,primaryChannel,show,tags";
    let (status, video) = call(http, &format!("{base}content/videos/{display_id}?{q}"), &hs, None).await?;
    if status >= 400 || video["data"].is_null() {
        return Err(api_error(site.name, &video, &site.country));
    }
    let id = jstr(&video, &["data", "id"]).ok_or_else(|| ExtractError::parse("discovery: no video id"))?;
    let attrs = &video["data"]["attributes"];

    let streaming: Vec<Value> = if site.style == Style::DPlay {
        let (status, v) = call(http, &format!("{base}playback/videoPlaybackInfo/{id}"), &hs, None).await?;
        if status >= 400 {
            return Err(api_error(site.name, &v, &site.country));
        }
        v["data"]["attributes"]["streaming"]
            .as_object()
            .map(|o| o.iter().map(|(k, s)| json!({"type": k, "url": s["url"]})).collect())
            .unwrap_or_default()
    } else {
        let body = json!({"deviceInfo": {"adBlocker": false, "drmSupported": false}, "videoId": id, "wisteriaProperties": {}});
        let (status, v) = call(http, &format!("{base}playback/v3/videoPlaybackInfo"), &hs, Some(&body)).await?;
        if status >= 400 {
            return Err(api_error(site.name, &v, &site.country));
        }
        v["data"]["attributes"]["streaming"].as_array().cloned().unwrap_or_default()
    };
    let formats = streaming_formats(&streaming, url);
    if formats.is_empty() {
        if streaming.iter().any(|s| s["protection"]["drmEnabled"].as_bool() == Some(true)) {
            return Err(ExtractError::drm(site.name));
        }
        return Err(ExtractError::unavailable(format!("{}: no stream for this video", site.name)));
    }

    let (mut uploader, mut series, mut tags, mut thumbs) = (None, None, Vec::new(), Vec::new());
    for e in video["included"].as_array().into_iter().flatten() {
        let a = &e["attributes"];
        match jstr(e, &["type"]).as_deref() {
            Some("channel") => uploader = jstr(a, &["name"]),
            Some("image") => {
                if let Some(src) = jstr(a, &["src"]) {
                    thumbs.push(Thumbnail { url: src, width: jnum(a, &["width"]).map(|w| w as u32), height: jnum(a, &["height"]).map(|h| h as u32) });
                }
            }
            Some("show") => series = jstr(a, &["name"]),
            Some("tag") => tags.extend(jstr(a, &["name"])),
            _ => {}
        }
    }
    let ts = jstr(attrs, &["publishStart"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id,
        title: jstr(attrs, &["name"]).map(|t| t.trim().to_string()).unwrap_or_else(|| display_id.to_string()),
        extractor: site.name.into(),
        webpage_url: url.into(),
        description: jstr(attrs, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        duration: jnum(attrs, &["videoDuration"]).map(|d| d / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader,
        channel: series,
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        tags,
        formats,
        ..Default::default()
    })
}

fn streaming_formats(streaming: &[Value], referer: &str) -> Vec<Format> {
    let mut out = Vec::new();
    for s in streaming {
        let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if s["protection"]["drmEnabled"].as_bool() == Some(true) {
            continue;
        }
        let kind = jstr(s, &["type"]).unwrap_or_default();
        let f = if kind == "dash" || u.contains(".mpd") {
            Format::dash("dash", &u)
        } else if kind == "hls" || u.contains(".m3u8") {
            Format::hls("hls", &u)
        } else {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            Format::http(if kind.is_empty() { "http" } else { &kind }, &u, &ext)
        };
        let f = match crate::extract::util::origin(referer) {
            Some(o) => f.header("Referer", &format!("{o}/")),
            None => f,
        };
        out.push(f);
    }
    out
}

struct ShowSite {
    base: &'static str,
    domain: &'static str,
    client: &'static str,
    realm: &'static str,
    route: &'static str,
    name: &'static str,
}

async fn show_playlist(http: &Http, url: &str, s: &ShowSite, show_name: &str) -> Result<Extracted> {
    let tok = token(http, s.base, s.realm, true).await?;
    let hs = vec![
        ("x-disco-client".to_string(), s.client.to_string()),
        ("x-disco-params".to_string(), format!("realm={}", s.realm)),
        ("Referer".to_string(), s.domain.to_string()),
        ("Authorization".to_string(), format!("Bearer {tok}")),
    ];
    let (status, v) = call(http, &format!("{}cms/routes/{}/{show_name}?include=default", s.base, s.route), &hs, None).await?;
    if status >= 400 {
        return Err(api_error(s.name, &v, ""));
    }
    // The component that lists the seasons: it carries the show id (`mandatoryParams`) and a season filter.
    let component = v["included"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| &i["attributes"]["component"])
        .find(|c| c["mandatoryParams"].is_string() && c["filters"][0]["options"].is_array())
        .ok_or_else(|| ExtractError::parse(format!("{}: no season list", s.name)))?;
    let show_id = jstr(component, &["mandatoryParams"]).and_then(|p| p.rsplit('=').next().map(str::to_string)).unwrap_or_default();
    let mut entries = Vec::new();
    for season in component["filters"][0]["options"].as_array().into_iter().flatten() {
        let Some(sid) = jstr(season, &["id"]) else { continue };
        let (mut page, mut total) = (1u64, 1u64);
        while page <= total {
            let u = format!(
                "{}content/videos?sort=episodeNumber&filter%5BseasonNumber%5D={sid}&filter%5Bshow.id%5D={show_id}&page%5Bsize%5D=100&page%5Bnumber%5D={page}",
                s.base
            );
            let (_, sj) = call(http, &u, &hs, None).await?;
            if page == 1 {
                total = jnum(&sj, &["meta", "totalPages"]).map(|t| t as u64).unwrap_or(1).min(50);
            }
            for ep in sj["data"].as_array().into_iter().flatten() {
                let Some(path) = jstr(ep, &["attributes", "path"]) else { continue };
                entries.push(Entry {
                    url: format!("{}videos/{path}", s.domain),
                    id: jstr(ep, &["id"]).or(Some(path)),
                    title: jstr(ep, &["attributes", "name"]),
                    duration: jnum(ep, &["attributes", "videoDuration"]).map(|d| d / 1000.0),
                    ..Default::default()
                });
            }
            page += 1;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: show_name.to_string(),
        title: show_name.to_string(),
        extractor: s.name.into(),
        webpage_url: url.into(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(url: &str) -> (&'static str, String, String, String) {
        let (s, id) = site_of(url).unwrap_or_else(|| panic!("{url}"));
        (s.name, s.host, s.realm, id)
    }

    #[test]
    fn urls() {
        assert_eq!(
            site("https://www.dplay.se/videos/nugammalt-77-handelser-som-format-sverige/nugammalt-77-handelser-som-format-sverige-101"),
            ("DPlay", "disco-api.dplay.se".into(), "dplayse".into(), "nugammalt-77-handelser-som-format-sverige/nugammalt-77-handelser-som-format-sverige-101".into())
        );
        assert_eq!(site("http://it.dplay.com/nove/biografie-imbarazzanti/luigi-di-maio-la-psicosi-di-stanislawskij/").1, "eu2-prod.disco-api.com");
        assert_eq!(site("https://www.discoveryplus.no/videoer/i-kongens-klr/sesong-1-episode-7").2, "dplayno");
        assert_eq!(site("https://www.dplay.jp/video/gold-rush/24086").2, "dplayjp");
        assert_eq!(site("https://de.hgtv.com/sendungen/mein-kleinstadt-traumhaus/vom-landleben-ins-loft").0, "HGTVDe");
        assert_eq!(site("https://go.discovery.com/video/dirty-jobs-discovery-atve-us/rodbuster-galvanizer").1, "us1-prod-direct.go.discovery.com");
        assert_eq!(site("https://discovery.com/video/dirty-jobs-discovery-atve-us/rodbuster-galvanizer").0, "GoDiscovery");
        assert_eq!(site("https://watch.travelchannel.com/video/the-dead-files-travel-channel/protect-the-children").0, "TravelChannel");
        assert_eq!(site("https://watch.cookingchanneltv.com/video/carnival-eats-cooking-channel/the-postman-always-brings-rice-2348634").0, "CookingChannel");
        assert_eq!(site("https://watch.hgtv.com/video/home-town-hgtv/look-whos-next").0, "HGTVUsa");
        assert_eq!(site("https://watch.foodnetwork.com/video/guys-grocery-games-food-network/wild-in-the-aisles").0, "FoodNetwork");
        assert_eq!(site("https://www.destinationamerica.com/video/alaska-monsters-destination-america-atve-us/central-alaskas-bigfoot").0, "DestinationAmerica");
        assert_eq!(site("https://www.investigationdiscovery.com/video/i-dont-know-him-investigation-discovery-atve-us/i-cant-stop-myself").0, "InvestigationDiscovery");
        assert_eq!(site("https://www.ahctv.com/video/modern-sniper-ahc/army").0, "AmHistoryChannel");
        assert_eq!(site("https://www.sciencechannel.com/video/strangest-things-science-atve-us/nazi-mystery-machine").0, "ScienceChannel");
        assert_eq!(site("https://www.discoverylife.com/video/surviving-death-discovery-life-atve-us/bodily-trauma").0, "DiscoveryLife");
        assert_eq!(site("https://www.animalplanet.com/video/north-woods-law-animal-planet/squirrel-showdown").0, "AnimalPlanet");
        assert_eq!(site("https://go.tlc.com/video/my-600-lb-life-tlc/melissas-story-part-1").0, "TLC");
        assert_eq!(site("https://play.tlc.com/video/90-day-the-last-resort-tlc-atve-us/the-last-chance").0, "TLC");
        let p = site_of("https://www.discoveryplus.com/video/property-brothers-forever-home/food-and-family").unwrap().0;
        assert_eq!((p.name, p.host.as_str(), p.realm.as_str(), p.product.as_str()), ("DiscoveryPlus", "us1-prod-direct.discoveryplus.com", "go", "dplus_us"));
        let p = site_of("https://www.discoveryplus.com/gb/video/sport/eurosport-1-british-eurosport-1-british-sport/6-hours-of-spa-review").unwrap().0;
        assert_eq!((p.host.as_str(), p.realm.as_str(), p.product.as_str()), ("eu1-prod-direct.discoveryplus.com", "dplay", "dplus_gb"));
        assert_eq!(site("https://discoveryplus.com/ca/video/bering-sea-gold-discovery-ca/goldslingers").2, "go");
        assert_eq!(site("https://www.discoveryplus.com/it/video/super-benny/trailer").0, "DiscoveryPlusItaly");
        assert_eq!(site("https://www.discoveryplus.com/it/video/olympics/dplus-sport-dplus-sport-sport/water-polo-greece-italy").3, "dplus-sport-dplus-sport-sport/water-polo-greece-italy");
        assert_eq!(site("https://www.discoveryplus.in/videos/how-do-they-do-it/fugu-and-more?seasonId=8&type=EPISODE").3, "how-do-they-do-it/fugu-and-more");
        for u in [
            "https://dmax.de/sendungen/goldrausch-in-australien/german-gold",
            "https://www.tlc.de/programme/breaking-amish/video/die-welt-da-drauen/DCB331270001100",
            "https://tlc.de/sendungen/breaking-amish/die-welt-da-drauen/",
            "https://www.discoveryplus.it/programmi/deal-with-it-stai-al-gioco",
            "https://www.discoveryplus.in/show/how-do-they-do-it",
        ] {
            assert!(matches(u), "{u}");
        }
        let c = networks_de_re().captures("https://www.tlc.de/programme/breaking-amish/video/die-welt-da-drauen/DCB331270001100").unwrap();
        assert_eq!((&c["domain"], &c["programme"], &c["alternate_id"]), ("tlc.de", "breaking-amish", "die-welt-da-drauen"));
        assert!(!dplay_re().is_match("https://www.discoveryplus.it/programmi/deal-with-it-stai-al-gioco"));
        assert!(!matches("https://www.tlc.com/"));
        assert!(!matches("https://www.hgtv.com/shows/good-bones/episodes/an-old-victorian-house-gets-a-new-facelift"));
    }

    #[test]
    fn errors_and_formats() {
        let geo = json!({"errors": [{"code": "access.denied.geoblocked", "detail": "x"}]});
        assert_eq!(api_error("TLC", &geo, "us").code, "GEO_BLOCKED");
        let pkg = json!({"errors": [{"code": "access.denied.missingpackage"}]});
        assert_eq!(api_error("TLC", &pkg, "us").code, "LOGIN_REQUIRED");
        let filt = json!({"errors": [{"code": "not.found", "detail": "video with id 5186422 was filtered by validator, reasonCode=1"}]});
        assert_eq!(api_error("TLC", &filt, "us").code, "GEO_BLOCKED");
        let s = vec![
            json!({"type": "dash", "url": "https://a/m.mpd", "protection": {"drmEnabled": false}}),
            json!({"type": "hls", "url": "https://a/m.m3u8"}),
            json!({"type": "dash", "url": "https://a/d.mpd", "protection": {"drmEnabled": true}}),
        ];
        let f = streaming_formats(&s, "https://go.tlc.com/video/a/b");
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].http_headers["Referer"], "https://go.tlc.com/");
    }
}
