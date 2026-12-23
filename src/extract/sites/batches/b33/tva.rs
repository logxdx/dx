//! TVA+ (`tvaplus.ca/<channel>/<show>/<season>/<episode>-<id>`): the page's Next.js data names the Brightcove video
//! (account 5481942443001), which dx's Brightcove extractor plays (it is geo-restricted to Canada, so elsewhere it
//! answers GEO_BLOCKED). The site sends a first visit through an anonymous-id redirect that sets a cookie; dx sends a
//! fresh anonymous id itself, as that redirect would.

use super::common::{cap, next_data, uuid4};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn entity_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?tvaplus\.ca/(?:[^/?#]+/)*[\w-]+-(\d+)(?:$|[#?])", url, "")
}

pub fn matches(url: &str) -> bool {
    entity_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    entity_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let cookie = format!("qub_anonymous_id={}", uuid4());
    let (_, html) = http.get_text(url, &[("Cookie", &cookie)]).await?;
    let data = next_data(&html).ok_or_else(|| ExtractError::parse("TVA+: no page data"))?;
    let entity = &data["props"]["pageProps"]["staticEntity"];
    let video = jstr(entity, &["videoId"]).ok_or_else(|| ExtractError::unavailable("TVA+: no video on this page"))?;
    Ok(Extracted::Url { url: crate::extract::util::smuggle_referer(&format!("https://players.brightcove.net/5481942443001/default_default/index.html?videoId={video}"), url) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(entity_id("https://www.tvaplus.ca/tva/alerte-amber/saison-1/episode-01-1000036619").as_deref(), Some("1000036619"));
        assert_eq!(entity_id("https://www.tvaplus.ca/tva/le-baiser-du-barbu/le-baiser-du-barbu-886644190").as_deref(), Some("886644190"));
        assert_eq!(entity_id("https://www.tvaplus.ca/tva/alertes/saison-6/episode-25-vrais-visages-1955517371?x=1").as_deref(), Some("1955517371"));
        assert!(!matches("https://www.tvaplus.ca/tva"));
    }
}
