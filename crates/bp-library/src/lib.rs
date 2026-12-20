//! SQLite music library indexer, CUE sheet parser, album art cache, and folder watcher.

pub mod art;
pub mod cue;
pub mod db;
pub mod error;
pub mod models;
pub mod scanner;
pub mod tags;
pub mod watcher;

use std::path::Path;

pub use art::ArtCache;
pub use db::LibraryDb;
pub use error::LibraryError;
pub use models::{
    AlbumSummary, ArtistSummary, CoverArtRecord, FolderEntry, FolderListing, LibraryRootRow,
    LibrarySnapshot, PlaylistSummary, PlaylistTrackRow, ScanErrorRow, ScanProgress, TrackRow,
    UpsertTrackInput,
};
pub use scanner::{LibraryScanner, ScanProgressCallback};
pub use watcher::{LibraryWatcher, WatcherChangeCallback};

/// High-level coordinator owning `LibraryDb`, `ArtCache`, `LibraryScanner`, and `LibraryWatcher`.
pub struct LibraryManager {
    db: LibraryDb,
    art_cache: ArtCache,
    scanner: LibraryScanner,
    watcher: LibraryWatcher,
}

impl LibraryManager {
    /// Open SQLite DB + cover art cache and launch background scanner and folder watcher threads.
    pub fn open(
        db_path: &Path,
        art_cache_dir: &Path,
        on_scan_progress: Option<ScanProgressCallback>,
        on_fs_change: Option<WatcherChangeCallback>,
    ) -> Result<Self, LibraryError> {
        let db = LibraryDb::open(db_path)?;
        let art_cache = ArtCache::new(art_cache_dir)?;
        let scanner = LibraryScanner::spawn(db.clone(), art_cache.clone(), on_scan_progress)?;
        let watcher = LibraryWatcher::spawn(db.clone(), art_cache.clone(), on_fs_change)?;
        Ok(Self {
            db,
            art_cache,
            scanner,
            watcher,
        })
    }

    #[must_use]
    pub fn db(&self) -> &LibraryDb {
        &self.db
    }

    #[must_use]
    pub fn art_cache(&self) -> &ArtCache {
        &self.art_cache
    }

    #[must_use]
    pub fn scanner(&self) -> &LibraryScanner {
        &self.scanner
    }

    /// Add a library root, update file watches, and start an asynchronous scan of that root.
    pub fn add_root_and_scan(&self, path: &Path) -> Result<LibraryRootRow, LibraryError> {
        if !path.is_dir() {
            return Err(LibraryError::InvalidInput(format!(
                "Directory does not exist: {}",
                path.display()
            )));
        }
        let root = self.db.add_root(path)?;
        let roots = self.db.list_roots()?;
        self.watcher.sync_roots(roots);
        self.scanner.trigger_scan_root(root.id, false)?;
        Ok(root)
    }

    /// Remove a library root, prune its tracks, and refresh file watches.
    pub fn remove_root(&self, root_id: i64) -> Result<(), LibraryError> {
        self.db.remove_root(root_id)?;
        let roots = self.db.list_roots()?;
        self.watcher.sync_roots(roots);
        Ok(())
    }

    /// Current library snapshot combining DB stats and active scanner status.
    pub fn snapshot(&self) -> Result<LibrarySnapshot, LibraryError> {
        self.db.snapshot(self.scanner.current_progress())
    }
}
