use std::{net::Ipv4Addr, time::Duration};

use anyhow::{Context, bail};
use librqbit_core::magnet::Magnet;
use rand::RngExt;
use tokio::{
    spawn,
    time::{interval, timeout},
};
use tracing::{Instrument, error, error_span, info};

use crate::{
    AddTorrentOptions, AddTorrentResponse, ConnectionOptions, ListenerMode, Session,
    SessionOptions, SessionPersistenceConfig, create_torrent,
    listen::ListenerOptions,
    spawn_utils::BlockingSpawner,
    tests::test_util::{
        DropChecks, TestPeerMetadata, create_default_random_dir_with_torrents, setup_test_logging,
        wait_until_i_am_the_last_task,
    },
};

#[tokio::test(flavor = "multi_thread")]
async fn test_e2e_download_tcp() {
    _test_e2e_download_timeout_and_cleanups(ListenerMode::TcpOnly).await
}

#[tokio::test(flavor = "multi_thread")]
async fn test_e2e_download_utp() {
    _test_e2e_download_timeout_and_cleanups(ListenerMode::UtpOnly).await
}

async fn _test_e2e_download_timeout_and_cleanups(mode: ListenerMode) {
    let timeout = std::env::var("E2E_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(180);

    let drop_checks = DropChecks::default();
    tokio::time::timeout(
        Duration::from_secs(timeout),
        _test_e2e_download(mode, &drop_checks),
    )
    .await
    .context("test_e2e_download timed out")
    .unwrap();

    // Wait to ensure everything is dropped.
    wait_until_i_am_the_last_task().await.unwrap();

    drop_checks.check().unwrap();
}

async fn _test_e2e_download(mode: ListenerMode, drop_checks: &DropChecks) {
    setup_test_logging();
    match crate::try_increase_nofile_limit() {
        Ok(limit) => info!(limit, "increased ulimit"),
        Err(e) => error!(error=?e, "error increasing ulimit"),
    };

    // 1. Create a torrent
    // Ideally (for a more complicated test) with N files, and at least N pieces that span 2 files.

    let piece_length: u32 = 16384 * 2;
    let file_length: usize = 8 * 1000 * 1000; // uneven files will make pieces cross file boundaries

    // Not setting this too high as 64 causes too many open files on osx on github runners.
    let num_files: usize = 8;

    let tempdir =
        create_default_random_dir_with_torrents(num_files, file_length, Some("rqbit_e2e"));
    let torrent_file = create_torrent(
        dbg!(tempdir.path()),
        crate::CreateTorrentOptions {
            piece_length: Some(piece_length),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await
    .unwrap();

    let num_servers = std::env::var("E2E_NUM_SERVERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(32u8);

    let torrent_file_bytes = torrent_file.as_bytes().unwrap();
    let mut futs = Vec::new();

    // 2. Start N servers that are serving that torrent, and return their IP:port combos.
    //    Disable DHT on each.
    for i in 0..num_servers {
        let torrent_file_bytes = torrent_file_bytes.clone();
        let tempdir = tempdir.path().to_owned();
        let drop_checks = drop_checks.clone();
        let fut = spawn(
            async move {
                let peer_id = TestPeerMetadata {
                    server_id: i,
                    max_random_sleep_ms: rand::rng().random_range(0u8..16),
                }
                .as_peer_id();
                let listen_port = 15100u16 + i as u16;
                let session = crate::Session::new_with_opts(
                    std::env::temp_dir().join("does_not_exist"),
                    SessionOptions {
                        dht: None,
                        peer_id: Some(peer_id),
                        listen: Some(ListenerOptions {
                            mode,
                            listen_addr: (Ipv4Addr::LOCALHOST, listen_port).into(),
                            ..Default::default()
                        }),
                        root_span: Some(error_span!(parent: None, "server", id = i)),
                        disable_local_service_discovery: true,
                        ..Default::default()
                    },
                )
                .await
                .context("error starting session")?;

                drop_checks.add(&session, format!("server session {i}"));

                info!("started session");

                let handle = session
                    .add_torrent(
                        crate::AddTorrent::TorrentFileBytes(torrent_file_bytes),
                        Some(AddTorrentOptions {
                            overwrite: true,
                            output_folder: Some(tempdir.to_str().unwrap().to_owned()),
                            ..Default::default()
                        }),
                    )
                    .await
                    .context("error adding torrent")?;
                let h = handle.into_handle().context("into_handle()")?;

                drop_checks.add(&h.shared, format!("server {i} torrent shared handle"));

                let mut interval = interval(Duration::from_millis(100));

                info!("added torrent");
                loop {
                    interval.tick().await;
                    let is_live = h
                        .with_state(|s| match s {
                            crate::ManagedTorrentState::Initializing(_) => Ok(false),
                            crate::ManagedTorrentState::Live(l) => {
                                if !l.is_finished() {
                                    bail!("torrent went live, but expected it to be finished");
                                }
                                Ok(true)
                            }
                            crate::ManagedTorrentState::Error(e) => bail!("error: {e:#}"),
                            _ => bail!("broken state"),
                        })
                        .context("error checking for torrent liveness")?;
                    if is_live {
                        break;
                    }
                }
                info!("torrent is live");
                let addr = session
                    .listen_addr()
                    .context("expected listen_addr to be set")?;
                Ok::<_, anyhow::Error>((session, addr))
            }
            .instrument(error_span!("server", id = i)),
        );
        futs.push(timeout(Duration::from_secs(30), fut));
    }

    let mut peers = Vec::new();

    // This is around just not to drop.
    let mut _servers = Vec::new();
    for (id, peer) in futures::future::join_all(futs)
        .await
        .into_iter()
        .enumerate()
    {
        let (server, peer) = peer
            .with_context(|| format!("join error, server={id}"))
            .unwrap()
            .with_context(|| format!("timeout, server={id}"))
            .unwrap()
            .with_context(|| format!("server couldn't start, server={id}"))
            .unwrap();
        peers.push(peer);
        _servers.push(server);
    }

    info!("started all servers, starting client");

    let client_iters = std::env::var("E2E_CLIENT_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1usize);

    let magnet = Magnet::from_id20(torrent_file.info_hash(), Vec::new(), None).to_string();

    // 3. Start a client with the initial peers, and download the file.
    for _ in 0..client_iters {
        let root = tempfile::TempDir::with_prefix("rqbit_e2e_client").unwrap();
        let outdir = root.path().join("out");
        let session_persistence = root.path().join("session");
        let session = Session::new_with_opts(
            outdir.to_owned(),
            SessionOptions {
                dht: None,
                persistence: Some(SessionPersistenceConfig::Json {
                    folder: Some(session_persistence),
                }),
                listen: if mode.utp_enabled() {
                    Some(ListenerOptions {
                        mode: ListenerMode::UtpOnly,
                        listen_addr: ([127, 0, 0, 1], 15099).into(),
                        ..Default::default()
                    })
                } else {
                    None
                },
                connect: Some(ConnectionOptions {
                    enable_tcp: mode.tcp_enabled(),
                    ..Default::default()
                }),
                fastresume: true,
                disable_local_service_discovery: true,
                root_span: Some(error_span!("client")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        drop_checks.add(&session, "client session");

        info!("started client session");

        let (id, handle) = {
            let r = session
                .add_torrent(
                    crate::AddTorrent::Url((&magnet).into()),
                    Some(AddTorrentOptions {
                        initial_peers: Some(peers.clone()),
                        // only_files: Some(vec![0]),
                        overwrite: false,
                        ..Default::default()
                    }),
                )
                .await
                .unwrap();

            match r {
                AddTorrentResponse::AlreadyManaged(_, _) => todo!(),
                AddTorrentResponse::ListOnly(_) => todo!(),
                AddTorrentResponse::Added(id, h) => (id, h),
            }
        };

        info!("added handle");

        {
            let stats_printer = {
                let handle = handle.clone();
                async move {
                    let mut interval = interval(Duration::from_millis(100));

                    loop {
                        interval.tick().await;
                        let stats = handle.stats();
                        let live = match &stats.live {
                            Some(live) => live,
                            None => continue,
                        };
                        let pstats = &live.snapshot.peer_stats;

                        info!(
                            progress_percent =
                                format!("{}", stats.progress_percent_human_readable()),
                            peers = format!("{:?}", pstats),
                        );
                    }
                }
            }
            .instrument(error_span!("stats_printer"));

            let timeout = timeout(Duration::from_secs(180), handle.wait_until_completed());

            tokio::pin!(stats_printer);
            tokio::pin!(timeout);

            let mut stats_finished = false;
            loop {
                tokio::select! {
                    r = &mut timeout => {
                        r.unwrap().unwrap();
                        break;
                    }
                    _ = &mut stats_printer, if !stats_finished => {
                        stats_finished = true;
                    }
                }
            }
        }

        info!("handle is completed");
        tokio::time::timeout(Duration::from_secs(5), session.delete(id.into(), false))
            .await
            .context("timeout deleting torrent")
            .unwrap()
            .context("error deleting")
            .unwrap();

        info!("deleted handle");

        // 4. After downloading, recheck its integrity.
        let handle = session
            .add_torrent(
                crate::AddTorrent::TorrentFileBytes(torrent_file_bytes.clone()),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();

        info!("re-added handle");

        timeout(Duration::from_secs(30), async {
            let mut interval = interval(Duration::from_millis(100));
            loop {
                interval.tick().await;
                let b = handle
                    .with_state(|s| match s {
                        crate::ManagedTorrentState::Initializing(_) => Ok(false),
                        crate::ManagedTorrentState::Paused(p) => {
                            assert_eq!(p.chunk_tracker.get_hns().needed_bytes, 0);
                            Ok(true)
                        }
                        _ => bail!("bugged state"),
                    })
                    .unwrap();
                if b {
                    break;
                }
            }
        })
        .await
        .unwrap();

        tokio::time::timeout(
            Duration::from_secs(5),
            session.delete(handle.id().into(), true),
        )
        .await
        .context("timeout")
        .unwrap()
        .context("error deleting")
        .unwrap();

        // Ensure the files were deleted from the filesystem.
        let d = std::fs::read_dir(&outdir)
            .context("read_dir outdir")
            .unwrap();
        assert_eq!(
            d.into_iter().count(),
            0,
            "{outdir:?} was not empty after deletion"
        );

        info!("all good");
    }
}

// MAGLEV PATCH: peer connection encryption end to end. One seeder and one leecher on loopback,
// each with its own policy, for every pair over TCP and the two encrypting pairs over uTP. Over
// TCP the leecher dials a tap that forwards both ways and keeps every byte, so the test can check
// what was on the wire.
mod maglev_encryption {
    use std::{net::SocketAddr, sync::Arc};

    use parking_lot::Mutex;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{
            TcpListener, TcpStream,
            tcp::{OwnedReadHalf, OwnedWriteHalf},
        },
    };

    use super::*;
    use crate::mse::{
        Policy::{self, Disable, Prefer, Require},
        policy::Remembered,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Expect {
        Encrypted,
        Plain,
        /// The encrypted try fails and the leecher's one plain redial works.
        PlainAfterRedial,
        /// No peer within 15 s.
        NoPeer,
    }

    const PLAIN_MARKER: &[u8] = b"BitTorrent protocol";

    async fn pump(mut r: OwnedReadHalf, mut w: OwnedWriteHalf, seen: Arc<Mutex<Vec<u8>>>) {
        let mut buf = vec![0u8; 16384];
        loop {
            let n = match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            seen.lock().extend_from_slice(&buf[..n]);
            if w.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = w.shutdown().await;
    }

    /// A TCP forwarder to `to` that records the bytes of both directions.
    async fn tap(to: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_task = seen.clone();
        spawn(async move {
            while let Ok((from_leecher, _)) = listener.accept().await {
                let Ok(to_seeder) = TcpStream::connect(to).await else {
                    continue;
                };
                let (lr, lw) = from_leecher.into_split();
                let (sr, sw) = to_seeder.into_split();
                spawn(pump(lr, sw, seen_by_task.clone()));
                spawn(pump(sr, lw, seen_by_task.clone()));
            }
        });
        (addr, seen)
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    async fn run(mode: ListenerMode, leecher: Policy, seeder: Policy, expect: Expect) {
        setup_test_logging();
        let dir = create_default_random_dir_with_torrents(2, 300 * 1000, Some("rqbit_e2e_enc"));
        let torrent_file = create_torrent(
            dir.path(),
            crate::CreateTorrentOptions {
                piece_length: Some(32768),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap();
        let torrent_bytes = torrent_file.as_bytes().unwrap();

        // The seeder.
        let seed_session = Session::new_with_opts(
            std::env::temp_dir().join("does_not_exist"),
            SessionOptions {
                dht: None,
                listen: Some(ListenerOptions {
                    mode,
                    listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                connect: Some(ConnectionOptions {
                    enable_tcp: mode.tcp_enabled(),
                    maglev_encryption: seeder,
                    ..Default::default()
                }),
                disable_local_service_discovery: true,
                root_span: Some(error_span!(parent: None, "seeder")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let seed = seed_session
            .add_torrent(
                crate::AddTorrent::TorrentFileBytes(torrent_bytes.clone()),
                Some(AddTorrentOptions {
                    overwrite: true,
                    output_folder: Some(dir.path().to_str().unwrap().to_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        timeout(Duration::from_secs(30), async {
            while !seed.live().is_some_and(|l| l.is_finished()) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("seeder did not go live");
        let seed_addr = seed_session.listen_addr().unwrap();

        let (peer_addr, wire) = if mode.tcp_enabled() {
            let (a, w) = tap(seed_addr).await;
            (a, Some(w))
        } else {
            (seed_addr, None)
        };

        // The leecher.
        let root = tempfile::TempDir::with_prefix("rqbit_e2e_enc_client").unwrap();
        let leech_session = Session::new_with_opts(
            root.path().join("out"),
            SessionOptions {
                dht: None,
                listen: if mode.utp_enabled() {
                    Some(ListenerOptions {
                        mode: ListenerMode::UtpOnly,
                        listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                        ..Default::default()
                    })
                } else {
                    None
                },
                connect: Some(ConnectionOptions {
                    enable_tcp: mode.tcp_enabled(),
                    maglev_encryption: leecher,
                    ..Default::default()
                }),
                disable_local_service_discovery: true,
                root_span: Some(error_span!(parent: None, "leecher")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let leech = leech_session
            .add_torrent(
                crate::AddTorrent::TorrentFileBytes(torrent_bytes),
                Some(AddTorrentOptions {
                    initial_peers: Some(vec![peer_addr]),
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();

        let leech_diag = || leech.live().map(|l| l.maglev_connect_diag()).unwrap_or_default();

        if expect == Expect::NoPeer {
            // Watched for at least 15 s and until the leecher's retry was refused too (its
            // backoff varies, so up to 40 s): no byte of the torrent may arrive at any point.
            let refusals = || {
                if leecher == Require {
                    let d = leech_diag();
                    d.v4.encryption_refused + d.v6.encryption_refused
                } else {
                    seed_session.maglev_incoming_diag().plain_refused
                }
            };
            let started = tokio::time::Instant::now();
            let mut first_refusal = None;
            while started.elapsed() < Duration::from_secs(15)
                || (refusals() < 2 && started.elapsed() < Duration::from_secs(40))
            {
                assert_eq!(leech.stats().progress_bytes, 0, "a refused peer sent data");
                if first_refusal.is_none() && refusals() > 0 {
                    first_refusal = Some(started.elapsed());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(leech.stats().progress_bytes, 0, "a refused peer sent data");
            assert!(first_refusal.is_some(), "no refusal was recorded");
            assert!(refusals() >= 2, "the retry was not refused too: {}", refusals());
            assert_eq!(leech_diag().encrypted, 0);
        } else {
            timeout(Duration::from_secs(60), leech.wait_until_completed())
                .await
                .expect("download timed out")
                .unwrap();
            let d = leech_diag();
            let incoming = seed_session.maglev_incoming_diag();
            match expect {
                Expect::Encrypted => {
                    assert!(d.encrypted >= 1, "{d:?}");
                    assert_eq!(d.plain_fallbacks, 0, "{d:?}");
                    assert!(incoming.encrypted >= 1, "{incoming:?}");
                }
                Expect::Plain => {
                    assert_eq!(d.encrypted, 0, "{d:?}");
                    assert_eq!(d.plain_fallbacks, 0, "{d:?}");
                    assert_eq!(incoming.encrypted, 0, "{incoming:?}");
                }
                Expect::PlainAfterRedial => {
                    assert_eq!(d.encrypted, 0, "{d:?}");
                    assert_eq!(d.plain_fallbacks, 1, "{d:?}");
                    assert_eq!(incoming.encrypted, 0, "{incoming:?}");
                    // The memory: the next connect to this address goes plain first.
                    assert_eq!(
                        leech_session.connector.maglev_mse().remembered(peer_addr),
                        Some(Remembered::PlainWorked)
                    );
                }
                Expect::NoPeer => unreachable!(),
            }
        }

        if let Some(wire) = wire {
            let wire = wire.lock();
            let plain_on_wire = contains(&wire, PLAIN_MARKER);
            match expect {
                Expect::Encrypted => assert!(!plain_on_wire, "a plain handshake crossed the wire"),
                Expect::Plain | Expect::PlainAfterRedial => assert!(plain_on_wire),
                // Under Require the leecher never sends one; under Disable it does and is refused.
                Expect::NoPeer => assert_eq!(plain_on_wire, leecher == Disable),
            }
        }

        leech_session.stop().await;
        seed_session.stop().await;
    }

    macro_rules! pair {
        ($name:ident, $mode:ident, $leecher:ident, $seeder:ident, $expect:ident) => {
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() {
                run(ListenerMode::$mode, $leecher, $seeder, Expect::$expect).await
            }
        };
    }

    pair!(tcp_prefer_prefer, TcpOnly, Prefer, Prefer, Encrypted);
    pair!(tcp_prefer_require, TcpOnly, Prefer, Require, Encrypted);
    pair!(tcp_prefer_disable, TcpOnly, Prefer, Disable, PlainAfterRedial);
    pair!(tcp_require_prefer, TcpOnly, Require, Prefer, Encrypted);
    pair!(tcp_require_require, TcpOnly, Require, Require, Encrypted);
    pair!(tcp_require_disable, TcpOnly, Require, Disable, NoPeer);
    pair!(tcp_disable_prefer, TcpOnly, Disable, Prefer, Plain);
    pair!(tcp_disable_require, TcpOnly, Disable, Require, NoPeer);
    pair!(tcp_disable_disable, TcpOnly, Disable, Disable, Plain);
    pair!(utp_prefer_prefer, UtpOnly, Prefer, Prefer, Encrypted);
    pair!(utp_require_require, UtpOnly, Require, Require, Encrypted);
}
