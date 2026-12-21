//! Boost for torrents: librqbit's way onto mobile data, and the engine's word on whether a torrent wants it.
//!
//! librqbit picks which peers go to mobile data and makes sure they are only downloaded from (see its
//! `maglev_mobile` module). Everything about mobile data itself stays in `boost`: each mobile peer is a SOCKS5
//! connection to Boost's relay, so it registers before it connects, is cancelled when the handle goes, and every byte
//! both ways is counted against the limit before it moves, exactly like a link part. Peers use their own relay user
//! name, so their failed connects never count toward "mobile data isn't reaching the server": peers refuse and time
//! out all the time on a line that works.

use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};

use crate::boost;

struct Line {
    rt: tokio::runtime::Handle,
}

impl librqbit::maglev_mobile::MobileLine for Line {
    fn proxy_url(&self) -> Option<String> {
        if !boost::enabled() || !boost::network_on() || boost::cap_hit() {
            return None;
        }
        boost::relay_url(&self.rt, boost::RelayUse::Peers)
    }

    fn incoming_on_mobile(&self, stream: &tokio::net::TcpStream) -> bool {
        let handle = boost::current_handle();
        if handle == 0 {
            // No mobile network is held for Boost; a peer reaching us over mobile data is then the phone's normal
            // network, not Boost's.
            return false;
        }
        arrived_on(handle, socket_mark(stream))
    }

    /// The relay's own address filter decides, so a peer it would refuse (the phone, a local network, an IPv4 address
    /// written as IPv6) stays on Wi-Fi instead of taking a mobile slot.
    #[cfg(not(test))]
    fn reaches(&self, addr: &std::net::SocketAddr) -> bool {
        boost::public_ip(addr.ip())
    }

    /// Tests run their peers on 127.0.0.1, which the relay lets through in test builds only.
    #[cfg(test)]
    fn reaches(&self, _addr: &std::net::SocketAddr) -> bool {
        true
    }
}

/// Hands librqbit the mobile line. Called on every engine start; the line reads Boost's state each time it is asked.
pub fn install(rt: tokio::runtime::Handle) {
    librqbit::maglev_mobile::set_mobile_line(Some(Arc::new(Line { rt })));
}

/// Android's network handle is the network id shifted up 32 bits, with a fixed marker below.
const HANDLE_MAGIC: u64 = 0xcafe_d00d;

/// Whether a socket whose mark is `mark` came in on the network `handle` names. Android marks each incoming packet
/// with its network's id (the low 16 bits of the mark), and an accepted socket takes the mark of the packet that opened
/// it. A mark that can't be read, or a handle of an unknown shape, counts as mobile: refusing one peer is cheap,
/// uploading over mobile data is not allowed.
fn arrived_on(handle: u64, mark: Option<u32>) -> bool {
    if handle & 0xffff_ffff != HANDLE_MAGIC {
        return true;
    }
    let net_id = (handle >> 32) as u32;
    match mark {
        Some(m) => m & 0xffff == net_id & 0xffff,
        None => true,
    }
}

#[cfg(target_os = "android")]
fn socket_mark(stream: &tokio::net::TcpStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut mark: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as libc::socklen_t;
    // SAFETY: the fd is the stream's open socket; mark and len outlive the call and len matches mark's size.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_MARK,
            &mut mark as *mut u32 as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0).then_some(mark)
}

/// Off Android there is no network mark; nothing is ever on Boost's mobile data.
#[cfg(not(target_os = "android"))]
fn socket_mark(_stream: &tokio::net::TcpStream) -> Option<u32> {
    Some(0)
}

/// Held while at least one torrent is downloading and may use mobile data, so Kotlin keeps mobile data requested.
static TORRENT_WANT: LazyLock<Mutex<Option<boost::Want>>> = LazyLock::new(|| Mutex::new(None));

/// The engine's pass says whether any torrent is downloading that Boost may help (not paused, not seeding only, not
/// private). With the Boost setting off nothing is held, as for links.
pub fn torrents_downloading(any: bool) {
    let mut w = TORRENT_WANT.lock();
    if any && boost::enabled() {
        if w.is_none() {
            *w = Some(boost::Want::new());
        }
    } else {
        *w = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle_of(net_id: u64) -> u64 {
        (net_id << 32) | HANDLE_MAGIC
    }

    #[test]
    fn an_incoming_peer_marked_with_the_mobile_network_is_refused() {
        let h = handle_of(101);
        assert!(arrived_on(h, Some(101)));
        // Upper bits of the mark carry other flags; only the network id counts.
        assert!(arrived_on(h, Some(0x3_0000 | 101)));
        assert!(!arrived_on(h, Some(100)), "a peer on Wi-Fi is kept");
        assert!(arrived_on(h, None), "an unreadable mark is refused");
        assert!(arrived_on(7, Some(0)), "a handle of an unknown shape is refused");
    }

    use librqbit::{
        AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, ListenerOptions, ManagedTorrent, Session,
        SessionOptions, spawn_utils::BlockingSpawner,
    };
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PIECE: usize = 16 * 1024;
    const SIZE: usize = 4 * PIECE;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-boost-torrent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Boost on with a mobile network handle of Android's shape (so incoming peers are not taken for mobile ones).
    fn boost_on(dir: &Path) {
        boost::set_network(0);
        boost::test_reset_relay();
        let count = dir.join("count");
        std::fs::create_dir_all(&count).unwrap();
        boost::init(&count);
        boost::set_limit(1_000_000_000, boost::Period::Day, 1);
        boost::reset_count();
        boost::set_enabled(true);
        boost::set_network(handle_of(5));
        install(tokio::runtime::Handle::current());
    }

    fn boost_off() {
        boost::set_enabled(false);
        boost::set_network(0);
    }

    async fn session(dir: &Path, peer_limit: usize) -> std::sync::Arc<Session> {
        session_with(dir, peer_limit, librqbit::mse::Policy::Disable).await
    }

    async fn session_with(dir: &Path, peer_limit: usize, encryption: librqbit::mse::Policy) -> std::sync::Arc<Session> {
        Session::new_with_opts(
            dir.to_path_buf(),
            SessionOptions {
                dht: None,
                persistence: None,
                fastresume: false,
                listen: Some(ListenerOptions {
                    mode: ListenerMode::TcpOnly,
                    listen_addr: "127.0.0.1:0".parse().unwrap(),
                    enable_upnp_port_forwarding: false,
                    ipv4_only: true,
                    ..Default::default()
                }),
                disable_local_service_discovery: true,
                ipv4_only: true,
                peer_limit: Some(peer_limit),
                connect: Some(librqbit::ConnectionOptions { maglev_encryption: encryption, ..Default::default() }),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    fn content() -> Vec<u8> {
        (0..SIZE).map(|i| (i * 7 + i / 977) as u8).collect()
    }

    /// A real single-file torrent with four 16 KiB pieces, made from `content()` in `dir`.
    async fn real_torrent(dir: &Path) -> bytes::Bytes {
        let file = dir.join("t.bin");
        std::fs::write(&file, content()).unwrap();
        let t = librqbit::create_torrent(
            &file,
            CreateTorrentOptions { name: None, trackers: vec![], piece_length: Some(PIECE as u32) },
            &BlockingSpawner::new(2),
        )
        .await
        .unwrap();
        t.as_bytes().unwrap()
    }

    async fn add(
        s: &std::sync::Arc<Session>,
        torrent: bytes::Bytes,
        out: &Path,
        peers: Vec<SocketAddr>,
    ) -> std::sync::Arc<ManagedTorrent> {
        s.add_torrent(
            AddTorrent::TorrentFileBytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(out.to_string_lossy().into_owned()),
                initial_peers: Some(peers),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap()
    }

    async fn until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        f()
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(4).build().unwrap()
    }

    /// Wi-Fi has no room (peer limit 0), so the seeder is reached over Boost's relay: the whole file comes over
    /// "mobile data", every byte is counted against the limit, and nothing is uploaded to the mobile peer.
    #[test]
    fn a_torrent_downloads_from_a_peer_through_the_relay() {
        let _g = boost::test_lock();
        let d = tmpdir("relay");
        let rt = rt();
        rt.block_on(async {
            boost_on(&d);
            let seed_dir = d.join("seed");
            let leech_dir = d.join("leech");
            std::fs::create_dir_all(&seed_dir).unwrap();
            std::fs::create_dir_all(&leech_dir).unwrap();
            let torrent = real_torrent(&seed_dir).await;

            let seeder = session(&seed_dir, 10).await;
            let _seeding = add(&seeder, torrent.clone(), &seed_dir, vec![]).await;
            let seed_addr = seeder.listen_addr().unwrap();

            let leecher = session(&leech_dir, 0).await;
            let h = add(&leecher, torrent, &leech_dir, vec![seed_addr]).await;
            let done = tokio::time::timeout(Duration::from_secs(60), h.wait_until_completed()).await;
            assert!(matches!(done, Ok(Ok(()))), "the download did not finish over the relay");
            assert_eq!(std::fs::read(leech_dir.join("t.bin")).unwrap(), content());

            let live = h.live().unwrap();
            let (mobile_bytes, _) = live.maglev_mobile_stats();
            assert_eq!(mobile_bytes, SIZE as u64, "every piece came from the mobile peer");
            assert_eq!(h.stats().uploaded_bytes, 0, "nothing went up over mobile data");
            let used = boost::status_json()["used_bytes"].as_u64().unwrap();
            assert!(used >= SIZE as u64, "relay bytes are counted against the limit ({used})");

            // Finished: the mobile peer is let go, so nothing keeps mobile data busy.
            assert!(until(15, || librqbit::maglev_mobile::session_live() == 0).await, "mobile peer kept after finishing");
            torrents_downloading(false);
            boost_off();
            seeder.stop().await;
            leecher.stop().await;
        });
    }

    /// Encryption set to "Always" on both sides, and Wi-Fi has no room: the mobile peer uses the session's encryption
    /// context, so the download finishes over the relay encrypted, and the seeder never sees a plain handshake.
    #[test]
    fn a_mobile_peer_is_encrypted_under_always() {
        let _g = boost::test_lock();
        let d = tmpdir("relay-enc");
        let rt = rt();
        rt.block_on(async {
            boost_on(&d);
            let seed_dir = d.join("seed");
            let leech_dir = d.join("leech");
            std::fs::create_dir_all(&seed_dir).unwrap();
            std::fs::create_dir_all(&leech_dir).unwrap();
            let torrent = real_torrent(&seed_dir).await;

            let seeder = session_with(&seed_dir, 10, librqbit::mse::Policy::Require).await;
            let _seeding = add(&seeder, torrent.clone(), &seed_dir, vec![]).await;
            let seed_addr = seeder.listen_addr().unwrap();

            let leecher = session_with(&leech_dir, 0, librqbit::mse::Policy::Require).await;
            let h = add(&leecher, torrent, &leech_dir, vec![seed_addr]).await;
            let done = tokio::time::timeout(Duration::from_secs(60), h.wait_until_completed()).await;
            assert!(matches!(done, Ok(Ok(()))), "the download did not finish over the relay");
            assert_eq!(std::fs::read(leech_dir.join("t.bin")).unwrap(), content());

            let live = h.live().unwrap();
            assert_eq!(live.maglev_mobile_stats().0, SIZE as u64, "every piece came from the mobile peer");
            assert!(live.maglev_connect_diag().encrypted >= 1, "the mobile peer was not encrypted");
            let incoming = seeder.maglev_incoming_diag();
            assert!(incoming.encrypted >= 1, "{incoming:?}");
            assert_eq!(incoming.plain_refused, 0, "a plain handshake went over the relay");

            torrents_downloading(false);
            boost_off();
            seeder.stop().await;
            leecher.stop().await;
        });
    }

    /// A peer reached over mobile data asks for a piece we have: it is never unchoked, gets no piece, and the
    /// request is counted as refused while the connection stays up for downloading.
    #[test]
    fn a_mobile_peer_is_never_uploaded_to() {
        let _g = boost::test_lock();
        let d = tmpdir("noupload");
        let rt = rt();
        rt.block_on(async {
            boost_on(&d);
            let src = d.join("src");
            let leech_dir = d.join("leech");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(&leech_dir).unwrap();
            let torrent = real_torrent(&src).await;
            // The leecher has the first two pieces, so it has something it could upload.
            let mut half = content();
            half[2 * PIECE..].fill(0);
            std::fs::write(leech_dir.join("t.bin"), &half).unwrap();

            let fake = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fake_addr = fake.local_addr().unwrap();
            let leecher = session(&leech_dir, 0).await;
            let h = add(&leecher, torrent, &leech_dir, vec![fake_addr]).await;

            let (mut s, from) = tokio::time::timeout(Duration::from_secs(20), fake.accept()).await.unwrap().unwrap();
            assert!(boost::test_is_relay_port(from.port()), "the peer was not reached through the relay");
            let mut hs = [0u8; 68];
            s.read_exact(&mut hs).await.unwrap();
            let mut reply = hs;
            reply[48..68].copy_from_slice(b"-FK0001-fakepeer0001");
            s.write_all(&reply).await.unwrap();
            // Interested, then a request for piece 0, which the leecher has.
            s.write_all(&[0, 0, 0, 1, 2]).await.unwrap();
            let mut req = vec![0, 0, 0, 13, 6];
            req.extend_from_slice(&0u32.to_be_bytes());
            req.extend_from_slice(&0u32.to_be_bytes());
            req.extend_from_slice(&(PIECE as u32).to_be_bytes());
            s.write_all(&req).await.unwrap();

            // Read what the leecher sends for a while: never an unchoke (1) or a piece (7).
            let mut ids = Vec::new();
            let end = Instant::now() + Duration::from_secs(4);
            let mut buf = Vec::new();
            while Instant::now() < end {
                let mut chunk = [0u8; 4096];
                match tokio::time::timeout(Duration::from_millis(300), s.read(&mut chunk)).await {
                    Ok(Ok(0)) => break,
                    Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
                while buf.len() >= 4 {
                    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                    if buf.len() < 4 + len {
                        break;
                    }
                    if len > 0 {
                        ids.push(buf[4]);
                    }
                    buf.drain(..4 + len);
                }
            }
            assert!(!ids.contains(&1), "a mobile peer was unchoked: {ids:?}");
            assert!(!ids.contains(&7), "piece data went to a mobile peer: {ids:?}");
            let live = h.live().unwrap();
            assert!(live.maglev_mobile_stats().1 >= 1, "the request was not seen and dropped");
            assert_eq!(h.stats().uploaded_bytes, 0);
            assert_eq!(h.stats().live.as_ref().map(|l| l.snapshot.peer_stats.live_mobile), Some(1));
            drop(s);
            boost_off();
            leecher.stop().await;
        });
    }

    /// A private torrent never goes to mobile data, even with Wi-Fi full; with room, a public torrent's peer goes over
    /// Wi-Fi first.
    #[test]
    fn private_torrents_stay_on_wifi_and_wifi_comes_first() {
        let _g = boost::test_lock();
        let d = tmpdir("private");
        let rt = rt();
        rt.block_on(async {
            boost_on(&d);
            let fake = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fake_addr = fake.local_addr().unwrap();

            let private: &[u8] =
                b"d4:infod6:lengthi16384e4:name5:p.bin12:piece lengthi16384e6:pieces20:012345678901234567897:privatei1eee";
            let pdir = d.join("p");
            std::fs::create_dir_all(&pdir).unwrap();
            let s = session(&pdir, 0).await;
            let h = add(&s, bytes::Bytes::from_static(private), &pdir, vec![fake_addr]).await;
            assert!(h.with_metadata(|m| m.info.info().private).unwrap());
            // Longer than the adder's wait between looks at mobile data.
            let got = tokio::time::timeout(Duration::from_secs(7), fake.accept()).await;
            assert!(got.is_err(), "a private torrent reached a peer with Wi-Fi full");
            assert_eq!(librqbit::maglev_mobile::session_live(), 0);
            s.stop().await;

            let public: &[u8] =
                b"d4:infod6:lengthi16384e4:name5:w.bin12:piece lengthi16384e6:pieces20:01234567890123456789ee";
            let wdir = d.join("w");
            std::fs::create_dir_all(&wdir).unwrap();
            let s = session(&wdir, 10).await;
            let _h = add(&s, bytes::Bytes::from_static(public), &wdir, vec![fake_addr]).await;
            let (_c, from) = tokio::time::timeout(Duration::from_secs(10), fake.accept()).await.unwrap().unwrap();
            assert!(!boost::test_is_relay_port(from.port()), "a peer went to mobile data while Wi-Fi had room");
            boost_off();
            s.stop().await;
        });
    }

    #[test]
    fn torrents_hold_mobile_data_only_with_boost_on() {
        let _g = boost::test_lock();
        boost::set_enabled(false);
        torrents_downloading(true);
        assert_eq!(boost::status_json()["wanted"], false);
        boost::set_enabled(true);
        torrents_downloading(true);
        assert_eq!(boost::status_json()["wanted"], true);
        torrents_downloading(false);
        assert_eq!(boost::status_json()["wanted"], false);
        boost::set_enabled(false);
    }
}
