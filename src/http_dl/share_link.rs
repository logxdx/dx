//! Cloud share links: a Google Drive, MediaFire or OneDrive link opens the host's page, not the file. This module
//! recognises those links and finds the file's own address behind them, so they download like any file link.
//!
//! The download keeps the share link as its link; the address found here (`Resolved`) lives in memory only. Hosts
//! sign that address and the signature runs out (Drive's confirm token, MediaFire's download key, OneDrive's session
//! cookie), so a restart, a refused address, Retry and Change link all read the share link again
//! (`specs/cloud-share-links`). A page is never taken for the file: an answer is the file only when the host says so
//! (`Content-Disposition`, or a type that is not a web page); any other page is read here or ends on a plain error.
//!
//! How each host is read (checked live on 2026-12-08):
//! - Drive: `drive.usercontent.google.com/download?id=ID&export=download` answers small files directly. A file too
//!   large to scan answers a "Virus scan warning" page whose `#download-form` (action plus hidden `id`, `export`,
//!   `confirm`, `uuid`) is the address to follow, as gdown's `_parse_confirmation_page` does
//!   (github.com/wkentaro/gdown, gdown/download.py). A busy file answers "Too many users have viewed or downloaded
//!   this file recently" or "Download quota is exceeded". A private file sends the request to a Google sign-in page.
//!   Docs, Sheets and Slides have no file to download (they answer 404 on the download address), but their export
//!   and publish-as-file links answer with a file, so those stay plain file links.
//! - MediaFire: the file page holds `<a id="downloadButton" href="https://downloadNNN.mediafire.com/...">`, or the
//!   same address base64-encoded in `data-scrambled-url` (JDownloader's MediafireCom.java, pyload's
//!   MediafireCom.py). A removed or private file redirects to `/error.php?errno=N` (999 is private).
//! - OneDrive: the share link with `download=1` redirects to the file, but only when the cookies the first hops set
//!   go along; without them it ends on `login.live.com`. The anonymous `api.onedrive.com/v1.0/shares` call answers
//!   401 since late 2024 (learn.microsoft.com/en-us/answers/questions/2138092), so it is not used.

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_TYPE, COOKIE, LOCATION, RETRY_AFTER, SET_COOKIE, USER_AGENT,
};

use super::client::Client;
use super::redirect::CookiePicker;
use reqwest::Url;

/// Hops one read may take, redirects and pages together.
const MAX_HOPS: usize = 12;
/// Pages one read may parse (Drive: the warning page, then the file).
const MAX_PAGES: usize = 3;
/// A page bigger than this is not read further (a MediaFire file page is about 320 KB).
const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
/// One read, every hop and page together. Each request has its own connect and read time-outs, but a page that sends
/// a byte every few seconds, or a long chain of slow redirects, would keep a read going for minutes after the card and
/// the add sheet gave up on it. Past this the read ends as a network failure, which retries like one.
const RESOLVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(25);

const PRIVATE_MSG: &str = "This file is private. Ask the owner to share it with anyone who has the link.";
const QUOTA_MSG: &str = "Google says too many people downloaded this today. Try later.";
const DOCS_MSG: &str = "This is a Google Docs file, not a download.";
/// A download that ends on a Google app link no longer knows which app it was: the words name them all.
const GOOGLE_APP_MSG: &str = "This is a Google Docs, Sheets, Slides or Forms file, not a download.";
const SHEETS_MSG: &str = "This is a Google Sheets file, not a download.";
const SLIDES_MSG: &str = "This is a Google Slides file, not a download.";
const FORMS_MSG: &str = "This is a Google Forms page, not a download.";
const FOLDER_MSG: &str = "This link is a folder. Share a link to each file instead.";
const GONE_MSG: &str = "This file was deleted, or the link is wrong.";
/// Drive's old `open?id=` links named folders and Google Docs files as well as files, and the download address answers
/// 404 for both: such a link can't be told from a deleted file, so the words cover all three.
const OPEN_GONE_MSG: &str = "This old Drive link isn't a file Maglev can download: it may be a folder, a Google Docs file or a deleted file. Share a link to the file itself.";
const CHANGED_MSG: &str = "Maglev couldn't find the file on this page. Try again later.";
const CHECK_MSG: &str = "MediaFire asked for a browser check. Try again later.";
/// OneDrive's 403: the link was removed, or it is shared only with people who sign in.
const ONEDRIVE_PRIVATE_MSG: &str = "This OneDrive link is private or was removed. Ask for a link that anyone can open.";

/// Why a share link has no file to give. Each is its own error code with its own words and button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareProblem {
    /// A sign-in page, or 401/403: the file is not shared with everyone who has the link.
    Private,
    /// Drive's download quota for the file is used up for now.
    Quota,
    /// A Google Docs, Sheets, Slides or Forms link.
    NotAFile,
    /// A folder link.
    Folder,
    /// 404 or 410, or MediaFire's error page: the file is gone or the link is wrong.
    Gone,
    /// A page Maglev can't read: the host changed it, or asked for a browser check.
    Changed,
}

impl ShareProblem {
    pub fn code(self) -> &'static str {
        match self {
            ShareProblem::Private => "SHARE_PRIVATE",
            ShareProblem::Quota => "SHARE_QUOTA",
            ShareProblem::NotAFile => "SHARE_NOT_A_FILE",
            ShareProblem::Folder => "SHARE_FOLDER",
            ShareProblem::Gone => "SHARE_GONE",
            ShareProblem::Changed => "SHARE_CHANGED",
        }
    }

    /// The error state of a download that failed this way.
    pub fn dl_error(self) -> super::machine::DlError {
        use super::machine::DlError;
        match self {
            ShareProblem::Private => DlError::SharePrivate,
            ShareProblem::Quota => DlError::ShareQuota,
            ShareProblem::NotAFile => DlError::ShareNotAFile,
            ShareProblem::Folder => DlError::ShareFolder,
            ShareProblem::Gone => DlError::ShareGone,
            ShareProblem::Changed => DlError::ShareChanged,
        }
    }

    /// The code `probeUrl` and Change link answer with.
    pub fn error_code(self) -> crate::error::ErrorCode {
        use crate::error::ErrorCode;
        match self {
            ShareProblem::Private => ErrorCode::SharePrivate,
            ShareProblem::Quota => ErrorCode::ShareQuota,
            ShareProblem::NotAFile => ErrorCode::ShareNotAFile,
            ShareProblem::Folder => ErrorCode::ShareFolder,
            ShareProblem::Gone => ErrorCode::ShareGone,
            ShareProblem::Changed => ErrorCode::ShareChanged,
        }
    }

    /// The words for a download that failed this way (the add screen may get a more exact line, see `ResolveFail`).
    pub fn message(self) -> &'static str {
        match self {
            ShareProblem::Private => PRIVATE_MSG,
            ShareProblem::Quota => QUOTA_MSG,
            ShareProblem::NotAFile => GOOGLE_APP_MSG,
            ShareProblem::Folder => FOLDER_MSG,
            ShareProblem::Gone => GONE_MSG,
            ShareProblem::Changed => CHANGED_MSG,
        }
    }
}

/// A recognised share link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareLink {
    /// A Drive file, by id, with the link's `resourcekey` when it has one: a file shared by link before 2021 is only
    /// served with that key. The flag marks Drive's old `open?id=` link, which named folders and Docs files too.
    DriveFile(String, Option<String>, bool),
    /// A MediaFire file page.
    MediaFire(Url),
    /// A OneDrive or SharePoint share link, with `download=1` already set.
    OneDrive(Url),
    /// A link on one of these hosts that holds no file (a folder, a Google Docs file), with the words to show.
    NoFile(ShareProblem, &'static str),
}

/// The file's own address and the cookie its host set on the way (OneDrive's needs it). Memory only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub url: String,
    pub cookie: Option<String>,
}

#[derive(Debug)]
pub enum ResolveFail {
    Problem(ShareProblem, &'static str),
    /// Another failing status (429 from MediaFire, 5xx), with its `Retry-After`: handled like the same status on a
    /// file link.
    Status(u16, Option<std::time::Duration>),
    /// The read took longer than `RESOLVE_DEADLINE`: handled like a network failure.
    TimedOut,
    /// The request couldn't be sent (DNS, connect, TLS, or a refused redirect onto the local network).
    Send(reqwest::Error),
}

fn drive_id_ok(id: &str) -> bool {
    id.len() >= 10 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn query(u: &Url, name: &str) -> Option<String> {
    u.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

/// The segment after `d` in `/file/d/ID`, `/file/u/0/d/ID` or `/document/d/ID`.
fn id_after_d(segs: &[&str]) -> Option<String> {
    let at = segs.iter().position(|s| *s == "d")?;
    segs.get(at + 1).filter(|id| drive_id_ok(id)).map(|s| s.to_string())
}

/// Is `url` a Drive, MediaFire or OneDrive share link? Pure; no network. Direct file addresses on those hosts
/// (`downloadNNN.mediafire.com`, Google's file servers) are not share links and stay plain file links.
pub fn recognise(url: &str) -> Option<ShareLink> {
    let u = Url::parse(url).ok()?;
    if u.scheme() != "https" && u.scheme() != "http" {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|x| !x.is_empty()).collect()).unwrap_or_default();
    let first = segs.first().copied().unwrap_or("");
    match host {
        "drive.google.com" | "docs.google.com" | "drive.usercontent.google.com" => {
            if segs.contains(&"folders") || first == "folderview" || first == "embeddedfolderview" {
                return Some(ShareLink::NoFile(ShareProblem::Folder, FOLDER_MSG));
            }
            // An export (`/document/d/ID/export?format=pdf`, `/presentation/d/ID/export/pptx`), a sheet published
            // as a file (`/spreadsheets/d/e/ID/pub?output=csv`) or a sheet's data address (`/spreadsheets/d/ID/gviz/tq
            // ?tqx=out:csv`) answers with the file itself: a plain file link.
            let exported = segs.contains(&"export")
                || segs.contains(&"gviz")
                || (segs.last() == Some(&"pub") && query(&u, "output").is_some());
            if host == "docs.google.com" && !exported {
                let msg = match first {
                    "document" => Some(DOCS_MSG),
                    "spreadsheets" => Some(SHEETS_MSG),
                    "presentation" => Some(SLIDES_MSG),
                    "forms" => Some(FORMS_MSG),
                    _ => None,
                };
                if let Some(m) = msg {
                    return Some(ShareLink::NoFile(ShareProblem::NotAFile, m));
                }
            }
            let key = query(&u, "resourcekey").filter(|k| !k.is_empty());
            if first == "file" {
                return id_after_d(&segs).map(|id| ShareLink::DriveFile(id, key, false));
            }
            if matches!(first, "open" | "uc" | "download") {
                let open = first == "open";
                return query(&u, "id").filter(|id| drive_id_ok(id)).map(|id| ShareLink::DriveFile(id, key, open));
            }
            None
        }
        "mediafire.com" | "www.mediafire.com" => {
            if first == "folder" {
                return Some(ShareLink::NoFile(ShareProblem::Folder, FOLDER_MSG));
            }
            let key_ok = |k: &str| k.len() >= 6 && k.bytes().all(|b| b.is_ascii_alphanumeric());
            let page = match first {
                "file" | "file_premium" | "download" | "view" => segs.get(1).is_some_and(|k| key_ok(k)),
                // mediafire.com/?KEY, the old short form.
                "" => u.query().is_some_and(|q| key_ok(q.split('&').next().unwrap_or(""))),
                _ => false,
            };
            if !page {
                return None;
            }
            let mut p = u.clone();
            let _ = p.set_scheme("https");
            p.set_fragment(None);
            Some(ShareLink::MediaFire(p))
        }
        "1drv.ms" => {
            if first == "f" {
                return Some(ShareLink::NoFile(ShareProblem::Folder, FOLDER_MSG));
            }
            (segs.len() >= 2).then(|| ShareLink::OneDrive(with_download(&u)))
        }
        "onedrive.live.com" => {
            // `/?id=root&resid=...` is the folder view of someone's whole OneDrive, not a file.
            if first == ":f:" || query(&u, "id").is_some_and(|id| id.eq_ignore_ascii_case("root")) {
                return Some(ShareLink::NoFile(ShareProblem::Folder, FOLDER_MSG));
            }
            let shared = first.starts_with(':') || matches!(first, "download" | "redir" | "embed") || query(&u, "resid").is_some();
            shared.then(|| {
                let mut d = u.clone();
                if matches!(first, "redir" | "embed") {
                    d.set_path("/download");
                }
                ShareLink::OneDrive(with_download(&d))
            })
        }
        h if h.ends_with(".sharepoint.com") => {
            // `/:u:/g/personal/...` is a file, `/:f:/` a folder; any other SharePoint address is a site page.
            if !(first.len() == 3 && first.starts_with(':') && first.ends_with(':')) {
                return None;
            }
            if first == ":f:" {
                return Some(ShareLink::NoFile(ShareProblem::Folder, FOLDER_MSG));
            }
            Some(ShareLink::OneDrive(with_download(&u)))
        }
        _ => None,
    }
}

/// True for a link `recognise` takes.
pub fn is_share_link(url: &str) -> bool {
    recognise(url).is_some()
}

fn with_download(u: &Url) -> Url {
    let mut d = u.clone();
    let _ = d.set_scheme("https");
    d.set_fragment(None);
    let kept: Vec<(String, String)> =
        u.query_pairs().filter(|(k, _)| k != "download").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    d.set_query(None);
    {
        let mut q = d.query_pairs_mut();
        for (k, v) in &kept {
            q.append_pair(k, v);
        }
        q.append_pair("download", "1");
    }
    d
}

/// The first address to ask.
pub fn first_url(link: &ShareLink) -> Option<Url> {
    match link {
        ShareLink::DriveFile(id, key, _) => {
            #[cfg(test)]
            if let Some(u) = test_first::next(id) {
                return Some(u);
            }
            let mut u = Url::parse("https://drive.usercontent.google.com/download").ok()?;
            u.query_pairs_mut().append_pair("id", id).append_pair("export", "download");
            if let Some(k) = key {
                u.query_pairs_mut().append_pair("resourcekey", k);
            }
            Some(u)
        }
        ShareLink::MediaFire(u) | ShareLink::OneDrive(u) => Some(u.clone()),
        ShareLink::NoFile(..) => None,
    }
}

/// What one page says.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Ask this address next.
    Next(Url),
    Fail(ShareProblem, &'static str),
}

/// Where a redirect goes, read before it is followed: a sign-in page means private, MediaFire's error page names the
/// reason. `None`: follow it.
pub fn read_hop(to: &Url) -> Option<Step> {
    let host = to.host_str().unwrap_or("").to_ascii_lowercase();
    if matches!(host.as_str(), "accounts.google.com" | "login.live.com" | "login.microsoftonline.com") {
        return Some(Step::Fail(ShareProblem::Private, PRIVATE_MSG));
    }
    if (host == "www.mediafire.com" || host == "mediafire.com") && to.path() == "/error.php" {
        // 999 is a private file; 320 removed, 323/326 flagged, 378 to 388 taken down (JDownloader's list).
        return Some(if query(to, "errno").as_deref() == Some("999") {
            Step::Fail(ShareProblem::Private, PRIVATE_MSG)
        } else {
            Step::Fail(ShareProblem::Gone, GONE_MSG)
        });
    }
    None
}

/// A failing status of a share link's page or file address.
pub fn read_status(link: &ShareLink, status: u16) -> ResolveFail {
    let drive = matches!(link, ShareLink::DriveFile(..));
    match status {
        // Not a folder: the same 404 is a deleted file too, so it is "not found" with words that name all three.
        404 | 410 if matches!(link, ShareLink::DriveFile(_, _, true)) => ResolveFail::Problem(ShareProblem::Gone, OPEN_GONE_MSG),
        404 | 410 => ResolveFail::Problem(ShareProblem::Gone, GONE_MSG),
        401 => ResolveFail::Problem(ShareProblem::Private, PRIVATE_MSG),
        // Drive's 403 is a file not shared with you (its quota page is read from the body first, `read_failed`), MediaFire's
        // its bot check. OneDrive answers 403 for a link that was
        // removed or is shared only with named people (a private file it can send to its sign-in page, read_hop). A
        // plain "server error (403)" gave no way on, so it is SHARE_PRIVATE in OneDrive's words; a download that ends
        // on it still offers Retry, which covers the rare 403 of a blocked connection.
        403 if drive => ResolveFail::Problem(ShareProblem::Private, PRIVATE_MSG),
        403 if matches!(link, ShareLink::MediaFire(_)) => ResolveFail::Problem(ShareProblem::Changed, CHECK_MSG),
        403 if matches!(link, ShareLink::OneDrive(_)) => ResolveFail::Problem(ShareProblem::Private, ONEDRIVE_PRIVATE_MSG),
        429 if drive => ResolveFail::Problem(ShareProblem::Quota, QUOTA_MSG),
        s => ResolveFail::Status(s, None),
    }
}

/// Is this answer the file? Only when the host says so: an attachment, or a type that is not a web page.
pub fn is_file_answer(content_type: Option<&str>, content_disposition: Option<&str>) -> bool {
    if content_disposition.is_some_and(|d| {
        let d = d.to_ascii_lowercase();
        d.contains("attachment") || d.contains("filename")
    }) {
        return true;
    }
    match content_type {
        Some(c) => {
            let c = c.trim().to_ascii_lowercase();
            !(c.is_empty() || c.starts_with("text/html") || c.starts_with("application/xhtml") || c.starts_with("text/plain"))
        }
        None => false,
    }
}

/// Reads a page the share link answered with instead of the file.
pub fn read_page(link: &ShareLink, at: &Url, body: &str) -> Step {
    match link {
        ShareLink::DriveFile(..) => read_drive_page(at, body),
        ShareLink::MediaFire(_) => read_mediafire_page(at, body),
        // OneDrive gives the file through redirects alone; a page means a viewer it couldn't skip. A sign-in is a redirect
        // to Microsoft's sign-in host (`read_hop`): the viewer pages of public files carry those hosts in their scripts too,
        // so the page's words never make a file private.
        ShareLink::OneDrive(_) => Step::Fail(ShareProblem::Changed, CHANGED_MSG),
        ShareLink::NoFile(p, m) => Step::Fail(*p, m),
    }
}

fn is_google_host(u: &Url) -> bool {
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    u.scheme() == "https" && (h == "google.com" || h.ends_with(".google.com") || h.ends_with(".googleusercontent.com"))
}

/// Drive's pages: the warning page's form, the older `/uc?export=download&confirm=` link or `downloadUrl`, the quota
/// page, a sign-in or request-access page.
pub fn read_drive_page(at: &Url, body: &str) -> Step {
    match drive_next(at, body) {
        Some(mut next) => {
            keep_resource_key(at, &mut next);
            Step::Next(next)
        }
        None => drive_fail(body),
    }
}

/// The address a Drive page points on to, if any.
fn drive_next(at: &Url, body: &str) -> Option<Url> {
    if let Some(form_at) = body.find("id=\"download-form\"") {
        let open = body[..form_at].rfind("<form").unwrap_or(form_at);
        let end = body[form_at..].find("</form>").map(|e| form_at + e).unwrap_or(body.len());
        let form = &body[open..end];
        let tag_end = form.find('>').unwrap_or(form.len());
        let action = attr(&form[..tag_end], "action").map(|a| unescape(&a));
        if let Some(mut next) = action.and_then(|a| at.join(&a).ok()).filter(is_google_host) {
            next.set_query(None);
            {
                let mut q = next.query_pairs_mut();
                let mut rest = &form[tag_end..];
                while let Some(i) = rest.find("<input") {
                    let tail = &rest[i..];
                    let close = tail.find('>').unwrap_or(tail.len());
                    let tag = &tail[..close];
                    if attr(tag, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")) {
                        if let (Some(n), Some(v)) = (attr(tag, "name"), attr(tag, "value")) {
                            q.append_pair(&unescape(&n), &unescape(&v));
                        }
                    }
                    rest = &tail[close..];
                }
            }
            return Some(next);
        }
    }
    if let Some(i) = body.find("href=\"/uc?export=download") {
        let start = i + "href=\"".len();
        if let Some(len) = body[start..].find('"') {
            if let Some(next) = at.join(&unescape(&body[start..start + len])).ok().filter(is_google_host) {
                return Some(next);
            }
        }
    }
    if let Some(i) = body.find("\"downloadUrl\":\"") {
        let start = i + "\"downloadUrl\":\"".len();
        if let Some(len) = body[start..].find('"') {
            let raw = body[start..start + len]
                .replace("\\u003d", "=")
                .replace("\\u0026", "&")
                .replace("\\/", "/");
            if let Some(next) = Url::parse(&raw).ok().filter(is_google_host) {
                return Some(next);
            }
        }
    }
    None
}

/// Why a Drive page with nothing to follow has no file.
fn drive_fail(body: &str) -> Step {
    let lower = body.to_ascii_lowercase();
    if lower.contains("too many users have viewed or downloaded this file")
        || lower.contains("download quota is exceeded")
        || lower.contains("quota exceeded")
    {
        return Step::Fail(ShareProblem::Quota, QUOTA_MSG);
    }
    // Only the page's own title says private: Drive's pages carry a "Sign in" link and "Request access" words in their
    // menus whether or not the file is shared, and a sign-in itself arrives as a redirect (`read_hop`).
    let title = page_title(&lower);
    if title.contains("you need access") || title.contains("request access") || title.contains("need permission") {
        return Step::Fail(ShareProblem::Private, PRIVATE_MSG);
    }
    Step::Fail(ShareProblem::Changed, CHANGED_MSG)
}

/// The text of a page's `<title>` (already lower case), or "".
fn page_title(lower: &str) -> &str {
    let Some(open) = lower.find("<title") else { return "" };
    let Some(start) = lower[open..].find('>').map(|i| open + i + 1) else { return "" };
    let end = lower[start..].find("</title").map(|i| start + i).unwrap_or(lower.len());
    &lower[start..end]
}

/// The `resourcekey` of the address just asked goes on to the next one when the page left it out: without it an
/// older file shared by link answers a page instead of the file.
fn keep_resource_key(at: &Url, next: &mut Url) {
    if let Some(k) = query(at, "resourcekey") {
        if query(next, "resourcekey").is_none() {
            next.query_pairs_mut().append_pair("resourcekey", &k);
        }
    }
}

/// MediaFire's file page: the download button's address, plain or scrambled. A bot check is named as such.
pub fn read_mediafire_page(at: &Url, body: &str) -> Step {
    if body.contains("<title>Just a moment...</title>") || body.contains("_cf_chl_opt") {
        return Step::Fail(ShareProblem::Changed, CHECK_MSG);
    }
    if let Some(i) = body.find("id=\"downloadButton\"") {
        let open = body[..i].rfind('<').unwrap_or(i);
        let close = body[i..].find('>').map(|c| i + c).unwrap_or(body.len());
        let tag = &body[open..close];
        let scrambled =
            attr(tag, "data-scrambled-url").and_then(|s| base64_decode(s.trim())).and_then(|b| String::from_utf8(b).ok());
        let href = attr(tag, "href").map(|h| unescape(&h));
        for cand in [scrambled, href].into_iter().flatten() {
            if let Ok(next) = at.join(cand.trim()) {
                // The button may still point at this page (`#`) or a script while the page builds it. Only MediaFire's
                // own file servers over https are followed: a page could point anywhere, a device at home included.
                if is_mediafire_host(&next) && next.path() != at.path() {
                    return Step::Next(next);
                }
            }
        }
    }
    if body.to_ascii_lowercase().contains("this file is private") {
        return Step::Fail(ShareProblem::Private, PRIVATE_MSG);
    }
    Step::Fail(ShareProblem::Changed, CHANGED_MSG)
}

fn is_mediafire_host(u: &Url) -> bool {
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    let h = h.trim_end_matches('.');
    u.scheme() == "https" && (h == "mediafire.com" || h.ends_with(".mediafire.com"))
}

/// Whether a read may go on from `from` to an address a page gave: never from https to http, and never onto the local
/// network unless the read was already there. The same rule the client keeps for redirects, for every host's pages.
fn next_allowed(from: &Url, to: &Url) -> bool {
    let scheme_ok = to.scheme() == "https" || (to.scheme() == "http" && from.scheme() == "http");
    scheme_ok && super::rules::redirect_host_allowed(from.host_str().unwrap_or(""), to.host_str().unwrap_or(""))
}

/// The part of a share link's query that names its file (`id=` on Drive, MediaFire's `?KEY`, `resid=` on OneDrive),
/// for an address cut down to scheme, host and path (`sidecar::safe_url`): without it two files behind
/// `drive.google.com/open` would look like one download. `None` when the path already names the file, and for any
/// other link. Never a signed part such as OneDrive's `authkey`.
pub fn file_id_query(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let (name, value) = match recognise(url)? {
        ShareLink::DriveFile(id, _, _) => ("id", id),
        ShareLink::MediaFire(_) => {
            let key = u.query()?.split('&').next()?.to_string();
            return (u.path().trim_matches('/').is_empty() && !key.is_empty()).then_some(key);
        }
        ShareLink::OneDrive(_) => ("resid", query(&u, "resid")?),
        ShareLink::NoFile(..) => return None,
    };
    if u.path().contains(value.as_str()) {
        return None;
    }
    let mut q = Url::parse("https://x/").ok()?;
    q.query_pairs_mut().append_pair(name, &value);
    q.query().map(str::to_string)
}

/// The raw value of attribute `name` in one tag (`name="v"`, `name='v'` or bare).
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{}=", name.to_ascii_lowercase());
    let mut from = 0;
    while let Some(i) = lower[from..].find(&needle) {
        let at = from + i;
        // A whole attribute name: `href=` must not match inside `data-href=`.
        if lower[..at].chars().last().is_some_and(|c| c.is_whitespace()) {
            let rest = &tag[at + needle.len()..];
            let q = rest.chars().next()?;
            if q == '"' || q == '\'' {
                let end = rest[1..].find(q)?;
                return Some(rest[1..1 + end].to_string());
            }
            let end = rest.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(rest.len());
            return Some(rest[..end].to_string());
        }
        from = at + needle.len();
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Standard or URL-safe base64, padding optional. `None` for anything else.
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for c in s.bytes().filter(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The cookies the hops of one read set, so the next hop on the same site sends them back (OneDrive needs this).
/// Kept for the read and the transfer it feeds; never saved.
#[derive(Debug, Default)]
pub struct Jar {
    items: Vec<Cookie>,
}

#[derive(Debug)]
struct Cookie {
    domain: String,
    /// Set with no `Domain`: sent back to that exact host only, never to its subdomains (RFC 6265, 5.3).
    host_only: bool,
    name: String,
    value: String,
}

impl Jar {
    pub fn take(&mut self, from: &Url, headers: &HeaderMap) {
        let host = from.host_str().unwrap_or("").to_ascii_lowercase();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        for v in headers.get_all(SET_COOKIE).iter().filter_map(|v| v.to_str().ok()) {
            let mut parts = v.split(';');
            let Some((name, value)) = parts.next().and_then(|nv| nv.split_once('=')) else { continue };
            let (name, value) = (name.trim().to_string(), value.trim().to_string());
            if name.is_empty() {
                continue;
            }
            let mut domain = host.clone();
            let mut host_only = true;
            let mut foreign = false;
            let mut max_age: Option<i64> = None;
            let mut expires: Option<i64> = None;
            for p in parts {
                let (k, val) = p.split_once('=').map(|(k, v)| (k.trim(), v.trim())).unwrap_or((p.trim(), ""));
                if k.eq_ignore_ascii_case("domain") {
                    let d = val.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
                    if d.is_empty() {
                        continue;
                    }
                    if d == host {
                        host_only = false;
                        continue;
                    }
                    // A cookie may only name a parent of its own host, and never a bare suffix such as `com`: that one
                    // would go to every `.com` host a redirect of this read reaches.
                    if d.contains('.') && host.ends_with(&format!(".{d}")) {
                        domain = d;
                        host_only = false;
                    } else {
                        foreign = true;
                    }
                } else if k.eq_ignore_ascii_case("max-age") {
                    // A negative or unreadable negative value deletes it, as zero does.
                    max_age = val.parse().ok().or_else(|| val.starts_with('-').then_some(0));
                } else if k.eq_ignore_ascii_case("expires") {
                    expires = http_date(val);
                }
            }
            if foreign {
                continue;
            }
            // Max-Age wins over Expires; either one in the past deletes the cookie.
            let gone = match (max_age, expires) {
                (Some(age), _) => age <= 0,
                (None, Some(at)) => at <= now,
                (None, None) => false,
            };
            self.items.retain(|c| !(c.domain == domain && c.name == name && c.host_only == host_only));
            if !gone {
                self.items.push(Cookie { domain, host_only, name, value });
            }
        }
    }

    /// The `Cookie` header for a request to `url`, or `None`.
    pub fn header_for(&self, url: &Url) -> Option<String> {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let pairs: Vec<String> = self
            .items
            .iter()
            .filter(|c| host == c.domain || (!c.host_only && host.ends_with(&format!(".{}", c.domain))))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}

/// Seconds since 1970 for a cookie's `Expires` date (`Wed, 09 Dec 2026 10:00:00 GMT`, also with dashes or a two-digit
/// year), or `None` when it can't be read: such a cookie is kept for the read, as it was before.
pub(crate) fn http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let (mut day, mut month, mut year, mut time) = (None, None, None, None);
    for tok in s.split(|c: char| c == ' ' || c == ',' || c == '-').filter(|t| !t.is_empty()) {
        let lower = tok.to_ascii_lowercase();
        if time.is_none() && tok.contains(':') {
            let hms: Vec<i64> = tok.split(':').filter_map(|p| p.parse().ok()).collect();
            if hms.len() == 3 {
                time = Some(hms[0] * 3600 + hms[1] * 60 + hms[2]);
            }
        } else if month.is_none() && lower.len() >= 3 && MONTHS.contains(&&lower[..3]) {
            month = MONTHS.iter().position(|m| *m == &lower[..3]).map(|m| m as i64 + 1);
        } else if let Ok(n) = tok.parse::<i64>() {
            if day.is_none() && tok.len() <= 2 && (1..=31).contains(&n) {
                day = Some(n);
            } else if year.is_none() {
                year = Some(match n {
                    0..=69 => 2000 + n,
                    70..=99 => 1900 + n,
                    _ => n,
                });
            }
        }
    }
    let (d, m, y, t) = (day?, month?, year?, time?);
    // Days from 1970-01-01 to y-m-d (Howard Hinnant's days_from_civil).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + t)
}

fn is_drive_host(host: &str) -> bool {
    matches!(host, "drive.google.com" | "docs.google.com" | "drive.usercontent.google.com")
}

/// The `Cookie` header for one hop of a read: the ones the read's own hops set, then the cookie the link came with for
/// that host (Maglev's browser picks one per host, `CookiePicker`) minus any name the hops already set. A Drive link's cookie also goes to Drive's other
/// hosts, which share its sign-in: a link from `drive.google.com` is read at `drive.usercontent.google.com`. Nothing
/// goes to any other host.
fn hop_cookie(given: Option<&CookiePicker>, link: &ShareLink, jar: &Jar, url: &Url) -> Option<String> {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let own = given.and_then(|p| {
        if let Some(v) = p.for_host(&host) {
            return v.to_str().ok().map(str::to_string);
        }
        let drive = matches!(link, ShareLink::DriveFile(..)) && is_drive_host(&host) && is_drive_host(&p.link_host);
        if drive {
            p.link_cookie.clone()
        } else {
            None
        }
    });
    match (own.filter(|c| !c.is_empty()), jar.header_for(url)) {
        (Some(a), Some(b)) => Some(merge_cookies(&b, &a)),
        (a, b) => a.or(b),
    }
}

/// The jar's cookies first (the hops just set them, so they are the fresh ones), then the browser's cookies whose name
/// the jar does not hold: a server that reads the first of two cookies with one name would otherwise get the stale one.
fn merge_cookies(jar: &str, browser: &str) -> String {
    let name_of = |pair: &str| pair.split_once('=').map_or(pair, |(n, _)| n).trim().to_string();
    let held: Vec<String> = jar.split(';').map(name_of).collect();
    let mut out = vec![jar.trim().to_string()];
    out.extend(browser.split(';').map(str::trim).filter(|p| !p.is_empty() && !held.contains(&name_of(p))).map(str::to_string));
    out.join("; ")
}

/// Reads the share link and follows it to the file's own address. Every hop is sent by hand: the client never follows
/// a redirect itself (`driver::build_client` refuses a hop onto the local network and hands the rest back), and https
/// to http is refused. The file's answer is dropped unread; the probe and the transfer ask the address again.
pub async fn resolve(
    client: &Client,
    link: &ShareLink,
    user_agent: Option<&str>,
    given: Option<&CookiePicker>,
) -> Result<Resolved, ResolveFail> {
    if let ShareLink::NoFile(p, m) = link {
        return Err(ResolveFail::Problem(*p, m));
    }
    let Some(first) = first_url(link) else {
        return Err(ResolveFail::Problem(ShareProblem::Changed, CHANGED_MSG));
    };
    resolve_within(client, link, first, user_agent, given, RESOLVE_DEADLINE).await
}

/// `resolve_from` that gives up after `deadline`, the request in flight dropped with it.
async fn resolve_within(
    client: &Client,
    link: &ShareLink,
    first: Url,
    user_agent: Option<&str>,
    given: Option<&CookiePicker>,
    deadline: std::time::Duration,
) -> Result<Resolved, ResolveFail> {
    tokio::time::timeout(deadline, resolve_from(client, link, first, user_agent, given)).await.unwrap_or(Err(ResolveFail::TimedOut))
}

/// A page's body, up to `MAX_PAGE_BYTES`, as text.
async fn read_body(resp: &mut reqwest::Response) -> Result<String, ResolveFail> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(ResolveFail::Send)? {
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_PAGE_BYTES {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// A failing status, with the body read where it can change the answer: Drive serves its quota page with a 403 as
/// well as a 200, and a busy file must offer Try again, not "private".
async fn read_failed(link: &ShareLink, status: u16, resp: &mut reqwest::Response) -> ResolveFail {
    if status == 403 && matches!(link, ShareLink::DriveFile(..)) {
        if let Ok(body) = read_body(resp).await {
            if let Step::Fail(ShareProblem::Quota, m) = drive_fail(&body) {
                return ResolveFail::Problem(ShareProblem::Quota, m);
            }
        }
    }
    match read_status(link, status) {
        ResolveFail::Status(s, _) => {
            let wait = resp.headers().get(RETRY_AFTER).and_then(|v| v.to_str().ok());
            ResolveFail::Status(s, super::rules::parse_retry_after(wait))
        }
        other => other,
    }
}

/// `resolve` from a given first address (tests start on a local server).
async fn resolve_from(
    client: &Client,
    link: &ShareLink,
    first: Url,
    user_agent: Option<&str>,
    given: Option<&CookiePicker>,
) -> Result<Resolved, ResolveFail> {
    let mut url = first;
    let mut jar = Jar::default();
    let mut pages = 0;
    for _ in 0..MAX_HOPS {
        if let Some(Step::Fail(p, m)) = read_hop(&url) {
            return Err(ResolveFail::Problem(p, m));
        }
        let mut b = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
        if let Some(ua) = user_agent {
            b = b.header(USER_AGENT, ua);
        }
        if let Some(c) = hop_cookie(given, link, &jar, &url) {
            b = b.header(COOKIE, c);
        }
        let mut resp = client.execute(b.build().map_err(ResolveFail::Send)?).await.map_err(ResolveFail::Send)?;
        jar.take(&url, resp.headers());
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let next = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|l| url.join(l.trim()).ok())
                .filter(|n| n.scheme() == "https" || (n.scheme() == "http" && url.scheme() == "http"));
            match next {
                Some(n) => {
                    url = n;
                    continue;
                }
                None => return Err(ResolveFail::Problem(ShareProblem::Changed, CHANGED_MSG)),
            }
        }
        if !(200..300).contains(&status) {
            return Err(read_failed(link, status, &mut resp).await);
        }
        let header = |h| resp.headers().get(h).and_then(|v: &HeaderValue| v.to_str().ok()).map(str::to_string);
        let (ctype, disposition) = (header(CONTENT_TYPE), header(CONTENT_DISPOSITION));
        if is_file_answer(ctype.as_deref(), disposition.as_deref()) {
            return Ok(Resolved { url: url.to_string(), cookie: hop_cookie(given, link, &jar, &url) });
        }
        pages += 1;
        if pages > MAX_PAGES {
            break;
        }
        let body = read_body(&mut resp).await?;
        match read_page(link, &url, &body) {
            Step::Next(n) if next_allowed(&url, &n) => url = n,
            Step::Next(_) => return Err(ResolveFail::Problem(ShareProblem::Changed, CHANGED_MSG)),
            Step::Fail(p, m) => return Err(ResolveFail::Problem(p, m)),
        }
    }
    Err(ResolveFail::Problem(ShareProblem::Changed, CHANGED_MSG))
}

/// Tests only: a Drive id read from a server on 127.0.0.1. Each read gets a new address (`?gen=N`), as a host's
/// signed address would, so a test can tell an address found earlier from a fresh read.
#[cfg(test)]
pub(crate) mod test_first {
    use super::Url;
    use std::sync::Mutex;

    /// (Drive id, base address, reads so far)
    static MAP: Mutex<Vec<(String, String, u32)>> = Mutex::new(Vec::new());

    pub(crate) fn serve(id: &str, base: &str) {
        let mut m = MAP.lock().unwrap();
        m.retain(|(i, _, _)| i != id);
        m.push((id.to_string(), base.to_string(), 0));
    }

    pub(super) fn next(id: &str) -> Option<Url> {
        let mut m = MAP.lock().unwrap();
        let e = m.iter_mut().find(|(i, _, _)| i == id)?;
        e.2 += 1;
        Url::parse(&format!("{}?gen={}", e.1, e.2)).ok()
    }
}

#[cfg(test)]
#[path = "share_link_tests.rs"]
mod tests;
