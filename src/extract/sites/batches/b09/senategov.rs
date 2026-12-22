//! U.S. Senate hearing video: the Integrated Senate Video Player (`senate.gov/isvp/?comm=<committee>&filename=<name>`)
//! and committee hearing pages (`<committee>.senate.gov/...`) that embed it. The archived hearing is an HLS stream on
//! the Senate's Akamai hosts, found by trying the player's known locations for the committee in turn. The committee
//! sites sit behind Akamai's bot filter, which dx answers with BLOCKED; the ISVP links themselves work without it.

use crate::extract::util::{host, html_title, html_unescape, meta, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use std::sync::OnceLock;

/// Committee code -> (stream number, stream domain, stream id, archive folder), from the ISVP player.
const COMMITTEES: &[(&str, &str, &str, &str, &str)] = &[
    ("ag", "76440", "https://ag-f.akamaihd.net", "2036803", "agriculture"),
    ("aging", "76442", "https://aging-f.akamaihd.net", "2036801", "aging"),
    ("approps", "76441", "https://approps-f.akamaihd.net", "2036802", "appropriations"),
    ("arch", "", "https://ussenate-f.akamaihd.net", "", "arch"),
    ("armed", "76445", "https://armed-f.akamaihd.net", "2036800", "armedservices"),
    ("banking", "76446", "https://banking-f.akamaihd.net", "2036799", "banking"),
    ("budget", "76447", "https://budget-f.akamaihd.net", "2036798", "budget"),
    ("cecc", "76486", "https://srs-f.akamaihd.net", "2036782", "srs_cecc"),
    ("commerce", "80177", "https://commerce1-f.akamaihd.net", "2036779", "commerce"),
    ("csce", "75229", "https://srs-f.akamaihd.net", "2036777", "srs_srs"),
    ("dpc", "76590", "https://dpc-f.akamaihd.net", "", "dpc"),
    ("energy", "76448", "https://energy-f.akamaihd.net", "2036797", "energy"),
    ("epw", "76478", "https://epw-f.akamaihd.net", "2036783", "environment"),
    ("ethics", "76449", "https://ethics-f.akamaihd.net", "2036796", "ethics"),
    ("finance", "76450", "https://finance-f.akamaihd.net", "2036795", "finance_finance"),
    ("foreign", "76451", "https://foreign-f.akamaihd.net", "2036794", "foreignrelations"),
    ("govtaff", "76453", "https://govtaff-f.akamaihd.net", "2036792", "hsgac"),
    ("help", "76452", "https://help-f.akamaihd.net", "2036793", "help"),
    ("indian", "76455", "https://indian-f.akamaihd.net", "2036791", "indianaffairs"),
    ("intel", "76456", "https://intel-f.akamaihd.net", "2036790", "intelligence"),
    ("intlnarc", "76457", "https://intlnarc-f.akamaihd.net", "", "internationalnarcoticscaucus"),
    ("jccic", "85180", "https://jccic-f.akamaihd.net", "2036778", "jccic"),
    ("jec", "76458", "https://jec-f.akamaihd.net", "2036789", "jointeconomic"),
    ("judiciary", "76459", "https://judiciary-f.akamaihd.net", "2036788", "judiciary"),
    ("rpc", "76591", "https://rpc-f.akamaihd.net", "", "rpc"),
    ("rules", "76460", "https://rules-f.akamaihd.net", "2036787", "rules"),
    ("saa", "76489", "https://srs-f.akamaihd.net", "2036780", "srs_saa"),
    ("smbiz", "76461", "https://smbiz-f.akamaihd.net", "2036786", "smallbusiness"),
    ("srs", "75229", "https://srs-f.akamaihd.net", "2031966", "srs_srs"),
    ("uscc", "76487", "https://srs-f.akamaihd.net", "2036781", "srs_uscc"),
    ("vetaff", "76462", "https://vetaff-f.akamaihd.net", "2036785", "veteransaffairs"),
];

const SUBDOMAINS: &[&str] = &[
    "agriculture", "aging", "appropriations", "armed-services", "banking", "budget", "commerce", "energy", "epw", "finance",
    "foreign", "help", "intelligence", "inaugural", "judiciary", "rules", "sbc", "veterans",
];

fn is_isvp(url: &str) -> bool {
    host(url) == "senate.gov"
        && url::Url::parse(url).is_ok_and(|u| matches!(u.path(), "/isvp" | "/isvp/") && u.query().is_some_and(|q| !q.is_empty()))
}

fn is_committee(url: &str) -> bool {
    host(url).strip_suffix(".senate.gov").is_some_and(|s| SUBDOMAINS.contains(&s))
}

pub fn matches(url: &str) -> bool {
    is_isvp(url) || is_committee(url)
}

/// The HLS locations to try for `filename` of committee `comm`, in the player's order.
fn candidates(comm: &str, filename: &str) -> Option<Vec<String>> {
    let &(_, num, domain, sid, msl3) = COMMITTEES.iter().find(|c| c.0 == comm)?;
    Some(vec![
        format!("https://www-senate-gov-media-srs.akamaized.net/hls/live/{sid}/{comm}/{filename}/master.m3u8"),
        format!("https://www-senate-gov-msl3archive.akamaized.net/{msl3}/{filename}_1/master.m3u8"),
        format!("{domain}/i/{filename}_1@{num}/master.m3u8"),
        format!("{domain}/i/{filename}.mp4/master.m3u8"),
    ])
}

async fn isvp(http: &Http, url: &str) -> Result<Media> {
    let (Some(filename), Some(comm)) = (query_param(url, "filename"), query_param(url, "comm")) else {
        return Err(ExtractError::unsupported(url));
    };
    let id = filename.trim_end_matches(".mp4").to_string();
    let urls = candidates(&comm, &filename).ok_or_else(|| ExtractError::unavailable(format!("Senate ISVP: unknown committee {comm:?}")))?;
    let mut hls = None;
    for u in urls {
        if let Ok((final_url, body)) = http.get_text(&u, &[]).await {
            if body.trim_start().starts_with("#EXTM3U") {
                hls = Some(final_url);
                break;
            }
        }
    }
    let hls = hls.ok_or_else(|| ExtractError::unavailable("Senate ISVP: this hearing's video is not available"))?;
    let thumb = query_param(url, "poster").filter(|p| p.starts_with("http"));
    Ok(Media {
        id: id.clone(),
        title: id,
        extractor: "senate.gov:isvp".into(),
        webpage_url: url.to_string(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    })
}

/// The ISVP player link a committee page embeds.
fn embedded_isvp(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<iframe[^>]+src=['"](https?://www\.senate\.gov/isvp/?\?[^'"]+)['"]"#).unwrap());
    re.captures(html).map(|c| html_unescape(&c[1]))
}

fn clean_title(t: &str) -> String {
    t.split('|').next().unwrap_or(t).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if is_isvp(url) {
        return isvp(http, url).await.map(Extracted::Video);
    }
    let html = match http.get_text(url, &[]).await {
        Ok((_, h)) => h,
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::blocked(&host(url))),
        Err(e) => return Err(e),
    };
    let player = embedded_isvp(&html).ok_or_else(|| ExtractError::unavailable("senate.gov: no hearing video on this page"))?;
    let mut m = isvp(http, &player).await?;
    if let Some(t) = meta(&html, &["og:title"]).or_else(|| html_title(&html)) {
        m.title = clean_title(&t);
    }
    m.description = meta(&html, &["og:description"]);
    if let Some(t) = meta(&html, &["og:image"]) {
        m.thumbnail = Some(t);
    }
    m.webpage_url = url.to_string();
    m.extractor = "senate.gov".into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_locations() {
        assert!(matches("http://www.senate.gov/isvp/?comm=judiciary&type=live&stt=&filename=judiciary031715&auto_play=false"));
        assert!(matches("http://www.senate.gov/isvp?type=live&comm=banking&filename=banking012715"));
        assert!(matches("https://www.help.senate.gov/hearings/vaccines-saving-lives-ensuring-confidence-and-protecting-public-health"));
        assert!(matches("https://www.appropriations.senate.gov/hearings/watch?hearingid=B8A25434-5056-A066-6020-1F68CB75F0CD"));
        assert!(!matches("https://www.senate.gov/senators/"));
        assert!(!matches("https://www.cantwell.senate.gov/news"));
        let c = candidates("help", "help090920").unwrap();
        assert_eq!(c[1], "https://www-senate-gov-msl3archive.akamaized.net/help/help090920_1/master.m3u8");
        assert_eq!(c[0], "https://www-senate-gov-media-srs.akamaized.net/hls/live/2036793/help/help090920/master.m3u8");
        assert!(candidates("nope", "x").is_none());
        assert_eq!(
            embedded_isvp(r#"<iframe class="x" src="https://www.senate.gov/isvp/?auto_play=false&amp;comm=help&amp;filename=help090920"></iframe>"#).as_deref(),
            Some("https://www.senate.gov/isvp/?auto_play=false&comm=help&filename=help090920")
        );
        assert_eq!(clean_title("Vaccines:  Saving Lives\n | U.S. Senate"), "Vaccines: Saving Lives");
    }
}
