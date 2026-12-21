//! Boost: some parts of a link or video download come over mobile data while Wi-Fi carries the rest.
//!
//! Kotlin holds the request for mobile data and hands its network handle here (`set_network`); 0 means none. This
//! module owns everything Rust does with that handle:
//!
//! - **The registry.** Every mobile connection registers under the registry lock in the same step that reads the
//!   handle, before it connects. Turning the handle off cancels every registered connection, including one still
//!   connecting. Registering only once a socket is open would let a connect in flight slip past a VPN coming up,
//!   and only forgetting the handle would leave open sockets running around the VPN.
//! - **The count.** Bytes on mobile data are spent from a lease. The lease is written to `boost.json` (fsync, then
//!   rename) before any task may spend it, so Android closing Maglev between spending and writing can never let a
//!   restart pass the limit; at worst one unspent lease is counted as used.
//! - **The relay.** reqwest builds its own sockets and its connector hook only wraps the finished connection, so the
//!   mobile client reaches mobile data through a SOCKS5 relay on 127.0.0.1 whose outgoing sockets are made here.
//!   It takes a random user name and password per run, so no other app on the phone can use Maglev's mobile line.
//!
//! Which downloads may use it (`skip_host`) also lives here; how parts are shared between the networks lives in the
//! download driver.

use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// Units written down as used before tasks may spend them. One lease is the most a restart can count too much.
pub const LEASE_BYTES: u64 = 16 * 1024 * 1024;
/// Carriers count packet headers too; payload plus 3% is close to what the bill shows.
const OVERHEAD_PCT: u64 = 3;
/// Socket binds that fail in a row before the handle is dropped (a VPN that forbids bypass, a network gone).
const BIND_FAILS_MAX: u32 = 3;
/// Mobile connects that fail in a row with no mobile byte between them before the status says mobile data isn't
/// reaching the server.
const FAILING_AFTER: u32 = 3;
/// Once it is failing, nothing new starts on mobile data this often, so a dead line is asked gently.
const FAILING_PAUSE: Duration = Duration::from_secs(30);
const COUNT_FILE: &str = "boost.json";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PIPE_BUF: usize = 32 * 1024;

// ---- cancel ----------------------------------------------------------------------------------------------------

/// A one-way stop signal. A task waiting on it ends at its next await and drops its socket.
#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        loop {
            let n = self.notify.notified();
            tokio::pin!(n);
            // Registered before the flag is read, so a cancel between the two is not missed.
            n.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            n.await;
        }
    }
}

// ---- registry ----------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Registry {
    handle: u64,
    next: u64,
    live: HashMap<u64, Arc<Cancel>>,
    bind_fails: u32,
    /// Rust dropped the handle itself after failed binds; Kotlin waits for Android to report the network again.
    bind_failed: bool,
}

/// The OS error of the last socket bind to the mobile network that failed, 0 for none, so a phone log says why.
static LAST_BIND_ERRNO: AtomicI32 = AtomicI32::new(0);

/// Mobile connects for link and video downloads that failed since the last byte came back over mobile data (or the
/// last change of handle).
static CONNECT_FAILS: AtomicU32 = AtomicU32::new(0);
/// One bit per `FailKind` already logged in this run of failures, so a dead line writes one line per kind and not one
/// per retry.
static FAIL_LOGGED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
enum FailKind {
    Timeout,
    Refused,
    Dns,
    Other,
    /// The name gave nothing a mobile connection may use (no answer, or only local addresses). Logged, never counted:
    /// it says nothing about the line.
    NoAddress,
}

impl FailKind {
    fn word(self) -> &'static str {
        match self {
            FailKind::Timeout => "timed out",
            FailKind::Refused => "refused",
            FailKind::Dns => "name lookup",
            FailKind::Other => "other",
            FailKind::NoAddress => "no usable address",
        }
    }

    fn of(e: &io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::TimedOut => FailKind::Timeout,
            io::ErrorKind::ConnectionRefused => FailKind::Refused,
            _ => FailKind::Other,
        }
    }
}

/// Counts a mobile connect that failed on the network `handle`. Binding failures count here too; `bind_result` has
/// its own line for them. False, and nothing counted, when the handle changed while it was connecting: the failure
/// belongs to a network that is gone, and `set_network` already started the new one at 0.
fn count_connect_failure(handle: u64) -> bool {
    let r = REG.lock();
    if r.handle != handle {
        return false;
    }
    // Under the registry lock, so a `set_network` can't reset the count between the check and the add.
    CONNECT_FAILS.fetch_add(1, Ordering::Relaxed);
    true
}

/// Logs a failed mobile connect the first time its kind shows up in a run of failures. Only the kind and the OS error
/// are written, never the address: the same privacy as the other boost lines.
fn log_connect_failure(kind: FailKind, e: &io::Error) {
    let bit = 1u32 << (kind as u32);
    if FAIL_LOGGED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::info!("boost: mobile connect failed ({}): {e}", kind.word());
    }
}

/// Counts and logs a failed mobile connect on the network `handle`.
fn note_connect_failure(handle: u64, kind: FailKind, e: &io::Error) {
    if count_connect_failure(handle) {
        log_connect_failure(kind, e);
    }
}

/// A byte came back over mobile data, so the line works: the run of failures ends and the next one is logged afresh.
/// Only bytes that come back count: a carrier that drops everything after the handshake still takes the bytes sent.
fn connect_works() {
    if CONNECT_FAILS.load(Ordering::Relaxed) != 0 {
        CONNECT_FAILS.store(0, Ordering::Relaxed);
        FAIL_LOGGED.store(0, Ordering::Relaxed);
    }
}

/// True after several mobile connects failed in a row with no mobile byte between them.
pub fn mobile_failing() -> bool {
    CONNECT_FAILS.load(Ordering::Relaxed) >= FAILING_AFTER
}

/// How long nothing new starts on mobile data after a mobile connection broke: `normal`, or longer while mobile data
/// is failing.
pub fn lost_pause(normal: Duration) -> Duration {
    if mobile_failing() {
        FAILING_PAUSE.max(normal)
    } else {
        normal
    }
}

static REG: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

/// Kotlin's word on the mobile network: its handle, or 0 for none. Any change cancels every registered mobile
/// connection before this returns, those still connecting included.
pub fn set_network(handle: u64) {
    let mut r = REG.lock();
    let changed = r.handle != handle;
    if handle == 0 || changed {
        for c in r.live.values() {
            c.cancel();
        }
    }
    r.handle = handle;
    r.bind_fails = 0;
    r.bind_failed = false;
    // A new network, or none, is a new chance: what failed on the old one says nothing about it.
    if handle == 0 || changed {
        CONNECT_FAILS.store(0, Ordering::Relaxed);
        FAIL_LOGGED.store(0, Ordering::Relaxed);
    }
}

/// True while a handle is set: new mobile connections may start.
pub fn network_on() -> bool {
    REG.lock().handle != 0
}

/// The mobile network's handle, 0 for none (torrents use it to tell a peer that came in over mobile data).
pub fn current_handle() -> u64 {
    REG.lock().handle
}

/// A registered mobile connection. Dropping it takes it off the registry.
pub struct Ticket {
    id: u64,
    handle: u64,
    pub cancel: Arc<Cancel>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        REG.lock().live.remove(&self.id);
    }
}

/// Reads the handle and registers in one step under the registry lock; refuses when there is no handle or the
/// limit is used up. Only after this may a socket be made.
pub fn register() -> Option<Ticket> {
    let mut r = REG.lock();
    if r.handle == 0 || cap_hit() {
        return None;
    }
    r.next += 1;
    let id = r.next;
    let cancel = Arc::new(Cancel::default());
    r.live.insert(id, cancel.clone());
    Some(Ticket { id, handle: r.handle, cancel })
}

fn bind_result(handle: u64, ok: bool) {
    let mut r = REG.lock();
    if r.handle != handle {
        return;
    }
    if ok {
        r.bind_fails = 0;
        return;
    }
    r.bind_fails += 1;
    if r.bind_fails >= BIND_FAILS_MAX {
        for c in r.live.values() {
            c.cancel();
        }
        r.handle = 0;
        r.bind_failed = true;
        tracing::info!("boost: mobile network dropped after failed socket binds");
    }
}

pub fn live_connections() -> usize {
    REG.lock().live.len()
}

// ---- the mobile network, by handle ---------------------------------------------------------------------------------

#[cfg(target_os = "android")]
mod net {
    use std::ffi::CString;
    use std::io;
    use std::net::{IpAddr, SocketAddr};
    use std::os::raw::{c_char, c_int};

    #[link(name = "android")]
    extern "C" {
        fn android_setsocknetwork(network: u64, fd: c_int) -> c_int;
        fn android_getaddrinfofornetwork(
            network: u64,
            node: *const c_char,
            service: *const c_char,
            hints: *const libc::addrinfo,
            res: *mut *mut libc::addrinfo,
        ) -> c_int;
    }

    /// Marks the socket for the network, so Android routes it there whatever the default network is.
    pub fn bind(handle: u64, fd: c_int) -> io::Result<()> {
        // SAFETY: fd is an open socket owned by the caller; the call only sets its network mark.
        if unsafe { android_setsocknetwork(handle, fd) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Looks the name up on the mobile network itself, so DNS goes the same way as the bytes.
    pub fn resolve(handle: u64, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let node = CString::new(host).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad host"))?;
        // SAFETY: zeroed addrinfo is a valid "no hints" value; only the socket type is set.
        let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
        hints.ai_socktype = libc::SOCK_STREAM;
        let mut res: *mut libc::addrinfo = std::ptr::null_mut();
        // SAFETY: node and hints outlive the call; res is freed below with freeaddrinfo.
        let rc = unsafe { android_getaddrinfofornetwork(handle, node.as_ptr(), std::ptr::null(), &hints, &mut res) };
        if rc != 0 || res.is_null() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("lookup failed ({rc})")));
        }
        let mut out = Vec::new();
        let mut cur = res;
        while !cur.is_null() {
            // SAFETY: cur walks the list getaddrinfo returned; each ai_addr matches its ai_family.
            unsafe {
                let ai = &*cur;
                if !ai.ai_addr.is_null() {
                    match ai.ai_family {
                        libc::AF_INET => {
                            let a = &*(ai.ai_addr as *const libc::sockaddr_in);
                            let ip = std::net::Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr));
                            out.push(SocketAddr::new(IpAddr::V4(ip), port));
                        }
                        libc::AF_INET6 => {
                            let a = &*(ai.ai_addr as *const libc::sockaddr_in6);
                            let ip = std::net::Ipv6Addr::from(a.sin6_addr.s6_addr);
                            out.push(SocketAddr::new(IpAddr::V6(ip), port));
                        }
                        _ => {}
                    }
                }
                cur = ai.ai_next;
            }
        }
        // SAFETY: res came from getaddrinfo and is freed once.
        unsafe { libc::freeaddrinfo(res) };
        Ok(out)
    }
}

/// Off Android there is no mobile network to pick; the handle is only a token, so tests can drive the registry.
#[cfg(not(target_os = "android"))]
mod net {
    use std::io;
    use std::net::{SocketAddr, ToSocketAddrs};

    pub fn bind(_handle: u64, _fd: i32) -> io::Result<()> {
        Ok(())
    }

    pub fn resolve(_handle: u64, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        Ok((host, port).to_socket_addrs()?.collect())
    }
}

/// Mobile data reaches the internet only: a name that resolves onto the phone or a local network is refused, so the
/// relay can't be used to reach the LAN either. Tests run their servers on localhost, so they skip the check here
/// and test `public_ip` itself.
fn public(ip: IpAddr) -> bool {
    cfg!(test) || public_ip(ip)
}

pub(crate) fn public_ip(ip: IpAddr) -> bool {
    !crate::http_dl::rules::is_non_public_ip(ip)
}

fn refused(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionRefused, msg.to_string())
}

/// Who a relay connection is for. Only link and video downloads count toward "mobile data isn't reaching the server":
/// torrent peers refuse and time out all the time on a line that works, so their failures say nothing about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayUse {
    Downloads,
    Peers,
}

/// Opens a TCP connection on mobile data: register first (refused without a handle), then resolve on the mobile
/// network, make the socket, mark it for the network and connect. A cancel at any await ends it. Failures count toward
/// "mobile data isn't reaching the server" only for `RelayUse::Downloads`.
pub async fn connect_on(host: &str, port: u16, usage: RelayUse) -> io::Result<(TcpStream, Ticket)> {
    let t = register().ok_or_else(|| refused("boost is off"))?;
    let counted = usage == RelayUse::Downloads;
    let handle = t.handle;
    let cancel = t.cancel.clone();
    let host_owned = host.to_string();
    let addrs = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => {
            let lookup = tokio::task::spawn_blocking(move || net::resolve(handle, &host_owned, port));
            let found = tokio::select! {
                _ = cancel.cancelled() => return Err(refused("boost stopped")),
                r = lookup => r.map_err(|_| refused("lookup stopped"))?,
            };
            match found {
                Ok(a) => a,
                Err(e) => {
                    if counted {
                        note_connect_failure(handle, FailKind::Dns, &e);
                    }
                    return Err(e);
                }
            }
        }
    };
    let mut last = refused("no address");
    let mut tried = false;
    for addr in addrs.into_iter().filter(|a| public(a.ip())).take(2) {
        let sock = if addr.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            if let Err(e) = net::bind(handle, sock.as_raw_fd()) {
                LAST_BIND_ERRNO.store(e.raw_os_error().unwrap_or(-1), Ordering::Relaxed);
                tracing::info!("boost: socket bind to the mobile network failed: {e}");
                if counted {
                    count_connect_failure(handle);
                }
                bind_result(handle, false);
                return Err(e);
            }
        }
        bind_result(handle, true);
        tried = true;
        // Tests tell a relay connection from any other at the far end by its port, so it is noted before connecting.
        #[cfg(test)]
        if addr.is_ipv4() && sock.bind(SocketAddr::from(([127, 0, 0, 1], 0))).is_ok() {
            if let Ok(a) = sock.local_addr() {
                RELAY_PORTS.lock().insert(a.port());
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(refused("boost stopped")),
            r = tokio::time::timeout(CONNECT_TIMEOUT, sock.connect(addr)) => match r {
                Ok(Ok(s)) => {
                    let _ = s.set_nodelay(true);
                    return Ok((s, t));
                }
                Ok(Err(e)) => {
                    if counted {
                        note_connect_failure(handle, FailKind::of(&e), &e);
                    }
                    last = e;
                }
                Err(_) => {
                    last = io::Error::new(io::ErrorKind::TimedOut, "connect timed out");
                    if counted {
                        note_connect_failure(handle, FailKind::Timeout, &last);
                    }
                }
            },
        }
    }
    if !tried && counted {
        // An address mobile data may not reach (an IP literal or a name on a local network) is the link's doing, not
        // the line's: logged under its own kind and never counted.
        log_connect_failure(FailKind::NoAddress, &last);
    }
    Err(last)
}

// ---- the count -------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Day,
    Month,
}

impl Period {
    fn word(self) -> &'static str {
        match self {
            Period::Day => "day",
            Period::Month => "month",
        }
    }
}

struct Count {
    dir: Option<PathBuf>,
    limit: u64,
    period: Period,
    month_start: u32,
    /// The period the count belongs to: `2026-12-05` for a day, `2026-12` for a month (the month that started on
    /// the chosen day).
    key: String,
    /// Counts of the other periods seen lately (the clock went back or forward): a period's count is never
    /// forgotten while it is in this small window, so moving the clock gives no extra data and a clock that
    /// jumped ahead for one write does not pin the count to a future day.
    others: BTreeMap<String, u64>,
    /// On disk: used plus the lease handed out.
    saved: u64,
    /// Written down, not spent yet.
    lease: u64,
    /// Really spent this period (shown while Maglev runs; after a restart it starts at what the disk says).
    used: u64,
    /// The last write failed: nothing more is handed out until a write works.
    broken: bool,
    /// Bumped whenever the count starts again from 0 (a new period, or Reset count), so a read granted before
    /// that cannot give its unread bytes back into the new count.
    epoch: u64,
}

static COUNT: LazyLock<Mutex<Count>> = LazyLock::new(|| {
    Mutex::new(Count {
        dir: None,
        limit: 1_000_000_000,
        period: Period::Day,
        month_start: 1,
        key: String::new(),
        others: BTreeMap::new(),
        saved: 0,
        lease: 0,
        used: 0,
        broken: false,
        epoch: 0,
    })
});

/// Payload bytes moved on mobile data since start, for the speed shown.
static MOBILE_BYTES: AtomicU64 = AtomicU64::new(0);
static SPEED: LazyLock<Mutex<(Instant, u64, u64)>> = LazyLock::new(|| Mutex::new((Instant::now(), 0, 0)));

/// Past periods kept besides the current one, and how far ahead (in days or months) a future period may be and
/// still be kept: anything further is a clock gone wrong and is forgotten once the clock is back.
const KEEP_PAST: usize = 14;
const KEEP_FUTURE_DAYS: i64 = 3;
const KEEP_FUTURE_MONTHS: i64 = 1;

/// Position of a period key on a line: days since 1970 for `2026-12-05`, months for `2026-12`.
fn key_ordinal(key: &str) -> Option<i64> {
    let mut p = key.split('-');
    let y: i64 = p.next()?.parse().ok()?;
    let m: i64 = p.next()?.parse().ok()?;
    if !(1..=12).contains(&m) {
        return None;
    }
    match p.next() {
        None => Some(y * 12 + m),
        Some(d) => {
            let d: i64 = d.parse().ok()?;
            if p.next().is_some() || !(1..=31).contains(&d) {
                return None;
            }
            let y2 = if m <= 2 { y - 1 } else { y };
            let era = y2.div_euclid(400);
            let yoe = y2.rem_euclid(400);
            let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
            let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
            Some(era * 146_097 + doe - 719_468)
        }
    }
}

#[cfg(test)]
static TEST_TODAY: Mutex<Option<(i32, u32, u32)>> = Mutex::new(None);

/// Local calendar date (year, month 1-12, day 1-31).
fn today() -> (i32, u32, u32) {
    #[cfg(test)]
    if let Some(d) = *TEST_TODAY.lock() {
        return d;
    }
    #[cfg(unix)]
    {
        // SAFETY: localtime_r fills the zeroed tm from a valid time_t.
        unsafe {
            let t = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            if !libc::localtime_r(&t, &mut tm).is_null() {
                return (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32);
            }
        }
    }
    let days = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
        / 86_400) as i64;
    civil_from_days(days)
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + if m <= 2 { 1 } else { 0 }) as i32;
    (y, m, d)
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// The period key for a date. A month restarts on `start` (1-31); a start past the month's end is its last day.
pub fn period_key(period: Period, start: u32, (y, m, d): (i32, u32, u32)) -> String {
    match period {
        Period::Day => format!("{y:04}-{m:02}-{d:02}"),
        Period::Month => {
            let first = start.clamp(1, 31).min(days_in_month(y, m));
            if d >= first {
                format!("{y:04}-{m:02}")
            } else if m == 1 {
                format!("{:04}-12", y - 1)
            } else {
                format!("{y:04}-{:02}", m - 1)
            }
        }
    }
}

#[derive(Deserialize)]
struct Saved {
    period: String,
    used: u64,
    /// Other periods' counts. Missing in files from before: those hold one period only.
    #[serde(default)]
    others: BTreeMap<String, u64>,
}

impl Count {
    fn write(&mut self, saved: u64) -> bool {
        let Some(dir) = self.dir.clone() else { return false };
        let ok = write_counts(&dir, &self.key, saved, &self.others).is_ok();
        self.broken = !ok;
        ok
    }

    /// Moves to the period the clock says. Each period keeps its own count: a period not seen yet starts at 0, one
    /// seen before gets its real count back (so setting the clock back gives no extra data, and a clock that was
    /// ahead for a moment leaves today's count as it was). A change between day and month keeps the count: a
    /// setting change never hands out a fresh limit by itself.
    fn roll(&mut self) {
        self.move_to_today(false);
    }

    /// `keep`: the move comes from a setting change (the reset day), not from the clock, so the count goes with it.
    fn move_to_today(&mut self, keep: bool) {
        let key = period_key(self.period, self.month_start, today());
        if key == self.key {
            return;
        }
        if self.key.is_empty() || key.len() != self.key.len() {
            self.others.clear();
            self.key = key;
        } else {
            let old = std::mem::replace(&mut self.key, key);
            self.others.insert(old, self.saved);
            let known = self.others.remove(&self.key).unwrap_or(0);
            self.saved = if keep { self.saved.max(known) } else { known };
            self.lease = 0;
            self.used = self.saved;
            self.epoch += 1;
            self.prune();
        }
        let s = self.saved;
        self.write(s);
    }

    /// Keeps the other periods' counts bounded: the newest few past ones, and future ones only when close to the
    /// current period.
    fn prune(&mut self) {
        let Some(now) = key_ordinal(&self.key) else {
            self.others.clear();
            return;
        };
        let slack = if self.key.len() == 7 { KEEP_FUTURE_MONTHS } else { KEEP_FUTURE_DAYS };
        let current = self.key.clone();
        self.others.retain(|k, _| k.len() == current.len() && key_ordinal(k).is_some_and(|o| o <= now + slack));
        let past: Vec<String> = self.others.keys().filter(|k| **k < current).cloned().collect();
        for k in past.iter().take(past.len().saturating_sub(KEEP_PAST)) {
            self.others.remove(k);
        }
    }

    fn cap_hit(&self) -> bool {
        self.broken || self.dir.is_none() || (self.saved >= self.limit && self.lease == 0)
    }

    /// Reserve: with no lease left, write the next one down as used (fsync, rename) and only then hand it out.
    fn reserve(&mut self) {
        if self.lease != 0 || self.saved >= self.limit {
            return;
        }
        let n = (self.limit - self.saved).min(LEASE_BYTES);
        if self.write(self.saved + n) {
            self.saved += n;
            self.lease = n;
        }
    }
}

#[cfg(test)]
fn write_count(dir: &Path, key: &str, used: u64) -> io::Result<()> {
    write_counts(dir, key, used, &BTreeMap::new())
}

/// `period` and `used` are the current period, as before; `others` is the rest of the window.
fn write_counts(dir: &Path, key: &str, used: u64, others: &BTreeMap<String, u64>) -> io::Result<()> {
    let tmp = dir.join(format!("{COUNT_FILE}.tmp"));
    let body = serde_json::json!({ "period": key, "used": used, "others": others }).to_string();
    {
        let mut f = std::fs::File::create(&tmp)?;
        io::Write::write_all(&mut f, body.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dir.join(COUNT_FILE))?;
    Ok(())
}

/// Reads the count from the engine's state folder. Called on every engine start; a second call with the same folder
/// keeps what is in memory.
pub fn init(dir: &Path) {
    let mut c = COUNT.lock();
    if c.dir.as_deref() == Some(dir) {
        return;
    }
    c.dir = Some(dir.to_path_buf());
    c.key = period_key(c.period, c.month_start, today());
    let disk: Option<Saved> = std::fs::read(dir.join(COUNT_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    c.saved = 0;
    c.lease = 0;
    c.others.clear();
    if let Some(s) = disk {
        if s.period.len() != c.key.len() {
            // The limit was counted another way (day or month): keep its count rather than hand out a fresh one.
            c.saved = s.used;
        } else {
            let mut all = s.others;
            let e = all.entry(s.period).or_insert(0);
            *e = (*e).max(s.used);
            c.saved = all.remove(&c.key).unwrap_or(0);
            c.others = all;
            c.prune();
        }
    }
    c.used = c.saved;
    c.broken = false;
}

/// Stands in for "No limit" inside the count; the status reports it as 0 again.
const NO_LIMIT: u64 = u64::MAX;

/// The limit in bytes and how it is counted. 0 means no limit. Lowering it below what was used pauses Boost at once.
pub fn set_limit(limit: u64, period: Period, month_start: u32) {
    let mut c = COUNT.lock();
    // The clock first, under the old settings: a day that passed since the last look starts at its own count. Only
    // then does a change of settings move the period, and that move carries the count.
    if c.dir.is_some() {
        c.roll();
    }
    // 0 is "No limit": the cap is out of reach, so every check against it passes and the count keeps going up.
    c.limit = if limit == 0 { NO_LIMIT } else { limit };
    c.period = period;
    c.month_start = month_start.clamp(1, 31);
    if c.dir.is_some() {
        c.move_to_today(true);
    }
    // What may still be spent is the new limit less what is spent; an unspent lease above that is never handed out.
    let spent = c.saved - c.lease;
    c.lease = c.lease.min(c.limit.saturating_sub(spent));
}

/// Sets the count for this period to 0 (a plan renewed on another day).
pub fn reset_count() {
    let mut c = COUNT.lock();
    if c.dir.is_some() {
        // Move to today's period first, so it is today's count that goes to 0 and the one it replaces is kept.
        c.roll();
    }
    c.saved = 0;
    c.lease = 0;
    c.used = 0;
    c.epoch += 1;
    if c.dir.is_some() {
        c.write(0);
    }
}

pub fn cap_hit() -> bool {
    let mut c = COUNT.lock();
    if c.dir.is_some() {
        c.roll();
    }
    c.cap_hit()
}

fn with_overhead(n: u64) -> u64 {
    n + (n * OVERHEAD_PCT).div_ceil(100)
}

/// Takes up to `want` payload bytes from the lease, writing a new lease down first when none is left. Returns how
/// many may be moved (`bytes`); 0 means the limit is reached. Unused bytes go back with `give_back`.
fn take(want: u64) -> Grant {
    let mut c = COUNT.lock();
    let none = Grant { bytes: 0, epoch: c.epoch };
    if c.dir.is_none() {
        return none;
    }
    c.roll();
    c.reserve();
    if c.lease == 0 {
        return Grant { epoch: c.epoch, ..none };
    }
    let cost = with_overhead(want).min(c.lease);
    c.lease -= cost;
    c.used += cost;
    // The payload this cost allows; at least 1 so a tiny lease left still moves a byte.
    Grant { bytes: (cost * 100 / (100 + OVERHEAD_PCT)).clamp(1, want), epoch: c.epoch }
}

/// Bytes `take` allowed, and which count they were charged to.
#[derive(Clone, Copy)]
struct Grant {
    bytes: u64,
    epoch: u64,
}

fn give_back(grant: Grant, moved: u64) {
    let granted = grant.bytes;
    if moved >= granted {
        return;
    }
    let back = with_overhead(granted) - with_overhead(moved);
    let mut c = COUNT.lock();
    // The count started again since this grant: its bytes were never in this count, so nothing comes back.
    if c.epoch != grant.epoch {
        return;
    }
    let back = back.min(c.used);
    c.used -= back;
    // Only into the lease that is on disk already, never past it, and never past a limit lowered since the grant.
    c.lease = (c.lease + back).min(c.saved - (c.used.min(c.saved))).min(c.limit.saturating_sub(c.used));
}

// ---- downloads that want Boost --------------------------------------------------------------------------------

static WANTED: AtomicUsize = AtomicUsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);

/// The Boost setting. Off, downloads plan their parts exactly as without Boost and never ask for mobile data.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// Held by a running download that Boost may help. While any is held, Kotlin keeps mobile data requested.
pub struct Want(());

impl Want {
    pub fn new() -> Self {
        WANTED.fetch_add(1, Ordering::SeqCst);
        Want(())
    }
}

impl Default for Want {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Want {
    fn drop(&mut self) {
        WANTED.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Hosts that sign links for one address (`ip=` in the query): every mobile part would be refused.
pub fn skip_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    ["googlevideo.com", "googleusercontent.com", "youtube.com", "youtu.be"]
        .iter()
        .any(|d| h == *d || h.ends_with(&format!(".{d}")))
}

// ---- status ------------------------------------------------------------------------------------------------------

pub fn status_json() -> serde_json::Value {
    let (handle_set, bind_failed, conns) = {
        let r = REG.lock();
        (r.handle != 0, r.bind_failed, r.live.len())
    };
    let (cap, used, limit, period) = {
        let mut c = COUNT.lock();
        if c.dir.is_some() {
            c.roll();
        }
        (c.cap_hit(), c.used, c.limit, c.period)
    };
    let bps = {
        let mut s = SPEED.lock();
        let now = Instant::now();
        let total = MOBILE_BYTES.load(Ordering::Relaxed);
        let dt = now.duration_since(s.0);
        if dt >= Duration::from_millis(900) {
            s.2 = ((total - s.1) as f64 / dt.as_secs_f64()) as u64;
            *s = (now, total, s.2);
        }
        s.2
    };
    serde_json::json!({
        "handle_set": handle_set,
        "wanted": WANTED.load(Ordering::SeqCst) > 0,
        "cap_hit": cap,
        "used_bytes": used,
        "limit_bytes": if limit == NO_LIMIT { 0 } else { limit },
        "period": period.word(),
        "mobile_bps": bps,
        "mobile_conns": conns,
        "bind_failed": bind_failed,
        "bind_errno": LAST_BIND_ERRNO.load(Ordering::Relaxed),
        "mobile_failing": mobile_failing(),
    })
}

// ---- the relay -----------------------------------------------------------------------------------------------------

/// One user name per use, so the relay knows which connections may count toward "mobile data isn't reaching the
/// server" (see `RelayUse`); one password for both.
struct Relay {
    port: u16,
    downloads_user: String,
    peers_user: String,
    pass: String,
}

impl Relay {
    fn url(&self, usage: RelayUse) -> String {
        let user = match usage {
            RelayUse::Downloads => &self.downloads_user,
            RelayUse::Peers => &self.peers_user,
        };
        format!("socks5h://{user}:{}@127.0.0.1:{}", self.pass, self.port)
    }
}

/// The running relay and its accept loop. The loop lives on the engine's runtime, so it ends when that runtime shuts
/// down; the next engine then starts a relay of its own instead of handing out a dead address.
struct RelaySlot {
    relay: Arc<Relay>,
    task: tokio::task::JoinHandle<()>,
}

static RELAY: LazyLock<Mutex<Option<RelaySlot>>> = LazyLock::new(|| Mutex::new(None));

fn random_token() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| io::Read::read_exact(&mut f, &mut b)).is_ok();
    if !ok {
        // No urandom: mix the clock and the address of a stack value. Weak, but the relay also refuses LAN targets.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let p = &b as *const _ as usize as u128;
        b.copy_from_slice(&(t ^ p.rotate_left(64)).to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The proxy URL a mobile client uses (`socks5h://user:pass@127.0.0.1:port`) for `usage`, starting the relay on first
/// use.
pub fn relay_url(rt: &tokio::runtime::Handle, usage: RelayUse) -> Option<String> {
    let mut slot = RELAY.lock();
    if let Some(r) = slot.as_ref() {
        if !r.task.is_finished() {
            return Some(r.relay.url(usage));
        }
    }
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    std_listener.set_nonblocking(true).ok()?;
    let port = std_listener.local_addr().ok()?.port();
    let relay = Arc::new(Relay {
        port,
        downloads_user: random_token(),
        peers_user: random_token(),
        pass: random_token(),
    });
    let r2 = relay.clone();
    let task = rt.spawn(async move {
        let Ok(listener) = TcpListener::from_std(std_listener) else { return };
        loop {
            let Ok((s, _)) = listener.accept().await else { continue };
            let r = r2.clone();
            tokio::spawn(async move {
                let _ = serve(s, &r).await;
            });
        }
    });
    let url = relay.url(usage);
    *slot = Some(RelaySlot { relay, task });
    Some(url)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// One SOCKS5 CONNECT with user name and password (RFC 1928, RFC 1929).
async fn serve(mut s: TcpStream, relay: &Relay) -> io::Result<()> {
    let target = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut s, relay))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "handshake"))??;
    let (host, port, usage) = target;
    match connect_on(&host, port, usage).await {
        Ok((up, ticket)) => {
            s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            pipe(s, up, ticket).await;
            Ok(())
        }
        Err(e) => {
            // 2: not allowed (no handle, the limit), 5: refused, 4: unreachable.
            let code = match e.kind() {
                io::ErrorKind::ConnectionRefused => 5,
                io::ErrorKind::TimedOut => 4,
                _ => 1,
            };
            let _ = s.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            Err(e)
        }
    }
}

async fn handshake(s: &mut TcpStream, relay: &Relay) -> io::Result<(String, u16, RelayUse)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "socks");
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await?;
    if h[0] != 5 {
        return Err(bad());
    }
    let mut methods = vec![0u8; h[1] as usize];
    s.read_exact(&mut methods).await?;
    if !methods.contains(&2) {
        s.write_all(&[5, 0xff]).await?;
        return Err(bad());
    }
    s.write_all(&[5, 2]).await?;
    let mut v = [0u8; 2];
    s.read_exact(&mut v).await?;
    let mut user = vec![0u8; v[1] as usize];
    s.read_exact(&mut user).await?;
    let mut pl = [0u8; 1];
    s.read_exact(&mut pl).await?;
    let mut pass = vec![0u8; pl[0] as usize];
    s.read_exact(&mut pass).await?;
    let downloads = same(&user, relay.downloads_user.as_bytes());
    let peers = same(&user, relay.peers_user.as_bytes());
    let ok = v[0] == 1 && (downloads | peers) & same(&pass, relay.pass.as_bytes());
    let usage = if downloads { RelayUse::Downloads } else { RelayUse::Peers };
    s.write_all(&[1, if ok { 0 } else { 1 }]).await?;
    if !ok {
        return Err(bad());
    }
    let mut req = [0u8; 4];
    s.read_exact(&mut req).await?;
    if req[0] != 5 || req[1] != 1 {
        s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(bad());
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut l = [0u8; 1];
            s.read_exact(&mut l).await?;
            let mut d = vec![0u8; l[0] as usize];
            s.read_exact(&mut d).await?;
            String::from_utf8(d).map_err(|_| bad())?
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a).await?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => return Err(bad()),
    };
    let mut p = [0u8; 2];
    s.read_exact(&mut p).await?;
    Ok((host, u16::from_be_bytes(p), usage))
}

/// Copies both ways, spending from the lease before every read (the bytes a read brings are already spent on the
/// carrier's side). Ends at the limit, at a cancel, or when either side closes. Only the mobile-to-local direction
/// proves the line works: bytes sent out (a TLS hello, say) leave even when nothing ever comes back.
async fn pipe(local: TcpStream, up: TcpStream, ticket: Ticket) {
    let (lr, lw) = local.into_split();
    let (ur, uw) = up.into_split();
    let cancel = ticket.cancel.clone();
    tokio::select! {
        _ = cancel.cancelled() => {}
        _ = async { tokio::join!(copy_counted(ur, lw, true), copy_counted(lr, uw, false)) } => {}
    }
    drop(ticket);
}

/// `downstream`: the bytes come from the far side over mobile data, so each one shows the line works.
async fn copy_counted<R, W>(mut r: R, mut w: W, downstream: bool)
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; PIPE_BUF];
    loop {
        let granted = take(PIPE_BUF as u64);
        if granted.bytes == 0 {
            break;
        }
        let n = match r.read(&mut buf[..granted.bytes as usize]).await {
            Ok(n) => n,
            Err(_) => {
                give_back(granted, 0);
                break;
            }
        };
        give_back(granted, n as u64);
        if n == 0 {
            break;
        }
        MOBILE_BYTES.fetch_add(n as u64, Ordering::Relaxed);
        if downstream {
            connect_works();
        }
        if w.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
    let _ = w.shutdown().await;
}

/// Local ports of the sockets the relay made, so a test server can tell mobile requests from the others.
#[cfg(test)]
static RELAY_PORTS: LazyLock<Mutex<std::collections::HashSet<u16>>> = LazyLock::new(|| Mutex::new(Default::default()));

#[cfg(test)]
pub(crate) fn test_is_relay_port(port: u16) -> bool {
    RELAY_PORTS.lock().contains(&port)
}

/// Forgets the relay and the ports it used, so a test sees only its own relay connections.
#[cfg(test)]
pub(crate) fn test_reset_relay() {
    *RELAY.lock() = None;
    RELAY_PORTS.lock().clear();
}

#[cfg(test)]
pub(crate) fn test_lock() -> parking_lot::MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(dir: &Path, limit: u64) {
        set_network(0);
        let mut c = COUNT.lock();
        c.dir = None;
        drop(c);
        init(dir);
        set_limit(limit, Period::Day, 1);
        reset_count();
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-boost-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn on_disk(dir: &Path) -> u64 {
        let s: Saved = serde_json::from_slice(&std::fs::read(dir.join(COUNT_FILE)).unwrap()).unwrap();
        s.used
    }

    #[test]
    fn only_public_addresses_pass_the_relay_filter() {
        for a in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.1.1", "100.64.0.1", "0.0.0.0", "0.1.2.3",
            "255.255.255.255", "224.0.0.1", "::1", "::", "fc00::1", "fe80::1", "ff02::1", "::ffff:127.0.0.1",
            "::ffff:192.168.1.1", "::ffff:10.0.0.1", "::ffff:169.254.169.254", "::ffff:0.0.0.0",
            "192.0.0.1", "192.0.2.1", "198.18.0.1", "198.51.100.1", "203.0.113.1", "240.0.0.1", "2001:db8::1",
        ] {
            assert!(!public_ip(a.parse().unwrap()), "{a} must be refused");
        }
        for a in ["1.1.1.1", "93.184.216.34", "100.128.0.1", "2606:4700::1111", "::ffff:1.1.1.1"] {
            assert!(public_ip(a.parse().unwrap()), "{a} must pass");
        }
    }

    #[test]
    fn lease_is_on_disk_before_it_is_spent() {
        let _g = test_lock();
        let d = tmpdir("lease");
        fresh(&d, 100 * 1024 * 1024);
        let got = take(1000).bytes;
        assert_eq!(got, 1000);
        // The whole lease is written down, more than what was spent.
        assert_eq!(on_disk(&d), LEASE_BYTES);
        assert!(COUNT.lock().used <= on_disk(&d));
    }

    #[test]
    fn never_past_the_limit_and_restart_reads_the_disk() {
        let _g = test_lock();
        let d = tmpdir("limit");
        fresh(&d, 50_000);
        let mut moved = 0u64;
        loop {
            let g = take(4096).bytes;
            if g == 0 {
                break;
            }
            moved += with_overhead(g);
        }
        assert!(moved <= 50_000 + 200, "moved {moved}");
        assert!(cap_hit());
        // Android closes Maglev: memory goes, the disk stays. The restart is still at the limit.
        COUNT.lock().dir = None;
        init(&d);
        assert!(cap_hit());
        assert_eq!(take(10).bytes, 0);
    }

    #[test]
    fn lowering_the_limit_pauses_at_once() {
        let _g = test_lock();
        let d = tmpdir("lower");
        fresh(&d, 100 * 1024 * 1024);
        assert!(take(1_000_000).bytes > 0);
        // A second grant is still being read when the limit drops below what the first one spent.
        let pending = take(1_000_000);
        assert!(pending.bytes > 0);
        set_limit(500_000, Period::Day, 1);
        assert!(cap_hit());
        assert_eq!(take(10).bytes, 0);
        // Its unread bytes come back afterwards: what was spent is still past the new limit, so nothing reopens.
        give_back(pending, 0);
        assert!(cap_hit());
        assert_eq!(take(10).bytes, 0);
        reset_count();
        assert!(!cap_hit());
        // A read granted before the reset gives back into the old count only: the new one keeps what it spent.
        let stale = take(1_000_000);
        assert!(stale.bytes > 0);
        reset_count();
        assert!(take(4096).bytes > 0);
        let used = COUNT.lock().used;
        give_back(stale, 0);
        assert_eq!(COUNT.lock().used, used);
    }

    #[test]
    fn no_limit_never_pauses_and_keeps_counting() {
        let _g = test_lock();
        let d = tmpdir("nolimit");
        fresh(&d, 50_000);
        while take(4096).bytes > 0 {}
        assert!(cap_hit());
        // Switching to No limit (0) reopens at once, and the count carries on from what was used.
        let before = COUNT.lock().used;
        set_limit(0, Period::Day, 1);
        assert!(!cap_hit());
        for _ in 0..200 {
            assert!(take(1_000_000).bytes > 0);
        }
        assert!(!cap_hit());
        assert!(COUNT.lock().used > before);
        assert_eq!(status_json()["limit_bytes"], 0);
        // Back to a limit below what was used: paused again.
        set_limit(50_000, Period::Day, 1);
        assert!(cap_hit());
        assert_eq!(status_json()["limit_bytes"], 50_000);
    }

    #[test]
    fn period_keys_roll_on_the_chosen_day() {
        assert_eq!(period_key(Period::Day, 1, (2026, 12, 5)), "2026-12-05");
        assert_eq!(period_key(Period::Month, 1, (2026, 12, 5)), "2026-12");
        assert_eq!(period_key(Period::Month, 10, (2026, 12, 5)), "2026-11");
        assert_eq!(period_key(Period::Month, 10, (2026, 1, 9)), "2025-12");
        assert_eq!(period_key(Period::Month, 10, (2026, 1, 10)), "2026-01");
        // A start past the month's end is its last day.
        assert_eq!(period_key(Period::Month, 31, (2026, 2, 28)), "2026-02");
        assert_eq!(period_key(Period::Month, 31, (2026, 2, 27)), "2026-01");
    }

    /// Pins the clock the count sees; drops the pin when the test ends, even by a panic.
    struct Clock;
    impl Clock {
        fn at(d: (i32, u32, u32)) -> Clock {
            *TEST_TODAY.lock() = Some(d);
            Clock
        }
        fn set(&self, d: (i32, u32, u32)) {
            *TEST_TODAY.lock() = Some(d);
        }
    }
    impl Drop for Clock {
        fn drop(&mut self) {
            *TEST_TODAY.lock() = None;
        }
    }

    /// Spends something and returns what the count is now.
    fn spend() -> u64 {
        assert!(take(4096).bytes > 0, "the count must have room");
        let c = COUNT.lock();
        c.saved
    }

    fn now_used() -> u64 {
        let mut c = COUNT.lock();
        c.roll();
        c.used
    }

    #[test]
    fn an_earlier_or_later_period_on_disk_is_not_today() {
        let _g = test_lock();
        let d = tmpdir("roll");
        let _clock = Clock::at((2026, 12, 5));
        COUNT.lock().dir = None;
        set_limit(1_000_000_000, Period::Day, 1);
        write_count(&d, "2000-01-01", 777).unwrap();
        init(&d);
        assert_eq!(COUNT.lock().used, 0);
        COUNT.lock().dir = None;
        // A future period on disk never pins today's count.
        write_count(&d, "2999-01-01", 777).unwrap();
        init(&d);
        assert_eq!(COUNT.lock().used, 0);
        COUNT.lock().dir = None;
        write_count(&d, "2026-12-05", 777).unwrap();
        init(&d);
        assert_eq!(COUNT.lock().used, 777);
    }

    #[test]
    fn a_clock_that_jumped_ahead_for_one_write_and_came_back_keeps_todays_count() {
        let _g = test_lock();
        let d = tmpdir("jump");
        let clock = Clock::at((2026, 12, 5));
        fresh(&d, 100 * 1024 * 1024);
        let today_saved = spend();
        clock.set((2026, 12, 8));
        let ahead = spend();
        assert!(ahead > 0);
        clock.set((2026, 12, 5));
        assert_eq!(now_used(), today_saved);
        assert!(!cap_hit(), "nothing is stuck at the future day");
        assert!(spend() > today_saved);
        // The same after a restart: the disk holds both days.
        let before = COUNT.lock().saved;
        COUNT.lock().dir = None;
        init(&d);
        assert_eq!(COUNT.lock().used, before);
        clock.set((2026, 12, 8));
        assert_eq!(now_used(), ahead, "the future day keeps what it really used");
    }

    #[test]
    fn setting_the_clock_back_a_day_gives_that_days_real_count_and_no_more() {
        let _g = test_lock();
        let d = tmpdir("back");
        let clock = Clock::at((2026, 12, 4));
        fresh(&d, 100 * 1024 * 1024);
        let yesterday = spend();
        clock.set((2026, 12, 5));
        assert_eq!(now_used(), 0, "a new day starts at 0");
        let today = spend();
        clock.set((2026, 12, 4));
        assert_eq!(now_used(), yesterday);
        clock.set((2026, 12, 5));
        assert_eq!(now_used(), today);
    }

    #[test]
    fn crossing_midnight_and_reset_count_work_on_todays_period_only() {
        let _g = test_lock();
        let d = tmpdir("midnight");
        let clock = Clock::at((2026, 12, 5));
        fresh(&d, 100 * 1024 * 1024);
        let first = spend();
        clock.set((2026, 12, 6));
        assert_eq!(now_used(), 0);
        let epoch = COUNT.lock().epoch;
        spend();
        reset_count();
        assert_eq!(now_used(), 0);
        assert!(COUNT.lock().epoch > epoch);
        clock.set((2026, 12, 5));
        assert_eq!(now_used(), first, "reset only cleared the day it was pressed on");
    }

    #[test]
    fn a_file_from_before_one_period_and_a_count_still_reads() {
        let _g = test_lock();
        let d = tmpdir("migrate");
        let clock = Clock::at((2026, 12, 5));
        COUNT.lock().dir = None;
        set_limit(100 * 1024 * 1024, Period::Day, 1);
        std::fs::write(d.join(COUNT_FILE), br#"{"period":"2026-12-05","used":777}"#).unwrap();
        init(&d);
        assert_eq!(COUNT.lock().used, 777);
        clock.set((2026, 12, 6));
        assert_eq!(now_used(), 0);
        clock.set((2026, 12, 5));
        assert_eq!(now_used(), 777, "today's count survives the move");
        assert_eq!(on_disk(&d), 777);
    }

    #[test]
    fn the_saved_periods_stay_few_and_a_far_future_day_is_forgotten_once_the_clock_is_back() {
        let _g = test_lock();
        let d = tmpdir("bounded");
        let clock = Clock::at((2026, 1, 1));
        fresh(&d, 100 * 1024 * 1024);
        for day in 1..=28 {
            clock.set((2026, 2, day));
            spend();
        }
        assert!(COUNT.lock().others.len() <= KEEP_PAST);
        clock.set((2999, 1, 1));
        let far = spend();
        assert!(far > 0);
        assert!(COUNT.lock().others.contains_key("2026-02-28"));
        clock.set((2026, 2, 28));
        let back = now_used();
        assert!(back > 0, "the day in use keeps its count");
        let c = COUNT.lock();
        assert!(!c.others.contains_key("2999-01-01"));
        assert!(c.others.len() <= KEEP_PAST);
        drop(c);
        let text = std::fs::read_to_string(d.join(COUNT_FILE)).unwrap();
        assert!(!text.contains("2999"));
    }

    #[test]
    fn moving_the_reset_day_keeps_the_count() {
        let _g = test_lock();
        let d = tmpdir("resetday");
        let _clock = Clock::at((2026, 12, 5));
        COUNT.lock().dir = None;
        init(&d);
        set_limit(100 * 1024 * 1024, Period::Month, 1);
        reset_count();
        let used = spend();
        // Day 10 puts today in the month that began in November, which has no count of its own yet.
        set_limit(100 * 1024 * 1024, Period::Month, 10);
        assert_eq!(COUNT.lock().used, used);
        assert_eq!(on_disk(&d), used);
        set_limit(100 * 1024 * 1024, Period::Day, 1);
        reset_count();
    }

    #[test]
    fn a_setting_pushed_on_a_new_day_does_not_carry_yesterdays_count() {
        let _g = test_lock();
        let d = tmpdir("newdaysetting");
        let clock = Clock::at((2026, 12, 5));
        COUNT.lock().dir = None;
        init(&d);
        set_limit(100 * 1024 * 1024, Period::Day, 1);
        reset_count();
        spend();
        clock.set((2026, 12, 6));
        set_limit(100 * 1024 * 1024, Period::Day, 1);
        assert_eq!(COUNT.lock().used, 0);
    }

    #[test]
    fn key_ordinals_count_days_and_months() {
        assert_eq!(key_ordinal("1970-01-01"), Some(0));
        assert_eq!(key_ordinal("2026-12-06").unwrap() - key_ordinal("2026-12-05").unwrap(), 1);
        assert_eq!(key_ordinal("2027-01-01").unwrap() - key_ordinal("2026-12-31").unwrap(), 1);
        assert_eq!(key_ordinal("2027-01").unwrap() - key_ordinal("2026-12").unwrap(), 1);
        assert_eq!(key_ordinal("junk"), None);
    }

    #[test]
    fn turning_the_handle_off_cancels_connections_still_connecting() {
        let _g = test_lock();
        let d = tmpdir("reg");
        fresh(&d, 100 * 1024 * 1024);
        assert!(register().is_none(), "no handle, no registration");
        set_network(42);
        let a = register().unwrap();
        let b = register().unwrap();
        assert_eq!(live_connections(), 2);
        set_network(0);
        assert!(a.cancel.is_cancelled() && b.cancel.is_cancelled());
        assert!(register().is_none());
        drop((a, b));
        assert_eq!(live_connections(), 0);
    }

    #[test]
    fn three_failed_binds_drop_the_handle() {
        let _g = test_lock();
        set_network(7);
        let t = register().unwrap_or_else(|| {
            // The count may be at its limit from another test; registration needs room.
            reset_count();
            register().unwrap()
        });
        for _ in 0..3 {
            bind_result(7, false);
        }
        assert!(t.cancel.is_cancelled());
        assert!(!network_on());
        assert_eq!(status_json()["bind_failed"], true);
        set_network(0);
    }

    /// A port that refuses every connect for as long as the returned socket lives: bound, never listening, so no
    /// other test can take it in the meantime.
    fn refusing_port() -> (tokio::net::TcpSocket, u16) {
        let s = tokio::net::TcpSocket::new_v4().unwrap();
        s.bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let port = s.local_addr().unwrap().port();
        (s, port)
    }

    #[tokio::test]
    async fn three_failed_connects_with_no_mobile_byte_say_mobile_data_is_failing() {
        let _g = test_lock();
        let d = tmpdir("failing");
        fresh(&d, 100 * 1024 * 1024);
        set_network(9);
        let (_held, port) = refusing_port();
        assert_eq!(status_json()["mobile_failing"], false);
        // Torrent peers refuse all the time on a line that works: they never count.
        for _ in 0..5 {
            assert!(connect_on("127.0.0.1", port, RelayUse::Peers).await.is_err());
        }
        assert_eq!(status_json()["mobile_failing"], false, "peer connects counted");
        for i in 0..3 {
            assert_eq!(status_json()["mobile_failing"], false, "failing too early, after {i}");
            assert!(connect_on("127.0.0.1", port, RelayUse::Downloads).await.is_err());
        }
        assert_eq!(status_json()["mobile_failing"], true);
        assert_eq!(lost_pause(Duration::from_secs(5)), FAILING_PAUSE);
        // A mobile byte ends the run of failures.
        connect_works();
        assert_eq!(status_json()["mobile_failing"], false);
        assert_eq!(lost_pause(Duration::from_secs(5)), Duration::from_secs(5));
        // A new network is a fresh start too.
        for _ in 0..3 {
            let _ = connect_on("127.0.0.1", port, RelayUse::Downloads).await;
        }
        assert!(mobile_failing());
        set_network(0);
        assert!(!mobile_failing());
    }

    #[test]
    fn skip_list() {
        assert!(skip_host("rr3---sn-abc.googlevideo.com"));
        assert!(skip_host("lh3.googleusercontent.com"));
        assert!(!skip_host("releases.ubuntu.com"));
        assert!(!skip_host("notgooglevideo.com"));
    }

    #[test]
    fn relay_carries_bytes_with_the_password_and_refuses_without() {
        let _g = test_lock();
        let d = tmpdir("relay");
        fresh(&d, 100 * 1024 * 1024);
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().unwrap();
        rt.block_on(async {
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = server.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = server.accept().await {
                    let _ = s.write_all(b"hello from the far side").await;
                }
            });
            set_network(9);
            let url = relay_url(&tokio::runtime::Handle::current(), RelayUse::Downloads).unwrap();
            let proxy = reqwest::Proxy::all(&url).unwrap();
            let _ = proxy;
            // Speak SOCKS5 by hand: user and password from the URL.
            let rest = url.trim_start_matches("socks5h://");
            let (cred, addr) = rest.split_once('@').unwrap();
            let (user, pass) = cred.split_once(':').unwrap();
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(&[5, 1, 2]).await.unwrap();
            let mut r = [0u8; 2];
            s.read_exact(&mut r).await.unwrap();
            assert_eq!(r, [5, 2]);
            let mut auth = vec![1, user.len() as u8];
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            s.write_all(&auth).await.unwrap();
            s.read_exact(&mut r).await.unwrap();
            assert_eq!(r, [1, 0]);
            let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
            req.extend_from_slice(&port.to_be_bytes());
            s.write_all(&req).await.unwrap();
            let mut rep = [0u8; 10];
            s.read_exact(&mut rep).await.unwrap();
            assert_eq!(rep[1], 0);
            let mut got = Vec::new();
            s.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"hello from the far side");
            assert!(COUNT.lock().used >= 23);

            // A wrong password is refused.
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(&[5, 1, 2]).await.unwrap();
            s.read_exact(&mut r).await.unwrap();
            s.write_all(&[1, 1, b'x', 1, b'y']).await.unwrap();
            s.read_exact(&mut r).await.unwrap();
            assert_eq!(r, [1, 1]);
            set_network(0);
        });
    }

    /// Opens a SOCKS5 connection through the relay at `url` to 127.0.0.1:`port` and reads the reply.
    async fn socks_to(url: &str, port: u16) -> TcpStream {
        let rest = url.trim_start_matches("socks5h://");
        let (cred, addr) = rest.split_once('@').unwrap();
        let (user, pass) = cred.split_once(':').unwrap();
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(&[5, 1, 2]).await.unwrap();
        let mut r = [0u8; 2];
        s.read_exact(&mut r).await.unwrap();
        let mut auth = vec![1, user.len() as u8];
        auth.extend_from_slice(user.as_bytes());
        auth.push(pass.len() as u8);
        auth.extend_from_slice(pass.as_bytes());
        s.write_all(&auth).await.unwrap();
        s.read_exact(&mut r).await.unwrap();
        assert_eq!(r, [1, 0]);
        let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
        req.extend_from_slice(&port.to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0);
        s
    }

    #[test]
    fn only_bytes_that_come_back_over_the_relay_clear_failing() {
        let _g = test_lock();
        let d = tmpdir("relay-back");
        fresh(&d, 100 * 1024 * 1024);
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().unwrap();
        rt.block_on(async {
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = server.local_addr().unwrap().port();
            let (got_tx, got_rx) = tokio::sync::oneshot::channel::<()>();
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<()>();
            tokio::spawn(async move {
                let (mut s, _) = server.accept().await.unwrap();
                let mut b = [0u8; 5];
                s.read_exact(&mut b).await.unwrap();
                let _ = got_tx.send(());
                let _ = reply_rx.await;
                let _ = s.write_all(b"x").await;
            });
            set_network(9);
            CONNECT_FAILS.store(FAILING_AFTER, Ordering::Relaxed);
            let url = relay_url(&tokio::runtime::Handle::current(), RelayUse::Downloads).unwrap();
            let mut s = socks_to(&url, port).await;
            assert!(mobile_failing(), "a connect that opens is not yet a byte back");
            // Bytes going out leave even when the carrier drops everything after the handshake.
            s.write_all(b"hello").await.unwrap();
            got_rx.await.unwrap();
            assert!(mobile_failing(), "bytes sent out cleared failing");
            reply_tx.send(()).unwrap();
            let mut b = [0u8; 1];
            s.read_exact(&mut b).await.unwrap();
            assert!(!mobile_failing(), "a byte back must clear failing");
            set_network(0);
        });
    }

    #[test]
    fn a_new_runtime_gets_a_live_relay_after_the_old_one_shut_down() {
        let _g = test_lock();
        test_reset_relay();
        let greet = |url: &str| {
            let addr = url.rsplit_once('@').unwrap().1.to_string();
            let mut s = std::net::TcpStream::connect(addr)?;
            s.set_read_timeout(Some(Duration::from_secs(5)))?;
            io::Write::write_all(&mut s, &[5, 1, 2])?;
            let mut r = [0u8; 2];
            io::Read::read_exact(&mut s, &mut r)?;
            Ok::<_, io::Error>(r)
        };
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(1).build().unwrap();
        let first = relay_url(rt.handle(), RelayUse::Downloads).unwrap();
        assert_eq!(relay_url(rt.handle(), RelayUse::Downloads).unwrap(), first, "one relay while its runtime runs");
        assert_eq!(greet(&first).unwrap(), [5, 2]);
        drop(rt); // the engine shut down: its runtime and the relay's accept loop are gone
        assert!(greet(&first).is_err(), "the old relay is dead");
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(1).build().unwrap();
        let second = relay_url(rt.handle(), RelayUse::Downloads).unwrap();
        assert_ne!(second, first);
        assert_eq!(greet(&second).unwrap(), [5, 2]);
        drop(rt);
        test_reset_relay();
    }
}
