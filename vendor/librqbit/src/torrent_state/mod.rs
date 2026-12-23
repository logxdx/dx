pub mod initializing;
pub mod live;
pub mod paused;
pub mod stats;
mod streaming;
pub mod utils;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use arc_swap::ArcSwapOption;
use buffers::ByteBufOwned;
use bytes::Bytes;
use futures::FutureExt;
use futures::future::BoxFuture;
use librqbit_core::hash_id::Id20;
use librqbit_core::lengths::Lengths;

use librqbit_core::spawn_utils::spawn_with_cancel;
use librqbit_core::torrent_metainfo::ValidatedTorrentMetaV1Info;
pub use live::*;
use parking_lot::RwLock;

use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::debug_span;
use tracing::trace;
use tracing::warn;

use crate::Session;
use crate::chunk_tracker::ChunkTracker;
use crate::file_info::FileInfo;
use crate::limits::LimitsConfig;
use crate::session::TorrentId;
use crate::spawn_utils::BlockingSpawner;
use crate::storage::BoxStorageFactory;
use crate::stream_connect::StreamConnector;
use crate::torrent_state::stats::LiveStats;
use crate::type_aliases::FileInfos;
use crate::type_aliases::PeerStream;

use initializing::TorrentStateInitializing;

use self::paused::TorrentStatePaused;
pub use self::stats::{TorrentStats, TorrentStatsState};
pub use self::streaming::FileStream;

// State machine transitions.
//
// - error -> initializing
// - initializing -> paused
// - paused -> live
// - live -> paused
//
// - initializing -> error
// - live -> error
pub enum ManagedTorrentState {
    Initializing(Arc<TorrentStateInitializing>),
    Paused(TorrentStatePaused),
    Live(Arc<TorrentStateLive>),
    Error(anyhow::Error),

    // This is used when swapping between states, outside world should never see it.
    None,
}

impl ManagedTorrentState {
    pub fn name(&self) -> &'static str {
        match self {
            ManagedTorrentState::Initializing(_) => "initializing",
            ManagedTorrentState::Paused(_) => "paused",
            ManagedTorrentState::Live(_) => "live",
            ManagedTorrentState::Error(_) => "error",
            ManagedTorrentState::None => "<invalid: none>",
        }
    }

    fn assert_paused(self) -> TorrentStatePaused {
        match self {
            Self::Paused(paused) => paused,
            _ => panic!("Expected paused state"),
        }
    }

    pub(crate) fn take(&mut self) -> Self {
        std::mem::replace(self, Self::None)
    }
}

pub(crate) struct ManagedTorrentLocked {
    // The torrent might not be in "paused" state technically,
    // but the intention might be for it to stay paused.
    //
    // This should change only on "unpause".
    pub(crate) paused: bool,
    pub(crate) state: ManagedTorrentState,
    pub(crate) only_files: Option<Vec<usize>>,
}

#[derive(Default)]
pub(crate) struct ManagedTorrentOptions {
    pub force_tracker_interval: Option<Duration>,
    pub peer_connect_timeout: Option<Duration>,
    pub peer_read_write_timeout: Option<Duration>,
    pub peer_max_request_window: Option<usize>,
    pub allow_overwrite: bool,
    /// See `AddTorrentOptions::keep_missing_files`.
    pub keep_missing_files: bool,
    pub output_folder: PathBuf,
    pub ratelimits: LimitsConfig,
    pub initial_peers: Vec<SocketAddr>,
    pub peer_limit: Option<usize>,
    #[cfg(feature = "disable-upload")]
    pub _disable_upload: bool,
}

impl ManagedTorrentOptions {
    #[cfg(feature = "disable-upload")]
    pub fn disable_upload(&self) -> bool {
        self._disable_upload
    }

    #[cfg(not(feature = "disable-upload"))]
    pub const fn disable_upload(&self) -> bool {
        false
    }
}

// Torrent bencodee "info" + some precomputed fields based on it for frequent access.
pub struct TorrentMetadata {
    pub info: ValidatedTorrentMetaV1Info<ByteBufOwned>,
    pub torrent_bytes: Bytes,
    pub info_bytes: Bytes,
    pub file_infos: FileInfos,
}

impl TorrentMetadata {
    pub(crate) fn new(
        info: ValidatedTorrentMetaV1Info<ByteBufOwned>,
        torrent_bytes: Bytes,
        info_bytes: Bytes,
    ) -> anyhow::Result<Self> {
        let file_infos = info
            .iter_file_details_ext()
            .map(|fd| {
                Ok::<_, anyhow::Error>(FileInfo {
                    relative_filename: fd.details.filename.to_pathbuf(),
                    offset_in_torrent: fd.offset,
                    piece_range: fd.pieces,
                    len: fd.details.len,
                    attrs: fd.details.attrs(),
                })
            })
            .collect::<anyhow::Result<Vec<FileInfo>>>()?;

        Ok(Self {
            info,
            torrent_bytes,
            info_bytes,
            file_infos,
        })
    }

    pub fn lengths(&self) -> &Lengths {
        self.info.lengths()
    }
}

/// Common information about torrent shared among all possible states.
///
// The reason it's not inlined into ManagedTorrent is to break the Arc cycle:
// ManagedTorrent contains the current torrent state, which in turn needs access to a bunch
// of stuff, but it shouldn't access the state.
pub struct ManagedTorrentShared {
    pub id: TorrentId,
    pub info_hash: Id20,
    pub(crate) spawner: BlockingSpawner,
    pub trackers: HashSet<url::Url>,
    pub peer_id: Id20,
    pub span: tracing::Span,
    pub(crate) options: ManagedTorrentOptions,
    pub(crate) connector: Arc<StreamConnector>,
    pub(crate) storage_factory: BoxStorageFactory,
    pub(crate) session: Weak<Session>,

    // "dn" from magnet link
    pub(crate) magnet_name: Option<String>,

    pub(crate) client_name_and_version: String,

    // User-chosen download order of file indices. Upstream always downloads files sorted by file
    // name; the embedder's "Download first" changes the order at run time.
    // `ChunkTracker::iter_queued_pieces` walks `TorrentStateLocked::file_priorities` in list order, so
    // replacing that list is enough. The list is rebuilt every time the torrent goes live, and
    // `TorrentStateLive::new` only has `paused.shared` (not the `ManagedTorrent`), so the order is kept here.
    // Read when the torrent goes live; None means "keep the default sort by file name".
    pub(crate) file_priority_order: parking_lot::Mutex<Option<Vec<usize>>>,

    // Per-torrent speed limits chosen by the user. The live limiter is built once, from the immutable
    // `options.ratelimits`, when the live state is created; the embedder changes limits at run time, so
    // the choice is kept here (for the same reason as `file_priority_order`) and the live limiter is
    // updated in place.
    // Read when the torrent goes live; None means "use `options.ratelimits`".
    pub(crate) ratelimits_override: parking_lot::Mutex<Option<LimitsConfig>>,

    // "Stop when done": once every selected piece is in, no piece data is sent to any peer.
    // Read on every chunk the writer sends, so it holds from the finishing piece on, whatever the embedder's
    // own planning loop is doing. That loop stops a finished torrent, but it runs about once a second and
    // can wait longer on its own lock (a move, a recheck); peers that already had us unchoking them would
    // keep pulling pieces in that gap. Kept in the shared state so it holds across pause and live.
    pub(crate) maglev_no_seed: std::sync::atomic::AtomicBool,

    /// The web seeds (BEP 19) of the torrent.
    pub(crate) web_seeds: crate::webseed::WebSeeds,
    // Tracker list edited by the user. `trackers` above is filled once in `add_torrent` and never
    // changes; it is handed to `TrackerComms::start` as a fixed set each time a peer stream is built
    // (`Session::make_peer_rx_managed_torrent`), so an edit takes effect on the next start or unpause.
    // `None` here means "use `trackers`"; `Some(empty)` means no trackers.
    // Not persisted: the session JSON still stores `trackers`, so the embedder keeps its own edits and
    // applies them again after every restore, recheck and move.
    pub(crate) trackers_override: parking_lot::Mutex<Option<HashSet<url::Url>>>,
    // The include set the next storage `init` opens files for. Set just before
    // `create_and_init` (`Session::add_torrent`, and the restart from the error state in `start`);
    // it lives here because `StorageFactory::create_and_init(shared, metadata)` has no room for it.
    // `None` means every file.
    pub(crate) init_only_files: parking_lot::Mutex<Option<Vec<usize>>>,
}

impl ManagedTorrentShared {
    pub(crate) fn client_name_and_version(&self) -> &str {
        &self.client_name_and_version
    }
}

pub struct ManagedTorrent {
    // Static torrent configuration that doesn't change.
    pub shared: Arc<ManagedTorrentShared>,
    // Torrent metadata. Maybe be None when the magnet is resolving (not implemented yet)
    pub metadata: ArcSwapOption<TorrentMetadata>,
    pub(crate) state_change_notify: Notify,
    pub(crate) locked: RwLock<ManagedTorrentLocked>,
}

impl ManagedTorrent {
    pub fn id(&self) -> TorrentId {
        self.shared.id
    }

    pub fn name(&self) -> Option<String> {
        if let Some(m) = &*self.metadata.load() {
            return m
                .info
                .name()
                .map(|n| n.into_owned())
                .or_else(|| self.shared.magnet_name.clone());
        }
        self.shared.magnet_name.clone()
    }

    pub fn shared(&self) -> &ManagedTorrentShared {
        &self.shared
    }

    /// The resolved on-disk folder this torrent's files are written under.
    pub fn output_folder(&self) -> &Path {
        &self.shared.options.output_folder
    }

    pub fn with_metadata<R>(
        &self,
        mut f: impl FnMut(&Arc<TorrentMetadata>) -> R,
    ) -> anyhow::Result<R> {
        let r = self.metadata.load();
        let r = r.as_ref().context("torrent is not resolved")?;
        Ok(f(r))
    }

    pub fn info_hash(&self) -> Id20 {
        self.shared.info_hash
    }

    pub fn only_files(&self) -> Option<Vec<usize>> {
        self.locked.read().only_files.clone()
    }

    /// Sets the order in which files are downloaded (file indices, most urgent first).
    ///
    /// Indices that are out of range or repeated are ignored, and files missing from `order` are
    /// tried after the listed ones, in index order. The order is stored so that it also applies the
    /// next time the torrent goes live (after pause, or after initializing); if the torrent is live
    /// now, the live list is replaced at once.
    ///
    /// The order only changes which file's pieces are requested first: it does not weight bandwidth,
    /// pieces already requested are not cancelled, and files outside `only_files` are still skipped
    /// wherever they sit in the list.
    pub fn set_file_priority_order(&self, order: Vec<usize>) {
        // Store first, then `live()` (which takes `locked.read()`). A concurrent paused-to-live
        // transition holds `locked.write()` while it builds the live state, so either the new live
        // state reads the stored order, or `live()` waits for it and then updates it.
        *self.shared.file_priority_order.lock() = Some(order.clone());
        if let Some(live) = self.live() {
            live.set_file_priority_order(order);
        }
    }

    /// Sets this torrent's own speed limits (`None` = no per-torrent limit in that direction).
    ///
    /// The limits are stored so that they also apply the next time the torrent goes live (after pause,
    /// or after initializing); if the torrent is live now, its limiter is updated at once. The session
    /// limits (`Session::ratelimits`) still apply on top of these.
    pub fn set_ratelimits(&self, cfg: LimitsConfig) {
        // Same ordering as `set_file_priority_order`, for the same race with going live.
        *self.shared.ratelimits_override.lock() = Some(cfg);
        if let Some(live) = self.live() {
            live.set_ratelimits(cfg);
        }
    }

    /// `true` stops all upload of this torrent once it is finished: no peer is unchoked
    /// after that, piece requests are dropped, and chunks already queued are not written. Downloading is untouched.
    pub fn set_maglev_no_seed(&self, on: bool) {
        self.shared.maglev_no_seed.store(on, Ordering::Release);
    }

    /// The value `set_maglev_no_seed` last stored.
    pub fn maglev_no_seed(&self) -> bool {
        self.shared.maglev_no_seed.load(Ordering::Acquire)
    }

    /// The announce URLs this torrent uses now, sorted. It is the edited list when
    /// `set_trackers` was called, otherwise the list the torrent was added with.
    pub fn trackers(&self) -> Vec<String> {
        let mut v: Vec<String> = match &*self.shared.trackers_override.lock() {
            Some(set) => set.iter().map(|u| u.to_string()).collect(),
            None => self.shared.trackers.iter().map(|u| u.to_string()).collect(),
        };
        v.sort();
        v
    }

    /// Replaces the announce URLs. Entries that do not parse as URLs are dropped.
    ///
    /// The new list is read by `Session::make_peer_rx_managed_torrent`, which runs each time the
    /// torrent is started or unpaused. A torrent that is live keeps announcing to the old list until it
    /// is paused and unpaused; the caller does that when it wants the change to take effect at once.
    ///
    /// Takes strings so callers need no `url` dependency. A private torrent announces to only one
    /// tracker picked from the set (`make_peer_rx`), so the embedder does not edit a private torrent's list.
    pub fn set_trackers(&self, urls: Vec<String>) {
        let set: HashSet<url::Url> = urls
            .iter()
            .filter_map(|u| url::Url::parse(u).ok())
            .collect();
        *self.shared.trackers_override.lock() = Some(set);
    }

    /// Drops the open handle of file `idx`, so the next
    /// write re-opens (re-creates) it by path. Works while the torrent is initializing, paused or live;
    /// in any other state there is no storage and it does nothing.
    ///
    /// A file deleted from outside keeps its open handle to the deleted inode, so writes would vanish
    /// into it; the embedder calls this for every included file it finds gone. The live storage is the
    /// same `Box<dyn TorrentStorage>` that `TorrentStatePaused::files` hands over on unpause, so a closed
    /// handle stays closed across pause and unpause.
    pub fn close_file(&self, idx: usize) -> anyhow::Result<()> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Initializing(i) => i.files.close_file(idx),
            ManagedTorrentState::Paused(p) => p.files.close_file(idx),
            ManagedTorrentState::Live(l) => l.files.close_file(idx),
            ManagedTorrentState::Error(_) | ManagedTorrentState::None => Ok(()),
        }
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&ManagedTorrentState) -> R) -> R {
        f(&self.locked.read().state)
    }

    pub(crate) fn with_state_mut<R>(&self, f: impl FnOnce(&mut ManagedTorrentState) -> R) -> R {
        f(&mut self.locked.write().state)
    }

    pub(crate) fn with_chunk_tracker<R>(
        &self,
        f: impl FnOnce(&ChunkTracker) -> R,
    ) -> anyhow::Result<R> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Paused(p) => Ok(f(&p.chunk_tracker)),
            ManagedTorrentState::Live(l) => Ok(f(l
                .lock_read("chunk_tracker")
                .get_chunks()
                .context("error getting chunks")?)),
            _ => bail!("no chunk tracker, torrent neither paused nor live"),
        }
    }

    /// Get the live state if the torrent is live.
    pub fn live(&self) -> Option<Arc<TorrentStateLive>> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Live(live) => Some(live.clone()),
            _ => None,
        }
    }

    // Get live torrent but wait a bit until it's initialized if it is
    pub(crate) async fn live_wait_initializing(
        &self,
        duration: Duration,
    ) -> Option<Arc<TorrentStateLive>> {
        timeout(duration, self.wait_until_initialized())
            .await
            .ok()?
            .ok()?;
        self.live()
    }

    fn stop_with_error(&self, error: anyhow::Error) {
        let mut g = self.locked.write();

        match g.state.take() {
            ManagedTorrentState::Live(live) => {
                if let Err(err) = live.pause() {
                    warn!(
                        id = self.shared.id,
                        info_hash = ?self.shared.info_hash,
                        "error pausing live torrent during fatal error handling: {err:#}",
                    );
                }
            }
            ManagedTorrentState::Error(e) => {
                warn!(
                    id = self.shared.id,
                    info_hash = ?self.shared.info_hash,
                    "bug: torrent already was in error state when trying to stop it. Previous error was: {e:#}",
                );
            }
            ManagedTorrentState::None => {
                warn!(
                    id = self.shared.id,
                    info_hash = ?self.shared.info_hash,
                    "bug: torrent encountered in None state during fatal error handling"
                )
            }
            _ => {}
        };

        self.state_change_notify.notify_waiters();

        g.state = ManagedTorrentState::Error(error)
    }

    /// peer_rx: the peer stream. If start_paused=false, must be set.
    /// start_paused: if set, the torrent will initialize (check file integrity), but will not start
    pub(crate) fn start(
        self: &Arc<Self>,
        peer_rx: Option<PeerStream>,
        start_paused: bool,
    ) -> anyhow::Result<()> {
        fn _start<'a>(
            t: &'a Arc<ManagedTorrent>,
            peer_rx: Option<PeerStream>,
            start_paused: bool,
            session: Arc<Session>,
            g: Option<parking_lot::RwLockWriteGuard<'a, ManagedTorrentLocked>>,
            token: CancellationToken,
        ) -> anyhow::Result<()> {
            let mut g = g.unwrap_or_else(|| t.locked.write());

            match &g.state {
                ManagedTorrentState::Live(_) => {
                    bail!("torrent is already live");
                }
                ManagedTorrentState::Initializing(init) => {
                    let init = init.clone();
                    init.clear_pause_request();
                    if !init.try_start_check() {
                        return Ok(());
                    }

                    let t = t.clone();
                    let span = t.shared().span.clone();
                    let token = token.clone();

                    spawn_with_cancel(
                        debug_span!(parent: span.clone(), "initialize_and_start"),
                        "initialize_and_start",
                        token.clone(),
                        async move {
                            let concurrent_init_semaphore =
                                session.concurrent_initialize_semaphore.clone();
                            let _permit = concurrent_init_semaphore
                                .acquire()
                                .await
                                .context("bug: concurrent init semaphore was closed")?;

                            let check_result = init.check().await;
                            init.finish_check();

                            match check_result {
                                Ok(paused) => {
                                    let mut g = t.locked.write();
                                    if let ManagedTorrentState::Initializing(_) = &g.state {
                                    } else {
                                        debug!(
                                            "no need to start torrent anymore, as it switched state from initializing"
                                        );
                                        return Ok(());
                                    }

                                    g.state = ManagedTorrentState::Paused(paused);
                                    t.state_change_notify.notify_waiters();
                                    _start(&t, peer_rx, start_paused, session, Some(g), token)
                                }
                                Err(err) => {
                                    if init.is_pause_requested() {
                                        debug!("initial check paused");
                                        t.state_change_notify.notify_waiters();
                                        return Ok(());
                                    }

                                    let result = anyhow::anyhow!("{:?}", err);
                                    t.locked.write().state = ManagedTorrentState::Error(err);
                                    t.state_change_notify.notify_waiters();
                                    Err(result)
                                }
                            }
                        },
                    );
                    Ok(())
                }
                ManagedTorrentState::Paused(_) => {
                    if start_paused {
                        return Ok(());
                    }
                    let paused = g.state.take().assert_paused();
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let live = TorrentStateLive::new(paused, tx, token.clone())?;
                    g.state = ManagedTorrentState::Live(live.clone());
                    t.state_change_notify.notify_waiters();

                    spawn_fatal_errors_receiver(t, rx, token);
                    if let Some(peer_rx) = peer_rx {
                        spawn_peer_adder(&live, peer_rx);
                    }
                    Ok(())
                }
                ManagedTorrentState::Error(_) => {
                    let metadata = t.metadata.load_full().expect("TODO");
                    *t.shared.init_only_files.lock() = g.only_files.clone();
                    let initializing = Arc::new(TorrentStateInitializing::new(
                        t.shared.clone(),
                        metadata.clone(),
                        g.only_files.clone(),
                        t.shared
                            .storage_factory
                            .create_and_init(t.shared(), &metadata)?,
                        true,
                    ));
                    g.state = ManagedTorrentState::Initializing(initializing.clone());
                    t.state_change_notify.notify_waiters();

                    // Recurse.
                    _start(t, peer_rx, start_paused, session, Some(g), token)
                }
                ManagedTorrentState::None => bail!("bug: torrent is in empty state"),
            }
        }

        let session = self
            .shared
            .session
            .upgrade()
            .context("session is dead, cannot start torrent")?;
        let mut g = self.locked.write();
        g.paused = start_paused;
        let cancellation_token = session.cancellation_token().child_token();

        _start(
            self,
            peer_rx,
            start_paused,
            session,
            Some(g),
            cancellation_token,
        )
    }

    pub fn is_paused(&self) -> bool {
        self.locked.read().paused
    }

    /// Pause the torrent if it's live.
    pub(crate) fn pause(&self) -> anyhow::Result<()> {
        let mut g = self.locked.write();
        match &g.state {
            ManagedTorrentState::Live(live) => {
                let paused = live.pause()?;
                g.state = ManagedTorrentState::Paused(paused);
                g.paused = true;
                self.state_change_notify.notify_waiters();
                Ok(())
            }
            ManagedTorrentState::Initializing(init) => {
                let init = init.clone();
                g.paused = true;
                init.request_pause();
                self.state_change_notify.notify_waiters();
                Ok(())
            }
            ManagedTorrentState::Paused(_) => {
                bail!("torrent is already paused");
            }
            ManagedTorrentState::Error(_) => {
                bail!("can't pause torrent in error state")
            }
            ManagedTorrentState::None => bail!("bug: torrent is in empty state"),
        }
    }

    /// Get stats.
    pub fn stats(&self) -> TorrentStats {
        use stats::TorrentStatsState as S;
        let mut resp = TorrentStats {
            total_bytes: self
                .metadata
                .load()
                .as_ref()
                .map(|r| r.info.lengths().total_length())
                .unwrap_or_default(),
            file_progress: Vec::new(),
            state: S::Error,
            error: None,
            progress_bytes: 0,
            uploaded_bytes: 0,
            finished: false,
            live: None,
        };

        {
            let g = self.locked.read();
            match &g.state {
                ManagedTorrentState::Initializing(i) => {
                    resp.state = S::Initializing { paused: g.paused };
                    resp.progress_bytes = i.checked_bytes.load(Ordering::Relaxed);
                }
                ManagedTorrentState::Paused(p) => {
                    resp.state = S::Paused;
                    let hns = p.hns();
                    resp.total_bytes = hns.total();
                    resp.progress_bytes = hns.progress();
                    resp.finished = hns.finished();
                    resp.file_progress = p.chunk_tracker.per_file_have_bytes().to_owned();
                }
                ManagedTorrentState::Live(l) => {
                    resp.state = S::Live;
                    let live_stats = LiveStats::from(l.as_ref());
                    let hns = l.get_hns().unwrap_or_default();
                    resp.total_bytes = hns.total();
                    resp.progress_bytes = hns.progress();
                    resp.finished = hns.finished();
                    resp.uploaded_bytes = l.get_uploaded_bytes();
                    resp.file_progress = l
                        .lock_read("file_progress")
                        .get_chunks()
                        .ok()
                        .map(|c| c.per_file_have_bytes().to_owned())
                        .unwrap_or_default();
                    resp.live = Some(live_stats);
                }
                ManagedTorrentState::Error(e) => {
                    resp.state = S::Error;
                    resp.error = Some(format!("{e:?}"))
                }
                ManagedTorrentState::None => {
                    resp.state = S::Error;
                    resp.error = Some("bug: torrent in broken \"None\" state".to_string());
                }
            }
        }

        resp
    }

    #[inline(never)]
    pub fn wait_until_initialized(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            // TODO: rewrite, this polling is horrible
            loop {
                let done = self.with_state(|s| match s {
                    ManagedTorrentState::Initializing(_) => Ok(false),
                    ManagedTorrentState::Error(e) => bail!("{:?}", e),
                    ManagedTorrentState::None => bail!("bug: torrent state is None"),
                    _ => Ok(true),
                })?;
                if done {
                    return Ok(());
                }
                let _ = timeout(
                    Duration::from_millis(100),
                    self.state_change_notify.notified(),
                )
                .await;
            }
        }
        .boxed()
    }

    #[inline(never)]
    pub fn wait_until_completed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            // TODO: rewrite, this polling is horrible
            let live = loop {
                let live = self.with_state(|s| match s {
                    ManagedTorrentState::Initializing(_) | ManagedTorrentState::Paused(_) => {
                        Ok(None)
                    }
                    ManagedTorrentState::Live(l) => Ok(Some(l.clone())),
                    ManagedTorrentState::Error(e) => bail!("{:?}", e),
                    ManagedTorrentState::None => bail!("bug: torrent state is None"),
                })?;
                if let Some(live) = live {
                    break live;
                }
                let _ = timeout(Duration::from_secs(1), self.state_change_notify.notified()).await;
            };

            live.wait_until_completed().await;
            Ok(())
        }
        .boxed()
    }

    // Returns true if needed to unpause torrent.
    // This is just implementation detail - it's easier to pause/unpause than to tinker with internals.
    pub(crate) fn update_only_files(&self, only_files: &HashSet<usize>) -> anyhow::Result<()> {
        let metadata = self.metadata.load();
        let metadata = metadata.as_ref().context("torrent is not resolved")?;
        let file_count = metadata.file_infos.len();
        for f in only_files.iter().copied() {
            if f >= file_count {
                anyhow::bail!("only_files contains invalid value {f}")
            }
        }

        // if live, need to update chunk tracker
        // - if already finished: need to pause, then unpause (to reopen files etc)
        // if paused, need to update chunk tracker

        let mut g = self.locked.write();
        match &mut g.state {
            ManagedTorrentState::Initializing(_) => bail!("can't update initializing torrent"),
            ManagedTorrentState::Error(_) => {}
            ManagedTorrentState::None => {}
            ManagedTorrentState::Paused(p) => {
                p.update_only_files(only_files)?;
            }
            ManagedTorrentState::Live(l) => {
                l.update_only_files(only_files)?;
            }
        };

        g.only_files = Some(only_files.iter().copied().collect());
        Ok(())
    }

    /// The data of `files` is gone or no longer trusted.
    /// Clears the have bits of every piece that overlaps them (boundary pieces too), keeps the files in the
    /// selection so they download again, and drops their open handles. Returns the verified bytes they held.
    /// Only works while the torrent is paused; the caller pauses a live torrent first and starts it again.
    /// Nothing is deleted from disk ("Download again").
    pub fn forget_files_data(&self, files: &HashSet<usize>) -> anyhow::Result<u64> {
        let metadata = self.metadata.load();
        let metadata = metadata.as_ref().context("torrent is not resolved")?;
        let file_infos = &metadata.file_infos;
        for f in files.iter().copied() {
            match file_infos.get(f) {
                Some(fi) if !fi.attrs.padding => {}
                _ => anyhow::bail!("forget_files_data contains invalid value {f}"),
            }
        }
        let mut g = self.locked.write();
        let selection: HashSet<usize> = match &g.only_files {
            Some(o) => o.iter().copied().collect(),
            None => (0..file_infos.len()).collect(),
        };
        match &mut g.state {
            ManagedTorrentState::Paused(p) => p.forget_files_data(&selection, files),
            _ => bail!("torrent must be paused to forget file data"),
        }
    }

    /// Deletes the data of `remove` and stops downloading
    /// those files. Returns the verified bytes they held.
    ///
    /// `update_only_files` alone only deselects: it never forgets pieces already had and never deletes a
    /// file. The have bits must go too, or fast resume would claim bytes that are gone (and, since it
    /// clears the whole bitfield when one checked piece fails, force a full recheck).
    ///
    /// Only works while the torrent is paused (the caller pauses a live torrent first and starts it
    /// again afterwards, unless no file is left selected: then there is nothing to download and it
    /// stays paused), because a live torrent has pieces in flight and open writers on the files, and a
    /// failed chunk write is fatal to the torrent.
    /// The selection shrinks by `remove`, and may become empty: `Some(vec![])` means "download nothing" (only
    /// `None` means every file), so it must never be turned back into `None`. An empty set survives a
    /// restart: the session JSON stores `[]`, `into_add_torrent` hands back `Some(vec![])` and
    /// `compute_selected_pieces` selects no piece (only a magnet's `so=` reads `[]` as "none given", and
    /// that form is used only when no `.torrent` bytes are stored; see
    /// `session_persistence::tests::test_empty_only_files_round_trip`). The chunk tracker
    /// and the persisted bitfield are updated before the files are deleted, so if deleting fails
    /// part-way the error is returned but the torrent already agrees with what is on disk.
    pub fn remove_files_data(&self, remove: &HashSet<usize>) -> anyhow::Result<u64> {
        let metadata = self.metadata.load();
        let metadata = metadata.as_ref().context("torrent is not resolved")?;
        let file_infos = &metadata.file_infos;
        for f in remove.iter().copied() {
            match file_infos.get(f) {
                Some(fi) if !fi.attrs.padding => {}
                _ => anyhow::bail!("remove_files contains invalid value {f}"),
            }
        }

        let mut g = self.locked.write();
        let current: Vec<usize> = match &g.only_files {
            Some(o) => o.clone(),
            None => (0..file_infos.len()).collect(),
        };
        let new_only_files: HashSet<usize> = current
            .into_iter()
            .filter(|i| !remove.contains(i))
            .filter(|i| file_infos.get(*i).map(|fi| !fi.attrs.padding).unwrap_or(false))
            .collect();
        let outcome = match &mut g.state {
            ManagedTorrentState::Paused(p) => p.remove_files_data(&new_only_files, remove)?,
            _ => bail!("torrent must be paused to remove files"),
        };
        g.only_files = Some(new_only_files.into_iter().collect());
        match outcome.io_error {
            Some(e) => Err(e),
            None => Ok(outcome.freed_bytes),
        }
    }
}

pub type ManagedTorrentHandle = Arc<ManagedTorrent>;

fn spawn_fatal_errors_receiver(
    state: &Arc<ManagedTorrent>,
    rx: tokio::sync::oneshot::Receiver<anyhow::Error>,
    token: CancellationToken,
) {
    let span = state.shared.span.clone();
    let id = state.shared.id;
    let info_hash = state.shared.info_hash;
    let state = Arc::downgrade(state);
    spawn_with_cancel::<&'static str>(
        debug_span!(parent: span, "fatal_errors_receiver"),
        "fatal_errors_receiver",
        token,
        async move {
            let e = match rx.await {
                Ok(e) => e,
                Err(_) => return Ok(()),
            };
            if let Some(state) = state.upgrade() {
                state.stop_with_error(e);
            } else {
                warn!(
                    ?id,
                    ?info_hash,
                    "tried to stop the torrent with error, but couldn't upgrade the arc"
                );
            }
            Ok(())
        },
    );
}

fn spawn_peer_adder(live: &Arc<TorrentStateLive>, mut peer_rx: PeerStream) {
    live.spawn(
        debug_span!(parent: live.torrent().span.clone(), "external_peer_adder"),
        format!("[{}]external_peer_adder", live.shared.id),
        {
            let live = live.clone();
            async move {
                let live = {
                    let weak = Arc::downgrade(&live);
                    drop(live);
                    weak
                };

                loop {
                    match timeout(Duration::from_secs(5), peer_rx.next()).await {
                        Ok(Some(peer)) => {
                            trace!(?peer, "received peer");
                            let live = match live.upgrade() {
                                Some(live) => live,
                                None => return Ok(()),
                            };
                            live.add_peer_if_not_seen(peer)?;
                        }
                        Ok(None) => {
                            debug!("peer_rx closed, closing peer adder");
                            return Ok(());
                        }
                        // If timeout, check if the torrent is live.
                        Err(_) if live.strong_count() == 0 => {
                            debug!("timed out waiting for peers, torrent isn't live, closing peer adder");
                            return Ok(());
                        }
                        Err(_) => continue,
                    }
                }
            }
        },
    );
}
