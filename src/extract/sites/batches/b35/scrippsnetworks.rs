//! Scripps Networks (now Warner Bros. Discovery) video pages: `cookingchanneltv.com`, `foodnetwork.com`, `hgtv.com`,
//! `diynetwork.com`, `travelchannel.com`, `discovery.com` `/videos/<slug>-<guid>` are ThePlatform releases of the
//! brand's account (`link.theplatform.com/s/ip77QC/media/guid/<account>/<guid>`), whose SMIL is read directly.
//! `watch.geniuskitchen.com` players (ScrippsNetworksWatch) map a show id to an Anvato video through Scripps' AWS API
//! gateway, signed with SigV4 by an anonymous Cognito identity's temporary credentials, as the web player did.

use super::common::{hex, now, re};
use crate::extract::util::{date_from_unix, enc, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const TP_PROVIDER: &str = "ip77QC";
const AWS_REGION: &str = "us-east-1";
const AWS_PROXY_HOST: &str = "web.api.video.snidigital.com";
/// The API gateway key the web player sends (`x-api-key`), not a credential.
const AWS_API_KEY: &str = "E7wSQmq0qK6xPrF13WmzKiHo4BQ7tip4pQcSXVl1";
const AWS_USER_AGENT: &str = "aws-sdk-js/2.80.0 callback";
const ANVATO_KEY: &str = "anvato_scripps_app_web_prod_0837996dbe373629133857ae9eb72e740424d80a";

fn account(site: &str) -> Option<u64> {
    Some(match site {
        "cookingchanneltv" | "foodnetwork" => 2433005105,
        "discovery" => 2706091867,
        "diynetwork" | "hgtv" => 2433004575,
        "travelchannel" => 2433005739,
        _ => return None,
    })
}

/// (site, guid) of a brand's video page.
fn video_page(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(cookingchanneltv|discovery|(?:diy|food)network|hgtv|travelchannel)\.com/videos/[0-9a-z-]+-(\d+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

/// (site, show id) of a `watch.geniuskitchen.com` player.
fn watch_page(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://watch\.(geniuskitchen)\.com/(?:player\.[A-Z0-9]+\.html#|show/(?:[^/]+/){2}|player/)(\d+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    video_page(url).is_some() || watch_page(url).is_some()
}

pub fn release_link(site: &str, guid: &str) -> Option<String> {
    Some(format!("https://link.theplatform.com/s/{TP_PROVIDER}/media/guid/{}/{guid}?mbr=true", account(site)?))
}

fn hmac(key: &[u8], msg: &str) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg.as_bytes());
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// `YYYYMMDDTHHMMSSZ` of `ts`.
fn amz_date(ts: u64) -> String {
    let s = ts % 86400;
    format!("{}T{:02}{:02}{:02}Z", date_from_unix(ts as i64), s / 3600, s % 3600 / 60, s % 60)
}

struct Creds {
    access_key: String,
    secret_key: String,
    session_token: String,
}

/// The headers of a SigV4-signed GET of `uri` on the API gateway (yt-dlp's `AWSIE._aws_execute_api`).
fn signed_headers(uri: &str, c: &Creds, ts: u64) -> Vec<(String, String)> {
    let amz = amz_date(ts);
    let date = &amz[..8];
    let mut headers = vec![
        ("Accept".to_string(), "application/json".to_string()),
        ("Host".to_string(), AWS_PROXY_HOST.to_string()),
        ("X-Amz-Date".to_string(), amz.clone()),
        ("X-Amz-Security-Token".to_string(), c.session_token.clone()),
        ("X-Api-Key".to_string(), AWS_API_KEY.to_string()),
    ];
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{}:{v}\n", k.to_lowercase())).collect();
    let signed = headers.iter().map(|(k, _)| k.to_lowercase()).collect::<Vec<_>>().join(";");
    let empty_hash = hex(&Sha256::digest(b""));
    let canonical_request = ["GET", uri, "", &canonical_headers, &signed, &empty_hash].join("\n");
    let scope = [date, AWS_REGION, "execute-api", "aws4_request"];
    let string_to_sign = ["AWS4-HMAC-SHA256", &amz, &scope.join("/"), &hex(&Sha256::digest(canonical_request.as_bytes()))].join("\n");
    let mut key = format!("AWS4{}", c.secret_key).into_bytes();
    for part in scope {
        key = hmac(&key, part).to_vec();
    }
    let signature = hex(&hmac(&key, &string_to_sign));
    headers.push((
        "Authorization".into(),
        format!("AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={signed}, Signature={signature}", c.access_key, scope.join("/")),
    ));
    headers
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    doc.descendants().find(|n| n.tag_name().name() == tag).and_then(|n| n.text()).map(str::to_string)
}

async fn watch(http: &Http, url: &str, show_id: &str) -> Result<Extracted> {
    let body = format!(r#"{{"IdentityId": "{AWS_REGION}:7655847c-0ae7-4d9b-80d6-56c062927eb3"}}"#);
    let sha = hex(&Sha256::digest(body.as_bytes()));
    let tok = http
        .post_raw(
            &format!("https://cognito-identity.{AWS_REGION}.amazonaws.com/"),
            body,
            &[
                ("Accept", "*/*"),
                ("Content-Type", "application/x-amz-json-1.1"),
                ("Referer", url),
                ("X-Amz-Content-Sha256", &sha),
                ("X-Amz-Target", "AWSCognitoIdentityService.GetOpenIdToken"),
                ("X-Amz-User-Agent", AWS_USER_AGENT),
            ],
        )
        .await
        .map_err(|e| match e.code {
            // The anonymous identity (or its pool) no longer exists: Genius Kitchen's player is gone.
            "HTTP_STATUS" | "HTTP_FORBIDDEN" => ExtractError::unavailable("Scripps: the Genius Kitchen player's sign-in service no longer answers (the site is gone)"),
            _ => e,
        })?;
    let token = jstr(&tok, &["Token"]).ok_or_else(|| ExtractError::parse("Scripps: no identity token"))?;
    let sts = http
        .post_form(
            "https://sts.amazonaws.com/",
            &[
                ("Action", "AssumeRoleWithWebIdentity"),
                ("RoleArn", "arn:aws:iam::710330595350:role/Cognito_WebAPIUnauth_Role"),
                ("RoleSessionName", "web-identity"),
                ("Version", "2011-06-15"),
                ("WebIdentityToken", &token),
            ],
            &[("Referer", url), ("X-Amz-User-Agent", AWS_USER_AGENT)],
        )
        .await?;
    let get = |k: &str| xml_text(&sts, k).ok_or_else(|| ExtractError::parse(format!("Scripps: no {k} in the STS answer")));
    let creds = Creds { access_key: get("AccessKeyId")?, secret_key: get("SecretAccessKey")?, session_token: get("SessionToken")? };
    let uri = format!("/1/web/brands/genius/episodes/scrid/{}", enc(show_id));
    let hs = signed_headers(&uri, &creds, now());
    let hs: Vec<(&str, &str)> = hs.iter().filter(|(k, _)| k != "Host").map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let d = http.get_json(&format!("https://{AWS_PROXY_HOST}{uri}"), &hs).await?;
    let mcp = d["results"][0]["mcpId"].as_str().map(str::to_string).or_else(|| d["results"][0]["mcpId"].as_u64().map(|n| n.to_string()));
    let mcp = mcp.ok_or_else(|| ExtractError::unavailable("Scripps: no video for this show"))?;
    Ok(Extracted::Url { url: crate::extract::sites::anvato::link(ANVATO_KEY, &mcp, None) })
}

/// A brand video: the release's SMIL read directly (yt-dlp's `force_smil_url`), with its preview metadata.
async fn release(http: &Http, url: &str, site: &str, guid: &str) -> Result<Extracted> {
    use crate::extract::sites::batches::b04::theplatform as tp;
    let link = release_link(site, guid).ok_or_else(|| ExtractError::unsupported(url))?;
    let s = tp::smil_at(http, &format!("{link}&format=SMIL")).await?;
    let formats = tp::smil_formats(&s);
    if formats.is_empty() {
        return Err(match &s.exception {
            Some((e, t)) => tp::exception_error("Scripps Networks", e, t),
            None => ExtractError::unavailable("Scripps Networks: no stream for this video"),
        });
    }
    let path = format!("{TP_PROVIDER}/media/guid/{}/{guid}", account(site).unwrap_or(0));
    let raw = tp::preview(http, &path).await;
    let p = tp::parse_preview(&raw);
    let mut subtitles = p.subtitles;
    for (lang, src) in &s.subtitles {
        let ext = crate::extract::util::url_ext(src).unwrap_or_else(|| "ttml".into());
        subtitles.entry(lang.clone()).or_default().push(crate::extract::Subtitle { url: src.clone(), ext, name: None });
    }
    Ok(Extracted::Video(crate::extract::Media {
        id: guid.into(),
        title: p.title.unwrap_or_else(|| guid.into()),
        extractor: "ScrippsNetworks".into(),
        webpage_url: url.into(),
        description: p.description,
        duration: p.duration.or_else(|| s.videos.first().and_then(|v| v.dur_ms).map(|d| d / 1000.0)),
        timestamp: p.timestamp,
        upload_date: p.timestamp.map(date_from_unix),
        uploader: p.uploader,
        channel: jstr(&raw, &["author"]),
        tags: p.tags,
        age_limit: p.age_limit,
        thumbnail: p.thumbnails.first().map(|t| t.url.clone()),
        thumbnails: p.thumbnails,
        chapters: p.chapters,
        subtitles,
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((site, guid)) = video_page(url) {
        return release(http, url, &site, &guid).await;
    }
    let (_, show) = watch_page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    watch(http, url, &show).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            video_page("https://www.cookingchanneltv.com/videos/the-best-of-the-best-0260338"),
            Some(("cookingchanneltv".into(), "0260338".into()))
        );
        assert_eq!(
            release_link("hgtv", "0301929").as_deref(),
            Some("https://link.theplatform.com/s/ip77QC/media/guid/2433004575/0301929?mbr=true")
        );
        for u in [
            "https://www.diynetwork.com/videos/diy-barnwood-tablet-stand-0265790",
            "https://www.foodnetwork.com/videos/chocolate-strawberry-cake-roll-7524591",
            "https://www.travelchannel.com/videos/two-climates-one-bag-5302184",
            "https://www.discovery.com/videos/guardians-of-the-glades-cooking-with-tom-cobb-5578368",
            "http://watch.geniuskitchen.com/player/3787617/Ample-Hills-Ice-Cream-Bike/",
        ] {
            assert!(matches(u), "{u}");
        }
        assert_eq!(watch_page("http://watch.geniuskitchen.com/player/3787617/Ample-Hills-Ice-Cream-Bike/").unwrap().1, "3787617");
        assert!(!matches("https://www.hgtv.com/shows/x/y"));

    }

    #[test]
    fn sigv4() {
        assert_eq!(amz_date(1_507_698_000), "20171011T050000Z");
        // AWS's documented signing-key derivation example (secret wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY, 20120215,
        // us-east-1, iam).
        let mut key = b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_vec();
        for part in ["20120215", "us-east-1", "iam", "aws4_request"] {
            key = hmac(&key, part).to_vec();
        }
        assert_eq!(hex(&key), "f4780e2d9f65fa895f9c67b32ce1baf0b0d8a43505a000a1a9e090d414db404d");
        let c = Creds { access_key: "AK".into(), secret_key: "S".into(), session_token: "T".into() };
        let h = signed_headers("/1/web/brands/genius/episodes/scrid/1", &c, 1_507_698_000);
        let auth = &h.iter().find(|(k, _)| k == "Authorization").unwrap().1;
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AK/20171011/us-east-1/execute-api/aws4_request, SignedHeaders=accept;host;x-amz-date;x-amz-security-token;x-api-key, Signature="));
    }
}
