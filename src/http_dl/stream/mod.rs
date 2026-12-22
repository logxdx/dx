//! Saving HLS and DASH streams.
//!
//! - `hls`: the m3u8 parser (hand written, line based).
//! - `dash`: the MPD reader (`roxmltree`).
//! - `plan`: pure decisions: variant order, size estimates, file names, where to resume.
//! - `fetch`: the requests (same client as every download) and AES-128 decryption.
//!
//! This file holds the types they share and the two async entry points, `probe` and `resolve`, which only fetch a
//! playlist or two and hand the text to the pure parsers. The transfer itself lives in `driver/stream_run.rs`.
//!
//! Nothing here logs a link, and no key ever leaves memory.

pub mod dash;
pub mod fetch;
pub mod hls;
pub mod live;
pub mod plan;

pub use plan::StreamProbe;

use serde::{Deserialize, Serialize};

use crate::error::{
    ErrorCode, STREAM_LIVE_MSG, STREAM_PROTECTED_MSG, STREAM_UNSUPPORTED_MSG,
};

/// A playlist (m3u8 or MPD) larger than this is refused.
pub const MAX_PLAYLIST_BYTES: u64 = 2 * 1024 * 1024;
/// More segments than this in one track is refused.
pub const MAX_SEGMENTS: usize = 20_000;
/// The most segments the Video stream chunks setting may ask for at once; they are written strictly in order.
pub const MAX_IN_FLIGHT: usize = 12;
/// Segments fetched at once when the setting was never changed.
pub const DEFAULT_IN_FLIGHT: usize = 6;
/// One segment is held in memory while it is fetched. A bigger one is refused (`STREAM_UNSUPPORTED`).
pub const MAX_SEGMENT_BYTES: u64 = 48 * 1024 * 1024;
/// Every in-flight segment is a whole `Vec` in memory (and a finished one waits there for the ones before it), so
/// twelve at the 48 MiB cap would be 576 MiB. Each chunk of the count brings this much to the byte budget. A segment
/// is usually 2 to 8 MiB (a joined pair's chunk is `PART_CHUNK`, 8 MiB), so 16 MiB per chunk leaves room for all of
/// them at their usual size, and the default of six gets the 96 MiB this fetcher always had.
pub const IN_FLIGHT_BYTES_PER_CHUNK: u64 = 16 * 1024 * 1024;
/// The hard cap on the bytes of the segments being fetched together, whatever the count: twelve chunks get 192 MiB.
/// That is the most one stream may hold, and it only fills when the segments are large: at 8 MiB each, twelve in
/// flight weigh 96 MiB. The cap stays far under what the 48 MiB per-segment limit would allow (576 MiB).
pub const MAX_IN_FLIGHT_BYTES: u64 = 192 * 1024 * 1024;

/// The byte budget for `chunks` segments in flight.
pub fn in_flight_bytes_cap(chunks: u32) -> u64 {
    (u64::from(chunks.clamp(1, MAX_IN_FLIGHT as u32)) * IN_FLIGHT_BYTES_PER_CHUNK).min(MAX_IN_FLIGHT_BYTES)
}
/// What a segment of unannounced size is assumed to weigh until a real one has been seen in its track.
pub const UNKNOWN_SEGMENT_BYTES: u64 = 8 * 1024 * 1024;

/// How much memory a segment about to be fetched is expected to take: its announced range, else the biggest segment
/// seen so far in the track (at least `UNKNOWN_SEGMENT_BYTES`). Only an estimate, used to decide how many requests to
/// open; `ByteBudget` counts the real bodies and holds the cap.
pub fn segment_weight(range: Option<(u64, u64)>, biggest_seen: u64) -> u64 {
    match range {
        Some((_, len)) => len.min(MAX_SEGMENT_BYTES),
        None => biggest_seen.clamp(UNKNOWN_SEGMENT_BYTES, MAX_SEGMENT_BYTES),
    }
}

/// True when another segment of `next` bytes may start beside the ones in flight (`weights`), with `chunks` the
/// stream's setting (pulled into 1 to 12).
pub fn may_start(weights: &[u64], next: u64, chunks: u32) -> bool {
    if weights.is_empty() {
        return true;
    }
    let chunks = chunks.clamp(1, MAX_IN_FLIGHT as u32);
    weights.len() < chunks as usize && weights.iter().sum::<u64>().saturating_add(next) <= in_flight_bytes_cap(chunks)
}

/// The bytes the segments of one track hold in memory, counted from what each body really is, not from estimates.
///
/// `may_start` decides from estimates how many requests to open, and an estimate can be wrong: a segment with no byte
/// range is guessed at 8 MiB until one is seen, yet may be up to `MAX_SEGMENT_BYTES`. Before a body is read, its
/// segment takes its whole size here (the size its range or `Content-Length` states, else the 48 MiB limit) and keeps
/// it until it is written. A segment that would pass the cap waits, its connection open.
///
/// Segments are written strictly in order, so a waiting front segment could never be let through by the later ones
/// it waits behind. The front never waits; instead, a later segment takes its bytes only if, for every earlier
/// segment k, k's size plus what the segments after k hold stays within the cap. Whichever segment is front next
/// then has room to finish, so the total never passes the cap (or one segment alone, when the cap is smaller than a
/// segment may be) and the fetch never deadlocks.
pub struct ByteBudget {
    cap: u64,
    segs: parking_lot::Mutex<std::collections::BTreeMap<usize, BudgetSeg>>,
    freed: tokio::sync::Notify,
}

#[derive(Debug, Clone, Copy, Default)]
struct BudgetSeg {
    /// Its size once known (a byte range, or the reply's `Content-Length`); unknown counts as `MAX_SEGMENT_BYTES`.
    size: Option<u64>,
    /// What it took; 0 until its body may be read.
    held: u64,
}

impl BudgetSeg {
    fn worst(&self) -> u64 {
        if self.held > 0 {
            self.held
        } else {
            self.size.unwrap_or(MAX_SEGMENT_BYTES)
        }
    }
}

impl ByteBudget {
    pub fn new(cap: u64) -> ByteBudget {
        ByteBudget { cap, segs: parking_lot::Mutex::new(Default::default()), freed: tokio::sync::Notify::new() }
    }

    /// Segment `seq` is about to be requested; `size` when its range states it. Segments are opened in order.
    pub fn open(&self, seq: usize, size: Option<u64>) {
        self.segs.lock().insert(seq, BudgetSeg { size, held: 0 });
    }

    /// Takes `bytes` for segment `seq` if the rule above allows it now.
    pub fn try_take(&self, seq: usize, bytes: u64) -> bool {
        let mut segs = self.segs.lock();
        let ok = {
            let earlier: Vec<(usize, u64)> = segs.range(..seq).map(|(k, s)| (*k, s.worst())).collect();
            earlier.iter().all(|(k, worst)| {
                let after: u64 = segs.range(k + 1..).filter(|(i, _)| **i != seq).map(|(_, s)| s.held).sum();
                worst.saturating_add(after).saturating_add(bytes) <= self.cap
            })
        };
        let seg = segs.entry(seq).or_default();
        if ok {
            seg.held = bytes;
        } else {
            // Known now: the earlier segments' checks use the real size instead of the worst case.
            seg.size = Some(bytes);
        }
        ok
    }

    /// Waits until segment `seq` may hold `bytes`.
    pub async fn take(&self, seq: usize, bytes: u64) {
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if self.try_take(seq, bytes) {
                return;
            }
            freed.await;
        }
    }

    /// Segment `seq` was written (or dropped): its bytes are free.
    pub fn release(&self, seq: usize) {
        self.segs.lock().remove(&seq);
        self.freed.notify_waiters();
    }

    /// What the segments hold now.
    pub fn held(&self) -> u64 {
        self.segs.lock().values().map(|s| s.held).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Hls,
    Dash,
    /// Two plain files (video and audio) from a video site. Not a playlist.
    Parts,
}

/// `options.stream` of `nativeAddDownload`: which variant (and audio track) to save.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamSpec {
    pub kind: StreamKind,
    #[serde(alias = "variantId")]
    pub variant_id: String,
    #[serde(default, alias = "audioId")]
    pub audio_id: Option<String>,
    /// A query string added to every playlist, segment and key link of the stream (a site that signs each request,
    /// as yt-dlp's `extra_param_to_segment_url`).
    #[serde(default, alias = "segmentQuery")]
    pub segment_query: Option<String>,
    /// Added to every AES key link instead (yt-dlp's `extra_param_to_key_url`); keys get no query without it.
    #[serde(default, alias = "keyQuery")]
    pub key_query: Option<String>,
    /// Added to the media playlists a master lists; `segment_query` when unset.
    #[serde(default, alias = "playlistQuery")]
    pub playlist_query: Option<String>,
}

/// One file of `options.parts`: its link and, when the site states it exactly, its size in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PartLink {
    pub url: String,
    #[serde(default)]
    pub size: Option<u64>,
}

/// `options.parts` of `nativeAddDownload`: a video file and an audio file to join.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PartsSpec {
    pub video: PartLink,
    pub audio: PartLink,
}

/// Size of one ranged request when a part's size is known.
pub const PART_CHUNK: u64 = 8 * 1024 * 1024;

/// What a download record keeps about its stream. Nothing secret: ids and counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamRec {
    pub kind: StreamKind,
    pub variant_id: String,
    pub audio_id: Option<String>,
    #[serde(default)]
    pub segments_done: usize,
    #[serde(default)]
    pub segments_total: usize,
    /// Segments fetched at once for this stream (the Video stream chunks setting when it was added).
    #[serde(default = "default_chunks")]
    pub chunks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist_query: Option<String>,
}

fn default_chunks() -> u32 {
    DEFAULT_IN_FLIGHT as u32
}

impl StreamRec {
    pub fn spec(&self) -> StreamSpec {
        StreamSpec {
            kind: self.kind,
            variant_id: self.variant_id.clone(),
            audio_id: self.audio_id.clone(),
            segment_query: self.segment_query.clone(),
            key_query: self.key_query.clone(),
            playlist_query: self.playlist_query.clone(),
        }
    }
}

/// Why a stream can't be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamError {
    Protected,
    Live,
    Unsupported,
}

impl StreamError {
    pub fn code(&self) -> ErrorCode {
        match self {
            StreamError::Protected => ErrorCode::StreamProtected,
            StreamError::Live => ErrorCode::StreamLive,
            StreamError::Unsupported => ErrorCode::StreamUnsupported,
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            StreamError::Protected => STREAM_PROTECTED_MSG,
            StreamError::Live => STREAM_LIVE_MSG,
            StreamError::Unsupported => STREAM_UNSUPPORTED_MSG,
        }
    }
}

/// AES-128 key of a segment: where to get it and the IV (explicit, or derived from the media sequence number).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegKey {
    pub uri: String,
    pub iv: [u8; 16],
}

/// One thing to fetch: a segment, an init segment, or (DASH `SegmentBase`) a whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub url: String,
    /// `(offset, length)` of a byte range inside `url`.
    pub range: Option<(u64, u64)>,
    pub key: Option<SegKey>,
    /// A whole file that may be big: streamed to disk instead of held in memory. Never encrypted.
    pub whole_file: bool,
}

impl Segment {
    pub fn plain(url: String) -> Segment {
        Segment { url, range: None, key: None, whole_file: false }
    }
}

/// One track read from a media playlist or a DASH representation.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlan {
    pub init: Option<Segment>,
    pub segments: Vec<Segment>,
    pub duration_sec: f64,
    /// fMP4 / CMAF (has an init segment or `.m4s`-like names). Otherwise MPEG-TS.
    pub fmp4: bool,
}

impl MediaPlan {
    /// The init segment first, then the media segments.
    pub fn items(&self) -> Vec<Segment> {
        let mut v = Vec::with_capacity(self.segments.len() + 1);
        if let Some(i) = &self.init {
            v.push(i.clone());
        }
        v.extend(self.segments.iter().cloned());
        v
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackRole {
    /// One track holds everything (muxed audio).
    Main,
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackPlan {
    pub role: TrackRole,
    /// The init segment (when there is one) first.
    pub items: Vec<Segment>,
    pub fmp4: bool,
}

/// A stream ready to download: what to fetch, in which files.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub tracks: Vec<TrackPlan>,
    pub duration_sec: f64,
    pub est_bytes: Option<u64>,
    pub height: Option<u32>,
}

impl Resolved {
    /// Separate video and audio parts that Kotlin joins.
    pub fn mux_needed(&self) -> bool {
        self.tracks.len() > 1
    }

    /// One MPEG-TS track of an HLS stream: the only plan whose bytes would end as a `.ts` file. Kotlin rewraps it
    /// into an MP4 after the download (no re-encoding), and keeps the `.ts` when that can't be done.
    pub fn remuxable_ts(&self, kind: StreamKind) -> bool {
        kind == StreamKind::Hls && self.extension() == "ts"
    }

    /// `ts` only for a single MPEG-TS track; everything else ends up as `mp4`.
    pub fn extension(&self) -> &'static str {
        if self.mux_needed() || self.tracks.iter().any(|t| t.fmp4) {
            "mp4"
        } else {
            "ts"
        }
    }

    pub fn total_items(&self) -> usize {
        self.tracks.iter().map(|t| t.items.len()).sum()
    }

    /// What an audio-only save needs of this stream. Kotlin reads the sound out of the one `<name>.part` file, so a
    /// stream with a picture track and a separate sound track keeps only the sound, as the one track (`Main`, the
    /// part file name Kotlin looks for). A single track stays whole: one that holds picture and sound together is
    /// read for its sound afterwards. The picture's height and the size estimate are dropped, because neither
    /// describes the sound alone and the file name must not claim a height.
    pub fn audio_only(mut self) -> Resolved {
        if self.tracks.len() > 1 {
            if let Some(i) = self.tracks.iter().position(|t| t.role == TrackRole::Audio) {
                let mut t = self.tracks.swap_remove(i);
                t.role = TrackRole::Main;
                self.tracks = vec![t];
                self.est_bytes = None;
            }
        }
        self.height = None;
        self
    }
}

/// The requests for one plain file: ranged chunks when the size is known, else one streamed whole file.
fn part_items(url: &str, size: Option<u64>) -> Vec<Segment> {
    match size {
        Some(total) if total > 0 && (total.div_ceil(PART_CHUNK) as usize) <= MAX_SEGMENTS => (0..total.div_ceil(PART_CHUNK))
            .map(|i| {
                let offset = i * PART_CHUNK;
                Segment { url: url.to_string(), range: Some((offset, PART_CHUNK.min(total - offset))), key: None, whole_file: false }
            })
            .collect(),
        _ => vec![Segment { url: url.to_string(), range: None, key: None, whole_file: true }],
    }
}

/// The download plan of `options.parts`: a video track and an audio track, joined by Kotlin afterwards.
/// `video_url` is the link the download was added with. No request is made.
pub fn parts_resolved(video_url: &str, parts: &PartsSpec) -> Resolved {
    let est_bytes = match (parts.video.size, parts.audio.size) {
        (Some(v), Some(a)) => Some(v + a),
        _ => None,
    };
    Resolved {
        tracks: vec![
            TrackPlan { role: TrackRole::Video, items: part_items(video_url, parts.video.size), fmp4: true },
            TrackPlan { role: TrackRole::Audio, items: part_items(&parts.audio.url, parts.audio.size), fmp4: true },
        ],
        duration_sec: 0.0,
        est_bytes,
        height: None,
    }
}

/// `rel` resolved against `base`. `None` when either is not a valid link.
pub fn resolve_url(base: &str, rel: &str) -> Option<String> {
    let b = reqwest::Url::parse(base).ok()?;
    b.join(rel.trim()).ok().map(|u| u.to_string())
}

pub fn is_http(url: &str) -> bool {
    let l = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// What `probe` could not do.
#[derive(Debug)]
pub enum ResolveFail {
    Fetch(fetch::FetchFail),
    Stream(StreamError),
}

impl From<fetch::FetchFail> for ResolveFail {
    fn from(f: fetch::FetchFail) -> Self {
        ResolveFail::Fetch(f)
    }
}

impl From<StreamError> for ResolveFail {
    fn from(e: StreamError) -> Self {
        ResolveFail::Stream(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detected {
    Hls,
    Dash,
}

/// HLS starts with `#EXTM3U`; a DASH manifest has an `<MPD` element near the top.
pub fn detect(text: &str) -> Result<Detected, StreamError> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with("#EXTM3U") {
        return Ok(Detected::Hls);
    }
    if t.starts_with('<') && t.get(..t.len().min(4096)).map(|h| h.contains("<MPD")).unwrap_or(false) {
        return Ok(Detected::Dash);
    }
    Err(StreamError::Unsupported)
}

fn media_of(doc: hls::Doc) -> Result<MediaPlan, StreamError> {
    match doc {
        hls::Doc::Media(m) => Ok(m),
        // Nested playlists go one level deep only.
        hls::Doc::Master(_) => Err(StreamError::Unsupported),
    }
}

async fn fetch_media(ctx: &fetch::ReqCtx, url: &str) -> Result<MediaPlan, ResolveFail> {
    let (text, final_url) = fetch::fetch_text(ctx, url).await?;
    Ok(media_of(hls::parse(&text, &final_url)?)?)
}

fn track_of(role: TrackRole, plan: &MediaPlan) -> TrackPlan {
    TrackPlan { role, items: plan.items(), fmp4: plan.fmp4 }
}

/// Reads the link the user is about to save: kinds, qualities, audio tracks, estimates.
/// `playlist_query` is added to the media playlist read from a master (a site that signs each playlist request).
pub async fn probe(ctx: &fetch::ReqCtx, url: &str, playlist_query: &str) -> Result<plan::StreamProbe, ResolveFail> {
    let (text, final_url) = fetch::fetch_text_master(ctx, url).await?;
    match detect(&text)? {
        Detected::Hls if !matches!(hls::parse(&text, &final_url), Err(StreamError::Live)) => match hls::parse(&text, &final_url)? {
            hls::Doc::Master(m) => {
                // One media playlist is read for the length (and to refuse a live or encrypted stream early).
                let best = plan::best_hls_variant(&m).ok_or(StreamError::Unsupported)?;
                match fetch_media(ctx, &with_query(&best.uri, playlist_query)).await {
                    Ok(media) => Ok(plan::probe_hls_master(&m, media.duration_sec)),
                    // A live stream: its variants are listed (no length) so one can be picked and recorded.
                    Err(ResolveFail::Stream(StreamError::Live)) => {
                        let mut p = plan::probe_hls_master(&m, 0.0);
                        p.live = true;
                        Ok(p)
                    }
                    Err(e) => Err(e),
                }
            }
            hls::Doc::Media(p) => Ok(plan::probe_hls_media(&p)),
        },
        Detected::Hls => {
            // A live media playlist given directly: one variant, no length.
            let w = hls::parse_live(&text, &final_url)?;
            let mut p = plan::probe_hls_media(&w.plan);
            p.duration_sec = 0.0;
            p.live = true;
            Ok(p)
        }
        Detected::Dash => {
            let d = dash::parse(&text, &final_url)?;
            Ok(plan::probe_dash(&d))
        }
    }
}

/// Reads the playlists again for the variant (and audio track) the download was added with.
pub async fn resolve(ctx: &fetch::ReqCtx, url: &str, spec: &StreamSpec) -> Result<Resolved, ResolveFail> {
    let mut r = resolve_plain(ctx, url, spec).await?;
    let seg = spec.segment_query.as_deref().unwrap_or("");
    let key = spec.key_query.as_deref().unwrap_or("");
    if !seg.is_empty() || !key.is_empty() {
        for t in &mut r.tracks {
            for item in &mut t.items {
                item.url = with_query(&item.url, seg);
                if let Some(k) = &mut item.key {
                    k.uri = with_query(&k.uri, key);
                }
            }
        }
    }
    Ok(r)
}

/// `url` with `q` added to its query (before any `#fragment`).
pub fn with_query(url: &str, q: &str) -> String {
    let q = q.trim_start_matches(['?', '&']);
    if q.is_empty() || url.starts_with("data:") {
        return url.to_string();
    }
    let (base, frag) = match url.find('#') {
        Some(i) => (&url[..i], &url[i..]),
        None => (url, ""),
    };
    let sep = if base.contains('?') { if base.ends_with(['?', '&']) { "" } else { "&" } } else { "?" };
    format!("{base}{sep}{q}{frag}")
}

async fn resolve_plain(ctx: &fetch::ReqCtx, url: &str, spec: &StreamSpec) -> Result<Resolved, ResolveFail> {
    let q = spec.playlist_query.as_deref().or(spec.segment_query.as_deref()).unwrap_or("");
    let (text, final_url) = fetch::fetch_text_master(ctx, url).await?;
    let found = detect(&text)?;
    let want = match found {
        Detected::Hls => StreamKind::Hls,
        Detected::Dash => StreamKind::Dash,
    };
    if want != spec.kind {
        return Err(StreamError::Unsupported.into());
    }
    match found {
        Detected::Hls => match hls::parse(&text, &final_url)? {
            hls::Doc::Master(m) => {
                let sel = plan::select_hls(&m, spec)?;
                let video = fetch_media(ctx, &with_query(&sel.video_uri, q)).await?;
                let mut tracks = Vec::new();
                let mut est = plan::est_bytes(sel.bandwidth, video.duration_sec);
                match &sel.audio_uri {
                    Some(a) => {
                        let audio = fetch_media(ctx, &with_query(a, q)).await?;
                        tracks.push(track_of(TrackRole::Video, &video));
                        tracks.push(track_of(TrackRole::Audio, &audio));
                        // The variant's bandwidth already counts its audio group.
                        est = est.or_else(|| plan::est_bytes(sel.bandwidth, audio.duration_sec));
                    }
                    None => tracks.push(track_of(TrackRole::Main, &video)),
                }
                Ok(Resolved { tracks, duration_sec: video.duration_sec, est_bytes: est, height: sel.height })
            }
            hls::Doc::Media(p) => {
                if spec.variant_id != plan::SINGLE_VARIANT_ID {
                    return Err(StreamError::Unsupported.into());
                }
                Ok(Resolved {
                    tracks: vec![track_of(TrackRole::Main, &p)],
                    duration_sec: p.duration_sec,
                    est_bytes: None,
                    height: None,
                })
            }
        },
        Detected::Dash => {
            let d = dash::parse(&text, &final_url)?;
            let (video, audio) = plan::select_dash(&d, spec)?;
            let vp = video.plan()?;
            let mut tracks = Vec::new();
            let mut est = plan::est_bytes(video.bandwidth, d.duration_sec);
            match audio {
                Some(a) => {
                    let ap = a.plan()?;
                    tracks.push(track_of(TrackRole::Video, &vp));
                    tracks.push(track_of(TrackRole::Audio, &ap));
                    if let (Some(v), Some(x)) = (est, plan::est_bytes(a.bandwidth, d.duration_sec)) {
                        est = Some(v + x);
                    }
                }
                None => tracks.push(track_of(TrackRole::Main, &vp)),
            }
            Ok(Resolved { tracks, duration_sec: d.duration_sec, est_bytes: est, height: video.height })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_segment_query_joins_any_link() {
        assert_eq!(with_query("https://a.test/s.ts", "sig=1&e=2"), "https://a.test/s.ts?sig=1&e=2");
        assert_eq!(with_query("https://a.test/s.ts?x=1", "?sig=1"), "https://a.test/s.ts?x=1&sig=1");
        assert_eq!(with_query("https://a.test/s.ts?", "sig=1"), "https://a.test/s.ts?sig=1");
        assert_eq!(with_query("https://a.test/s.ts#t", "sig=1"), "https://a.test/s.ts?sig=1#t");
        assert_eq!(with_query("https://a.test/s.ts", ""), "https://a.test/s.ts");
        let s: StreamSpec = serde_json::from_str(r#"{"kind":"hls","variant_id":"v","segment_query":"a=b"}"#).unwrap();
        assert_eq!(s.segment_query.as_deref(), Some("a=b"));
    }

    #[test]
    fn an_old_stream_record_with_no_chunk_count_reads_six() {
        let r: StreamRec = serde_json::from_str(r#"{"kind":"hls","variant_id":"v1","audio_id":null}"#).unwrap();
        assert_eq!(r.chunks, 6);
    }

    #[test]
    fn in_flight_segments_stay_under_the_count_and_the_byte_cap() {
        let small = UNKNOWN_SEGMENT_BYTES;
        for chunks in [1u32, 3, 6, 9, 12] {
            let mut w: Vec<u64> = Vec::new();
            while may_start(&w, small, chunks) {
                w.push(small);
            }
            assert_eq!(w.len(), chunks as usize, "small segments fill the count of {chunks}");
            // Huge segments: the byte cap stops them before the count, but one always runs.
            let mut w: Vec<u64> = Vec::new();
            while may_start(&w, MAX_SEGMENT_BYTES, chunks) {
                w.push(MAX_SEGMENT_BYTES);
            }
            assert_eq!(w.len() as u64, (in_flight_bytes_cap(chunks) / MAX_SEGMENT_BYTES).clamp(1, u64::from(chunks)));
            assert!(w.len() == 1 || w.iter().sum::<u64>() <= in_flight_bytes_cap(chunks));
        }
        assert_eq!(in_flight_bytes_cap(6), 96 * 1024 * 1024, "the default keeps today's 96 MiB");
        assert_eq!(in_flight_bytes_cap(12), MAX_IN_FLIGHT_BYTES);
        assert_eq!(in_flight_bytes_cap(99), MAX_IN_FLIGHT_BYTES, "a count past 12 is pulled to 12");
        assert_eq!(in_flight_bytes_cap(0), IN_FLIGHT_BYTES_PER_CHUNK, "0 is pulled to 1");
        assert!(may_start(&[], MAX_SEGMENT_BYTES, 1));
        // An announced range is the weight; an unannounced one follows the biggest seen.
        assert_eq!(segment_weight(Some((0, 1000)), 0), 1000);
        assert_eq!(segment_weight(None, 0), UNKNOWN_SEGMENT_BYTES);
        assert_eq!(segment_weight(None, 30 * 1024 * 1024), 30 * 1024 * 1024);
        assert_eq!(segment_weight(None, u64::MAX), MAX_SEGMENT_BYTES);
    }

    // Twelve segments with no byte range, each as big as a segment may be: the estimates would let all twelve start
    // (8 MiB each), but the bytes they hold never pass the 192 MiB cap, and they all finish in order.
    #[tokio::test]
    async fn twelve_unknown_size_segments_never_pass_the_cap() {
        let cap = in_flight_bytes_cap(12);
        assert_eq!(cap, MAX_IN_FLIGHT_BYTES);
        let mut w: Vec<u64> = Vec::new();
        while may_start(&w, segment_weight(None, 0), 12) {
            w.push(segment_weight(None, 0));
        }
        assert_eq!(w.len(), 12, "the estimates alone open all twelve");

        let b = std::sync::Arc::new(ByteBudget::new(cap));
        for seq in 0..12 {
            b.open(seq, None);
        }
        // Every later segment asks first, the front last: the front must still get through.
        let mut tasks = Vec::new();
        for seq in (0..12).rev() {
            let mine = b.clone();
            tasks.push((seq, tokio::spawn(async move { mine.take(seq, MAX_SEGMENT_BYTES).await })));
            tokio::task::yield_now().await;
            assert!(b.held() <= cap, "{} held after segment {seq} asked", b.held());
        }
        let mut written = 0;
        while written < 12 {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            assert!(b.held() <= cap, "{} held", b.held());
            let front = tasks.iter().position(|(s, _)| *s == written).unwrap();
            let (_, t) = tasks.remove(front);
            tokio::time::timeout(std::time::Duration::from_secs(5), t).await.expect("the front never waits").unwrap();
            b.release(written);
            written += 1;
        }
        assert_eq!(b.held(), 0);
    }

    // At the default of six, segments of a usual size all read at once: the real-byte budget costs nothing there.
    #[test]
    fn six_usual_segments_all_read_at_once() {
        let b = ByteBudget::new(in_flight_bytes_cap(DEFAULT_IN_FLIGHT as u32));
        for seq in 0..6 {
            b.open(seq, None);
        }
        for seq in (0..6).rev() {
            assert!(b.try_take(seq, 8 * 1024 * 1024), "segment {seq}");
        }
        assert_eq!(b.held(), 48 * 1024 * 1024);
        // With sizes the replies do not state, the cap holds: the front plus one more at 48 MiB each.
        let b = ByteBudget::new(in_flight_bytes_cap(DEFAULT_IN_FLIGHT as u32));
        for seq in 0..6 {
            b.open(seq, None);
        }
        let took: Vec<bool> = (0..6).map(|seq| b.try_take(seq, MAX_SEGMENT_BYTES)).collect();
        assert_eq!(took, vec![true, true, false, false, false, false]);
        assert!(b.held() <= in_flight_bytes_cap(DEFAULT_IN_FLIGHT as u32));
    }

    #[test]
    fn detects_the_two_kinds() {
        assert_eq!(detect("#EXTM3U\n#EXTINF:1,\na.ts"), Ok(Detected::Hls));
        assert_eq!(detect("\u{feff}#EXTM3U\n"), Ok(Detected::Hls));
        assert_eq!(detect("<?xml version=\"1.0\"?>\n<MPD type=\"static\"></MPD>"), Ok(Detected::Dash));
        assert_eq!(detect("<html></html>"), Err(StreamError::Unsupported));
        assert_eq!(detect("hello"), Err(StreamError::Unsupported));
    }

    #[test]
    fn resolves_relative_links() {
        assert_eq!(resolve_url("https://a.test/x/y.m3u8", "z.ts").as_deref(), Some("https://a.test/x/z.ts"));
        assert_eq!(resolve_url("https://a.test/x/y.m3u8", "/z.ts").as_deref(), Some("https://a.test/z.ts"));
        assert_eq!(resolve_url("https://a.test/x/y.m3u8", "https://b.test/q.ts").as_deref(), Some("https://b.test/q.ts"));
        assert_eq!(resolve_url("https://a.test/x/y.m3u8", "../k.key").as_deref(), Some("https://a.test/k.key"));
        assert!(resolve_url("not a url", "z").is_none());
    }

    #[test]
    fn http_check() {
        assert!(is_http("https://a.test/k"));
        assert!(is_http("HTTP://a.test/k"));
        assert!(!is_http("skd://key"));
        assert!(!is_http("data:text/plain;base64,AAAA"));
    }

    #[test]
    fn stream_errors_carry_the_contract_copy() {
        assert_eq!(StreamError::Protected.code(), ErrorCode::StreamProtected);
        assert_eq!(StreamError::Live.message(), "This is a live stream. Maglev can only save videos that have an end.");
        assert_eq!(StreamError::Unsupported.message(), "Maglev can't save this kind of stream yet.");
    }

    #[test]
    fn extension_follows_the_tracks() {
        let seg = Segment::plain("https://a.test/a".into());
        let t = |role, fmp4| TrackPlan { role, items: vec![seg.clone()], fmp4 };
        let one_ts = Resolved { tracks: vec![t(TrackRole::Main, false)], duration_sec: 1.0, est_bytes: None, height: None };
        assert_eq!(one_ts.extension(), "ts");
        assert!(!one_ts.mux_needed());
        let one_mp4 = Resolved { tracks: vec![t(TrackRole::Main, true)], ..one_ts.clone() };
        assert_eq!(one_mp4.extension(), "mp4");
        let two = Resolved { tracks: vec![t(TrackRole::Video, false), t(TrackRole::Audio, false)], ..one_ts.clone() };
        assert_eq!(two.extension(), "mp4");
        assert!(two.mux_needed());
        assert_eq!(two.total_items(), 2);
    }

    #[test]
    fn only_a_single_ts_track_of_an_hls_stream_is_rewrapped() {
        let main = Resolved {
            tracks: vec![TrackPlan { role: TrackRole::Main, items: vec![Segment::plain("https://a.test/a.ts".into())], fmp4: false }],
            duration_sec: 1.0,
            est_bytes: None,
            height: None,
        };
        assert!(main.remuxable_ts(StreamKind::Hls));
        // The download itself is unchanged: one `<name>.part`, no join of separate parts.
        assert!(!main.mux_needed());
        assert_eq!(plan::part_file_name("Film.mp4", main.tracks[0].role), "Film.mp4.part");
        assert!(!main.remuxable_ts(StreamKind::Dash));
        assert!(!main.remuxable_ts(StreamKind::Parts));
        let mut fmp4 = main.clone();
        fmp4.tracks[0].fmp4 = true;
        assert!(!fmp4.remuxable_ts(StreamKind::Hls));
        let mut separate = main;
        separate.tracks[0].role = TrackRole::Video;
        separate.tracks.push(TrackPlan { role: TrackRole::Audio, items: vec![], fmp4: false });
        assert!(!separate.remuxable_ts(StreamKind::Hls));
    }

    #[test]
    fn an_audio_save_keeps_only_the_sound_as_the_one_part_file() {
        let seg = Segment::plain("https://a.test/a".into());
        let t = |role, fmp4| TrackPlan { role, items: vec![seg.clone(), seg.clone()], fmp4 };
        let split = Resolved {
            tracks: vec![t(TrackRole::Video, true), t(TrackRole::Audio, true)],
            duration_sec: 9.0,
            est_bytes: Some(1000),
            height: Some(720),
        };
        let a = split.audio_only();
        assert_eq!(a.tracks.len(), 1);
        assert_eq!(a.tracks[0].role, TrackRole::Main);
        assert!(!a.mux_needed());
        assert_eq!((a.height, a.est_bytes), (None, None));
        // One track stays whole (muxed sound, or an audio-only playlist), minus the picture height.
        let one = Resolved { tracks: vec![t(TrackRole::Main, false)], duration_sec: 9.0, est_bytes: Some(500), height: Some(480) };
        let b = one.audio_only();
        assert_eq!((b.tracks.len(), b.est_bytes, b.height), (1, Some(500), None));
        // Two tracks with no sound track are left alone: Kotlin then reports a video with no sound.
        let silent = Resolved { tracks: vec![t(TrackRole::Video, true), t(TrackRole::Video, true)], duration_sec: 1.0, est_bytes: None, height: None };
        assert_eq!(silent.audio_only().tracks.len(), 2);
    }

    #[test]
    fn parts_options_parse_with_or_without_sizes() {
        let p: PartsSpec = serde_json::from_str(
            r#"{"video":{"url":"https://v.test/v","size":20000000},"audio":{"url":"https://a.test/a","headers":{"X":"y"}}}"#,
        )
        .unwrap();
        assert_eq!(p.video.size, Some(20_000_000));
        assert_eq!(p.audio.size, None);
        assert!(serde_json::from_str::<PartsSpec>(r#"{"video":{"url":"https://v.test/v"}}"#).is_err());
        assert_eq!(serde_json::from_str::<StreamKind>("\"parts\"").unwrap(), StreamKind::Parts);
    }

    #[test]
    fn parts_become_ranged_chunks_or_one_whole_file() {
        let p = PartsSpec {
            video: PartLink { url: "https://v.test/v".into(), size: Some(PART_CHUNK * 2 + 5) },
            audio: PartLink { url: "https://a.test/a".into(), size: None },
        };
        let r = parts_resolved("https://v.test/v", &p);
        assert!(r.mux_needed());
        assert_eq!(r.extension(), "mp4");
        assert_eq!(r.tracks[0].role, TrackRole::Video);
        assert_eq!(r.tracks[1].role, TrackRole::Audio);
        let ranges: Vec<_> = r.tracks[0].items.iter().map(|s| s.range).collect();
        assert_eq!(ranges, vec![Some((0, PART_CHUNK)), Some((PART_CHUNK, PART_CHUNK)), Some((PART_CHUNK * 2, 5))]);
        assert_eq!(r.tracks[1].items.len(), 1);
        assert!(r.tracks[1].items[0].whole_file);
        assert_eq!(r.tracks[1].items[0].url, "https://a.test/a");
        assert_eq!(r.est_bytes, None);
        let both = PartsSpec { audio: PartLink { url: "https://a.test/a".into(), size: Some(100) }, ..p };
        assert_eq!(parts_resolved("https://v.test/v", &both).est_bytes, Some(PART_CHUNK * 2 + 105));
    }
}
