// MAGLEV PATCH: when to encrypt, the plain redial, and the limits around it.
// The redial and plain-detection logic is adapted from rqbit's "feat(mse): Message Stream
// Encryption (MSE) support" by lingdianshiren (commit 9b7877cbd884f77c8923e81287b6ed4bf2b2c67f,
// `connect_with_handshake` and `accept_with_handshake` in crates/librqbit/src/stream_connect.rs),
// Apache License 2.0. The per-address memory, the incoming limiter and the callback timing are
// Maglev's.

//! When to encrypt a peer connection, and what to do when the other side can't.
//!
//! | Policy  | Outgoing first try                         | On encrypted failure | Incoming plain | Incoming encrypted |
//! |---------|--------------------------------------------|----------------------|----------------|--------------------|
//! | Prefer  | encrypted, unless plain worked recently    | one plain redial     | accept         | accept (rationed)  |
//! | Require | encrypted, unless refused recently: fail   | fail                 | refuse         | accept (rationed)  |
//! | Disable | plain                                      | -                    | accept         | refuse             |

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures::TryFutureExt;
use parking_lot::Mutex;
use peer_binary_protocol::Handshake;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, Semaphore},
};
use tracing::{debug, info};

use super::{
    BT_HANDSHAKE_LEN, BT_PROTOCOL_PREFIX, Busy, HandshakeParams, OutgoingOutcome, PrefixReader,
};
use crate::{
    Error, Result,
    peer_connection::with_timeout,
    read_buf::ReadBuf,
    stream_connect::{ConnectionKind, StreamConnector},
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
    vectored_traits::AsyncReadVectoredIntoCompat,
};

/// Same meaning as qBittorrent's Prefer / Require / Disable encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Policy {
    /// Encrypted first, plain if the peer can't. Accepts both.
    Prefer,
    /// Encrypted only, both ways.
    Require,
    /// Plain only, as upstream librqbit. The default, so nothing changes unless asked.
    #[default]
    Disable,
}

/// How long an address is remembered as plain-only or as refusing.
pub(crate) const MEMORY_TTL: Duration = Duration::from_secs(30 * 60);
/// Most addresses remembered; when full, the oldest goes.
pub(crate) const MEMORY_CAP: usize = 4096;
/// Incoming key exchanges running at once.
pub(crate) const INCOMING_CONCURRENT: usize = 8;
/// Incoming key exchanges started per second (and the burst).
pub(crate) const INCOMING_PER_SECOND: f64 = 20.0;
/// Key exchanges timed before the median is logged once.
const TIMING_SAMPLES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Remembered {
    /// Prefer only: the encrypted try failed and the plain redial's handshake was accepted.
    PlainWorked,
    /// Require only: the peer answered plain or hung up before sending its key, so the
    /// address can't encrypt. Never for a timeout or a failure after the key.
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstTry {
    Encrypted,
    Plain { from_memory: bool },
    /// Require and the address refused recently: fail without opening a socket.
    FailNow,
}

#[derive(Default)]
struct Memory {
    entries: HashMap<SocketAddr, (Remembered, Instant)>,
}

impl Memory {
    fn get(&mut self, addr: SocketAddr, kind: Remembered, now: Instant) -> bool {
        let Some(&(remembered, at)) = self.entries.get(&addr) else {
            return false;
        };
        if now.saturating_duration_since(at) >= MEMORY_TTL {
            self.entries.remove(&addr);
            return false;
        }
        remembered == kind
    }

    fn put(&mut self, addr: SocketAddr, kind: Remembered, now: Instant) {
        if !self.entries.contains_key(&addr) && self.entries.len() >= MEMORY_CAP {
            self.entries
                .retain(|_, (_, at)| now.saturating_duration_since(*at) < MEMORY_TTL);
            if self.entries.len() >= MEMORY_CAP {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(a, _)| *a);
                if let Some(oldest) = oldest {
                    self.entries.remove(&oldest);
                }
            }
        }
        self.entries.insert(addr, (kind, now));
    }
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

/// Per session: the policy, the per-address memory, the incoming limiter and counters.
pub struct MseContext {
    policy: Policy,
    memory: Mutex<Memory>,
    incoming_slots: Arc<Semaphore>,
    bucket: Mutex<Option<Bucket>>,
    in_flight: Arc<AtomicUsize>,
    peak_in_flight: Arc<AtomicUsize>,
    shed: AtomicU64,
    timings: Mutex<Vec<Duration>>,
}

impl std::fmt::Debug for MseContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MseContext")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Default for MseContext {
    fn default() -> Self {
        Self::new(Policy::default())
    }
}

/// Held while an incoming key exchange runs.
pub(crate) struct ExchangeGuard {
    _permit: OwnedSemaphorePermit,
    in_flight: Arc<AtomicUsize>,
}

impl Drop for ExchangeGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl MseContext {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            memory: Mutex::new(Memory::default()),
            incoming_slots: Arc::new(Semaphore::new(INCOMING_CONCURRENT)),
            bucket: Mutex::new(None),
            in_flight: Arc::new(AtomicUsize::new(0)),
            peak_in_flight: Arc::new(AtomicUsize::new(0)),
            shed: AtomicU64::new(0),
            timings: Mutex::new(Vec::with_capacity(TIMING_SAMPLES)),
        }
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    /// Incoming connections closed before any key exchange because the limiter said no.
    pub fn shed(&self) -> u64 {
        self.shed.load(Ordering::Relaxed)
    }

    pub(crate) fn first_try(&self, addr: SocketAddr, now: Instant) -> FirstTry {
        match self.policy {
            Policy::Disable => FirstTry::Plain { from_memory: false },
            Policy::Prefer => {
                if self.memory.lock().get(addr, Remembered::PlainWorked, now) {
                    FirstTry::Plain { from_memory: true }
                } else {
                    FirstTry::Encrypted
                }
            }
            Policy::Require => {
                if self.memory.lock().get(addr, Remembered::Refused, now) {
                    FirstTry::FailNow
                } else {
                    FirstTry::Encrypted
                }
            }
        }
    }

    /// Prefer: the encrypted try failed and the plain redial's handshake was accepted.
    pub(crate) fn plain_worked(&self, addr: SocketAddr, now: Instant) {
        if self.policy == Policy::Prefer {
            self.memory.lock().put(addr, Remembered::PlainWorked, now);
        }
    }

    /// Require: the peer answered plain or hung up before sending its key.
    pub(crate) fn refused(&self, addr: SocketAddr, now: Instant) {
        if self.policy == Policy::Require {
            self.memory.lock().put(addr, Remembered::Refused, now);
        }
    }

    /// A remembered-plain address failed before its handshake: try encrypted next time.
    pub(crate) fn forget(&self, addr: SocketAddr) {
        self.memory.lock().entries.remove(&addr);
    }

    #[cfg(test)]
    pub(crate) fn remembered(&self, addr: SocketAddr) -> Option<Remembered> {
        self.memory.lock().entries.get(&addr).map(|(k, _)| *k)
    }

    /// Writes an entry whatever the policy, so tests can check that each policy ignores
    /// the other kind.
    #[cfg(test)]
    pub(crate) fn remember_raw(&self, addr: SocketAddr, kind: Remembered, at: Instant) {
        self.memory.lock().put(addr, kind, at);
    }

    #[cfg(test)]
    pub(crate) fn remembered_len(&self) -> usize {
        self.memory.lock().entries.len()
    }

    #[cfg(test)]
    pub(crate) fn peak_in_flight(&self) -> usize {
        self.peak_in_flight.load(Ordering::Relaxed)
    }

    /// A slot for one incoming key exchange, or `None` (and counted as shed) when 8 are
    /// already running or more than 20 started in the last second.
    pub(crate) fn try_start_incoming_exchange(&self, now: Instant) -> Option<ExchangeGuard> {
        let Ok(permit) = self.incoming_slots.clone().try_acquire_owned() else {
            self.shed.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        {
            let mut bucket = self.bucket.lock();
            let b = bucket.get_or_insert(Bucket {
                tokens: INCOMING_PER_SECOND,
                at: now,
            });
            let refill = now.saturating_duration_since(b.at).as_secs_f64() * INCOMING_PER_SECOND;
            b.tokens = (b.tokens + refill).min(INCOMING_PER_SECOND);
            b.at = now;
            if b.tokens < 1.0 {
                self.shed.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            b.tokens -= 1.0;
        }
        let now_running = self.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        self.peak_in_flight.fetch_max(now_running, Ordering::Relaxed);
        Some(ExchangeGuard {
            _permit: permit,
            in_flight: self.in_flight.clone(),
        })
    }

    /// Times the first 20 key exchanges of the session and logs their median once, so the
    /// cost on a real phone shows up in its log.
    pub(crate) fn record_key_exchange(&self, took: Duration) {
        let mut timings = self.timings.lock();
        if timings.len() >= TIMING_SAMPLES {
            return;
        }
        timings.push(took);
        if timings.len() == TIMING_SAMPLES {
            let mut sorted = timings.clone();
            sorted.sort();
            let median = sorted[TIMING_SAMPLES / 2];
            info!(
                median_us = u64::try_from(median.as_micros()).unwrap_or(u64::MAX),
                max_us = u64::try_from(sorted[TIMING_SAMPLES - 1].as_micros()).unwrap_or(u64::MAX),
                "peer encryption: key exchange median over the first {TIMING_SAMPLES}"
            );
        }
    }
}

/// Opens a connection to a peer. The real one is `StreamConnector`; tests script it.
pub(crate) trait Dial: Send + Sync {
    fn dial(
        &self,
        addr: SocketAddr,
    ) -> impl std::future::Future<Output = Result<(ConnectionKind, BoxAsyncReadVectored, BoxAsyncWrite)>>
    + Send;
}

impl Dial for StreamConnector {
    fn dial(
        &self,
        addr: SocketAddr,
    ) -> impl std::future::Future<Output = Result<(ConnectionKind, BoxAsyncReadVectored, BoxAsyncWrite)>>
    + Send {
        self.connect(addr)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Timeouts {
    /// Each socket connect.
    pub connect: Duration,
    /// The whole encrypted exchange, and each plain handshake write.
    pub rw: Duration,
}

/// A connected socket with our handshake sent. The caller reads the peer's handshake.
pub(crate) struct Attempt {
    pub kind: ConnectionKind,
    pub read: BoxAsyncReadVectored,
    pub write: BoxAsyncWrite,
    pub encrypted: bool,
    /// Prefer: the encrypted try failed and this is the plain redial. If the peer's
    /// handshake is then accepted, call `MseContext::plain_worked`.
    pub fell_back: bool,
    /// The memory chose plain. If the peer's handshake then fails, call `MseContext::forget`.
    pub plain_from_memory: bool,
}

async fn dial_once<D: Dial>(
    dialer: &D,
    addr: SocketAddr,
    timeouts: Timeouts,
    on_socket: &mut impl FnMut(ConnectionKind, Duration),
) -> Result<(ConnectionKind, BoxAsyncReadVectored, BoxAsyncWrite)> {
    let started = Instant::now();
    let (kind, read, write) =
        with_timeout("connecting", timeouts.connect, dialer.dial(addr)).await?;
    on_socket(kind, started.elapsed());
    Ok((kind, read, write))
}

async fn send_plain(
    write: &mut BoxAsyncWrite,
    handshake: &[u8; BT_HANDSHAKE_LEN],
    timeouts: Timeouts,
) -> Result<()> {
    with_timeout(
        "writing",
        timeouts.rw,
        write.write_all(handshake).map_err(Error::WriteHandshake),
    )
    .await
}

/// Connects to `addr` and sends our handshake, encrypted or plain as the policy and the
/// memory say, with at most one plain redial.
///
/// `on_socket` runs right after each socket opens, before any handshake byte, with the
/// transport and the connect time: the caller frees its half-open slot and counts the
/// connect there, so a slow encrypted exchange never holds a half-open slot. A failed
/// connect is returned as is and never redialled; that is reachability, not encryption.
pub(crate) async fn connect_outgoing<D: Dial>(
    ctx: &MseContext,
    dialer: &D,
    addr: SocketAddr,
    handshake: &Handshake,
    timeouts: Timeouts,
    mut on_socket: impl FnMut(ConnectionKind, Duration),
) -> Result<Attempt> {
    let mut ia = [0u8; BT_HANDSHAKE_LEN];
    let _ = handshake.serialize_unchecked_len(&mut ia);

    match ctx.first_try(addr, Instant::now()) {
        FirstTry::FailNow => return Err(Error::EncryptionRefused),
        FirstTry::Plain { from_memory } => {
            let sent = async {
                let (kind, read, mut write) =
                    dial_once(dialer, addr, timeouts, &mut on_socket).await?;
                send_plain(&mut write, &ia, timeouts).await?;
                Ok::<_, Error>((kind, read, write))
            }
            .await;
            let (kind, read, write) = match sent {
                Ok(v) => v,
                Err(e) => {
                    // The memory said plain and plain failed before any handshake came back:
                    // the peer may have switched to requiring encryption, so try encrypted next.
                    if from_memory {
                        ctx.forget(addr);
                    }
                    return Err(e);
                }
            };
            return Ok(Attempt {
                kind,
                read,
                write,
                encrypted: false,
                fell_back: false,
                plain_from_memory: from_memory,
            });
        }
        FirstTry::Encrypted => {}
    }

    let (kind, read, write) = dial_once(dialer, addr, timeouts, &mut on_socket).await?;
    let info_hash = handshake.info_hash.0;
    let result = with_timeout(
        "encryption",
        timeouts.rw,
        super::outgoing(read, write, &info_hash, &ia).map_err(Error::Anyhow),
    )
    .await;
    let (why, cannot_encrypt) = match result {
        Ok(OutgoingOutcome::Encrypted {
            read,
            write,
            key_exchange,
        }) => {
            ctx.record_key_exchange(key_exchange);
            return Ok(Attempt {
                kind,
                read: Box::new(read.into_vectored_compat()),
                write: Box::new(write),
                encrypted: true,
                fell_back: false,
                plain_from_memory: false,
            });
        }
        Ok(OutgoingOutcome::PlaintextPeer) => ("peer answered plain".to_owned(), true),
        Ok(OutgoingOutcome::ClosedBeforeKey) => ("peer hung up before its key".to_owned(), true),
        // A timeout, or a failure after the peer sent its key: an encrypting peer that no
        // longer has this torrent, or a slow one. Not proof that the address can't encrypt,
        // so it is left to the torrent's normal retry and never blocks the address for the
        // other torrents.
        Err(e) => {
            // Under Require the real error is returned as is, so diagnostics show a timeout or
            // a handshake failure and not an "encryption refused" the peer never confirmed.
            if ctx.policy() == Policy::Require {
                debug!(?addr, "encrypted handshake failed, encryption required: {e:#}");
                return Err(e);
            }
            (format!("{e:#}"), false)
        }
    };

    if ctx.policy() == Policy::Require {
        debug!(?addr, "encrypted handshake failed, encryption required: {why}");
        if cannot_encrypt {
            ctx.refused(addr, Instant::now());
        }
        return Err(Error::EncryptionRefused);
    }
    debug!(?addr, "encrypted handshake failed, redialling plain: {why}");
    let (kind, read, mut write) = dial_once(dialer, addr, timeouts, &mut on_socket).await?;
    send_plain(&mut write, &ia, timeouts).await?;
    Ok(Attempt {
        kind,
        read,
        write,
        encrypted: false,
        fell_back: true,
        plain_from_memory: false,
    })
}

/// An incoming connection with the peer's handshake read.
pub(crate) struct Accepted {
    pub handshake: Handshake,
    pub reader: BoxAsyncReadVectored,
    pub writer: BoxAsyncWrite,
    pub read_buf: ReadBuf,
    pub encrypted: bool,
}

fn handshake_read_error(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        Error::PeerDisconnectedReadingHandshake
    } else {
        Error::ReadHandshake(e)
    }
}

/// Reads an incoming peer's handshake, plain or encrypted, as the policy allows. The whole
/// thing runs under `rwtimeout`, as the plain read always has.
///
/// Plain peers get their reader back unwrapped (they keep vectored reads). Encrypted peers
/// get the RC4 reader with an empty `ReadBuf`. Under `Disable` this is exactly the old
/// `ReadBuf::read_handshake`.
pub(crate) async fn accept_incoming<F>(
    ctx: &MseContext,
    mut reader: BoxAsyncReadVectored,
    writer: BoxAsyncWrite,
    rwtimeout: Duration,
    info_hashes: F,
) -> Result<Accepted>
where
    F: FnOnce() -> Vec<[u8; 20]>,
{
    if ctx.policy() == Policy::Disable {
        let mut read_buf = ReadBuf::new();
        let handshake = read_buf.read_handshake(&mut reader, rwtimeout).await?;
        return Ok(Accepted {
            handshake,
            reader,
            writer,
            read_buf,
            encrypted: false,
        });
    }

    with_timeout("reading", rwtimeout, async move {
        // Exactly 20 bytes, never more: a plain peer's bytes after its handshake must stay
        // in the socket for the normal reader.
        let mut first = [0u8; 20];
        reader
            .read_exact(&mut first)
            .await
            .map_err(handshake_read_error)?;

        if first == *BT_PROTOCOL_PREFIX {
            if ctx.policy() == Policy::Require {
                return Err(Error::EncryptionRefused);
            }
            let mut bytes = [0u8; BT_HANDSHAKE_LEN];
            bytes[..20].copy_from_slice(&first);
            reader
                .read_exact(&mut bytes[20..])
                .await
                .map_err(handshake_read_error)?;
            let (handshake, _) =
                Handshake::deserialize(&bytes).map_err(Error::DeserializeHandshake)?;
            return Ok(Accepted {
                handshake,
                reader,
                writer,
                read_buf: ReadBuf::new(),
                encrypted: false,
            });
        }

        let read = PrefixReader::new(first.to_vec(), reader);
        let enc = super::incoming_encrypted(
            read,
            writer,
            info_hashes,
            HandshakeParams::random(),
            || ctx.try_start_incoming_exchange(Instant::now()),
        )
        .await
        .map_err(|e| {
            if e.is::<Busy>() {
                Error::EncryptionBusy
            } else {
                Error::Anyhow(e)
            }
        })?;
        ctx.record_key_exchange(enc.key_exchange);
        let (handshake, _) =
            Handshake::deserialize(&enc.handshake_bytes).map_err(Error::DeserializeHandshake)?;
        // A peer could unlock with one torrent's hash and then ask for another.
        if handshake.info_hash.0 != enc.info_hash {
            return Err(Error::WrongInfoHash);
        }
        Ok(Accepted {
            handshake,
            reader: if enc.after_handshake.is_empty() {
                Box::new(enc.read.into_vectored_compat())
            } else {
                Box::new(PrefixReader::new(enc.after_handshake, enc.read).into_vectored_compat())
            },
            writer: Box::new(enc.write),
            read_buf: ReadBuf::new(),
            encrypted: true,
        })
    })
    .await
}
