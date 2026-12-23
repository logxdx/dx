//! Nitter, the alternative X/Twitter front end (yt-dlp's Nitter): `<instance>/<user>/status/<id>` on the instances
//! yt-dlp lists. The status page (asked for with HLS playback on) holds the video (`<video data-url>` for HLS, or a
//! `<source src>` MP4 proxied by the instance), the text, the author and the counts. Most public instances have shut
//! down; the `.onion` and `.i2p` ones need `--proxy`.

use super::common::{get_status, parse_count, re, status_error};
use crate::extract::util::{date_from_unix, html_unescape, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const SITE: &str = "Nitter";

const INSTANCES: &[&str] = &[
    // Tor and I2P.
    "3nzoldnxplag42gqjs23xvghtzf6t6yzssrtytnntc6ppc7xxuoneoad.onion",
    "nitter.l4qlywnpwqsluw65ts7md3khrivpirse744un3x7mlskqauz5pyuzgqd.onion",
    "nitter7bryz3jv7e3uekphigvmoyoem4al3fynerxkj22dmoxoq553qd.onion",
    "npf37k3mtzwxreiw52ccs5ay4e6qt2fkcs2ndieurdyn2cuzzsfyfvid.onion",
    "nitter.v6vgyqpa7yefkorazmg5d5fimstmvm2vtbirt6676mt7qmllrcnwycqd.onion",
    "i23nv6w3juvzlw32xzoxcqzktegd4i4fu3nmnc2ewv4ggiu4ledwklad.onion",
    "26oq3gioiwcmfojub37nz5gzbkdiqp7fue5kvye7d4txv4ny6fb4wwid.onion",
    "vfaomgh4jxphpbdfizkm5gbtjahmei234giqj4facbwhrfjtcldauqad.onion",
    "iwgu3cv7ywf3gssed5iqtavmrlszgsxazkmwwnt4h2kdait75thdyrqd.onion",
    "erpnncl5nhyji3c32dcfmztujtl3xaddqb457jsbkulq24zqq7ifdgad.onion",
    "ckzuw5misyahmg7j5t5xwwuj3bwy62jfolxyux4brfflramzsvvd3syd.onion",
    "jebqj47jgxleaiosfcxfibx2xdahjettuydlxbg64azd4khsxv6kawid.onion",
    "nttr2iupbb6fazdpr2rgbooon2tzbbsvvkagkgkwohhodjzj43stxhad.onion",
    "nitraeju2mipeziu2wtcrqsxg7h62v5y4eqgwi75uprynkj74gevvuqd.onion",
    "nitter.lqs5fjmajyp7rvp4qvyubwofzi6d4imua7vs237rkc4m5qogitqwrgyd.onion",
    "ibsboeui2im5o7dxnik3s5yghufumgy5abevtij5nbizequfpu4qi4ad.onion",
    "ec5nvbycpfa5k6ro77blxgkyrzbkv7uy6r5cngcbkadtjj2733nm3uyd.onion",
    "nitter.i2p",
    "u6ikd6zndl3c4dsdq4mmujpntgeevdk5qzkfb57r4tnfeccrn2qa.b32.i2p",
    "nitterlgj3n5fgwesu3vxc5h67ruku33nqaoeoocae2mvlzhsu6k7fqd.onion",
    // HTTP instances.
    "nitter.lacontrevoie.fr", "nitter.fdn.fr", "nitter.1d4.us", "nitter.kavin.rocks", "nitter.unixfox.eu", "nitter.domain.glass",
    "nitter.namazso.eu", "birdsite.xanny.family", "nitter.moomoo.me", "bird.trom.tf", "nitter.it", "twitter.censors.us",
    "nitter.grimneko.de", "twitter.076.ne.jp", "nitter.fly.dev", "notabird.site", "nitter.weiler.rocks", "nitter.sethforprivacy.com",
    "nitter.cutelab.space", "nitter.nl", "nitter.mint.lgbt", "nitter.bus-hit.me", "nitter.esmailelbob.xyz", "tw.artemislena.eu",
    "nitter.winscloud.net", "nitter.tiekoetter.com", "nitter.spaceint.fr", "nitter.privacy.com.de", "nitter.poast.org",
    "nitter.bird.froth.zone", "nitter.dcs0.hu", "twitter.dr460nf1r3.org", "nitter.garudalinux.org", "twitter.femboy.hu", "nitter.cz",
    "nitter.privacydev.net", "nitter.evil.site", "tweet.lambda.dance", "nitter.kylrth.com", "nitter.foss.wtf", "nitter.priv.pw",
    "nitter.tokhmi.xyz", "nitter.catalyst.sx", "unofficialbird.com", "nitter.projectsegfau.lt", "nitter.eu.projectsegfau.lt",
    "singapore.unofficialbird.com", "canada.unofficialbird.com", "india.unofficialbird.com", "nederland.unofficialbird.com",
    "uk.unofficialbird.com", "n.l5.ca", "nitter.slipfox.xyz", "nitter.soopy.moe", "nitter.qwik.space", "read.whatever.social",
    "nitter.rawbit.ninja", "nt.vern.cc", "ntr.odyssey346.dev", "nitter.ir", "nitter.privacytools.io", "nitter.sneed.network",
    "n.sneed.network", "nitter.manasiwibi.com", "nitter.smnz.de", "nitter.twei.space", "nitter.inpt.fr", "nitter.d420.de",
    "nitter.caioalonso.com", "nitter.at", "nitter.drivet.xyz", "nitter.pw", "nitter.nicfab.eu", "bird.habedieeh.re",
    "nitter.hostux.net", "nitter.adminforge.de", "nitter.platypush.tech", "nitter.mask.sh", "nitter.pufe.org",
    "nitter.us.projectsegfau.lt", "nitter.arcticfoxes.net", "t.com.sb", "nitter.kling.gg", "nitter.ktachibana.party",
    "nitter.riverside.rocks", "nitter.girlboss.ceo", "nitter.lunar.icu", "twitter.moe.ngo", "nitter.freedit.eu",
    "ntr.frail.duckdns.org", "nitter.librenode.org", "n.opnxng.com", "nitter.plus.st",
    // Listed by yt-dlp as dead or rate limited, still matched.
    "nitter.ethibox.fr", "nitter.net", "is-nitter.resolv.ee", "lu-nitter.resolv.ee", "nitter.13ad.de", "nitter.40two.app",
    "nitter.cattube.org", "nitter.cc", "nitter.dark.fail", "nitter.himiko.cloud", "nitter.koyu.space", "nitter.mailstation.de",
    "nitter.mastodont.cat", "nitter.tedomum.net", "nitter.weaponizedhumiliation.com", "nitter.vxempire.xyz", "nitter.ca",
    "nitter.42l.fr", "nitter.pussthecat.org", "nitter.nixnet.services", "nitter.eu", "nitter.actionsack.com", "nitter.hu",
    "twitr.gq", "nittereu.moomoo.me", "bird.from.tf", "twitter.grimneko.de", "nitter.alefvanoon.xyz", "n.hyperborea.cloud",
    "twitter.mstdn.social", "nitter.silkky.cloud", "nttr.stream", "fuckthesacklers.network", "nitter.govt.land",
    "nitter.datatunnel.xyz", "de.nttr.stream", "twtr.bch.bar", "nitter.exonip.de", "nitter.mastodon.pro", "nitter.notraxx.ch",
    "nitter.skrep.in", "nitter.snopyta.org",
];

/// (base URL, user, status id).
fn parts(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^(https?)://([^/?#]+)/(.+)/status/([0-9]+)").captures(url)?;
    let host = c[2].to_ascii_lowercase();
    if !INSTANCES.contains(&host.as_str()) {
        return None;
    }
    Some((format!("{}://{}", &c[1], &c[2]), c[3].to_string(), c[4].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn grab(re_cell: &'static OnceLock<regex::Regex>, pat: &str, html: &str) -> Option<String> {
    re(re_cell, pat).captures(html).map(|c| html_unescape(c[1].trim())).filter(|s| !s.is_empty())
}

/// Seconds since 1970 of a Nitter date (`Oct 8, 2020 · 6:19 PM UTC`).
fn nitter_time(s: &str) -> Option<i64> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"([A-Za-z]{3})\w*\s+(\d{1,2}),\s*(\d{4})\D+(\d{1,2}):(\d{2})\s*([AP]M)?").captures(s)?;
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| c[1].eq_ignore_ascii_case(m))? + 1;
    let mut h: i64 = c[4].parse().ok()?;
    match c.get(6).map(|m| m.as_str()) {
        Some("PM") if h < 12 => h += 12,
        Some("AM") if h == 12 => h = 0,
        _ => {}
    }
    let iso = format!("{}-{:02}-{:02}T{:02}:{}:00Z", &c[3], month, c[2].parse::<u32>().ok()?, h, &c[5]);
    crate::extract::util::unix_from_iso(&iso)
}

fn parse(base: &str, user: &str, id: &str, url: &str, full: &str) -> Result<Media> {
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    static CONTENT: OnceLock<regex::Regex> = OnceLock::new();
    static UID: OnceLock<regex::Regex> = OnceLock::new();
    static NAME: OnceLock<regex::Regex> = OnceLock::new();
    static POSTER: OnceLock<regex::Regex> = OnceLock::new();
    static DATE: OnceLock<regex::Regex> = OnceLock::new();
    static PLAY: OnceLock<regex::Regex> = OnceLock::new();
    static HEART: OnceLock<regex::Regex> = OnceLock::new();
    let html = full.find("class=\"main-tweet\"").filter(|i| *i > 0).map(|i| &full[i..]).unwrap_or(full);
    let src = grab(&VIDEO, r#"(?:<video[^>]+data-url|<source[^>]+src)="([^"]+)""#, html).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: this post has no video")))?;
    let video_url = format!("{base}{src}");
    let format = match url_ext(&video_url).as_deref() {
        Some(e @ ("mp4" | "webm" | "mov" | "m4v")) => Format::http(e, &video_url, e),
        _ => Format::hls("hls", &video_url),
    };
    let text = meta(full, &["og:description"]).or_else(|| grab(&CONTENT, r#"<div class="tweet-content[^>]+>([^<]+)</div>"#, html));
    let uploader_id = grab(&UID, r#"<a class="username"[^>]+title="@([^"]+)""#, html).unwrap_or_else(|| user.to_string());
    let uploader = grab(&NAME, r#"<a class="fullname"[^>]+title="([^"]+)""#, html);
    let title = match (&uploader, &text) {
        (Some(u), Some(t)) => format!("{u} - {t}"),
        (Some(u), None) => u.clone(),
        (None, Some(t)) => t.clone(),
        (None, None) => id.to_string(),
    };
    let thumbnail = meta(full, &["og:image"]).or_else(|| grab(&POSTER, r#"<video[^>]+poster="([^"]+)""#, html).map(|p| format!("{base}{}", p.trim_end_matches("%3Asmall"))));
    let ts = grab(&DATE, r#"<span[^>]+class="tweet-date"[^>]*><a[^>]+title="([^"]+)""#, html).and_then(|d| nitter_time(&d.replace('·', "")));
    let count = |cell: &'static OnceLock<regex::Regex>, icon: &str| {
        re(cell, &format!(r#"<span[^>]+class="icon-{icon}[^>]*></span>([^<]*)</div>"#)).captures(html).map(|c| parse_count(&c[1]).unwrap_or(0))
    };
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Nitter".into(),
        webpage_url: url.to_string(),
        description: text,
        uploader,
        uploader_id: Some(uploader_id),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail,
        view_count: count(&PLAY, "play"),
        like_count: count(&HEART, "heart"),
        formats: vec![format],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, user, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = url.split('#').next().unwrap_or(url);
    // HLS playback on, as yt-dlp asks (the user's own cookies for the instance, if any, are kept).
    let cookie = match http.cookie_header(page) {
        Some(c) => format!("{c}; hlsPlayback=on"),
        None => "hlsPlayback=on".to_string(),
    };
    let (status, _, html) = get_status(http, page, &[("Cookie", &cookie)]).await?;
    if !(200..300).contains(&status) {
        return Err(status_error(SITE, "the status page", status));
    }
    if html.contains("is offline.\"") && !html.contains("main-tweet") {
        return Err(ExtractError::unavailable(format!("{SITE}: this instance is offline")));
    }
    Ok(Extracted::Video(parse(&base, &user, &id, page, &html)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            parts("https://nederland.unofficialbird.com/firefox/status/1314279897502629888#m"),
            Some(("https://nederland.unofficialbird.com".into(), "firefox".into(), "1314279897502629888".into()))
        );
        assert!(matches("https://nitter.net/firefox/status/1314279897502629888"));
        assert!(matches("http://nitter.i2p/firefox/status/1"));
        assert!(!matches("https://example.com/firefox/status/1314279897502629888"));
        assert!(!matches("https://nitter.net/firefox"));
    }

    #[test]
    fn status_page() {
        let html = r#"<meta property="og:description" content="Firefox &amp; you"><meta property="og:image" content="https://n/pic/thumb.jpg">
<div class="main-tweet"><a class="fullname" href="/firefox" title="Firefox">Firefox</a><a class="username" href="/firefox" title="@firefox">@firefox</a>
<span class="tweet-date"><a href="/firefox/status/1" title="Oct 8, 2020 · 6:19 PM UTC">Oct 8</a></span>
<video poster="/pic/ext_tw_video_thumb%3Asmall" data-url="/video/enc/abc" data-autoload="false"></video>
<div class="icon-container"><span class="icon-heart" title=""></span> 1,234</div><div class="icon-container"><span class="icon-play" title=""></span></div></div>"#;
        let m = parse("https://nitter.net", "firefox", "1", "u", html).unwrap();
        assert_eq!(m.title, "Firefox - Firefox & you");
        assert_eq!(m.formats[0].url, "https://nitter.net/video/enc/abc");
        assert_eq!(m.formats[0].protocol, crate::extract::Protocol::M3u8);
        assert_eq!((m.like_count, m.view_count), (Some(1234), Some(0)));
        assert_eq!(m.timestamp, Some(1602181140));
        assert_eq!(m.uploader_id.as_deref(), Some("firefox"));
    }
}
