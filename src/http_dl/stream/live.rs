//! Recording a live HLS stream: the media playlist (or the video and audio playlists a master picks) is read again
//! and again, and each segment not saved yet is appended to its track's file, from a few segments behind the live
//! edge (as ffmpeg starts) until the playlist ends (`#EXT-X-ENDLIST`), the caller's deadline or its stop flag. AES-128
//! segments are decrypted; the signing queries of the stream spec are added as for a saved stream. What is written
//! is a playable MPEG-TS or fragmented MP4 track at every moment, so stopping at any time keeps what was recorded.

use super::fetch::{self, FetchFail, ReqCtx};
use super::{hls, plan, with_query, Segment, StreamSpec};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// When a recording stops before its stream ends.
pub struct LiveStop<'a> {
    pub flag: &'a AtomicBool,
    pub deadline: Option<Instant>,
}

impl LiveStop<'_> {
    fn now(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.deadline.is_some_and(|d| Instant::now() >= d)
    }
}

/// One recorded track.
#[derive(Debug, Clone, Serialize)]
pub struct LiveTrack {
    pub path: PathBuf,
    pub fmp4: bool,
    pub segments: u64,
    pub bytes: u64,
    /// Segments that could not be fetched (twice) and are missing from the recording.
    pub skipped: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveOut {
    pub tracks: Vec<LiveTrack>,
    /// The stream ended by itself (its playlist got `#EXT-X-ENDLIST`); false when stopped.
    pub ended: bool,
    pub seconds: f64,
}

/// A segment is at most this big.
const SEG_CAP: u64 = 256 << 20;
/// How many segments behind the live edge a recording starts (ffmpeg's default `live_start_index`).
const START_BEHIND: usize = 3;
/// Playlist reads in a row that may fail before the recording gives up (or ends, when it has something).
const MAX_MISSES: u32 = 6;

fn fail(e: FetchFail) -> String {
    match e {
        FetchFail::Status(s, _) => format!("the server answered {s}"),
        FetchFail::Send(s) => format!("could not connect ({s:?})"),
        FetchFail::Body(e) => format!("the connection broke ({e})"),
        FetchFail::Short => "the server sent less than it promised".into(),
        FetchFail::TooBig => "a segment is too big".into(),
        FetchFail::RangeIgnored => "the server ignored a byte range".into(),
        FetchFail::Sink(e) => format!("could not write ({e})"),
    }
}

/// Records `url` (a master or a media playlist) into `<out_base>.live<N>.<ts|mp4>`, one file per track.
pub async fn record(ctx: &ReqCtx, url: &str, spec: &StreamSpec, out_base: &Path, stop: &LiveStop<'_>, bytes: &AtomicU64) -> Result<LiveOut, String> {
    let (text, final_url) = fetch::fetch_text_master(ctx, url).await.map_err(fail)?;
    let pq = spec.playlist_query.as_deref().or(spec.segment_query.as_deref()).unwrap_or("");
    let mut playlists = Vec::new();
    match hls::parse(&text, &final_url) {
        Ok(hls::Doc::Master(m)) => {
            let sel = plan::select_hls(&m, spec).map_err(|e| e.message().to_string())?;
            playlists.push(with_query(&sel.video_uri, pq));
            if let Some(a) = sel.audio_uri {
                playlists.push(with_query(&a, pq));
            }
        }
        // A media playlist itself (live or not).
        _ => playlists.push(final_url),
    }
    let started = Instant::now();
    let ended = AtomicBool::new(false);
    let runs = playlists.iter().enumerate().map(|(i, p)| record_track(ctx, p, spec, out_base, i, stop, bytes, &ended));
    let mut tracks = Vec::new();
    for r in futures::future::join_all(runs).await {
        tracks.push(r?);
    }
    if tracks.iter().all(|t| t.segments == 0) {
        for t in &tracks {
            let _ = std::fs::remove_file(&t.path);
        }
        return Err("no segment of the live stream could be recorded".into());
    }
    Ok(LiveOut { tracks, ended: ended.load(Ordering::Relaxed), seconds: started.elapsed().as_secs_f64() })
}

async fn fetch_seg(ctx: &ReqCtx, seg: &Segment, spec: &StreamSpec, keys: &mut HashMap<String, [u8; 16]>) -> Result<Vec<u8>, String> {
    let url = with_query(&seg.url, spec.segment_query.as_deref().unwrap_or(""));
    let data = fetch::fetch_vec(ctx, &url, seg.range, SEG_CAP).await.map_err(fail)?;
    let Some(k) = &seg.key else { return Ok(data) };
    let key = match keys.get(&k.uri) {
        Some(key) => *key,
        None => {
            let ku = with_query(&k.uri, spec.key_query.as_deref().unwrap_or(""));
            let raw = fetch::fetch_vec(ctx, &ku, None, 64).await.map_err(fail)?;
            let key: [u8; 16] = raw.as_slice().try_into().map_err(|_| "the stream's AES key is not 16 bytes".to_string())?;
            keys.insert(k.uri.clone(), key);
            key
        }
    };
    fetch::decrypt_aes128_cbc(&key, &k.iv, &data).map_err(|e| e.message().to_string())
}

#[allow(clippy::too_many_arguments)]
async fn record_track(
    ctx: &ReqCtx,
    url: &str,
    spec: &StreamSpec,
    out_base: &Path,
    index: usize,
    stop: &LiveStop<'_>,
    bytes: &AtomicU64,
    ended: &AtomicBool,
) -> Result<LiveTrack, String> {
    let mut path: Option<PathBuf> = None;
    let mut file: Option<tokio::fs::File> = None;
    let mut keys = HashMap::new();
    let (mut next, mut misses) = (None::<u64>, 0u32);
    let (mut segments, mut total, mut skipped, mut fmp4) = (0u64, 0u64, 0u64, false);
    while !stop.now() && !ended.load(Ordering::Relaxed) {
        let read = match fetch::fetch_text(ctx, url).await {
            Ok((text, final_url)) => hls::parse_live(&text, &final_url).map_err(|e| e.message().to_string()),
            Err(e) => Err(fail(e)),
        };
        let w = match read {
            Ok(w) => {
                misses = 0;
                w
            }
            Err(e) => {
                misses += 1;
                if misses >= MAX_MISSES {
                    if segments > 0 {
                        break;
                    }
                    return Err(format!("the live playlist can't be read: {e}"));
                }
                sleep_unless_stopped(Duration::from_secs(2), stop).await;
                continue;
            }
        };
        if file.is_none() {
            fmp4 = w.plan.fmp4;
            let p = out_base.with_extension(format!("live{index}.{}", if fmp4 { "mp4" } else { "ts" }));
            let mut f = tokio::fs::File::create(&p).await.map_err(|e| format!("can't write {}: {e}", p.display()))?;
            if let Some(init) = &w.plan.init {
                let b = fetch_seg(ctx, init, spec, &mut keys).await?;
                f.write_all(&b).await.map_err(|e| e.to_string())?;
                total += b.len() as u64;
            }
            file = Some(f);
            path = Some(p);
        }
        let f = file.as_mut().expect("opened above");
        let n = w.plan.segments.len();
        let from = next.unwrap_or(if w.ended { w.first_seq } else { w.first_seq + n.saturating_sub(START_BEHIND) as u64 });
        for (i, seg) in w.plan.segments.iter().enumerate() {
            let seq = w.first_seq + i as u64;
            if seq < from {
                continue;
            }
            if stop.now() {
                break;
            }
            let got = match fetch_seg(ctx, seg, spec, &mut keys).await {
                Ok(b) => Ok(b),
                Err(_) => fetch_seg(ctx, seg, spec, &mut keys).await,
            };
            match got {
                Ok(b) => {
                    f.write_all(&b).await.map_err(|e| e.to_string())?;
                    segments += 1;
                    total += b.len() as u64;
                    bytes.fetch_add(b.len() as u64, Ordering::Relaxed);
                }
                Err(_) => skipped += 1,
            }
            next = Some(seq + 1);
        }
        if next.is_none() {
            next = Some(from);
        }
        if w.ended {
            ended.store(true, Ordering::Relaxed);
            break;
        }
        // Half a target duration between reads, as players do.
        let wait = if w.target_sec > 0.0 { w.target_sec / 2.0 } else { 2.0 };
        sleep_unless_stopped(Duration::from_secs_f64(wait.clamp(0.5, 10.0)), stop).await;
    }
    if let Some(f) = file.as_mut() {
        f.flush().await.map_err(|e| e.to_string())?;
    }
    let path = path.ok_or_else(|| "the live stream stopped before anything was recorded".to_string())?;
    Ok(LiveTrack { path, fmp4, segments, bytes: total, skipped })
}

async fn sleep_unless_stopped(d: Duration, stop: &LiveStop<'_>) {
    let end = Instant::now() + d;
    while Instant::now() < end && !stop.now() {
        tokio::time::sleep(Duration::from_millis(100).min(end - Instant::now())).await;
    }
}
