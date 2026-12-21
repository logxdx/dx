//! Share links: recognising them, and reading the pages hosts answer with. The pages are saved fixtures (see each
//! file's comment for where it came from); no test touches the network beyond a server on 127.0.0.1.

use super::*;

const DRIVE_WARNING: &str = include_str!("fixtures/share/drive_warning.html");
const DRIVE_QUOTA: &str = include_str!("fixtures/share/drive_quota.html");
const MEDIAFIRE_FILE: &str = include_str!("fixtures/share/mediafire_file.html");
const MEDIAFIRE_SCRAMBLED: &str = include_str!("fixtures/share/mediafire_scrambled.html");
const MEDIAFIRE_CHECK: &str = include_str!("fixtures/share/mediafire_check.html");

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn drive(id: &str) -> Option<ShareLink> {
    Some(ShareLink::DriveFile(id.to_string(), None, false))
}

#[test]
fn drive_file_links_in_every_shape_give_the_id() {
    let id = "1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ";
    for u in [
        format!("https://drive.google.com/file/d/{id}/view?usp=sharing"),
        format!("https://drive.google.com/file/d/{id}"),
        format!("https://drive.google.com/file/u/0/d/{id}/view"),
        format!("https://drive.google.com/uc?id={id}&export=download"),
        format!("https://docs.google.com/uc?export=download&id={id}"),
        format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t"),
    ] {
        assert_eq!(recognise(&u), drive(id), "{u}");
    }
    assert_eq!(
        first_url(&ShareLink::DriveFile(id.into(), None, false)).unwrap().as_str(),
        format!("https://drive.usercontent.google.com/download?id={id}&export=download")
    );
}

#[test]
fn drive_folders_and_google_docs_are_named_not_fetched() {
    for u in [
        "https://drive.google.com/drive/folders/15uNXeRBIhVvZJIhL4yTw4IsStMhUaaxl?usp=sharing",
        "https://drive.google.com/drive/u/1/folders/15uNXeRBIhVvZJIhL4yTw4IsStMhUaaxl",
        "https://drive.google.com/embeddedfolderview?id=15uNXeRBIhVvZJIhL4yTw4IsStMhUaaxl",
    ] {
        assert!(matches!(recognise(u), Some(ShareLink::NoFile(ShareProblem::Folder, _))), "{u}");
    }
    let sheet = recognise("https://docs.google.com/spreadsheets/d/1h6wQX7ATSJDOSWFEjHPmv_nukJzZD_zZ30Jvy6XNiTE/edit");
    assert_eq!(sheet, Some(ShareLink::NoFile(ShareProblem::NotAFile, SHEETS_MSG)));
    let doc = recognise("https://docs.google.com/document/d/1h6wQX7ATSJDOSWFEjHPmv_nukJzZD_zZ30Jvy6XNiTE/edit?usp=sharing");
    assert_eq!(doc, Some(ShareLink::NoFile(ShareProblem::NotAFile, DOCS_MSG)));
}

#[test]
fn other_google_and_file_server_links_are_not_share_links() {
    for u in [
        "https://drive.google.com/",
        "https://drive.google.com/drive/my-drive",
        "https://www.google.com/search?q=x",
        "https://download850.mediafire.com/abc/k4makp2pk726bmb/Fonts.zip",
        "https://www.mediafire.com/",
        "https://www.mediafire.com/upgrade/",
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents/a.pdf",
        "https://onedrive.live.com/",
        "https://example.com/file/d/1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ/view",
        "ftp://drive.google.com/file/d/1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ",
        "https://docs.google.com/document/d/1h6wQX7ATSJDOSWFEjHPmv_nukJzZD_zZ30Jvy6XNiTE/export?format=pdf",
        "https://docs.google.com/presentation/d/1h6wQX7ATSJDOSWFEjHPmv_nukJzZD_zZ30Jvy6XNiTE/export/pptx",
        "https://docs.google.com/spreadsheets/d/e/2PACX-1vQ7ATSJDOSWFEjHPmv/pub?output=csv",
    ] {
        assert_eq!(recognise(u), None, "{u}");
    }
}

#[test]
fn mediafire_pages_folders_and_the_short_form() {
    let p = "https://www.mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file";
    assert_eq!(recognise(p), Some(ShareLink::MediaFire(url(p))));
    assert_eq!(
        recognise("http://mediafire.com/?k4makp2pk726bmb"),
        Some(ShareLink::MediaFire(url("https://mediafire.com/?k4makp2pk726bmb")))
    );
    assert!(matches!(recognise("https://www.mediafire.com/download/k4makp2pk726bmb"), Some(ShareLink::MediaFire(_))));
    assert!(matches!(
        recognise("https://www.mediafire.com/folder/abcdef123456/Stuff"),
        Some(ShareLink::NoFile(ShareProblem::Folder, _))
    ));
}

#[test]
fn onedrive_links_ask_for_the_download_and_folders_are_named() {
    assert_eq!(
        recognise("https://1drv.ms/u/s!AkSxI62eEcpbiHLweuem6riY6lVK"),
        Some(ShareLink::OneDrive(url("https://1drv.ms/u/s!AkSxI62eEcpbiHLweuem6riY6lVK?download=1")))
    );
    assert_eq!(
        recognise("https://1drv.ms/u/s!AkSxI62eEcpbiHLweuem6riY6lVK?e=abc&download=0"),
        Some(ShareLink::OneDrive(url("https://1drv.ms/u/s!AkSxI62eEcpbiHLweuem6riY6lVK?e=abc&download=1")))
    );
    assert_eq!(
        recognise("https://onedrive.live.com/redir?resid=5BCA119EAD23B144!1138&authkey=!AB"),
        Some(ShareLink::OneDrive(url("https://onedrive.live.com/download?resid=5BCA119EAD23B144%211138&authkey=%21AB&download=1")))
    );
    let sp = "https://ucsdcloud-my.sharepoint.com/:u:/g/personal/h3dong_ucsd_edu/EZLHzG70AUlLrq3dOPLno3YBORq8ISaJf4UOCbdnKS_CgA?e=fxDPVK";
    assert_eq!(recognise(sp), Some(ShareLink::OneDrive(url(&format!("{sp}&download=1")))));
    assert!(matches!(recognise("https://1drv.ms/f/s!AkSxI62eEcpbiHLw"), Some(ShareLink::NoFile(ShareProblem::Folder, _))));
    assert!(matches!(
        recognise("https://contoso-my.sharepoint.com/:f:/g/personal/x/EZL?e=1"),
        Some(ShareLink::NoFile(ShareProblem::Folder, _))
    ));
}

#[test]
fn the_drive_warning_page_gives_its_form_as_the_next_address() {
    let at = url("https://drive.usercontent.google.com/download?id=1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ&export=download");
    let Step::Next(next) = read_drive_page(&at, DRIVE_WARNING) else { panic!("no form read") };
    assert_eq!(next.host_str(), Some("drive.usercontent.google.com"));
    assert_eq!(next.path(), "/download");
    let q: Vec<(String, String)> = next.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("id"), Some("1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ"));
    assert_eq!(get("export"), Some("download"));
    assert_eq!(get("confirm"), Some("t"));
    assert_eq!(get("uuid"), Some("d3244422-5b02-4ac7-8405-089eca1c9fc5"));
    // The submit button is not a hidden field.
    assert_eq!(get("uc-download-link"), None);
}

#[test]
fn a_form_that_points_off_google_is_not_followed() {
    let at = url("https://drive.usercontent.google.com/download?id=x");
    let page = DRIVE_WARNING.replace("https://drive.usercontent.google.com/download", "https://evil.example/download");
    assert_eq!(read_drive_page(&at, &page), Step::Fail(ShareProblem::Changed, CHANGED_MSG));
}

#[test]
fn the_older_drive_confirm_link_and_download_url_are_read_too() {
    let at = url("https://drive.google.com/uc?id=abc&export=download");
    let legacy = r#"<a id="uc-download-link" href="/uc?export=download&amp;confirm=AbCd&amp;id=abcdefghijk">Download anyway</a>"#;
    assert_eq!(
        read_drive_page(&at, legacy),
        Step::Next(url("https://drive.google.com/uc?export=download&confirm=AbCd&id=abcdefghijk"))
    );
    let json = "{\"downloadUrl\":\"https://doc-0s.googleusercontent.com/x?e\\u003ddownload\\u0026id\\u003d1\"}";
    assert_eq!(read_drive_page(&at, json), Step::Next(url("https://doc-0s.googleusercontent.com/x?e=download&id=1")));
}

#[test]
fn the_quota_page_is_its_own_error() {
    let at = url("https://drive.usercontent.google.com/download?id=x");
    assert_eq!(read_drive_page(&at, DRIVE_QUOTA), Step::Fail(ShareProblem::Quota, QUOTA_MSG));
    let other_words = "<p class=\"uc-error-subcaption\">Download quota is exceeded for this file, so you can't download it at this time.</p>";
    assert_eq!(read_drive_page(&at, other_words), Step::Fail(ShareProblem::Quota, QUOTA_MSG));
}

#[test]
fn a_drive_page_with_nothing_to_follow_is_a_plain_error_never_the_file() {
    let at = url("https://drive.usercontent.google.com/download?id=x");
    assert_eq!(read_drive_page(&at, "<html><body>Something new</body></html>"), Step::Fail(ShareProblem::Changed, CHANGED_MSG));
    // A sign-in link and "Request access" words sit in Drive's menus on any page; only the page's title says private.
    assert_eq!(
        read_drive_page(&at, "<a href=\"https://accounts.google.com/ServiceLogin?continue=x\">Sign in</a> Request access"),
        Step::Fail(ShareProblem::Changed, CHANGED_MSG)
    );
    assert_eq!(
        read_drive_page(&at, "<html><head><title>Google Drive - You need access</title></head></html>"),
        Step::Fail(ShareProblem::Private, PRIVATE_MSG)
    );
}

#[test]
fn a_onedrive_page_is_never_private_from_its_words() {
    let link = ShareLink::OneDrive(url("https://1drv.ms/u/s!abc?download=1"));
    let viewer = "<script src=\"https://login.live.com/x.js\"></script><script>var a='login.microsoftonline.com'</script>";
    assert_eq!(read_page(&link, &url("https://onedrive.live.com/view"), viewer), Step::Fail(ShareProblem::Changed, CHANGED_MSG));
}

#[test]
fn an_old_drive_open_link_that_answers_404_is_not_found_in_words_that_name_a_folder_too() {
    let id = "1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ";
    let open = recognise(&format!("https://drive.google.com/open?id={id}")).unwrap();
    assert_eq!(open, ShareLink::DriveFile(id.into(), None, true));
    assert!(matches!(read_status(&open, 404), ResolveFail::Problem(ShareProblem::Gone, OPEN_GONE_MSG)));
    // The address that names a file still means a deleted file.
    assert!(matches!(read_status(&drive(id).unwrap(), 404), ResolveFail::Problem(ShareProblem::Gone, GONE_MSG)));
}

/// `kind url [file id query]` lines of the shared fixture list (also read by the app's and the share card's tests).
fn recognise_fixtures() -> Vec<(String, String, Option<String>)> {
    include_str!("fixtures/share/recognise.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let cols: Vec<&str> = l.split_whitespace().collect();
            (cols[0].to_string(), cols[1].to_string(), cols.get(2).map(|s| s.to_string()))
        })
        .collect()
}

#[test]
fn the_shared_list_of_share_links_is_what_the_engine_recognises() {
    let rows = recognise_fixtures();
    assert!(rows.len() > 40);
    for (kind, u, id) in rows {
        let got = match recognise(&u) {
            None => "none",
            Some(ShareLink::NoFile(ShareProblem::Folder, _)) => "folder",
            Some(ShareLink::NoFile(ShareProblem::NotAFile, _)) => "not_a_file",
            Some(ShareLink::NoFile(..)) => "other",
            Some(_) => "file",
        };
        assert_eq!(got, kind, "{u}");
        assert_eq!(file_id_query(&u), id, "{u}");
    }
}

#[test]
fn the_downloads_list_tells_two_drive_files_apart() {
    use crate::http_dl::driver::display_url;
    let a = display_url("https://drive.google.com/uc?id=1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ&export=download");
    let b = display_url("https://drive.google.com/uc?id=1cKSdgtWrPgvEsBGmjWALOH33taGyVXKb&export=download");
    assert_eq!(a, "https://drive.google.com/uc?id=1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ");
    assert_ne!(a, b);
    // Any other link still drops its query.
    assert_eq!(display_url("https://example.com/a.zip?token=secret"), "https://example.com/a.zip");
}

#[test]
fn the_mediafire_button_gives_the_file_address_plain_or_scrambled() {
    let at = url("https://www.mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file");
    let Step::Next(plain) = read_mediafire_page(&at, MEDIAFIRE_FILE) else { panic!("no button read") };
    assert!(plain.host_str().unwrap().starts_with("download") && plain.host_str().unwrap().ends_with(".mediafire.com"));
    assert!(plain.path().ends_with("/k4makp2pk726bmb/Fonts.zip"));
    let Step::Next(scrambled) = read_mediafire_page(&at, MEDIAFIRE_SCRAMBLED) else { panic!("no scrambled button read") };
    assert_eq!(scrambled, plain);
}

#[test]
fn the_mediafire_bot_check_and_an_empty_button_are_plain_errors() {
    let at = url("https://www.mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file");
    assert_eq!(read_mediafire_page(&at, MEDIAFIRE_CHECK), Step::Fail(ShareProblem::Changed, CHECK_MSG));
    let still_building = r##"<a class="input popsok" href="#" id="downloadButton">Download</a>"##;
    assert_eq!(read_mediafire_page(&at, still_building), Step::Fail(ShareProblem::Changed, CHANGED_MSG));
}

#[test]
fn sign_in_pages_and_mediafire_errors_are_read_from_the_redirect() {
    for to in ["https://accounts.google.com/ServiceLogin?continue=x", "https://login.live.com/login.srf?x=1"] {
        assert_eq!(read_hop(&url(to)), Some(Step::Fail(ShareProblem::Private, PRIVATE_MSG)), "{to}");
    }
    assert_eq!(
        read_hop(&url("https://www.mediafire.com/error.php?errno=320&origin=download")),
        Some(Step::Fail(ShareProblem::Gone, GONE_MSG))
    );
    assert_eq!(
        read_hop(&url("https://www.mediafire.com/error.php?errno=999")),
        Some(Step::Fail(ShareProblem::Private, PRIVATE_MSG))
    );
    assert_eq!(read_hop(&url("https://onedrive.live.com/:u:/g/personal/x/s!a?download=1")), None);
}

#[test]
fn statuses_map_to_plain_errors() {
    let d = ShareLink::DriveFile("abcdefghijk".into(), None, false);
    let m = ShareLink::MediaFire(url("https://www.mediafire.com/file/abcdefg/x/file"));
    assert!(matches!(read_status(&d, 404), ResolveFail::Problem(ShareProblem::Gone, _)));
    assert!(matches!(read_status(&d, 403), ResolveFail::Problem(ShareProblem::Private, _)));
    assert!(matches!(read_status(&d, 429), ResolveFail::Problem(ShareProblem::Quota, _)));
    assert!(matches!(read_status(&m, 403), ResolveFail::Problem(ShareProblem::Changed, CHECK_MSG)));
    assert!(matches!(read_status(&m, 503), ResolveFail::Status(503, None)));
    let o = ShareLink::OneDrive(url("https://1drv.ms/u/s!abc?download=1"));
    assert!(matches!(read_status(&o, 403), ResolveFail::Problem(ShareProblem::Private, ONEDRIVE_PRIVATE_MSG)));
    assert!(matches!(read_status(&o, 503), ResolveFail::Status(503, None)));
}

#[test]
fn only_an_attachment_or_a_non_page_type_is_the_file() {
    assert!(is_file_answer(Some("application/octet-stream"), None));
    assert!(is_file_answer(Some("text/html"), Some("attachment; filename=\"a.html\"")));
    assert!(!is_file_answer(Some("text/html; charset=utf-8"), None));
    assert!(!is_file_answer(None, None));
    assert!(!is_file_answer(Some("text/plain"), None));
}

#[test]
fn attributes_are_read_whole_and_entities_undone() {
    assert_eq!(attr(r#"<a data-href="x" href="y">"#, "href").as_deref(), Some("y"));
    assert_eq!(attr("<input type=hidden name='id' value=abc>", "type").as_deref(), Some("hidden"));
    assert_eq!(attr("<input type=hidden name='id' value=abc>", "name").as_deref(), Some("id"));
    assert_eq!(unescape("a&amp;amp;b"), "a&amp;b");
    assert_eq!(base64_decode("aHR0cHM6Ly9h").as_deref(), Some(&b"https://a"[..]));
    assert_eq!(base64_decode("aHR0cHM6Ly9hYg==").as_deref(), Some(&b"https://ab"[..]));
    assert_eq!(base64_decode("not base64!"), None);
}

#[test]
fn the_jar_sends_a_cookie_only_to_its_own_site() {
    let mut h = HeaderMap::new();
    h.append(SET_COOKIE, HeaderValue::from_static("a=1; Domain=.live.com; Path=/; Secure"));
    h.append(SET_COOKIE, HeaderValue::from_static("b=2; Path=/"));
    h.append(SET_COOKIE, HeaderValue::from_static("c=3; Domain=evil.example"));
    let mut jar = Jar::default();
    jar.take(&url("https://onedrive.live.com/x"), &h);
    assert_eq!(jar.header_for(&url("https://onedrive.live.com/y")).as_deref(), Some("a=1; b=2"));
    assert_eq!(jar.header_for(&url("https://login.live.com/")).as_deref(), Some("a=1"));
    assert_eq!(jar.header_for(&url("https://evil.example/")), None);
    let mut gone = HeaderMap::new();
    gone.append(SET_COOKIE, HeaderValue::from_static("b=; Max-Age=0"));
    jar.take(&url("https://onedrive.live.com/x"), &gone);
    assert_eq!(jar.header_for(&url("https://onedrive.live.com/y")).as_deref(), Some("a=1"));
}

#[test]
fn the_jar_deletes_by_expires_keeps_host_only_cookies_home_and_refuses_a_bare_suffix() {
    let mut h = HeaderMap::new();
    h.append(SET_COOKIE, HeaderValue::from_static("host=1; Path=/"));
    h.append(SET_COOKIE, HeaderValue::from_static("wide=2; Domain=live.com"));
    h.append(SET_COOKIE, HeaderValue::from_static("tld=3; Domain=.com"));
    h.append(SET_COOKIE, HeaderValue::from_static("later=4; Expires=Fri, 01 Jan 2100 00:00:00 GMT"));
    let mut jar = Jar::default();
    jar.take(&url("https://onedrive.live.com/x"), &h);
    assert_eq!(jar.header_for(&url("https://onedrive.live.com/")).as_deref(), Some("host=1; wide=2; later=4"));
    // A cookie set with no Domain stays on its own host; one for `.com` was never kept.
    assert_eq!(jar.header_for(&url("https://sub.onedrive.live.com/")).as_deref(), Some("wide=2"));
    assert_eq!(jar.header_for(&url("https://example.com/")), None);
    let mut gone = HeaderMap::new();
    gone.append(SET_COOKIE, HeaderValue::from_static("host=; Expires=Thu, 01 Jan 1970 00:00:00 GMT"));
    gone.append(SET_COOKIE, HeaderValue::from_static("later=; expires=Sun, 06-Nov-94 08:49:37 GMT"));
    jar.take(&url("https://onedrive.live.com/x"), &gone);
    assert_eq!(jar.header_for(&url("https://onedrive.live.com/")).as_deref(), Some("wide=2"));
    assert_eq!(http_date("Thu, 01 Jan 1970 00:00:10 GMT"), Some(10));
    assert_eq!(http_date("Wed, 09 Dec 2026 10:00:00 GMT"), Some(1_796_810_400));
    assert_eq!(http_date("not a date"), None);
}

#[test]
fn a_drive_resource_key_goes_to_the_download_address_and_past_the_warning_page() {
    let id = "1l_5RK28JRL19wpT22B-DY9We3TVXnnQQ";
    let link = recognise(&format!("https://drive.google.com/file/d/{id}/view?usp=sharing&resourcekey=0-AbC_d")).unwrap();
    assert_eq!(link, ShareLink::DriveFile(id.into(), Some("0-AbC_d".into()), false));
    let first = first_url(&link).unwrap();
    assert_eq!(first.as_str(), format!("https://drive.usercontent.google.com/download?id={id}&export=download&resourcekey=0-AbC_d"));
    // The warning page's form has no resourcekey of its own: the one asked with goes on.
    let Step::Next(next) = read_drive_page(&first, DRIVE_WARNING) else { panic!("no form read") };
    assert_eq!(query(&next, "resourcekey").as_deref(), Some("0-AbC_d"));
    assert!(query(&next, "confirm").is_some());
    // Without a key nothing is added.
    let plain = first_url(&recognise(&format!("https://drive.google.com/open?id={id}")).unwrap()).unwrap();
    assert_eq!(query(&plain, "resourcekey"), None);
}

#[test]
fn a_mediafire_button_is_followed_only_to_mediafire_over_https() {
    let at = url("https://www.mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file");
    let button = |href: &str| format!(r#"<a class="input popsok" href="{href}" id="downloadButton">Download</a>"#);
    for bad in [
        "http://download850.mediafire.com/abc/k4makp2pk726bmb/Fonts.zip",
        "https://192.168.1.1/admin",
        "https://router.local/x",
        "https://evilmediafire.com/x.zip",
        "https://mediafire.com.evil.test/x.zip",
    ] {
        assert_eq!(read_mediafire_page(&at, &button(bad)), Step::Fail(ShareProblem::Changed, CHANGED_MSG), "{bad}");
    }
    let good = "https://download850.mediafire.com/abc/k4makp2pk726bmb/Fonts.zip";
    assert_eq!(read_mediafire_page(&at, &button(good)), Step::Next(url(good)));
}

#[test]
fn a_page_never_leads_from_https_to_http_or_onto_the_local_network() {
    let web = url("https://www.mediafire.com/file/abc/file");
    assert!(next_allowed(&web, &url("https://download1.mediafire.com/a")));
    assert!(!next_allowed(&web, &url("http://download1.mediafire.com/a")));
    assert!(!next_allowed(&web, &url("https://10.0.0.2/a")));
    assert!(!next_allowed(&web, &url("https://127.0.0.1/a")));
    // A read that started on this device (tests, a share link served at home) may stay there.
    assert!(next_allowed(&url("http://127.0.0.1:8080/p"), &url("http://127.0.0.1:8080/f")));
}

#[test]
fn a_onedrive_root_folder_view_is_a_folder() {
    for u in [
        "https://onedrive.live.com/?id=root&resid=5BCA119EAD23B144!1138&cid=5BCA119EAD23B144",
        "https://onedrive.live.com/?cid=5BCA119EAD23B144&id=root",
    ] {
        assert!(matches!(recognise(u), Some(ShareLink::NoFile(ShareProblem::Folder, _))), "{u}");
    }
    assert!(matches!(
        recognise("https://onedrive.live.com/?resid=5BCA119EAD23B144!1138&authkey=!AB"),
        Some(ShareLink::OneDrive(_))
    ));
}

mod wire {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A server on 127.0.0.1 answering each request with `handler(path, cookie)`.
    async fn serve(handler: impl Fn(&str, Option<&str>) -> String + Send + Sync + 'static) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    let cookie = text.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("cookie").then(|| v.trim().to_string())
                    });
                    let _ = sock.write_all(handler(&path, cookie.as_deref()).as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        port
    }

    fn client() -> Client {
        Client::plain(reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap())
    }

    fn answer(head: &str, body: &str) -> String {
        format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_onedrive_chain_sends_back_the_cookies_its_hops_set() {
        let port = serve(|path, cookie| match path {
            "/s?download=1" => answer("301 Moved\r\nSet-Cookie: sess=abc; Path=/\r\nLocation: /redeem", ""),
            "/redeem" if cookie == Some("sess=abc") => answer("302 Found\r\nLocation: /file.bin", ""),
            "/redeem" => answer("302 Found\r\nLocation: https://login.live.com/x", ""),
            "/file.bin" => answer("200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"", "data"),
            _ => answer("404 Not Found", ""),
        })
        .await;
        let first = url(&format!("http://127.0.0.1:{port}/s?download=1"));
        let link = ShareLink::OneDrive(first.clone());
        let got = resolve_from(&client(), &link, first, None, None).await.unwrap();
        assert_eq!(got.url, format!("http://127.0.0.1:{port}/file.bin"));
        assert_eq!(got.cookie.as_deref(), Some("sess=abc"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_mediafire_page_is_never_the_answer_and_its_button_stays_on_mediafire() {
        let port = serve(move |path, _| match path {
            "/file/abcdefg/a.zip/file" => answer(
                "200 OK\r\nContent-Type: text/html",
                r#"<a class="input popsok" href="/dl/a.zip" id="downloadButton">Download</a>"#,
            ),
            "/dl/a.zip" => answer("200 OK\r\nContent-Type: application/zip", "PK"),
            "/file/hijklmn/b.zip/file" => answer("200 OK\r\nContent-Type: text/html", "<html>no button</html>"),
            _ => answer("404 Not Found", ""),
        })
        .await;
        // A button that points anywhere but MediaFire's own servers over https is not followed, even on this device.
        let first = url(&format!("http://127.0.0.1:{port}/file/abcdefg/a.zip/file"));
        let link = ShareLink::MediaFire(first.clone());
        assert!(matches!(
            resolve_from(&client(), &link, first, None, None).await,
            Err(ResolveFail::Problem(ShareProblem::Changed, _))
        ));
        let first = url(&format!("http://127.0.0.1:{port}/file/hijklmn/b.zip/file"));
        let link = ShareLink::MediaFire(first.clone());
        assert!(matches!(
            resolve_from(&client(), &link, first, None, None).await,
            Err(ResolveFail::Problem(ShareProblem::Changed, _))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_drive_quota_page_sent_with_a_403_is_the_quota_not_private() {
        let port = serve(|path, _| match path {
            "/busy" => answer("403 Forbidden\r\nContent-Type: text/html", DRIVE_QUOTA),
            _ => answer("403 Forbidden\r\nContent-Type: text/html", "<html><title>Forbidden</title></html>"),
        })
        .await;
        for (p, want) in [("/busy", ShareProblem::Quota), ("/private", ShareProblem::Private)] {
            let first = url(&format!("http://127.0.0.1:{port}{p}"));
            let link = ShareLink::DriveFile("abcdefghijk".into(), None, false);
            match resolve_from(&client(), &link, first, None, None).await {
                Err(ResolveFail::Problem(got, _)) => assert_eq!(got, want, "{p}"),
                other => panic!("{p}: {other:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_that_drips_ends_the_read_on_time() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut tmp = [0u8; 2048];
                    let _ = sock.read(&mut tmp).await;
                    let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 100000\r\n\r\n").await;
                    // A byte now and then, each well inside any read time-out.
                    for _ in 0..100 {
                        if sock.write_all(b"<").await.is_err() {
                            return;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                });
            }
        });
        let first = url(&format!("http://127.0.0.1:{port}/page"));
        let link = ShareLink::MediaFire(first.clone());
        let t0 = std::time::Instant::now();
        let got = resolve_within(&client(), &link, first, None, None, std::time::Duration::from_millis(600)).await;
        assert!(matches!(got, Err(ResolveFail::TimedOut)), "{got:?}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(3));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redirect_to_a_sign_in_page_is_private_and_a_404_is_gone() {
        let port = serve(|path, _| match path {
            "/private?download=1" => answer("302 Found\r\nLocation: https://login.live.com/login.srf", ""),
            _ => answer("404 Not Found", ""),
        })
        .await;
        for (p, want) in [("/private?download=1", ShareProblem::Private), ("/gone?download=1", ShareProblem::Gone)] {
            let first = url(&format!("http://127.0.0.1:{port}{p}"));
            let link = ShareLink::OneDrive(first.clone());
            match resolve_from(&client(), &link, first, None, None).await {
                Err(ResolveFail::Problem(got, _)) => assert_eq!(got, want, "{p}"),
                other => panic!("{p}: {other:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_drive_link_from_the_browser_is_read_with_its_sign_in() {
        // A file shared only with the signed-in account: without the account's cookie Drive sends a sign-in page.
        let port = serve(|path, cookie| match path {
            p if p.starts_with("/download") && cookie.is_some_and(|c| c.split("; ").any(|kv| kv == "SID=me")) => answer(
                "200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"",
                "data",
            ),
            _ => answer("302 Found\r\nLocation: https://accounts.google.com/ServiceLogin", ""),
        })
        .await;
        let first = url(&format!("http://127.0.0.1:{port}/download?id=abcdefghijk&export=download"));
        let link = ShareLink::DriveFile("abcdefghijk".into(), None, false);
        let typed = format!("http://127.0.0.1:{port}/download?id=abcdefghijk&export=download&authuser=0");
        let given = CookiePicker::for_link(&typed, Some("SID=me"), &[]);
        let got = resolve_from(&client(), &link, first.clone(), None, Some(&given)).await.unwrap();
        assert_eq!(got.cookie.as_deref(), Some("SID=me"));
        assert!(matches!(
            resolve_from(&client(), &link, first.clone(), None, None).await,
            Err(ResolveFail::Problem(ShareProblem::Private, _))
        ));
        // A cookie given for another host never goes along.
        let elsewhere = CookiePicker::for_link("http://other.test/x", Some("SID=me"), &[]);
        assert!(matches!(
            resolve_from(&client(), &link, first, None, Some(&elsewhere)).await,
            Err(ResolveFail::Problem(ShareProblem::Private, _))
        ));
    }

    #[test]
    fn a_drive_cookie_reaches_drives_other_hosts_only() {
        let link = ShareLink::DriveFile("abcdefghijk".into(), None, false);
        let given = CookiePicker::for_link("https://drive.google.com/file/d/abcdefghijk/view", Some("SID=me"), &[]);
        let jar = Jar::default();
        let at = |u: &str| hop_cookie(Some(&given), &link, &jar, &url(u));
        assert_eq!(at("https://drive.usercontent.google.com/download?id=abcdefghijk").as_deref(), Some("SID=me"));
        assert_eq!(at("https://drive.google.com/uc?id=abcdefghijk").as_deref(), Some("SID=me"));
        assert_eq!(at("https://accounts.google.com/x"), None);
        assert_eq!(at("https://evil.test/x"), None);
        let mf = ShareLink::MediaFire(url("https://www.mediafire.com/file/abcdefg/a.zip/file"));
        assert_eq!(hop_cookie(Some(&given), &mf, &jar, &url("https://drive.usercontent.google.com/x")), None);
    }

    #[test]
    fn a_hops_cookie_puts_the_jar_first_and_drops_a_browser_cookie_the_jar_replaced() {
        let link = ShareLink::MediaFire(url("https://www.mediafire.com/file/abcdefg/a.zip/file"));
        let given = CookiePicker::for_link(
            "https://www.mediafire.com/file/abcdefg/a.zip/file",
            Some("session=old; theme=dark"),
            &[],
        );
        let mut h = HeaderMap::new();
        h.append(SET_COOKIE, HeaderValue::from_static("session=fresh; Path=/"));
        h.append(SET_COOKIE, HeaderValue::from_static("token=1; Path=/"));
        let mut jar = Jar::default();
        let at = url("https://www.mediafire.com/x");
        jar.take(&at, &h);
        assert_eq!(hop_cookie(Some(&given), &link, &jar, &at).as_deref(), Some("session=fresh; token=1; theme=dark"));
        // With nothing in the jar the browser's cookie goes as it is.
        assert_eq!(hop_cookie(Some(&given), &link, &Jar::default(), &at).as_deref(), Some("session=old; theme=dark"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_host_passes_on_its_retry_after() {
        let port = serve(|_, _| answer("429 Too Many Requests\r\nRetry-After: 30", "")).await;
        let first = url(&format!("http://127.0.0.1:{port}/file/abcdefg/a.zip/file"));
        let link = ShareLink::MediaFire(first.clone());
        match resolve_from(&client(), &link, first, None, None).await {
            Err(ResolveFail::Status(429, Some(d))) => assert_eq!(d, std::time::Duration::from_secs(30)),
            other => panic!("{other:?}"),
        }
    }
}
