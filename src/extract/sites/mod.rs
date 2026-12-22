//! The site extractors and the order they are tried in. A link no site claims goes to `generic`, which also hands
//! players embedded in other pages to the extractors here.
//!
//! Every site module has the same two functions: `matches(url) -> bool` and
//! `async extract(http, url) -> Result<Extracted>`.

pub mod apivideo;
pub mod applepodcasts;
pub mod archive_org;
pub mod ard;
pub mod arte;
pub mod audioboom;
pub mod audius;
pub mod bandcamp;
pub mod bbc;
pub mod bilibili;
pub mod bilibili_intl;
pub mod bitchute;
pub mod bluesky;
pub mod boxcom;
pub mod brightcove;
pub mod bunnycdn;
pub mod buzzsprout;
pub mod castbox;
pub mod catbox;
pub mod cbc;
pub mod cloudflarestream;
pub mod cnn;
pub mod coub;
pub mod cspan;
pub mod dacast;
pub mod dailymotion;
pub mod dropbox;
pub mod drtv;
pub mod dzen;
pub mod facebook;
pub mod feed;
pub mod filehost;
pub mod flickr;
pub mod francetv;
pub mod freesound;
pub mod generic;
pub mod giphy;
pub mod googledrive;
pub mod googlephotos;
pub mod hearthis;
pub mod icloud;
pub mod iheart;
pub mod imgur;
pub mod instagram;
pub mod jamendo;
pub mod jwplayer;
pub mod kaltura;
pub mod kick;
pub mod libsyn;
pub mod linkedin;
pub mod loom;
pub mod mastodon;
pub mod medaltv;
pub mod mega;
pub mod mediafire;
pub mod mixcloud;
pub mod mux;
pub mod naver;
pub mod nhk;
pub mod niconico;
pub mod ninegag;
pub mod nrk;
pub mod odysee;
pub mod okru;
pub mod onedrive;
pub mod panopto;
pub mod patreon;
pub mod pbs;
pub mod peertube;
pub mod pinterest;
pub mod pixeldrain;
pub mod pocketcasts;
pub mod rai;
pub mod reddit;
pub mod rtve;
pub mod rutube;
pub mod soop;
pub mod soundcloud;
pub mod spotify;
pub mod spotlightr;
pub mod spreaker;
pub mod sproutvideo;
pub mod streamable;
pub mod substack;
pub mod svt;
pub mod ted;
pub mod telegram;
pub mod tenor;
pub mod threads;
pub mod tiktok;
pub mod tumblr;
pub mod tunein;
pub mod twitch;
pub mod twitter;
pub mod uplynk;
pub mod ustream;
pub mod vhx;
pub mod videopress;
pub mod vidio;
pub mod vidyard;
pub mod viloud;
pub mod vimeo;
pub mod vk;
pub mod wetransfer;
pub mod wistia;
pub mod yle;
pub mod youtube;
pub mod yuja;
pub mod zdf;

use super::{Extracted, Http, Result};

/// The extractors dx has, for `dx extractors`.
pub const NAMES: &[&str] = &[
    "youtube", "youtube:playlist", "youtube:tab", "youtube:search", "vimeo", "vimeo:playlist", "dailymotion", "twitch", "streamable",
    "twitter", "reddit", "bluesky", "tiktok", "instagram", "facebook", "soundcloud", "bandcamp", "archive.org",
    "bilibili", "biliintl", "imgur", "telegram", "peertube", "peertube:playlist", "jwplatform", "brightcove", "wistia", "kaltura",
    "vidyard", "loom", "kick:live", "kick:vod", "kick:clip", "odysee", "mixcloud", "coub", "ted", "niconico", "bitchute",
    "9gag", "pinterest", "tumblr", "mastodon", "threads", "linkedin", "giphy", "tenor", "flickr", "medaltv", "patreon",
    "substack", "googledrive", "dropbox", "onedrive", "mediafire", "pixeldrain", "catbox", "wetransfer", "mega",
    "rutube", "vk", "odnoklassniki", "dzen.ru", "naver", "soop", "vidio",
    "ardmediathek", "zdf", "arte",
    "francetv", "raiplay", "rai", "rtve", "svtplay", "nrk", "drtv",
    "yle_areena", "cbc", "pbs",
    "cspan", "nhkworld", "cnn", "bbc",
    // Podcasts and audio.
    "rss", "apple:podcasts", "audius", "audius:playlist", "audius:album", "audius:artist", "hearthis.at",
    "hearthis.at:artist", "audioboom", "audioboom:channel", "iheartradio", "iheartradio:podcast", "tunein:station",
    "tunein:podcast", "tunein:podcast:program", "freesound", "jamendo", "jamendo:album", "castbox", "castbox:channel",
    "pocketcasts", "pocketcasts:podcast", "spreaker", "spreaker:show", "buzzsprout", "libsyn", "spotify",
    // Player platforms.
    "cloudflarestream", "mux", "bunnycdn", "apivideo", "videopress", "panopto", "panopto:playlist", "vhx:embed", "dacast:vod", "dacast:playlist", "uplynk", "sproutvideo", "ustream", "ustream:channel", "box", "googlephotos", "googlephotos:album", "icloud:sharedalbum", "yuja", "viloud", "viloud:channel", "spotlightr",
    "generic",
];

macro_rules! route {
    ($url:expr, $http:expr, $($site:ident),+) => {
        $( if $site::matches($url) { return $site::extract($http, $url).await; } )+
    };
}

macro_rules! any_matches {
    ($url:expr, $($site:ident),+) => { false $( || $site::matches($url) )+ };
}

/// Whether a dedicated extractor (not `generic`) handles `url`.
pub fn claims(url: &str) -> bool {
    any_matches!(
        url, youtube, vimeo, dailymotion, twitch, streamable, twitter, reddit, bluesky, tiktok, instagram, facebook,
        soundcloud, bandcamp, archive_org, bilibili, bilibili_intl, imgur, telegram, jwplayer, brightcove, wistia, kaltura, vidyard,
        loom, kick, odysee, mixcloud, coub, ted, niconico, bitchute, ninegag, pinterest, tumblr, peertube, threads,
        linkedin, giphy, tenor, flickr, medaltv, patreon, substack, googledrive, dropbox, onedrive, mediafire,
        pixeldrain, catbox, wetransfer, mega, rutube, vk, okru, dzen, naver, soop, vidio, ard, zdf, arte, francetv, rai, rtve, svt, nrk, drtv, yle, cbc, pbs, cspan, nhk, cnn, bbc
    ) || audio_claims(url)
        || player_claims(url)
}

/// Podcast and audio sites.
fn audio_claims(url: &str) -> bool {
    any_matches!(
        url, feed, applepodcasts, audius, hearthis, audioboom, iheart, tunein, freesound, jamendo, castbox,
        pocketcasts, spreaker, buzzsprout, libsyn, spotify
    )
}

/// Video player platforms and hosts that other sites embed.
fn player_claims(url: &str) -> bool {
    any_matches!(
        url, cloudflarestream, mux, bunnycdn, apivideo, videopress, panopto, vhx, dacast, uplynk, sproutvideo, ustream, boxcom,
        googlephotos, icloud, yuja, viloud, spotlightr
    )
}

pub async fn extract_once(http: &Http, url: &str) -> Result<Extracted> {
    route!(
        url, http, youtube, vimeo, dailymotion, twitch, streamable, twitter, reddit, bluesky, tiktok, instagram,
        facebook, soundcloud, bandcamp, archive_org, bilibili, bilibili_intl, imgur, telegram, jwplayer, brightcove, wistia, kaltura,
        vidyard, loom, kick, odysee, mixcloud, coub, ted, niconico, bitchute, ninegag, pinterest, tumblr, threads,
        linkedin, giphy, tenor, flickr, medaltv, patreon, substack, googledrive, dropbox, onedrive, mediafire,
        pixeldrain, catbox, wetransfer, mega, rutube, vk, okru, dzen, naver, soop, vidio, ard, zdf, arte, francetv, rai, rtve, svt, nrk, drtv, yle, cbc, pbs, cspan, nhk, cnn, bbc
    );
    route!(
        url, http, feed, applepodcasts, audius, hearthis, audioboom, iheart, tunein, freesound, jamendo, castbox,
        pocketcasts, spreaker, buzzsprout, libsyn, spotify
    );
    route!(
        url, http, cloudflarestream, mux, bunnycdn, apivideo, videopress, panopto, vhx, dacast, uplynk, sproutvideo, ustream,
        boxcom, googlephotos, icloud, yuja, viloud, spotlightr
    );
    // PeerTube runs on any host, so its links are recognised by shape; a look-alike elsewhere goes on to `generic`.
    if peertube::matches(url) {
        match peertube::extract(http, url).await {
            Err(e) if e.code == peertube::NOT_PEERTUBE => {}
            other => return other,
        }
    }
    // Mastodon too (`<host>/@user/<id>`).
    if mastodon::matches(url) {
        match mastodon::extract(http, url).await {
            Err(e) if e.code == mastodon::NOT_MASTODON => {}
            other => return other,
        }
    }
    generic::extract(http, url).await
}
