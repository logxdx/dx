//! The South Park sites (`southpark.cc.com`, `southparkstudios.com` and the regional ones: `.co.uk`, `.com.br`,
//! `southpark.de`, `southparkstudios.nu`, `southpark.lat`, and the Spanish `southpark.cc.com/es/episodios`): clips,
//! episodes and collections, through the shared MTV Networks code. Each site sends other countries to its own regional
//! site; a 404 after such a redirect is answered GEO_BLOCKED.

use super::mtvservices;
use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

/// (yt-dlp class, link pattern).
const SITES: [(&str, &str); 7] = [
    ("SouthPark", r"^https?://(?:www\.)?southpark(?:\.cc|studios)\.com/(?:video-clips|episodes|collections)/[^?#]+"),
    ("SouthParkEs", r"^https?://(?:www\.)?southpark\.cc\.com/es/episodios/[^?#]+"),
    ("SouthParkDe", r"^https?://(?:www\.)?southpark\.de/(?:en/)?(?:videoclip|collections|episodes|video-clips|folgen)/[^?#]+"),
    ("SouthParkLat", r"^https?://(?:www\.)?southpark\.lat/(?:en/)?(?:video-?clips?|collections|episod(?:e|io)s)/[^?#]+"),
    ("SouthParkDk", r"^https?://(?:www\.)?southparkstudios\.nu/(?:video-clips|episodes|collections)/[^?#]+"),
    ("SouthParkComBr", r"^https?://(?:www\.)?southparkstudios\.com\.br/(?:en/)?(?:video-clips|episodios|collections|episodes)/[^?#]+"),
    ("SouthParkCoUk", r"^https?://(?:www\.)?southparkstudios\.co\.uk/(?:video-clips|collections|episodes)/[^?#]+"),
];

fn site(url: &str) -> Option<&'static str> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| SITES.iter().map(|(_, p)| Regex::new(p).unwrap()).collect());
    SITES.iter().zip(res).find(|(_, r)| r.is_match(url)).map(|((name, _), _)| *name)
}

pub fn matches(url: &str) -> bool {
    site(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let name = site(url).ok_or_else(|| ExtractError::unsupported(url))?;
    mtvservices::extract(http, url, name, matches).await
}

#[cfg(test)]
mod tests {
    use super::site;

    #[test]
    fn links() {
        let cases = [
            ("https://southpark.cc.com/video-clips/d7wr06/south-park-you-all-agreed-to-counseling", "SouthPark"),
            ("https://southpark.cc.com/episodes/940f8z/south-park-cartman-gets-an-anal-probe-season-1-ep-1", "SouthPark"),
            ("https://southpark.cc.com/collections/dejukt/south-park-best-of-mr-mackey/tphx9j", "SouthPark"),
            ("https://www.southparkstudios.com/episodes/h4o269/south-park-stunning-and-brave-season-19-ep-1", "SouthPark"),
            ("https://southpark.cc.com/es/episodios/er4a32/south-park-aumento-de-peso-4000-temporada-1-ep-2", "SouthParkEs"),
            ("https://www.southpark.de/videoclip/rsribv/south-park-rueckzug-zum-gummibonbon-wald", "SouthParkDe"),
            ("https://www.southpark.de/folgen/jiru42/south-park-verkabelung-staffel-23-ep-9", "SouthParkDe"),
            ("https://www.southpark.de/en/episodes/yy0vjs/south-park-the-pandemic-special-season-24-ep-1", "SouthParkDe"),
            ("https://www.southpark.lat/en/video-clips/ct46op/south-park-tooth-fairy-cartman", "SouthParkLat"),
            ("https://www.southpark.lat/episodios/9h0qbg/south-park-orgia-gatuna-temporada-3-ep-7", "SouthParkLat"),
            ("https://www.southparkstudios.nu/episodes/y3uvvc/south-park-grounded-vindaloop-season-18-ep-7", "SouthParkDk"),
            ("https://www.southparkstudios.com.br/video-clips/3vifo0/south-park-welcome-to-mar-a-lago7", "SouthParkComBr"),
            ("https://www.southparkstudios.com.br/en/episodes/5v0oap/south-park-south-park-the-25th-anniversary-concert-ep-1", "SouthParkComBr"),
            ("https://www.southparkstudios.co.uk/video-clips/8kabfr/south-park-respectclydesauthority", "SouthParkCoUk"),
            ("https://www.southparkstudios.co.uk/collections/8dk7kr/south-park-best-of-south-park/sd5ean", "SouthParkCoUk"),
        ];
        for (u, want) in cases {
            assert_eq!(site(u), Some(want), "{u}");
        }
        assert_eq!(site("https://southpark.cc.com/"), None);
        assert_eq!(site("https://www.southpark.de/seasons/south-park"), None);
    }
}
