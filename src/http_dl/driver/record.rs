//! One download as the list stores and reports it.

use super::*;

// ---- records ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DlErrInfo {
    pub code: String,
    pub message: String,
    pub http_status: Option<u16>,
}

/// What survives a restart. Credentials and request headers are runtime only (see `Live`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DlRecord {
    pub id: String,
    /// The link without user name, password, or fragment.
    pub url: String,
    pub final_url: Option<String>,
    /// Empty until the probe has run.
    pub name: String,
    pub requested_name: Option<String>,
    /// Use `requested_name` exactly (extension included) for a stream or joined pair, instead of `<base>[ <h>p].mp4`.
    pub keep_name: bool,
    pub folder: String,
    pub state: State,
    pub paused_tag: Option<String>,
    pub size: Option<u64>,
    pub held: u64,
    pub validator: Option<String>,
    pub resumable: bool,
    pub added_at: i64,
    pub down_limit_bps: u64,
    pub segments: u32,
    /// The probe answered `Range: bytes=0-0` with 206 and the server says `Accept-Ranges: bytes`.
    pub parts_ok: bool,
    /// A segment was refused or the file drifted: this download stays on one connection for good.
    pub split_off: bool,
    /// Mobile data refused this download (the server answered a mobile part differently): Boost never tries it again.
    pub boost_off: bool,
    pub start_paused: bool,
    pub status: Option<u16>,
    pub error: Option<DlErrInfo>,
    pub notice: Option<String>,
    /// The link needs something that is never saved: a user name and password, a cookie, or a signed query.
    /// The flag is saved, the secret is not. After a restart the download waits for a new link (`AUTH_REQUIRED`).
    pub needs_login: bool,
    /// The link itself carried a user name and password. Only then is a 403 a sign-in problem (`AUTH_REQUIRED`);
    /// cookies from the in-app browser never set this. Not a secret.
    pub link_login: bool,
    /// The user allowed the typed host to be on the local network. Not a secret.
    pub allow_lan: bool,
    /// The addresses of that host when it was allowed; its lookups may only return these.
    pub lan_pinned: Vec<String>,
    /// The page a browser download was found on, so the app can load it again when the link expires. In memory it is
    /// whole; on disk a secret-looking query is cut off (`persisted`). Records from before this field load as None.
    #[serde(default)]
    pub page_url: Option<String>,
    /// Started from a video-site read, so the app may read `page_url` again for a fresh link on any site, not only a
    /// listed one. Downloads the browser found, plain links and records from before this field are false.
    #[serde(default)]
    pub from_read: bool,
    /// The caller's mark from the add (`origin` option). Records from before this field load as None.
    #[serde(default)]
    pub origin: Option<String>,
    /// Saves sound only. `None` for records from before this field and for adds that did not say: the app then tells
    /// sound by the extension. `Some(false)` would claim the record is not sound, which an old record can't know.
    #[serde(default)]
    pub sound: Option<bool>,
    /// The Stats tag the app gave with the add. Records from before this field load as None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<StatsTag>,
    /// Set for an HLS or DASH download: ids and counts, nothing secret.
    pub stream: Option<StreamRec>,
    /// All bytes of a stream with separate video and audio parts (or a single file waiting for audio extraction or an
    /// MP4 rewrap) are in.
    pub mux_needed: bool,
    /// An HLS stream of one MPEG-TS track: once its bytes are in, Kotlin rewraps `<name>.part` into the MP4 `<name>`
    /// (no re-encoding). When that can't be done the bytes are kept and the download finishes as a `.ts` file instead
    /// (`finish_mux`). Set once, when the first probe picks the name; records from before this field load as false
    /// and keep finishing as `.ts`. Never set for an audio save.
    #[serde(default)]
    pub remux_to_mp4: bool,
    /// The `.ts` name a failed rewrap finishes under. Saved before `<name>.part` is renamed to it, so a restart in
    /// between finds the renamed file (`keep_as_ts`). None until a rewrap fails.
    #[serde(default)]
    pub ts_fallback: Option<String>,
    /// Download a single video file, then extract its audio track into `<name>` during `Verifying`.
    pub extract_audio: bool,
    /// Set when the extracted sound is converted (MP3). `None` keeps the site's sound as it is.
    pub audio_convert: Option<AudioConvert>,
    /// How far the conversion has come, in thousandths. Not saved: a restart starts the conversion over. `None` = unknown.
    #[serde(skip)]
    pub mux_progress: Option<u16>,
    /// "Resume anyway": the exemptable rule tags do not pause this download.
    /// Cleared when it finishes or the user pauses it. Saved, so it survives a restart.
    pub allowed_anyway: bool,
    /// Active time, finish time, bytes by network. Records from before 0.26 load with zeros.
    pub timing: Timing,
    /// The link came from a debrid service and is a secret: saved without its query, never logged.
    pub secret_link: bool,
    /// The debrid job that owns this download, and the file of the torrent it holds.
    pub debrid_job_id: Option<String>,
    pub file_key: Option<String>,
    /// The user had paused this download (by hand, or with Stop Maglev) when the app stopped, and the restart lost its
    /// link. It waits for a fresh link like any other, then goes back to paused instead of starting by itself. Saved,
    /// so a second restart before the link comes keeps it; cleared when the download leaves the wait any other way.
    pub resume_paused: bool,
    /// Unsorted root folder captured when sort-by-type is waiting on first probe (or sorted).
    pub base_folder: Option<String>,
    /// True while type-folder classification is deferred until the first server probe.
    pub sort_pending: bool,
    /// Chosen type folder name, or None when unsorted.
    pub sorted_into: Option<String>,
    /// True when creating/writing the type folder failed (non-ENOSPC) and we fell back to root.
    pub sort_fallback: bool,
    /// The playlist folder kept while the type folder waits for the first probe; it goes inside the type folder. Once the
    /// folder is fixed it is part of `folder` and `sorted_into`, and this is no longer read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subfolder: Option<String>,
    /// Explicit category hint captured at Add while type-folder resolution waits for first probe.
    #[serde(default)]
    pub sort_category: Option<String>,
    /// Type folder names as they were at Add, used when the type is known later. Absent in older
    /// records, which then read the current names.
    #[serde(default)]
    pub sort_folders: Option<crate::config::SortByTypeFolders>,
    /// The video this download is, when it came from a site read: used to recognise Maglev's own earlier files of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<crate::http_dl::existing::VideoMark>,
    /// A file already in the folder waits for the user's answer; the download stays paused until it comes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<crate::http_dl::existing::Existing>,
    /// This download continues Maglev's own part files of the same video: before a stream track goes on, its last
    /// whole segment is fetched again and compared. Cleared once checked.
    #[serde(default)]
    pub adopted: bool,
    /// The file was already in the folder before this add: a finished file kept as it is, or an earlier part this
    /// download carried on from. Removing the download "with its files" from a list's Undo must leave such a file
    /// alone, since the add didn't make it on its own.
    #[serde(default)]
    pub kept_existing: bool,
    /// The link answered a resume with a web page (or anything but the file) while bytes were held, so the download
    /// waits for a new link as an expired link, not as a sign in. Not saved: on a restart the saved `LINK_EXPIRED`
    /// error keeps it. Cleared when the download starts again.
    #[serde(skip)]
    pub page_on_resume: bool,
    /// The resume that sent the download to wait for a new link got what looks like the whole file (file bytes as a
    /// 200) with nothing to prove it is the same file. The same link would answer the same way every time, so
    /// pasting it again starts over from 0 instead of waiting again. Saved, since the same paste after a restart
    /// would loop too; cleared when the download starts again.
    #[serde(default)]
    pub unproven_whole: bool,
    /// The link's only secret is its query (a TorBox direct link with `?token=`, a signed CDN link): no user name and
    /// password, no cookie, not a debrid job's link, not a video-site read, not a stream. The list still saves it
    /// without the query; Kotlin keeps the whole link in the phone's encrypted store and hands it back before the next
    /// start (`nativeSetKeptLinks`), so the restart doesn't lose it. Saved; not a secret.
    #[serde(default)]
    pub keep_link: bool,
}

impl Default for DlRecord {
    fn default() -> Self {
        DlRecord {
            id: String::new(),
            url: String::new(),
            final_url: None,
            name: String::new(),
            requested_name: None,
            keep_name: false,
            folder: String::new(),
            state: State::Resolving,
            paused_tag: None,
            size: None,
            held: 0,
            validator: None,
            resumable: false,
            added_at: 0,
            down_limit_bps: 0,
            segments: 1,
            parts_ok: false,
            split_off: false,
            boost_off: false,
            start_paused: false,
            status: None,
            error: None,
            notice: None,
            needs_login: false,
            link_login: false,
            allow_lan: false,
            lan_pinned: Vec::new(),
            page_url: None,
            from_read: false,
            origin: None,
            sound: None,
            stats: None,
            stream: None,
            mux_needed: false,
            remux_to_mp4: false,
            ts_fallback: None,
            extract_audio: false,
            audio_convert: None,
            mux_progress: None,
            allowed_anyway: false,
            // Not `Timing::new()`: a record read from an old file must stay untracked (no made-up finish time).
            timing: Timing::default(),
            secret_link: false,
            debrid_job_id: None,
            file_key: None,
            resume_paused: false,
            base_folder: None,
            sort_pending: false,
            sorted_into: None,
            sort_fallback: false,
            subfolder: None,
            sort_category: None,
            sort_folders: None,
            video: None,
            existing: None,
            adopted: false,
            kept_existing: false,
            page_on_resume: false,
            unproven_whole: false,
            keep_link: false,
        }
    }
}
