//! Downloads from any http(s) link, kept separate from the torrent engine.
//!
//! - `machine`: the pure transition table, `step(state, event) -> (state, effects)`.
//! - `rules`: pure decisions (probe answer, resume answer, backoff, pacing).
//! - `content_disposition`: file names (RFC 6266) and sanitising.
//! - `sidecar`: the resume record beside the `.part` file.
//! - `stream`: HLS and DASH downloads: playlist parsers, plan, segment fetching.
//! - `client`: the download client, HTTP/1.1 first and HTTP/2 when a host refuses it (and back).
//! - `redirect`: following redirects by hand, one cookie per hop.
//! - `share_link`: Google Drive, MediaFire and OneDrive share links, read to the file's own address.
//! - `driver`: reqwest, files, the persisted list and the governance pass.

pub mod client;
pub mod content_disposition;
pub mod driver;
pub mod existing;
pub mod machine;
pub mod redirect;
pub mod rules;
pub mod share_link;
pub mod sidecar;
pub mod stream;

pub use driver::{AddedDownload, Downloads, ProbeResult};
