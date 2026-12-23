use std::{
    fs::OpenOptions,
    io::IoSlice,
    path::{Path, PathBuf},
};

use anyhow::Context;
use tracing::warn;

use crate::{
    storage::{StorageFactoryExt, filesystem::opened_file::OurFileExt},
    torrent_state::{ManagedTorrentShared, TorrentMetadata},
};

use crate::storage::{StorageFactory, TorrentStorage};

use super::opened_file::OpenedFile;

#[derive(Default, Clone, Copy)]
pub struct FilesystemStorageFactory {}

impl StorageFactory for FilesystemStorageFactory {
    type Storage = FilesystemStorage;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> anyhow::Result<FilesystemStorage> {
        Ok(FilesystemStorage {
            output_folder: shared.options.output_folder.clone(),
            opened_files: Default::default(),
        })
    }

    fn clone_box(&self) -> crate::storage::BoxStorageFactory {
        self.boxed()
    }
}

pub struct FilesystemStorage {
    pub(crate) output_folder: PathBuf,
    pub(crate) opened_files: Vec<OpenedFile>,
}

impl FilesystemStorage {
    #[allow(dead_code)]
    pub(crate) fn take_fs(&self) -> anyhow::Result<Self> {
        Ok(Self {
            opened_files: self
                .opened_files
                .iter()
                .map(|f| f.take_clone())
                .collect::<anyhow::Result<Vec<_>>>()?,
            output_folder: self.output_folder.clone(),
        })
    }
}

impl TorrentStorage for FilesystemStorage {
    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.opened_files
            .get(file_id)
            .context("no such file")?
            .lock_or_open(false)? // A skipped file opens on first read
            .pread_exact(offset, buf)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let of = self.opened_files.get(file_id).context("no such file")?;
        #[cfg(windows)]
        return of.try_mark_sparse()?.pwrite_all(offset, buf);
        // A skipped or closed file is created/opened by its path on first write.
        #[cfg(not(windows))]
        return of.lock_or_open(true)?.pwrite_all(offset, buf);
    }

    fn pwrite_all_vectored(
        &self,
        file_id: usize,
        offset: u64,
        bufs: [IoSlice<'_>; 2],
    ) -> anyhow::Result<usize> {
        let of = self.opened_files.get(file_id).context("no such file")?;
        #[cfg(windows)]
        return of.try_mark_sparse()?.pwrite_all_vectored(offset, bufs);
        #[cfg(not(windows))]
        return of.lock_or_open(true)?.pwrite_all_vectored(offset, bufs);
    }

    fn remove_file(&self, _file_id: usize, filename: &Path) -> anyhow::Result<()> {
        Ok(std::fs::remove_file(self.output_folder.join(filename))?)
    }

    fn ensure_file_length(&self, file_id: usize, len: u64) -> anyhow::Result<()> {
        let f = &self.opened_files.get(file_id).context("no such file")?;
        #[cfg(windows)]
        f.try_mark_sparse()?;
        // Never creates a file just to cut or grow it: a missing file is an error, which the initial
        // check already reads as missing pieces.
        let f = f.lock_or_open(false)?;
        // Leave a file that already has the right length alone. Every start calls this
        // for every included file (`TorrentStateInitializing`, "Ensure file lengths are correct"), and
        // `ftruncate` stamps a new modified time on Linux/Android even when the length does not change,
        // so the embedder's file-health check (size and mtime) read finished files as changed after
        // each restart.
        if f.metadata().map(|m| m.len() == len).unwrap_or(false) {
            return Ok(());
        }
        Ok(f.set_len(len)?)
    }

    /// See `TorrentStorage::close_file`.
    fn close_file(&self, file_id: usize) -> anyhow::Result<()> {
        self.opened_files
            .get(file_id)
            .context("no such file")?
            .close();
        Ok(())
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self {
            opened_files: self
                .opened_files
                .iter()
                .map(|f| f.take_clone())
                .collect::<anyhow::Result<Vec<_>>>()?,
            output_folder: self.output_folder.clone(),
        }))
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        let path = self.output_folder.join(path);
        if !path.is_dir() {
            anyhow::bail!("cannot remove dir: {path:?} is not a directory")
        }
        if std::fs::read_dir(&path)?.count() == 0 {
            std::fs::remove_dir(&path).with_context(|| format!("error removing {path:?}"))
        } else {
            warn!("did not remove {path:?} as it was not empty");
            Ok(())
        }
    }

    fn init(
        &mut self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        let mut files = Vec::<OpenedFile>::new();
        // Only included files are created and opened here. Opening every file used to leave a 0-byte
        // file (and its folders) for each skipped one. The include set comes from
        // `ManagedTorrentShared::init_only_files`, because this signature has no room for it.
        let only_files: Option<Vec<usize>> = shared.init_only_files.lock().clone();
        for (idx, file_details) in metadata.file_infos.iter().enumerate() {
            let mut full_path = self.output_folder.clone();
            let relative_path = &file_details.relative_filename;
            full_path.push(relative_path);

            if file_details.attrs.padding {
                files.push(OpenedFile::new_dummy());
                continue;
            };
            if !only_files.as_ref().map(|o| o.contains(&idx)).unwrap_or(true) {
                // Skipped: no 0-byte file and no handle. The first write or read opens it by path.
                files.push(OpenedFile::new_lazy(full_path));
                continue;
            }
            // A file deleted while the app was closed stays deleted until the user
            // chooses what to do (`AddTorrentOptions::keep_missing_files`, set only for torrents in
            // `SessionOptions::hold_on_restore`). Without this the restore re-created it empty, the fast
            // resume check failed, and the torrent silently started over from 0%. Reads of it fail, which
            // the initial check counts as missing pieces, and the torrent stays paused, so its first write
            // (which creates it) only comes after the user's choice.
            // An empty file is still created: it has no pieces, so no write would ever make it, and a
            // missing one would stop the copy into the chosen folder. It holds no data to protect.
            if shared.options.keep_missing_files && file_details.len > 0 && !full_path.exists() {
                files.push(OpenedFile::new_lazy(full_path));
                continue;
            }
            std::fs::create_dir_all(full_path.parent().context("bug: no parent")?)?;
            let f = if shared.options.allow_overwrite {
                OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&full_path)
                    .with_context(|| format!("error opening {full_path:?} in read/write mode"))?
            } else {
                // create_new does not seem to work with read(true), so calling this twice.
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&full_path)
                    .with_context(|| {
                        format!(
                            "error creating a new file (because allow_overwrite = false) {:?}",
                            full_path
                        )
                    })?;
                OpenOptions::new().read(true).write(true).open(&full_path)?
            };
            files.push(OpenedFile::new(full_path.clone(), f));
        }

        self.opened_files = files;
        Ok(())
    }
}
