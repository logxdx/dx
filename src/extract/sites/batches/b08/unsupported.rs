//! Sites yt-dlp lists as known-unsupported (its `unsupported.py`): every video DRM-protected (KnownDRM), deemed
//! piracy (KnownPiracy), or a liability (KnownLiability). dx answers them at once with the reason instead of
//! scanning the page: DRM_PROTECTED for the first, UNSUPPORTED_URL for the others.
//!
//! A link that a native extractor or a later batch claims never reaches here (natives and the batches before this
//! one are tried first; the batches after it are checked in `matches`).

use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

const DRM: &[&str] = &[
    r"play\.hbomax\.com",
    r"channel(?:4|5)\.com",
    r"peacocktv\.com",
    r"(?:[\w.]+\.)?disneyplus\.com",
    r"open\.spotify\.com",
    r"tvnz\.co\.nz",
    r"oneplus\.ch",
    r"artstation\.com/learning/courses",
    r"philo\.com",
    r"(?:[\w.]+\.)?mech-plus\.com",
    r"aha\.video",
    r"mubi\.com",
    r"vootkids\.com",
    r"nowtv\.it/watch",
    r"tv\.apple\.com",
    r"primevideo\.com",
    r"hulu\.com",
    r"resource\.inkryptvideos\.com",
    r"joyn\.de",
    r"amazon\.(?:\w{2}\.)?\w+/gp/video",
    r"music\.amazon\.(?:\w{2}\.)?\w+",
    r"(?:watch|front)\.njpwworld\.com",
    r"qub\.ca/vrai",
    r"(?:beta\.)?crunchyroll\.com",
    r"viki\.com",
    r"deezer\.com",
    r"b-ch\.com",
    r"ctv\.ca",
    r"noovo\.ca",
    r"tsn\.ca",
    r"paramountplus\.com",
    r"(?:m\.)?(?:sony)?crackle\.com",
    r"cw(?:tv(?:pr)?|seed)\.com",
    r"6play\.fr",
    r"rtlplay\.be",
    r"play\.rtl\.hr",
    r"rtlmost\.hu",
    // yt-dlp: `plus\.rtl\.de(?!/podcast/)`; the podcast exception is checked in `drm_site`.
    r"plus\.rtl\.de",
    r"mediasetinfinity\.es",
    r"tv5mondeplus\.com",
    r"tv\.rakuten\.co\.jp",
    r"watch\.telusoriginals\.com",
    r"video\.unext\.jp",
    r"www\.web\.nhk",
    r"fod\.fujitv\.co\.jp",
    r"zee5\.com",
];

const PIRACY: &[&str] = &[
    r"dood\.(?:to|watch|so|pm|wf|re)",
    r"viewsb\.com",
    r"filemoon\.sx",
    r"hentai\.animestigma\.com",
    r"thisav\.com",
    r"gounlimited\.to",
    r"highstream\.tv",
    r"uqload\.com",
    r"vedbam\.xyz",
    r"vadbam\.net",
    r"vidlo\.us",
    r"wolfstream\.tv",
    r"xvideosharing\.com",
    r"(?:\w+\.)?viidshar\.com",
    r"sxyprn\.com",
    r"jable\.tv",
    r"91porn\.com",
    r"einthusan\.(?:tv|com|ca)",
    r"yourupload\.com",
    r"xanimu\.com",
    r"musicdex\.org",
    r"duboku\.io",
    r"gofile\.io",
];

const LIABILITY: &[&str] = &[r"motherless\.\w+", r"suno\.com", r"udio\.com"];

#[derive(Debug, PartialEq)]
enum Known {
    Drm,
    Piracy,
    Liability,
}

/// yt-dlp's `https?://(?:www\.)?(?:a|b|...)`, matched at the start of the link.
fn list_re(list: &[&str]) -> Regex {
    crate::extract::util::regex_cached(&format!(r"^https?://(?:www\.)?(?:{})", list.join("|"))).expect("known-site list")
}

fn known(url: &str) -> Option<Known> {
    static RES: OnceLock<[Regex; 3]> = OnceLock::new();
    let [drm, piracy, liability] = RES.get_or_init(|| [list_re(DRM), list_re(PIRACY), list_re(LIABILITY)]);
    if drm.is_match(url) && !podcast_exception(url) {
        Some(Known::Drm)
    } else if piracy.is_match(url) {
        Some(Known::Piracy)
    } else if liability.is_match(url) {
        Some(Known::Liability)
    } else {
        None
    }
}

/// RTL+ podcasts are not DRM-protected (yt-dlp's negative lookahead).
fn podcast_exception(url: &str) -> bool {
    crate::extract::util::regex_cached(r"^https?://(?:www\.)?plus\.rtl\.de/podcast/").map(|r| r.is_match(url)).unwrap_or(false)
}

/// Batches tried after this one, which win over the known-unsupported lists if they port one of these sites.
fn later_batch_claims(url: &str) -> bool {
    use crate::extract::sites::batches::*;
    b09::claims(url)
        || b10::claims(url)
        || b11::claims(url)
        || b12::claims(url)
        || b13::claims(url)
        || b14::claims(url)
        || b15::claims(url)
        || b16::claims(url)
}

pub fn matches(url: &str) -> bool {
    known(url).is_some() && !later_batch_claims(url)
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let site = crate::extract::util::host(url);
    Err(match known(url) {
        Some(Known::Drm) => ExtractError::new("DRM_PROTECTED", format!("{site} uses DRM, which dx doesn't download")),
        Some(Known::Piracy) => ExtractError::new(
            "UNSUPPORTED_URL",
            format!("{site} is not supported: yt-dlp dropped it since it has been determined to be primarily used for piracy"),
        ),
        Some(Known::Liability) => {
            ExtractError::new("UNSUPPORTED_URL", format!("{site} is not supported: yt-dlp lists it as a site it will not support"))
        }
        None => ExtractError::unsupported(url),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        // yt-dlp's tests.
        for u in [
            "https://peacocktv.com/watch/playback/vod/GMO_00000000073159_01/f9d03003-eb04-3c7f-a7b6-a83ab7eb55bc",
            "https://www.channel4.com/programmes/gurren-lagann/on-demand/69960-001",
            "https://www.disneyplus.com/en-gb/video/a",
            "https://open.spotify.com/track/1",
            "https://www.amazon.co.uk/gp/video/detail/B0",
            "https://music.amazon.de/albums/1",
            "https://plus.rtl.de/video-tv/serien/1",
            "https://fod.fujitv.co.jp/title/709f/709f130001/",
            "https://www.zee5.com/",
            "https://www.web.nhk/tv/an/x",
        ] {
            assert_eq!(known(u), Some(Known::Drm), "{u}");
        }
        assert_eq!(known("https://plus.rtl.de/podcast/abc"), None);
        for u in ["http://dood.to/e/5s1wmbdacezb", "https://thisav.com/en/terms", "https://gofile.io/d/"] {
            assert_eq!(known(u), Some(Known::Piracy), "{u}");
        }
        for u in ["https://motherless.com/", "https://suno.com/song/", "https://www.udio.com/songs/"] {
            assert_eq!(known(u), Some(Known::Liability), "{u}");
        }
        assert_eq!(known("https://www.youtube.com/watch?v=x"), None);
        assert_eq!(known("https://www.amazon.com/dp/B0"), None);
    }
}
