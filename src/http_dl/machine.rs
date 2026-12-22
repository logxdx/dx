//! State machine for one link download (resolving, queued, downloading, paused, verifying, finished, needs a new
//! link, error, gone).
//!
//! Pure: `step(state, event)` returns the next state and the effects the driver must run. No IO, no clock.
//! Every row of the transition table has a unit test at the bottom of this file.
//!
//! Additions to the table, each one marked "extra" below: `Queued` + `UserPause`, `Downloading` + `HttpFatal`,
//! and `Resolving` + `ProbeHtml` when the URL does not look like a file (the driver then treats the page as a
//! normal response and never sends this event).

use serde::{Deserialize, Serialize};

/// Max retries of one transfer before it gives up (the default of [`max_attempts`]).
pub const MAX_ATTEMPTS: u32 = 10;

static MAX_TRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(MAX_ATTEMPTS);

/// aria2's `--max-tries`: tries of one transfer before it gives up, for every download in this process. 0 means no
/// limit, as in aria2.
pub fn set_max_attempts(n: u32) {
    MAX_TRIES.store(if n == 0 { u32::MAX - 1 } else { n }, std::sync::atomic::Ordering::Relaxed);
}

/// The retry budget in force ([`MAX_ATTEMPTS`] unless [`set_max_attempts`] changed it).
pub fn max_attempts() -> u32 {
    MAX_TRIES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Max stall retries (too slow, or silent) before the download gives up. Smaller than `MAX_ATTEMPTS`: every
/// stall already cost a full minute.
pub const MAX_STALL_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PauseReason {
    User,
    Schedule,
    Network,
    Battery,
    Storage,
    /// No validated network (governance tag `offline`).
    Offline,
}

impl PauseReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            PauseReason::User => "user",
            PauseReason::Schedule => "schedule",
            PauseReason::Network => "network",
            PauseReason::Battery => "battery",
            PauseReason::Storage => "storage_full",
            PauseReason::Offline => "offline",
        }
    }
}

/// The error states of a link download (`Error(code)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DlError {
    HttpStatus,
    Network,
    FileChanged,
    /// A link with no ETag or date finished, and the bytes it serves now differ from the ones on disk: the file
    /// changed on the server while it was downloading. The finished file is kept, never reported as done.
    ChangedWhileDownloading,
    NotAFile,
    ChecksumMismatch,
    Permission,
    /// A redirect led to a device on the local network.
    LocalRedirect,
    /// The folder is gone (SD card removed) or the storage answered with an I/O error.
    StorageUnavailable,
    /// The file is bigger than the file system allows (FAT32 4 GB).
    FileTooLarge,
    /// The link's own host resolved onto the local network and the user hasn't allowed it.
    LanAddress,
    /// The server kept the connection open but sent almost nothing, again and again.
    Stalled,
    /// Stream: encrypted with something Maglev doesn't open, or DRM.
    StreamProtected,
    /// Stream: a live stream.
    StreamLive,
    /// Stream: a kind of stream Maglev can't read yet.
    StreamUnsupported,
    /// Stream: joining video and audio failed. Retry only runs the join again.
    MuxFailed,
    /// Share link (Drive, MediaFire, OneDrive): the file is private, or its downloads are off.
    SharePrivate,
    /// Share link: Drive's download quota for the file is used up for now.
    ShareQuota,
    /// Share link: a Google Docs, Sheets, Slides or Forms file.
    ShareNotAFile,
    /// Share link: a folder.
    ShareFolder,
    /// Share link: the file was deleted, or the link is wrong.
    ShareGone,
    /// Share link: a page Maglev can't read.
    ShareChanged,
}

impl DlError {
    pub fn as_str(&self) -> &'static str {
        match self {
            DlError::HttpStatus => "HTTP_STATUS",
            DlError::Network => "NETWORK",
            DlError::FileChanged => "FILE_CHANGED",
            DlError::ChangedWhileDownloading => "CHANGED_WHILE_DOWNLOADING",
            DlError::NotAFile => "NOT_A_FILE",
            DlError::ChecksumMismatch => "CHECKSUM_MISMATCH",
            DlError::Permission => "PERMISSION",
            DlError::LocalRedirect => "LOCAL_REDIRECT",
            DlError::StorageUnavailable => "STORAGE_UNAVAILABLE",
            DlError::FileTooLarge => "FILE_TOO_LARGE",
            DlError::Stalled => "STALLED",
            DlError::LanAddress => "LAN_ADDRESS",
            DlError::StreamProtected => "STREAM_PROTECTED",
            DlError::StreamLive => "STREAM_LIVE",
            DlError::StreamUnsupported => "STREAM_UNSUPPORTED",
            DlError::MuxFailed => "MUX_FAILED",
            DlError::SharePrivate => "SHARE_PRIVATE",
            DlError::ShareQuota => "SHARE_QUOTA",
            DlError::ShareNotAFile => "SHARE_NOT_A_FILE",
            DlError::ShareFolder => "SHARE_FOLDER",
            DlError::ShareGone => "SHARE_GONE",
            DlError::ShareChanged => "SHARE_CHANGED",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// Before `Add`. The machine's start.
    None,
    Resolving,
    Queued,
    Downloading,
    Paused(PauseReason),
    Verifying,
    Finished,
    NeedsLink,
    Error(DlError),
    /// After `Remove`.
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// `url_ok` is true for an http or https URL.
    Add { url_ok: bool },
    /// Extra: `Add` while governance blocks. The record is created paused and nothing touches the network.
    AddBlocked(PauseReason),
    ProbeOk { slot_free: bool, gov_allows: bool, space_ok: bool },
    /// 401 or 403 on the probe.
    ProbeAuth,
    /// 404, 410 or any other failing status on the probe.
    ProbeStatus,
    /// The probe answered with a web page.
    ProbeHtml { url_looks_like_file: bool },
    NetErr,
    SlotFree { gov_allows: bool },
    UserPause,
    GovBlock(PauseReason),
    GovClear(PauseReason),
    UserResume,
    /// A retryable failure. `attempts` is the number of retries already made.
    Transient { attempts: u32 },
    /// A 200 to a resume that proves it is the same file (it sends back the stored length and validator and they
    /// match, and it is not a web page): the server ignores `Range`, so the file is written again from 0.
    Got200OnResume,
    ValidatorChanged,
    /// The last look at a link with no ETag or date found other bytes than the ones on disk.
    ChangedAtEnd,
    Got416 { held_equals_total: bool },
    /// 401/403 three times, or 410, while downloading.
    Auth,
    Enospc,
    Eacces,
    AllBytes,
    HashOk,
    HashBad,
    NewLink { matches: bool },
    UserRetry,
    Remove { delete_files: bool },
    /// Process start.
    Restore,
    /// Extra: 400, 404 or another status that must never be retried, while downloading.
    HttpFatal,
    /// Extra: a redirect led to the local network (probe or transfer).
    LocalRedirect,
    /// Extra: the typed host itself resolved onto the local network and was not allowed (probe or transfer).
    LanAddress,
    /// Extra: the real GET answered with a web page.
    NotAFile,
    /// Extra: the folder is gone or the storage failed (ENOENT, EIO, ENODEV, ...).
    StorageGone,
    /// Extra: EFBIG, the file system cannot hold a file this big.
    FileTooLarge,
    /// Extra: the transfer was too slow or silent for too long. `attempts` is the number of stall retries made.
    Stalled { attempts: u32 },
    /// Extra: process start for a download that was added with `paused: true` and never ran.
    RestoreStartPaused,
    /// Extra: a secret-link (debrid) download whose link answered 404 or another bad status. Only a fresh link helps,
    /// and the bytes already on disk stay for it.
    LinkDied,
    /// Extra: restart of a download that needs a password, cookie or signed link that was never saved.
    SecretsLost,
    /// Extra: `UserRetry` while governance blocks. Goes to the pause instead of the network.
    UserRetryBlocked(PauseReason),
    /// Extra: `UserResume` refused before anything is written (no room above the storage reserve). Stays paused, for
    /// that reason.
    UserResumeBlocked(PauseReason),
    /// Extra (streams): the playlist can't be saved (protected, live or unsupported). Probe or transfer.
    StreamRefused(DlError),
    /// Extra (streams): Kotlin could not join the video and audio parts.
    MuxFailed,
    /// Extra (streams): Retry after `MuxFailed` runs the join again, nothing is fetched.
    RetryMux,
    /// Extra: Download again on a finished download whose file was deleted outside Maglev. The driver has already
    /// dropped every byte the record held, so this is a new probe, not a resume.
    UserRedownload,
    /// Extra: `UserRedownload` while governance blocks. Goes to the pause instead of the network.
    UserRedownloadBlocked(PauseReason),
    /// Extra: "Start over with this link" on a paused download. The driver has already dropped the bytes of the old
    /// file and bound the new link, so this is a new probe, not a resume.
    UserStartOver,
    /// Extra: `UserStartOver` while governance blocks. It stays paused, now for that rule, on the new link.
    UserStartOverBlocked(PauseReason),
    /// Extra (share links): reading the share link ended on one of the `Share*` errors. Probe or transfer; a page is
    /// never saved, so nothing of the answer is kept.
    ShareRefused(DlError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    DiskFull,
    /// "Server sent the whole file again; starting over."
    ServerSentWholeFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Persist,
    Probe,
    CreatePart,
    StartSegments,
    Notice(Notice),
    CancelTasks,
    FlushSidecar,
    Backoff,
    RetrySegment,
    KeepPart,
    TruncatePart,
    RestartFromZero,
    RenamePart,
    MediaScan,
    NotifyFinished,
    KeepFile,
    RebindUrl,
    DeletePartIf(bool),
    /// `Add` with another scheme: the call returns `INVALID_SOURCE`.
    RejectInvalidSource,
}

/// One transition. Events that have no row for the current state leave it unchanged with no effects.
pub fn step(state: State, event: Event) -> (State, Vec<Effect>) {
    use Event as E;
    use State as S;

    // `Remove` applies to every state.
    if let E::Remove { delete_files } = event {
        return (S::Gone, vec![Effect::CancelTasks, Effect::DeletePartIf(delete_files)]);
    }
    // `SecretsLost`: what the link needs was only in memory. Everything that is not over waits for a new link.
    if event == E::SecretsLost {
        return match state {
            S::Resolving | S::Queued | S::Downloading | S::Paused(_) | S::Verifying => {
                (S::NeedsLink, vec![Effect::CancelTasks, Effect::KeepPart])
            }
            other => (other, vec![]),
        };
    }
    if event == E::RestoreStartPaused {
        return match state {
            S::Resolving | S::Queued => (S::Paused(PauseReason::User), vec![]),
            other => (other, vec![]),
        };
    }
    // `Restore`: a download that was working when the process died goes back in the queue.
    if event == E::Restore {
        return match state {
            S::Downloading | S::Resolving => (S::Queued, vec![]),
            other => (other, vec![]),
        };
    }

    match (state, event) {
        (S::None, E::Add { url_ok: true }) => (S::Resolving, vec![Effect::Persist, Effect::Probe]),
        (S::None, E::Add { url_ok: false }) => (S::None, vec![Effect::RejectInvalidSource]),
        // Extra: blocked by governance before the first request.
        (S::None, E::AddBlocked(r)) => (S::Paused(r), vec![Effect::Persist]),

        (S::Resolving, E::ProbeOk { slot_free, gov_allows, space_ok }) => {
            if !space_ok {
                (S::Paused(PauseReason::Storage), vec![Effect::Notice(Notice::DiskFull)])
            } else if slot_free && gov_allows {
                (S::Downloading, vec![Effect::CreatePart, Effect::StartSegments])
            } else {
                (S::Queued, vec![])
            }
        }
        (S::Resolving, E::ProbeAuth) => (S::NeedsLink, vec![]),
        (S::Resolving, E::ProbeStatus) => (S::Error(DlError::HttpStatus), vec![]),
        (S::Resolving, E::ProbeHtml { url_looks_like_file: true }) => {
            (S::Error(DlError::NotAFile), vec![])
        }
        (S::Resolving, E::NetErr) => (S::Error(DlError::Network), vec![]),
        (S::Resolving, E::LocalRedirect) => (S::Error(DlError::LocalRedirect), vec![]),
        (S::Resolving, E::LanAddress) => (S::Error(DlError::LanAddress), vec![]),
        // Extra: the user pauses while the probe runs. The probe is cancelled; it runs again from `Downloading`.
        (S::Resolving, E::UserPause) => (S::Paused(PauseReason::User), vec![Effect::CancelTasks]),
        // Extra: governance blocks while the probe runs. The probe is cancelled; it runs again from `Downloading`.
        (S::Resolving, E::GovBlock(r)) => (S::Paused(r), vec![Effect::CancelTasks]),

        (S::Queued, E::SlotFree { gov_allows: true }) => (S::Downloading, vec![Effect::StartSegments]),
        // Extra: a queued download can be paused by the user.
        (S::Queued, E::UserPause) => (S::Paused(PauseReason::User), vec![]),
        // Extra: a queued download pauses with the governance reason (`offline`).
        (S::Queued, E::GovBlock(r)) => (S::Paused(r), vec![]),

        (S::Downloading, E::UserPause) => {
            (S::Paused(PauseReason::User), vec![Effect::CancelTasks, Effect::FlushSidecar])
        }
        (S::Downloading, E::GovBlock(r)) => {
            (S::Paused(r), vec![Effect::CancelTasks, Effect::FlushSidecar])
        }

        // Extra: Pause all holds a download that governance already paused. The user pause then survives `GovClear`.
        (S::Paused(r), E::UserPause) if r != PauseReason::User => (S::Paused(PauseReason::User), vec![]),
        // The user's pause wins over every governance clear.
        (S::Paused(PauseReason::User), E::GovClear(_)) => (S::Paused(PauseReason::User), vec![]),
        (S::Paused(r), E::GovClear(r2)) if r == r2 => (S::Queued, vec![]),
        (S::Paused(_), E::UserResume) => (S::Queued, vec![]),
        (S::Paused(_), E::UserResumeBlocked(r)) => (S::Paused(r), vec![]),

        (S::Downloading, E::Transient { attempts }) => {
            if attempts < max_attempts() {
                (S::Downloading, vec![Effect::Backoff, Effect::RetrySegment])
            } else {
                (S::Error(DlError::Network), vec![Effect::KeepPart])
            }
        }
        // Extra: too slow or silent. Same shape as `Transient`, with its own, smaller budget.
        (S::Downloading, E::Stalled { attempts }) => {
            if attempts < MAX_STALL_ATTEMPTS {
                (S::Downloading, vec![Effect::Backoff, Effect::RetrySegment])
            } else {
                (S::Error(DlError::Stalled), vec![Effect::KeepPart])
            }
        }
        (S::Downloading, E::Got200OnResume) => (
            S::Downloading,
            vec![
                Effect::TruncatePart,
                Effect::RestartFromZero,
                Effect::Notice(Notice::ServerSentWholeFile),
            ],
        ),
        (S::Downloading, E::ValidatorChanged) => (S::Error(DlError::FileChanged), vec![Effect::KeepPart]),
        (S::Downloading, E::ChangedAtEnd) => (S::Error(DlError::ChangedWhileDownloading), vec![Effect::KeepPart]),
        (S::Downloading, E::Got416 { held_equals_total: true }) => (S::Verifying, vec![]),
        (S::Downloading, E::Got416 { held_equals_total: false }) => {
            (S::Error(DlError::FileChanged), vec![Effect::KeepPart])
        }
        (S::Downloading, E::Auth) => (S::NeedsLink, vec![Effect::KeepPart]),
        (S::Downloading, E::Enospc) => (S::Paused(PauseReason::Storage), vec![Effect::FlushSidecar]),
        (S::Downloading, E::Eacces) => (S::Error(DlError::Permission), vec![]),
        (S::Downloading, E::StorageGone) => (S::Error(DlError::StorageUnavailable), vec![Effect::KeepPart]),
        (S::Downloading, E::FileTooLarge) => (S::Error(DlError::FileTooLarge), vec![]),
        (S::Downloading, E::LocalRedirect) => (S::Error(DlError::LocalRedirect), vec![]),
        (S::Downloading, E::LanAddress) => (S::Error(DlError::LanAddress), vec![]),
        (S::Downloading, E::NotAFile) => (S::Error(DlError::NotAFile), vec![]),
        (S::Downloading, E::AllBytes) => (S::Verifying, vec![]),
        // Extra.
        (S::Downloading, E::HttpFatal) => (S::Error(DlError::HttpStatus), vec![Effect::KeepPart]),

        (S::Verifying, E::HashOk) => (
            S::Finished,
            vec![Effect::RenamePart, Effect::MediaScan, Effect::NotifyFinished],
        ),
        (S::Verifying, E::HashBad) => (S::Error(DlError::ChecksumMismatch), vec![Effect::KeepFile]),

        // Extra: the link is dead, the bytes are not.
        (S::Error(DlError::HttpStatus), E::LinkDied) => (S::NeedsLink, vec![Effect::KeepPart]),

        (S::NeedsLink, E::NewLink { matches: true }) => (S::Queued, vec![Effect::RebindUrl]),
        (S::NeedsLink, E::NewLink { matches: false }) => (S::Error(DlError::FileChanged), vec![]),
        // Extra: a paused download takes a link to the same file and stays paused; resuming is the user's call.
        // Another file changes nothing here: the driver refuses it and the app asks Keep the old link or Start over.
        (S::Paused(r), E::NewLink { matches: true }) => (S::Paused(r), vec![Effect::RebindUrl]),
        (S::Paused(_), E::UserStartOver) => (S::Resolving, vec![Effect::Probe]),
        (S::Paused(_), E::UserStartOverBlocked(r)) => (S::Paused(r), vec![]),
        // Extra: Start over from a wait for a new link that holds bytes no link can prove (a link that sends the file
        // whole with nothing to compare). The driver has already dropped them, so this is a new probe too.
        (S::NeedsLink, E::UserStartOver) => (S::Resolving, vec![Effect::Probe]),
        (S::NeedsLink, E::UserStartOverBlocked(r)) => (S::Paused(r), vec![]),

        // Extra (streams).
        (S::Resolving, E::StreamRefused(e)) => (S::Error(e), vec![]),
        (S::Downloading, E::StreamRefused(e)) => (S::Error(e), vec![Effect::KeepPart]),
        (S::Verifying, E::MuxFailed) => (S::Error(DlError::MuxFailed), vec![Effect::KeepPart]),
        (S::Error(DlError::MuxFailed), E::RetryMux) => (S::Verifying, vec![]),

        // Extra (share links). The bytes already on disk stay for Retry, which reads the share link again.
        (S::Resolving, E::ShareRefused(e)) => (S::Error(e), vec![]),
        (S::Downloading, E::ShareRefused(e)) => (S::Error(e), vec![Effect::KeepPart]),

        (S::Error(_), E::UserRetry) => (S::Resolving, vec![Effect::Probe]),
        (S::Error(_), E::UserRetryBlocked(r)) => (S::Paused(r), vec![]),

        (S::Finished, E::UserRedownload) => (S::Resolving, vec![Effect::Probe]),
        (S::Finished, E::UserRedownloadBlocked(r)) => (S::Paused(r), vec![]),

        (s, _) => (s, vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Effect as F;
    use Event as E;
    use State as S;

    fn ok(slot_free: bool, gov_allows: bool, space_ok: bool) -> Event {
        E::ProbeOk { slot_free, gov_allows, space_ok }
    }

    // ---- one test per table row ----

    #[test]
    fn add_with_http_url_resolves() {
        assert_eq!(step(S::None, E::Add { url_ok: true }), (S::Resolving, vec![F::Persist, F::Probe]));
    }

    #[test]
    fn add_with_other_scheme_is_rejected() {
        assert_eq!(
            step(S::None, E::Add { url_ok: false }),
            (S::None, vec![F::RejectInvalidSource])
        );
    }

    #[test]
    fn probe_ok_with_slot_governance_and_space_starts() {
        assert_eq!(
            step(S::Resolving, ok(true, true, true)),
            (S::Downloading, vec![F::CreatePart, F::StartSegments])
        );
    }

    #[test]
    fn probe_ok_with_no_slot_queues() {
        assert_eq!(step(S::Resolving, ok(false, true, true)), (S::Queued, vec![]));
    }

    #[test]
    fn probe_ok_with_governance_blocking_queues() {
        assert_eq!(step(S::Resolving, ok(true, false, true)), (S::Queued, vec![]));
    }

    #[test]
    fn probe_ok_with_low_space_pauses_for_storage() {
        assert_eq!(
            step(S::Resolving, ok(true, true, false)),
            (S::Paused(PauseReason::Storage), vec![F::Notice(Notice::DiskFull)])
        );
    }

    #[test]
    fn probe_auth_needs_a_link() {
        assert_eq!(step(S::Resolving, E::ProbeAuth), (S::NeedsLink, vec![]));
    }

    #[test]
    fn probe_status_is_http_status_error() {
        assert_eq!(step(S::Resolving, E::ProbeStatus), (S::Error(DlError::HttpStatus), vec![]));
    }

    #[test]
    fn probe_html_for_a_file_url_is_not_a_file() {
        assert_eq!(
            step(S::Resolving, E::ProbeHtml { url_looks_like_file: true }),
            (S::Error(DlError::NotAFile), vec![])
        );
    }

    #[test]
    fn probe_html_for_a_page_url_changes_nothing() {
        assert_eq!(
            step(S::Resolving, E::ProbeHtml { url_looks_like_file: false }),
            (S::Resolving, vec![])
        );
    }

    #[test]
    fn probe_network_error_is_network() {
        assert_eq!(step(S::Resolving, E::NetErr), (S::Error(DlError::Network), vec![]));
    }

    #[test]
    fn queued_slot_free_with_governance_starts() {
        assert_eq!(
            step(S::Queued, E::SlotFree { gov_allows: true }),
            (S::Downloading, vec![F::StartSegments])
        );
    }

    #[test]
    fn queued_slot_free_with_governance_blocking_waits() {
        assert_eq!(step(S::Queued, E::SlotFree { gov_allows: false }), (S::Queued, vec![]));
    }

    #[test]
    fn queued_user_pause_pauses() {
        assert_eq!(step(S::Queued, E::UserPause), (S::Paused(PauseReason::User), vec![]));
    }

    #[test]
    fn downloading_user_pause_pauses() {
        assert_eq!(
            step(S::Downloading, E::UserPause),
            (S::Paused(PauseReason::User), vec![F::CancelTasks, F::FlushSidecar])
        );
    }

    #[test]
    fn downloading_gov_block_pauses_with_the_reason() {
        assert_eq!(
            step(S::Downloading, E::GovBlock(PauseReason::Network)),
            (S::Paused(PauseReason::Network), vec![F::CancelTasks, F::FlushSidecar])
        );
    }

    #[test]
    fn user_pause_wins_over_gov_clear() {
        assert_eq!(
            step(S::Paused(PauseReason::User), E::GovClear(PauseReason::Network)),
            (S::Paused(PauseReason::User), vec![])
        );
        assert_eq!(
            step(S::Paused(PauseReason::User), E::GovClear(PauseReason::User)),
            (S::Paused(PauseReason::User), vec![])
        );
    }

    #[test]
    fn gov_clear_of_the_same_reason_queues() {
        assert_eq!(
            step(S::Paused(PauseReason::Battery), E::GovClear(PauseReason::Battery)),
            (S::Queued, vec![])
        );
    }

    #[test]
    fn gov_clear_of_another_reason_changes_nothing() {
        assert_eq!(
            step(S::Paused(PauseReason::Battery), E::GovClear(PauseReason::Network)),
            (S::Paused(PauseReason::Battery), vec![])
        );
    }

    #[test]
    fn user_resume_queues_from_any_pause() {
        for r in [
            PauseReason::User,
            PauseReason::Schedule,
            PauseReason::Network,
            PauseReason::Battery,
            PauseReason::Storage,
            PauseReason::Offline,
        ] {
            assert_eq!(step(S::Paused(r), E::UserResume), (S::Queued, vec![]));
        }
    }

    #[test]
    fn transient_below_the_cap_backs_off_and_retries() {
        assert_eq!(
            step(S::Downloading, E::Transient { attempts: 9 }),
            (S::Downloading, vec![F::Backoff, F::RetrySegment])
        );
    }

    #[test]
    fn transient_at_the_cap_is_a_network_error() {
        assert_eq!(
            step(S::Downloading, E::Transient { attempts: 10 }),
            (S::Error(DlError::Network), vec![F::KeepPart])
        );
    }

    #[test]
    fn a_200_on_resume_of_the_same_file_restarts_from_zero() {
        assert_eq!(
            step(S::Downloading, E::Got200OnResume),
            (
                S::Downloading,
                vec![F::TruncatePart, F::RestartFromZero, F::Notice(Notice::ServerSentWholeFile)]
            )
        );
    }

    #[test]
    fn validator_change_is_file_changed() {
        assert_eq!(
            step(S::Downloading, E::ValidatorChanged),
            (S::Error(DlError::FileChanged), vec![F::KeepPart])
        );
    }

    #[test]
    fn a_416_with_everything_held_verifies() {
        assert_eq!(
            step(S::Downloading, E::Got416 { held_equals_total: true }),
            (S::Verifying, vec![])
        );
    }

    #[test]
    fn a_changed_file_at_the_end_keeps_the_part_and_is_not_finished() {
        assert_eq!(
            step(S::Downloading, E::ChangedAtEnd),
            (S::Error(DlError::ChangedWhileDownloading), vec![F::KeepPart])
        );
    }

    #[test]
    fn a_416_otherwise_is_file_changed() {
        assert_eq!(
            step(S::Downloading, E::Got416 { held_equals_total: false }),
            (S::Error(DlError::FileChanged), vec![F::KeepPart])
        );
    }

    #[test]
    fn auth_while_downloading_needs_a_link() {
        assert_eq!(step(S::Downloading, E::Auth), (S::NeedsLink, vec![F::KeepPart]));
    }

    #[test]
    fn enospc_pauses_for_storage() {
        assert_eq!(
            step(S::Downloading, E::Enospc),
            (S::Paused(PauseReason::Storage), vec![F::FlushSidecar])
        );
    }

    #[test]
    fn eacces_is_a_permission_error() {
        assert_eq!(step(S::Downloading, E::Eacces), (S::Error(DlError::Permission), vec![]));
    }

    #[test]
    fn all_bytes_verifies() {
        assert_eq!(step(S::Downloading, E::AllBytes), (S::Verifying, vec![]));
    }

    #[test]
    fn http_fatal_while_downloading_is_http_status() {
        assert_eq!(
            step(S::Downloading, E::HttpFatal),
            (S::Error(DlError::HttpStatus), vec![F::KeepPart])
        );
    }

    #[test]
    fn hash_ok_finishes() {
        assert_eq!(
            step(S::Verifying, E::HashOk),
            (S::Finished, vec![F::RenamePart, F::MediaScan, F::NotifyFinished])
        );
    }

    #[test]
    fn hash_bad_is_a_checksum_error() {
        assert_eq!(
            step(S::Verifying, E::HashBad),
            (S::Error(DlError::ChecksumMismatch), vec![F::KeepFile])
        );
    }

    #[test]
    fn new_link_that_matches_requeues() {
        assert_eq!(
            step(S::NeedsLink, E::NewLink { matches: true }),
            (S::Queued, vec![F::RebindUrl])
        );
    }

    #[test]
    fn new_link_that_differs_is_file_changed() {
        assert_eq!(
            step(S::NeedsLink, E::NewLink { matches: false }),
            (S::Error(DlError::FileChanged), vec![])
        );
    }

    #[test]
    fn paused_download_takes_a_link_to_the_same_file_and_stays_paused() {
        for r in [PauseReason::User, PauseReason::Network, PauseReason::Storage] {
            assert_eq!(step(S::Paused(r), E::NewLink { matches: true }), (S::Paused(r), vec![F::RebindUrl]));
        }
    }

    #[test]
    fn paused_download_is_untouched_by_a_link_to_another_file() {
        assert_eq!(
            step(S::Paused(PauseReason::User), E::NewLink { matches: false }),
            (S::Paused(PauseReason::User), vec![])
        );
    }

    #[test]
    fn a_resume_without_room_stays_paused_and_starts_nothing() {
        for r in [PauseReason::User, PauseReason::Network, PauseReason::Storage] {
            assert_eq!(step(S::Paused(r), E::UserResumeBlocked(PauseReason::Storage)), (S::Paused(PauseReason::Storage), vec![]));
        }
        // Only a paused download is resumed.
        for s in [S::Queued, S::Downloading, S::Resolving, S::Finished] {
            assert_eq!(step(s, E::UserResumeBlocked(PauseReason::Storage)), (s, vec![]));
        }
    }

    #[test]
    fn start_over_probes_only_from_a_pause_or_a_wait_for_a_link() {
        for s in [S::Paused(PauseReason::User), S::NeedsLink] {
            assert_eq!(step(s, E::UserStartOver), (S::Resolving, vec![F::Probe]), "{s:?}");
            assert_eq!(
                step(s, E::UserStartOverBlocked(PauseReason::Network)),
                (S::Paused(PauseReason::Network), vec![]),
                "{s:?}"
            );
        }
        // Resumed (or anything else) while the link was checked: no second transfer.
        for s in [S::Queued, S::Downloading, S::Resolving, S::Finished] {
            assert_eq!(step(s, E::UserStartOver), (s, vec![]));
        }
    }

    #[test]
    fn new_link_on_a_working_download_changes_nothing() {
        for s in [S::Queued, S::Downloading, S::Resolving, S::Verifying] {
            assert_eq!(step(s, E::NewLink { matches: true }), (s, vec![]));
        }
    }

    #[test]
    fn retry_from_any_error_probes_again() {
        for e in [
            DlError::HttpStatus,
            DlError::Network,
            DlError::FileChanged,
            DlError::ChangedWhileDownloading,
            DlError::NotAFile,
            DlError::ChecksumMismatch,
            DlError::Permission,
            DlError::LocalRedirect,
            DlError::StorageUnavailable,
            DlError::FileTooLarge,
        ] {
            assert_eq!(step(S::Error(e), E::UserRetry), (S::Resolving, vec![F::Probe]));
        }
    }

    #[test]
    fn remove_from_any_state_deletes_when_asked() {
        for s in [
            S::Resolving,
            S::Queued,
            S::Downloading,
            S::Paused(PauseReason::User),
            S::Verifying,
            S::Finished,
            S::NeedsLink,
            S::Error(DlError::Network),
        ] {
            assert_eq!(
                step(s, E::Remove { delete_files: true }),
                (S::Gone, vec![F::CancelTasks, F::DeletePartIf(true)])
            );
            assert_eq!(
                step(s, E::Remove { delete_files: false }),
                (S::Gone, vec![F::CancelTasks, F::DeletePartIf(false)])
            );
        }
    }

    #[test]
    fn restore_requeues_a_download_that_was_working() {
        assert_eq!(step(S::Downloading, E::Restore), (S::Queued, vec![]));
        assert_eq!(step(S::Resolving, E::Restore), (S::Queued, vec![]));
    }

    #[test]
    fn restore_keeps_every_other_state() {
        for s in [
            S::Queued,
            S::Paused(PauseReason::User),
            S::Paused(PauseReason::Storage),
            S::Finished,
            S::NeedsLink,
            S::Error(DlError::Network),
        ] {
            assert_eq!(step(s, E::Restore), (s, vec![]));
        }
    }

    #[test]
    fn add_while_blocked_pauses_without_a_probe() {
        let (s, fx) = step(S::None, E::AddBlocked(PauseReason::Network));
        assert_eq!(s, S::Paused(PauseReason::Network));
        assert!(!fx.contains(&F::Probe));
        assert_eq!(fx, vec![F::Persist]);
    }

    #[test]
    fn retry_while_blocked_pauses_without_a_probe() {
        let (s, fx) = step(S::Error(DlError::Network), E::UserRetryBlocked(PauseReason::Network));
        assert_eq!(s, S::Paused(PauseReason::Network));
        assert!(fx.is_empty());
    }

    #[test]
    fn offline_pauses_downloading_queued_and_resolving() {
        let off = E::GovBlock(PauseReason::Offline);
        assert_eq!(
            step(S::Downloading, off),
            (S::Paused(PauseReason::Offline), vec![F::CancelTasks, F::FlushSidecar])
        );
        assert_eq!(step(S::Queued, off), (S::Paused(PauseReason::Offline), vec![]));
        assert_eq!(step(S::Resolving, off), (S::Paused(PauseReason::Offline), vec![F::CancelTasks]));
    }

    #[test]
    fn offline_clears_back_to_the_queue() {
        assert_eq!(
            step(S::Paused(PauseReason::Offline), E::GovClear(PauseReason::Offline)),
            (S::Queued, vec![])
        );
        assert_eq!(
            step(S::Paused(PauseReason::User), E::GovClear(PauseReason::Offline)),
            (S::Paused(PauseReason::User), vec![])
        );
        assert_eq!(PauseReason::Offline.as_str(), "offline");
    }

    #[test]
    fn local_redirect_is_an_error_while_probing_or_downloading() {
        assert_eq!(step(S::Resolving, E::LocalRedirect), (S::Error(DlError::LocalRedirect), vec![]));
        assert_eq!(step(S::Downloading, E::LocalRedirect), (S::Error(DlError::LocalRedirect), vec![]));
        assert_eq!(DlError::LocalRedirect.as_str(), "LOCAL_REDIRECT");
    }

    #[test]
    fn a_page_in_the_get_is_not_a_file() {
        assert_eq!(step(S::Downloading, E::NotAFile), (S::Error(DlError::NotAFile), vec![]));
    }

    #[test]
    fn storage_faults_are_storage_errors() {
        assert_eq!(
            step(S::Downloading, E::StorageGone),
            (S::Error(DlError::StorageUnavailable), vec![F::KeepPart])
        );
        assert_eq!(step(S::Downloading, E::FileTooLarge), (S::Error(DlError::FileTooLarge), vec![]));
        assert_eq!(DlError::StorageUnavailable.as_str(), "STORAGE_UNAVAILABLE");
        assert_eq!(DlError::FileTooLarge.as_str(), "FILE_TOO_LARGE");
    }

    #[test]
    fn events_without_a_row_change_nothing() {
        assert_eq!(step(S::Finished, E::UserPause), (S::Finished, vec![]));
        assert_eq!(step(S::Queued, E::AllBytes), (S::Queued, vec![]));
    }

    #[test]
    fn stall_retries_then_gives_up_with_its_own_error() {
        assert_eq!(
            step(S::Downloading, E::Stalled { attempts: 0 }),
            (S::Downloading, vec![F::Backoff, F::RetrySegment])
        );
        assert_eq!(
            step(S::Downloading, E::Stalled { attempts: MAX_STALL_ATTEMPTS - 1 }),
            (S::Downloading, vec![F::Backoff, F::RetrySegment])
        );
        assert_eq!(
            step(S::Downloading, E::Stalled { attempts: MAX_STALL_ATTEMPTS }),
            (S::Error(DlError::Stalled), vec![F::KeepPart])
        );
        assert_eq!(DlError::Stalled.as_str(), "STALLED");
    }

    #[test]
    fn a_stall_outside_downloading_changes_nothing() {
        for s in [S::Queued, S::Finished, S::Paused(PauseReason::User), S::NeedsLink] {
            assert_eq!(step(s, E::Stalled { attempts: 0 }), (s, vec![]));
        }
    }

    #[test]
    fn a_stalled_error_can_be_retried() {
        assert_eq!(step(S::Error(DlError::Stalled), E::UserRetry), (S::Resolving, vec![F::Probe]));
    }

    #[test]
    fn a_dead_link_goes_to_needs_link_keeping_the_part_and_only_from_a_status_error() {
        assert_eq!(step(S::Error(DlError::HttpStatus), E::LinkDied), (S::NeedsLink, vec![F::KeepPart]));
        for s in [S::Downloading, S::Finished, S::NeedsLink, S::Error(DlError::Network), S::Error(DlError::FileChanged), S::Gone] {
            assert_eq!(step(s, E::LinkDied), (s, vec![]), "{s:?}");
        }
    }

    #[test]
    fn lost_secrets_send_unfinished_downloads_to_needs_link() {
        for s in [
            S::Resolving,
            S::Queued,
            S::Downloading,
            S::Paused(PauseReason::User),
            S::Paused(PauseReason::Offline),
            S::Verifying,
        ] {
            assert_eq!(step(s, E::SecretsLost), (S::NeedsLink, vec![F::CancelTasks, F::KeepPart]), "{s:?}");
        }
    }

    #[test]
    fn lost_secrets_leave_finished_failed_and_waiting_for_link_alone() {
        for s in [S::Finished, S::NeedsLink, S::Error(DlError::Network), S::Gone, S::None] {
            assert_eq!(step(s, E::SecretsLost), (s, vec![]), "{s:?}");
        }
    }

    #[test]
    fn user_pause_while_probing_pauses_and_cancels() {
        assert_eq!(
            step(S::Resolving, E::UserPause),
            (S::Paused(PauseReason::User), vec![F::CancelTasks])
        );
    }

    #[test]
    fn user_pause_takes_over_a_governance_pause_and_survives_the_clear() {
        for r in [PauseReason::Network, PauseReason::Offline, PauseReason::Battery, PauseReason::Schedule, PauseReason::Storage] {
            let (s1, fx) = step(S::Paused(r), E::UserPause);
            assert_eq!((s1, fx), (S::Paused(PauseReason::User), vec![]));
            assert_eq!(step(s1, E::GovClear(r)), (S::Paused(PauseReason::User), vec![]));
        }
        assert_eq!(
            step(S::Paused(PauseReason::User), E::UserPause),
            (S::Paused(PauseReason::User), vec![])
        );
    }

    #[test]
    fn restore_of_a_start_paused_download_is_a_user_pause() {
        assert_eq!(step(S::Queued, E::RestoreStartPaused), (S::Paused(PauseReason::User), vec![]));
        assert_eq!(step(S::Resolving, E::RestoreStartPaused), (S::Paused(PauseReason::User), vec![]));
        assert_eq!(step(S::Finished, E::RestoreStartPaused), (S::Finished, vec![]));
        assert_eq!(step(S::Paused(PauseReason::Network), E::RestoreStartPaused), (S::Paused(PauseReason::Network), vec![]));
    }

    #[test]
    fn a_lan_address_is_its_own_error_and_can_be_retried() {
        assert_eq!(step(S::Resolving, E::LanAddress), (S::Error(DlError::LanAddress), vec![]));
        assert_eq!(step(S::Downloading, E::LanAddress), (S::Error(DlError::LanAddress), vec![]));
        assert_eq!(DlError::LanAddress.as_str(), "LAN_ADDRESS");
        assert_ne!(DlError::LanAddress.as_str(), DlError::LocalRedirect.as_str());
        assert_eq!(step(S::Error(DlError::LanAddress), E::UserRetry), (S::Resolving, vec![F::Probe]));
        assert_eq!(step(S::Queued, E::LanAddress), (S::Queued, vec![]));
    }

    #[test]
    fn stream_refusals_and_the_join() {
        for e in [DlError::StreamProtected, DlError::StreamLive, DlError::StreamUnsupported] {
            assert_eq!(step(S::Resolving, E::StreamRefused(e)), (S::Error(e), vec![]));
            assert_eq!(step(S::Downloading, E::StreamRefused(e)), (S::Error(e), vec![F::KeepPart]));
        }
        assert_eq!(DlError::StreamProtected.as_str(), "STREAM_PROTECTED");
        assert_eq!(DlError::StreamLive.as_str(), "STREAM_LIVE");
        assert_eq!(DlError::StreamUnsupported.as_str(), "STREAM_UNSUPPORTED");
        assert_eq!(DlError::MuxFailed.as_str(), "MUX_FAILED");
        assert_eq!(step(S::Verifying, E::MuxFailed), (S::Error(DlError::MuxFailed), vec![F::KeepPart]));
        assert_eq!(step(S::Error(DlError::MuxFailed), E::RetryMux), (S::Verifying, vec![]));
        // RetryMux means nothing for any other error, and a stream error retries as a new probe.
        assert_eq!(step(S::Error(DlError::Network), E::RetryMux), (S::Error(DlError::Network), vec![]));
        assert_eq!(step(S::Error(DlError::StreamLive), E::UserRetry), (S::Resolving, vec![F::Probe]));
        // A join that works finishes like a verified file.
        assert_eq!(
            step(S::Verifying, E::HashOk),
            (S::Finished, vec![F::RenamePart, F::MediaScan, F::NotifyFinished])
        );
    }

    #[test]
    fn a_share_link_that_cannot_be_read_ends_on_its_own_error_and_retry_reads_it_again() {
        assert_eq!(step(S::Resolving, E::ShareRefused(DlError::ShareQuota)), (S::Error(DlError::ShareQuota), vec![]));
        assert_eq!(
            step(S::Downloading, E::ShareRefused(DlError::SharePrivate)),
            (S::Error(DlError::SharePrivate), vec![F::KeepPart])
        );
        assert_eq!(step(S::Queued, E::ShareRefused(DlError::ShareGone)), (S::Queued, vec![]));
        assert_eq!(step(S::Error(DlError::ShareChanged), E::UserRetry), (S::Resolving, vec![F::Probe]));
        assert_eq!(DlError::ShareNotAFile.as_str(), "SHARE_NOT_A_FILE");
    }

    #[test]
    fn download_again_only_from_finished() {
        assert_eq!(step(S::Finished, E::UserRedownload), (S::Resolving, vec![F::Probe]));
        assert_eq!(
            step(S::Finished, E::UserRedownloadBlocked(PauseReason::Network)),
            (S::Paused(PauseReason::Network), vec![])
        );
        // Anywhere else it means nothing: a running, paused or failed download has its own buttons.
        for s in [S::Downloading, S::Queued, S::Paused(PauseReason::User), S::NeedsLink, S::Error(DlError::Network)] {
            assert_eq!(step(s, E::UserRedownload), (s, vec![]));
        }
        // A plain Retry still refuses a finished download.
        assert_eq!(step(S::Finished, E::UserRetry), (S::Finished, vec![]));
    }
}
