//! WeTransfer public links (`we.tl/t-<code>`, `wetransfer.com/downloads/<transfer>/[<recipient>/]<hash>`, also on a
//! workspace's own subdomain) through the API the download page uses: `prepare-download` describes the transfer,
//! `download` gives a short-lived signed address. A transfer of one file downloads that file; one of several comes as
//! the zip WeTransfer builds ("Download all"). A password-protected or expired transfer says so.

use super::filehost;
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::{json, Value};

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if h == "we.tl" {
        return path_parts(url).first().is_some_and(|p| p.len() > 3);
    }
    (h == "wetransfer.com" || h.ends_with(".wetransfer.com")) && link(url).is_some()
}

/// (transfer id, recipient id, security hash) from a download page address.
fn link(url: &str) -> Option<(String, Option<String>, String)> {
    let p = path_parts(url);
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["downloads", t, h] if hex(t) && hex(h) => Some((t.to_string(), None, h.to_string())),
        ["downloads", t, r, h] if hex(t) && hex(h) => Some((t.to_string(), Some(r.to_string()), h.to_string())),
        _ => None,
    }
}

async fn api(http: &Http, transfer: &str, step: &str, body: &Value) -> Result<Value> {
    let headers = [("Accept", "application/json"), ("X-Requested-With", "XMLHttpRequest"), ("Origin", "https://wetransfer.com"), ("Referer", "https://wetransfer.com/")];
    match http.post_json(&format!("https://wetransfer.com/api/v4/transfers/{transfer}/{step}"), body, &headers).await {
        Err(e) if e.code == "NOT_FOUND" => Err(ExtractError::new("NOT_FOUND", "WeTransfer: this transfer was deleted or has expired")),
        other => other,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let page = if host(url) == "we.tl" {
        // The short link redirects to the download page.
        let r = http
            .no_redirect_client()
            .get(url)
            .header("User-Agent", http.user_agent.as_str())
            .send()
            .await
            .map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
        let loc = r.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        loc.filter(|l| l.contains("/downloads/")).ok_or_else(|| ExtractError::new("NOT_FOUND", "WeTransfer: this short link leads nowhere"))?
    } else {
        url.to_string()
    };
    let (transfer, recipient, hash) = link(&page).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut body = json!({"security_hash": hash, "intent": "entire_transfer"});
    if let Some(r) = &recipient {
        body["recipient_id"] = json!(r);
    }
    let info = api(http, &transfer, "prepare-download", &body).await?;
    if info["password_protected"].as_bool() == Some(true) {
        return Err(ExtractError::login("this WeTransfer transfer is protected by a password"));
    }
    match info["state"].as_str() {
        Some("downloadable") => {}
        Some(s) => return Err(ExtractError::unavailable(format!("WeTransfer: this transfer is {s}"))),
        None => return Err(ExtractError::parse("WeTransfer: no transfer state")),
    }
    let d = api(http, &transfer, "download", &body).await?;
    let direct = d["direct_link"].as_str().ok_or_else(|| ExtractError::parse("WeTransfer gave no download address"))?;
    let items = info["items"].as_array().map(Vec::len).unwrap_or(0);
    let name = info["recommended_filename"].as_str().or(info["display_name"].as_str()).map(str::to_string);
    let size = if items == 1 { info["size"].as_u64() } else { None };
    let mut m = filehost::file_media("wetransfer", &transfer, url, direct, name, size, None);
    m.description = info["description"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    m.uploader = info["workspace"]["channel"]["title"].as_str().map(str::to_string);
    m.timestamp = info["uploaded_at"].as_str().and_then(crate::extract::util::unix_from_iso);
    m.upload_date = m.timestamp.map(crate::extract::util::date_from_unix);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://we.tl/t-3mO1E8BGEZ"));
        assert!(super::matches("https://ff.wetransfer.com/downloads/0f596c6233476b3a74a7005f2912235320210201160114/257cf4"));
        assert!(!super::matches("https://wetransfer.com/about"));
        assert_eq!(
            super::link("https://wetransfer.com/downloads/0f596c62/abcdef12/257cf4?t_exp=1"),
            Some(("0f596c62".into(), Some("abcdef12".into()), "257cf4".into()))
        );
    }
}
