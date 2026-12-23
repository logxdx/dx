// Ported from rqbit, https://github.com/ikatson/rqbit
// Upstream: "feat(mse): Message Stream Encryption (MSE) support" by lingdianshiren,
// commit 9b7877cbd884f77c8923e81287b6ed4bf2b2c67f, crates/librqbit/src/mse/tests.rs and the
// `mse_fallback_tests` module of crates/librqbit/src/peer_connection.rs.
// Licensed under the Apache License, Version 2.0 (see LICENSE in this crate).
// Changes from upstream: the upstream tests are adapted to `policy.rs` (`Policy`, `connect_outgoing`,
// `accept_incoming`); the known-answer vectors, wire transcript, pad bounds, read counts,
// crypto field, policy table, tarpit, half-open slot, incoming flood and the timing benchmark
// are new.

use std::{
    collections::VecDeque,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
};

use super::policy::{
    Accepted, Attempt, Dial, FirstTry, MEMORY_CAP, MEMORY_TTL, Remembered, Timeouts,
    accept_incoming, connect_outgoing,
};
use super::*;
use crate::{
    Error,
    stream_connect::ConnectionKind,
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
    vectored_traits::AsyncReadVectoredIntoCompat,
};
use peer_binary_protocol::Handshake;
use tokio::io::{DuplexStream, ReadHalf, WriteHalf, duplex};

fn handshake(info_hash: [u8; 20], peer_id: [u8; 20]) -> [u8; 68] {
    let mut bytes = [0u8; 68];
    bytes[..20].copy_from_slice(BT_PROTOCOL_PREFIX);
    bytes[28..48].copy_from_slice(&info_hash);
    bytes[48..].copy_from_slice(&peer_id);
    bytes
}

fn bt_handshake(info_hash: [u8; 20], peer_id: [u8; 20]) -> Handshake {
    Handshake::new(
        librqbit_core::hash_id::Id20::new(info_hash),
        librqbit_core::hash_id::Id20::new(peer_id),
    )
}

fn hex20(text: &str) -> [u8; 20] {
    hex::decode(text).unwrap().try_into().unwrap()
}

fn hex96(text: &str) -> [u8; 96] {
    hex::decode(text).unwrap().try_into().unwrap()
}

fn params(secret: [u8; 20], first_pad: &[u8], second_pad: &[u8]) -> HandshakeParams {
    HandshakeParams {
        secret,
        first_pad: first_pad.to_vec(),
        second_pad: second_pad.to_vec(),
        crypto: CRYPTO_RC4,
    }
}

/// The responder side with no plain detection and an always-open gate.
async fn respond<R, W>(
    read: R,
    write: W,
    hashes: Vec<[u8; 20]>,
    params: HandshakeParams,
) -> Result<IncomingEncrypted<R, W>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    incoming_encrypted(
        PrefixReader::new(Vec::new(), read),
        write,
        move || hashes,
        params,
        || Some(()),
    )
    .await
}

fn boxed(half_read: ReadHalf<DuplexStream>, half_write: WriteHalf<DuplexStream>) -> (BoxAsyncReadVectored, BoxAsyncWrite) {
    (
        Box::new(half_read.into_vectored_compat()),
        Box::new(half_write),
    )
}

#[test]
fn default_policy_is_disable() {
    // The default must stay Disable so the crate behaves as upstream unless the embedder
    // asks for encryption.
    assert_eq!(Policy::default(), Policy::Disable);
    assert_eq!(MseContext::default().policy(), Policy::Disable);
}

// ---- Ported handshake tests ----

#[tokio::test]
async fn incoming_accepts_zero_length_ia_before_full_handshake() -> Result<()> {
    let info_hash = [0x42; 20];
    let expected_skey_hash = sha1(&[b"req2", &info_hash]);
    let expected_handshake = handshake(info_hash, *b"-RQ0001-012345678901");
    let (client, server) = duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);

    let responder = tokio::spawn(async move {
        respond(server_read, server_write, vec![info_hash], HandshakeParams::random()).await
    });

    let initiator_dh = Dh768::from_secret([0x37; 20]);
    client_write
        .write_all(&initiator_dh.public_key_bytes())
        .await?;
    let mut responder_public = [0u8; 96];
    client_read.read_exact(&mut responder_public).await?;
    let secret = initiator_dh
        .shared_secret(&responder_public)
        .context("responder returned an invalid DH key")?;
    let (mut encrypt, mut decrypt, decrypt_key) = derive_keys(&secret, &info_hash, true);

    client_write.write_all(&sha1(&[b"req1", &secret])).await?;
    let req3 = sha1(&[b"req3", &secret]);
    client_write
        .write_all(&xor20(&expected_skey_hash, &req3))
        .await?;

    let mut pe3 = Vec::new();
    pe3.extend_from_slice(&[0u8; VC_LEN]);
    pe3.extend_from_slice(&CRYPTO_RC4.to_be_bytes());
    pe3.extend_from_slice(&0u16.to_be_bytes());
    pe3.extend_from_slice(&0u16.to_be_bytes());
    encrypt.apply_keystream(&mut pe3);
    client_write.write_all(&pe3).await?;

    let mut encrypted_vc = [0u8; VC_LEN];
    let mut vc_probe = ::rc4::Rc4::new_from_slice(&decrypt_key).expect("20-byte RC4 key");
    let mut drop = [0u8; 1024];
    vc_probe.apply_keystream(&mut drop);
    vc_probe.apply_keystream(&mut encrypted_vc);
    let mut client_read = PrefixReader::new(Vec::new(), client_read);
    client_read.scan_for(&encrypted_vc, MAX_PAD).await?;
    decrypt.apply_keystream(&mut encrypted_vc);
    assert_eq!(encrypted_vc, [0u8; VC_LEN]);

    let mut crypto_select = [0u8; 4];
    client_read
        .take_decrypted(&mut decrypt, &mut crypto_select)
        .await?;
    assert_eq!(u32::from_be_bytes(crypto_select), CRYPTO_RC4);

    let mut pad_d_length = [0u8; 2];
    client_read
        .take_decrypted(&mut decrypt, &mut pad_d_length)
        .await?;
    let mut pad_d = vec![0u8; u16::from_be_bytes(pad_d_length) as usize];
    client_read.take_decrypted(&mut decrypt, &mut pad_d).await?;

    let mut encrypted_handshake = expected_handshake;
    encrypt.apply_keystream(&mut encrypted_handshake);
    client_write.write_all(&encrypted_handshake).await?;
    let payload = b"post-handshake payload";
    let mut encrypted_payload = *payload;
    encrypt.apply_keystream(&mut encrypted_payload);
    client_write.write_all(&encrypted_payload).await?;

    let mut outcome = responder.await??;
    assert_eq!(outcome.info_hash, info_hash);
    assert_eq!(outcome.handshake_bytes, expected_handshake);
    let mut received_payload = [0u8; 22];
    outcome.read.read_exact(&mut received_payload).await?;
    assert_eq!(&received_payload, payload);
    Ok(())
}

#[tokio::test]
async fn incoming_keeps_ia_bytes_after_the_handshake() -> Result<()> {
    // IA may carry more than the handshake: those bytes must come out of the reader first,
    // followed by what the stream carries next.
    let info_hash = [0x42; 20];
    let hs = handshake(info_hash, [0x11; 20]);
    let extra = b"in IA after the handshake";
    let (client, server) = duplex(8192);
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let responder = tokio::spawn(async move {
        respond(server_read, server_write, vec![info_hash], HandshakeParams::random()).await
    });

    let initiator_dh = Dh768::from_secret([0x37; 20]);
    client_write.write_all(&initiator_dh.public_key_bytes()).await?;
    let mut responder_public = [0u8; 96];
    client_read.read_exact(&mut responder_public).await?;
    let secret = initiator_dh
        .shared_secret(&responder_public)
        .context("responder returned an invalid DH key")?;
    let (mut encrypt, _decrypt, _) = derive_keys(&secret, &info_hash, true);
    client_write.write_all(&sha1(&[b"req1", &secret])).await?;
    let req3 = sha1(&[b"req3", &secret]);
    client_write
        .write_all(&xor20(&sha1(&[b"req2", &info_hash]), &req3))
        .await?;

    let mut ia = hs.to_vec();
    ia.extend_from_slice(extra);
    let mut pe3 = Vec::new();
    pe3.extend_from_slice(&[0u8; VC_LEN]);
    pe3.extend_from_slice(&CRYPTO_RC4.to_be_bytes());
    pe3.extend_from_slice(&0u16.to_be_bytes());
    pe3.extend_from_slice(&(ia.len() as u16).to_be_bytes());
    pe3.extend_from_slice(&ia);
    pe3.extend_from_slice(b" then the stream");
    encrypt.apply_keystream(&mut pe3);
    client_write.write_all(&pe3).await?;

    let server = responder.await??;
    assert_eq!(server.handshake_bytes, hs);
    assert_eq!(server.after_handshake, extra);
    let mut reader = PrefixReader::new(server.after_handshake, server.read);
    let mut got = vec![0u8; extra.len() + 16];
    reader.read_exact(&mut got).await?;
    assert_eq!(&got, b"in IA after the handshake then the stream");
    drop(client_read);
    Ok(())
}

#[tokio::test]
async fn duplex_handshake_preserves_payload() -> Result<()> {
    let info_hash = [0x42; 20];
    let initial = handshake(info_hash, [0x11; 20]);
    let (client, server) = duplex(8192);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);

    let initiator = outgoing(client_read, client_write, &info_hash, &initial);
    let responder = respond(server_read, server_write, vec![info_hash], HandshakeParams::random());
    let (initiator_result, responder_result) = tokio::join!(initiator, responder);
    let (mut client_read, mut client_write) = match initiator_result? {
        OutgoingOutcome::Encrypted { read, write, .. } => (read, write),
        _ => bail!("expected an encrypted stream"),
    };
    let mut server = responder_result?;
    assert_eq!(server.handshake_bytes, initial);

    client_write.write_all(b"client payload").await?;
    let mut client_payload = [0u8; 14];
    server.read.read_exact(&mut client_payload).await?;
    assert_eq!(&client_payload, b"client payload");

    server.write.write_all(b"server payload").await?;
    let mut server_payload = [0u8; 14];
    client_read.read_exact(&mut server_payload).await?;
    assert_eq!(&server_payload, b"server payload");
    Ok(())
}

#[tokio::test]
async fn plaintext_first_response_triggers_immediate_fallback() -> Result<()> {
    // A plaintext peer answers our Ya + PadA with its 68-byte BT handshake
    // immediately; `outgoing` must notice within the sniff window.
    let info_hash = [0x42; 20];
    let (client, server) = duplex(8192);
    let (client_read, client_write) = tokio::io::split(client);
    let (mut server_read, mut server_write) = tokio::io::split(server);
    let responder = async move {
        let mut discard = [0u8; 96];
        server_read.read_exact(&mut discard).await?;
        server_write
            .write_all(&handshake(info_hash, [0x55; 20]))
            .await?;
        Ok::<_, std::io::Error>(())
    };

    let initial = handshake(info_hash, [0x11; 20]);
    let initiator = async {
        let started = std::time::Instant::now();
        let outcome = outgoing(client_read, client_write, &info_hash, &initial).await?;
        let elapsed = started.elapsed();
        match outcome {
            OutgoingOutcome::PlaintextPeer => {
                assert!(
                    elapsed < PLAINTEXT_SNIFF_TIMEOUT + Duration::from_millis(500),
                    "plaintext fallback took {elapsed:?}"
                );
                Ok::<_, anyhow::Error>(())
            }
            _ => bail!("expected plaintext peer fallback"),
        }
    };

    let (init, resp) = tokio::join!(initiator, responder);
    init?;
    resp?;
    Ok(())
}

#[tokio::test]
async fn padb_without_vc_pattern_aborts_handshake() -> Result<()> {
    let info_hash = [0x42; 20];
    let (client, server) = duplex(4096);
    let (client_read, client_write) = tokio::io::split(client);
    let (mut server_read, mut server_write) = tokio::io::split(server);

    let responder = async move {
        let mut ya = [0u8; 96];
        server_read.read_exact(&mut ya).await?;
        server_write.write_all(&[0x01u8; 96]).await?;
        server_write
            .write_all(&vec![0x11u8; MAX_PAD + VC_LEN])
            .await?;
        Ok::<_, std::io::Error>((server_read, server_write))
    };

    let initial = handshake(info_hash, [0x11; 20]);
    let initiator = outgoing(client_read, client_write, &info_hash, &initial);
    let (initiator_result, responder_result) = tokio::join!(initiator, responder);
    responder_result?;
    assert!(
        initiator_result.is_err(),
        "outgoing should fail when VC is not found within PadB"
    );
    Ok(())
}

#[tokio::test]
async fn plaintext_prefix_stall_times_out() -> Result<()> {
    // A peer that sends only the 20-byte BT prefix and then stalls must not
    // wedge the acceptor: the whole read is bounded by rwtimeout.
    let (mut peer_side, server_side) = duplex(64);
    let (server_read, server_write) = tokio::io::split(server_side);
    peer_side.write_all(BT_PROTOCOL_PREFIX).await?;
    let ctx = MseContext::new(Policy::Prefer);
    let (r, w) = boxed(server_read, server_write);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        accept_incoming(&ctx, r, w, Duration::from_millis(200), || vec![[0x42; 20]]),
    )
    .await;
    match result {
        Ok(Err(Error::Timeout(_))) => {}
        Ok(Err(e)) => panic!("expected a timeout, got {e:#}"),
        Ok(Ok(_)) => panic!("accepted a stalled plaintext peer"),
        Err(_) => panic!("not bounded by rwtimeout"),
    }
    Ok(())
}

#[test]
fn key_derivation_matches_independent_constants() {
    // Every constant below was computed outside this crate (Python `hashlib.sha1` + an
    // independent RC4), so this pins the key derivation, the keyA/keyB direction and the
    // drop-1024 position against something other than our own code.
    let secret: [u8; 96] = hex::decode(concat!(
        "909ea4557d5b9f43dafdc5b598850045b8689e4d652af58a63730b00c574bbe4",
        "962ab9c78b2f295e3ddb3b456f20a4c65761751bf5d79ec4dba8470fe66ed22b",
        "4a25f13528a9575607c77586785a36d560f8556b66e9c16deb87fed185ee07a7"
    ))
    .unwrap()
    .try_into()
    .unwrap();
    let skey: [u8; 20] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f, 0x10, 0x11, 0x12, 0x13,
    ];
    const KEY_A: [u8; 20] = [
        0x47, 0xac, 0x62, 0x2c, 0x53, 0xf6, 0xf6, 0x19, 0x40, 0xa6, 0x12, 0x9c, 0x3d, 0x4b, 0xf6,
        0x84, 0xa8, 0xae, 0xcd, 0xaf,
    ];
    const KEY_B: [u8; 20] = [
        0xd6, 0xb2, 0x18, 0x2e, 0x76, 0xdd, 0x9d, 0x93, 0x13, 0x95, 0x03, 0x19, 0x42, 0xc8, 0xcb,
        0x64, 0x63, 0xb5, 0xfe, 0x69,
    ];
    const KEYSTREAM_A: [u8; 32] = [
        0xcb, 0x96, 0x31, 0xa6, 0xba, 0xe9, 0x1d, 0x67, 0x4e, 0xbd, 0xa5, 0x5a, 0x52, 0xbc, 0xee,
        0x0a, 0x02, 0xf0, 0xe1, 0xe4, 0xb4, 0xba, 0x3c, 0x4a, 0xc7, 0x24, 0x37, 0x8d, 0xee, 0xac,
        0xb9, 0xf1,
    ];
    const VC_PATTERN: [u8; 8] = [0x1e, 0x5c, 0xbf, 0xd1, 0x5f, 0xac, 0x9d, 0x20];

    let (mut encrypt, mut decrypt, decrypt_key) = derive_keys(&secret, &skey, true);
    assert_eq!(decrypt_key, KEY_B);
    let mut buf = [0u8; 32];
    encrypt.apply_keystream(&mut buf);
    assert_eq!(buf, KEYSTREAM_A);
    let mut vc = [0u8; 8];
    decrypt.apply_keystream(&mut vc);
    assert_eq!(vc, VC_PATTERN);

    let (mut encrypt_r, mut decrypt_r, dec_key_r) = derive_keys(&secret, &skey, false);
    assert_eq!(dec_key_r, KEY_A);
    let mut buf_r = [0u8; 8];
    encrypt_r.apply_keystream(&mut buf_r);
    assert_eq!(buf_r, VC_PATTERN);
    let mut buf_r32 = [0u8; 32];
    decrypt_r.apply_keystream(&mut buf_r32);
    assert_eq!(buf_r32, KEYSTREAM_A);
}

// ---- Known answers and the wire transcript ----
//
// Every expected value below was computed outside this crate with Python: `pow()` for the
// key exchange, `hashlib.sha1` for the hashes, and a 20-line reference RC4 (itself checked
// against RFC 6229 at offsets 0 and 1024). Inputs: Xa = 00 01 .. 13, Xb = f0e0d0c0b0a0
// 9080706050403020100011223344, info hash = 20 21 .. 33, PadA = a1 a2 a3, PadB = b1 b2,
// PadC = c1, PadD empty, IA = the BitTorrent handshake with reserved 00000000 00100000 and
// peer id "-MG0001-abcdefghijkl".

const KAT_XA: &str = "000102030405060708090a0b0c0d0e0f10111213";
const KAT_XB: &str = "f0e0d0c0b0a09080706050403020100011223344";
const KAT_YA: &str = "7fba71c678158bd55ef1cc04a919d1b05f79f9da403c67e82bb1a99a7b4bc4ec221cca6c3a78171a40f2cc12e3d9d4454338f7e4b9b33de5e82ab04e86f5cd43aaf9dad923988501c371d3159935de5499e5d726e740b1eabbf4a3dd03c68071";
const KAT_YB: &str = "f9fe7e1c27aee331ab8ff8a6183cfcc7bd08dc593fc4d52bc9a2694b7b787daa12e3b2695e3e9febf994447cefa427f9f5da34a4d3cd6c231a8d6517e7130de00a8a09e753ca12648ec18da389e68eeb66f8308b19cc60dfeaadb2540a821f53";
const KAT_S: &str = "909ea4557d5b9f43dafdc5b598850045b8689e4d652af58a63730b00c574bbe4962ab9c78b2f295e3ddb3b456f20a4c65761751bf5d79ec4dba8470fe66ed22b4a25f13528a9575607c77586785a36d560f8556b66e9c16deb87fed185ee07a7";
const KAT_REQ1: &str = "4f935c43ed5acc16ce5538b641865038e411015c";
const KAT_SKEY_XOR: &str = "3ca6cd6ebcd9eab5e1c54b063243cf039ba253a7";
const KAT_KEY_A: &str = "1df1dbb5352924810c5d336a6f025f2ab3acf07f";
const KAT_KEY_B: &str = "042110df037443670b3ce785e30fccd3d307c199";
const KAT_KEYSTREAM_A: &str = "0b554e5c9d429fe1cc82502b1a0fc889";
const KAT_KEYSTREAM_B: &str = "686d1a1d6cc9c4238bfc85abbb0db203";
const KAT_INITIATOR_WIRE: &str = "7fba71c678158bd55ef1cc04a919d1b05f79f9da403c67e82bb1a99a7b4bc4ec221cca6c3a78171a40f2cc12e3d9d4454338f7e4b9b33de5e82ab04e86f5cd43aaf9dad923988501c371d3159935de5499e5d726e740b1eabbf4a3dd03c68071a1a2a34f935c43ed5acc16ce5538b641865038e411015c3ca6cd6ebcd9eab5e1c54b063243cf039ba253a70b554e5c9d429fe1cc8250291a0e098968b6240e138ec1925dd64e1ee69e8b077b06c4900d63d82bf94f511aa1be7522293f8ffb8df7a7ee79a6add271860811941cd5a59015ba2f9268965e4d2f068839175f8c0e";
const KAT_RESPONDER_WIRE: &str = "f9fe7e1c27aee331ab8ff8a6183cfcc7bd08dc593fc4d52bc9a2694b7b787daa12e3b2695e3e9febf994447cefa427f9f5da34a4d3cd6c231a8d6517e7130de00a8a09e753ca12648ec18da389e68eeb66f8308b19cc60dfeaadb2540a821f53b1b2686d1a1d6cc9c4238bfc85a9bb0d";

fn kat_info_hash() -> [u8; 20] {
    std::array::from_fn(|i| 0x20 + i.to_le_bytes()[0])
}

fn kat_ia() -> [u8; 68] {
    let mut ia = handshake(kat_info_hash(), *b"-MG0001-abcdefghijkl");
    ia[25] = 0x10;
    ia
}

#[test]
fn rc4_matches_rfc6229() {
    let mut cipher = ::rc4::Rc4::new_from_slice(&[1, 2, 3, 4, 5]).unwrap();
    let mut keystream = [0u8; 1040];
    cipher.apply_keystream(&mut keystream);
    assert_eq!(
        hex::encode(&keystream[..16]),
        "b2396305f03dc027ccc3524a0a1118a8"
    );
    assert_eq!(
        hex::encode(&keystream[1024..1040]),
        "30abbcc7c20b01609f23ee2d5f6bb7df"
    );
}

#[test]
fn known_answers_from_fixed_secrets() {
    let a = Dh768::from_secret(hex20(KAT_XA));
    let b = Dh768::from_secret(hex20(KAT_XB));
    assert_eq!(a.public_key_bytes(), hex96(KAT_YA));
    assert_eq!(b.public_key_bytes(), hex96(KAT_YB));
    let s = a.shared_secret(&b.public_key_bytes()).unwrap();
    assert_eq!(s, hex96(KAT_S));
    assert_eq!(b.shared_secret(&a.public_key_bytes()).unwrap(), s);

    let ih = kat_info_hash();
    assert_eq!(sha1(&[b"req1", &s]), hex20(KAT_REQ1));
    assert_eq!(
        xor20(&req2_hash(&ih), &sha1(&[b"req3", &s])),
        hex20(KAT_SKEY_XOR)
    );
    let (mut encrypt, mut decrypt, key_b) = derive_keys(&s, &ih, true);
    assert_eq!(key_b, hex20(KAT_KEY_B));
    let (_, _, key_a) = derive_keys(&s, &ih, false);
    assert_eq!(key_a, hex20(KAT_KEY_A));
    let mut ks = [0u8; 16];
    encrypt.apply_keystream(&mut ks);
    assert_eq!(hex::encode(ks), KAT_KEYSTREAM_A);
    let mut ks = [0u8; 16];
    decrypt.apply_keystream(&mut ks);
    assert_eq!(hex::encode(ks), KAT_KEYSTREAM_B);
}

/// Records every byte written through it.
struct Tap<W> {
    inner: W,
    seen: Arc<parking_lot::Mutex<Vec<u8>>>,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Tap<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_write(cx, data) {
            Poll::Ready(Ok(n)) => {
                this.seen.lock().extend_from_slice(&data[..n]);
                Poll::Ready(Ok(n))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn wire_transcript_with_fixed_secrets_and_pads() -> Result<()> {
    let ih = kat_info_hash();
    let ia = kat_ia();
    let (client, server) = duplex(8192);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let initiator_wire = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let responder_wire = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let client_write = Tap {
        inner: client_write,
        seen: initiator_wire.clone(),
    };
    let server_write = Tap {
        inner: server_write,
        seen: responder_wire.clone(),
    };

    let initiator = outgoing_with(
        client_read,
        client_write,
        &ih,
        &ia,
        params(hex20(KAT_XA), &[0xa1, 0xa2, 0xa3], &[0xc1]),
    );
    let responder = respond(
        server_read,
        server_write,
        vec![[0x99; 20], ih],
        params(hex20(KAT_XB), &[0xb1, 0xb2], &[]),
    );
    let (i, r) = tokio::join!(initiator, responder);
    assert!(matches!(i?, OutgoingOutcome::Encrypted { .. }));
    let r = r?;
    assert_eq!(r.info_hash, ih);
    assert_eq!(r.handshake_bytes, ia);
    assert_eq!(hex::encode(&*initiator_wire.lock()), KAT_INITIATOR_WIRE);
    assert_eq!(hex::encode(&*responder_wire.lock()), KAT_RESPONDER_WIRE);
    Ok(())
}

// ---- Pads, scans and reads ----

/// Counts reads and can limit each to one byte.
struct CountingReader<R> {
    inner: R,
    reads: Arc<AtomicUsize>,
    one_byte: bool,
}

impl<R: AsyncRead + Unpin> AsyncRead for CountingReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = &mut *self;
        this.reads.fetch_add(1, Ordering::Relaxed);
        if this.one_byte && buf.remaining() > 1 {
            let mut one = [0u8; 1];
            let mut small = tokio::io::ReadBuf::new(&mut one);
            let res = Pin::new(&mut this.inner).poll_read(cx, &mut small);
            if let Poll::Ready(Ok(())) = res {
                buf.put_slice(small.filled());
            }
            return res;
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

async fn run_pair(
    first_pads: (usize, usize),
    second_pads: (usize, usize),
    one_byte: bool,
) -> Result<(usize, usize)> {
    let ih = [0x42; 20];
    let ia = handshake(ih, [0x11; 20]);
    let (client, server) = duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let client_reads = Arc::new(AtomicUsize::new(0));
    let server_reads = Arc::new(AtomicUsize::new(0));
    let client_read = CountingReader {
        inner: client_read,
        reads: client_reads.clone(),
        one_byte,
    };
    let server_read = CountingReader {
        inner: server_read,
        reads: server_reads.clone(),
        one_byte,
    };
    let initiator = outgoing_with(
        client_read,
        client_write,
        &ih,
        &ia,
        params([7; 20], &vec![0xaa; first_pads.0], &vec![0xcc; second_pads.0]),
    );
    let responder = respond(
        server_read,
        server_write,
        vec![ih],
        params([9; 20], &vec![0xbb; first_pads.1], &vec![0xdd; second_pads.1]),
    );
    let (i, r) = tokio::join!(initiator, responder);
    let (mut cr, mut cw) = match i? {
        OutgoingOutcome::Encrypted { read, write, .. } => (read, write),
        _ => bail!("expected an encrypted stream"),
    };
    let mut r = r?;
    assert_eq!(r.handshake_bytes, ia);
    cw.write_all(b"ping").await?;
    r.write.write_all(b"pong").await?;
    let mut buf = [0u8; 4];
    r.read.read_exact(&mut buf).await?;
    assert_eq!(&buf, b"ping");
    cr.read_exact(&mut buf).await?;
    assert_eq!(&buf, b"pong");
    Ok((
        client_reads.load(Ordering::Relaxed),
        server_reads.load(Ordering::Relaxed),
    ))
}

#[tokio::test]
async fn pads_of_zero_and_512_on_both_sides() -> Result<()> {
    for first in [0, MAX_PAD] {
        for second in [0, MAX_PAD] {
            run_pair((first, first), (second, second), false).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn one_byte_per_read_still_completes() -> Result<()> {
    run_pair((MAX_PAD, 3), (5, MAX_PAD), true).await?;
    Ok(())
}

#[tokio::test]
async fn scans_take_a_handful_of_reads_for_a_full_pad() -> Result<()> {
    let (client_reads, server_reads) = run_pair((MAX_PAD, MAX_PAD), (MAX_PAD, MAX_PAD), false).await?;
    // Upstream read one byte per await: well over a thousand reads here.
    assert!(client_reads <= 10, "initiator issued {client_reads} reads");
    assert!(server_reads <= 10, "responder issued {server_reads} reads");
    Ok(())
}

/// A hand-built responder that sends `pad_len` bytes of PadB before the encrypted VC.
async fn responder_with_pad_b(
    mut read: ReadHalf<DuplexStream>,
    mut write: WriteHalf<DuplexStream>,
    info_hash: [u8; 20],
    pad_len: usize,
    select: u32,
) -> std::io::Result<(ReadHalf<DuplexStream>, WriteHalf<DuplexStream>)> {
    let mut ya = [0u8; 96];
    read.read_exact(&mut ya).await?;
    let dh = Dh768::from_secret([5; 20]);
    let secret = dh.shared_secret(&ya).unwrap();
    let (mut encrypt, _, _) = derive_keys(&secret, &info_hash, false);
    let mut out = dh.public_key_bytes().to_vec();
    out.extend(std::iter::repeat_n(0x5a, pad_len));
    let mut tail = Vec::new();
    tail.extend_from_slice(&[0u8; VC_LEN]);
    tail.extend_from_slice(&select.to_be_bytes());
    tail.extend_from_slice(&0u16.to_be_bytes());
    encrypt.apply_keystream(&mut tail);
    out.extend_from_slice(&tail);
    write.write_all(&out).await?;
    Ok((read, write))
}

async fn outgoing_against(pad_len: usize, select: u32) -> Result<bool> {
    let ih = [0x42; 20];
    let ia = handshake(ih, [0x11; 20]);
    let (client, server) = duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let initiator = outgoing_with(client_read, client_write, &ih, &ia, params([3; 20], &[], &[]));
    let responder = responder_with_pad_b(server_read, server_write, ih, pad_len, select);
    let (i, r) = tokio::join!(initiator, responder);
    let _keep_open = r?;
    Ok(matches!(i, Ok(OutgoingOutcome::Encrypted { .. })))
}

#[tokio::test]
async fn vc_at_512_is_found_and_at_513_is_not() -> Result<()> {
    assert!(outgoing_against(MAX_PAD, CRYPTO_RC4).await?);
    assert!(!outgoing_against(MAX_PAD + 1, CRYPTO_RC4).await?);
    Ok(())
}

// ---- The crypto field ----

#[tokio::test]
async fn responder_selecting_header_only_is_a_failure() -> Result<()> {
    assert!(outgoing_against(0, CRYPTO_RC4).await?);
    assert!(!outgoing_against(0, 0x01).await?);
    assert!(!outgoing_against(0, 0x03).await?);
    Ok(())
}

#[tokio::test]
async fn initiator_providing_header_only_is_refused() -> Result<()> {
    let ih = [0x42; 20];
    let ia = handshake(ih, [0x11; 20]);
    let (client, server) = duplex(1 << 16);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let mut header_only = params([3; 20], &[], &[]);
    header_only.crypto = 0x01;
    let initiator = tokio::time::timeout(
        Duration::from_secs(5),
        outgoing_with(client_read, client_write, &ih, &ia, header_only),
    );
    let responder = respond(server_read, server_write, vec![ih], HandshakeParams::random());
    let (_i, r) = tokio::join!(initiator, responder);
    let err = r.err().context("responder accepted a header-only offer")?;
    assert!(format!("{err:#}").contains("does not offer RC4"), "{err:#}");
    Ok(())
}

// ---- Incoming plain detection ----

async fn accept_from_bytes(
    policy: Policy,
    chunks: Vec<Vec<u8>>,
) -> (crate::Result<Accepted>, DuplexStream) {
    let (mut peer, server) = duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server);
    let ctx = MseContext::new(policy);
    let (r, w) = boxed(server_read, server_write);
    let sender = async {
        for chunk in chunks {
            peer.write_all(&chunk).await.unwrap();
            tokio::task::yield_now().await;
        }
    };
    let accept = accept_incoming(&ctx, r, w, Duration::from_secs(2), || vec![[0x42; 20]]);
    let (accepted, ()) = tokio::join!(accept, sender);
    (accepted, peer)
}

#[tokio::test]
async fn plain_handshake_split_over_three_reads_is_plain() -> Result<()> {
    let bytes = handshake([0x42; 20], [0x45; 20]);
    let after = b"after the handshake";
    let mut last = bytes[30..].to_vec();
    last.extend_from_slice(after);
    let chunks = vec![bytes[..7].to_vec(), bytes[7..30].to_vec(), last];
    let (accepted, _peer) = accept_from_bytes(Policy::Prefer, chunks.clone()).await;
    let mut accepted = accepted?;
    assert!(!accepted.encrypted);
    assert_eq!(accepted.handshake.peer_id.0, [0x45; 20]);
    // Nothing past the handshake was taken: the bytes after it come straight from the
    // unwrapped socket reader.
    let mut rest = [0u8; 19];
    accepted.reader.read_exact(&mut rest).await?;
    assert_eq!(&rest, after);

    // Disable keeps the old read path.
    let (accepted, _peer) = accept_from_bytes(Policy::Disable, chunks).await;
    let accepted = accepted?;
    assert!(!accepted.encrypted);
    assert_eq!(accepted.handshake.peer_id.0, [0x45; 20]);
    Ok(())
}

#[tokio::test]
async fn plain_incoming_is_refused_under_require() {
    let bytes = handshake([0x42; 20], [0x45; 20]);
    let (accepted, _peer) = accept_from_bytes(Policy::Require, vec![bytes.to_vec()]).await;
    assert!(matches!(accepted, Err(Error::EncryptionRefused)));
}

#[tokio::test]
async fn nineteen_matching_bytes_then_a_wrong_one_is_ya() -> Result<()> {
    let mut ya = [0x01u8; 96];
    ya[..19].copy_from_slice(&BT_PROTOCOL_PREFIX[..19]);
    ya[19] = 0;
    let (mut peer, server) = duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server);
    let ctx = MseContext::new(Policy::Prefer);
    let (r, w) = boxed(server_read, server_write);
    peer.write_all(&ya).await?;
    let accept = tokio::spawn(async move {
        accept_incoming(&ctx, r, w, Duration::from_secs(1), || vec![[0x42; 20]])
            .await
            .map(|_| ())
    });
    // Treated as Ya: the responder answers with Yb.
    let mut yb = [0u8; 96];
    peer.read_exact(&mut yb).await?;
    assert_ne!(yb, [0u8; 96]);
    drop(peer);
    assert!(accept.await?.is_err());
    Ok(())
}

#[tokio::test]
async fn non_plain_bytes_under_disable_are_garbage() {
    let (accepted, _peer) = accept_from_bytes(Policy::Disable, vec![vec![0x01; 96]]).await;
    assert!(matches!(accepted, Err(Error::DeserializeHandshake(_))));
}

// ---- Outgoing: the policy table, redial, tarpit and slots ----

/// The half-open semaphore and the free permits each peer saw on its first bytes.
type SeenPermits = (Arc<tokio::sync::Semaphore>, Arc<parking_lot::Mutex<Vec<usize>>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PeerKind {
    /// Answers encrypted or plain, whichever arrives.
    Encrypting,
    /// Closes on anything but a plain handshake.
    PlainOnly,
    /// Accepts and never reads or writes.
    Silent,
    /// Encrypts, but has no torrent with our hash: sends its key, then hangs up on our
    /// step 3 (a peer that removed the torrent).
    EncryptingOtherTorrent,
}

async fn run_peer(
    kind: PeerKind,
    stream: DuplexStream,
    info_hash: [u8; 20],
    seen_permits: Option<SeenPermits>,
) {
    let (mut read, write) = tokio::io::split(stream);
    if kind == PeerKind::Silent {
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop((read, write));
        return;
    }
    let mut first = [0u8; 20];
    if read.read_exact(&mut first).await.is_err() {
        return;
    }
    if let Some((sem, seen)) = seen_permits {
        seen.lock().push(sem.available_permits());
    }
    if first == *BT_PROTOCOL_PREFIX {
        let mut rest = [0u8; 48];
        let _ = read.read_exact(&mut rest).await;
    } else if matches!(kind, PeerKind::Encrypting | PeerKind::EncryptingOtherTorrent) {
        let served = if kind == PeerKind::Encrypting { info_hash } else { [0x99; 20] };
        let result = incoming_encrypted(
            PrefixReader::new(first.to_vec(), read),
            write,
            move || vec![served],
            HandshakeParams::random(),
            || Some(()),
        )
        .await;
        if let Ok(mut enc) = result {
            let mut sink = [0u8; 64];
            while matches!(enc.read.read(&mut sink).await, Ok(n) if n > 0) {}
        }
        return;
    } else {
        return;
    }
    let mut sink = [0u8; 64];
    while matches!(read.read(&mut sink).await, Ok(n) if n > 0) {}
    drop(write);
}

struct ScriptedDial {
    script: parking_lot::Mutex<VecDeque<PeerKind>>,
    dials: AtomicUsize,
    info_hash: [u8; 20],
    seen_permits: Option<SeenPermits>,
}

impl ScriptedDial {
    fn new(script: &[PeerKind]) -> Self {
        Self {
            script: parking_lot::Mutex::new(script.iter().copied().collect()),
            dials: AtomicUsize::new(0),
            info_hash: [0x42; 20],
            seen_permits: None,
        }
    }

    fn dials(&self) -> usize {
        self.dials.load(Ordering::Relaxed)
    }
}

impl Dial for ScriptedDial {
    fn dial(
        &self,
        _addr: SocketAddr,
    ) -> impl std::future::Future<
        Output = crate::Result<(ConnectionKind, BoxAsyncReadVectored, BoxAsyncWrite)>,
    > + Send {
        let kind = self.script.lock().pop_front();
        self.dials.fetch_add(1, Ordering::Relaxed);
        let info_hash = self.info_hash;
        let seen = self.seen_permits.clone();
        async move {
            let kind = kind.ok_or(Error::ConnectDisabled)?;
            let (ours, theirs) = duplex(1 << 16);
            tokio::spawn(run_peer(kind, theirs, info_hash, seen));
            let (r, w) = tokio::io::split(ours);
            let (r, w) = boxed(r, w);
            Ok((ConnectionKind::Tcp, r, w))
        }
    }
}

const ADDR: &str = "127.0.0.1:6881";

fn quick() -> Timeouts {
    Timeouts {
        connect: Duration::from_secs(1),
        rw: Duration::from_secs(1),
    }
}

async fn attempt(
    ctx: &MseContext,
    dial: &ScriptedDial,
    timeouts: Timeouts,
) -> (crate::Result<Attempt>, usize) {
    let mut sockets = 0;
    let result = connect_outgoing(
        ctx,
        dial,
        ADDR.parse().unwrap(),
        &bt_handshake([0x42; 20], [0x11; 20]),
        timeouts,
        |_, _| sockets += 1,
    )
    .await;
    (result, sockets)
}

#[derive(Debug, PartialEq, Eq)]
enum Expect {
    Encrypted,
    Plain { fell_back: bool, from_memory: bool },
    Refused,
    /// The exchange failed for another reason (a stall, a dropped link): the real error comes
    /// back and is not counted as a refusal.
    Failed,
}

/// (policy, memory before, peer, expected result, sockets opened, memory after)
type TableRow = (Policy, Option<Remembered>, PeerKind, Expect, usize, Option<Remembered>);

#[tokio::test]
async fn policy_table() {
    use PeerKind::*;
    use Remembered::*;
    // (policy, memory before, peer, expected result, sockets opened, memory after)
    let table: &[TableRow] = &[
        (Policy::Disable, None, Encrypting, Expect::Plain { fell_back: false, from_memory: false }, 1, None),
        (Policy::Disable, None, PlainOnly, Expect::Plain { fell_back: false, from_memory: false }, 1, None),
        (Policy::Disable, Some(Refused), PlainOnly, Expect::Plain { fell_back: false, from_memory: false }, 1, Some(Refused)),
        (Policy::Prefer, None, Encrypting, Expect::Encrypted, 1, None),
        (Policy::Prefer, None, PlainOnly, Expect::Plain { fell_back: true, from_memory: false }, 2, None),
        (Policy::Prefer, Some(PlainWorked), Encrypting, Expect::Plain { fell_back: false, from_memory: true }, 1, Some(PlainWorked)),
        (Policy::Prefer, Some(PlainWorked), PlainOnly, Expect::Plain { fell_back: false, from_memory: true }, 1, Some(PlainWorked)),
        // "When possible" never reads Refused.
        (Policy::Prefer, Some(Refused), Encrypting, Expect::Encrypted, 1, Some(Refused)),
        (Policy::Prefer, Some(Refused), PlainOnly, Expect::Plain { fell_back: true, from_memory: false }, 2, Some(Refused)),
        (Policy::Require, None, Encrypting, Expect::Encrypted, 1, None),
        (Policy::Require, None, PlainOnly, Expect::Refused, 1, Some(Refused)),
        (Policy::Require, Some(Refused), Encrypting, Expect::Refused, 0, Some(Refused)),
        (Policy::Require, Some(Refused), PlainOnly, Expect::Refused, 0, Some(Refused)),
        // "Always" never reads PlainWorked.
        (Policy::Require, Some(PlainWorked), Encrypting, Expect::Encrypted, 1, Some(PlainWorked)),
        (Policy::Require, Some(PlainWorked), PlainOnly, Expect::Refused, 1, Some(Refused)),
        // A peer that encrypts but lacks this torrent: refused for this try, never remembered,
        // so the address stays open for the torrents it does serve.
        (Policy::Require, None, EncryptingOtherTorrent, Expect::Failed, 1, None),
        (Policy::Prefer, None, EncryptingOtherTorrent, Expect::Plain { fell_back: true, from_memory: false }, 2, None),
    ];
    for (policy, before, peer, expect, sockets, after) in table {
        let ctx = MseContext::new(*policy);
        if let Some(kind) = before {
            ctx.remember_raw(ADDR.parse().unwrap(), *kind, std::time::Instant::now());
        }
        let dial = ScriptedDial::new(&[*peer, *peer]);
        let (result, opened) = attempt(&ctx, &dial, quick()).await;
        let got = match result {
            Ok(a) if a.encrypted => Expect::Encrypted,
            Ok(a) => Expect::Plain {
                fell_back: a.fell_back,
                from_memory: a.plain_from_memory,
            },
            Err(Error::EncryptionRefused) => Expect::Refused,
            Err(_) => Expect::Failed,
        };
        let case = format!("{policy:?} {before:?} {peer:?}");
        assert_eq!(&got, expect, "{case}: result");
        assert_eq!(opened, *sockets, "{case}: sockets");
        assert_eq!(dial.dials(), *sockets, "{case}: dials");
        assert_eq!(ctx.remembered(ADDR.parse().unwrap()), *after, "{case}: memory");
    }
}

#[tokio::test]
async fn remembered_plain_that_fails_before_any_handshake_is_forgotten() {
    // The plain try from memory fails before the peer's handshake (here the socket itself):
    // the entry goes, so the next try is encrypted again.
    let ctx = MseContext::new(Policy::Prefer);
    let addr: SocketAddr = ADDR.parse().unwrap();
    ctx.remember_raw(addr, Remembered::PlainWorked, std::time::Instant::now());
    let dial = ScriptedDial::new(&[]);
    let (result, opened) = attempt(&ctx, &dial, quick()).await;
    assert!(result.is_err());
    assert_eq!(opened, 0);
    assert_eq!(ctx.remembered(addr), None);
    assert_eq!(ctx.first_try(addr, std::time::Instant::now()), FirstTry::Encrypted);
}

#[test]
fn memory_follows_policy_and_expires() {
    let addr: SocketAddr = ADDR.parse().unwrap();
    let t0 = std::time::Instant::now();

    let prefer = MseContext::new(Policy::Prefer);
    prefer.refused(addr, t0);
    assert_eq!(prefer.remembered(addr), None, "Prefer never writes Refused");
    prefer.plain_worked(addr, t0);
    assert_eq!(prefer.first_try(addr, t0), FirstTry::Plain { from_memory: true });
    assert_eq!(
        prefer.first_try(addr, t0 + MEMORY_TTL - Duration::from_secs(1)),
        FirstTry::Plain { from_memory: true }
    );
    assert_eq!(prefer.first_try(addr, t0 + MEMORY_TTL), FirstTry::Encrypted);
    assert_eq!(prefer.remembered(addr), None, "an expired entry is removed");
    prefer.plain_worked(addr, t0);
    prefer.forget(addr);
    assert_eq!(prefer.first_try(addr, t0), FirstTry::Encrypted);

    let require = MseContext::new(Policy::Require);
    require.plain_worked(addr, t0);
    assert_eq!(require.remembered(addr), None, "Require never writes PlainWorked");
    require.refused(addr, t0);
    assert_eq!(require.first_try(addr, t0), FirstTry::FailNow);
    assert_eq!(require.first_try(addr, t0 + MEMORY_TTL), FirstTry::Encrypted);

    let disable = MseContext::new(Policy::Disable);
    assert_eq!(disable.first_try(addr, t0), FirstTry::Plain { from_memory: false });
}

#[test]
fn memory_is_bounded_and_drops_the_oldest() {
    let ctx = MseContext::new(Policy::Prefer);
    let t0 = std::time::Instant::now();
    let addr = |i: usize| {
        let [a, b, c, ..] = i.to_le_bytes();
        SocketAddr::from(([10, c, b, a], 6881))
    };
    for i in 0..MEMORY_CAP {
        ctx.plain_worked(addr(i), t0 + Duration::from_millis(i as u64));
    }
    assert_eq!(ctx.remembered_len(), MEMORY_CAP);
    ctx.plain_worked(addr(MEMORY_CAP), t0 + Duration::from_secs(60));
    assert_eq!(ctx.remembered_len(), MEMORY_CAP);
    assert_eq!(ctx.remembered(addr(0)), None, "the oldest went");
    assert_eq!(ctx.remembered(addr(1)), Some(Remembered::PlainWorked));
    assert_eq!(ctx.remembered(addr(MEMORY_CAP)), Some(Remembered::PlainWorked));
    // Updating an address already there never evicts anything.
    ctx.plain_worked(addr(5), t0 + Duration::from_secs(61));
    assert_eq!(ctx.remembered_len(), MEMORY_CAP);
}

#[tokio::test]
async fn silent_peer_ends_at_the_deadline_then_redials_plain() {
    let ctx = MseContext::new(Policy::Prefer);
    let dial = ScriptedDial::new(&[PeerKind::Silent, PeerKind::PlainOnly]);
    let timeouts = Timeouts {
        connect: Duration::from_secs(1),
        rw: Duration::from_millis(300),
    };
    let started = std::time::Instant::now();
    let (result, sockets) = attempt(&ctx, &dial, timeouts).await;
    let a = result.expect("the redial should connect");
    assert!(!a.encrypted && a.fell_back);
    assert_eq!(sockets, 2);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[tokio::test]
async fn silent_peer_under_require_times_out_and_is_not_remembered() {
    let ctx = MseContext::new(Policy::Require);
    let dial = ScriptedDial::new(&[PeerKind::Silent]);
    let timeouts = Timeouts {
        connect: Duration::from_secs(1),
        rw: Duration::from_millis(300),
    };
    let (result, sockets) = attempt(&ctx, &dial, timeouts).await;
    // The real timeout comes back, so diagnostics do not blame the encryption setting.
    assert!(matches!(result, Err(Error::Timeout("encryption"))));
    assert_eq!(sockets, 1);
    // A timeout may be a slow encrypting peer: left to the normal retry, not remembered.
    assert_eq!(ctx.remembered(ADDR.parse().unwrap()), None);
}

#[tokio::test]
async fn half_open_slot_is_free_once_the_socket_opens() {
    // The caller's half-open permit is released in the callback. The peer records how
    // many permits were free when our first bytes reached it, on both connects of a
    // fallback.
    let sem = Arc::new(tokio::sync::Semaphore::new(1));
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let mut dial = ScriptedDial::new(&[PeerKind::PlainOnly, PeerKind::PlainOnly]);
    dial.seen_permits = Some((sem.clone(), seen.clone()));
    let ctx = MseContext::new(Policy::Prefer);
    let mut held = Some(sem.clone().try_acquire_owned().unwrap());
    assert_eq!(sem.available_permits(), 0);
    let mut calls = 0;
    let result = connect_outgoing(
        &ctx,
        &dial,
        ADDR.parse().unwrap(),
        &bt_handshake([0x42; 20], [0x11; 20]),
        quick(),
        |_, _| {
            calls += 1;
            held.take();
        },
    )
    .await
    .unwrap();
    assert!(result.fell_back);
    assert_eq!(calls, 2, "the callback runs for each socket");
    // The peer task records when it has read our first bytes; give it a moment.
    for _ in 0..100 {
        if seen.lock().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(&*seen.lock(), &[1, 1], "free during the encrypted try and the redial");
}

#[tokio::test]
async fn failed_connect_is_not_redialled() {
    let ctx = MseContext::new(Policy::Prefer);
    let dial = ScriptedDial::new(&[]);
    let (result, sockets) = attempt(&ctx, &dial, quick()).await;
    assert!(matches!(result, Err(Error::ConnectDisabled)));
    assert_eq!(sockets, 0);
    assert_eq!(dial.dials(), 1);
}

// ---- Incoming flood ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incoming_flood_is_rationed_and_plain_still_gets_in() -> Result<()> {
    let ctx = Arc::new(MseContext::new(Policy::Prefer));
    let mut tasks = Vec::new();
    for i in 0..200u32 {
        let ctx = ctx.clone();
        let (mut peer, server) = duplex(4096);
        let (server_read, server_write) = tokio::io::split(server);
        let mut junk = [0u8; 96];
        rand::rng().fill_bytes(&mut junk);
        junk[0] = 0x80 | (i.to_le_bytes()[0] & 0x7f);
        peer.write_all(&junk).await?;
        drop(peer);
        tasks.push(tokio::spawn(async move {
            let (r, w) = boxed(server_read, server_write);
            accept_incoming(&ctx, r, w, Duration::from_secs(5), || vec![[0x42; 20]])
                .await
                .map(|_| ())
        }));
    }

    let bytes = handshake([0x42; 20], [0x45; 20]);
    let (mut peer, server) = duplex(4096);
    let (server_read, server_write) = tokio::io::split(server);
    peer.write_all(&bytes).await?;
    let started = std::time::Instant::now();
    let (r, w) = boxed(server_read, server_write);
    let plain = accept_incoming(&ctx, r, w, Duration::from_secs(5), || vec![[0x42; 20]]).await?;
    assert!(!plain.encrypted);
    assert!(started.elapsed() < Duration::from_secs(1));

    let mut busy = 0;
    for t in tasks {
        if matches!(t.await?, Err(Error::EncryptionBusy)) {
            busy += 1;
        }
    }
    assert!(ctx.peak_in_flight() <= policy::INCOMING_CONCURRENT, "{}", ctx.peak_in_flight());
    assert_eq!(ctx.shed(), busy);
    // At most the burst plus a little refill got a key exchange.
    assert!(busy >= 170, "only {busy} of 200 shed");
    Ok(())
}

// ---- Cost ----

/// Prints the key exchange median and RC4 speed. Run on a device with
/// `cargo test --release -p librqbit --lib mse::tests::cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn cost() {
    let mut rng = rand::rng();
    let mut timings = Vec::new();
    for _ in 0..20 {
        let mut a = [0u8; 20];
        let mut b = [0u8; 20];
        rng.fill_bytes(&mut a);
        rng.fill_bytes(&mut b);
        let peer = Dh768::from_secret(b);
        let started = std::time::Instant::now();
        let ours = Dh768::from_secret(a);
        let s = ours.shared_secret(&peer.public_key_bytes());
        timings.push(started.elapsed());
        assert!(s.is_some());
    }
    timings.sort();
    println!(
        "key exchange (two 768-bit powers): median {:?}, max {:?}",
        timings[10], timings[19]
    );

    let mut data = vec![0u8; 64 * 1024 * 1024];
    let mut cipher = ::rc4::Rc4::new_from_slice(&[7u8; 20]).unwrap();
    let started = std::time::Instant::now();
    for chunk in data.chunks_mut(16 * 1024) {
        cipher.apply_keystream(chunk);
    }
    let took = started.elapsed();
    println!(
        "rc4: {:.0} MB/s over 64 MiB",
        64.0 / took.as_secs_f64()
    );
    std::hint::black_box(&data);
}
