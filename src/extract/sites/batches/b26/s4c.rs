//! S4C Clic (Welsh public TV): a programme (`s4c.cymru/clic/programme/<id>`) through S4C's player APIs (player
//! configuration, then the streaming links of its region): HLS plus English and Welsh subtitles; and a series
//! (`s4c.cymru/clic/series/<id>`) as a playlist of its programmes. UK-only programmes answer GEO_BLOCKED elsewhere.

use super::common::{captures, media};
use crate::extract::util::{enc, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result, Subtitle};
use serde_json::Value;

const PROGRAMME: &str = r"^https?://(?:www\.)?s4c\.cymru/clic/programme/(\d+)";
const SERIES: &str = r"^https?://(?:www\.)?s4c\.cymru/clic/series/(\d+)";
const PLAYER: &str = "https://player-api.s4c-cdn.co.uk";

pub fn matches(url: &str) -> bool {
    captures(PROGRAMME, url).is_some() || captures(SERIES, url).is_some()
}

/// `17 July 2024` as `20240717`.
fn date(s: &str) -> Option<String> {
    let mut p = s.split_whitespace();
    let (d, m, y) = (p.next()?.parse::<u32>().ok()?, p.next()?, p.next()?.parse::<u32>().ok()?);
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = MONTHS.iter().position(|x| m.to_ascii_lowercase().starts_with(x))? + 1;
    Some(format!("{y:04}{m:02}{d:02}"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = captures(SERIES, url).and_then(|c| c[1].clone()) {
        let d = http.get_json(&format!("https://www.s4c.cymru/df/series_details?lang=e&series_id={id}&show_prog_in_series=Y"), &[]).await?;
        let entries: Vec<Entry> = d["other_progs_in_series"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| jstr(p, &["id"]))
            .map(|pid| Entry { url: format!("https://www.s4c.cymru/clic/programme/{pid}"), id: Some(pid), ..Default::default() })
            .collect();
        if entries.is_empty() && d["error"].is_string() {
            return Err(ExtractError::unavailable("S4C: no such series (or it is no longer on Clic)"));
        }
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: jstr(&d, &["full_prog_details", "0", "series_title"]).unwrap_or(id),
            extractor: "S4CSeries".into(),
            webpage_url: url.into(),
            uploader: None,
            entries,
        }));
    }
    let id = captures(PROGRAMME, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let details = http.get_json(&format!("https://www.s4c.cymru/df/full_prog_details?lang=e&programme_id={id}"), &[]).await.unwrap_or(Value::Null);
    let cfg = http
        .get_json(&format!("{PLAYER}/player-configuration/prod?programme_id={id}&signed=0&lang=en&mode=od&appId=clic&streamName="), &[])
        .await?;
    let file = jstr(&cfg, &["filename"]).ok_or_else(|| ExtractError::unavailable("S4C: this programme is not available on Clic"))?;
    let region = if jstr(&cfg, &["application"]).as_deref() == Some("s4chttpl") { "UK" } else { "WW" };
    let urls = http
        .get_json(
            &format!("{PLAYER}/streaming-urls/prod?mode=od&application=clic&region={region}&extra=false&thirdParty=false&filename={}", enc(&file)),
            &[],
        )
        .await?;
    let hls = jstr(&urls, &["hls"]).ok_or_else(|| ExtractError::unavailable("S4C: no stream for this programme"))?;
    if region == "UK" {
        if let Err(e) = http.get_text(&hls, &[]).await {
            return Err(match e.code {
                "HTTP_FORBIDDEN" | "GEO_BLOCKED" => ExtractError::new("GEO_BLOCKED", "S4C: this programme plays only in the UK (try --proxy)"),
                _ => e,
            });
        }
    }
    let p = &details["full_prog_details"][0];
    let title = jstr(p, &["programme_title"]).or_else(|| jstr(p, &["series_title"])).unwrap_or_else(|| id.clone());
    let mut m = media(&id, &title, "S4C", url, vec![Format::hls("hls", &hls)]);
    m.description = jstr(p, &["full_billing"]).map(|s| s.trim().to_string());
    m.duration = jnum(p, &["duration"]).map(|d| d * 60.0);
    m.upload_date = jstr(p, &["clic_aired"]).and_then(|d| date(&d));
    m.channel = jstr(p, &["series_title"]);
    m.channel_id = jstr(p, &["series_id"]);
    for s in cfg["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["0"]).filter(|u| u.starts_with("http")) else { continue };
        let lang = jstr(s, &["3"]).unwrap_or_else(|| "en".into());
        m.subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(s, &["1"]) });
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_dates() {
        assert!(matches("https://www.s4c.cymru/clic/programme/893068169"));
        assert!(matches("https://www.s4c.cymru/clic/series/864982911"));
        assert!(captures(SERIES, "https://www.s4c.cymru/clic/programme/893068169").is_none());
        assert!(!matches("https://www.s4c.cymru/clic/"));
        assert_eq!(date("17 July 2024").as_deref(), Some("20240717"));
        assert_eq!(date("1 Jan 2026").as_deref(), Some("20260101"));
    }
}
