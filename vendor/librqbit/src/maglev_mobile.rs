//! Extra outgoing peers over the phone's mobile data, next to the Wi-Fi ones ("Boost").
//!
//! The app hands the session a [`MobileLine`]. While it gives a proxy URL, a torrent that is downloading and not
//! private may dial a few extra peers through that SOCKS5 proxy, whose own sockets leave on mobile data. The proxy is
//! the app's relay on 127.0.0.1, reached with librqbit's own SOCKS5 client (`SocksProxyConfig`), so Wi-Fi and mobile
//! data add up for a downloading torrent. Everything
//! about mobile data itself (which network, the cancel when it must stop, the data limit) stays on the app's side of
//! the proxy; this side only decides which peers go there and makes sure they are only ever downloaded from:
//!
//! - **Extra, never instead.** A torrent sends a peer to mobile data only when its Wi-Fi slots (peer limit and
//!   half-open cap) have no room right now, so Wi-Fi never ends up with fewer peers. Mobile peers have their own
//!   slots: a quarter of the peer limit, 1 to 8 per torrent, and at most [`SESSION_MAX`] across the session.
//! - **Download only.** A mobile peer is never unchoked, its piece and metadata requests are dropped, and it is not
//!   sent PEX. A peer that connects in over mobile data is refused at accept.
//! - **Seeds first.** A mobile peer that is not a seed and keeps us choked for [`CHOKED_DROP`] is dropped, so its slot
//!   goes to the next address; a peer that does not upload to us gives nothing back on a line that never uploads.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use std::sync::RwLock;

/// The most mobile peers across every torrent of the session.
pub const SESSION_MAX: usize = 20;
/// A mobile peer that is not a seed and keeps us choked this long is dropped.
pub const CHOKED_DROP: Duration = Duration::from_secs(60);
/// How often a mobile peer checks whether it should still be there.
pub(crate) const WATCH_EVERY: Duration = Duration::from_secs(5);

/// The app's side of mobile data.
pub trait MobileLine: Send + Sync {
    /// The SOCKS5 URL (`socks5h://user:pass@127.0.0.1:port`) whose connections leave on mobile data, or `None` while
    /// mobile data may not be used (Boost off, no mobile network, the limit reached).
    fn proxy_url(&self) -> Option<String>;

    /// True when a TCP connection that was just accepted arrived over mobile data. Such a peer is refused: nothing is
    /// ever uploaded over mobile data.
    fn incoming_on_mobile(&self, stream: &tokio::net::TcpStream) -> bool;

    /// Whether a peer at this address may be dialled over mobile data. The app's proxy refuses the phone and local
    /// networks, so by default those stay on Wi-Fi.
    fn reaches(&self, addr: &SocketAddr) -> bool {
        public(addr)
    }
}

static LINE: RwLock<Option<Arc<dyn MobileLine>>> = RwLock::new(None);
static SESSION_LIVE: AtomicUsize = AtomicUsize::new(0);

/// Installs (or with `None`, removes) the app's mobile line for every session in the process.
pub fn set_mobile_line(line: Option<Arc<dyn MobileLine>>) {
    *LINE.write().unwrap_or_else(|e| e.into_inner()) = line;
}

pub(crate) fn line() -> Option<Arc<dyn MobileLine>> {
    LINE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The proxy URL to dial a mobile peer through now, if any.
pub(crate) fn proxy_url() -> Option<String> {
    line().and_then(|l| l.proxy_url())
}

/// True when an accepted connection must be refused because it came in over mobile data.
pub(crate) fn refuse_incoming(stream: &tokio::net::TcpStream) -> bool {
    line().is_some_and(|l| l.incoming_on_mobile(stream))
}

/// Mobile slots for one torrent: a quarter of its peer limit, 1 to 8.
pub fn slots_for(peer_limit: usize) -> usize {
    (peer_limit / 4).clamp(1, 8)
}

/// Mobile peers alive (connecting or connected) across the session.
pub fn session_live() -> usize {
    SESSION_LIVE.load(Ordering::SeqCst)
}

/// One mobile peer's place in the session budget; given back on drop.
pub(crate) struct SessionSlot(());

impl SessionSlot {
    pub(crate) fn try_take() -> Option<Self> {
        if SESSION_LIVE.fetch_add(1, Ordering::SeqCst) < SESSION_MAX {
            Some(SessionSlot(()))
        } else {
            SESSION_LIVE.fetch_sub(1, Ordering::SeqCst);
            None
        }
    }
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        SESSION_LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Mobile data reaches public addresses only.
pub fn public(addr: &SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(v) => {
            !(v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || (v.octets()[0] == 100 && (v.octets()[1] & 0xC0) == 64))
        }
        std::net::IpAddr::V6(v) => {
            !(v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || v.is_unique_local()
                || v.is_unicast_link_local())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_a_quarter_from_one_to_eight() {
        assert_eq!(slots_for(0), 1);
        assert_eq!(slots_for(3), 1);
        assert_eq!(slots_for(20), 5);
        assert_eq!(slots_for(60), 8);
        assert_eq!(slots_for(128), 8);
    }

    #[test]
    fn local_addresses_never_go_to_mobile_data() {
        assert!(!public(&"192.168.1.5:6881".parse().unwrap()));
        assert!(!public(&"100.70.1.1:6881".parse().unwrap()));
        assert!(!public(&"[fe80::1]:6881".parse().unwrap()));
        assert!(public(&"8.8.8.8:6881".parse().unwrap()));
    }
}
