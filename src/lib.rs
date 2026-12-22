//! dx core: the download engine behind the `dx` command line. It is Maglev's engine
//! (https://github.com/Kaos599/Maglev, GPL-3.0) without its Android and JNI parts.
//!
//! The engine wraps librqbit 9.x. Everything the app sees goes through JSON
//! shapes defined in `types.rs` and `config.rs`, with error codes from `error.rs`.
//!
//! Pure, JVM-free and session-free modules (unit tested on any host):
//! `activity`, `config`, `debrid` (the clients and parsers; only `http::send` touches the network), `error`, `file_health`, `filters`, `http_dl` (all but its driver), `mp3`, `mp4_tags`, `mp4_text`, `ogg_opus`, `sort`, `source`, `scheduler`, `subtitle_cues`, `meta`, `priority`, `readiness`, `relocate`, `storage_guard`, `torrent_limits`, `trackers`, `simd`, and the parsing half of `streaming`.
// The downloads list builds one large `json!` object (one entry per field).
#![recursion_limit = "256"]


pub mod activity;
pub mod android_log;
pub mod boost;
pub mod boost_torrent;
pub mod config;
pub mod cookies_browser;
pub mod debrid;
pub mod engine;
pub mod error;
pub mod file_health;
pub mod extract;
pub mod filters;
pub mod ftp;
pub mod sftp;
pub mod http_dl;
pub mod lyrics_tags;
pub mod meta;
pub mod mux;
pub mod mp3;
pub mod mp4_tags;
pub mod mp4_text;
pub mod peer_diag;
pub mod ogg_opus;
pub mod priority;
pub mod readiness;
pub mod relocate;
pub mod scheduler;
pub mod simd;
pub mod sort;
pub mod source;
pub mod storage_guard;
pub mod streaming;
pub mod subtitle_cues;
pub mod takeover;
pub mod timing;
pub mod torrent_limits;
pub mod trackers;
pub mod types;


pub use config::NativeConfig;
pub use engine::MaglevEngine;
pub use error::{EngineError, ErrorCode};
