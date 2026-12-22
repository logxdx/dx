//! yt-dlp's `--match-filters` language (`duration > 60 & !is_live`, `title ~= (?i)foo`, `like_count >=? 100`,
//! `filesize < 50M`), its dates (`--date`, `--datebefore`, `--dateafter`: `YYYYMMDD`, `now-2weeks`,
//! `today-1day`), its durations (`--wait-for-video 60-600`, `1h30m`), and HTTP dates for `--conditional-get` and
//! `--mtime`/`--remote-time`.

use regex::Regex;
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---- match filters ------------------------------------------------------------------------------------------------

/// One `&`-separated condition, as yt-dlp's `_match_one` reads it.
#[derive(Debug, PartialEq)]
enum Cond {
    /// `key OP value`: (key, negated, op, value, passes when the field is missing).
    Cmp { key: String, neg: bool, op: &'static str, value: String, none_ok: bool },
    /// `key` (true / present) or `!key` (false / missing).
    Unary { key: String, neg: bool },
}

const OPS: [&str; 9] = ["*=", "^=", "$=", "~=", "<=", "<", ">=", ">", "="];
const STRING_OPS: [&str; 4] = ["*=", "^=", "$=", "~="];

/// The parts of a filter, split on `&` (not `\&`).
fn split_parts(f: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = f.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'&') {
            cur.push('&');
            chars.next();
        } else if c == '&' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

fn parse_cond(part: &str) -> Result<Cond, String> {
    let p = part.trim();
    let key_end = p.find(|c: char| !(c.is_ascii_lowercase() || c == '_')).unwrap_or(p.len());
    let key = &p[..key_end];
    if !key.is_empty() && key_end < p.len() {
        let mut rest = p[key_end..].trim_start();
        let mut neg = false;
        if let Some(r) = rest.strip_prefix('!') {
            // `!=`, `!~=`, `!*=` ...: the negated operator.
            if OPS.iter().any(|o| r.trim_start().starts_with(o)) {
                neg = true;
                rest = r.trim_start();
            }
        }
        if let Some(op) = OPS.iter().find(|o| rest.starts_with(**o)) {
            let mut v = rest[op.len()..].trim_start();
            let mut none_ok = false;
            if let Some(x) = v.strip_prefix('?') {
                none_ok = true;
                v = x.trim_start();
            }
            let v = v.trim_end();
            if v.is_empty() {
                return Err(format!("invalid filter part `{part}`"));
            }
            let value = match v.chars().next() {
                Some(q @ ('"' | '\'')) if v.len() >= 2 && v.ends_with(q) => v[1..v.len() - 1].replace(&format!("\\{q}"), &q.to_string()),
                _ => v.to_string(),
            };
            return Ok(Cond::Cmp { key: key.to_string(), neg, op, value, none_ok });
        }
    }
    let (neg, k) = match p.strip_prefix('!') {
        Some(k) => (true, k.trim()),
        None => (false, p),
    };
    if !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        return Ok(Cond::Unary { key: k.to_string(), neg });
    }
    Err(format!("invalid filter part `{part}`"))
}

/// Checks a filter's syntax (for the command line).
pub fn check(filter: &str) -> Result<(), String> {
    if filter.trim() == "-" {
        return Err("--match-filters -: asking interactively isn't supported".into());
    }
    for part in split_parts(filter) {
        if let Cond::Cmp { op: "~=", value, .. } = parse_cond(&part).map_err(|e| format!("--match-filters: {e}"))? {
            Regex::new(&value).map_err(|e| format!("--match-filters: {e}"))?;
        }
    }
    Ok(())
}

/// yt-dlp's `parse_filesize`: `50M` is read as `50MB` (decimal), `50MiB` and `50mB` binary, `1.5GB`...
pub fn parse_filesize(s: &str) -> Option<f64> {
    let s = s.trim();
    let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(s.len());
    let num: f64 = s[..end].replace(',', ".").parse().ok()?;
    let unit = s[end..].trim();
    let mult = match unit {
        "B" | "b" | "bytes" => 1.0,
        "KiB" | "kB" | "kibibytes" => 1024.0,
        "KB" | "Kb" | "kb" | "kilobytes" => 1000.0,
        "MiB" | "mB" | "mebibytes" => 1024f64.powi(2),
        "MB" | "Mb" | "mb" | "megabytes" => 1000f64.powi(2),
        "GiB" | "gB" | "gibibytes" => 1024f64.powi(3),
        "GB" | "Gb" | "gb" | "gigabytes" => 1000f64.powi(3),
        "TiB" | "tB" | "tebibytes" => 1024f64.powi(4),
        "TB" | "Tb" | "tb" | "terabytes" => 1000f64.powi(4),
        "PiB" | "pB" | "pebibytes" => 1024f64.powi(5),
        "PB" | "Pb" | "pb" | "petabytes" => 1000f64.powi(5),
        _ => return None,
    };
    Some(num * mult)
}

/// yt-dlp's `parse_duration` for the forms people type: `90`, `1:30`, `1:02:03.5`, `1h30m`, `2 min`, `45s`.
pub fn parse_duration(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let clock = Regex::new(r"^(?:(?:(?:(\d+):)?(\d+):)?(\d+):)?(\d+)([.:]\d+)?Z?$").ok()?;
    if let Some(c) = clock.captures(s) {
        let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
        let ms = c.get(5).and_then(|m| format!("0.{}", &m.as_str()[1..]).parse::<f64>().ok()).unwrap_or(0.0);
        // With a colon the seconds part may have at most two digits.
        if c.get(3).is_some() && c[4].len() > 2 {
            return None;
        }
        return Some(n(1) * 86400.0 + n(2) * 3600.0 + n(3) * 60.0 + n(4) + ms);
    }
    let units = Regex::new(
        r"(?i)^(?:(\d+)\s*d(?:ays?)?,?\s*)?(?:(\d+)\s*h(?:(?:ou)?rs?)?,?\s*)?(?:(\d+)\s*m(?:in(?:ute)?s?)?,?\s*)?(?:(\d+(?:\.\d+)?)\s*s(?:ec(?:ond)?s?)?\s*)?$",
    )
    .ok()?;
    if let Some(c) = units.captures(s) {
        if (1..=4).all(|i| c.get(i).is_none()) {
            return None;
        }
        let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
        return Some(n(1) * 86400.0 + n(2) * 3600.0 + n(3) * 60.0 + n(4));
    }
    let word = Regex::new(r"(?i)^(?:([0-9.]+)\s*hours?|([0-9.]+)\s*(?:mins?\.?|minutes?))$").ok()?;
    let c = word.captures(s)?;
    let h = c.get(1).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
    let m = c.get(2).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
    Some(h * 3600.0 + m * 60.0)
}

fn eval_cond(c: &Cond, info: &Value) -> Result<bool, String> {
    match c {
        Cond::Unary { key, neg } => {
            let v = info.get(key).unwrap_or(&Value::Null);
            Ok(match (v, neg) {
                (Value::Bool(b), false) => *b,
                (Value::Bool(b), true) => !*b,
                (v, false) => !v.is_null(),
                (v, true) => v.is_null(),
            })
        }
        Cond::Cmp { key, neg, op, value, none_ok } => {
            let actual = info.get(key).unwrap_or(&Value::Null);
            let numeric = match actual {
                Value::Number(_) | Value::Bool(_) => {
                    value.parse::<i64>().ok().map(|i| i as f64).or_else(|| parse_filesize(value)).or_else(|| parse_filesize(&format!("{value}B"))).or_else(|| parse_duration(value))
                }
                _ => None,
            };
            if numeric.is_some() && STRING_OPS.contains(op) {
                return Err(format!("operator {op} only works on text (`{key}`)"));
            }
            if actual.is_null() {
                return Ok(*none_ok);
            }
            let r = match numeric {
                Some(want) => {
                    let have = match actual {
                        Value::Bool(b) => *b as i64 as f64,
                        v => v.as_f64().unwrap_or(0.0),
                    };
                    match *op {
                        "<=" => have <= want,
                        "<" => have < want,
                        ">=" => have >= want,
                        ">" => have > want,
                        _ => have == want,
                    }
                }
                None => {
                    if let Value::Array(items) = actual {
                        // `tags *= music`: the list holds it.
                        let has = items.iter().any(|x| x.as_str().map(|s| s == value).unwrap_or_else(|| x.to_string() == *value));
                        match *op {
                            "*=" => has,
                            _ => false,
                        }
                    } else {
                        let have = match actual {
                            Value::String(s) => s.clone(),
                            v => v.to_string(),
                        };
                        match *op {
                            "*=" => have.contains(value.as_str()),
                            "^=" => have.starts_with(value.as_str()),
                            "$=" => have.ends_with(value.as_str()),
                            "~=" => Regex::new(value).map_err(|e| e.to_string())?.is_match(&have),
                            "<=" => have.as_str() <= value.as_str(),
                            "<" => have.as_str() < value.as_str(),
                            ">=" => have.as_str() >= value.as_str(),
                            ">" => have.as_str() > value.as_str(),
                            _ => have == *value,
                        }
                    }
                }
            };
            Ok(r != *neg)
        }
    }
}

/// Whether `info` passes one filter (all its `&` parts).
pub fn matches(filter: &str, info: &Value) -> Result<bool, String> {
    for part in split_parts(filter) {
        if !eval_cond(&parse_cond(&part)?, info)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// yt-dlp's `match_filter_func`: the video passes when any one of the filters does. None when it passes, else why
/// not (yt-dlp's message).
pub fn rejects(filters: &[String], info: &Value) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    let mut errors = Vec::new();
    for f in filters {
        match matches(f, info) {
            Ok(true) => return None,
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }
    let title = info["title"].as_str().or(info["id"].as_str()).unwrap_or("video");
    Some(match errors.first() {
        Some(e) => format!("{title} does not pass filter ({e})"),
        None => format!("{title} does not pass filter ({}), skipping ..", filters.join(") | (")),
    })
}

// ---- dates --------------------------------------------------------------------------------------------------------

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The civil date of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// yt-dlp's `date_from_str`, to the day (UTC): `YYYYMMDD`, `now`, `today`, `yesterday`, and any of them followed by
/// `+N` or `-N` and a unit (`second` ... `year`, plural allowed): `now-2weeks`, `today-1day`, `20240101+1month`.
pub fn parse_date(s: &str) -> Result<String, String> {
    parse_date_at(s, now_secs())
}

fn parse_date_at(s: &str, now: i64) -> Result<String, String> {
    let bad = || format!("bad date `{s}`: use YYYYMMDD or now/today/yesterday[+-N(day|week|month|year)s]");
    let s = s.trim().to_ascii_lowercase();
    let re = Regex::new(r"^(.+?)([+-])(\d+)(microsecond|second|minute|hour|day|week|month|year)s?$").expect("valid regex");
    // A point in time as (days since 1970, seconds into the day).
    let (days, secs) = if let Some(c) = re.captures(&s) {
        let start = parse_date_at(&c[1], now)?;
        let base = days_from_civil(start[..4].parse().map_err(|_| bad())?, start[4..6].parse().map_err(|_| bad())?, start[6..].parse().map_err(|_| bad())?);
        let base_secs = if matches!(&c[1], "now") { now.rem_euclid(86400) } else { 0 };
        let n: i64 = c[3].parse().map_err(|_| bad())?;
        let n = if &c[2] == "-" { -n } else { n };
        match &c[4] {
            "month" | "year" => {
                let (y, m, d) = civil_from_days(base);
                let months = y * 12 + (m as i64 - 1) + if &c[4] == "year" { n * 12 } else { n };
                let (ny, nm) = (months.div_euclid(12), (months.rem_euclid(12) + 1) as u32);
                (days_from_civil(ny, nm, d.min(days_in_month(ny, nm))), base_secs)
            }
            unit => {
                let mult = match unit {
                    "microsecond" => 0,
                    "second" => 1,
                    "minute" => 60,
                    "hour" => 3600,
                    "day" => 86400,
                    _ => 7 * 86400,
                };
                let t = base * 86400 + base_secs + n * mult;
                (t.div_euclid(86400), t.rem_euclid(86400))
            }
        }
    } else {
        match s.as_str() {
            "now" | "today" => (now.div_euclid(86400), 0),
            "yesterday" => (now.div_euclid(86400) - 1, 0),
            d if d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()) => {
                let (y, m, dd): (i64, u32, u32) = (d[..4].parse().map_err(|_| bad())?, d[4..6].parse().map_err(|_| bad())?, d[6..].parse().map_err(|_| bad())?);
                if !(1..=12).contains(&m) || dd == 0 || dd > days_in_month(y, m) {
                    return Err(bad());
                }
                (days_from_civil(y, m, dd), 0)
            }
            _ => return Err(bad()),
        }
    };
    let _ = secs;
    let (y, m, d) = civil_from_days(days);
    Ok(format!("{y:04}{m:02}{d:02}"))
}

/// `--wait-for-video MIN[-MAX]`: seconds (any yt-dlp duration).
pub fn parse_wait(s: &str) -> Result<(u64, Option<u64>), String> {
    let bad = || format!("--wait-for-video takes MIN[-MAX] seconds, got `{s}`");
    let (a, b) = match s.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let min = parse_duration(a).ok_or_else(bad)? as u64;
    let max = match b {
        Some(b) => Some(parse_duration(b).ok_or_else(bad)? as u64),
        None => None,
    };
    if max.is_some_and(|m| m < min) {
        return Err(bad());
    }
    Ok((min, max))
}

// ---- HTTP dates ---------------------------------------------------------------------------------------------------

const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// An IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`) for `If-Modified-Since`.
pub fn http_date(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{}, {d:02} {} {y:04} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[days.rem_euclid(7) as usize],
        MONTHS[(m - 1) as usize],
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Reads the three HTTP date forms (IMF-fixdate, RFC 850, asctime) of a `Last-Modified`.
pub fn parse_http_date(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    let month = |m: &str| MONTHS.iter().position(|x| x.eq_ignore_ascii_case(m)).map(|i| i as u32 + 1);
    let hms = |t: &str| -> Option<i64> {
        let mut p = t.split(':').map(|x| x.parse::<i64>().ok());
        Some(p.next()?? * 3600 + p.next()?? * 60 + p.next()??)
    };
    let parts: Vec<&str> = s.split_whitespace().collect();
    let (y, m, d, t) = if parts.len() == 6 && parts[0].ends_with(',') {
        // Sun, 06 Nov 1994 08:49:37 GMT
        (parts[3].parse::<i64>().ok()?, month(parts[2])?, parts[1].parse::<u32>().ok()?, hms(parts[4])?)
    } else if parts.len() == 4 && parts[0].ends_with(',') {
        // Sunday, 06-Nov-94 08:49:37 GMT
        let dp: Vec<&str> = parts[1].split('-').collect();
        let yy: i64 = dp.get(2)?.parse().ok()?;
        (if yy < 70 { 2000 + yy } else if yy < 100 { 1900 + yy } else { yy }, month(dp.get(1)?)?, dp.first()?.parse().ok()?, hms(parts[2])?)
    } else if parts.len() == 5 {
        // Sun Nov  6 08:49:37 1994
        (parts[4].parse().ok()?, month(parts[1])?, parts[2].parse().ok()?, hms(parts[3])?)
    } else {
        return None;
    };
    let secs = days_from_civil(y, m, d) * 86400 + t;
    (secs >= 0).then(|| UNIX_EPOCH + Duration::from_secs(secs as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn match_filters_like_yt_dlp() {
        let v = json!({"title": "Foo Bar", "duration": 120, "is_live": false, "like_count": 150, "filesize_approx": 40_000_000u64,
            "upload_date": "20240105", "tags": ["music", "live"], "uploader": "Chan"});
        assert!(matches("duration > 60 & !is_live", &v).unwrap());
        assert!(!matches("duration > 600", &v).unwrap());
        assert!(matches("title ~= (?i)foo", &v).unwrap());
        assert!(!matches("title ~= foo", &v).unwrap());
        assert!(matches("like_count >=? 100", &v).unwrap());
        assert!(matches("view_count >=? 100", &v).unwrap(), "? passes a missing field");
        assert!(!matches("view_count >= 100", &v).unwrap());
        assert!(matches("filesize_approx < 50M", &v).unwrap());
        assert!(!matches("filesize_approx < 30MiB", &v).unwrap());
        assert!(matches("!view_count & uploader", &v).unwrap());
        assert!(matches("uploader != 'Other one'", &v).unwrap());
        assert!(matches("uploader!=Other", &v).unwrap());
        assert!(matches("upload_date >= 20240101 & upload_date < 20240201", &v).unwrap());
        assert!(matches("tags *= music", &v).unwrap());
        assert!(matches("title !~= bar", &v).unwrap());
        assert!(matches("duration < 2:01", &v).unwrap());
        assert!(matches(r"title = Foo Bar", &v).unwrap());
        // Several filters: any one passing is enough.
        assert!(rejects(&["duration > 600".into(), "like_count > 100".into()], &v).is_none());
        assert!(rejects(&["duration > 600".into()], &v).unwrap().contains("does not pass filter"));
        assert!(check("duration >").is_err());
        assert!(check("title ~= (").is_err());
        assert!(check("title = a \\& b & is_live").is_ok());
        assert!(matches("title = Foo \\& Bar", &json!({"title": "Foo & Bar"})).unwrap());
    }

    #[test]
    fn sizes_and_durations() {
        assert_eq!(parse_filesize("50MB"), Some(50e6));
        assert_eq!(parse_filesize("1.5GiB"), Some(1.5 * 1024f64.powi(3)));
        assert_eq!(parse_filesize("50M"), None);
        assert_eq!(parse_duration("1:30"), Some(90.0));
        assert_eq!(parse_duration("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration("1h30m"), Some(5400.0));
        assert_eq!(parse_duration("2 min"), Some(120.0));
        assert_eq!(parse_duration("45"), Some(45.0));
        assert_eq!(parse_wait("60-600").unwrap(), (60, Some(600)));
        assert_eq!(parse_wait("5m").unwrap(), (300, None));
        assert!(parse_wait("600-60").is_err());
    }

    #[test]
    fn dates() {
        // 2024-03-31 12:00 UTC
        let now = days_from_civil(2024, 3, 31) * 86400 + 12 * 3600;
        assert_eq!(parse_date_at("20240105", now).unwrap(), "20240105");
        assert_eq!(parse_date_at("today", now).unwrap(), "20240331");
        assert_eq!(parse_date_at("yesterday", now).unwrap(), "20240330");
        assert_eq!(parse_date_at("now-2weeks", now).unwrap(), "20240317");
        assert_eq!(parse_date_at("today-1day", now).unwrap(), "20240330");
        assert_eq!(parse_date_at("today-1month", now).unwrap(), "20240229");
        assert_eq!(parse_date_at("20230101+1year", now).unwrap(), "20240101");
        assert_eq!(parse_date_at("now-13hours", now).unwrap(), "20240330");
        assert!(parse_date_at("20241301", now).is_err());
        assert!(parse_date_at("soon", now).is_err());
        assert_eq!(civil_from_days(days_from_civil(1999, 12, 31)), (1999, 12, 31));
    }

    #[test]
    fn http_dates_round_trip() {
        let t = UNIX_EPOCH + Duration::from_secs(784111777);
        assert_eq!(http_date(t), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(t));
        assert_eq!(parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(t));
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(t));
        assert_eq!(parse_http_date("garbage"), None);
    }
}
