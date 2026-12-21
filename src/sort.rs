//! File-type classifier for sorting downloads into folders by type.
//!
//! Pure, session-free module used both when the engine fixes a download's folder and through
//! `nativeSortPreview` so every Add screen shows the exact folder the engine will use.

use serde::{Deserialize, Serialize};

use crate::config::SortByTypeFolders;

/// The seven fixed type categories. Users can rename the folders later, but the set of
/// categories and their default folder names are fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Videos,
    Music,
    Documents,
    Archives,
    Apps,
    Images,
    Other,
}

impl Category {
    pub const fn id(self) -> &'static str {
        match self {
            Category::Videos => "videos",
            Category::Music => "music",
            Category::Documents => "documents",
            Category::Archives => "archives",
            Category::Apps => "apps",
            Category::Images => "images",
            Category::Other => "other",
        }
    }

    pub fn from_id(id: &str) -> Option<Category> {
        match id.trim().to_ascii_lowercase().as_str() {
            "videos" => Some(Category::Videos),
            "music" => Some(Category::Music),
            "documents" => Some(Category::Documents),
            "archives" => Some(Category::Archives),
            "apps" => Some(Category::Apps),
            "images" => Some(Category::Images),
            "other" => Some(Category::Other),
            _ => None,
        }
    }

    pub const fn default_folder(self) -> &'static str {
        match self {
            Category::Videos => "Videos",
            Category::Music => "Music",
            Category::Documents => "Documents",
            Category::Archives => "Archives",
            Category::Apps => "Apps",
            Category::Images => "Images",
            Category::Other => "Other",
        }
    }
}

/// One chosen file in a torrent, for `torrent_category` and `sort_preview`. Accepts either
/// `name`/`size` or `MetadataFile`'s `path`/`length` shape.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PreviewFile {
    #[serde(alias = "path")]
    pub name: String,
    #[serde(alias = "length")]
    pub size: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SortPreviewRequest {
    pub name: Option<String>,
    pub content_type: Option<String>,
    pub files: Option<Vec<PreviewFile>>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SortPreviewResult {
    pub folder: Option<String>,
    pub known: bool,
}

fn extension_of(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let dot = base.rfind('.')?;
    // A leading dot (e.g. ".nomedia") or trailing dot ("file.") carries no extension.
    if dot == 0 || dot + 1 >= base.len() {
        return None;
    }
    Some(base[dot + 1..].to_ascii_lowercase())
}

/// Classifies by file extension only, returning `None` when the extension is absent or unlisted.
pub fn category_from_extension(name: &str) -> Option<Category> {
    let ext = extension_of(name)?;
    match ext.as_str() {
        // Videos (and standalone subtitles so subtitles land next to videos)
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "wmv" | "flv" | "ts" | "m2ts"
        | "mts" | "mpg" | "mpeg" | "3gp" | "ogv" | "vob" | "divx" | "srt" | "ass" | "ssa"
        | "vtt" | "sub" | "idx" | "sup" => Some(Category::Videos),

        // Music
        "mp3" | "flac" | "ogg" | "oga" | "opus" | "wav" | "m4a" | "aac" | "wma" | "alac"
        | "aiff" | "ape" | "mka" => Some(Category::Music),

        // Images
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "avif" | "svg"
        | "tif" | "tiff" => Some(Category::Images),

        // Documents
        "pdf" | "txt" | "md" | "rtf" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods"
        | "csv" | "ppt" | "pptx" | "odp" | "epub" | "mobi" | "azw3" | "djvu" | "cbz" | "cbr"
        | "nfo" | "html" | "htm" => Some(Category::Documents),

        // Archives (disc images iso/img/dmg live here; bin/cue intentionally fall back to Other)
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" | "iso" | "img"
        | "dmg" => Some(Category::Archives),

        // Apps
        "apk" | "xapk" | "apks" | "apkm" | "aab" => Some(Category::Apps),

        _ => None,
    }
}

/// Classifies by `Content-Type` header when it gives a concrete type. Generic binary types
/// (`application/octet-stream`, `binary/*`) return `None`.
pub fn category_from_content_type(content_type: &str) -> Option<Category> {
    let mime = content_type.split(';').next()?.trim().to_ascii_lowercase();
    if mime.is_empty() || mime == "application/octet-stream" || mime.starts_with("binary/") {
        return None;
    }
    if mime.starts_with("video/") {
        return Some(Category::Videos);
    }
    if mime.starts_with("audio/") {
        return Some(Category::Music);
    }
    if mime.starts_with("image/") {
        return Some(Category::Images);
    }
    if mime == "application/pdf"
        || mime.starts_with("text/")
        || mime == "application/epub+zip"
        || mime == "application/rtf"
        || mime == "application/msword"
        || mime == "application/vnd.ms-excel"
        || mime == "application/vnd.ms-powerpoint"
        || mime.starts_with("application/vnd.openxmlformats-officedocument.")
        || mime.starts_with("application/vnd.oasis.opendocument.")
    {
        return Some(Category::Documents);
    }
    if matches!(
        mime.as_str(),
        "application/zip"
            | "application/x-rar-compressed"
            | "application/vnd.rar"
            | "application/x-7z-compressed"
            | "application/gzip"
            | "application/x-gzip"
            | "application/x-tar"
    ) {
        return Some(Category::Archives);
    }
    if mime == "application/vnd.android.package-archive" {
        return Some(Category::Apps);
    }
    None
}

/// Decides a single file's category: listed extension first, otherwise useful `Content-Type`,
/// otherwise `Other`.
pub fn category(name: &str, content_type: Option<&str>) -> Category {
    if let Some(cat) = category_from_extension(name) {
        return cat;
    }
    if let Some(ct) = content_type {
        if let Some(cat) = category_from_content_type(ct) {
            return cat;
        }
    }
    Category::Other
}

/// Decides a torrent's category from its chosen files: the largest file wins, with ties broken
/// in favour of the file listed first. Returns `None` when no file is chosen.
pub fn torrent_category(files: &[PreviewFile]) -> Option<Category> {
    let mut iter = files.iter();
    let mut best = iter.next()?;
    for f in iter {
        // Strict `>` keeps the earlier file on equal sizes.
        if f.size > best.size {
            best = f;
        }
    }
    Some(category(&best.name, None))
}

/// Computes the Add-screen folder preview from a partial name, content type, or torrent file list,
/// resolving category names through the provided folder map.
pub fn sort_preview_with_folders(req: &SortPreviewRequest, folders: &SortByTypeFolders) -> SortPreviewResult {
    let unknown = || SortPreviewResult { folder: None, known: false };
    let known = |cat: Category| SortPreviewResult {
        folder: Some(folders.folder_for(cat).to_string()),
        known: true,
    };

    if let Some(files) = req.files.as_deref() {
        return match torrent_category(files) {
            Some(cat) => known(cat),
            None => unknown(),
        };
    }

    let name = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let content_type = req.content_type.as_deref().map(str::trim).filter(|s| !s.is_empty());

    if let Some(n) = name {
        return known(category(n, content_type));
    }
    if let Some(ct) = content_type {
        if let Some(cat) = category_from_content_type(ct) {
            return known(cat);
        }
    }
    unknown()
}

/// Computes the Add-screen folder preview using the default category folder names.
pub fn sort_preview(req: &SortPreviewRequest) -> SortPreviewResult {
    sort_preview_with_folders(req, &SortByTypeFolders::default())
}

/// JSON entry point behind `nativeSortPreview` with configured folder names. Never returns an error
/// envelope: unparseable input is treated as unknown (`{"folder":null,"known":false}`).
pub fn sort_preview_json_with_folders(request_json: &str, folders: &SortByTypeFolders) -> String {
    let res = match serde_json::from_str::<SortPreviewRequest>(request_json) {
        Ok(req) => sort_preview_with_folders(&req, folders),
        Err(_) => SortPreviewResult { folder: None, known: false },
    };
    serde_json::to_string(&res).unwrap_or_else(|_| r#"{"folder":null,"known":false}"#.to_string())
}

/// JSON entry point using the default category folder names.
pub fn sort_preview_json(request_json: &str) -> String {
    sort_preview_json_with_folders(request_json, &SortByTypeFolders::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_every_listed_extension_and_case() {
        let cases: &[(&str, Category)] = &[
            // Videos + subtitles
            ("film.mp4", Category::Videos),
            ("CLIP.MKV", Category::Videos),
            ("movie.avi", Category::Videos),
            ("cam.mov", Category::Videos),
            ("stream.webm", Category::Videos),
            ("video.m4v", Category::Videos),
            ("old.wmv", Category::Videos),
            ("flash.flv", Category::Videos),
            ("broadcast.ts", Category::Videos),
            ("bluray.m2ts", Category::Videos),
            ("avchd.mts", Category::Videos),
            ("clip.mpg", Category::Videos),
            ("clip.mpeg", Category::Videos),
            ("phone.3gp", Category::Videos),
            ("open.ogv", Category::Videos),
            ("dvd.vob", Category::Videos),
            ("rip.divx", Category::Videos),
            ("subs.srt", Category::Videos),
            ("subs.ass", Category::Videos),
            ("subs.ssa", Category::Videos),
            ("subs.vtt", Category::Videos),
            ("subs.sub", Category::Videos),
            ("subs.idx", Category::Videos),
            ("subs.sup", Category::Videos),
            // Music
            ("track.mp3", Category::Music),
            ("album.flac", Category::Music),
            ("song.ogg", Category::Music),
            ("audio.oga", Category::Music),
            ("voice.opus", Category::Music),
            ("wave.wav", Category::Music),
            ("podcast.m4a", Category::Music),
            ("stream.aac", Category::Music),
            ("win.wma", Category::Music),
            ("apple.alac", Category::Music),
            ("studio.aiff", Category::Music),
            ("monkey.ape", Category::Music),
            ("matroska.mka", Category::Music),
            // Images
            ("photo.jpg", Category::Images),
            ("photo.JPEG", Category::Images),
            ("shot.png", Category::Images),
            ("anim.gif", Category::Images),
            ("pic.webp", Category::Images),
            ("raw.bmp", Category::Images),
            ("ios.heic", Category::Images),
            ("ios.heif", Category::Images),
            ("next.avif", Category::Images),
            ("vector.svg", Category::Images),
            ("scan.tif", Category::Images),
            ("scan.tiff", Category::Images),
            // Documents
            ("book.pdf", Category::Documents),
            ("notes.txt", Category::Documents),
            ("readme.md", Category::Documents),
            ("letter.rtf", Category::Documents),
            ("old.doc", Category::Documents),
            ("report.docx", Category::Documents),
            ("writer.odt", Category::Documents),
            ("sheet.xls", Category::Documents),
            ("budget.xlsx", Category::Documents),
            ("calc.ods", Category::Documents),
            ("data.csv", Category::Documents),
            ("deck.ppt", Category::Documents),
            ("slides.pptx", Category::Documents),
            ("impress.odp", Category::Documents),
            ("novel.epub", Category::Documents),
            ("kindle.mobi", Category::Documents),
            ("kindle.azw3", Category::Documents),
            ("scan.djvu", Category::Documents),
            ("comic.cbz", Category::Documents),
            ("comic.cbr", Category::Documents),
            ("release.nfo", Category::Documents),
            ("page.html", Category::Documents),
            ("page.htm", Category::Documents),
            // Archives
            ("bundle.zip", Category::Archives),
            ("parts.rar", Category::Archives),
            ("pack.7z", Category::Archives),
            ("backup.tar", Category::Archives),
            ("dump.gz", Category::Archives),
            ("dump.bz2", Category::Archives),
            ("dump.xz", Category::Archives),
            ("dump.zst", Category::Archives),
            ("source.tar.gz", Category::Archives),
            ("source.tgz", Category::Archives),
            ("ubuntu.iso", Category::Archives),
            ("disk.img", Category::Archives),
            ("installer.dmg", Category::Archives),
            // Apps
            ("maglev.apk", Category::Apps),
            ("bundle.xapk", Category::Apps),
            ("split.apks", Category::Apps),
            ("mirror.apkm", Category::Apps),
            ("play.aab", Category::Apps),
            // Other (including ambiguous disc pair bin/cue)
            ("disc.bin", Category::Other),
            ("disc.cue", Category::Other),
            ("unknown.xyz", Category::Other),
            ("README", Category::Other),
            (".hidden", Category::Other),
            ("trailingdot.", Category::Other),
        ];

        for (name, expected) in cases {
            assert_eq!(category(name, None), *expected, "failed on {name}");
        }
    }

    #[test]
    fn nested_paths_use_basename_extension() {
        assert_eq!(category("Show.S01/Extras/Ep01.mkv", None), Category::Videos);
        assert_eq!(category(r"Music\Album\01 Track.FLAC", None), Category::Music);
        assert_eq!(category("dir.mp4/README", None), Category::Other);
    }

    #[test]
    fn extension_takes_priority_over_content_type() {
        assert_eq!(category("song.mp3", Some("video/mp4")), Category::Music);
        assert_eq!(category("film.mp4", Some("application/octet-stream")), Category::Videos);
        assert_eq!(category("app.apk", Some("application/zip")), Category::Apps);
    }

    #[test]
    fn content_type_fallback_when_extension_unknown_or_missing() {
        assert_eq!(category("download", Some("video/mp4; codecs=\"avc1\"")), Category::Videos);
        assert_eq!(category("stream", Some("audio/mpeg")), Category::Music);
        assert_eq!(category("pic.dat", Some("image/webp")), Category::Images);
        assert_eq!(category("get", Some("application/pdf")), Category::Documents);
        assert_eq!(category("notes", Some("text/plain; charset=utf-8")), Category::Documents);
        assert_eq!(category("book", Some("application/epub+zip")), Category::Documents);
        assert_eq!(category("doc", Some("application/msword")), Category::Documents);
        assert_eq!(
            category("sheet", Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")),
            Category::Documents
        );
        assert_eq!(
            category("odt", Some("application/vnd.oasis.opendocument.text")),
            Category::Documents
        );
        assert_eq!(category("pkg", Some("application/zip")), Category::Archives);
        assert_eq!(category("pkg", Some("application/x-rar-compressed")), Category::Archives);
        assert_eq!(category("pkg", Some("application/x-7z-compressed")), Category::Archives);
        assert_eq!(category("pkg", Some("application/gzip")), Category::Archives);
        assert_eq!(category("pkg", Some("application/x-tar")), Category::Archives);
        assert_eq!(
            category("app", Some("application/vnd.android.package-archive")),
            Category::Apps
        );
    }

    #[test]
    fn generic_binary_content_types_fall_back_to_other_or_unknown() {
        assert_eq!(category("blob.bin", Some("application/octet-stream")), Category::Other);
        assert_eq!(category("blob", Some("binary/octet-stream")), Category::Other);
        assert_eq!(category_from_content_type("application/octet-stream"), None);
        assert_eq!(category_from_content_type("binary/anything"), None);
    }

    #[test]
    fn torrent_follows_largest_file_and_breaks_ties_by_first_listed() {
        let files = vec![
            PreviewFile { name: "Show.S01/Subs/eng.srt".into(), size: 42_000 },
            PreviewFile { name: "Show.S01/Album.flac".into(), size: 80_000_000 },
            PreviewFile { name: "Show.S01/Episode.01.mkv".into(), size: 1_400_000_000 },
            PreviewFile { name: "Show.S01/cover.jpg".into(), size: 250_000 },
        ];
        assert_eq!(torrent_category(&files), Some(Category::Videos));

        // Equal sizes: first listed wins
        let tied = vec![
            PreviewFile { name: "song.mp3".into(), size: 500 },
            PreviewFile { name: "video.mp4".into(), size: 500 },
        ];
        assert_eq!(torrent_category(&tied), Some(Category::Music));

        assert_eq!(torrent_category(&[]), None);
    }

    #[test]
    fn sort_preview_json_handles_files_names_content_types_and_unknown() {
        assert_eq!(
            sort_preview_json(r#"{"name":"Ubuntu.iso"}"#),
            r#"{"folder":"Archives","known":true}"#
        );
        assert_eq!(
            sort_preview_json(r#"{"name":"payload.unknown","content_type":"application/octet-stream"}"#),
            r#"{"folder":"Other","known":true}"#
        );
        assert_eq!(
            sort_preview_json(r#"{"content_type":"video/webm"}"#),
            r#"{"folder":"Videos","known":true}"#
        );
        assert_eq!(
            sort_preview_json(r#"{"content_type":"application/octet-stream"}"#),
            r#"{"folder":null,"known":false}"#
        );
        assert_eq!(
            sort_preview_json(r#"{"files":[{"path":"pack/readme.txt","length":10},{"path":"pack/app.apk","length":20}]}"#),
            r#"{"folder":"Apps","known":true}"#
        );
        assert_eq!(
            sort_preview_json(r#"{"files":[]}"#),
            r#"{"folder":null,"known":false}"#
        );
        assert_eq!(sort_preview_json("{}"), r#"{"folder":null,"known":false}"#);
        assert_eq!(sort_preview_json("not json"), r#"{"folder":null,"known":false}"#);
    }

    #[test]
    fn sort_preview_uses_custom_folder_names() {
        let mut folders = SortByTypeFolders::default();
        folders.videos = "Films".into();
        assert_eq!(
            sort_preview_json_with_folders(r#"{"name":"movie.mkv"}"#, &folders),
            r#"{"folder":"Films","known":true}"#
        );
        assert_eq!(
            sort_preview_json_with_folders(r#"{"name":"song.mp3"}"#, &folders),
            r#"{"folder":"Music","known":true}"#
        );
    }
}
