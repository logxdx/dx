//! The pure decisions of the URL download driver: how to read a probe answer, what a resume answer means,
//! retry timing and pacing. No IO, no clock, no randomness (the caller passes the jitter).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use super::machine::Event;

/// The response headers the driver cares about, already read as text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub accept_ranges: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_disposition: Option<String>,
    pub retry_after: Option<String>,
}

/// What the `Range: bytes=0-0` probe taught us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    pub size: Option<u64>,
    /// A strong ETag, else Last-Modified. `None` when the server sends neither: a resume then has no `If-Range`.
    pub validator: Option<String>,
    /// A resume can ask for the rest of the file: the probe got a 206 with a known total, or a 200 that says
    /// `Accept-Ranges: bytes` with a length and a validator. A 206 with no validator resumes with a plain `Range`,
    /// held to that total and to slices of the bytes on disk (`bare_resume_holds`, `Downloads::recheck_bare`).
    pub resumable: bool,
    /// The 0-0 probe itself returned 206 (needed for segments).
    pub probe_was_206: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeVerdict {
    Ok(ProbeInfo),
    /// 401: the link needs a sign in.
    Auth,
    /// 403: the site refused the link. Whether that is a sign in depends on the link (user name and password).
    Refused,
    /// Any other failing status.
    Status(u16),
    Html,
    /// An HLS or DASH playlist: a video to save as a stream, not a text file.
    Stream,
}

/// A strong ETag wins; a weak one (`W/"..."`) is not a byte-exact validator, so Last-Modified is used instead.
pub fn pick_validator(etag: Option<&str>, last_modified: Option<&str>) -> Option<String> {
    if let Some(e) = etag.map(str::trim) {
        if !e.is_empty() && !e.starts_with("W/") && !e.starts_with("w/") {
            return Some(e.to_string());
        }
    }
    last_modified.map(str::trim).filter(|l| !l.is_empty()).map(str::to_string)
}

/// `bytes 0-0/12345` gives `(Some(0), Some(0), Some(12345))`; `bytes */12345` gives `(None, None, Some(12345))`;
/// `bytes 5-9/*` gives total `None`.
pub fn parse_content_range(v: &str) -> Option<(Option<u64>, Option<u64>, Option<u64>)> {
    let v = v.trim();
    let rest = v.strip_prefix("bytes").or_else(|| v.strip_prefix("Bytes"))?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let total = total.trim();
    let total = if total == "*" { None } else { Some(total.parse::<u64>().ok()?) };
    let range = range.trim();
    if range == "*" {
        return Some((None, None, total));
    }
    let (a, b) = range.split_once('-')?;
    Some((Some(a.trim().parse().ok()?), Some(b.trim().parse().ok()?), total))
}

/// True when a 206 that was not asked for still carries the whole file, so it can be read like a 200
/// (issue #168). `Content-Range` must be `bytes 0-E/T` with `E + 1 == T`, or `bytes 0-E/*` with
/// `Content-Length == E + 1`. Any other 206 is a broken server.
pub fn is_whole_body_206(content_range: Option<&str>, content_length: Option<u64>) -> bool {
    match content_range.and_then(parse_content_range) {
        Some((Some(0), Some(e), Some(t))) => e.checked_add(1) == Some(t),
        Some((Some(0), Some(e), None)) => content_length.map(|l| e.checked_add(1) == Some(l)).unwrap_or(false),
        _ => false,
    }
}

/// Last path segment has a short extension that is not a web page one.
pub fn url_looks_like_file(url: &str) -> bool {
    let Some(name) = super::content_disposition::filename_from_url(url) else {
        return false;
    };
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || ext.is_empty() || ext.len() > 5 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    !matches!(
        ext.to_ascii_lowercase().as_str(),
        "html" | "htm" | "xhtml" | "php" | "asp" | "aspx" | "jsp" | "cgi"
    )
}

/// A web page: HTML or XHTML. Never the file, whatever the link looks like (an HTML file download is rare).
pub fn is_page(content_type: Option<&str>) -> bool {
    content_type
        .map(|c| {
            let c = c.trim().to_ascii_lowercase();
            c.starts_with("text/html") || c.starts_with("application/xhtml")
        })
        .unwrap_or(false)
}

/// An answer that does not look like file bytes: a page, any text, JSON (an API's `{"error": ...}`), XML (an S3 or
/// CDN error), or no type at all. Only used on an answer to a resume, where the probe already said what the file is: a host whose link ran
/// out answers with one of these, often as 200 and often with no length or validator.
pub fn not_a_file(content_type: Option<&str>) -> bool {
    let Some(c) = content_type else {
        return true;
    };
    let main = c.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    main.is_empty()
        || is_page(Some(main.as_str()))
        || main.starts_with("text/")
        || main == "application/json"
        || main.ends_with("+json")
        || main == "application/xml"
        || main.ends_with("+xml")
}

/// An HLS or DASH playlist, by its type or by the end of the link's path.
fn is_playlist(content_type: Option<&str>, url: &str) -> bool {
    let ct = content_type.map(|c| c.split(';').next().unwrap_or("").trim().to_ascii_lowercase()).unwrap_or_default();
    if matches!(ct.as_str(), "application/vnd.apple.mpegurl" | "application/x-mpegurl" | "audio/mpegurl" | "audio/x-mpegurl" | "application/dash+xml") {
        return true;
    }
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".mpd")
}

/// Reads the answer to the `Range: bytes=0-0` probe.
pub fn classify_probe(status: u16, h: &Headers, url: &str) -> ProbeVerdict {
    match status {
        200 | 206 => {
            // A web page is never the file, whatever the URL looks like (an HTML file download is rare).
            if is_page(h.content_type.as_deref()) {
                return ProbeVerdict::Html;
            }
            if is_playlist(h.content_type.as_deref(), url) {
                return ProbeVerdict::Stream;
            }
            let validator = pick_validator(h.etag.as_deref(), h.last_modified.as_deref());
            if status == 206 {
                let size = h
                    .content_range
                    .as_deref()
                    .and_then(parse_content_range)
                    .and_then(|(_, _, total)| total);
                // The 206 itself proves the server sends ranges, and its total is what every later range is held to.
                // With no ETag or date there is no `If-Range`: the driver asks the link itself before each resume
                // (`recheck_bare`) and holds each 206 to this total (`bare_resume_holds`). A total of `*` gives
                // nothing to hold it to, so that link can't resume.
                ProbeVerdict::Ok(ProbeInfo {
                    size,
                    resumable: size.is_some(),
                    validator,
                    probe_was_206: true,
                })
            } else {
                let accepts = h
                    .accept_ranges
                    .as_deref()
                    .map(|a| a.to_ascii_lowercase().contains("bytes"))
                    .unwrap_or(false);
                ProbeVerdict::Ok(ProbeInfo {
                    size: h.content_length,
                    resumable: accepts && validator.is_some() && h.content_length.is_some(),
                    validator,
                    probe_was_206: false,
                })
            }
        }
        // An empty file answers a range request with 416 and `bytes */0`.
        416 => match h.content_range.as_deref().and_then(parse_content_range) {
            Some((_, _, Some(0))) => ProbeVerdict::Ok(ProbeInfo {
                size: Some(0),
                validator: None,
                resumable: false,
                probe_was_206: false,
            }),
            _ => ProbeVerdict::Status(416),
        },
        401 => ProbeVerdict::Auth,
        403 => ProbeVerdict::Refused,
        other => ProbeVerdict::Status(other),
    }
}

/// What the response to a download request means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Write the body at `offset`. `total` is the full size when the response tells it.
    Body { offset: u64, total: Option<u64> },
    /// The machine event to feed, and whether the driver should keep going afterwards.
    Event(Event),
    /// Retry after this many seconds, if the server said so.
    Retry { retry_after: Option<Duration> },
    /// 401 or 403: the driver counts these (three 403 in a row, or one 401 or 410, need a new link).
    Denied { status: u16 },
}

/// Judges the response to a GET. `held` is the number of bytes already in the part file and `total` the size we
/// stored. `ranged` is true when the request carried `Range` and `If-Range`.
pub fn judge_response(status: u16, h: &Headers, held: u64, total: Option<u64>, ranged: bool) -> Reply {
    match status {
        206 if ranged => match h.content_range.as_deref().and_then(parse_content_range) {
            Some((Some(start), _, got_total)) => {
                let same_total = match (total, got_total) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if start == held && same_total {
                    Reply::Body { offset: start, total: got_total.or(total) }
                } else {
                    Reply::Event(Event::ValidatorChanged)
                }
            }
            _ => Reply::Event(Event::ValidatorChanged),
        },
        // A 206 we did not ask for is a broken server, unless it is the whole file (issue #168): then it is read
        // like a 200.
        206 => {
            let cr = h.content_range.as_deref();
            if is_whole_body_206(cr, h.content_length) {
                let total = cr.and_then(parse_content_range).and_then(|(_, _, t)| t).or(h.content_length);
                Reply::Body { offset: 0, total }
            } else {
                Reply::Event(Event::ValidatorChanged)
            }
        }
        // 200 on a ranged request: the If-Range validator no longer matches, or ranges are ignored.
        200 if ranged => Reply::Event(Event::Got200OnResume),
        200 => Reply::Body { offset: 0, total: h.content_length },
        416 => {
            let len = h.content_range.as_deref().and_then(parse_content_range).and_then(|(_, _, t)| t);
            let held_equals_total = len == Some(held) && total.map(|t| t == held).unwrap_or(true);
            Reply::Event(Event::Got416 { held_equals_total })
        }
        401 | 403 => Reply::Denied { status },
        410 => Reply::Event(Event::Auth),
        408 | 429 | 500 | 502 | 503 | 504 => Reply::Retry { retry_after: parse_retry_after(h.retry_after.as_deref()) },
        _ => Reply::Event(Event::HttpFatal),
    }
}

/// Judges the response to a GET against what the probe taught us (`total` and `validator` as stored).
/// A page instead of the file is `NotAFile`; a fresh 200 whose length or validator differs from the probe is a
/// changed file. A header the GET does not send cannot be compared and is let through.
///
/// A 200 to a resume empties the part file and starts over, so it is taken only when it can still be the same file:
/// a length or validator that differs from the stored one is a changed file instead, and the bytes held stay until
/// the user picks Start over. The driver asks `resume_met_a_page` first, which sends every such 200 that does not
/// carry another validator to a new link instead. A server that ignores `Range` and sends the same file again still starts over.
pub fn judge_get(
    status: u16,
    h: &Headers,
    held: u64,
    total: Option<u64>,
    validator: Option<&str>,
    ranged: bool,
) -> Reply {
    let reply = judge_response(status, h, held, total, ranged);
    // Writing from 0 over bytes already held needs proof that it is the same file; with nothing held, only a header
    // that disagrees stops it.
    let same_file = || if held > 0 { proves_same_file(h, total, validator) } else { may_be_same_file(h, total, validator) };
    let offset = match &reply {
        Reply::Body { offset, .. } => *offset,
        Reply::Event(Event::Got200OnResume) if !same_file() => return Reply::Event(Event::ValidatorChanged),
        _ => return reply,
    };
    if is_page(h.content_type.as_deref()) {
        return Reply::Event(Event::NotAFile);
    }
    if offset == 0 && !same_file() {
        return Reply::Event(Event::ValidatorChanged);
    }
    reply
}

/// A whole-file answer still matches the stored size and validator. A header the answer does not send, or a value
/// never stored, cannot be compared and counts as a match.
fn may_be_same_file(h: &Headers, total: Option<u64>, validator: Option<&str>) -> bool {
    if let (Some(a), Some(b)) = (total, h.content_length) {
        if a != b {
            return false;
        }
    }
    validator.is_none_or(|v| validator_matches(h, v) != Some(false))
}

/// A whole-file answer proves it is the stored file: every value stored is sent back and equal. Starting over
/// empties the part file, so a missing header is no proof (an expired link's chunked JSON or plain text error has no
/// length and no ETag), and a record with nothing stored to compare has no proof either.
fn proves_same_file(h: &Headers, total: Option<u64>, validator: Option<&str>) -> bool {
    if total.is_none() && validator.is_none() {
        return false;
    }
    if total.is_some() && h.content_length != total {
        return false;
    }
    validator.is_none_or(|v| validator_matches(h, v) == Some(true))
}

/// A stored validator is a strong ETag or a date (`pick_validator`). A quoted one is an ETag and is compared with the
/// answer's ETag (a weak `W/` mark is dropped, since a CDN in front of the server adds it to the same tag). An
/// unquoted one may be a date in any form a server writes (`GMT`, `+0000`, `-0000`, `UTC`) or an ETag sent without
/// quotes, and the text alone can't always tell which, so it matches when it equals either header. It differs only
/// when the answer sends the header of the kind it looks like and that header is another value: a date that is not
/// in the answer's `Last-Modified`, or a bare tag that is not its ETag. Reading an odd date as a tag would compare it
/// with a weak ETag and call the same file changed for good. None when the answer sends nothing to compare with.
pub(crate) fn validator_matches(h: &Headers, stored: &str) -> Option<bool> {
    let stored = stored.trim();
    let etag = h
        .etag
        .as_deref()
        .map(|e| {
            let e = e.trim();
            e.strip_prefix("W/").or_else(|| e.strip_prefix("w/")).unwrap_or(e)
        })
        .filter(|e| !e.is_empty());
    let last_modified = h.last_modified.as_deref().map(str::trim).filter(|d| !d.is_empty());
    let quoted = stored.starts_with('"') || stored.starts_with("W/") || stored.starts_with("w/");
    if quoted {
        return etag.map(|e| e == stored);
    }
    if etag == Some(stored) || last_modified == Some(stored) {
        return Some(true);
    }
    // Not equal to anything sent: another value only when the answer sends the header of the kind it looks like.
    let other_kind_sent = if looks_like_date(stored) { last_modified.is_some() } else { etag.is_some() };
    other_kind_sent.then_some(false)
}

/// Text that reads as a date rather than a tag: an HTTP date in any of its forms, or anything with a space and a
/// clock time (`08:49:37`), which a server's own date format always has and an ETag never does.
fn looks_like_date(s: &str) -> bool {
    is_http_date(s)
        || (s.contains(' ')
            && s.split_whitespace().any(|t| {
                let p: Vec<&str> = t.split(':').collect();
                p.len() == 3 && p.iter().all(|n| (1..=2).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
            }))
}

/// An HTTP date in any of the three forms a server may send: `Sun, 06 Nov 1994 08:49:37 GMT` (the usual one),
/// `Sunday, 06-Nov-94 08:49:37 GMT` (RFC 850) and `Sun Nov  6 08:49:37 1994` (asctime). Only the shape is checked:
/// telling a date from an ETag needs no calendar.
fn is_http_date(s: &str) -> bool {
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let lower = s.to_ascii_lowercase();
    let t: Vec<&str> = lower.split_whitespace().collect();
    let num = |x: &str, min: usize, max: usize| (min..=max).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit());
    let day = |x: &str| x.len() >= 3 && x.bytes().all(|b| b.is_ascii_alphabetic()) && DAYS.contains(&&x[..3]);
    let month = |x: &str| MONTHS.contains(&x);
    let time = |x: &str| {
        let p: Vec<&str> = x.split(':').collect();
        p.len() == 3 && p.iter().all(|n| num(n, 2, 2))
    };
    match t[..] {
        [d, dd, mon, yyyy, hms, "gmt"] => {
            d.strip_suffix(',').is_some_and(day) && num(dd, 1, 2) && month(mon) && num(yyyy, 4, 4) && time(hms)
        }
        [d, dmy, hms, "gmt"] => {
            let p: Vec<&str> = dmy.split('-').collect();
            d.strip_suffix(',').is_some_and(day)
                && p.len() == 3
                && num(p[0], 1, 2)
                && month(p[1])
                && num(p[2], 2, 4)
                && time(hms)
        }
        [d, mon, dd, hms, yyyy] => day(d) && month(mon) && num(dd, 1, 2) && time(hms) && num(yyyy, 4, 4),
        _ => false,
    }
}

/// A ranged request that holds bytes from `start` got something that is not the file. A page always counts. Text or
/// JSON (and, on a 200, no type at all) counts unless the answer is plainly the file: a 200 that proves it is the
/// stored file (a server that ignores `Range`), or a 206 whose `Content-Range` starts where we asked (a `.txt` or
/// `.csv` file is text too).
pub fn resume_met_a_page(status: u16, h: &Headers, start: u64, total: Option<u64>, validator: Option<&str>) -> bool {
    let ct = h.content_type.as_deref();
    let starts_at = || matches!(h.content_range.as_deref().and_then(parse_content_range), Some((Some(a), _, _)) if a == start);
    match status {
        // Starting over empties the part file and a changed file's only way on deletes it, so a 200 that can't prove
        // it is the stored file is taken for a link that ran out (a new link can still prove the file), unless it
        // looks like file bytes and sends a validator that is plainly another one: that is a changed file.
        200 => {
            let other_validator = validator.is_some_and(|v| validator_matches(h, v) == Some(false));
            is_page(ct) || (!proves_same_file(h, total, validator) && (not_a_file(ct) || !other_validator))
        }
        // A 206 with no type at all is left to the range checks, which keep the bytes when it does not fit.
        206 => is_page(ct) || (ct.is_some() && not_a_file(ct) && !starts_at()),
        _ => false,
    }
}

/// A record with no validator has no `If-Range` to say "still the same file", so the 206 to its plain `Range` must
/// carry the size the record holds: a `Content-Range` total that is missing or different means another file.
pub fn bare_resume_holds(h: &Headers, total: Option<u64>) -> bool {
    matches!(
        (total, h.content_range.as_deref().and_then(parse_content_range)),
        (Some(t), Some((_, _, Some(got)))) if t == got
    )
}

/// True when writing `len` more bytes at `pos` would pass the declared `total`.
pub fn overruns(pos: u64, len: u64, total: Option<u64>) -> bool {
    total.map(|t| pos.saturating_add(len) > t).unwrap_or(false)
}

/// Free and total bytes of the volume a download is written to (`driver::space_at`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

/// The least free space a download leaves behind: 200 MB. Only a floor, so the engine never fills the phone to
/// the last byte. The storage reserve (500 MiB to 1 GiB) belongs to the storage guard (StorageGuard.kt), which pauses
/// every download under it and resumes them 200 MiB above it; checking that reserve here too would refuse resumes
/// the guard allows and flap against its hysteresis. The app keeps the full reserve when it admits a NEW download
/// (utils/admission.ts). See handbook/engine-boundary.md, "Free space and admission".
pub const RESERVE_BYTES: u64 = 200 * 1024 * 1024;

/// Does the rest of the file fit with the 200 MB floor left over? `free` of `None` (unknown) says yes.
/// With an unknown `size` only the floor is checked. Only for writes already under way (the size becoming known,
/// preallocating, flushing an unknown size): starting again after a pause goes through [`resume_fits_space`].
pub fn fits(size: Option<u64>, held: u64, free: Option<u64>) -> bool {
    let Some(free) = free else {
        return true;
    };
    let need = size.map(|s| s.saturating_sub(held)).unwrap_or(0);
    need <= free.saturating_sub(RESERVE_BYTES) && (size.is_some() || free >= RESERVE_BYTES)
}

/// Resume admission for a paused download or torrent (`storage_guard::resume_fits`): what is still to write (`size`
/// less `held`; an unknown size counts as nothing), plus `others`, what the other transfers on the same volume will
/// still write on their own, must leave the storage guard's reserve free on `space`, the volume it writes to, with
/// the guard's hysteresis while the guard's `storage_full` tag holds. Unknown free space lets it go, like [`fits`].
/// See handbook/engine-boundary.md, "Free space and admission".
pub fn resume_fits_space(size: Option<u64>, held: u64, others: u64, space: Option<Space>, guard_blocked: bool) -> bool {
    let Some(s) = space else {
        return true;
    };
    let need = size.map(|z| z.saturating_sub(held)).unwrap_or(0).saturating_add(others);
    crate::storage_guard::resume_fits(need, s.free, s.total, guard_blocked)
}

/// What a resume did: `held` is true when the resume admission kept the transfer stopped as Storage full for room, so
/// the app can say why it didn't start, and `for_others` when the transfer alone would have fit: the room is taken by
/// the other transfers writing on its volume, so pausing one of them makes room as well as freeing space does
/// (`{ok: true, held: true, for_others: true}` on the boundary, `forOthers` in JS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct Admitted {
    pub held: bool,
    pub for_others: bool,
}

impl Admitted {
    /// Let go: nothing held.
    pub const GO: Admitted = Admitted { held: false, for_others: false };
}

/// The resume admission's answer: [`resume_fits_space`], and when that says no, whether the transfer would have fit
/// without `others`.
pub fn resume_room(size: Option<u64>, held: u64, others: u64, space: Option<Space>, guard_blocked: bool) -> Admitted {
    if resume_fits_space(size, held, others, space, guard_blocked) {
        return Admitted::GO;
    }
    Admitted { held: true, for_others: others > 0 && resume_fits_space(size, held, 0, space, guard_blocked) }
}

fn v4_is_local(a: Ipv4Addr) -> bool {
    let o = a.octets();
    a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_unspecified()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
}

fn v6_is_local(a: Ipv6Addr) -> bool {
    if let Some(v4) = a.to_ipv4_mapped() {
        return v4_is_local(v4);
    }
    let seg = a.segments();
    a.is_loopback()
        || a.is_unspecified()
        || (seg[0] & 0xffc0) == 0xfe80
        || (seg[0] & 0xfe00) == 0xfc00
}

/// Loopback, private (RFC 1918), link-local, CGNAT, unique-local, `localhost` and `*.local`.
/// `host` may be a bracketed IPv6 literal.
pub fn is_local_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    let lower = h.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local") {
        return true;
    }
    match lower.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => v4_is_local(a),
        Ok(IpAddr::V6(a)) => v6_is_local(a),
        Err(_) => false,
    }
}

/// A redirect may not lead onto the local network, unless the link the user typed was already there.
pub fn redirect_host_allowed(original_host: &str, target_host: &str) -> bool {
    !is_lan_host(target_host) || is_lan_host(original_host)
}

/// A host on the local network: an IP literal that `is_local_ip` says is local, or a name that
/// `looks_like_lan_name`. The redirect policy and the resolver both ask this, so they agree.
pub fn is_lan_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    match h.parse::<IpAddr>() {
        Ok(ip) => is_local_ip(ip),
        Err(_) => looks_like_lan_name(h),
    }
}

/// A host a server nobody typed may not be: a literal address `is_non_public_ip` refuses, or a name that looks like a
/// device at home. `host` may be a bracketed IPv6 literal.
pub fn is_non_public_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    match h.parse::<IpAddr>() {
        Ok(ip) => is_non_public_ip(ip),
        // `127.1`, `0x7f.1` and `2130706433` are not addresses to Rust but the URL parser turns them into one, and an
        // address never goes through the name resolver. A name whose last part is a number is never a real server.
        Err(_) => looks_like_lan_name(h) || h.rsplit('.').next().is_some_and(is_numeric_label),
    }
}

fn is_numeric_label(label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    match l.strip_prefix("0x") {
        Some(hex) => hex.is_empty() || hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()),
    }
}

/// Which local addresses a download's connections may use. Chosen from the download's own typed
/// host, never from a list shared between downloads.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LanScope {
    /// A public link: no redirect target and no resolved address may be on the local network.
    Public,
    /// The typed host is itself local: local to local is fine.
    LanOrigin,
    /// The user allowed this typed host: only it, and only the pinned addresses, may be local.
    Allow { host: String, pinned: Vec<IpAddr> },
}

impl LanScope {
    /// `pinned` are the addresses the host had when the user allowed it (text form; bad entries are ignored).
    pub fn for_host(typed_host: &str, allow_lan: bool, pinned: &[String]) -> LanScope {
        if is_lan_host(typed_host) {
            return LanScope::LanOrigin;
        }
        if allow_lan {
            let mut ips: Vec<IpAddr> = pinned.iter().filter_map(|p| p.parse().ok()).collect();
            ips.sort();
            ips.dedup();
            return LanScope::Allow { host: typed_host.trim_end_matches('.').to_ascii_lowercase(), pinned: ips };
        }
        LanScope::Public
    }

    /// May a redirect lead to this host?
    pub fn redirect_allowed(&self, target_host: &str) -> bool {
        if !is_lan_host(target_host) {
            return true;
        }
        match self {
            LanScope::Public => false,
            LanScope::LanOrigin => true,
            LanScope::Allow { host, .. } => {
                host.eq_ignore_ascii_case(target_host.trim().trim_end_matches('.'))
            }
        }
    }

    /// The resolved addresses of `name` that a connection may use.
    pub fn keep(&self, name: &str, addrs: &[IpAddr]) -> Vec<IpAddr> {
        match self {
            LanScope::Public => keep_resolved(false, addrs),
            LanScope::LanOrigin => addrs.to_vec(),
            LanScope::Allow { host, pinned } => {
                let same = host.eq_ignore_ascii_case(name.trim_end_matches('.'));
                addrs.iter().copied().filter(|a| !is_local_ip(*a) || (same && pinned.contains(a))).collect()
            }
        }
    }
}

/// `Retry-After` in seconds. The HTTP-date form is not parsed; the normal backoff covers it.
pub fn parse_retry_after(v: Option<&str>) -> Option<Duration> {
    let secs: u64 = v?.trim().parse().ok()?;
    Some(Duration::from_secs(secs.min(600)))
}

static RETRY_WAIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// aria2's `--retry-wait`: a fixed wait between tries instead of the exponential backoff, for every download in this
/// process. A server's longer `Retry-After` still wins.
pub fn set_retry_wait(wait: Duration) {
    RETRY_WAIT_MS.store(wait.as_millis().min(u64::MAX as u128 - 1) as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Exponential backoff: 1 s, 2 s, 4 s ... capped at 60 s, plus up to 25 % jitter (`jitter` is 0.0 to 1.0).
/// A longer `Retry-After` replaces the computed wait. [`set_retry_wait`] replaces the backoff with a fixed wait.
pub fn backoff_delay(attempt: u32, retry_after: Option<Duration>, jitter: f64) -> Duration {
    let fixed = RETRY_WAIT_MS.load(std::sync::atomic::Ordering::Relaxed);
    if fixed != u64::MAX {
        let w = Duration::from_millis(fixed);
        return match retry_after {
            Some(r) if r > w => r,
            _ => w,
        };
    }
    let base_ms = 1000u64.saturating_mul(1u64 << attempt.min(6)).min(60_000);
    let jitter = jitter.clamp(0.0, 1.0);
    let with_jitter = base_ms + (base_ms as f64 * 0.25 * jitter) as u64;
    let computed = Duration::from_millis(with_jitter);
    match retry_after {
        Some(r) if r > computed => r,
        _ => computed,
    }
}

/// How much idle time a download may bank, so a pause in the body does not turn into a catch-up burst.
const PACE_BURST: Duration = Duration::from_millis(250);

/// The per-download speed limit: a schedule of when each byte may have arrived. Every chunk (from any part, on any
/// network) books the time its bytes take at the limit and sleeps until that slot ends, so parts queue behind each
/// other instead of all waking together. The schedule starts over when the limit changes: bytes sent before the
/// limit was set are not a debt to pay off, which used to freeze the transfer and then release it in bursts.
#[derive(Default)]
pub struct Pacer {
    next: Option<Instant>,
    limit_bps: u64,
}

impl Pacer {
    /// Books `bytes` at `limit_bps` and returns how long the caller sleeps. Zero limit = no wait.
    pub fn reserve(&mut self, now: Instant, bytes: u64, limit_bps: u64) -> Duration {
        if limit_bps != self.limit_bps {
            self.limit_bps = limit_bps;
            self.next = None;
        }
        if limit_bps == 0 {
            return Duration::ZERO;
        }
        let floor = now.checked_sub(PACE_BURST).unwrap_or(now);
        let start = self.next.map_or(floor, |n| n.max(floor));
        let done = start + Duration::from_secs_f64(bytes as f64 / limit_bps as f64);
        self.next = Some(done);
        done.saturating_duration_since(now)
    }
}

// ---- slots ----

/// Is there room for one more working download? `max` is `NativeConfig.max_active_downloads`; 0 = no limit.
pub fn slot_free(active: usize, max: u32) -> bool {
    max == 0 || active < max as usize
}

// ---- stalls ----

/// No byte for this long: the card shows "Waiting for the server".
pub const STALL_FLAG_AFTER: Duration = Duration::from_secs(30);
/// No byte for this long: the connection is cut and retried. Under the client's 45 s read timeout, so a silent
/// server is a stall (budget 5) and not a network error.
pub const STALL_SILENCE_ABORT: Duration = Duration::from_secs(40);
/// The length of the window the average speed is judged over.
pub const STALL_WINDOW: Duration = Duration::from_secs(60);
/// Average speed under this over a window counts as a stall.
pub const STALL_MIN_BPS: u64 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallCheck {
    /// Keep going; the window is not over.
    Fine,
    /// The window is over and fast enough: start a new one and forgive earlier stalls.
    Healthy,
    /// Too slow or silent: cut the connection.
    Stalled,
}

/// Has the server been quiet long enough to say so on the card?
pub fn waiting_for_server(since_last_byte: Duration) -> bool {
    since_last_byte >= STALL_FLAG_AFTER
}

/// After this long without a byte the card shows no speed: a fading average of a connection that
/// went quiet reads like a live speed ("15 KB/s, 50 min left") while nothing moves (AGENTS reality rule 2).
/// How much of the part file one overlap slice reads from a new link.
pub const OVERLAP_SLICE: u64 = 64 * 1024;

/// How many slices one check reads at most (384 KiB in all).
pub const OVERLAP_MAX_SLICES: usize = 6;

/// Where to compare a link with the bytes already on disk: `(offset, length)` slices, each inside a range that is
/// fully written (`ranges` are `(start, end exclusive)`, in file order). Up to six, spread over the written bytes:
/// the last bytes of the run that starts at 0 (just before the resume offset), then six evenly spaced through all
/// written bytes, the first of them at the start and the last at the tail again (left out as the same slice). One slice at a single spot would miss a change anywhere else, so
/// the spread is what lets a link with no ETag or date vouch for the whole of what is held. A slice that would
/// overlap an earlier one is left out, so a small file gets one slice and no bytes are fetched twice.
pub fn overlap_slices(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let runs: Vec<(u64, u64)> = ranges.iter().copied().filter(|r| r.1 > r.0).collect();
    let Some(&last) = runs.last() else {
        return Vec::new();
    };
    let main = runs.iter().copied().find(|r| r.0 == 0).unwrap_or(last);
    let written: u64 = runs.iter().map(|r| r.1 - r.0).sum();
    let usable = written.saturating_sub(OVERLAP_SLICE);
    let tail = main.1.saturating_sub(OVERLAP_SLICE).max(main.0);
    let mut candidates = vec![(tail, main.1 - tail)];
    let slots = OVERLAP_MAX_SLICES;
    for k in 0..slots {
        // The k-th position among the written bytes, counted as if the runs were laid end to end.
        let virt = (u128::from(usable) * k as u128 / (slots as u128 - 1)) as u64;
        let mut before = 0u64;
        for &(lo, hi) in &runs {
            if virt < before + (hi - lo) {
                let off = lo + (virt - before);
                candidates.push((off, (hi - off).min(OVERLAP_SLICE)));
                break;
            }
            before += hi - lo;
        }
    }
    let mut picks: Vec<(u64, u64)> = Vec::new();
    for (off, len) in candidates {
        if !picks.iter().any(|&(o, l)| off < o + l && o < off + len) {
            picks.push((off, len));
        }
    }
    picks.truncate(OVERLAP_MAX_SLICES);
    picks
}

pub const SPEED_QUIET: Duration = Duration::from_secs(2);

/// The speed to report: the smoothed average while bytes arrive, 0 once the transfer has been quiet `SPEED_QUIET`.
pub fn shown_speed(smooth_bps: f64, since_last_byte: Duration) -> u64 {
    if since_last_byte >= SPEED_QUIET || !smooth_bps.is_finite() || smooth_bps <= 0.0 {
        0
    } else {
        smooth_bps as u64
    }
}

/// The slowest average (bytes per second) that still counts as moving. A speed limit below 2 KiB/s lowers it, so
/// the user's own limit never looks like a stall. `limit_bps` 0 = no limit.
pub fn stall_floor(limit_bps: u64) -> u64 {
    if limit_bps == 0 {
        STALL_MIN_BPS
    } else {
        STALL_MIN_BPS.min(limit_bps / 2)
    }
}

/// Judges the transfer so far. `window_elapsed` and `window_bytes` cover the current window only.
pub fn check_stall(since_last_byte: Duration, window_elapsed: Duration, window_bytes: u64, floor_bps: u64) -> StallCheck {
    if since_last_byte >= STALL_SILENCE_ABORT {
        return StallCheck::Stalled;
    }
    if window_elapsed >= STALL_WINDOW {
        let needed = floor_bps.saturating_mul(window_elapsed.as_secs());
        return if window_bytes < needed { StallCheck::Stalled } else { StallCheck::Healthy };
    }
    StallCheck::Fine
}

/// The stall window of one transfer. It lives across reconnects, so a server that sends a little and then drops
/// the connection can't start a fresh window each time. `now` is always passed in.
#[derive(Debug, Clone, Copy)]
pub struct StallClock {
    win_start: Instant,
    win_bytes: u64,
    last_byte: Instant,
}

impl StallClock {
    pub fn new(now: Instant) -> Self {
        StallClock { win_start: now, win_bytes: 0, last_byte: now }
    }

    pub fn on_bytes(&mut self, now: Instant, n: u64) {
        self.last_byte = now;
        self.win_bytes = self.win_bytes.saturating_add(n);
    }

    /// Time spent waiting on our own limiter is nobody's stall: move both clocks forward by `waited`.
    pub fn excuse(&mut self, waited: Duration, now: Instant) {
        self.win_start = (self.win_start + waited).min(now);
        self.last_byte = (self.last_byte + waited).min(now);
    }

    pub fn quiet(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_byte)
    }

    /// A new window after a stall retry.
    pub fn restart(&mut self, now: Instant) {
        *self = StallClock::new(now);
    }

    /// Judges the transfer. A healthy answer also starts the next window.
    pub fn check(&mut self, now: Instant, floor_bps: u64) -> StallCheck {
        let r = check_stall(
            self.quiet(now),
            now.saturating_duration_since(self.win_start),
            self.win_bytes,
            floor_bps,
        );
        if r == StallCheck::Healthy {
            self.win_start = now;
            self.win_bytes = 0;
        }
        r
    }

    /// Did a connection that just broke have a poor window so far? Then the break counts toward the stall budget.
    pub fn broken_is_stall(&self, now: Instant, floor_bps: u64) -> bool {
        let elapsed = now.saturating_duration_since(self.win_start);
        elapsed < STALL_WINDOW && (self.win_bytes as f64) < floor_bps as f64 * elapsed.as_secs_f64()
    }
}

/// The names of the backups to delete so that only the newest `keep` stay. `corrupt-<secs>` names sort by time.
pub fn backups_to_delete(names: &[String], keep: usize) -> Vec<String> {
    let mut stamped: Vec<(i64, &String)> = names
        .iter()
        .filter_map(|n| {
            let t = n.strip_prefix("maglev-downloads.corrupt-")?.strip_suffix(".json")?;
            Some((t.parse::<i64>().ok()?, n))
        })
        .collect();
    stamped.sort_by(|a, b| b.0.cmp(&a.0));
    stamped.into_iter().skip(keep).map(|(_, n)| n.clone()).collect()
}

// ---- resolved addresses (DNS rebinding) ----

/// Loopback, unspecified, private, link-local, CGNAT, unique-local, multicast, broadcast, or a mapped or NAT64 form
/// of one of those.
pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => v4_is_local(a) || a.is_multicast() || a.is_broadcast(),
        IpAddr::V6(a) => {
            if a.is_multicast() {
                return true;
            }
            // NAT64 well-known prefix 64:ff9b::/96 carries an IPv4 address in the last 32 bits.
            let s = a.segments();
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0) {
                let v4 = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
                return v4_is_local(v4);
            }
            v6_is_local(a)
        }
    }
}

/// Everything `is_local_ip` refuses plus the reserved and documentation ranges that no public server answers
/// from: 192.0.0.0/24, 192.0.2.0/24, 198.18.0.0/15, 198.51.100.0/24, 203.0.113.0/24 and 240.0.0.0/4, and for IPv6
/// the documentation range, the discard prefix, the local-use NAT64 prefix, and 6to4 or NAT64 forms that carry one
/// of those IPv4 addresses. Used where a server is picked from a name nobody typed (web seeds, `xs` links, the
/// mobile-data relay), so a hostile answer can't steer a connection onto the phone or the home network.
/// Not used for downloads the user typed: a VPN that hands out 198.18.x.x answers would break those.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    if is_local_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(a) => v4_is_reserved(a),
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return v4_is_reserved(v4);
            }
            let s = a.segments();
            // NAT64 well-known prefix: the IPv4 address in the last 32 bits is judged as an IPv4 address.
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0) {
                let v4 = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
                return is_non_public_ip(IpAddr::V4(v4));
            }
            // 6to4 (2002::/16) carries an IPv4 address in bits 16 to 47.
            if s[0] == 0x2002 {
                let v4 = Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8);
                if is_non_public_ip(IpAddr::V4(v4)) {
                    return true;
                }
            }
            (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 1)
        }
    }
}

fn v4_is_reserved(a: Ipv4Addr) -> bool {
    let o = a.octets();
    o[0] >= 240
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
}

/// A name the user could type for a device at home: `localhost`, `*.local`, `*.localhost`, `*.lan`,
/// `*.home.arpa`, `*.localdomain` or a single word such as `nas`. These may resolve to a local address.
pub fn looks_like_lan_name(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    if is_local_host(&h) {
        return true;
    }
    if h.parse::<IpAddr>().is_ok() {
        return false;
    }
    !h.contains('.') || h.ends_with(".lan") || h.ends_with(".home.arpa") || h.ends_with(".localdomain")
}

/// The resolved addresses a connection may use. A name the user typed as a local one (`lan_ok`) keeps them all;
/// any other name loses its local addresses. An empty answer means the name only led to the local network.
pub fn keep_resolved(lan_ok: bool, addrs: &[IpAddr]) -> Vec<IpAddr> {
    if lan_ok {
        addrs.to_vec()
    } else {
        addrs.iter().copied().filter(|a| !is_local_ip(*a)).collect()
    }
}

// ---- secrets in a link ----

/// Does the query of this link look like it carries a token or a signature? Such a link is never saved with its
/// query.
pub fn has_secret_query(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    u.query_pairs().any(|(k, _)| is_secret_key(&k))
}

/// Does this query key look like it names a token or a signature (`has_secret_query`)?
pub fn is_secret_key(key: &str) -> bool {
    const WORDS: [&str; 22] = [
        "token", "secret", "password", "passwd", "pwd", "signature", "sig", "credential", "credentials", "session",
        "sessionid", "apikey", "key", "auth", "authorization", "jwt", "sas", "expires", "expire", "sign",
        // Discord CDN signs with `hm` (and `ex`, `is`); Dropbox shared links carry `rlkey`.
        "hm", "rlkey",
    ];
    const PARTS: [&str; 5] = ["token", "apikey", "signature", "secret", "password"];
    let k = key.to_ascii_lowercase();
    k.starts_with("x-amz-")
        || k.starts_with("x-goog-")
        || PARTS.iter().any(|p| k.contains(p))
        || k.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| WORDS.contains(&w))
}

#[cfg(test)]
mod tests {
    use super::{overlap_slices, OVERLAP_SLICE};

    fn inside(slice: (u64, u64), ranges: &[(u64, u64)]) -> bool {
        ranges.iter().any(|r| slice.0 >= r.0 && slice.0 + slice.1 <= r.1)
    }

    #[test]
    fn a_plain_range_resume_needs_the_saved_total_in_the_206() {
        let h = |cr: Option<&str>| Headers { content_range: cr.map(str::to_string), ..Headers::default() };
        assert!(bare_resume_holds(&h(Some("bytes 1000-3999/4000")), Some(4000)));
        assert!(!bare_resume_holds(&h(Some("bytes 1000-4499/4500")), Some(4000)));
        assert!(!bare_resume_holds(&h(Some("bytes 1000-3999/*")), Some(4000)), "an unknown total proves nothing");
        assert!(!bare_resume_holds(&h(None), Some(4000)));
        assert!(!bare_resume_holds(&h(Some("bytes 1000-3999/4000")), None));
    }

    #[test]
    fn overlap_slices_for_a_big_download_are_the_tail_then_five_spread_over_the_bytes() {
        let ranges = [(0, 1_000_000)];
        let s = overlap_slices(&ranges);
        // The tail, the head, and four evenly spaced after it; the sixth position is the tail again and is left out.
        assert_eq!(
            s,
            vec![
                (1_000_000 - OVERLAP_SLICE, OVERLAP_SLICE),
                (0, OVERLAP_SLICE),
                (186_892, OVERLAP_SLICE),
                (373_785, OVERLAP_SLICE),
                (560_678, OVERLAP_SLICE),
                (747_571, OVERLAP_SLICE),
            ]
        );
        assert!(s.iter().map(|x| x.1).sum::<u64>() <= 384 * 1024);
    }

    #[test]
    fn overlap_slices_of_a_huge_download_are_six_spread_slices() {
        let s = overlap_slices(&[(0, 800_000_000)]);
        assert_eq!(s.len(), 6);
        assert_eq!(s[0].0, 800_000_000 - OVERLAP_SLICE);
        assert!(s.iter().all(|x| x.1 == OVERLAP_SLICE));
        // They cover the whole file, not only its ends: some slice sits in the middle third.
        assert!(s.iter().any(|x| x.0 > 266_000_000 && x.0 < 533_000_000));
    }

    #[test]
    fn overlap_slices_for_a_few_bytes_are_one_slice_of_what_is_there() {
        assert_eq!(overlap_slices(&[(0, 1000)]), vec![(0, 1000)]);
        assert!(overlap_slices(&[]).is_empty());
        assert!(overlap_slices(&[(5, 5)]).is_empty());
    }

    #[test]
    fn overlap_slices_never_overlap_each_other() {
        for end in [1u64, 100, 65_536, 65_537, 100_000, 131_072, 150_000, 200_000, 400_000] {
            let s = overlap_slices(&[(0, end)]);
            for (i, a) in s.iter().enumerate() {
                for b in &s[i + 1..] {
                    assert!(a.0 + a.1 <= b.0 || b.0 + b.1 <= a.0, "{a:?} overlaps {b:?} for {end}");
                }
            }
        }
    }

    #[test]
    fn overlap_slices_of_a_split_download_stay_inside_the_written_ranges() {
        let ranges = [(0, 70_000), (500_000, 900_000), (2_000_000, 2_010_000)];
        let s = overlap_slices(&ranges);
        assert!(!s.is_empty() && s.len() <= OVERLAP_MAX_SLICES);
        for x in &s {
            assert!(inside(*x, &ranges), "{x:?} reads bytes that are not written");
        }
        // The tail is just before the resume offset: the end of the run that starts at 0.
        assert_eq!(s[0], (70_000 - OVERLAP_SLICE, OVERLAP_SLICE));
        // With no run at 0, the last written run supplies the tail.
        let s = overlap_slices(&[(100, 400), (1000, 1500)]);
        assert_eq!(s[0], (1000, 500));
        for x in &s {
            assert!(inside(*x, &[(100, 400), (1000, 1500)]));
        }
    }

    use super::*;

    fn h() -> Headers {
        Headers::default()
    }

    // ---- validators and parsing ----

    #[test]
    fn strong_etag_is_preferred_and_weak_is_not_used() {
        assert_eq!(pick_validator(Some("\"abc\""), Some("Mon, 01 Jan 2024 00:00:00 GMT")).as_deref(), Some("\"abc\""));
        assert_eq!(
            pick_validator(Some("W/\"abc\""), Some("Mon, 01 Jan 2024 00:00:00 GMT")).as_deref(),
            Some("Mon, 01 Jan 2024 00:00:00 GMT")
        );
        assert_eq!(pick_validator(Some("W/\"abc\""), None), None);
        assert_eq!(pick_validator(None, None), None);
    }

    #[test]
    fn content_range_forms() {
        assert_eq!(parse_content_range("bytes 0-0/12345"), Some((Some(0), Some(0), Some(12345))));
        assert_eq!(parse_content_range("bytes 100-199/*"), Some((Some(100), Some(199), None)));
        assert_eq!(parse_content_range("bytes */777"), Some((None, None, Some(777))));
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes a-b/c"), None);
    }

    #[test]
    fn file_like_urls() {
        assert!(url_looks_like_file("https://x.test/a/b.zip?x=1"));
        assert!(url_looks_like_file("https://x.test/a.tar.gz"));
        assert!(!url_looks_like_file("https://x.test/a/page.html"));
        assert!(!url_looks_like_file("https://x.test/download"));
        assert!(!url_looks_like_file("https://x.test/get.php?id=3"));
        assert!(!url_looks_like_file("https://x.test/"));
    }

    // ---- probe ----

    #[test]
    fn probe_206_with_etag_is_resumable() {
        let hd = Headers {
            content_range: Some("bytes 0-0/5000".into()),
            etag: Some("\"v1\"".into()),
            ..h()
        };
        assert_eq!(
            classify_probe(206, &hd, "https://x.test/f.bin"),
            ProbeVerdict::Ok(ProbeInfo {
                size: Some(5000),
                validator: Some("\"v1\"".into()),
                resumable: true,
                probe_was_206: true
            })
        );
    }

    #[test]
    fn probe_206_without_validator_resumes_on_its_total() {
        // No ETag or date: the 206 and its total are enough to resume with a plain Range (a bare record).
        let hd = Headers { content_range: Some("bytes 0-0/5000".into()), ..h() };
        assert_eq!(
            classify_probe(206, &hd, "https://x.test/f.bin"),
            ProbeVerdict::Ok(ProbeInfo { size: Some(5000), validator: None, resumable: true, probe_was_206: true })
        );
    }

    #[test]
    fn probe_206_with_an_unknown_total_is_not_resumable() {
        // `bytes 0-0/*`: no size to hold a resume to, with or without a validator.
        for etag in [None, Some("\"v1\"")] {
            let hd = Headers { content_range: Some("bytes 0-0/*".into()), etag: etag.map(str::to_string), ..h() };
            match classify_probe(206, &hd, "https://x.test/f.bin") {
                ProbeVerdict::Ok(i) => {
                    assert!(!i.resumable, "{etag:?}");
                    assert_eq!(i.size, None);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn probe_of_a_server_with_no_etag_or_date_in_each_way_it_can_answer() {
        // One file served four ways with no ETag and no Last-Modified, as a resume test server does (issue #930).
        const SIZE: u64 = 200 * 1024 * 1024;
        let file = |accept: Option<&str>| Headers {
            content_type: Some("application/octet-stream".into()),
            content_disposition: Some("attachment; filename=\"f.bin\"".into()),
            accept_ranges: accept.map(str::to_string),
            ..h()
        };
        let ranged = |accept: Option<&str>| Headers {
            content_length: Some(1),
            content_range: Some(format!("bytes 0-0/{SIZE}")),
            ..file(accept)
        };
        let resumes = ProbeVerdict::Ok(ProbeInfo { size: Some(SIZE), validator: None, resumable: true, probe_was_206: true });
        // normal: says Accept-Ranges: bytes. hidden: sends ranges but doesn't say so. nolength: like hidden, and its
        // whole-file 200 has no length, which the 206 to the probe doesn't show.
        assert_eq!(classify_probe(206, &ranged(Some("bytes")), "https://x.test/normal.bin"), resumes, "normal");
        assert_eq!(classify_probe(206, &ranged(None), "https://x.test/hidden.bin"), resumes, "hidden");
        assert_eq!(classify_probe(206, &ranged(None), "https://x.test/nolength.bin"), resumes, "nolength");
        // norange: ignores Range and sends the whole file as a 200 with Accept-Ranges: none. It can't resume.
        let whole = Headers { content_length: Some(SIZE), ..file(Some("none")) };
        assert_eq!(
            classify_probe(200, &whole, "https://x.test/norange.bin"),
            ProbeVerdict::Ok(ProbeInfo { size: Some(SIZE), validator: None, resumable: false, probe_was_206: false }),
            "norange"
        );
    }

    #[test]
    fn probe_200_with_accept_ranges_and_last_modified_is_resumable() {
        let hd = Headers {
            content_length: Some(900),
            accept_ranges: Some("bytes".into()),
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
            ..h()
        };
        match classify_probe(200, &hd, "https://x.test/f.bin") {
            ProbeVerdict::Ok(i) => {
                assert!(i.resumable);
                assert!(!i.probe_was_206);
                assert_eq!(i.size, Some(900));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn probe_200_without_ranges_is_not_resumable() {
        let hd = Headers { content_length: Some(900), etag: Some("\"x\"".into()), ..h() };
        match classify_probe(200, &hd, "https://x.test/f.bin") {
            ProbeVerdict::Ok(i) => assert!(!i.resumable),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn probe_playlist_is_a_stream() {
        for ct in ["application/vnd.apple.mpegurl", "application/x-mpegURL; charset=utf-8", "audio/mpegurl", "application/dash+xml"] {
            let hd = Headers { content_type: Some(ct.into()), ..h() };
            assert_eq!(classify_probe(200, &hd, "https://x.test/a"), ProbeVerdict::Stream, "{ct}");
        }
        let plain = Headers { content_type: Some("text/plain".into()), ..h() };
        assert_eq!(classify_probe(206, &plain, "https://x.test/hls/master.m3u8?t=1"), ProbeVerdict::Stream);
        assert_eq!(classify_probe(200, &plain, "https://x.test/v/manifest.mpd"), ProbeVerdict::Stream);
        assert!(matches!(classify_probe(200, &plain, "https://x.test/notes.txt"), ProbeVerdict::Ok(_)));
    }

    #[test]
    fn probe_html_is_always_not_a_file() {
        let hd = Headers { content_type: Some("text/html; charset=utf-8".into()), ..h() };
        assert_eq!(classify_probe(200, &hd, "https://x.test/movie.mkv"), ProbeVerdict::Html);
        assert_eq!(classify_probe(200, &hd, "https://x.test/get"), ProbeVerdict::Html);
        assert_eq!(classify_probe(206, &hd, "https://x.test/page.html"), ProbeVerdict::Html);
        let xh = Headers { content_type: Some("application/xhtml+xml".into()), ..h() };
        assert_eq!(classify_probe(200, &xh, "https://x.test/a"), ProbeVerdict::Html);
    }

    // ---- GET against the probe ----

    #[test]
    fn get_with_a_page_is_not_a_file() {
        let hd = Headers { content_type: Some("text/html".into()), content_length: Some(10), ..h() };
        assert_eq!(judge_get(200, &hd, 0, Some(10), None, false), Reply::Event(Event::NotAFile));
        assert_eq!(judge_get(200, &hd, 0, None, None, false), Reply::Event(Event::NotAFile));
    }

    #[test]
    fn get_length_must_match_the_probe() {
        let hd = Headers { content_length: Some(11), ..h() };
        assert_eq!(judge_get(200, &hd, 0, Some(10), None, false), Reply::Event(Event::ValidatorChanged));
        let ok = Headers { content_length: Some(10), ..h() };
        assert_eq!(
            judge_get(200, &ok, 0, Some(10), None, false),
            Reply::Body { offset: 0, total: Some(10) }
        );
        // No length on the GET cannot be compared.
        assert_eq!(judge_get(200, &h(), 0, Some(10), None, false), Reply::Body { offset: 0, total: None });
    }

    #[test]
    fn get_validator_must_match_the_probe() {
        let other = Headers { etag: Some("\"v2\"".into()), ..h() };
        assert_eq!(
            judge_get(200, &other, 0, None, Some("\"v1\""), false),
            Reply::Event(Event::ValidatorChanged)
        );
        let same = Headers { etag: Some("\"v1\"".into()), ..h() };
        assert!(matches!(judge_get(200, &same, 0, None, Some("\"v1\""), false), Reply::Body { .. }));
        let lm = Headers { last_modified: Some("Tue, 02 Jan 2024 00:00:00 GMT".into()), ..h() };
        assert_eq!(
            judge_get(200, &lm, 0, None, Some("Mon, 01 Jan 2024 00:00:00 GMT"), false),
            Reply::Event(Event::ValidatorChanged)
        );
    }

    #[test]
    fn get_resume_replies_pass_through() {
        assert_eq!(
            judge_get(206, &ranged_206(1000, 5000), 1000, Some(5000), Some("\"v\""), true),
            Reply::Body { offset: 1000, total: Some(5000) }
        );
        let same = Headers { content_length: Some(5000), etag: Some("\"v\"".into()), ..h() };
        assert_eq!(judge_get(200, &same, 1000, Some(5000), Some("\"v\""), true), Reply::Event(Event::Got200OnResume));
        assert_eq!(judge_get(404, &h(), 0, None, None, false), Reply::Event(Event::HttpFatal));
    }

    #[test]
    fn a_200_to_a_resume_starts_over_only_for_the_same_file() {
        // The same length and validator: a server that ignores Range sent the whole file again.
        let same = Headers { content_length: Some(5000), etag: Some("\"v\"".into()), ..h() };
        assert_eq!(judge_get(200, &same, 1000, Some(5000), Some("\"v\""), true), Reply::Event(Event::Got200OnResume));
        // Another length or validator is another file: the bytes held are kept for Start over.
        let longer = Headers { content_length: Some(6000), ..h() };
        assert_eq!(judge_get(200, &longer, 1000, Some(5000), Some("\"v\""), true), Reply::Event(Event::ValidatorChanged));
        let other = Headers { etag: Some("\"v2\"".into()), ..h() };
        assert_eq!(judge_get(200, &other, 1000, Some(5000), Some("\"v\""), true), Reply::Event(Event::ValidatorChanged));
        let lm = Headers { last_modified: Some("Tue, 02 Jan 2024 00:00:00 GMT".into()), ..h() };
        assert_eq!(
            judge_get(200, &lm, 1000, None, Some("Mon, 01 Jan 2024 00:00:00 GMT"), true),
            Reply::Event(Event::ValidatorChanged)
        );
        // No length and no validator (an expired link's chunked JSON, a plain text error): nothing proves the same
        // file, so the bytes held stay.
        assert_eq!(judge_get(200, &h(), 1000, Some(5000), Some("\"v\""), true), Reply::Event(Event::ValidatorChanged));
        let length_only = Headers { content_length: Some(5000), ..h() };
        assert_eq!(
            judge_get(200, &length_only, 1000, Some(5000), Some("\"v\""), true),
            Reply::Event(Event::ValidatorChanged)
        );
        // Nothing stored to compare is no proof either.
        assert_eq!(judge_get(200, &same, 1000, None, None, true), Reply::Event(Event::ValidatorChanged));
        // A whole-file answer to a chunk request (read unranged) over held bytes needs the same proof.
        assert_eq!(judge_get(200, &h(), 1000, Some(5000), Some("\"v\""), false), Reply::Event(Event::ValidatorChanged));
        assert_eq!(
            judge_get(200, &same, 1000, Some(5000), Some("\"v\""), false),
            Reply::Body { offset: 0, total: Some(5000) }
        );
    }

    #[test]
    fn validators_are_compared_by_kind() {
        let date = "Mon, 01 Jan 2024 00:00:00 GMT";
        // A CDN that marks the same tag weak is the same file.
        let weak = Headers { etag: Some("W/\"v\"".into()), last_modified: Some("Tue, 02 Jan 2024 00:00:00 GMT".into()), ..h() };
        assert_eq!(validator_matches(&weak, "\"v\""), Some(true));
        // A stored date is held to Last-Modified, even when the answer now has an ETag too.
        let both = Headers { etag: Some("\"new\"".into()), last_modified: Some(date.into()), ..h() };
        assert_eq!(validator_matches(&both, date), Some(true));
        // A header of the other kind cannot be compared.
        let lm_only = Headers { last_modified: Some(date.into()), ..h() };
        assert_eq!(validator_matches(&lm_only, "\"v\""), None);
        // Every form of HTTP date is a date, compared with Last-Modified; a bare ETag is still an ETag.
        for d in ["Sun Nov  6 08:49:37 1994", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun, 06 Nov 1994 08:49:37 GMT"] {
            let lm = Headers { etag: Some("\"x\"".into()), last_modified: Some(d.into()), ..h() };
            assert_eq!(validator_matches(&lm, d), Some(true), "{d}");
            assert_eq!(validator_matches(&Headers { last_modified: Some("Mon, 07 Nov 1994 08:49:37 GMT".into()), ..h() }, d), Some(false), "{d}");
        }
        let bare = Headers { etag: Some("abc, 123".into()), last_modified: Some(date.into()), ..h() };
        assert_eq!(validator_matches(&bare, "abc, 123"), Some(true));
        let same = Headers { content_length: Some(5000), etag: Some("W/\"v\"".into()), ..h() };
        assert_eq!(judge_get(200, &same, 1000, Some(5000), Some("\"v\""), true), Reply::Event(Event::Got200OnResume));
    }

    #[test]
    fn a_date_in_any_zone_form_is_matched_beside_a_weak_etag() {
        // Servers write their date with "-0000", "+0000" or "UTC" too. Stored as it was sent, and the answer
        // carries a weak ETag (never stored), the date still proves the same file.
        for d in ["Mon, 01 Jan 2024 00:00:00 -0000", "Mon, 01 Jan 2024 00:00:00 +0000", "Mon, 01 Jan 2024 00:00:00 UTC"] {
            let same = Headers { etag: Some("W/\"weak\"".into()), last_modified: Some(d.into()), ..h() };
            assert_eq!(validator_matches(&same, d), Some(true), "{d}");
            let other = Headers { etag: Some("W/\"weak\"".into()), last_modified: Some("Tue, 02 Jan 2024 00:00:00 -0000".into()), ..h() };
            assert_eq!(validator_matches(&other, d), Some(false), "{d}");
            // Only a weak ETag to compare with: a date is no tag, so it can't be told apart.
            let etag_only = Headers { etag: Some("W/\"weak\"".into()), ..h() };
            assert_eq!(validator_matches(&etag_only, d), None, "{d}");
            assert_eq!(validator_matches(&h(), d), None, "{d}");
            // A fresh download from 0, and a resume answered with its 206, both go on.
            let whole = Headers { content_length: Some(5000), content_type: Some("application/octet-stream".into()), ..same.clone() };
            assert_eq!(judge_get(200, &whole, 0, Some(5000), Some(d), false), Reply::Body { offset: 0, total: Some(5000) }, "{d}");
            let part = Headers {
                content_length: Some(4000),
                content_range: Some("bytes 1000-4999/5000".into()),
                content_type: Some("application/octet-stream".into()),
                ..same.clone()
            };
            assert!(matches!(judge_get(206, &part, 1000, Some(5000), Some(d), true), Reply::Body { offset: 1000, .. }), "{d}");
            assert!(!resume_met_a_page(206, &part, 1000, Some(5000), Some(d)), "{d}");
        }
        // A bare tag sent without quotes is still held to the ETag.
        let bare = Headers { etag: Some("abc123".into()), ..h() };
        assert_eq!(validator_matches(&bare, "abc123"), Some(true));
        assert_eq!(validator_matches(&bare, "abc999"), Some(false));
        assert_eq!(validator_matches(&Headers { last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()), ..h() }, "abc999"), None);
    }

    #[test]
    fn a_resume_that_gets_anything_but_the_file_met_a_page() {
        let ct = |t: Option<&str>| Headers { content_type: t.map(str::to_string), ..h() };
        for t in [Some("text/html"), Some("application/xhtml+xml"), Some("text/plain"), Some("application/json"), None] {
            assert!(resume_met_a_page(200, &ct(t), 1000, Some(5000), Some("\"v\"")), "{t:?}");
        }
        // A page is a page even as 206.
        let page_206 = Headers { content_range: Some("bytes 1000-4999/5000".into()), ..ct(Some("text/html")) };
        assert!(resume_met_a_page(206, &page_206, 1000, Some(5000), Some("\"v\"")));
        // A text file's own range, and a whole file the server sent again, are the file.
        let txt = Headers { content_range: Some("bytes 1000-4999/5000".into()), ..ct(Some("text/csv")) };
        assert!(!resume_met_a_page(206, &txt, 1000, Some(5000), Some("\"v\"")));
        let again = Headers { content_length: Some(5000), etag: Some("\"v\"".into()), ..ct(None) };
        assert!(!resume_met_a_page(200, &again, 1000, Some(5000), Some("\"v\"")));
        // File bytes that can't prove they are the stored file wait for a new link; another validator is a changed file.
        assert!(resume_met_a_page(200, &ct(Some("application/octet-stream")), 1000, Some(5000), Some("\"v\"")));
        let other = Headers { etag: Some("\"w\"".into()), ..ct(Some("application/octet-stream")) };
        assert!(!resume_met_a_page(200, &other, 1000, Some(5000), Some("\"v\"")));
        let other_page = Headers { etag: Some("\"w\"".into()), ..ct(Some("application/json")) };
        assert!(resume_met_a_page(200, &other_page, 1000, Some(5000), Some("\"v\"")));
        // An S3 or CDN error is XML.
        for t in ["application/xml", "text/xml", "application/problem+xml"] {
            assert!(resume_met_a_page(200, &ct(Some(t)), 1000, Some(5000), Some("\"v\"")), "{t}");
        }
        assert!(!resume_met_a_page(404, &ct(Some("text/html")), 1000, Some(5000), Some("\"v\"")));
    }

    // ---- overrun and free space ----

    #[test]
    fn bytes_past_the_total_are_an_overrun() {
        assert!(!overruns(0, 10, Some(10)));
        assert!(overruns(5, 6, Some(10)));
        assert!(overruns(10, 1, Some(10)));
        assert!(!overruns(u64::MAX, 1, None));
    }

    #[test]
    fn free_space_rule_keeps_the_reserve() {
        let gb = 1024 * 1024 * 1024u64;
        assert!(fits(Some(gb), 0, Some(2 * gb)));
        assert!(!fits(Some(gb), 0, Some(gb)));
        assert!(!fits(Some(gb), 0, Some(gb + RESERVE_BYTES - 1)));
        assert!(fits(Some(gb), 0, Some(gb + RESERVE_BYTES)));
        // Bytes already held do not need space again.
        assert!(fits(Some(gb), gb - 1000, Some(RESERVE_BYTES + 1000)));
        // Unknown size: only the reserve counts.
        assert!(fits(None, 0, Some(RESERVE_BYTES)));
        assert!(!fits(None, 0, Some(RESERVE_BYTES - 1)));
        // Unknown free space does not block.
        assert!(fits(Some(gb), 0, None));
    }

    #[test]
    fn a_resume_in_the_band_between_the_floor_and_the_reserve_is_refused() {
        let mib = 1024 * 1024u64;
        let gib = 1024 * mib;
        // 64 GiB volume: the reserve is the 1 GiB cap. 1.5 GiB free, 800 MiB still to write: 736 MiB left over.
        let space = Some(Space { free: 1536 * mib, total: 64 * gib });
        assert!(fits(Some(800 * mib), 0, space.map(|s| s.free)), "the engine floor alone would let it write");
        assert!(!resume_fits_space(Some(800 * mib), 0, 0, space, false));
        // Bytes already held count: 300 MiB left to write leaves 1.2 GiB, over the reserve.
        assert!(resume_fits_space(Some(800 * mib), 500 * mib, 0, space, false));
        // Unknown size: only the reserve itself must be free.
        assert!(resume_fits_space(None, 0, 0, space, false));
        assert!(!resume_fits_space(None, 0, 0, Some(Space { free: gib - 1, total: 64 * gib }), false));
        // Unknown free space lets it go.
        assert!(resume_fits_space(Some(800 * mib), 0, 0, None, true));
        // What other transfers will still write counts too: the same 300 MiB fits alone, not after another 900 MiB.
        assert!(!resume_fits_space(Some(800 * mib), 500 * mib, 900 * mib, space, false));
    }

    // ---- redirects to the local network ----

    #[test]
    fn local_hosts_are_recognised() {
        for h in [
            "localhost", "LOCALHOST", "printer.local", "nas.local.", "127.0.0.1", "127.9.9.9", "10.0.0.5",
            "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.10.10", "100.64.0.1", "100.127.255.255",
            "0.0.0.0", "[::1]", "::1", "[fe80::1]", "[febf::1]", "[fc00::1]", "[fd12:3456::1]",
            "[::ffff:192.168.1.1]", "[::ffff:127.0.0.1]",
        ] {
            assert!(is_local_host(h), "{h}");
        }
    }

    #[test]
    fn public_hosts_are_not_local() {
        for h in [
            "example.com", "8.8.8.8", "172.15.0.1", "172.32.0.1", "100.63.255.255", "100.128.0.1", "192.169.0.1",
            "[2001:4860:4860::8888]", "[fec0::1]", "[::ffff:8.8.8.8]", "notlocal.example", "mylocal.com",
        ] {
            assert!(!is_local_host(h), "{h}");
        }
    }

    #[test]
    fn redirect_to_the_local_network_is_refused_from_a_public_link() {
        assert!(!redirect_host_allowed("cdn.example.com", "192.168.1.1"));
        assert!(!redirect_host_allowed("cdn.example.com", "localhost"));
        assert!(!redirect_host_allowed("cdn.example.com", "[::1]"));
        assert!(!redirect_host_allowed("cdn.example.com", "router.local"));
        assert!(redirect_host_allowed("cdn.example.com", "files.example.org"));
    }

    #[test]
    fn a_local_link_may_redirect_locally() {
        assert!(redirect_host_allowed("192.168.1.10", "192.168.1.20"));
        assert!(redirect_host_allowed("nas.local", "10.0.0.2"));
        assert!(redirect_host_allowed("192.168.1.10", "cdn.example.com"));
    }

    #[test]
    fn probe_auth_and_status() {
        assert_eq!(classify_probe(401, &h(), "https://x.test/a.bin"), ProbeVerdict::Auth);
        assert_eq!(classify_probe(403, &h(), "https://x.test/a.bin"), ProbeVerdict::Refused);
        assert_eq!(classify_probe(404, &h(), "https://x.test/a.bin"), ProbeVerdict::Status(404));
        assert_eq!(classify_probe(500, &h(), "https://x.test/a.bin"), ProbeVerdict::Status(500));
    }

    #[test]
    fn probe_416_for_an_empty_file() {
        let hd = Headers { content_range: Some("bytes */0".into()), ..h() };
        match classify_probe(416, &hd, "https://x.test/empty.txt") {
            ProbeVerdict::Ok(i) => assert_eq!(i.size, Some(0)),
            other => panic!("{other:?}"),
        }
        assert_eq!(classify_probe(416, &h(), "https://x.test/a.bin"), ProbeVerdict::Status(416));
    }

    // ---- resume rules ----

    fn ranged_206(start: u64, total: u64) -> Headers {
        Headers { content_range: Some(format!("bytes {start}-{}/{total}", total - 1)), ..h() }
    }

    #[test]
    fn resume_206_at_the_right_offset_appends() {
        assert_eq!(
            judge_response(206, &ranged_206(1000, 5000), 1000, Some(5000), true),
            Reply::Body { offset: 1000, total: Some(5000) }
        );
    }

    #[test]
    fn resume_206_at_the_wrong_offset_is_a_changed_file() {
        assert_eq!(
            judge_response(206, &ranged_206(0, 5000), 1000, Some(5000), true),
            Reply::Event(Event::ValidatorChanged)
        );
    }

    #[test]
    fn resume_206_with_another_total_is_a_changed_file() {
        assert_eq!(
            judge_response(206, &ranged_206(1000, 6000), 1000, Some(5000), true),
            Reply::Event(Event::ValidatorChanged)
        );
    }

    #[test]
    fn resume_206_without_content_range_is_a_changed_file() {
        assert_eq!(judge_response(206, &h(), 1000, Some(5000), true), Reply::Event(Event::ValidatorChanged));
    }

    #[test]
    fn resume_200_restarts_and_never_appends() {
        assert_eq!(judge_response(200, &h(), 1000, Some(5000), true), Reply::Event(Event::Got200OnResume));
    }

    #[test]
    fn fresh_200_writes_from_zero_with_the_length() {
        let hd = Headers { content_length: Some(42), ..h() };
        assert_eq!(judge_response(200, &hd, 0, None, false), Reply::Body { offset: 0, total: Some(42) });
    }

    #[test]
    fn resume_416_with_everything_held_verifies() {
        let hd = Headers { content_range: Some("bytes */5000".into()), ..h() };
        assert_eq!(
            judge_response(416, &hd, 5000, Some(5000), true),
            Reply::Event(Event::Got416 { held_equals_total: true })
        );
    }

    #[test]
    fn resume_416_otherwise_is_a_changed_file() {
        let hd = Headers { content_range: Some("bytes */4000".into()), ..h() };
        assert_eq!(
            judge_response(416, &hd, 5000, Some(5000), true),
            Reply::Event(Event::Got416 { held_equals_total: false })
        );
        assert_eq!(
            judge_response(416, &h(), 5000, Some(5000), true),
            Reply::Event(Event::Got416 { held_equals_total: false })
        );
    }

    #[test]
    fn status_classes() {
        assert_eq!(judge_response(401, &h(), 0, None, false), Reply::Denied { status: 401 });
        assert_eq!(judge_response(403, &h(), 0, None, false), Reply::Denied { status: 403 });
        assert_eq!(judge_response(410, &h(), 0, None, false), Reply::Event(Event::Auth));
        assert_eq!(judge_response(404, &h(), 0, None, false), Reply::Event(Event::HttpFatal));
        assert_eq!(judge_response(400, &h(), 0, None, false), Reply::Event(Event::HttpFatal));
        for s in [408u16, 429, 500, 502, 503, 504] {
            assert!(matches!(judge_response(s, &h(), 0, None, false), Reply::Retry { .. }), "{s}");
        }
    }

    #[test]
    fn retry_after_is_honoured_and_capped() {
        let hd = Headers { retry_after: Some("30".into()), ..h() };
        assert_eq!(
            judge_response(429, &hd, 0, None, false),
            Reply::Retry { retry_after: Some(Duration::from_secs(30)) }
        );
        assert_eq!(parse_retry_after(Some("99999")), Some(Duration::from_secs(600)));
        assert_eq!(parse_retry_after(Some("Wed, 21 Oct 2026 07:28:00 GMT")), None);
        assert_eq!(parse_retry_after(None), None);
    }

    // ---- backoff and pacing ----

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_delay(0, None, 0.0), Duration::from_millis(1000));
        assert_eq!(backoff_delay(1, None, 0.0), Duration::from_millis(2000));
        assert_eq!(backoff_delay(3, None, 0.0), Duration::from_millis(8000));
        assert_eq!(backoff_delay(9, None, 0.0), Duration::from_millis(60_000));
        assert_eq!(backoff_delay(30, None, 0.0), Duration::from_millis(60_000));
    }

    #[test]
    fn backoff_jitter_adds_at_most_a_quarter() {
        assert_eq!(backoff_delay(2, None, 1.0), Duration::from_millis(5000));
        assert_eq!(backoff_delay(2, None, 5.0), Duration::from_millis(5000));
        assert_eq!(backoff_delay(2, None, -1.0), Duration::from_millis(4000));
    }

    #[test]
    fn retry_after_wins_only_when_longer() {
        assert_eq!(backoff_delay(0, Some(Duration::from_secs(30)), 0.0), Duration::from_secs(30));
        assert_eq!(backoff_delay(5, Some(Duration::from_secs(2)), 0.0), Duration::from_millis(32_000));
    }

    #[test]
    fn pacing_queues_chunks_behind_each_other_at_the_limit() {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        assert_eq!(p.reserve(t0, 1000, 0), Duration::ZERO);
        // Four parts book 1000 bytes each at the same instant: they leave one second apart, not together.
        let waits: Vec<_> = (0..4).map(|_| p.reserve(t0, 1000, 1000)).collect();
        assert_eq!(waits[0], Duration::from_millis(750));
        for w in waits.windows(2) {
            assert_eq!(w[1] - w[0], Duration::from_secs(1));
        }
    }

    #[test]
    fn pacing_does_not_bank_idle_time_or_pay_old_debt_after_a_limit_change() {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        // A long quiet spell banks at most the burst allowance.
        let later = t0 + Duration::from_secs(60);
        assert_eq!(p.reserve(later, 1000, 1000), Duration::from_millis(750));
        // A big backlog at one limit is forgotten when the limit changes.
        p.reserve(later, 100_000, 1000);
        assert_eq!(p.reserve(later, 1000, 2000), Duration::from_millis(250));
    }

    // ---- slots ----

    #[test]
    fn slots_follow_the_cap_and_zero_means_no_limit() {
        assert!(slot_free(0, 1));
        assert!(!slot_free(1, 1));
        assert!(slot_free(2, 3));
        assert!(!slot_free(3, 3));
        assert!(!slot_free(5, 3));
        assert!(slot_free(100, 0));
    }

    // ---- stalls ----

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn one_byte_every_forty_seconds_is_a_stall() {
        // 2 bytes in a 60 s window.
        assert_eq!(check_stall(secs(20), secs(60), 2, STALL_MIN_BPS), StallCheck::Stalled);
    }

    #[test]
    fn a_healthy_window_is_forgiven() {
        assert_eq!(check_stall(secs(0), secs(60), 5_000_000, STALL_MIN_BPS), StallCheck::Healthy);
        // Exactly the floor is fine.
        assert_eq!(check_stall(secs(1), secs(60), 60 * 1024, STALL_MIN_BPS), StallCheck::Healthy);
        assert_eq!(check_stall(secs(1), secs(60), 60 * 1024 - 1, STALL_MIN_BPS), StallCheck::Stalled);
    }

    #[test]
    fn the_window_is_not_judged_before_it_is_over() {
        assert_eq!(check_stall(secs(10), secs(59), 0, STALL_MIN_BPS), StallCheck::Fine);
        assert_eq!(check_stall(secs(39), secs(59), 0, STALL_MIN_BPS), StallCheck::Fine);
    }

    #[test]
    fn a_minute_of_silence_is_a_stall_inside_the_window() {
        assert_eq!(check_stall(secs(40), secs(60), 10_000_000, STALL_MIN_BPS), StallCheck::Stalled);
        assert_eq!(check_stall(secs(40), secs(5), 10_000_000, STALL_MIN_BPS), StallCheck::Stalled);
        assert!(STALL_SILENCE_ABORT < Duration::from_secs(45), "must fire before the client's read timeout");
    }

    #[test]
    fn a_quiet_transfer_shows_no_speed() {
        assert_eq!(shown_speed(2_500_000.0, Duration::from_millis(1999)), 2_500_000);
        assert_eq!(shown_speed(2_500_000.0, SPEED_QUIET), 0);
        assert_eq!(shown_speed(15_200.0, secs(5)), 0, "the S4 case: a fading average after the parts went quiet");
        assert_eq!(shown_speed(f64::NAN, Duration::ZERO), 0);
        assert_eq!(shown_speed(-1.0, Duration::ZERO), 0);
        assert!(SPEED_QUIET < STALL_FLAG_AFTER);
    }

    #[test]
    fn the_card_says_waiting_after_thirty_seconds_of_silence() {
        assert!(!waiting_for_server(secs(29)));
        assert!(waiting_for_server(secs(30)));
        assert!(waiting_for_server(secs(45)));
    }

    #[test]
    fn a_tiny_speed_limit_lowers_the_stall_floor() {
        assert_eq!(stall_floor(0), 1024);
        assert_eq!(stall_floor(10_000_000), 1024);
        assert_eq!(stall_floor(2048), 1024);
        assert_eq!(stall_floor(1000), 500);
        assert_eq!(stall_floor(1), 0);
        // A user limit of 1000 B/s running at 900 B/s is not a stall.
        assert_eq!(check_stall(secs(1), secs(60), 900 * 60, stall_floor(1000)), StallCheck::Healthy);
    }

    // ---- resolved addresses ----

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn local_addresses_are_found_in_every_family() {
        for a in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0",
            "224.0.0.1", "255.255.255.255", "::1", "::", "fe80::1", "fd00::1", "fc00::1", "ff02::1",
            "::ffff:10.0.0.1", "::ffff:127.0.0.1", "64:ff9b::a00:1", "64:ff9b::7f00:1",
        ] {
            assert!(is_local_ip(ip(a)), "{a}");
        }
    }

    #[test]
    fn reserved_ranges_are_not_public_for_servers_nobody_typed() {
        for a in [
            "192.0.0.8", "192.0.2.1", "198.18.0.1", "198.19.255.255", "198.51.100.7", "203.0.113.9", "240.0.0.1",
            "10.0.0.1", "::ffff:192.0.2.1", "::ffff:198.18.0.1", "2001:db8::1", "100::1", "64:ff9b:1::1",
            "64:ff9b::c000:201", "2002:c000:201::1", "2002:7f00:1::1", "fd00::1", "fe80::1",
        ] {
            assert!(is_non_public_ip(ip(a)), "{a}");
        }
        for a in ["8.8.8.8", "198.20.0.1", "198.51.101.1", "192.0.3.1", "2606:4700::1111", "2002:808:808::1", "::ffff:8.8.8.8"] {
            assert!(!is_non_public_ip(ip(a)), "{a}");
        }
        for h in ["127.1", "0x7f.0.0.1", "2130706433", "0177.0.0.1", "10.0.0.0x1", "[::1]", "192.168.1.1"] {
            assert!(is_non_public_host(h), "{h}");
        }
        for h in ["example.org", "8.8.8.8", "mirror.example.org.", "a1.example.org"] {
            assert!(!is_non_public_host(h), "{h}");
        }
    }

    #[test]
    fn public_addresses_are_not_local() {
        for a in ["8.8.8.8", "1.1.1.1", "172.32.0.1", "100.128.0.1", "2001:4860:4860::8888", "::ffff:8.8.8.8", "64:ff9b::808:808"] {
            assert!(!is_local_ip(ip(a)), "{a}");
        }
    }

    #[test]
    fn a_name_that_resolves_to_the_home_network_is_refused() {
        // DNS rebinding: evil.example answers 192.168.1.1.
        assert!(keep_resolved(false, &[ip("192.168.1.1")]).is_empty());
        assert!(keep_resolved(false, &[ip("127.0.0.1"), ip("::1")]).is_empty());
    }

    #[test]
    fn a_mixed_answer_keeps_only_the_public_addresses() {
        assert_eq!(
            keep_resolved(false, &[ip("10.0.0.5"), ip("93.184.216.34"), ip("fd00::1")]),
            vec![ip("93.184.216.34")]
        );
    }

    #[test]
    fn a_name_the_user_typed_as_local_may_resolve_locally() {
        assert_eq!(keep_resolved(true, &[ip("192.168.1.9")]), vec![ip("192.168.1.9")]);
    }

    #[test]
    fn lan_names_are_recognised() {
        for h in ["localhost", "nas.local", "pi.localhost", "nas", "plex.lan", "box.home.arpa", "NAS.", "pc.localdomain"] {
            assert!(looks_like_lan_name(h), "{h}");
        }
        for h in ["example.com", "files.example.org", "8.8.8.8", "evil.example", ""] {
            assert!(!looks_like_lan_name(h), "{h}");
        }
    }

    // ---- secrets in a link ----

    #[test]
    fn signed_and_token_links_are_found() {
        for u in [
            "https://x.test/f.zip?token=abc",
            "https://x.test/f.zip?access_token=abc",
            "https://x.test/f.zip?X-Amz-Signature=abc&X-Amz-Date=1",
            "https://x.test/f.zip?sig=abc&se=2026",
            "https://x.test/f.zip?Expires=1&Key-Pair-Id=2",
            "https://x.test/f.zip?apikey=1",
            "https://x.test/f.zip?AccessToken=1",
            "https://x.test/f.zip?X-Goog-Credential=1",
            "https://x.test/f.zip?a=1&password=hunter2",
        ] {
            assert!(has_secret_query(u), "{u}");
        }
    }

    #[test]
    fn plain_queries_are_not_secrets() {
        for u in [
            "https://x.test/f.zip",
            "https://x.test/f.zip?id=42&lang=en",
            "https://x.test/download?file=report.pdf&version=3",
            "https://x.test/f.zip?author=bob",
            "not a url",
        ] {
            assert!(!has_secret_query(u), "{u}");
        }
    }

    // ---- LAN scope ----

    #[test]
    fn a_public_link_may_not_redirect_to_a_lan_name_or_a_local_literal() {
        let s = LanScope::for_host("files.example.com", false, &[]);
        assert_eq!(s, LanScope::Public);
        for t in ["router.lan", "nas", "box.home.arpa", "printer.local", "192.168.1.1", "100.64.0.9", "[fd00::1]", "224.0.0.1", "[64:ff9b::a00:1]", "localhost"] {
            assert!(!s.redirect_allowed(t), "{t}");
        }
        assert!(s.redirect_allowed("cdn.example.org"));
        assert!(s.redirect_allowed("8.8.8.8"));
    }

    #[test]
    fn the_predicates_of_the_policy_and_the_resolver_agree() {
        for h in ["router.lan", "nas", "100.64.1.1", "224.0.0.1", "255.255.255.255", "[64:ff9b::7f00:1]", "pc.localdomain"] {
            assert!(is_lan_host(h), "{h}");
        }
        for h in ["example.com", "8.8.8.8", "[2001:4860:4860::8888]"] {
            assert!(!is_lan_host(h), "{h}");
        }
        assert!(!redirect_host_allowed("cdn.example.com", "router.lan"));
        assert!(!redirect_host_allowed("cdn.example.com", "224.0.0.1"));
    }

    #[test]
    fn a_local_origin_may_redirect_locally() {
        let s = LanScope::for_host("nas", false, &[]);
        assert_eq!(s, LanScope::LanOrigin);
        assert!(s.redirect_allowed("192.168.1.5"));
        assert!(s.redirect_allowed("other.lan"));
        assert_eq!(s.keep("192.168.1.5", &[ip("192.168.1.5")]), vec![ip("192.168.1.5")]);
        assert_eq!(LanScope::for_host("192.168.1.9", false, &[]), LanScope::LanOrigin);
        assert_eq!(LanScope::for_host("100.101.102.103", false, &[]), LanScope::LanOrigin);
    }

    #[test]
    fn an_allowed_host_is_pinned_and_redirects_stay_checked() {
        let s = LanScope::for_host("Files.Example.com", true, &["100.64.0.7".into(), "junk".into()]);
        assert_eq!(s, LanScope::Allow { host: "files.example.com".into(), pinned: vec![ip("100.64.0.7")] });
        // The pinned address of that host is kept; any other local address, or another name, is not.
        assert_eq!(s.keep("files.example.com", &[ip("100.64.0.7"), ip("93.184.216.34")]), vec![ip("100.64.0.7"), ip("93.184.216.34")]);
        assert!(s.keep("files.example.com", &[ip("192.168.1.1")]).is_empty());
        assert!(s.keep("other.example.com", &[ip("100.64.0.7")]).is_empty());
        // A redirect to the same host is fine; to another local target it is not.
        assert!(s.redirect_allowed("files.example.com"));
        assert!(!s.redirect_allowed("router.lan"));
        assert!(!s.redirect_allowed("192.168.1.1"));
        assert!(s.redirect_allowed("cdn.example.org"));
    }

    #[test]
    fn allow_without_pinned_addresses_keeps_no_local_address() {
        let s = LanScope::for_host("x.example.com", true, &[]);
        assert!(s.keep("x.example.com", &[ip("10.0.0.2")]).is_empty());
    }

    #[test]
    fn a_public_scope_drops_local_answers() {
        assert!(LanScope::Public.keep("evil.example", &[ip("127.0.0.1")]).is_empty());
        assert_eq!(LanScope::Public.keep("a.example", &[ip("10.0.0.1"), ip("1.1.1.1")]), vec![ip("1.1.1.1")]);
    }

    // ---- stall clock ----

    #[test]
    fn a_trickle_across_reconnects_is_judged_on_one_window() {
        let t0 = Instant::now();
        let mut c = StallClock::new(t0);
        // 100 bytes now and then over a minute, however often the connection was remade.
        c.on_bytes(t0 + secs(10), 100);
        c.on_bytes(t0 + secs(40), 100);
        assert_eq!(c.check(t0 + secs(59), 1024), StallCheck::Fine);
        assert_eq!(c.check(t0 + secs(61), 1024), StallCheck::Stalled);
    }

    #[test]
    fn a_healthy_window_starts_the_next_one() {
        let t0 = Instant::now();
        let mut c = StallClock::new(t0);
        c.on_bytes(t0 + secs(55), 10_000_000);
        assert_eq!(c.check(t0 + secs(60), 1024), StallCheck::Healthy);
        assert_eq!(c.check(t0 + secs(90), 1024), StallCheck::Fine);
    }

    #[test]
    fn silence_is_cut_before_the_read_timeout() {
        let t0 = Instant::now();
        let mut c = StallClock::new(t0);
        c.on_bytes(t0 + secs(1), 5_000_000);
        assert_eq!(c.check(t0 + secs(30), 1024), StallCheck::Fine);
        assert_eq!(c.check(t0 + secs(41), 1024), StallCheck::Stalled);
        assert!(waiting_for_server(c.quiet(t0 + secs(31))));
    }

    #[test]
    fn waiting_on_our_own_limiter_is_not_a_stall() {
        let t0 = Instant::now();
        let mut c = StallClock::new(t0);
        c.on_bytes(t0 + secs(1), 500);
        // 70 s spent in the shared limiter's queue.
        c.excuse(secs(70), t0 + secs(71));
        assert!(c.quiet(t0 + secs(71)) < STALL_SILENCE_ABORT);
        assert_eq!(c.check(t0 + secs(71), 1024), StallCheck::Fine);
    }

    #[test]
    fn excuse_never_moves_a_clock_into_the_future() {
        let t0 = Instant::now();
        let mut c = StallClock::new(t0);
        c.excuse(secs(500), t0 + secs(10));
        assert_eq!(c.quiet(t0 + secs(10)), Duration::ZERO);
    }

    #[test]
    fn a_break_with_a_poor_window_counts_as_a_stall() {
        let t0 = Instant::now();
        let mut c = StallClock::new(t0);
        c.on_bytes(t0 + secs(1), 100);
        // Sends 100 bytes, then the connection closes, again and again.
        assert!(c.broken_is_stall(t0 + secs(5), 1024));
        // A fast connection that drops is an ordinary retry.
        c.on_bytes(t0 + secs(6), 5_000_000);
        assert!(!c.broken_is_stall(t0 + secs(7), 1024));
        // Past a full window the break is ordinary too.
        let d = StallClock::new(t0);
        assert!(!d.broken_is_stall(t0 + secs(61), 1024));
    }

    // ---- backups ----

    #[test]
    fn only_the_newest_three_backups_stay() {
        let names: Vec<String> = [
            "maglev-downloads.corrupt-100.json",
            "maglev-downloads.corrupt-500.json",
            "maglev-downloads.corrupt-300.json",
            "maglev-downloads.corrupt-400.json",
            "maglev-downloads.corrupt-200.json",
            "maglev-downloads.json",
            "other.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut del = backups_to_delete(&names, 3);
        del.sort();
        assert_eq!(del, vec!["maglev-downloads.corrupt-100.json", "maglev-downloads.corrupt-200.json"]);
        assert!(backups_to_delete(&names[..2], 3).is_empty());
    }

    #[test]
    fn discord_and_dropbox_links_are_secrets() {
        for u in [
            "https://cdn.discordapp.com/attachments/1/2/f.zip?ex=65&is=64&hm=abcdef",
            "https://www.dropbox.com/scl/fi/abc/f.zip?rlkey=xyz&dl=1",
        ] {
            assert!(has_secret_query(u), "{u}");
        }
        assert!(!has_secret_query("https://x.test/f.zip?dl=1&hmm=2"));
    }
}
