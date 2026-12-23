// Ported from rqbit, https://github.com/ikatson/rqbit
// Upstream: "feat(mse): Message Stream Encryption (MSE) support" by lingdianshiren,
// commit 9b7877cbd884f77c8923e81287b6ed4bf2b2c67f, crates/librqbit/src/mse/mod.rs.
// Licensed under the Apache License, Version 2.0 (see LICENSE in this crate).
// Changes from upstream:
// - The pad, VC and req1 scans read into a buffer (one read takes up to a full pad) instead
//   of one byte per await; bytes read past the handshake are kept and replayed.
// - Upstream's `MseMode` is replaced by `policy::Policy`; the redial and plain-detection
//   logic that upstream put in `stream_connect.rs` lives in `policy.rs`.
// - Secrets, pads and the crypto field come from `HandshakeParams`, so tests can fix them
//   and check the exact bytes on the wire.
// - The incoming key exchange runs on a blocking thread, behind a caller-supplied gate.
// - The responder's crypto_select must be exactly RC4; header-only is never accepted.
// - Each successful handshake reports how long its two modular powers took.

//! Message Stream Encryption (MSE) support.
//!
//! MSE obfuscates the BitTorrent handshake and stream with RC4 and a DH-768
//! key exchange (Azureus protocol encryption). Some peers refuse plaintext
//! handshakes, so MSE is required to talk to them. Released librqbit has no MSE; if a
//! release adds it, this module can go and the hooks (`stream_connect.rs`, `session.rs`,
//! `peer_connection.rs`) be pointed at upstream's.

// Parts of this module are only reached from its tests.
#![allow(dead_code)]

pub mod dh768;
pub mod policy;
pub mod stream;

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rand::{Rng, RngExt};
use sha1w::{ISha1, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing::{debug, trace};

use ::rc4::{KeyInit, Rc4, StreamCipher};
use dh768::Dh768;
use stream::{Rc4Reader, Rc4Writer};

pub use policy::{MseContext, Policy};

const BT_PROTOCOL_PREFIX: &[u8; 20] = b"\x13BitTorrent protocol";
const BT_HANDSHAKE_LEN: usize = 68;
const MAX_PAD: usize = 512;
const VC_LEN: usize = 8;
const CRYPTO_RC4: u32 = 2;

/// Bytes asked for per read while scanning. A whole pad plus the fixed fields after it
/// fits, so a peer that sends its pad in one packet costs one read.
const READ_CHUNK: usize = 628;

/// How long to wait (after sending Ya + PadA) for a peer to send its first 20
/// bytes before treating it as a silent MSE responder.
///
/// A MSE responder waits for our public key, so a peer that talks first is
/// either plaintext or broken. Per BEP 3 both ends send their BT handshake
/// right after connecting, so this detects plaintext peers that do so instead
/// of waiting out the full read/write timeout. A plaintext peer that stays
/// silent is not detected here: it costs this whole window, plus the rest of
/// the deadline waiting for a responder public key, before the caller redials
/// plaintext.
const PLAINTEXT_SNIFF_TIMEOUT: Duration = Duration::from_secs(2);

/// The random parts of one handshake. Fresh per connection in production; fixed in tests.
pub(crate) struct HandshakeParams {
    /// DH private key, 160 bits.
    secret: [u8; 20],
    /// PadA (initiator) or PadB (responder).
    first_pad: Vec<u8>,
    /// PadC (initiator) or PadD (responder).
    second_pad: Vec<u8>,
    /// crypto_provide (initiator) or crypto_select (responder). Always RC4 outside tests.
    crypto: u32,
}

impl HandshakeParams {
    pub(crate) fn random() -> Self {
        let mut rng = rand::rng();
        let mut secret = [0u8; 20];
        while secret.iter().all(|byte| *byte == 0) {
            rng.fill_bytes(&mut secret);
        }
        Self {
            secret,
            first_pad: random_pad(&mut rng),
            second_pad: random_pad(&mut rng),
            crypto: CRYPTO_RC4,
        }
    }
}

fn random_pad(rng: &mut impl Rng) -> Vec<u8> {
    let length = rng.random_range(0..=MAX_PAD);
    let mut pad = vec![0u8; length];
    rng.fill_bytes(&mut pad);
    pad
}

/// A reader with a buffer in front. Scans read whole chunks into the buffer; whatever is
/// left after the handshake is replayed before the inner reader is touched again.
pub struct PrefixReader<R> {
    buf: Vec<u8>,
    position: usize,
    inner: R,
}

impl<R> PrefixReader<R> {
    fn new(prefix: Vec<u8>, inner: R) -> Self {
        Self {
            buf: prefix,
            position: 0,
            inner,
        }
    }

    fn buffered(&self) -> &[u8] {
        &self.buf[self.position..]
    }

    fn consume(&mut self, count: usize) {
        self.position += count;
        if self.position >= self.buf.len() {
            self.buf.clear();
            self.position = 0;
        }
    }
}

impl<R: AsyncRead + Unpin> PrefixReader<R> {
    /// One read from the peer, appended to the buffer. Cancel safe: the bytes land in a
    /// local array first, so a dropped future leaves the buffer as it was.
    async fn fill(&mut self) -> std::io::Result<()> {
        let mut chunk = [0u8; READ_CHUNK];
        let count = self.inner.read(&mut chunk).await?;
        if count == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.buf.extend_from_slice(&chunk[..count]);
        Ok(())
    }

    async fn fill_to(&mut self, len: usize) -> std::io::Result<()> {
        while self.buffered().len() < len {
            self.fill().await?;
        }
        Ok(())
    }

    async fn take_exact(&mut self, out: &mut [u8]) -> std::io::Result<()> {
        self.fill_to(out.len()).await?;
        out.copy_from_slice(&self.buffered()[..out.len()]);
        self.consume(out.len());
        Ok(())
    }

    /// Finds `needle` starting within the first `max_pad` bytes and consumes everything up to
    /// and including it.
    async fn scan_for(&mut self, needle: &[u8], max_pad: usize) -> Result<()> {
        let limit = max_pad + needle.len();
        loop {
            let window = &self.buffered()[..self.buffered().len().min(limit)];
            if let Some(start) = window.windows(needle.len()).position(|w| w == needle) {
                self.consume(start + needle.len());
                return Ok(());
            }
            if self.buffered().len() >= limit {
                bail!("MSE pattern not found within {max_pad} pad bytes");
            }
            self.fill()
                .await
                .context("disconnected while scanning MSE handshake")?;
        }
    }

    async fn take_decrypted(&mut self, decrypt: &mut Rc4, out: &mut [u8]) -> std::io::Result<()> {
        self.take_exact(out).await?;
        decrypt.apply_keystream(out);
        Ok(())
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for PrefixReader<R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if !this.buffered().is_empty() && buf.remaining() != 0 {
            let count = this.buffered().len().min(buf.remaining());
            buf.put_slice(&this.buffered()[..count]);
            this.consume(count);
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

pub struct IncomingEncrypted<R, W> {
    pub read: Rc4Reader<PrefixReader<R>>,
    pub write: Rc4Writer<W>,
    pub handshake_bytes: Vec<u8>,
    /// Decrypted bytes the initiator put in IA after its 68-byte handshake. The spec lets IA
    /// carry more than the handshake; these come before anything `read` yields.
    pub after_handshake: Vec<u8>,
    pub info_hash: [u8; 20],
    pub key_exchange: Duration,
}

/// Encrypted carries the RC4-wrapped streams; PlaintextPeer carries none.
#[allow(clippy::large_enum_variant)]
pub enum OutgoingOutcome<R, W> {
    /// MSE handshake completed; use the RC4-wrapped streams.
    Encrypted {
        read: Rc4Reader<PrefixReader<R>>,
        write: Rc4Writer<W>,
        key_exchange: Duration,
    },
    /// The peer answered with a plaintext BitTorrent handshake within the
    /// sniff window. Abort MSE and redial plaintext on a fresh connection.
    PlaintextPeer,
    /// The peer hung up before sending its public key. A plain-only peer does this when our
    /// key arrives where it expected a handshake. An encrypting peer always answers the key
    /// before it knows the torrent, so a failure after that point says nothing about whether
    /// the address can encrypt, and is returned as an error instead.
    ClosedBeforeKey,
}

/// The incoming gate said no: too many key exchanges at once or too fast.
#[derive(Debug)]
pub(crate) struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("too many incoming key exchanges")
    }
}

impl std::error::Error for Busy {}

fn sha1(parts: &[&[u8]]) -> [u8; 20] {
    let mut hash = Sha1::new();
    for part in parts {
        hash.update(part);
    }
    hash.finish()
}

/// sha1("req2" || info_hash) — the MSE SKEY obfuscation key of a torrent.
fn req2_hash(info_hash: &[u8; 20]) -> [u8; 20] {
    sha1(&[b"req2", info_hash])
}

fn xor20(a: &[u8; 20], b: &[u8; 20]) -> [u8; 20] {
    let mut result = [0u8; 20];
    for i in 0..20 {
        result[i] = a[i] ^ b[i];
    }
    result
}

fn derive_keys(secret: &[u8], skey: &[u8], outgoing: bool) -> (Rc4, Rc4, [u8; 20]) {
    let (encrypt_key, decrypt_key) = if outgoing {
        (
            sha1(&[b"keyA", secret, skey]),
            sha1(&[b"keyB", secret, skey]),
        )
    } else {
        (
            sha1(&[b"keyB", secret, skey]),
            sha1(&[b"keyA", secret, skey]),
        )
    };
    let mut encrypt = Rc4::new_from_slice(&encrypt_key).expect("20-byte RC4 key");
    let mut decrypt = Rc4::new_from_slice(&decrypt_key).expect("20-byte RC4 key");
    // MSE drop-1024: discard the first 1024 keystream bytes.
    let mut drop = [0u8; 1024];
    encrypt.apply_keystream(&mut drop);
    decrypt.apply_keystream(&mut drop);
    (encrypt, decrypt, decrypt_key)
}

fn u16_be(len: usize) -> [u8; 2] {
    u16::try_from(len)
        .expect("MSE field length fits in u16")
        .to_be_bytes()
}

/// Initiate MSE on a connected stream with fresh random secrets and pads. IA must be the
/// complete 68-byte BitTorrent handshake and is consumed as part of the MSE exchange.
pub async fn outgoing<R, W>(
    read: R,
    write: W,
    info_hash: &[u8; 20],
    initial_payload: &[u8; BT_HANDSHAKE_LEN],
) -> Result<OutgoingOutcome<R, W>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    outgoing_with(
        read,
        write,
        info_hash,
        initial_payload,
        HandshakeParams::random(),
    )
    .await
}

/// Before committing to MSE, briefly probes the responder for a plaintext BT
/// handshake; if one arrives, returns [`OutgoingOutcome::PlaintextPeer`] so the caller
/// can redial plaintext instead of waiting out the full deadline.
pub(crate) async fn outgoing_with<R, W>(
    read: R,
    mut write: W,
    info_hash: &[u8; 20],
    initial_payload: &[u8; BT_HANDSHAKE_LEN],
    params: HandshakeParams,
) -> Result<OutgoingOutcome<R, W>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut read = PrefixReader::new(Vec::new(), read);
    let started = Instant::now();
    let dh = Dh768::from_secret(params.secret);
    let mut key_exchange = started.elapsed();

    let mut first = Vec::with_capacity(96 + params.first_pad.len());
    first.extend_from_slice(&dh.public_key_bytes());
    first.extend_from_slice(&params.first_pad);
    if write.write_all(&first).await.is_err() {
        return Ok(OutgoingOutcome::ClosedBeforeKey);
    }
    trace!("sent MSE Ya + PadA, probing responder");

    // A plaintext peer that speaks first sends `\x13BitTorrent protocol`; an MSE responder
    // sends Yb. Whatever arrives stays buffered as the start of Yb.
    match tokio::time::timeout(PLAINTEXT_SNIFF_TIMEOUT, read.fill_to(BT_PROTOCOL_PREFIX.len()))
        .await
    {
        Ok(Ok(())) => {
            if read.buffered()[..BT_PROTOCOL_PREFIX.len()] == BT_PROTOCOL_PREFIX[..] {
                debug!("peer answered with plaintext BT handshake, falling back to plaintext redial");
                return Ok(OutgoingOutcome::PlaintextPeer);
            }
        }
        Ok(Err(_)) => return Ok(OutgoingOutcome::ClosedBeforeKey),
        Err(_elapsed) => {}
    }

    let mut server_public = [0u8; 96];
    if read.take_exact(&mut server_public).await.is_err() {
        return Ok(OutgoingOutcome::ClosedBeforeKey);
    }
    let started = Instant::now();
    let secret = dh
        .shared_secret(&server_public)
        .ok_or_else(|| anyhow::anyhow!("MSE degenerate remote DH key"))?;
    key_exchange += started.elapsed();
    let (mut encrypt, mut decrypt, decrypt_key) = derive_keys(&secret, info_hash, true);

    let skey_hash = req2_hash(info_hash);
    let req3 = sha1(&[b"req3", &secret]);
    let mut encrypted =
        Vec::with_capacity(VC_LEN + 4 + 2 + params.second_pad.len() + 2 + initial_payload.len());
    encrypted.extend_from_slice(&[0u8; VC_LEN]);
    encrypted.extend_from_slice(&params.crypto.to_be_bytes());
    encrypted.extend_from_slice(&u16_be(params.second_pad.len()));
    encrypted.extend_from_slice(&params.second_pad);
    encrypted.extend_from_slice(&u16_be(BT_HANDSHAKE_LEN));
    encrypted.extend_from_slice(initial_payload);
    encrypt.apply_keystream(&mut encrypted);

    let mut step3 = Vec::with_capacity(40 + encrypted.len());
    step3.extend_from_slice(&sha1(&[b"req1", &secret]));
    step3.extend_from_slice(&xor20(&skey_hash, &req3));
    step3.extend_from_slice(&encrypted);
    write.write_all(&step3).await?;

    // PadB is plaintext of unknown length followed by the encrypted VC. The VC is the
    // first 8 keystream bytes of the decrypt stream, so search the raw bytes for that
    // pattern (as libtorrent `read_pe_syncvc` and transmission `read_vc` do).
    let vc_pattern = {
        let mut pattern = [0u8; VC_LEN];
        let mut probe = Rc4::new_from_slice(&decrypt_key).expect("20-byte RC4 key");
        let mut drop = [0u8; 1024];
        probe.apply_keystream(&mut drop);
        probe.apply_keystream(&mut pattern);
        pattern
    };
    read.scan_for(&vc_pattern, MAX_PAD)
        .await
        .context("MSE verification constant not found within PadB")?;
    // Advance the decrypt stream past the VC.
    let mut vc = vc_pattern;
    decrypt.apply_keystream(&mut vc);
    debug_assert_eq!(vc, [0u8; VC_LEN]);

    let mut select = [0u8; 4];
    read.take_decrypted(&mut decrypt, &mut select).await?;
    // Exactly RC4. Header-only (0x01) would leave the stream after the handshake plain.
    if u32::from_be_bytes(select) != CRYPTO_RC4 {
        bail!("MSE responder did not select RC4");
    }
    let mut pad_length = [0u8; 2];
    read.take_decrypted(&mut decrypt, &mut pad_length).await?;
    let pad_length = u16::from_be_bytes(pad_length) as usize;
    if pad_length > MAX_PAD {
        bail!("MSE PadD exceeds {MAX_PAD} bytes");
    }
    let mut pad_d = vec![0u8; pad_length];
    read.take_decrypted(&mut decrypt, &mut pad_d).await?;

    trace!("MSE outgoing handshake complete, RC4 established");
    Ok(OutgoingOutcome::Encrypted {
        read: Rc4Reader::new(read, decrypt),
        write: Rc4Writer::new(write, encrypt),
        key_exchange,
    })
}

/// Responder side, after the caller has seen that the first 20 bytes are not a plaintext
/// handshake. `read` holds those bytes (the start of Ya).
///
/// `gate` runs once Ya is in, before any modular power; returning `None` ends the
/// handshake with [`Busy`] and costs no CPU. What it returns is held until both powers are
/// done.
///
/// `info_hashes` is called lazily, only when the initiator reaches the SKEY step.
pub(crate) async fn incoming_encrypted<R, W, F, G>(
    mut read: PrefixReader<R>,
    mut write: W,
    info_hashes: F,
    params: HandshakeParams,
    gate: impl FnOnce() -> Option<G>,
) -> Result<IncomingEncrypted<R, W>>
where
    G: Send + 'static,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnOnce() -> Vec<[u8; 20]>,
{
    let mut client_public = [0u8; 96];
    read.take_exact(&mut client_public).await?;

    let Some(permit) = gate() else {
        return Err(Busy.into());
    };
    // Two 768-bit modular powers. Off the async thread, so one slow exchange never stalls
    // the task that accepts every other incoming connection.
    let secret_key = params.secret;
    let (public, secret, key_exchange) = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let dh = Dh768::from_secret(secret_key);
        let secret = dh.shared_secret(&client_public);
        // Released here, not in the async caller: if the caller's deadline drops it, this
        // job still runs, and its slot must stay taken until it is done.
        drop(permit);
        (dh.public_key_bytes(), secret, started.elapsed())
    })
    .await
    .context("MSE key exchange task failed")?;
    let secret = secret.ok_or_else(|| anyhow::anyhow!("MSE degenerate remote DH key"))?;

    // The responder sends YB + PadB immediately, before waiting for req1.
    let mut first = Vec::with_capacity(96 + params.first_pad.len());
    first.extend_from_slice(&public);
    first.extend_from_slice(&params.first_pad);
    write.write_all(&first).await?;

    let req1 = sha1(&[b"req1", &secret]);
    read.scan_for(&req1, MAX_PAD).await?;
    let mut obfuscated_skey = [0u8; 20];
    read.take_exact(&mut obfuscated_skey).await?;
    let skey_hash = xor20(&obfuscated_skey, &sha1(&[b"req3", &secret]));
    let info_hash = info_hashes()
        .into_iter()
        .find(|ih| req2_hash(ih) == skey_hash)
        .ok_or_else(|| anyhow::anyhow!("MSE unknown info hash in SKEY"))?;
    let (mut encrypt, mut decrypt, _decrypt_key) = derive_keys(&secret, &info_hash, false);

    let mut vc = [0u8; VC_LEN];
    read.take_decrypted(&mut decrypt, &mut vc).await?;
    if vc != [0u8; VC_LEN] {
        bail!("MSE invalid verification constant");
    }
    let mut provide = [0u8; 4];
    read.take_decrypted(&mut decrypt, &mut provide).await?;
    if u32::from_be_bytes(provide) & CRYPTO_RC4 == 0 {
        bail!("MSE peer does not offer RC4");
    }
    let mut pad_length = [0u8; 2];
    read.take_decrypted(&mut decrypt, &mut pad_length).await?;
    let pad_length = u16::from_be_bytes(pad_length) as usize;
    if pad_length > MAX_PAD {
        bail!("MSE PadC exceeds {MAX_PAD} bytes");
    }
    let mut pad_c = vec![0u8; pad_length];
    read.take_decrypted(&mut decrypt, &mut pad_c).await?;

    let mut ia_length = [0u8; 2];
    read.take_decrypted(&mut decrypt, &mut ia_length).await?;
    // Up to 65,535 bytes by the length field. The handshake is the first 68; anything after
    // it in IA is the start of the peer's message stream and is handed on, not dropped.
    let ia_length = u16::from_be_bytes(ia_length) as usize;
    let mut handshake_bytes = vec![0u8; ia_length];
    read.take_decrypted(&mut decrypt, &mut handshake_bytes)
        .await?;
    let after_handshake = if ia_length > BT_HANDSHAKE_LEN {
        handshake_bytes.split_off(BT_HANDSHAKE_LEN)
    } else {
        Vec::new()
    };

    // Respond before waiting for the rest of the BT handshake. An initiator
    // with IA=0 may not send that data until PE4 selects the cipher.
    let mut response = Vec::with_capacity(VC_LEN + 4 + 2 + params.second_pad.len());
    response.extend_from_slice(&[0u8; VC_LEN]);
    response.extend_from_slice(&params.crypto.to_be_bytes());
    response.extend_from_slice(&u16_be(params.second_pad.len()));
    response.extend_from_slice(&params.second_pad);
    encrypt.apply_keystream(&mut response);
    write.write_all(&response).await?;

    let mut remaining = vec![0u8; BT_HANDSHAKE_LEN - handshake_bytes.len()];
    read.take_decrypted(&mut decrypt, &mut remaining).await?;
    handshake_bytes.extend_from_slice(&remaining);

    trace!("MSE incoming handshake complete, RC4 established");
    Ok(IncomingEncrypted {
        read: Rc4Reader::new(read, decrypt),
        write: Rc4Writer::new(write, encrypt),
        handshake_bytes,
        after_handshake,
        info_hash,
        key_exchange,
    })
}

#[cfg(test)]
mod tests;
