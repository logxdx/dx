//! HLS and DASH downloads on top of the link downloader.
//!
//! A child of `driver`, so it can use the manager's private state. The pure parts (parsers, plan, names, resume
//! math) are in `http_dl::stream`; this file holds what needs the list, the files and the machine:
//!
//! - `do_probe_stream`: reads the playlist, picks the name, sets the size estimate (`estBytes`).
//! - `transfer_stream`: reads the playlist again, then fetches the segments of each track: up to 3 at once, written
//!   strictly in order, each through the download client (headers, proxy, LAN rules). Retries, stall rule, speed
//!   limits, free-space checks and governance behave as for any link download.
//! - `finish_mux`: Kotlin joined the video and audio parts (or failed).
//! - `refresh_stream_url`: a new playlist link for a download that needs one.
//! - `probe_stream`: the add sheet's probe.
//!
//! Keys and links are never logged. AES keys live in the `keys` map of one transfer only.

use std::collections::VecDeque;

use tokio::task::JoinError;

use super::*;
use crate::boost;
use crate::http_dl::redirect::SendError;
use crate::http_dl::sidecar::{StreamSide, TrackSide};
use crate::http_dl::stream::fetch::{self, FetchFail, ReqCtx};
use crate::http_dl::stream::{
    self, plan, ResolveFail, Resolved, StreamProbe, TrackPlan, MAX_SEGMENT_BYTES,
};

const TS_PACKET_LEN: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const TS_SYNC_SCAN_LIMIT: usize = 4096;

/// Drops disguised image/header bytes prepended before the first 188-byte MPEG-TS sync sequence.
pub(super) fn strip_ts_prefix(data: &[u8]) -> &[u8] {
    if data.first() == Some(&TS_SYNC_BYTE) || data.len() <= TS_PACKET_LEN * 2 + 1 {
        return data;
    }
    let max_i = (data.len() - (TS_PACKET_LEN * 2 + 1)).min(TS_SYNC_SCAN_LIMIT);
    for i in 1..=max_i {
        // Require whole-packet alignment so packed-audio streams (AAC/MP3) with accidental 0x47 bytes stay intact.
        if data[i] == TS_SYNC_BYTE
            && data[i + TS_PACKET_LEN] == TS_SYNC_BYTE
            && data[i + TS_PACKET_LEN * 2] == TS_SYNC_BYTE
            && (data.len() - i) % TS_PACKET_LEN == 0
        {
            return &data[i..];
        }
    }
    data
}

pub(super) fn stream_dl_error(e: StreamError) -> DlError {
    match e {
        StreamError::Protected => DlError::StreamProtected,
        StreamError::Live => DlError::StreamLive,
        StreamError::Unsupported => DlError::StreamUnsupported,
    }
}

/// Turns a failed playlist or segment request into what the probe code understands.
fn probe_fail_of(r: ResolveFail, typed_host: &str) -> ProbeFail {
    match r {
        ResolveFail::Stream(e) => ProbeFail::Stream(e),
        ResolveFail::Fetch(f) => match f {
            FetchFail::Status(401, _) => ProbeFail::Auth(401),
            FetchFail::Status(403, _) => ProbeFail::Refused(403),
            FetchFail::Status(s, ra) => ProbeFail::Status(s, ra),
            FetchFail::Send(e) => match refusal(&e, typed_host) {
                Some(Refusal::LanAddress) => ProbeFail::LanAddress,
                Some(Refusal::Redirect) => ProbeFail::LocalRedirect,
                None => ProbeFail::Net,
            },
            FetchFail::Body(_) | FetchFail::Short | FetchFail::Sink(_) => ProbeFail::Net,
            FetchFail::TooBig | FetchFail::RangeIgnored => ProbeFail::Stream(StreamError::Unsupported),
        },
    }
}

/// One track's part file and how far it got.
struct TrackRun {
    file: Arc<File>,
    /// Segments written (the init segment counts as the first).
    done: usize,
    /// Byte length of the part file after those segments.
    bytes: u64,
    /// Byte length of the last whole segment (saved so a later add of the same video can check it).
    last_len: u64,
}

enum TrackEnd {
    Done,
    Stopped,
    /// The connection broke or a segment came up short.
    Broken,
    Stalled,
    /// A 401 or 403 on a link that just served other segments: the server refuses that many requests at once (YouTube's
    /// CDN past about 4), not the link. The stream's chunk count was halved; the track goes on from where it is.
    Throttled,
    Status(u16, Option<Duration>),
    Send(SendError),
    /// The machine event to feed; the transfer ends.
    Fatal(Event),
}

/// The wait before a throttled track goes on with fewer requests at once.
const THROTTLE_PAUSE: Duration = Duration::from_secs(2);

/// The chunk count after a throttling refusal: half, at least 1.
fn throttled_chunks(chunks: u32) -> u32 {
    (chunks / 2).max(1)
}

fn end_of_fail(f: FetchFail) -> TrackEnd {
    match f {
        FetchFail::Status(s, ra) => TrackEnd::Status(s, ra),
        FetchFail::Send(e) => TrackEnd::Send(e),
        FetchFail::Body(_) | FetchFail::Short | FetchFail::Sink(_) => TrackEnd::Broken,
        FetchFail::TooBig | FetchFail::RangeIgnored => TrackEnd::Fatal(Event::StreamRefused(DlError::StreamUnsupported)),
    }
}

type Fetched = Result<Vec<u8>, FetchFail>;

/// One segment being fetched. The window holds them in file order, the first being the next to write.
struct Flight {
    /// The segment's number in its track.
    seq: usize,
    /// `None` while the segment waits for a Wi-Fi slot after a mobile fetch of it ended, or once its mobile fetch was
    /// collected into `result`.
    handle: Option<JoinHandle<Fetched>>,
    /// What the request is expected to weigh (decides how many open at once).
    weight: u64,
    /// Fetched (or being fetched) over mobile data.
    mobile: bool,
    /// A mobile fetch that ended before its turn to be written.
    result: Option<Result<Fetched, JoinError>>,
    /// The request slot (`lanes` or `mobile_lanes` in `run_track`) whose client the request went out on.
    lane: usize,
}

/// A lane of `n` that no open request of that network holds, so two requests never share one lane's connection (one
/// client keeps one HTTP/2 connection per host). There is one lane more than the chunk setting, for the segment next to
/// write, which always starts; should every lane still be busy, the request shares lane 0, as all did before lanes.
fn free_lane(window: &Window, mobile: bool, n: usize) -> usize {
    let busy = |l: usize| {
        window.0.iter().any(|f| f.mobile == mobile && f.lane == l && f.handle.as_ref().is_some_and(|h| !h.is_finished()))
    };
    (0..n).find(|l| !busy(*l)).unwrap_or(0)
}

/// The segments being fetched. Dropping it cancels them.
struct Window(VecDeque<Flight>);

impl Drop for Window {
    fn drop(&mut self) {
        for f in self.0.iter() {
            if let Some(h) = &f.handle {
                h.abort();
            }
        }
    }
}

/// What a failed mobile fetch means.
enum MobileMiss {
    /// An answer Wi-Fi would call a fallback (401, 403, 410, a range the server ignored, any status that is not a
    /// retry): mobile data is off for this download.
    Refused,
    /// 429 or 503: mobile data takes fewer at once.
    Busy(Option<Duration>),
    /// A broken connection, or 408/5xx: the segment goes back to Wi-Fi.
    Lost,
}

fn mobile_miss(r: &Result<Fetched, JoinError>) -> Option<MobileMiss> {
    match r {
        Ok(Ok(_)) => None,
        Ok(Err(FetchFail::Status(429 | 503, ra))) => Some(MobileMiss::Busy(*ra)),
        Ok(Err(FetchFail::Status(408 | 500 | 502 | 504, _))) => Some(MobileMiss::Lost),
        Ok(Err(FetchFail::Status(..) | FetchFail::RangeIgnored)) => Some(MobileMiss::Refused),
        Ok(Err(_)) | Err(_) => Some(MobileMiss::Lost),
    }
}

/// Boost's side of one stream download: its own fetch slots on mobile data beside the Wi-Fi ones.
struct StreamBoost {
    /// The request context whose connections leave over mobile data.
    ctx: ReqCtx,
    /// Segments that may be fetched over mobile data at once: half the Wi-Fi count, 1 to 4, lowered by a 429 or 503.
    cap: usize,
    pause_until: Option<Instant>,
    /// Mobile data refused this download.
    off: bool,
    /// Kotlin keeps mobile data requested while this is held.
    want: Option<boost::Want>,
}

/// Nothing starts on mobile data this long after a mobile fetch broke.
const MOBILE_LOST_PAUSE: Duration = Duration::from_secs(5);
/// After a 429 or 503 on mobile data with no mobile fetch left running.
const MOBILE_BUSY_PAUSE: Duration = Duration::from_secs(30);

/// What every call of the track loop needs.
struct StreamCtx<'a> {
    id: &'a str,
    ctx: &'a ReqCtx,
    folder: &'a Path,
    name: &'a str,
    url: &'a str,
    est: Option<u64>,
    tracks: &'a [TrackPlan],
    /// Segments on disk when this transfer started: more than that means this link served some.
    done_at_start: usize,
}

impl Downloads {
    /// The request context of a stored download: its client and its in-memory headers.
    fn req_ctx(&self, id: &str) -> Result<ReqCtx, ProbeFail> {
        let client = self.client_for_id(id).map_err(|_| ProbeFail::Net)?;
        self.update(id, |r, l| ReqCtx {
            client,
            user_agent: l.user_agent.clone(),
            referer: l.referer.clone(),
            origin: l.origin.clone(),
            cookie: l.cookie.clone(),
            host_cookies: l.host_cookies.clone(),
            auth: l.auth.clone(),
            origin_host: host_of(&r.url),
            extra: l.extra.clone(),
        })
        .ok_or(ProbeFail::Net)
    }

    /// The plan of a stream download. A `parts` download has no playlist: its two links are in
    /// memory only, so after a restart it asks for a new link (404/410 handling, `LINK_EXPIRED`).
    async fn resolve_stream(
        &self,
        id: &str,
        ctx: &ReqCtx,
        url: &str,
        spec: &StreamSpec,
        new_parts: Option<&PartsSpec>,
    ) -> Result<Resolved, ResolveFail> {
        if spec.kind != StreamKind::Parts {
            let resolved = stream::resolve(ctx, url, spec).await?;
            // An audio save (`.m4a`, or `.mp3` made from it) takes only the sound of the stream.
            let audio = self.update(id, |r, _| r.extract_audio).unwrap_or(false);
            return Ok(if audio { resolved.audio_only() } else { resolved });
        }
        // A relink brings its own two links, which are stored only once the link is accepted.
        match new_parts.cloned().or_else(|| self.update(id, |_, l| l.two_files.clone()).flatten()) {
            Some(p) => Ok(stream::parts_resolved(url, &p)),
            None => Err(ResolveFail::Fetch(FetchFail::Status(410, None))),
        }
    }

    /// Reads the playlist, picks the file name once, and stores the estimate as the size.
    pub(super) async fn do_probe_stream(&self, id: &str) -> Result<(), ProbeFail> {
        let (url, st, requested, keep_name) = self
            .update(id, |r, _| (r.url.clone(), r.stream.clone(), r.requested_name.clone(), r.keep_name))
            .ok_or(ProbeFail::Net)?;
        let st = st.ok_or(ProbeFail::Net)?;
        if self.pin_lan_host(id).await.is_err() {
            return Err(ProbeFail::Net);
        }
        let ctx = self.req_ctx(id)?;
        let host = host_of(&url);
        let resolved = self.resolve_stream(id, &ctx, &url, &st.spec(), None).await.map_err(|e| probe_fail_of(e, &host))?;
        let base = plan::base_name(requested.as_deref(), &url);
        // An audio save is named for what it ends as: `.mp3` when converted, else `.m4a` (the sound copied out of the
        // stream without re-encoding, with or without tags). Left as `.ts` it would not play as a sound file in most apps.
        let (extract, convert) = self
            .update(id, |r, _| (r.extract_audio, r.audio_convert.as_ref().and_then(|c| convert_ext(Some(c.format.as_str())))))
            .unwrap_or((false, None));
        // A video stream of one MPEG-TS track is rewrapped into an MP4 after the download, so it is named `.mp4` from
        // the start. A `.ts` plays in few gallery and chat apps; the rewrap keeps every byte of picture and sound.
        let rewrap = !extract && resolved.remuxable_ts(st.kind);
        let ext = match (extract, convert) {
            (true, Some(e)) => e,
            (true, None) => "m4a",
            _ if rewrap => "mp4",
            _ => resolved.extension(),
        };
        let wanted = match requested.as_deref().filter(|n| keep_name && !n.trim().is_empty()) {
            Some(exact) => sanitize_filename(exact),
            None => sanitize_filename(&plan::output_name(&base, resolved.height, ext)),
        };
        let total_items = resolved.total_items();
        // An estimate larger than the whole volume is no size at all: it is not stored, so no space check refuses on it.
        let est = plan::usable_est(resolved.est_bytes, self.estimate_volume_total());
        self.finalize_pending_sort(id, &wanted, None)?;
        // Maglev's own parts or finished file of this same video, when the add came from a site read.
        let shape: Vec<(String, usize)> = resolved
            .tracks
            .iter()
            .map(|t| (format!("{:?}", t.role).to_lowercase(), t.items.len()))
            .collect();
        let (found, on_disk) = self.inspect_stream(id, &wanted, &shape);

        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        let taken_by_others: Vec<String> = inner
            .records
            .values()
            .filter(|r| r.id != id && !r.name.is_empty())
            .map(|r| format!("{}\u{0}{}", r.folder, r.name))
            .collect();
        if let Some(rec) = inner.records.get_mut(id) {
            rec.size = est;
            rec.validator = None;
            rec.resumable = false;
            rec.final_url = Some(display_url(&url));
            if let Some(s) = rec.stream.as_mut() {
                s.segments_total = total_items;
            }
            if rec.name.is_empty() {
                let folder = PathBuf::from(&rec.folder);
                let key = rec.folder.clone();
                let free = |n: &str| {
                    final_path(&folder, n).exists()
                        || part_path(&folder, n).exists()
                        || folder.join(format!("{n}.video.part")).exists()
                        || folder.join(format!("{n}.audio.part")).exists()
                        || taken_by_others.contains(&format!("{key}\u{0}{n}"))
                };
                // A name another transfer of this list holds is never adopted.
                let found = if taken_by_others.contains(&format!("{key}\u{0}{wanted}")) { Inspect::Fresh } else { found };
                Downloads::apply_inspect(rec, found, &wanted, free);
                // The held parts are counted in bytes on disk, so progress, the space check and the stats baseline agree
                // with what a Continue restores.
                if rec.existing.as_ref().is_some_and(|e| e.kind == crate::http_dl::existing::Kind::Part) {
                    rec.held = on_disk.min(rec.size.unwrap_or(u64::MAX));
                }
                rec.remux_to_mp4 = rewrap;
            } else if rec.remux_to_mp4 && !rewrap {
                // The name is fixed at the first probe. A later probe (a new link, a restart) that no longer finds one
                // MPEG-TS track has bytes that already end as the `.mp4` the name says, with no rewrap.
                rec.remux_to_mp4 = false;
            }
        }
        Ok(())
    }

    /// The probe of the add sheet. Nothing is stored.
    /// Records a live HLS stream (`stream::live`) until it ends, `deadline` or `stop`.
    pub async fn record_live(
        &self,
        url: &str,
        options_json: &str,
        out_base: &std::path::Path,
        stop: &stream::live::LiveStop<'_>,
        bytes: &std::sync::atomic::AtomicU64,
    ) -> Result<stream::live::LiveOut, EngineError> {
        let (ctx, clean, _) = self.stream_ctx(url, options_json).await?;
        let spec: StreamSpec = serde_json::from_str::<serde_json::Value>(options_json)
            .ok()
            .and_then(|v| serde_json::from_value(v["stream"].clone()).ok())
            .unwrap_or(StreamSpec {
                kind: stream::StreamKind::Hls,
                variant_id: stream::plan::SINGLE_VARIANT_ID.into(),
                audio_id: None,
                segment_query: None,
                key_query: None,
                playlist_query: None,
            });
        stream::live::record(&ctx, &clean, &spec, out_base, stop, bytes)
            .await
            .map_err(|m| EngineError::new(ErrorCode::StreamLive, m))
    }

    async fn stream_ctx(&self, url: &str, options_json: &str) -> Result<(ReqCtx, String, String), EngineError> {
        let opts = parse_options(options_json)?;
        let (clean, auth) = parse_http_url(url)?;
        if self.network_blocked() {
            return Err(EngineError::new(ErrorCode::Blocked, BLOCKED_MSG));
        }
        let (client, _) = self.scoped_client(clean.as_str(), opts.allow_lan).await?;
        let h = opts.headers.unwrap_or_default();
        let host_cookies = h.host_cookies();
        let host = host_of(clean.as_str());
        let extra = h.extra_pairs();
        let ctx = ReqCtx {
            client,
            user_agent: h.user_agent,
            referer: h.referer,
            origin: h.origin,
            cookie: h.cookie,
            host_cookies,
            auth,
            origin_host: host.clone(),
            extra,
        };
        Ok((ctx, clean.to_string(), host))
    }

    pub async fn probe_stream(&self, url: &str, options_json: &str) -> Result<StreamProbe, EngineError> {
        let opts = parse_options(options_json)?;
        let (clean, auth) = parse_http_url(url)?;
        if self.network_blocked() {
            return Err(EngineError::new(ErrorCode::Blocked, BLOCKED_MSG));
        }
        let (client, _) = self.scoped_client(clean.as_str(), opts.allow_lan).await?;
        let h = opts.headers.unwrap_or_default();
        let host_cookies = h.host_cookies();
        let host = host_of(clean.as_str());
        let extra = h.extra_pairs();
        let ctx = ReqCtx {
            client,
            user_agent: h.user_agent,
            referer: h.referer,
            origin: h.origin,
            cookie: h.cookie,
            host_cookies,
            auth,
            origin_host: host.clone(),
            extra,
        };
        let q = serde_json::from_str::<serde_json::Value>(options_json)
            .ok()
            .and_then(|v| v["playlist_query"].as_str().map(str::to_string))
            .unwrap_or_default();
        stream::probe(&ctx, clean.as_str(), &q).await.map_err(|e| probe_error(probe_fail_of(e, &host)))
    }

    /// Kotlin finished (or failed) joining parts or extracting the audio track into `<name>`.
    pub fn finish_mux(self: &Arc<Self>, id: &str, ok: bool, message: Option<&str>) -> Result<(), EngineError> {
        let (state, needed, extract) = self
            .update(id, |r, _| (r.state, r.mux_needed, r.extract_audio))
            .ok_or_else(EngineError::not_found)?;
        if state != State::Verifying || !needed {
            return Err(EngineError::new(
                ErrorCode::InvalidState,
                "This download isn't waiting for its video and audio to be joined",
            ));
        }
        if ok {
            self.dispatch(id, Event::HashOk);
            return Ok(());
        }
        if self.keep_as_ts(id, message) {
            return Ok(());
        }
        if let Some(m) = message {
            let kind = if extract { "extracting audio" } else { "joining video and audio" };
            warn!("{kind} failed: {}", m.chars().take(200).collect::<String>());
        }
        self.dispatch_inner(id, Event::MuxFailed, None, message);
        Ok(())
    }

    /// The rewrap of a single MPEG-TS stream into an MP4 failed: the picture or sound can't go into an MP4, the
    /// timestamps run backwards (an ad break spliced in), or the muxer refused. The download still has every byte, so
    /// it finishes as the `.ts` file it was before the rewrap existed, never as a failed download, and a Retry has
    /// nothing to loop on.
    ///
    /// Two steps, because the rename and the save of the list can't be one: first the `.ts` name is chosen and saved
    /// while the download still waits, then `<name>.part` is renamed to it and the download finishes under one lock.
    /// Android closing Maglev between the rename and the next save leaves the saved wait with the part gone; the next
    /// start rewraps again, finds no part, reports a failure, and lands here, where the saved name points at the file
    /// already in place. False when this download is not a rewrap, or when neither its part nor that file is there
    /// (then it fails like a join with a missing part).
    fn keep_as_ts(self: &Arc<Self>, id: &str, message: Option<&str>) -> bool {
        let waiting = |r: &DlRecord| r.remux_to_mp4 && r.mux_needed && r.state == State::Verifying;
        let chose = self
            .update(id, |r, _| {
                if !waiting(r) {
                    return false;
                }
                if r.ts_fallback.is_none() {
                    let folder = PathBuf::from(&r.folder);
                    r.ts_fallback = Some(unique_name(&ts_name(&r.name), |n| final_path(&folder, n).exists()));
                }
                true
            })
            .unwrap_or(false);
        if !chose {
            return false;
        }
        self.save();
        self.dispatch_if(id, None, None, |r, _| {
            let folder = PathBuf::from(&r.folder);
            let renamed_before = r.ts_fallback.as_deref().is_some_and(|n| final_path(&folder, n).is_file());
            if !waiting(r) || !(part_path(&folder, &r.name).is_file() || renamed_before) {
                return None;
            }
            if let Some(m) = message {
                tracing::info!("stream {id}: kept as .ts, the MP4 rewrap failed: {}", m.chars().take(200).collect::<String>());
            }
            r.mux_needed = false;
            r.mux_progress = None;
            Some(Event::HashOk)
        })
        .is_some()
    }

    /// Kotlin reports how far the sound conversion has come, in thousandths. Negative means unknown. Ignored when the
    /// download is not waiting for its conversion, so a late report can never mark a finished download as busy.
    pub fn set_mux_progress(self: &Arc<Self>, id: &str, permille: i32) -> Result<(), EngineError> {
        self.update(id, |r, _| {
            if r.state == State::Verifying && r.mux_needed {
                r.mux_progress = u16::try_from(permille).ok().map(|p| p.min(1000));
            }
        })
        .ok_or_else(EngineError::not_found)
    }

    /// A new playlist link for a download in `needs_link`. When the segment list has the same size the download
    /// goes on from the next missing segment; otherwise it starts over.
    ///
    /// A segment count is no proof of the same video: two clips of one length split alike. So a link read from
    /// another video (`another_video`: another site and id, or another page however it is spelled, as when someone
    /// pastes a different video's page) is refused with `FILE_CHANGED` while segments are held, and nothing changes,
    /// the page included: segments of one video are never continued from another.
    pub(super) async fn refresh_stream_url(
        self: &Arc<Self>,
        id: &str,
        clean: reqwest::Url,
        auth: Option<(String, String)>,
        opts: DownloadOptions,
    ) -> Result<(), EngineError> {
        let (spec, known_total, holds, other) = self
            .update(id, |r, _| {
                let s = r.stream.as_ref();
                (s.map(|s| s.spec()), s.map(|s| s.segments_total).unwrap_or(0), s.is_some_and(|s| s.segments_done > 0) || r.held > 0, another_video(r, &opts))
            })
            .ok_or_else(EngineError::not_found)?;
        let spec = spec.ok_or_else(EngineError::not_found)?;
        if holds && other {
            return Err(EngineError::new(ErrorCode::FileChanged, FILE_CHANGED_MSG));
        }
        let (client, pinned) = self.scoped_client(clean.as_str(), opts.allow_lan).await?;
        let h = opts.headers.clone().unwrap_or_default();
        let host_cookies = h.host_cookies();
        let host = host_of(clean.as_str());
        let ctx = ReqCtx {
            client,
            user_agent: h.user_agent.clone(),
            referer: h.referer.clone(),
            origin: h.origin.clone(),
            cookie: h.cookie.clone(),
            host_cookies: host_cookies.clone(),
            auth: auth.clone(),
            origin_host: host.clone(),
            extra: h.extra_pairs(),
        };
        if let Some(p) = opts.parts.as_ref() {
            parse_http_url(&p.audio.url)?;
        }
        let resolved = self
            .resolve_stream(id, &ctx, clean.as_str(), &spec, opts.parts.as_ref())
            .await
            .map_err(|e| probe_error(with_link_login(probe_fail_of(e, &host), auth.is_some())))?;
        let same = known_total == 0 || resolved.total_items() == known_total;
        let needs_login = auth.is_some() || h.cookie.is_some() || !host_cookies.is_empty() || has_secret_query(clean.as_str());
        // Added again with Add to queue (`paused`): it takes the link and stays paused, as in `refresh_url`. The hold,
        // the new link and the pause run under `start_lock`, so the queue can't start it in between. The link, the hold
        // and the step out of the wait are one `dispatch_if` (one lock), as in `refresh_url`.
        let _start = self.start_lock.lock();
        let mut held = false;
        let stepped = self.dispatch_if(id, None, None, |rec, live| {
            // Only while it still waits for a link (as in `refresh_url`): a concurrent Add to queue relink that already
            // took the link and paused it must not be overwritten, in the hold or in the link.
            if rec.state != State::NeedsLink {
                return None;
            }
            // The separate audio link is stored here, with the video link and not before: a relink that loses the race
            // must leave the winner's audio in place, or the video could be joined with the wrong sound.
            if let Some(p) = opts.parts.clone() {
                live.two_files = Some(p);
            }
            // Add to queue keeps the hold, and so does a download you paused before the restart that lost its link
            // (`resume_paused`) unless the link is added again as a plain Download (`start`): see `refresh_url`. A plain
            // Download takes a leftover one away. The mark goes in this same step (`dispatch.rs`, leaving `needs_link`).
            rec.start_paused = opts.paused || (rec.resume_paused && !opts.start);
            held = rec.start_paused;
            if !same {
                delete_partial(rec);
                rec.held = 0;
                if let Some(s) = rec.stream.as_mut() {
                    s.segments_done = 0;
                }
            }
            rec.url = clean.to_string();
            rec.final_url = Some(display_url(clean.as_str()));
            rec.status = None;
            rec.needs_login = needs_login;
            rec.link_login = auth.is_some();
            rec.allow_lan = opts.allow_lan;
            rec.lan_pinned = pinned;
            if let Some(p) = clean_page_url(opts.page_url.as_deref()) {
                rec.page_url = Some(p);
            }
            take_video(rec, &opts);
            live.auth = auth;
            live.extra = h.extra_pairs();
            live.cookie = h.cookie;
            live.referer = h.referer;
            live.user_agent = h.user_agent;
            live.origin = h.origin;
            live.host_cookies = host_cookies;
            live.attempts = 0;
            live.denied = 0;
            Some(Event::NewLink { matches: true })
        });
        if stepped.is_none() {
            return Err(if self.state_of(id).is_none() {
                EngineError::not_found()
            } else {
                EngineError::new(ErrorCode::InvalidState, CHANGED_MEANWHILE_MSG)
            });
        }
        self.hold_after_link(id, held);
        drop(_start);
        self.pump();
        Ok(())
    }

    /// A failing status from a playlist, key or segment. True when the transfer should go on (a retry was
    /// scheduled), false when the machine took it (or the budget ran out).
    async fn handle_status(self: &Arc<Self>, id: &str, status: u16, retry_after: Option<Duration>) -> bool {
        match status {
            401 | 403 => {
                let n = self.update(id, |r, l| {
                    r.status = Some(status);
                    l.denied += 1;
                    l.denied
                });
                if status == 401 || n.unwrap_or(3) >= 3 {
                    self.dispatch(id, Event::Auth);
                    return false;
                }
                self.transient(id, None).await
            }
            // The link or the segment is gone: ask for a new link (LINK_EXPIRED).
            404 | 410 => {
                self.update(id, |r, _| r.status = Some(status));
                self.dispatch(id, Event::Auth);
                false
            }
            408 | 429 | 500 | 502 | 503 | 504 => self.transient(id, retry_after).await,
            _ => {
                self.update(id, |r, _| r.status = Some(status));
                self.dispatch(id, Event::HttpFatal);
                false
            }
        }
    }

    fn flush_stream_side(&self, c: &StreamCtx<'_>, runs: &[TrackRun]) {
        // Skipped when the download was removed meanwhile.
        let Some((ticket, origin)) =
            self.side_ticket(c.id, |r| r.video.as_ref().and_then(|v| v.sidecar_origin()))
        else {
            return;
        };
        tokio::task::block_in_place(|| {
            for r in runs {
                let _ = r.file.sync_data();
            }
            let mut sc = Sidecar::new(c.url, c.name, c.est, None);
            sc.stream = Some(StreamSide {
                tracks: runs
                    .iter()
                    .zip(c.tracks.iter())
                    .map(|(r, t)| TrackSide { done: r.done, bytes: r.bytes, total: t.items.len(), last_len: Some(r.last_len).filter(|n| *n > 0) })
                    .collect(),
            });
            sc.origin = origin;
            self.save_side(c.id, ticket, &sc, &sidecar_path(c.folder, c.name));
        });
    }

    /// The transfer task of a stream download.
    pub(super) async fn transfer_stream(self: Arc<Self>, id: String) {
        // A download restored before its probe ran has no name yet.
        let probed = self.update(&id, |r, _| !r.name.is_empty()).unwrap_or(false);
        if !probed {
            loop {
                match self.do_probe_stream(&id).await {
                    Ok(()) => {
                        // A file already there waits for the user's answer.
                        if self.hold_if_existing(&id) {
                            return;
                        }
                        break;
                    }
                    Err(ProbeFail::Net) => {
                        if !self.transient(&id, None).await {
                            return;
                        }
                    }
                    Err(ProbeFail::Auth(s)) | Err(ProbeFail::Refused(s)) => {
                        if !self.handle_status(&id, s, None).await {
                            return;
                        }
                    }
                    Err(ProbeFail::Status(s, ra)) => {
                        if !self.handle_status(&id, s, ra).await {
                            return;
                        }
                    }
                    Err(ProbeFail::LocalRedirect) => {
                        self.dispatch(&id, Event::LocalRedirect);
                        return;
                    }
                    Err(ProbeFail::LanAddress) => {
                        self.dispatch(&id, Event::LanAddress);
                        return;
                    }
                    Err(ProbeFail::Enospc) => {
                        self.dispatch(&id, Event::Enospc);
                        return;
                    }
                    Err(ProbeFail::Stream(e)) => {
                        self.dispatch(&id, Event::StreamRefused(stream_dl_error(e)));
                        return;
                    }
                    Err(ProbeFail::Html) | Err(ProbeFail::Playlist) => {
                        self.dispatch(&id, Event::NotAFile);
                        return;
                    }
                    // A stream is never a share link; kept so every way a probe ends is handled.
                    Err(ProbeFail::Share(p, _)) => {
                        self.dispatch(&id, Event::ShareRefused(p.dl_error()));
                        return;
                    }
                }
            }
        }
        if self.pin_lan_host(&id).await.is_err() && !self.transient(&id, None).await {
            return;
        }
        let ctx = match self.req_ctx(&id) {
            Ok(c) => c,
            Err(_) => {
                self.dispatch(&id, Event::Transient { attempts: MAX_ATTEMPTS });
                return;
            }
        };
        let (url, spec, typed_host) = match self.update(&id, |r, _| (r.url.clone(), r.stream.as_ref().map(|s| s.spec()), host_of(&r.url))) {
            Some((u, Some(s), h)) => (u, s, h),
            _ => return,
        };

        // Read the playlists again: segment links are never saved.
        let resolved = loop {
            if self.state_of(&id) != Some(State::Downloading) {
                return;
            }
            match self.resolve_stream(&id, &ctx, &url, &spec, None).await {
                Ok(r) => break r,
                Err(e) => match probe_fail_of(e, &typed_host) {
                    ProbeFail::Net => {
                        if !self.transient(&id, None).await {
                            return;
                        }
                    }
                    ProbeFail::Auth(s) | ProbeFail::Refused(s) => {
                        if !self.handle_status(&id, s, None).await {
                            return;
                        }
                    }
                    ProbeFail::Status(s, ra) => {
                        if !self.handle_status(&id, s, ra).await {
                            return;
                        }
                    }
                    ProbeFail::LocalRedirect => {
                        self.dispatch(&id, Event::LocalRedirect);
                        return;
                    }
                    ProbeFail::LanAddress => {
                        self.dispatch(&id, Event::LanAddress);
                        return;
                    }
                    ProbeFail::Enospc => {
                        self.dispatch(&id, Event::Enospc);
                        return;
                    }
                    ProbeFail::Share(p, _) => {
                        self.dispatch(&id, Event::ShareRefused(p.dl_error()));
                        return;
                    }
                    ProbeFail::Stream(e) => {
                        self.dispatch(&id, Event::StreamRefused(stream_dl_error(e)));
                        return;
                    }
                    ProbeFail::Html | ProbeFail::Playlist => {
                        self.dispatch(&id, Event::NotAFile);
                        return;
                    }
                },
            }
        };

        let n_items = resolved.total_items();
        // The size is what this resolve says, every time: an estimate larger than the whole volume (`plan::usable_est`)
        // or none at all replaces an older stored one with unknown, so neither the start check below nor a storage pause
        // clearing refuses on a size from an earlier, different playlist.
        let est = plan::usable_est(resolved.est_bytes, self.estimate_volume_total());
        let (folder, name) = self
            .update(&id, |r, _| {
                if let Some(s) = r.stream.as_mut() {
                    s.segments_total = n_items;
                }
                r.size = est;
                (PathBuf::from(&r.folder), r.name.clone())
            })
            .unwrap_or_default();
        if let Err(e) = std::fs::create_dir_all(&folder) {
            self.dispatch(&id, io_event(&e, 0));
            return;
        }

        // Open one part file per track and decide where each continues.
        let side = Sidecar::load(&sidecar_path(&folder, &name)).and_then(|s| s.stream);
        let tracks = &resolved.tracks;
        let adopted = self.update(&id, |r, _| r.adopted).unwrap_or(false);
        let mut runs: Vec<TrackRun> = Vec::new();
        for (i, t) in tracks.iter().enumerate() {
            let path = folder.join(plan::part_file_name(&name, t.role));
            let file = match OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path) {
                Ok(f) => f,
                Err(e) => {
                    self.dispatch(&id, io_event(&e, 0));
                    return;
                }
            };
            let saved = side.as_ref().filter(|s| s.tracks.len() == tracks.len()).and_then(|s| s.tracks.get(i));
            let flen = file.metadata().map(|m| m.len()).unwrap_or(0);
            let (mut done, mut bytes) = plan::resume_point(saved, t.items.len(), flen);
            let mut last_len = saved.and_then(|s| s.last_len).unwrap_or(0);
            // Parts taken over from an earlier add of the same video: another rendition can share the name and the
            // segment count, so one segment fetched again must equal the end of the part before it is trusted.
            if adopted && done > 0 {
                let holds = match saved {
                    Some(s) => self.last_segment_holds(&ctx, t, s, &file, bytes).await,
                    None => false,
                };
                if !holds {
                    (done, bytes, last_len) = (0, 0, 0);
                }
            }
            if let Err(e) = file.set_len(bytes) {
                self.dispatch(&id, io_event(&e, 0));
                return;
            }
            runs.push(TrackRun { file: Arc::new(file), done, bytes, last_len });
        }
        self.update(&id, |r, _| r.adopted = false);
        let held0: u64 = runs.iter().map(|r| r.bytes).sum();
        let done0: usize = runs.iter().map(|r| r.done).sum();
        let free = tokio::task::block_in_place(|| free_space(&folder));
        if !fits(est, held0, free) {
            self.dispatch(&id, Event::Enospc);
            return;
        }
        self.update(&id, |r, l| {
            r.held = held0;
            // Bytes already on disk at a start are not this run's, so the stats baseline follows them.
            l.acct = Some(held0);
            if let Some(s) = r.stream.as_mut() {
                s.segments_done = done0;
            }
        });

        let done_at_start: usize = runs.iter().map(|r| r.done).sum();
        let c = StreamCtx { id: &id, ctx: &ctx, folder: &folder, name: &name, url: &url, est, tracks, done_at_start };
        // Boost, decided once for the whole download: its fetches may also go over mobile data.
        let mut boost = self.boost_client(&id).map(|client| {
            let chunks = self.update(&id, |r, _| r.stream.as_ref().map(|s| s.chunks)).flatten().unwrap_or(stream::DEFAULT_IN_FLIGHT as u32);
            // The same headers as the Wi-Fi fetches; only the client (the one that reaches mobile data) differs.
            let mut mobile_ctx = ctx.clone();
            mobile_ctx.client = client;
            StreamBoost {
                ctx: mobile_ctx,
                cap: ((chunks as usize) / 2).clamp(1, 4),
                pause_until: None,
                off: false,
                want: Some(boost::Want::new()),
            }
        });
        self.update(&id, |_, live| {
            live.mobile_bytes.store(0, Ordering::Relaxed);
            live.stream_mobile = 0;
        });
        let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
        let mut clock = StallClock::new(Instant::now());
        for ti in 0..tracks.len() {
            loop {
                if runs[ti].done >= tracks[ti].items.len() {
                    break;
                }
                match self.run_track(&c, ti, &mut runs, &mut keys, &mut clock, &mut boost).await {
                    TrackEnd::Done => break,
                    TrackEnd::Stopped => return,
                    TrackEnd::Broken => {
                        self.flush_stream_side(&c, &runs);
                        if !self.after_break(&id, &mut clock).await {
                            return;
                        }
                    }
                    TrackEnd::Stalled => {
                        if !self.stall_retry(&id, Some(&mut clock)).await {
                            return;
                        }
                    }
                    // Fewer at once from here; a moment for the server's count to drop first. Not a failed try: the
                    // chunk count only goes down, so this ends at 1, where a refusal is the link's again.
                    TrackEnd::Throttled => tokio::time::sleep(THROTTLE_PAUSE).await,
                    TrackEnd::Status(s, ra) => {
                        self.flush_stream_side(&c, &runs);
                        if !self.handle_status(&id, s, ra).await {
                            return;
                        }
                    }
                    TrackEnd::Send(e) => {
                        self.flush_stream_side(&c, &runs);
                        if let Some(r) = refusal(&e, &typed_host) {
                            self.dispatch(&id, refusal_event(r));
                            return;
                        }
                        if !self.transient(&id, None).await {
                            return;
                        }
                    }
                    TrackEnd::Fatal(ev) => {
                        self.flush_stream_side(&c, &runs);
                        self.dispatch(&id, ev);
                        return;
                    }
                }
            }
        }

        // Every segment of every track is on disk.
        tokio::task::block_in_place(|| {
            for r in &runs {
                let _ = r.file.sync_all();
            }
        });
        let held: u64 = runs.iter().map(|r| r.bytes).sum();
        // The sound is copied (or converted) out of the one part file by Kotlin, so an audio save waits like a join.
        // So does a single MPEG-TS track that Kotlin rewraps into an MP4.
        let (extract, rewrap) = self.update(&id, |r, _| (r.extract_audio, r.remux_to_mp4)).unwrap_or((false, false));
        let mux = resolved.mux_needed() || extract || rewrap;
        self.update(&id, |r, _| {
            r.held = held;
            r.size = Some(held);
            r.mux_needed = mux;
            r.mux_progress = None;
            if let Some(s) = r.stream.as_mut() {
                s.segments_done = s.segments_total;
            }
        });
        if self.state_of(&id) == Some(State::Downloading) {
            self.dispatch(&id, Event::AllBytes);
        }
        if mux {
            // The start of the wait, so the join's own timing lines in the log can be measured from here.
            tracing::info!("stream {}: all parts in ({} KiB), waiting for the join", id, held / 1024);
        }
        // Separate parts wait in `verifying` until Kotlin has joined them (`finish_mux`).
        if !mux && self.state_of(&id) == Some(State::Verifying) {
            self.dispatch(&id, Event::HashOk);
        }
    }

    /// Starts the request for one segment of a track on the network `ctx` belongs to.
    fn spawn_piece(
        &self,
        ctx: &ReqCtx,
        url: &str,
        range: Option<(u64, u64)>,
        seq: usize,
        budget: &Arc<stream::ByteBudget>,
    ) -> JoinHandle<Fetched> {
        let (cx, b, url) = (ctx.clone(), budget.clone(), url.to_string());
        b.open(seq, range.map(|(_, len)| len));
        self.handle.spawn(async move { fetch::fetch_segment(&cx, &url, range, MAX_SEGMENT_BYTES, &b, seq).await })
    }

    /// Looks at the segments fetched over mobile data. One that ended in a miss goes back to Wi-Fi without counting as
    /// a retry of the download. After mobile data was refused (or Boost was switched off) every mobile fetch is
    /// stopped, and each such segment goes back to Wi-Fi only after its mobile request has ended: a segment never has
    /// two requests writing into memory for the same place.
    async fn mobile_housekeeping(
        &self,
        id: &str,
        m: &mut StreamBoost,
        window: &mut Window,
        budget: &stream::ByteBudget,
    ) {
        for f in window.0.iter_mut() {
            if f.mobile && f.result.is_none() && f.handle.as_ref().is_some_and(|h| h.is_finished()) {
                if let Some(h) = f.handle.take() {
                    f.result = Some(h.await);
                }
            }
        }
        let (mut refused, mut lost, mut busy) = (false, false, None);
        for f in window.0.iter_mut().filter(|f| f.mobile) {
            let Some(miss) = f.result.as_ref().and_then(mobile_miss) else { continue };
            f.result = None;
            f.mobile = false;
            budget.release(f.seq);
            match miss {
                MobileMiss::Refused => refused = true,
                MobileMiss::Busy(ra) => busy = Some(ra),
                MobileMiss::Lost => lost = true,
            }
        }
        let running = |w: &Window| w.0.iter().filter(|f| f.mobile && f.handle.is_some()).count();
        let now = Instant::now();
        if refused {
            m.off = true;
            m.want = None;
            self.update(id, |rec, _| rec.boost_off = true);
            self.save();
        }
        if let Some(retry_after) = busy {
            m.cap = m.cap.min(running(window)).max(1);
            let wait = if running(window) == 0 {
                MOBILE_BUSY_PAUSE.max(retry_after.unwrap_or_default().min(Duration::from_secs(120)))
            } else {
                MOBILE_LOST_PAUSE
            };
            m.pause_until = Some(m.pause_until.unwrap_or(now).max(now + wait));
        }
        if lost {
            // Slower while connects keep failing: asking a dead line every 5 s helps no one.
            m.pause_until = Some(m.pause_until.unwrap_or(now).max(now + boost::lost_pause(MOBILE_LOST_PAUSE)));
        }
        if refused || !boost::enabled() {
            for f in window.0.iter_mut().filter(|f| f.mobile) {
                if let Some(h) = f.handle.take() {
                    h.abort();
                    let _ = h.await;
                    f.mobile = false;
                    budget.release(f.seq);
                }
            }
        }
    }

    /// Fetches the rest of one track: up to the stream's chunk count of segments (and `in_flight_bytes_cap` of them) at once, written strictly in order.
    async fn run_track(
        self: &Arc<Self>,
        c: &StreamCtx<'_>,
        ti: usize,
        runs: &mut Vec<TrackRun>,
        keys: &mut HashMap<String, [u8; 16]>,
        clock: &mut StallClock,
        boost: &mut Option<StreamBoost>,
    ) -> TrackEnd {
        let items = &c.tracks[ti].items;
        let total = items.len();
        let file = runs[ti].file.clone();

        // One whole file (DASH `SegmentBase`): streamed to disk, not held in memory.
        if total == 1 && items[0].whole_file {
            let resp = match c.ctx.send(&items[0].url, None).await {
                Ok(r) => r,
                Err(e) => return TrackEnd::Send(e),
            };
            let status = resp.status().as_u16();
            // A 206 is read like a 200 when it is the whole file (issue #168).
            let whole = status == 206 && fetch::whole_body_206(&resp);
            if status != 200 && !whole {
                let ra = resp
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| crate::http_dl::rules::parse_retry_after(Some(v)));
                return TrackEnd::Status(status, ra);
            }
            let prior_bytes: u64 = runs.iter().enumerate().filter(|(i, _)| *i != ti).map(|(_, r)| r.bytes).sum();
            return match self.stream_body_with_base(c.id, resp, &file, 0, None, clock, prior_bytes).await {
                Streamed::Done(pos) => {
                    let _ = tokio::task::block_in_place(|| file.set_len(pos));
                    runs[ti].bytes = pos;
                    runs[ti].last_len = pos;
                    runs[ti].done = 1;
                    let held: u64 = runs.iter().map(|r| r.bytes).sum();
                    let done_sum: usize = runs.iter().map(|r| r.done).sum();
                    self.update(c.id, |rec, _| {
                        rec.held = held;
                        if rec.size.map(|s| s < held).unwrap_or(false) {
                            rec.size = Some(held);
                        }
                        if let Some(s) = rec.stream.as_mut() {
                            s.segments_done = done_sum;
                        }
                    });
                    TrackEnd::Done
                }
                Streamed::Broken(_) => {
                    let held: u64 = runs.iter().map(|r| r.bytes).sum();
                    self.update(c.id, |rec, _| rec.held = held);
                    TrackEnd::Broken
                }
                Streamed::Stalled(_) => {
                    let held: u64 = runs.iter().map(|r| r.bytes).sum();
                    self.update(c.id, |rec, _| rec.held = held);
                    TrackEnd::Stalled
                }
                Streamed::Stopped => TrackEnd::Stopped,
            };
        }

        let chunks = self.update(c.id, |r, _| r.stream.as_ref().map(|s| s.chunks)).flatten().unwrap_or(stream::DEFAULT_IN_FLIGHT as u32);
        let mut next = runs[ti].done;
        let mut window = Window(VecDeque::new());
        let mut biggest_seen: u64 = 0;
        // The estimates above only decide how many requests to open; this counts the real bytes of every body.
        let budget = std::sync::Arc::new(stream::ByteBudget::new(stream::in_flight_bytes_cap(chunks)));
        // One client per request slot, so the segments in flight go over as many connections as the setting asks, also
        // when the server speaks HTTP/2 (one client keeps one HTTP/2 connection per host; see `own_client`).
        let lane = |base: &ReqCtx, mobile: bool| {
            let mut cx = base.clone();
            if let Some(client) = self.own_client(c.id, mobile) {
                cx.client = client;
            }
            cx
        };
        let lanes: Vec<ReqCtx> = (0..=chunks.clamp(1, stream::MAX_IN_FLIGHT as u32)).map(|_| lane(c.ctx, false)).collect();
        let mobile_lanes: Vec<ReqCtx> =
            boost.as_ref().map(|m| (0..m.cap.max(1)).map(|_| lane(&m.ctx, true)).collect()).unwrap_or_default();
        let mut limit = self.update(c.id, |r, _| r.down_limit_bps).unwrap_or(0);
        let start_bytes = runs[ti].bytes;
        // The first segment this call asks for: a refusal of any later one, or of any after this transfer already wrote
        // some, comes from a link that works (see `TrackEnd::Throttled`).
        let first_seq = runs[ti].done;
        let mut pacer = Pacer::default();
        let mut paced = start_bytes;
        let mut last_flush = Instant::now();
        let mut last_report = Instant::now();
        let mut last_space = Instant::now();
        let mut report_held: u64 = runs.iter().map(|r| r.bytes).sum();
        let mut bps_smooth = 0.0_f64;

        let mut quiet_for = Duration::ZERO;

        loop {
            if self.state_of(c.id) != Some(State::Downloading) {
                return TrackEnd::Stopped;
            }
            if let Some(m) = boost.as_mut() {
                self.mobile_housekeeping(c.id, m, &mut window, &budget).await;
            }
            // A segment mobile data gave back can be the next to write while Wi-Fi's slots are taken by later ones. It
            // must start now, so the newest open Wi-Fi requests behind it are stopped and asked again later; the
            // number open never passes the setting. Requests already answered hold no connection and are kept.
            if window.0.front().is_some_and(|f| !f.mobile && f.handle.is_none() && f.result.is_none()) {
                let open = |f: &Flight| !f.mobile && f.handle.as_ref().is_some_and(|h| !h.is_finished());
                loop {
                    let flying: Vec<u64> = window.0.iter().filter(|f| open(f)).map(|f| f.weight).collect();
                    if stream::may_start(&flying, window.0[0].weight, chunks) {
                        break;
                    }
                    let Some(f) = window.0.iter_mut().rev().find(|f| open(f)) else { break };
                    if let Some(h) = f.handle.take() {
                        h.abort();
                        let _ = h.await;
                    }
                    budget.release(f.seq);
                }
            }
            // Wi-Fi first: a segment that mobile data gave back, then the next new ones, as many as the setting allows
            // (the next to write is always started, or the track could never go on).
            for i in 0..window.0.len() {
                let f = &window.0[i];
                if f.mobile || f.handle.is_some() || f.result.is_some() {
                    continue;
                }
                let flying: Vec<u64> = window.0.iter().filter(|f| !f.mobile && f.handle.is_some()).map(|f| f.weight).collect();
                if i != 0 && !stream::may_start(&flying, f.weight, chunks) {
                    break;
                }
                let seq = f.seq;
                let l = free_lane(&window, false, lanes.len());
                let handle = self.spawn_piece(&lanes[l], &items[seq].url, items[seq].range, seq, &budget);
                window.0[i].handle = Some(handle);
                window.0[i].lane = l;
            }
            while next < total {
                let weight = stream::segment_weight(items[next].range, biggest_seen);
                let flying: Vec<u64> = window.0.iter().filter(|f| !f.mobile && f.handle.is_some()).map(|f| f.weight).collect();
                if !stream::may_start(&flying, weight, chunks) {
                    break;
                }
                let l = free_lane(&window, false, lanes.len());
                let handle = self.spawn_piece(&lanes[l], &items[next].url, items[next].range, next, &budget);
                window.0.push_back(Flight { seq: next, handle: Some(handle), weight, mobile: false, result: None, lane: l });
                next += 1;
            }
            // Mobile data takes the next new segments on top of the Wi-Fi slots.
            if let Some(m) = boost.as_ref() {
                let open = !m.off
                    && boost::enabled()
                    && m.pause_until.is_none_or(|t| Instant::now() >= t)
                    && boost::network_on()
                    && !boost::cap_hit();
                while open
                    && next < total
                    && window.0.iter().filter(|f| f.mobile).count() < m.cap
                    && !boost::skip_host(&host_lower(&items[next].url))
                {
                    let weight = stream::segment_weight(items[next].range, biggest_seen);
                    let l = free_lane(&window, true, mobile_lanes.len());
                    let cx = mobile_lanes.get(l).unwrap_or(&m.ctx);
                    let handle = self.spawn_piece(cx, &items[next].url, items[next].range, next, &budget);
                    window.0.push_back(Flight { seq: next, handle: Some(handle), weight, mobile: true, result: None, lane: l });
                    next += 1;
                }
            }
            let running_mobile = window.0.iter().filter(|f| f.mobile && f.handle.is_some()).count() as u32;
            self.update(c.id, |_, live| live.stream_mobile = running_mobile);
            // With mobile fetches running, a mobile one behind the front is looked at every half second; the stall rule
            // still runs every `STALL_TICK`.
            let slice = if window.0.iter().any(|f| f.mobile && f.handle.is_some()) { Duration::from_millis(500) } else { STALL_TICK };
            let Some(front) = window.0.front_mut() else { break };
            let joined = if let Some(r) = front.result.take() {
                r
            } else if let Some(h) = front.handle.as_mut() {
                match tokio::time::timeout(slice, h).await {
                    Ok(j) => {
                        if front.mobile {
                            // A mobile fetch is judged with the others (a miss goes back to Wi-Fi), at the top.
                            front.handle = None;
                            front.result = Some(j);
                            continue;
                        }
                        j
                    }
                    Err(_) => {
                        // Nothing finished for a short while.
                        quiet_for += slice;
                        if quiet_for >= STALL_TICK {
                            quiet_for = Duration::ZERO;
                            if self.stall_step(c.id, limit, clock) {
                                self.flush_stream_side(c, runs);
                                return TrackEnd::Stalled;
                            }
                        }
                        continue;
                    }
                }
            } else {
                // Not reachable: the segment at the front was just started above.
                continue;
            };
            quiet_for = Duration::ZERO;
            let (was_mobile, seq) = window.0.pop_front().map(|f| (f.mobile, f.seq)).unwrap_or((false, runs[ti].done));
            let bytes = match joined {
                Err(_) => return TrackEnd::Broken,
                Ok(Err(FetchFail::Status(401 | 403, _))) if chunks > 1 && (seq != first_seq || runs.iter().map(|r| r.done).sum::<usize>() > c.done_at_start) => {
                    let fewer = throttled_chunks(chunks);
                    self.update(c.id, |r, _| {
                        if let Some(s) = r.stream.as_mut() {
                            s.chunks = fewer;
                        }
                    });
                    self.flush_stream_side(c, runs);
                    return TrackEnd::Throttled;
                }
                Ok(Err(f)) => return end_of_fail(f),
                Ok(Ok(b)) => b,
            };
            biggest_seen = biggest_seen.max(bytes.len() as u64);

            // Decrypt (HLS AES-128). The key is fetched once per link and kept in memory only.
            let idx = runs[ti].done;
            let data = match &items[idx].key {
                None => bytes,
                Some(k) => {
                    let cached = keys.get(&k.uri).copied();
                    let key = match cached {
                        Some(v) => v,
                        None => match fetch::fetch_vec(c.ctx, &k.uri, None, 64).await {
                            Ok(v) if v.len() == 16 => {
                                let mut a = [0u8; 16];
                                a.copy_from_slice(&v);
                                keys.insert(k.uri.clone(), a);
                                a
                            }
                            Ok(_) => return TrackEnd::Fatal(Event::StreamRefused(DlError::StreamUnsupported)),
                            Err(f) => return end_of_fail(f),
                        },
                    };
                    match tokio::task::block_in_place(|| fetch::decrypt_aes128_cbc(&key, &k.iv, &bytes)) {
                        Ok(d) => d,
                        Err(_) => return TrackEnd::Fatal(Event::StreamRefused(DlError::StreamUnsupported)),
                    }
                }
            };

            let slice = if c.tracks[ti].fmp4 { &data[..] } else { strip_ts_prefix(&data) };
            let len = slice.len() as u64;
            clock.on_bytes(Instant::now(), len);
            // The session's limiter is shared with torrents (same code as `stream_body`).
            if let (Some(session), Some(bps)) = (self.session.as_ref(), self.global_down_bps()) {
                let step_max = bps.get().min(16 * 1024) as usize;
                let waiting_since = Instant::now();
                let mut left = slice.len();
                while left > 0 {
                    let n = left.min(step_max.max(1));
                    if let Some(nz) = NonZeroU32::new(n as u32) {
                        let _ = session.ratelimits.prepare_for_download(nz).await;
                    }
                    left -= n;
                }
                clock.excuse(waiting_since.elapsed(), Instant::now());
            }
            let pos = runs[ti].bytes;
            if let Err(e) = tokio::task::block_in_place(|| write_all_at(&file, slice, pos)) {
                let n = self.update(c.id, |_, l| l.attempts).unwrap_or(0);
                self.flush_stream_side(c, runs);
                let ev = io_event(&e, n);
                return if matches!(ev, Event::Transient { .. }) { TrackEnd::Broken } else { TrackEnd::Fatal(ev) };
            }
            runs[ti].bytes += len;
            runs[ti].last_len = len;
            runs[ti].done += 1;
            // Written: its memory goes back to the segments waiting behind it.
            drop(data);
            budget.release(idx);

            let held: u64 = runs.iter().map(|r| r.bytes).sum();
            let done_sum: usize = runs.iter().map(|r| r.done).sum();
            let alive = self.update(c.id, |rec, live| {
                if was_mobile {
                    live.mobile_bytes.fetch_add(len, Ordering::Relaxed);
                }
                rec.held = held;
                // The size is an estimate; never show less than what is written.
                if rec.size.map(|s| s < held).unwrap_or(false) {
                    rec.size = Some(held);
                }
                if let Some(s) = rec.stream.as_mut() {
                    s.segments_done = done_sum;
                }
                live.attempts = 0;
                live.denied = 0;
                live.stalled = false;
                rec.state == State::Downloading
            });
            if alive != Some(true) {
                return TrackEnd::Stopped;
            }
            if last_report.elapsed() >= REPORT_EVERY {
                let dt = last_report.elapsed().as_secs_f64().max(0.001);
                let inst = held.saturating_sub(report_held) as f64 / dt;
                bps_smooth = if bps_smooth == 0.0 { inst } else { bps_smooth * 0.6 + inst * 0.4 };
                report_held = held;
                last_report = Instant::now();
                self.update(c.id, |rec, live| {
                    live.bps = bps_smooth as u64;
                    limit = rec.down_limit_bps;
                });
            }
            if self.stall_step(c.id, limit, clock) {
                self.flush_stream_side(c, runs);
                return TrackEnd::Stalled;
            }
            // The final size is unknown: stop when the free space drops below the reserve.
            if last_space.elapsed() >= SPACE_CHECK {
                last_space = Instant::now();
                let free = tokio::task::block_in_place(|| free_space(c.folder));
                if !fits(None, 0, free) {
                    self.flush_stream_side(c, runs);
                    return TrackEnd::Fatal(Event::Enospc);
                }
            }
            if last_flush.elapsed() >= SIDECAR_FLUSH {
                last_flush = Instant::now();
                self.flush_stream_side(c, runs);
            }
            if limit > 0 {
                let got = runs[ti].bytes;
                let wait = pacer.reserve(Instant::now(), got - paced, limit);
                paced = got;
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                    clock.excuse(wait, Instant::now());
                }
            }
        }
        self.flush_stream_side(c, runs);
        TrackEnd::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_open_stream_requests_never_share_a_lane_and_an_ended_ones_lane_goes_to_the_next() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let open = || rt.spawn(std::future::pending::<Fetched>());
        let ended = || {
            let h = rt.spawn(async { Ok(Vec::new()) as Fetched });
            while !h.is_finished() {
                std::thread::sleep(Duration::from_millis(1));
            }
            h
        };
        let flight = |seq, lane, mobile, handle| Flight { seq, handle, weight: 1, mobile, result: None, lane };
        let mut w = Window(VecDeque::new());
        assert_eq!(free_lane(&w, false, 3), 0);
        w.0.push_back(flight(0, 0, false, Some(open())));
        w.0.push_back(flight(1, 1, false, Some(open())));
        assert_eq!(free_lane(&w, false, 3), 2, "lanes 0 and 1 are taken");
        // A mobile request and a segment given back by mobile (no request) hold no Wi-Fi lane.
        w.0.push_back(flight(2, 2, true, Some(open())));
        w.0.push_back(flight(3, 2, false, None));
        assert_eq!(free_lane(&w, false, 3), 2);
        assert_eq!(free_lane(&w, true, 2), 0);
        // The request on lane 0 ended: its lane is the next one handed out.
        w.0[0].handle = Some(ended());
        assert_eq!(free_lane(&w, false, 3), 0);
        // Every lane busy: the request shares lane 0.
        w.0[0].handle = Some(open());
        w.0.push_back(flight(4, 2, false, Some(open())));
        assert_eq!(free_lane(&w, false, 3), 0);
        drop(w);
        rt.shutdown_background();
    }

    #[test]
    fn stream_errors_map_to_download_errors() {
        assert_eq!(stream_dl_error(StreamError::Protected), DlError::StreamProtected);
        assert_eq!(stream_dl_error(StreamError::Live), DlError::StreamLive);
        assert_eq!(stream_dl_error(StreamError::Unsupported), DlError::StreamUnsupported);
        assert_eq!(
            error_message(DlError::StreamProtected, None),
            "This stream is protected. Maglev can't save it."
        );
        assert_eq!(error_message(DlError::MuxFailed, None), "Couldn't join the video and audio. Try again.");
    }

    #[test]
    fn failed_requests_map_to_probe_failures() {
        let st = |s| ResolveFail::Fetch(FetchFail::Status(s, None));
        assert!(matches!(probe_fail_of(st(401), "h"), ProbeFail::Auth(401)));
        assert!(matches!(probe_fail_of(st(403), "h"), ProbeFail::Refused(403)));
        assert!(matches!(probe_fail_of(st(404), "h"), ProbeFail::Status(404, None)));
        let ra = Duration::from_secs(7);
        assert!(matches!(
            probe_fail_of(ResolveFail::Fetch(FetchFail::Status(429, Some(ra))), "h"),
            ProbeFail::Status(429, Some(d)) if d == ra
        ));
        assert!(matches!(probe_fail_of(ResolveFail::Fetch(FetchFail::TooBig), "h"), ProbeFail::Stream(StreamError::Unsupported)));
        assert!(matches!(probe_fail_of(ResolveFail::Fetch(FetchFail::Short), "h"), ProbeFail::Net));
        assert!(matches!(probe_fail_of(ResolveFail::Stream(StreamError::Live), "h"), ProbeFail::Stream(StreamError::Live)));
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-stream-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn waiting_record(id: &str, folder: &Path) -> DlRecord {
        DlRecord {
            id: id.into(),
            url: "https://x.test/index.m3u8".into(),
            name: "Film 1080p.mp4".into(),
            folder: folder.to_string_lossy().into_owned(),
            state: State::Verifying,
            mux_needed: true,
            size: Some(100),
            stream: Some(StreamRec { segment_query: None, key_query: None, playlist_query: None,
                kind: crate::http_dl::stream::StreamKind::Hls,
                variant_id: "v1".into(),
                audio_id: None,
                segments_done: 9,
                segments_total: 9,
                chunks: 6,
            }),
            ..DlRecord::default()
        }
    }

    // A stream's periodic write is flushed with the list unlocked: a pause, a removal or the shutdown in that gap wins,
    // and the older track counts never land after it.
    #[test]
    fn a_stream_flush_never_lands_over_what_an_event_wrote_in_its_gap() {
        use super::super::tests::{flush_across_gap, gap_download, GAP_EVENTS, STALE_URL};
        for event in GAP_EVENTS {
            let (rt, dir, d, file) = gap_download("gap_stream");
            let d2 = d.clone();
            let folder = dir.clone();
            flush_across_gap(&rt, &dir, &d, event, move || {
                let Ok(ctx) = d2.req_ctx("dl_a") else { panic!("no request context") };
                let tracks = [TrackPlan { role: crate::http_dl::stream::TrackRole::Main, items: vec![], fmp4: false }];
                let c = StreamCtx { id: "dl_a", ctx: &ctx, folder: &folder, name: "a.bin", url: STALE_URL, est: Some(1000), tracks: &tracks, done_at_start: 0 };
                let runs = [TrackRun { file: Arc::new(file), done: 3, bytes: 300, last_len: 100 }];
                d2.flush_stream_side(&c, &runs);
            });
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn manager_with(rt: &tokio::runtime::Runtime, d: &Path, recs: Vec<DlRecord>) -> Arc<Downloads> {
        let file = StoreFile { version: 1, downloads: recs };
        std::fs::write(d.join(STORE_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        Downloads::build(rt.handle().clone(), None, d, d, None, vec![])
    }

    #[test]
    fn a_restart_keeps_the_wait_for_the_join() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("restore");
        let m = manager_with(&rt, &d, vec![waiting_record("dl_s", &d)]);
        assert_eq!(m.state_of("dl_s"), Some(State::Verifying));
        let snap = m.snapshots();
        assert_eq!(snap[0]["state"], "verifying");
        assert_eq!(snap[0]["mux_needed"], true);
        assert_eq!(snap[0]["stream"]["kind"], "hls");
        assert_eq!(snap[0]["stream"]["segments_total"], 9);
        assert_eq!(snap[0]["resumable"], true);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_good_join_finishes_and_removes_the_parts() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("join-ok");
        let m = manager_with(&rt, &d, vec![waiting_record("dl_s", &d)]);
        std::fs::write(d.join("Film 1080p.mp4.video.part"), b"v").unwrap();
        std::fs::write(d.join("Film 1080p.mp4.audio.part"), b"a").unwrap();
        std::fs::write(d.join("Film 1080p.mp4"), b"joined!").unwrap();
        m.finish_mux("dl_s", true, None).unwrap();
        assert_eq!(m.state_of("dl_s"), Some(State::Finished));
        assert!(!d.join("Film 1080p.mp4.video.part").exists());
        assert!(!d.join("Film 1080p.mp4.audio.part").exists());
        assert_eq!(std::fs::read(d.join("Film 1080p.mp4")).unwrap(), b"joined!");
        let snap = m.snapshots();
        assert_eq!(snap[0]["size"], 7);
        assert_eq!(snap[0]["mux_needed"], false);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_join_is_mux_failed_and_retry_only_joins_again() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("join-bad");
        let m = manager_with(&rt, &d, vec![waiting_record("dl_s", &d)]);
        std::fs::write(d.join("Film 1080p.mp4.video.part"), b"v").unwrap();
        m.finish_mux("dl_s", false, Some("The platform couldn't join the parts (IOException)")).unwrap();
        assert_eq!(m.state_of("dl_s"), Some(State::Error(DlError::MuxFailed)));
        let snap = m.snapshots();
        assert_eq!(snap[0]["error"]["code"], "MUX_FAILED");
        assert_eq!(snap[0]["error"]["message"], "Couldn't join the video and audio. Try again.");
        // The parts stay for the retry.
        assert!(d.join("Film 1080p.mp4.video.part").exists());
        m.retry("dl_s").unwrap();
        assert_eq!(m.state_of("dl_s"), Some(State::Verifying));
        assert_eq!(m.snapshots()[0]["mux_needed"], true);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn rewrap_record(id: &str, folder: &Path) -> DlRecord {
        DlRecord { remux_to_mp4: true, ..waiting_record(id, folder) }
    }

    #[test]
    fn a_rewrap_waits_through_a_restart_then_finishes_as_the_mp4() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("rewrap-ok");
        let part = d.join("Film 1080p.mp4.part");
        std::fs::write(&part, b"transport stream").unwrap();
        let m = manager_with(&rt, &d, vec![rewrap_record("dl_r", &d)]);
        let snap = m.snapshots();
        assert_eq!((snap[0]["mux_needed"].clone(), snap[0]["remux_to_mp4"].clone()), (true.into(), true.into()));
        // Android closed the app mid-rewrap: the wait is still there and the rewrap runs again.
        m.shutdown();
        drop(m);
        let m = Downloads::build(rt.handle().clone(), None, &d, &d, None, vec![]);
        assert_eq!(m.state_of("dl_r"), Some(State::Verifying));
        assert_eq!(m.snapshots()[0]["mux_needed"], true);
        std::fs::write(d.join("Film 1080p.mp4"), b"real mp4").unwrap();
        m.finish_mux("dl_r", true, None).unwrap();
        assert_eq!(m.state_of("dl_r"), Some(State::Finished));
        assert!(!part.exists());
        let snap = m.snapshots();
        assert_eq!((snap[0]["name"].clone(), snap[0]["size"].clone()), ("Film 1080p.mp4".into(), 8.into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_rewrap_finishes_as_the_ts_and_never_fails() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("rewrap-ts");
        let part = d.join("Film 1080p.mp4.part");
        std::fs::write(&part, b"transport stream").unwrap();
        // A file of the same name is already there: the kept stream takes a free name, never overwrites.
        std::fs::write(d.join("Film 1080p.ts"), b"older").unwrap();
        let m = manager_with(&rt, &d, vec![rewrap_record("dl_r", &d)]);
        m.finish_mux("dl_r", false, Some("This video and sound can't be joined into one file.")).unwrap();
        assert_eq!(m.state_of("dl_r"), Some(State::Finished));
        let snap = m.snapshots();
        assert_eq!(snap[0]["name"], "Film 1080p (1).ts");
        assert!(snap[0]["error"].is_null());
        assert_eq!(snap[0]["mux_needed"], false);
        assert_eq!(snap[0]["remux_to_mp4"], false);
        assert_eq!(snap[0]["size"], 16);
        assert!(!part.exists());
        assert_eq!(std::fs::read(d.join("Film 1080p (1).ts")).unwrap(), b"transport stream");
        assert_eq!(std::fs::read(d.join("Film 1080p.ts")).unwrap(), b"older");
        // A late second report changes nothing, and Retry has no failure to repeat.
        assert_eq!(m.finish_mux("dl_r", false, None).unwrap_err().code, ErrorCode::InvalidState);
        assert_eq!(m.state_of("dl_r"), Some(State::Finished));
        // The finish was saved: a restart finds the `.ts`, not a wait for the rewrap.
        m.shutdown();
        drop(m);
        let m = Downloads::build(rt.handle().clone(), None, &d, &d, None, vec![]);
        assert_eq!(m.state_of("dl_r"), Some(State::Finished));
        assert_eq!(m.snapshots()[0]["name"], "Film 1080p (1).ts");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_rewrap_whose_download_is_gone_fails_like_a_join() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("rewrap-gone");
        let m = manager_with(&rt, &d, vec![rewrap_record("dl_r", &d)]);
        m.finish_mux("dl_r", false, Some("A downloaded part is missing")).unwrap();
        assert_eq!(m.state_of("dl_r"), Some(State::Error(DlError::MuxFailed)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn android_closing_maglev_between_the_ts_rename_and_the_save_still_finishes_the_ts() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("rewrap-killed");
        // Saved: still waiting, with the `.ts` name chosen. On disk: the part already renamed to it.
        let rec = DlRecord { ts_fallback: Some("Film 1080p.ts".into()), ..rewrap_record("dl_r", &d) };
        std::fs::write(d.join("Film 1080p.ts"), b"transport stream").unwrap();
        let m = manager_with(&rt, &d, vec![rec]);
        assert_eq!(m.state_of("dl_r"), Some(State::Verifying));
        // The next start rewraps again, finds no part, and says so.
        m.finish_mux("dl_r", false, Some("A downloaded part is missing")).unwrap();
        assert_eq!(m.state_of("dl_r"), Some(State::Finished));
        let snap = m.snapshots();
        assert_eq!((snap[0]["name"].clone(), snap[0]["size"].clone()), ("Film 1080p.ts".into(), 16.into()));
        assert!(snap[0]["error"].is_null());
        assert_eq!(std::fs::read(d.join("Film 1080p.ts")).unwrap(), b"transport stream");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_record_from_before_the_rewrap_still_finishes_as_ts() {
        let d = dir("rewrap-old");
        // A stream download saved by an older build: no `remux_to_mp4` field, a `.ts` name, verifying without a wait.
        let old = r#"{"version":1,"downloads":[{"id":"dl_o","url":"https://x.test/index.m3u8","name":"Clip 720p.ts",
            "folder":"FOLDER_HERE","state":"Verifying","mux_needed":false,
            "stream":{"kind":"hls","variant_id":"v1","audio_id":null,"segments_done":3,"segments_total":3}}]}"#;
        let file: StoreFile = serde_json::from_str(&old.replace("FOLDER_HERE", &d.to_string_lossy())).unwrap();
        assert!(!file.downloads[0].remux_to_mp4);
        assert!(!file.downloads[0].mux_needed);
        // Its finish is the plain rename: the name keeps `.ts`.
        let mut rec = file.downloads[0].clone();
        std::fs::write(d.join("Clip 720p.ts.part"), b"ts").unwrap();
        crate::http_dl::driver::finish_files(&mut rec).unwrap();
        assert_eq!(rec.name, "Clip 720p.ts");
        assert!(d.join("Clip 720p.ts").exists());
        // The fallback name works for a name in any script, and for one without the `.mp4` ending.
        assert_eq!(crate::http_dl::driver::ts_name("映画 1080p.mp4"), "映画 1080p.ts");
        assert_eq!(crate::http_dl::driver::ts_name("Clip.MP4"), "Clip.ts");
        assert_eq!(crate::http_dl::driver::ts_name("Clip"), "Clip.ts");
        assert_eq!(crate::http_dl::driver::ts_name("Space [1eaKbrQbjoRKX].m4a"), "Space [1eaKbrQbjoRKX].ts");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finish_mux_refuses_a_download_that_is_not_waiting() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("join-state");
        let mut done = waiting_record("dl_s", &d);
        done.state = State::Finished;
        done.mux_needed = false;
        let m = manager_with(&rt, &d, vec![done]);
        assert_eq!(m.finish_mux("dl_s", true, None).unwrap_err().code, ErrorCode::InvalidState);
        assert_eq!(m.finish_mux("dl_nope", true, None).unwrap_err().code, ErrorCode::NotFound);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finish_mux_guards_pending_layout_and_rejects_a_removed_downloads_late_callback() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let d = dir("join-guard");
        let mut ordinary = waiting_record("ordinary", &d);
        ordinary.mux_needed = false;
        let m = manager_with(&rt, &d, vec![ordinary, waiting_record("removed", &d), waiting_record("pending", &d)]);
        m.update("ordinary", |r, _| r.state = State::Verifying).unwrap();
        for ok in [true, false] {
            assert_eq!(m.finish_mux("ordinary", ok, None).unwrap_err().code, ErrorCode::InvalidState);
            assert_eq!(m.state_of("ordinary"), Some(State::Verifying));
        }
        m.remove("removed", false).unwrap();
        // Kotlin must receive failure for both late callbacks so a just-created output is cleaned up.
        for ok in [true, false] {
            assert_eq!(m.finish_mux("removed", ok, None).unwrap_err().code, ErrorCode::NotFound);
        }
        m.finish_mux("pending", false, None).unwrap();
        assert_eq!(m.state_of("pending"), Some(State::Error(DlError::MuxFailed)));
        assert_eq!(m.finish_mux("pending", false, None).unwrap_err().code, ErrorCode::InvalidState);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn removing_a_stream_deletes_its_parts_when_asked() {
        let d = dir("remove");
        let rec = waiting_record("dl_s", &d);
        for n in ["Film 1080p.mp4.video.part", "Film 1080p.mp4.audio.part", "Film 1080p.mp4.mux.tmp"] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        delete_files(&rec, false, false);
        assert!(d.join("Film 1080p.mp4.video.part").exists());
        delete_files(&rec, true, false);
        for n in ["Film 1080p.mp4.video.part", "Film 1080p.mp4.audio.part", "Film 1080p.mp4.mux.tmp"] {
            assert!(!d.join(n).exists(), "{n}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn strip_ts_prefix_drops_disguised_header_and_keeps_clean_segments() {
        let mut ts = vec![0xFFu8; TS_PACKET_LEN * 3];
        ts[0] = TS_SYNC_BYTE;
        ts[TS_PACKET_LEN] = TS_SYNC_BYTE;
        ts[TS_PACKET_LEN * 2] = TS_SYNC_BYTE;
        assert_eq!(strip_ts_prefix(&ts), ts.as_slice());

        // 70-byte PNG prefix (including a 0x47 byte inside the PNG header at index 3) + 3 TS packets.
        let mut disguised = vec![0u8; 70];
        disguised[..4].copy_from_slice(b"\x89PNG");
        disguised.extend_from_slice(&ts);
        assert_eq!(strip_ts_prefix(&disguised), ts.as_slice());

        // Without 3-packet sync, bytes are left untouched.
        let raw = b"\x89PNGnot-a-ts-stream".to_vec();
        assert_eq!(strip_ts_prefix(&raw), raw.as_slice());

        // Accidental 0x47 bytes at i, i+188, i+376 without whole-packet alignment (e.g. packed audio) stay untouched.
        let mut misaligned = vec![0xAAu8; 70 + TS_PACKET_LEN * 3 + 5];
        misaligned[70] = TS_SYNC_BYTE;
        misaligned[70 + TS_PACKET_LEN] = TS_SYNC_BYTE;
        misaligned[70 + TS_PACKET_LEN * 2] = TS_SYNC_BYTE;
        assert_eq!(strip_ts_prefix(&misaligned), misaligned.as_slice());
    }

    // ---- Boost: segments over mobile data ----

    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const PIECES: usize = 24;
    const PIECE_LEN: usize = 192 * 1024;

    #[derive(Default)]
    struct HlsStats {
        /// Path of every segment request and whether it came through the Boost relay.
        nets: Mutex<Vec<(String, bool)>>,
        refused: AtomicUsize,
        /// Wi-Fi segment requests so far.
        wifi_asked: AtomicUsize,
        wifi_now: AtomicUsize,
        wifi_max: AtomicUsize,
    }

    struct WifiOne(Arc<HlsStats>);
    impl Drop for WifiOne {
        fn drop(&mut self) {
            self.0.wifi_now.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn piece(n: usize) -> Vec<u8> {
        // Starts with the TS sync byte so the segment is taken as it is.
        let mut v: Vec<u8> = (0..PIECE_LEN).map(|i| ((i * 7 + n * 13) & 0xff) as u8).collect();
        v[0] = TS_SYNC_BYTE;
        v
    }

    async fn hls_answer(mut sock: TcpStream, st: Arc<HlsStats>, refuse_mobile: bool) -> std::io::Result<()> {
        let mobile = crate::boost::test_is_relay_port(sock.peer_addr()?.port());
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
        if path == "/index.m3u8" {
            let mut m = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n");
            for i in 0..PIECES {
                m.push_str(&format!("#EXTINF:2,\nseg{i}.ts\n"));
            }
            m.push_str("#EXT-X-ENDLIST\n");
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/vnd.apple.mpegurl\r\nConnection: close\r\n\r\n", m.len());
            sock.write_all(head.as_bytes()).await?;
            sock.write_all(m.as_bytes()).await?;
            return sock.shutdown().await;
        }
        let n: usize = path.trim_start_matches("/seg").trim_end_matches(".ts").parse().unwrap_or(0);
        st.nets.lock().push((path.clone(), mobile));
        if refuse_mobile && mobile {
            // Refused late, after the first two Wi-Fi segments were written and two more began behind it: the
            // segment it gives back is then the next to write while both of those are still open.
            tokio::time::sleep(Duration::from_millis(400)).await;
            st.refused.fetch_add(1, Ordering::SeqCst);
            sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
            return sock.shutdown().await;
        }
        let _wifi = (!mobile).then(|| {
            let now = st.wifi_now.fetch_add(1, Ordering::SeqCst) + 1;
            st.wifi_max.fetch_max(now, Ordering::SeqCst);
            WifiOne(st.clone())
        });
        // A little time per segment, so several are in flight at once. When mobile data is refused, Wi-Fi's third and
        // fourth requests take long enough to still be open when the refusal comes.
        let asked = if mobile { 0 } else { st.wifi_asked.fetch_add(1, Ordering::SeqCst) };
        let wait = if refuse_mobile && (2..4).contains(&asked) { 1500 } else { 120 };
        // A request the app gave up on ends here, so it is not counted as open.
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(wait)) => {}
            r = sock.read(&mut tmp) => if matches!(r, Ok(0) | Err(_)) { return Ok(()) },
        }
        let body = piece(n);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n", body.len());
        sock.write_all(head.as_bytes()).await?;
        drop(_wifi);
        sock.write_all(&body).await?;
        sock.shutdown().await
    }

    async fn serve_hls(refuse_mobile: bool) -> (u16, Arc<HlsStats>) {
        let st = Arc::new(HlsStats::default());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let st2 = st.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { return };
                let st3 = st2.clone();
                tokio::spawn(async move {
                    let _ = hls_answer(sock, st3, refuse_mobile).await;
                });
            }
        });
        (port, st)
    }

    fn boost_on(tag: &str) {
        let count = dir(&format!("{tag}-count"));
        crate::boost::set_network(0);
        crate::boost::test_reset_relay();
        crate::boost::init(&count);
        crate::boost::set_limit(1_000_000_000, crate::boost::Period::Day, 1);
        crate::boost::reset_count();
        crate::boost::set_enabled(true);
        crate::boost::set_network(7);
    }

    fn boost_reset() {
        crate::boost::set_enabled(false);
        crate::boost::set_network(0);
    }

    async fn run_hls(tag: &str, refuse_mobile: bool, boost_enabled: bool) -> (Arc<Downloads>, PathBuf, Arc<HlsStats>, Value, u64) {
        boost_on(tag);
        crate::boost::set_enabled(boost_enabled);
        let d = dir(tag);
        let (port, stats) = serve_hls(refuse_mobile).await;
        let m = Downloads::build(tokio::runtime::Handle::current(), None, &d, &d, None, vec![]);
        m.boost_test.store(true, Ordering::Relaxed);
        let opts = r#"{"stream":{"kind":"hls","variantId":"v0"},"stream_chunks":2}"#;
        m.add(&format!("http://127.0.0.1:{port}/index.m3u8"), opts).unwrap();
        let t0 = Instant::now();
        let mut most_mobile = 0u64;
        let snap = loop {
            let cur = m.snapshots().first().cloned().unwrap_or(Value::Null);
            most_mobile = most_mobile.max(cur["segments_mobile"].as_u64().unwrap_or(0));
            if cur["state"] == "finished" {
                break cur;
            }
            // The test stream is MPEG-TS, so it waits for Kotlin's MP4 rewrap; with no Kotlin here, report it
            // failed and the download finishes as the `.ts` it downloaded.
            if cur["state"] == "verifying" && cur["mux_needed"] == true {
                m.finish_mux(cur["id"].as_str().unwrap(), false, None).unwrap();
                continue;
            }
            assert!(cur["state"] != "error", "stream failed: {cur}");
            assert!(t0.elapsed() < Duration::from_secs(60), "timed out: {cur}");
            tokio::time::sleep(Duration::from_millis(15)).await;
        };
        (m, d, stats, snap, most_mobile)
    }

    fn whole_stream() -> Vec<u8> {
        (0..PIECES).flat_map(piece).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stream_segments_also_come_over_mobile_data_and_are_written_in_order() {
        let _g = crate::boost::test_lock();
        let (_m, d, stats, snap, most_mobile) = run_hls("hls-on", false, true).await;
        let name = snap["name"].as_str().unwrap().to_string();
        assert_eq!(std::fs::read(d.join(&name)).unwrap(), whole_stream());
        let nets = stats.nets.lock();
        assert!(nets.iter().any(|(_, mobile)| *mobile), "no segment came through the relay");
        // Each segment was fetched once: nothing was lost or repeated.
        let mut paths: Vec<&String> = nets.iter().map(|(p, _)| p).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), PIECES);
        assert_eq!(nets.len(), PIECES);
        assert!(stats.wifi_max.load(Ordering::SeqCst) <= 2, "Wi-Fi went past its two fetches");
        assert!(crate::boost::status_json()["used_bytes"].as_u64().unwrap_or(0) > 0);
        assert!(most_mobile >= 1, "the snapshot never showed a mobile segment");
        assert!(snap["bytes_mobile"].as_u64().unwrap_or(0) > 0, "{snap}");
        assert_eq!(snap["boost_mobile_bytes"].as_u64(), snap["bytes_mobile"].as_u64(), "{snap}");
        assert_eq!(snap["boost_off"], false);
        boost_reset();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Mobile data refused one segment: the download stops using it for good, that segment is fetched again over Wi-Fi,
    /// and the file is still every segment in order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_mobile_segment_turns_boost_off_and_wifi_fetches_it_again() {
        let _g = crate::boost::test_lock();
        let (m, d, stats, snap, _) = run_hls("hls-403", true, true).await;
        let name = snap["name"].as_str().unwrap().to_string();
        assert_eq!(std::fs::read(d.join(&name)).unwrap(), whole_stream());
        assert!(stats.refused.load(Ordering::SeqCst) >= 1, "mobile data was never refused");
        assert_eq!(snap["boost_off"], true);
        assert!(m.inner.lock().records.values().all(|r| r.boost_off));
        let saved = std::fs::read_to_string(d.join(STORE_FILE)).unwrap();
        assert!(saved.contains("\"boost_off\":true"), "{saved}");
        // The refused segment is among the ones Wi-Fi fetched.
        let nets = stats.nets.lock();
        for (p, mobile) in nets.iter().filter(|(_, mobile)| *mobile) {
            assert!(nets.iter().any(|(q, m2)| q == p && !*m2), "{p} was not fetched again over Wi-Fi");
            let _ = mobile;
        }
        // The segment given back is the next to write while two Wi-Fi requests are open: it still waits for a slot.
        assert!(stats.wifi_max.load(Ordering::SeqCst) <= 2, "Wi-Fi went past its two fetches");
        boost_reset();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_boost_off_stream_segments_never_use_the_relay() {
        let _g = crate::boost::test_lock();
        let (_m, d, stats, snap, _) = run_hls("hls-off", false, false).await;
        assert_eq!(std::fs::read(d.join(snap["name"].as_str().unwrap())).unwrap(), whole_stream());
        assert!(stats.nets.lock().iter().all(|(_, mobile)| !*mobile));
        assert_eq!(snap["bytes_mobile"].as_u64(), Some(0));
        assert_eq!(snap["boost_mobile_bytes"].as_u64(), Some(0));
        assert_eq!(snap["segments_mobile"].as_u64(), Some(0));
        boost_reset();
        let _ = std::fs::remove_dir_all(&d);
    }

    fn restored_parts_record(id: &str, folder: &Path, state: State) -> DlRecord {
        DlRecord {
            id: id.into(),
            url: "https://x.test/video.mp4".into(),
            name: "Video 1080p.mp4".into(),
            folder: folder.to_string_lossy().into_owned(),
            state,
            from_read: true,
            stream: Some(StreamRec { segment_query: None, key_query: None, playlist_query: None,
                kind: crate::http_dl::stream::StreamKind::Parts,
                variant_id: "v1".into(),
                audio_id: None,
                segments_done: 0,
                segments_total: 0,
                chunks: 6,
            }),
            ..DlRecord::default()
        }
    }

    async fn wait_for_probe_end(m: &Arc<Downloads>, id: &str) -> Value {
        let t0 = Instant::now();
        loop {
            let snap = m
                .snapshots()
                .into_iter()
                .find(|s| s["id"] == id)
                .unwrap_or(Value::Null);
            let st = snap["state"].as_str().unwrap_or("");
            if st != "resolving" && !st.is_empty() {
                return snap;
            }
            assert!(t0.elapsed() < Duration::from_secs(10), "timed out waiting for probe: {snap}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn serve_status(status: u16) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let reason = if status == 404 { "Not Found" } else { "Gone" };
                    let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        port
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restored_parts_download_enters_needs_link_on_redownload_and_retry() {
        let d = dir("parts-probe-410");
        let finished = restored_parts_record("dl_done", &d, State::Finished);
        let failed = restored_parts_record("dl_err", &d, State::Error(DlError::Network));
        let file = StoreFile { version: 1, downloads: vec![finished, failed] };
        std::fs::write(d.join(STORE_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        let m = Downloads::build(tokio::runtime::Handle::current(), None, &d, &d, None, vec![]);

        // After a restart `live.two_files` is `None`. Calling `retry` on a finished download invokes `redownload`.
        m.retry("dl_done").unwrap();
        let snap_done = wait_for_probe_end(&m, "dl_done").await;
        assert_eq!(m.state_of("dl_done"), Some(State::NeedsLink));
        assert_eq!(snap_done["state"], "needs_link");
        assert_eq!(snap_done["error"]["code"], "LINK_EXPIRED");
        assert_eq!(snap_done["error"]["http_status"], 410);

        // Calling `retry` on an errored parts download also probes and enters `NeedsLink` with `LINK_EXPIRED`.
        m.retry("dl_err").unwrap();
        let snap_err = wait_for_probe_end(&m, "dl_err").await;
        assert_eq!(m.state_of("dl_err"), Some(State::NeedsLink));
        assert_eq!(snap_err["state"], "needs_link");
        assert_eq!(snap_err["error"]["code"], "LINK_EXPIRED");
        assert_eq!(snap_err["error"]["http_status"], 410);

        m.shutdown();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_stream_probe_404_and_410_still_enter_http_status_error() {
        let d = dir("plain-probe-404-410");
        let port_404 = serve_status(404).await;
        let port_410 = serve_status(410).await;
        let m = Downloads::build(tokio::runtime::Handle::current(), None, &d, &d, None, vec![]);

        let id_404 = m.add(&format!("http://127.0.0.1:{port_404}/file404.bin"), "{}").unwrap().id;
        let snap_404 = wait_for_probe_end(&m, &id_404).await;
        assert_eq!(m.state_of(&id_404), Some(State::Error(DlError::HttpStatus)));
        assert_eq!(snap_404["state"], "error");
        assert_eq!(snap_404["error"]["code"], "HTTP_STATUS");
        assert_eq!(snap_404["error"]["http_status"], 404);

        let id_410 = m.add(&format!("http://127.0.0.1:{port_410}/file410.bin"), "{}").unwrap().id;
        let snap_410 = wait_for_probe_end(&m, &id_410).await;
        assert_eq!(m.state_of(&id_410), Some(State::Error(DlError::HttpStatus)));
        assert_eq!(snap_410["state"], "error");
        assert_eq!(snap_410["error"]["code"], "HTTP_STATUS");
        assert_eq!(snap_410["error"]["http_status"], 410);

        m.shutdown();
        let _ = std::fs::remove_dir_all(&d);
    }
}
