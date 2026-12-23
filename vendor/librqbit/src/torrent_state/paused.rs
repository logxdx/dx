use std::{collections::HashSet, sync::Arc};

use crate::{
    chunk_tracker::{ChunkTracker, HaveNeededSelected},
    storage::TorrentStorage,
    type_aliases::FileStorage,
};

use super::{ManagedTorrentShared, TorrentMetadata, streaming::TorrentStreams};

pub struct TorrentStatePaused {
    pub(crate) shared: Arc<ManagedTorrentShared>,
    pub(crate) metadata: Arc<TorrentMetadata>,
    pub(crate) files: FileStorage,
    pub(crate) chunk_tracker: ChunkTracker,
    pub(crate) streams: Arc<TorrentStreams>,
}

/// What `TorrentStatePaused::remove_files_data` did.
pub struct RemovedFilesData {
    /// Verified bytes the removed files held.
    pub freed_bytes: u64,
    /// The first error met while deleting files from disk. The chunk tracker was already updated,
    /// so the torrent never claims bytes that are gone even when this is set.
    pub io_error: Option<anyhow::Error>,
}

impl TorrentStatePaused {
    pub(crate) fn update_only_files(&mut self, only_files: &HashSet<usize>) -> anyhow::Result<()> {
        self.chunk_tracker
            .update_only_files(&self.metadata.file_infos, only_files)?;
        Ok(())
    }

    pub(crate) fn hns(&self) -> &HaveNeededSelected {
        self.chunk_tracker.get_hns()
    }

    /// The bytes of `files` are gone or no longer trusted, but the files stay in
    /// the selection. Their pieces (boundary pieces included) lose their have bits and are queued again,
    /// and each file's open handle is dropped so the next write re-creates it by path. Returns the
    /// verified bytes the files held. Nothing is deleted from disk.
    pub(crate) fn forget_files_data(
        &mut self,
        selection: &HashSet<usize>,
        files: &HashSet<usize>,
    ) -> anyhow::Result<u64> {
        let freed = self
            .chunk_tracker
            .remove_files_data(&self.metadata.file_infos, selection, files)?;
        for idx in files.iter().copied() {
            if let Err(e) = self.files.close_file(idx) {
                tracing::debug!(idx, "could not close the file handle: {e:#}");
            }
        }
        self.chunk_tracker.get_have_pieces_mut().flush(false)?;
        Ok(freed)
    }

    /// Drops the data of `remove`.
    ///
    /// Order: chunk tracker first (selection, have bits, per-file bytes, totals), then the files on
    /// disk, then a flush of the persisted bitfield. Each removed file is first cut to length 0 through
    /// its open handle, so the space returns at once even if a descriptor outlives the unlink, and then
    /// unlinked. A file that is already gone is not an error. Subfolders left empty are removed.
    ///
    /// Boundary pieces (shared with a kept file) lose their have bits too: they cannot be verified
    /// without the deleted bytes, so they download again, rewriting the kept file's bytes unchanged. The
    /// removed file's share of such a piece is written too (a piece is one write stream); it lands in the
    /// unlinked inode, whose descriptor the storage keeps (`take()` hands descriptors over on
    /// pause/unpause), and vanishes when the torrent is dropped. After a restart `init` may create an
    /// empty file at that path again and a boundary download can leave up to one piece of bytes in it;
    /// the file is not selected, so nothing else is downloaded into it.
    pub(crate) fn remove_files_data(
        &mut self,
        new_only_files: &HashSet<usize>,
        remove: &HashSet<usize>,
    ) -> anyhow::Result<RemovedFilesData> {
        let freed_bytes = self.chunk_tracker.remove_files_data(
            &self.metadata.file_infos,
            new_only_files,
            remove,
        )?;

        let mut io_error: Option<anyhow::Error> = None;
        let mut indices: Vec<usize> = remove.iter().copied().collect();
        indices.sort_unstable();
        for idx in indices {
            let fi = &self.metadata.file_infos[idx];
            if fi.attrs.padding {
                continue;
            }
            if let Err(e) = self.files.ensure_file_length(idx, 0) {
                tracing::debug!(idx, "could not cut the file before removing it: {e:#}");
            }
            if let Err(e) = self.files.remove_file(idx, &fi.relative_filename) {
                let not_found = e
                    .downcast_ref::<std::io::Error>()
                    .map(|io| io.kind() == std::io::ErrorKind::NotFound)
                    .unwrap_or(false);
                if !not_found && io_error.is_none() {
                    io_error = Some(e);
                }
            }
            // Folders the file leaves empty, nearest first. The torrent's own folder is never
            // touched: `ancestors()` ends with the empty path, which is skipped.
            for dir in fi.relative_filename.ancestors().skip(1) {
                if dir.as_os_str().is_empty() {
                    break;
                }
                let full = self.shared.options.output_folder.join(dir);
                let empty = std::fs::read_dir(&full)
                    .map(|mut it| it.next().is_none())
                    .unwrap_or(false);
                if !empty || self.files.remove_directory_if_empty(dir).is_err() {
                    break;
                }
            }
        }

        if let Err(e) = self.chunk_tracker.get_have_pieces_mut().flush(false) {
            if io_error.is_none() {
                io_error = Some(e);
            }
        }
        Ok(RemovedFilesData {
            freed_bytes,
            io_error,
        })
    }
}
