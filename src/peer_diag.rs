//! One logcat line per torrent that cannot get data, about every 30 seconds, saying why.
//!
//! A torrent can sit at "Connecting to peers" because every address is behind a NAT (connects time out), because
//! its peers insist on encryption (the socket connects, then the handshake fails), or because its peers only answer
//! over uTP. The counters come from the vendored librqbit (`vendor/librqbit/src/maglev_diag.rs`); this module decides
//! when to log and writes the line. Info level, so release builds forward it (`android_log.rs`). No addresses and
//! no torrent names: the torrent is the first 8 characters of its info hash.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use librqbit::maglev_diag::{ConnectDiag, FamilyDiag, IncomingDiag};

/// How often one torrent's line repeats while it stays stuck.
pub const DIAG_EVERY: Duration = Duration::from_secs(30);

/// When each stuck torrent was last logged (or first seen stuck).
#[derive(Default)]
pub struct PeerDiagLog {
    last: HashMap<String, Instant>,
}

impl PeerDiagLog {
    /// The ids, out of `stuck`, whose line is due now. A torrent's first line comes `DIAG_EVERY` after it was
    /// first seen stuck, so a torrent that starts within half a minute logs nothing. Torrents no longer stuck are
    /// forgotten, so a later stall starts its own count.
    pub fn due(&mut self, now: Instant, stuck: &[String]) -> Vec<String> {
        self.last.retain(|id, _| stuck.contains(id));
        let mut out = Vec::new();
        for id in stuck {
            match self.last.get(id) {
                None => {
                    self.last.insert(id.clone(), now);
                }
                Some(t) if now.duration_since(*t) >= DIAG_EVERY => {
                    self.last.insert(id.clone(), now);
                    out.push(id.clone());
                }
                Some(_) => {}
            }
        }
        out
    }
}

/// The torrent's short id for logs.
pub fn short_id(info_hash_hex: &str) -> &str {
    info_hash_hex.get(..8).unwrap_or(info_hash_hex)
}

fn failed(f: &FamilyDiag) -> u64 {
    f.timeouts
        + f.refused
        + f.unreachable
        + f.connect_other
        + f.handshake_garbage
        + f.handshake_disconnect
        + f.handshake_timeout
        + f.handshake_other
        + f.encryption_refused
}

/// A one-word reading of the counters, so the line can be read at a glance. The numbers stay the evidence.
/// - `none_tried`: peers are known but no connect was made yet.
/// - `handshake_fails`: sockets connect but no handshake completes (with encryption Off, peers that want it look
///   like this; with it on, those peers get an encrypted handshake instead).
/// - `encryption_refused`: most attempts ended because encryption is set to Always and the peer can't do it.
/// - `utp_only`: only uTP connects get through.
/// - `unreachable`: nearly every connect times out or has no route (NAT, firewall, or no IPv6).
/// - `connected`: handshakes work; the peers are there but send nothing.
/// - `mixed`: none of the above stands out.
pub fn hint(d: &ConnectDiag) -> &'static str {
    let attempts = d.v4.attempts + d.v6.attempts;
    let tcp = d.v4.connected_tcp + d.v6.connected_tcp;
    let utp = d.v4.connected_utp + d.v6.connected_utp;
    let sockets = tcp + utp + d.v4.connected_other + d.v6.connected_other;
    let handshakes = d.v4.handshakes + d.v6.handshakes;
    let ended = failed(&d.v4) + failed(&d.v6);
    let no_route = d.v4.timeouts + d.v6.timeouts + d.v4.unreachable + d.v6.unreachable;
    let hs_fail = d.v4.handshake_garbage
        + d.v6.handshake_garbage
        + d.v4.handshake_disconnect
        + d.v6.handshake_disconnect
        + d.v4.handshake_timeout
        + d.v6.handshake_timeout;
    if attempts == 0 {
        return if d.seen > 0 { "none_tried" } else { "mixed" };
    }
    if d.live > 0 || handshakes > 0 {
        return if tcp == 0 && utp > 0 { "utp_only" } else { "connected" };
    }
    // Only possible under "Always": that setting is what leaves the torrent without peers.
    let enc_refused = d.v4.encryption_refused + d.v6.encryption_refused;
    if enc_refused > 0 && enc_refused * 2 > ended {
        return "encryption_refused";
    }
    if sockets > 0 && hs_fail * 2 >= sockets {
        return "handshake_fails";
    }
    if ended > 0 && no_route * 10 >= ended * 8 {
        return "unreachable";
    }
    "mixed"
}

fn family(out: &mut String, name: &str, f: &FamilyDiag) {
    let _ = write!(
        out,
        " {name}[try={} tcp_ok={} utp_ok={} hs_ok={} timeout={} refused={} unreach={} conn_err={} \
         hs_garbage={} hs_closed={} hs_timeout={} hs_other={} enc_refused={} dropped_later={}]",
        f.attempts,
        f.connected_tcp,
        f.connected_utp,
        f.handshakes,
        f.timeouts,
        f.refused,
        f.unreachable,
        f.connect_other,
        f.handshake_garbage,
        f.handshake_disconnect,
        f.handshake_timeout,
        f.handshake_other,
        f.encryption_refused,
        f.after_handshake,
    );
}

/// The whole line. `incoming` is session-wide (an incoming peer is matched to a torrent only after its handshake).
pub fn format_line(id: &str, d: &ConnectDiag, incoming: &IncomingDiag) -> String {
    let mut out = format!(
        "peer reach t={} hint={} live={} seen={} seen_v6={} never_tried={} queued={} connecting={} dead={}",
        short_id(id),
        hint(d),
        d.live,
        d.seen,
        d.seen_v6,
        d.never_tried,
        d.queued,
        d.connecting,
        d.dead,
    );
    family(&mut out, "v4", &d.v4);
    family(&mut out, "v6", &d.v6);
    let _ = write!(out, " enc[ok={} plain_fallback={}]", d.encrypted, d.plain_fallbacks);
    let _ = write!(
        out,
        " in[tcp={} utp={} hs_ok={} hs_garbage={} hs_err={} enc_ok={} plain_refused={} shed={}]",
        incoming.tcp,
        incoming.utp,
        incoming.ok,
        incoming.garbage,
        incoming.other_errors,
        incoming.encrypted,
        incoming.plain_refused,
        incoming.shed
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use librqbit::maglev_diag::{classify, half_open_limit, Outcome};
    use librqbit::Error;
    use std::io;

    fn io(errno: i32) -> io::Error {
        io::Error::from_raw_os_error(errno)
    }

    #[test]
    fn a_stuck_torrent_logs_every_30_s_and_restarts_after_it_recovers() {
        let mut log = PeerDiagLog::default();
        let t0 = Instant::now();
        let ids = vec!["abc".to_string()];
        assert!(log.due(t0, &ids).is_empty(), "first sight only starts the clock");
        assert!(log.due(t0 + Duration::from_secs(29), &ids).is_empty());
        assert_eq!(log.due(t0 + Duration::from_secs(30), &ids), ids);
        assert!(log.due(t0 + Duration::from_secs(45), &ids).is_empty());
        assert_eq!(log.due(t0 + Duration::from_secs(60), &ids), ids);
        // Recovered, then stuck again: a fresh 30 s.
        assert!(log.due(t0 + Duration::from_secs(61), &[]).is_empty());
        assert!(log.due(t0 + Duration::from_secs(62), &ids).is_empty());
        assert_eq!(log.due(t0 + Duration::from_secs(92), &ids), ids);
    }

    #[test]
    fn connect_failures_are_sorted_by_cause() {
        use librqbit_dualstack_sockets::Error as TcpErr;
        use librqbit_utp::Error as UtpErr;
        assert_eq!(classify(&Error::Timeout("connecting"), false), Outcome::ConnectTimeout);
        assert_eq!(classify(&Error::TcpConnect(TcpErr::Connect(io(111))), false), Outcome::Refused);
        assert_eq!(classify(&Error::TcpConnect(TcpErr::Connect(io(101))), false), Outcome::Unreachable);
        assert_eq!(classify(&Error::TcpConnect(TcpErr::Connect(io(113))), false), Outcome::Unreachable);
        assert_eq!(classify(&Error::UtpConnect(UtpErr::ErrorSendingSyn(io(101))), false), Outcome::Unreachable);
        // TCP reset and uTP gave up: the host is there, the port is closed.
        let both = Error::Connect { tcp: TcpErr::Connect(io(111)), utp: UtpErr::TaskCancelled };
        assert_eq!(classify(&both, false), Outcome::Refused);
        // TCP says nothing useful: uTP's reason counts.
        let both = Error::Connect { tcp: TcpErr::AsSocket, utp: UtpErr::ErrorSendingSyn(io(101)) };
        assert_eq!(classify(&both, false), Outcome::Unreachable);
    }

    #[test]
    fn handshake_failures_are_sorted_by_cause() {
        assert_eq!(classify(&Error::PeerDisconnectedReadingHandshake, false), Outcome::HandshakeDisconnect);
        assert_eq!(classify(&Error::ReadHandshake(io(104)), false), Outcome::HandshakeDisconnect);
        assert_eq!(classify(&Error::Timeout("reading"), false), Outcome::HandshakeTimeout);
        assert_eq!(classify(&Error::WrongInfoHash, false), Outcome::HandshakeOther);
        assert_eq!(classify(&Error::PeerDisconnected, true), Outcome::AfterHandshake);
        assert_eq!(classify(&Error::Timeout("connecting"), true), Outcome::AfterHandshake);
    }

    /// The vendored librqbit saves completed pieces every few seconds (`bitv_flush_due`), so a killed process (an app
    /// update) loses at most that much, not up to 16 MiB.
    #[test]
    fn bitfield_is_saved_by_size_or_every_few_seconds() {
        use librqbit::maglev_diag::{bitv_flush_due, FLUSH_BITV_EVERY, FLUSH_BITV_EVERY_BYTES};
        use std::time::Duration;
        assert!(!bitv_flush_due(0, Duration::from_secs(3600)), "nothing new, nothing to save");
        assert!(!bitv_flush_due(1, FLUSH_BITV_EVERY - Duration::from_millis(1)));
        assert!(bitv_flush_due(1, FLUSH_BITV_EVERY), "a slow download still saves every few seconds");
        assert!(bitv_flush_due(FLUSH_BITV_EVERY_BYTES, Duration::ZERO), "a fast one saves by size as before");
        assert!(FLUSH_BITV_EVERY <= Duration::from_secs(10));
    }

    #[test]
    fn half_open_is_two_thirds_of_the_peer_limit_and_never_zero() {
        assert_eq!(half_open_limit(60), 40);
        assert_eq!(half_open_limit(40), 26);
        assert_eq!(half_open_limit(1), 1);
        assert_eq!(half_open_limit(0), 1);
    }

    fn fam(f: impl FnOnce(&mut FamilyDiag)) -> FamilyDiag {
        let mut d = FamilyDiag::default();
        f(&mut d);
        d
    }

    #[test]
    fn hint_names_the_cause() {
        let base = ConnectDiag { seen: 3563, ..Default::default() };
        assert_eq!(hint(&base), "none_tried");
        let unreachable = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 400;
                f.timeouts = 350;
                f.refused = 10;
            }),
            v6: fam(|f| {
                f.attempts = 40;
                f.unreachable = 40;
            }),
            ..base
        };
        assert_eq!(hint(&unreachable), "unreachable");
        let encrypted = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 100;
                f.connected_tcp = 30;
                f.handshake_disconnect = 25;
                f.timeouts = 70;
            }),
            ..base
        };
        assert_eq!(hint(&encrypted), "handshake_fails");
        let utp = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 100;
                f.connected_utp = 4;
                f.handshakes = 4;
            }),
            live: 4,
            ..base
        };
        assert_eq!(hint(&utp), "utp_only");
        // Under "Always", peers that can't encrypt end as refusals; when they are most of the
        // failures, that is the reason the torrent is stuck.
        let always = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 50;
                f.connected_tcp = 30;
                f.encryption_refused = 30;
                f.timeouts = 20;
            }),
            ..base
        };
        assert_eq!(hint(&always), "encryption_refused");
        // A few refusals among many unreachable addresses do not name encryption.
        let few = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 100;
                f.connected_tcp = 5;
                f.encryption_refused = 5;
                f.timeouts = 95;
            }),
            ..base
        };
        assert_eq!(hint(&few), "unreachable");
        // Refusals count as failures: 8 timeouts out of 11 endings is not "nearly every connect".
        let counted = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 11;
                f.connected_tcp = 3;
                f.encryption_refused = 3;
                f.timeouts = 8;
            }),
            ..base
        };
        assert_eq!(hint(&counted), "mixed");
        // Once a handshake works the torrent has peers, whatever was refused.
        let some_encrypted = ConnectDiag {
            v4: fam(|f| {
                f.attempts = 50;
                f.connected_tcp = 31;
                f.handshakes = 1;
                f.encryption_refused = 30;
            }),
            ..base
        };
        assert_eq!(hint(&some_encrypted), "connected");
    }

    #[test]
    fn the_line_has_counts_but_no_address_or_name() {
        let d = ConnectDiag {
            v6: fam(|f| f.unreachable = 7),
            seen: 12,
            ..Default::default()
        };
        let line = format_line("0123456789abcdef0123456789abcdef01234567", &d, &IncomingDiag::default());
        assert!(line.starts_with("peer reach t=01234567 "), "{line}");
        assert!(line.contains(" v6[try=0 ") && line.contains(" unreach=7 "), "{line}");
        assert!(line.contains(" enc_refused=0 ") && line.contains(" enc[ok=0 plain_fallback=0]"), "{line}");
        assert!(line.contains(" plain_refused=0 shed=0]"), "{line}");
        assert!(!line.contains("89abcdef"), "only the short id: {line}");
        assert!(!line.contains('.') && !line.contains("::"), "no addresses: {line}");
    }
}
