//! Thread-safe SQLite catalog store (`WAL`, `FTS5`, playlists, scan tracking).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::error::LibraryError;
use crate::models::{
    AlbumSummary, ArtistSummary, CoverArtRecord, FolderEntry, FolderListing, LibraryRootRow,
    LibrarySnapshot, PlaylistSummary, PlaylistTrackRow, ScanErrorRow, ScanProgress, TrackRow,
    UpsertTrackInput, sample_format_to_str,
};
use crate::tags::normalize_path_str;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS library_roots (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    path         TEXT NOT NULL UNIQUE,
    last_scan_at INTEGER,
    enabled      INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS cover_art (
    hash           TEXT PRIMARY KEY,
    cache_rel_path TEXT NOT NULL,
    width          INTEGER NOT NULL,
    height         INTEGER NOT NULL,
    mime_type      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS artists (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE
);

CREATE TABLE IF NOT EXISTS albums (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    title           TEXT NOT NULL COLLATE NOCASE,
    album_artist_id INTEGER REFERENCES artists(id) ON DELETE SET NULL,
    release_year    INTEGER,
    cover_hash      TEXT REFERENCES cover_art(hash) ON DELETE SET NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_albums_unique
    ON albums (title COLLATE NOCASE, COALESCE(album_artist_id, 0), COALESCE(release_year, 0));

CREATE TABLE IF NOT EXISTS cue_sheets (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    cue_path          TEXT NOT NULL UNIQUE,
    target_audio_path TEXT NOT NULL,
    raw_charset       TEXT NOT NULL,
    last_modified_ns  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS tracks (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    root_id          INTEGER REFERENCES library_roots(id) ON DELETE CASCADE,
    file_path        TEXT NOT NULL,
    album_id         INTEGER REFERENCES albums(id) ON DELETE SET NULL,
    artist_id        INTEGER REFERENCES artists(id) ON DELETE SET NULL,
    title            TEXT NOT NULL,
    track_number     INTEGER,
    disc_number      INTEGER,
    duration_ms      INTEGER NOT NULL,
    sample_rate      INTEGER NOT NULL,
    bit_depth        INTEGER NOT NULL,
    channels         INTEGER NOT NULL,
    codec            TEXT NOT NULL,
    sample_format    TEXT NOT NULL,
    cue_sheet_id     INTEGER REFERENCES cue_sheets(id) ON DELETE CASCADE,
    start_frame      INTEGER NOT NULL DEFAULT 0,
    end_frame        INTEGER,
    cover_hash       TEXT REFERENCES cover_art(hash) ON DELETE SET NULL,
    last_modified_ns INTEGER NOT NULL,
    file_size        INTEGER NOT NULL,
    UNIQUE(file_path, start_frame)
);

CREATE INDEX IF NOT EXISTS idx_tracks_file_path ON tracks(file_path);
CREATE INDEX IF NOT EXISTS idx_tracks_album     ON tracks(album_id);
CREATE INDEX IF NOT EXISTS idx_tracks_artist    ON tracks(artist_id);
CREATE INDEX IF NOT EXISTS idx_tracks_cue       ON tracks(cue_sheet_id);
CREATE INDEX IF NOT EXISTS idx_tracks_root      ON tracks(root_id);

CREATE VIRTUAL TABLE IF NOT EXISTS tracks_fts
    USING fts5(title, artist_name, album_title, file_path);

CREATE TABLE IF NOT EXISTS playlists (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL COLLATE NOCASE UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_items (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    track_id    INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, position)
);

CREATE TABLE IF NOT EXISTS scan_errors (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    file_path     TEXT NOT NULL UNIQUE,
    error_message TEXT NOT NULL,
    occurred_at   INTEGER NOT NULL
);
"#;

const TRACK_SELECT_SQL: &str = "
SELECT
    t.id,
    t.root_id,
    t.file_path,
    t.album_id,
    al.title AS album_title,
    t.artist_id,
    ar.name AS artist_name,
    aa.name AS album_artist,
    t.title,
    t.track_number,
    t.disc_number,
    t.duration_ms,
    t.sample_rate,
    t.bit_depth,
    t.channels,
    t.codec,
    t.sample_format,
    t.cue_sheet_id,
    t.start_frame,
    t.end_frame,
    COALESCE(t.cover_hash, al.cover_hash) AS cover_hash,
    t.last_modified_ns,
    t.file_size
FROM tracks t
LEFT JOIN albums al ON al.id = t.album_id
LEFT JOIN artists ar ON ar.id = t.artist_id
LEFT JOIN artists aa ON aa.id = al.album_artist_id
";

/// Cloneable SQLite database handle backed by `Arc<Mutex<Connection>>`.
#[derive(Clone)]
pub struct LibraryDb {
    conn: Arc<Mutex<Connection>>,
}

impl LibraryDb {
    /// Open or create the persistent SQLite library file at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self, LibraryError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| LibraryError::Io {
                path: Some(parent.to_path_buf()),
                source,
            })?;
        }
        let conn = Connection::open(db_path)?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Create an isolated in-memory database (used in unit/integration tests).
    pub fn open_in_memory() -> Result<Self, LibraryError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, LibraryError> {
        self.conn
            .lock()
            .map_err(|_| LibraryError::InvalidInput("Library database mutex poisoned".to_owned()))
    }

    // -------------------------------------------------------------------------
    // Library roots
    // -------------------------------------------------------------------------

    /// Register or re-enable a library folder root path.
    pub fn add_root(&self, path: &Path) -> Result<LibraryRootRow, LibraryError> {
        let norm = normalize_path_str(path);
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO library_roots(path, enabled) VALUES (?1, 1)
             ON CONFLICT(path) DO UPDATE SET enabled = 1",
            params![norm],
        )?;
        let row = conn.query_row(
            "SELECT id, path, last_scan_at, enabled FROM library_roots WHERE path = ?1",
            params![norm],
            map_root_row,
        )?;
        Ok(row)
    }

    /// Remove a library root, its indexed tracks, FTS rows, and orphaned metadata.
    pub fn remove_root(&self, root_id: i64) -> Result<(), LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("SELECT id FROM tracks WHERE root_id = ?1")?;
            let ids: Vec<i64> = stmt
                .query_map(params![root_id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            for id in ids {
                tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", params![id])?;
            }
        }
        tx.execute("DELETE FROM tracks WHERE root_id = ?1", params![root_id])?;
        tx.execute("DELETE FROM library_roots WHERE id = ?1", params![root_id])?;
        prune_orphans_tx(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// List configured library roots ordered by ID.
    pub fn list_roots(&self) -> Result<Vec<LibraryRootRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT id, path, last_scan_at, enabled FROM library_roots ORDER BY id ASC")?;
        let rows = stmt
            .query_map([], map_root_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Update `last_scan_at` timestamp for a root after scan completion.
    pub fn touch_root_scanned(&self, root_id: i64) -> Result<(), LibraryError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE library_roots SET last_scan_at = ?1 WHERE id = ?2",
            params![now_unix_secs(), root_id],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Cover art
    // -------------------------------------------------------------------------

    /// Fetch cached cover metadata by SHA-256 hash.
    pub fn get_cover_art(&self, hash: &str) -> Result<Option<CoverArtRecord>, LibraryError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT hash, cache_rel_path, width, height, mime_type
                 FROM cover_art WHERE hash = ?1",
                params![hash],
                |row| {
                    Ok(CoverArtRecord {
                        hash: row.get(0)?,
                        cache_rel_path: row.get(1)?,
                        width: row.get(2)?,
                        height: row.get(3)?,
                        mime_type: row.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Insert or update cached cover metadata.
    pub fn upsert_cover_art(&self, record: &CoverArtRecord) -> Result<(), LibraryError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO cover_art(hash, cache_rel_path, width, height, mime_type)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(hash) DO UPDATE SET
                cache_rel_path = excluded.cache_rel_path,
                width = excluded.width,
                height = excluded.height,
                mime_type = excluded.mime_type",
            params![
                record.hash,
                record.cache_rel_path,
                record.width,
                record.height,
                record.mime_type
            ],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Track & CUE ingestion
    // -------------------------------------------------------------------------

    /// Check stored `(last_modified_ns, file_size)` for fast incremental skip checks.
    pub fn lookup_standalone_file_stat(
        &self,
        file_path: &str,
    ) -> Result<Option<(i64, u64)>, LibraryError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT last_modified_ns, file_size FROM tracks
                 WHERE file_path = ?1 AND cue_sheet_id IS NULL
                 LIMIT 1",
                params![file_path],
                |row| {
                    let mtime: i64 = row.get(0)?;
                    let size_i64: i64 = row.get(1)?;
                    Ok((mtime, u64::try_from(size_i64).unwrap_or(0)))
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Check stored `last_modified_ns` for a `.cue` file.
    pub fn lookup_cue_mtime(&self, cue_path: &str) -> Result<Option<i64>, LibraryError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT last_modified_ns FROM cue_sheets WHERE cue_path = ?1",
                params![cue_path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(row)
    }

    /// Insert or update a single standalone track and sync `tracks_fts`.
    pub fn upsert_track(&self, input: &UpsertTrackInput) -> Result<i64, LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let track_id = upsert_track_tx(&tx, input)?;
        tx.commit()?;
        Ok(track_id)
    }

    /// Upsert a `.cue` sheet header and atomically replace all tracks linked to it.
    pub fn upsert_cue_tracks(
        &self,
        cue_path: &str,
        target_audio_path: &str,
        raw_charset: &str,
        cue_mtime_ns: i64,
        tracks: &[UpsertTrackInput],
    ) -> Result<i64, LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        tx.execute(
            "INSERT INTO cue_sheets(cue_path, target_audio_path, raw_charset, last_modified_ns)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(cue_path) DO UPDATE SET
                target_audio_path = excluded.target_audio_path,
                raw_charset = excluded.raw_charset,
                last_modified_ns = excluded.last_modified_ns",
            params![cue_path, target_audio_path, raw_charset, cue_mtime_ns],
        )?;
        let cue_id: i64 = tx.query_row(
            "SELECT id FROM cue_sheets WHERE cue_path = ?1",
            params![cue_path],
            |row| row.get(0),
        )?;

        // Delete previous CUE tracks & any unsplit monolithic track referencing the same backing file.
        {
            let mut stmt = tx.prepare(
                "SELECT id FROM tracks WHERE cue_sheet_id = ?1 OR (file_path = ?2 AND cue_sheet_id IS NULL)",
            )?;
            let old_ids: Vec<i64> = stmt
                .query_map(params![cue_id, target_audio_path], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for id in old_ids {
                tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", params![id])?;
            }
        }
        tx.execute(
            "DELETE FROM tracks WHERE cue_sheet_id = ?1 OR (file_path = ?2 AND cue_sheet_id IS NULL)",
            params![cue_id, target_audio_path],
        )?;

        for item in tracks {
            let mut owned = item.clone();
            owned.cue_sheet_id = Some(cue_id);
            upsert_track_tx(&tx, &owned)?;
        }

        tx.execute(
            "DELETE FROM scan_errors WHERE file_path = ?1 OR file_path = ?2",
            params![cue_path, target_audio_path],
        )?;
        prune_orphans_tx(&tx)?;
        tx.commit()?;
        Ok(cue_id)
    }

    /// Remove any tracks + FTS rows + CUE rows matching a deleted audio or `.cue` file path.
    pub fn delete_by_path(&self, path: &str) -> Result<usize, LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let cue_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM cue_sheets WHERE cue_path = ?1",
                params![path],
                |r| r.get(0),
            )
            .optional()?;

        let track_ids: Vec<i64> = if let Some(cid) = cue_id {
            let mut stmt = tx.prepare("SELECT id FROM tracks WHERE cue_sheet_id = ?1")?;
            stmt.query_map(params![cid], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        } else {
            let mut stmt = tx.prepare("SELECT id FROM tracks WHERE file_path = ?1")?;
            stmt.query_map(params![path], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };

        for id in &track_ids {
            tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", params![id])?;
        }

        let deleted = if let Some(cid) = cue_id {
            let n = tx.execute("DELETE FROM tracks WHERE cue_sheet_id = ?1", params![cid])?;
            tx.execute("DELETE FROM cue_sheets WHERE id = ?1", params![cid])?;
            n
        } else {
            tx.execute("DELETE FROM tracks WHERE file_path = ?1", params![path])?
        };

        tx.execute(
            "DELETE FROM scan_errors WHERE file_path = ?1",
            params![path],
        )?;
        prune_orphans_tx(&tx)?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Prune tracks belonging to `root_id` whose paths are absent from `seen_audio_paths`.
    pub fn prune_missing_under_root(
        &self,
        root_id: i64,
        seen_audio_paths: &HashSet<String>,
        seen_cue_paths: &HashSet<String>,
    ) -> Result<usize, LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let existing: Vec<(i64, String, Option<i64>)> = {
            let mut stmt =
                tx.prepare("SELECT id, file_path, cue_sheet_id FROM tracks WHERE root_id = ?1")?;
            stmt.query_map(params![root_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?
        };

        let mut removed = 0usize;
        for (id, file_path, _) in existing {
            if !seen_audio_paths.contains(&file_path) {
                tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", params![id])?;
                removed += tx.execute("DELETE FROM tracks WHERE id = ?1", params![id])?;
            }
        }

        let cues: Vec<(i64, String)> = {
            let mut stmt = tx.prepare("SELECT id, cue_path FROM cue_sheets")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (cue_id, cue_path) in cues {
            let has_tracks: i64 = tx.query_row(
                "SELECT COUNT(*) FROM tracks WHERE cue_sheet_id = ?1",
                params![cue_id],
                |r| r.get(0),
            )?;
            if has_tracks == 0 || !seen_cue_paths.is_empty() && !seen_cue_paths.contains(&cue_path)
            {
                // Only remove CUE sheet row if zero tracks remain (so multi-root cues stay safe).
                if has_tracks == 0 {
                    tx.execute("DELETE FROM cue_sheets WHERE id = ?1", params![cue_id])?;
                }
            }
        }

        prune_orphans_tx(&tx)?;
        tx.commit()?;
        Ok(removed)
    }

    // -------------------------------------------------------------------------
    // Scan errors
    // -------------------------------------------------------------------------

    /// Record or update a non-fatal indexing error for user visibility.
    pub fn record_scan_error(&self, file_path: &str, message: &str) -> Result<(), LibraryError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO scan_errors(file_path, error_message, occurred_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(file_path) DO UPDATE SET
                error_message = excluded.error_message,
                occurred_at = excluded.occurred_at",
            params![file_path, message, now_unix_secs()],
        )?;
        Ok(())
    }

    /// Return recent scan errors sorted newest-first.
    pub fn list_scan_errors(&self) -> Result<Vec<ScanErrorRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, file_path, error_message, occurred_at
             FROM scan_errors ORDER BY occurred_at DESC, id DESC LIMIT 200",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ScanErrorRow {
                    id: row.get(0)?,
                    file_path: row.get(1)?,
                    error_message: row.get(2)?,
                    occurred_at: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Clear recorded scan errors.
    pub fn clear_scan_errors(&self) -> Result<(), LibraryError> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM scan_errors", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Browse & Search queries
    // -------------------------------------------------------------------------

    /// Snapshot counts + roots for header/status bar.
    pub fn snapshot(&self, scan_progress: ScanProgress) -> Result<LibrarySnapshot, LibraryError> {
        let roots = self.list_roots()?;
        let conn = self.lock_conn()?;
        let total_tracks = query_count(&conn, "SELECT COUNT(*) FROM tracks")?;
        let total_albums = query_count(&conn, "SELECT COUNT(*) FROM albums")?;
        let total_artists = query_count(
            &conn,
            "SELECT COUNT(DISTINCT COALESCE(al.album_artist_id, t.artist_id))
             FROM tracks t
             LEFT JOIN albums al ON al.id = t.album_id
             WHERE COALESCE(al.album_artist_id, t.artist_id) IS NOT NULL",
        )?;
        Ok(LibrarySnapshot {
            roots,
            total_tracks,
            total_albums,
            total_artists,
            scan_progress,
        })
    }

    /// List albums with aggregated track count and duration.
    pub fn list_albums(&self, artist_id: Option<i64>) -> Result<Vec<AlbumSummary>, LibraryError> {
        let conn = self.lock_conn()?;
        let mut sql = String::from(
            "SELECT
                al.id,
                al.title,
                aa.name AS album_artist,
                al.release_year,
                COALESCE(al.cover_hash, MAX(t.cover_hash)) AS cover_hash,
                COUNT(t.id) AS track_count,
                COALESCE(SUM(t.duration_ms), 0) AS total_duration_ms
             FROM albums al
             LEFT JOIN artists aa ON aa.id = al.album_artist_id
             INNER JOIN tracks t ON t.album_id = al.id",
        );
        if artist_id.is_some() {
            sql.push_str(" WHERE (t.artist_id = ?1 OR al.album_artist_id = ?1)");
        }
        sql.push_str(
            " GROUP BY al.id
              ORDER BY al.title COLLATE NOCASE ASC, al.release_year ASC",
        );

        let mut stmt = conn.prepare(&sql)?;
        let rows = if let Some(aid) = artist_id {
            stmt.query_map(params![aid], map_album_summary)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map_album_summary)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    }

    /// List primary album artists (falling back to track artist for album-less tracks)
    /// so featured-artist combinations on an album do not clutter the artist index.
    pub fn list_artists(&self) -> Result<Vec<ArtistSummary>, LibraryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT
                ar.id,
                ar.name,
                COUNT(DISTINCT t.album_id) AS album_count,
                COUNT(DISTINCT t.id) AS track_count
             FROM artists ar
             INNER JOIN (
                SELECT
                    tr.id,
                    tr.album_id,
                    COALESCE(al.album_artist_id, tr.artist_id) AS primary_artist_id
                FROM tracks tr
                LEFT JOIN albums al ON al.id = tr.album_id
             ) t ON t.primary_artist_id = ar.id
             GROUP BY ar.id
             ORDER BY ar.name COLLATE NOCASE ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ArtistSummary {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    album_count: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    track_count: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Fetch ordered tracks for a specific album.
    pub fn list_tracks_for_album(&self, album_id: i64) -> Result<Vec<TrackRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "{TRACK_SELECT_SQL}
             WHERE t.album_id = ?1
             ORDER BY COALESCE(t.disc_number, 1) ASC, COALESCE(t.track_number, 9999) ASC, t.start_frame ASC, t.title COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![album_id], map_track_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Fetch tracks by a specific artist.
    pub fn list_tracks_for_artist(&self, artist_id: i64) -> Result<Vec<TrackRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "{TRACK_SELECT_SQL}
             WHERE t.artist_id = ?1 OR al.album_artist_id = ?1
             ORDER BY al.title COLLATE NOCASE ASC, COALESCE(t.disc_number, 1) ASC, COALESCE(t.track_number, 9999) ASC, t.start_frame ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![artist_id], map_track_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Fetch a page of tracks across the entire library.
    pub fn list_all_tracks(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<TrackRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "{TRACK_SELECT_SQL}
             ORDER BY al.title COLLATE NOCASE ASC, COALESCE(t.disc_number, 1) ASC, COALESCE(t.track_number, 9999) ASC, t.title COLLATE NOCASE ASC
             LIMIT ?1 OFFSET ?2"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(
                params![
                    i64::try_from(limit).unwrap_or(500),
                    i64::try_from(offset).unwrap_or(0)
                ],
                map_track_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Fetch a single track row by primary key.
    pub fn get_track_by_id(&self, track_id: i64) -> Result<Option<TrackRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let sql = format!("{TRACK_SELECT_SQL} WHERE t.id = ?1");
        let row = conn
            .query_row(&sql, params![track_id], map_track_row)
            .optional()?;
        Ok(row)
    }

    /// Browse virtual folders backed directly by indexed track paths (`None` = roots).
    pub fn list_folder(&self, folder_path: Option<&str>) -> Result<FolderListing, LibraryError> {
        let roots = self.list_roots()?;
        let conn = self.lock_conn()?;
        let sql = format!(
            "{TRACK_SELECT_SQL} ORDER BY t.file_path COLLATE NOCASE ASC, t.start_frame ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let all_tracks: Vec<TrackRow> = stmt
            .query_map([], map_track_row)?
            .collect::<Result<Vec<_>, _>>()?;

        let Some(current_raw) = folder_path.filter(|s| !s.trim().is_empty()) else {
            let mut folders = Vec::with_capacity(roots.len());
            for root in roots {
                let prefix_slash = ensure_trailing_sep(&root.path).to_ascii_lowercase();
                let count = all_tracks
                    .iter()
                    .filter(|t| t.file_path.to_ascii_lowercase().starts_with(&prefix_slash))
                    .count() as u64;
                let name = Path::new(&root.path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&root.path)
                    .to_owned();
                folders.push(FolderEntry {
                    name,
                    path: root.path,
                    track_count: count,
                });
            }
            return Ok(FolderListing {
                current_path: None,
                folders,
                tracks: Vec::new(),
            });
        };

        let current_clean = trim_trailing_sep(current_raw);
        let current_prefix = ensure_trailing_sep(current_clean).to_ascii_lowercase();
        let mut child_dirs: BTreeMap<String, (String, u64)> = BTreeMap::new();
        let mut direct_tracks = Vec::new();

        for track in all_tracks {
            let lower = track.file_path.to_ascii_lowercase();
            let Some(rel) = lower.strip_prefix(&current_prefix) else {
                continue;
            };
            let orig_rel = &track.file_path[current_prefix.len()..];
            if let Some(sep_idx) = rel.find(['\\', '/']) {
                let dir_name = orig_rel[..sep_idx].to_owned();
                let key = dir_name.to_ascii_lowercase();
                let full_child = format!("{}\\{dir_name}", current_clean);
                let entry = child_dirs.entry(key).or_insert((full_child, 0));
                entry.1 += 1;
            } else {
                direct_tracks.push(track);
            }
        }

        let folders = child_dirs
            .into_values()
            .map(|(path, track_count)| {
                let name = Path::new(&path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&path)
                    .to_owned();
                FolderEntry {
                    name,
                    path,
                    track_count,
                }
            })
            .collect();

        Ok(FolderListing {
            current_path: Some(current_clean.to_owned()),
            folders,
            tracks: direct_tracks,
        })
    }

    /// Instant full-text search across title, artist, album, and file path via FTS5.
    pub fn search_tracks(&self, query: &str, limit: usize) -> Result<Vec<TrackRow>, LibraryError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        let conn = self.lock_conn()?;

        if let Some(fts_query) = build_safe_fts_query(trimmed) {
            let sql = format!(
                "{TRACK_SELECT_SQL}
                 INNER JOIN tracks_fts fts ON fts.rowid = t.id
                 WHERE tracks_fts MATCH ?1
                 ORDER BY bm25(tracks_fts, 4.0, 2.5, 2.0, 0.5) ASC, al.title COLLATE NOCASE ASC, COALESCE(t.track_number, 9999) ASC
                 LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(params![fts_query, limit_i64], map_track_row)?
                .collect::<Result<Vec<_>, _>>()?;
            if !rows.is_empty() {
                return Ok(rows);
            }
        }

        // Fallback LIKE search for punctuation/substring queries without standalone tokens.
        let pattern = format!("%{trimmed}%");
        let sql = format!(
            "{TRACK_SELECT_SQL}
             WHERE t.title LIKE ?1 OR COALESCE(ar.name, '') LIKE ?1 OR COALESCE(al.title, '') LIKE ?1 OR t.file_path LIKE ?1
             ORDER BY t.title COLLATE NOCASE ASC
             LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![pattern, limit_i64], map_track_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -------------------------------------------------------------------------
    // Playlists CRUD
    // -------------------------------------------------------------------------

    /// Create a named playlist (returns existing playlist ID if case-insensitively equal? No, errors on duplicate).
    pub fn create_playlist(&self, name: &str) -> Result<PlaylistSummary, LibraryError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(LibraryError::InvalidInput(
                "Playlist name cannot be empty".to_owned(),
            ));
        }
        let now = now_unix_secs();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO playlists(name, created_at, updated_at) VALUES (?1, ?2, ?2)",
            params![trimmed, now],
        )?;
        let id = conn.last_insert_rowid();
        Ok(PlaylistSummary {
            id,
            name: trimmed.to_owned(),
            track_count: 0,
            total_duration_ms: 0,
        })
    }

    /// Rename a playlist.
    pub fn rename_playlist(&self, playlist_id: i64, new_name: &str) -> Result<(), LibraryError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(LibraryError::InvalidInput(
                "Playlist name cannot be empty".to_owned(),
            ));
        }
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE playlists SET name = ?1, updated_at = ?2 WHERE id = ?3",
            params![trimmed, now_unix_secs(), playlist_id],
        )?;
        if affected == 0 {
            return Err(LibraryError::NotFound(format!("Playlist {playlist_id}")));
        }
        Ok(())
    }

    /// Delete a playlist and all of its item references.
    pub fn delete_playlist(&self, playlist_id: i64) -> Result<(), LibraryError> {
        let conn = self.lock_conn()?;
        let affected = conn.execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])?;
        if affected == 0 {
            return Err(LibraryError::NotFound(format!("Playlist {playlist_id}")));
        }
        Ok(())
    }

    /// List all user playlists with aggregated counts.
    pub fn list_playlists(&self) -> Result<Vec<PlaylistSummary>, LibraryError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT
                p.id,
                p.name,
                COUNT(pi.track_id) AS track_count,
                COALESCE(SUM(t.duration_ms), 0) AS total_duration_ms
             FROM playlists p
             LEFT JOIN playlist_items pi ON pi.playlist_id = p.id
             LEFT JOIN tracks t ON t.id = pi.track_id
             GROUP BY p.id
             ORDER BY p.name COLLATE NOCASE ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(PlaylistSummary {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    track_count: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    total_duration_ms: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Fetch ordered tracks belonging to a playlist.
    pub fn get_playlist_tracks(
        &self,
        playlist_id: i64,
    ) -> Result<Vec<PlaylistTrackRow>, LibraryError> {
        let conn = self.lock_conn()?;
        let sql = "SELECT
                pi.position,
                t.id,
                t.root_id,
                t.file_path,
                t.album_id,
                al.title AS album_title,
                t.artist_id,
                ar.name AS artist_name,
                aa.name AS album_artist,
                t.title,
                t.track_number,
                t.disc_number,
                t.duration_ms,
                t.sample_rate,
                t.bit_depth,
                t.channels,
                t.codec,
                t.sample_format,
                t.cue_sheet_id,
                t.start_frame,
                t.end_frame,
                COALESCE(t.cover_hash, al.cover_hash) AS cover_hash,
                t.last_modified_ns,
                t.file_size
             FROM playlist_items pi
             INNER JOIN tracks t ON t.id = pi.track_id
             LEFT JOIN albums al ON al.id = t.album_id
             LEFT JOIN artists ar ON ar.id = t.artist_id
             LEFT JOIN artists aa ON aa.id = al.album_artist_id
             WHERE pi.playlist_id = ?1
             ORDER BY pi.position ASC";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![playlist_id], |row| {
                let position: i64 = row.get(0)?;
                let track = map_track_row_offset(row, 1)?;
                Ok(PlaylistTrackRow { position, track })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Append tracks to the end of a playlist.
    pub fn add_tracks_to_playlist(
        &self,
        playlist_id: i64,
        track_ids: &[i64],
    ) -> Result<(), LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM playlists WHERE id = ?1",
            params![playlist_id],
            |r| r.get(0),
        )?;
        if exists == 0 {
            return Err(LibraryError::NotFound(format!("Playlist {playlist_id}")));
        }
        let base_pos: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id = ?1",
            params![playlist_id],
            |r| r.get(0),
        )?;
        for (idx, track_id) in track_ids.iter().enumerate() {
            let pos = base_pos + i64::try_from(idx).unwrap_or(0);
            tx.execute(
                "INSERT INTO playlist_items(playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
                params![playlist_id, pos, track_id],
            )?;
        }
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_unix_secs(), playlist_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remove a single item by `position` and compact remaining positions sequentially.
    pub fn remove_playlist_item(
        &self,
        playlist_id: i64,
        position: i64,
    ) -> Result<(), LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let deleted = tx.execute(
            "DELETE FROM playlist_items WHERE playlist_id = ?1 AND position = ?2",
            params![playlist_id, position],
        )?;
        if deleted == 0 {
            return Err(LibraryError::NotFound(format!(
                "Playlist {playlist_id} position {position}"
            )));
        }
        let remaining: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT track_id FROM playlist_items WHERE playlist_id = ?1 ORDER BY position ASC",
            )?;
            stmt.query_map(params![playlist_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        tx.execute(
            "DELETE FROM playlist_items WHERE playlist_id = ?1",
            params![playlist_id],
        )?;
        for (idx, tid) in remaining.into_iter().enumerate() {
            let pos = i64::try_from(idx).unwrap_or(0);
            tx.execute(
                "INSERT INTO playlist_items(playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
                params![playlist_id, pos, tid],
            )?;
        }
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_unix_secs(), playlist_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replace playlist items in a new order (`track_ids`).
    pub fn reorder_playlist(
        &self,
        playlist_id: i64,
        ordered_track_ids: &[i64],
    ) -> Result<(), LibraryError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM playlist_items WHERE playlist_id = ?1",
            params![playlist_id],
        )?;
        for (idx, tid) in ordered_track_ids.iter().enumerate() {
            let pos = i64::try_from(idx).unwrap_or(0);
            tx.execute(
                "INSERT INTO playlist_items(playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
                params![playlist_id, pos, tid],
            )?;
        }
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_unix_secs(), playlist_id],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn configure_and_migrate(conn: &Connection) -> Result<(), LibraryError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SCHEMA_SQL)?;
    Ok(())
}

fn upsert_track_tx(tx: &Transaction<'_>, input: &UpsertTrackInput) -> Result<i64, LibraryError> {
    let artist_id = match input
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => Some(get_or_create_artist_tx(tx, name)?),
        None => None,
    };
    let album_artist_id = match input
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => Some(get_or_create_artist_tx(tx, name)?),
        None => artist_id,
    };
    let album_id = match input
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(title) => Some(get_or_create_album_tx(
            tx,
            title,
            album_artist_id,
            input.release_year,
            input.cover_hash.as_deref(),
        )?),
        None => None,
    };

    let sf_str = sample_format_to_str(input.sample_format);
    let duration_i64 = i64::try_from(input.duration_ms).unwrap_or(i64::MAX);
    let start_i64 = i64::try_from(input.start_frame).unwrap_or(i64::MAX);
    let end_i64 = input
        .end_frame
        .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
    let file_size_i64 = i64::try_from(input.file_size).unwrap_or(i64::MAX);

    tx.execute(
        "INSERT INTO tracks (
            root_id, file_path, album_id, artist_id, title, track_number, disc_number,
            duration_ms, sample_rate, bit_depth, channels, codec, sample_format,
            cue_sheet_id, start_frame, end_frame, cover_hash, last_modified_ns, file_size
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12, ?13,
            ?14, ?15, ?16, ?17, ?18, ?19
         )
         ON CONFLICT(file_path, start_frame) DO UPDATE SET
            root_id = COALESCE(excluded.root_id, tracks.root_id),
            album_id = excluded.album_id,
            artist_id = excluded.artist_id,
            title = excluded.title,
            track_number = excluded.track_number,
            disc_number = excluded.disc_number,
            duration_ms = excluded.duration_ms,
            sample_rate = excluded.sample_rate,
            bit_depth = excluded.bit_depth,
            channels = excluded.channels,
            codec = excluded.codec,
            sample_format = excluded.sample_format,
            cue_sheet_id = excluded.cue_sheet_id,
            end_frame = excluded.end_frame,
            cover_hash = excluded.cover_hash,
            last_modified_ns = excluded.last_modified_ns,
            file_size = excluded.file_size",
        params![
            input.root_id,
            input.file_path,
            album_id,
            artist_id,
            input.title,
            input.track_number,
            input.disc_number,
            duration_i64,
            input.sample_rate,
            input.bit_depth,
            input.channels,
            input.codec,
            sf_str,
            input.cue_sheet_id,
            start_i64,
            end_i64,
            input.cover_hash,
            input.last_modified_ns,
            file_size_i64,
        ],
    )?;

    let track_id: i64 = tx.query_row(
        "SELECT id FROM tracks WHERE file_path = ?1 AND start_frame = ?2",
        params![input.file_path, start_i64],
        |r| r.get(0),
    )?;

    let artist_text = input.artist.as_deref().unwrap_or("");
    let album_text = input.album.as_deref().unwrap_or("");
    tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", params![track_id])?;
    tx.execute(
        "INSERT INTO tracks_fts(rowid, title, artist_name, album_title, file_path)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            track_id,
            input.title,
            artist_text,
            album_text,
            input.file_path
        ],
    )?;

    tx.execute(
        "DELETE FROM scan_errors WHERE file_path = ?1",
        params![input.file_path],
    )?;
    Ok(track_id)
}

fn get_or_create_artist_tx(tx: &Transaction<'_>, name: &str) -> Result<i64, LibraryError> {
    tx.execute(
        "INSERT OR IGNORE INTO artists(name) VALUES (?1)",
        params![name],
    )?;
    let id = tx.query_row(
        "SELECT id FROM artists WHERE name = ?1 COLLATE NOCASE",
        params![name],
        |r| r.get(0),
    )?;
    Ok(id)
}

fn get_or_create_album_tx(
    tx: &Transaction<'_>,
    title: &str,
    album_artist_id: Option<i64>,
    release_year: Option<i32>,
    cover_hash: Option<&str>,
) -> Result<i64, LibraryError> {
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM albums
             WHERE title = ?1 COLLATE NOCASE
               AND COALESCE(album_artist_id, 0) = COALESCE(?2, 0)
               AND COALESCE(release_year, 0) = COALESCE(?3, 0)",
            params![title, album_artist_id, release_year],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        if let Some(hash) = cover_hash {
            tx.execute(
                "UPDATE albums SET cover_hash = COALESCE(cover_hash, ?1) WHERE id = ?2",
                params![hash, id],
            )?;
        }
        return Ok(id);
    }

    tx.execute(
        "INSERT INTO albums(title, album_artist_id, release_year, cover_hash)
         VALUES (?1, ?2, ?3, ?4)",
        params![title, album_artist_id, release_year, cover_hash],
    )?;
    Ok(tx.last_insert_rowid())
}

fn prune_orphans_tx(tx: &Transaction<'_>) -> Result<(), LibraryError> {
    tx.execute(
        "DELETE FROM albums WHERE id NOT IN (SELECT DISTINCT album_id FROM tracks WHERE album_id IS NOT NULL)",
        [],
    )?;
    tx.execute(
        "DELETE FROM artists
         WHERE id NOT IN (SELECT DISTINCT artist_id FROM tracks WHERE artist_id IS NOT NULL)
           AND id NOT IN (SELECT DISTINCT album_artist_id FROM albums WHERE album_artist_id IS NOT NULL)",
        [],
    )?;
    Ok(())
}

fn query_count(conn: &Connection, sql: &str) -> Result<u64, LibraryError> {
    let n: i64 = conn.query_row(sql, [], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

fn map_root_row(row: &Row<'_>) -> rusqlite::Result<LibraryRootRow> {
    let enabled_int: i64 = row.get(3)?;
    Ok(LibraryRootRow {
        id: row.get(0)?,
        path: row.get(1)?,
        last_scan_at: row.get(2)?,
        enabled: enabled_int != 0,
    })
}

fn map_album_summary(row: &Row<'_>) -> rusqlite::Result<AlbumSummary> {
    Ok(AlbumSummary {
        id: row.get(0)?,
        title: row.get(1)?,
        album_artist: row.get(2)?,
        release_year: row.get(3)?,
        cover_hash: row.get(4)?,
        track_count: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
        total_duration_ms: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
    })
}

fn map_track_row(row: &Row<'_>) -> rusqlite::Result<TrackRow> {
    map_track_row_offset(row, 0)
}

fn map_track_row_offset(row: &Row<'_>, offset: usize) -> rusqlite::Result<TrackRow> {
    Ok(TrackRow {
        id: row.get(offset)?,
        root_id: row.get(offset + 1)?,
        file_path: row.get(offset + 2)?,
        album_id: row.get(offset + 3)?,
        album_title: row.get(offset + 4)?,
        artist_id: row.get(offset + 5)?,
        artist_name: row.get(offset + 6)?,
        album_artist: row.get(offset + 7)?,
        title: row.get(offset + 8)?,
        track_number: row.get(offset + 9)?,
        disc_number: row.get(offset + 10)?,
        duration_ms: u64::try_from(row.get::<_, i64>(offset + 11)?).unwrap_or(0),
        sample_rate: row.get(offset + 12)?,
        bit_depth: row.get(offset + 13)?,
        channels: row.get(offset + 14)?,
        codec: row.get(offset + 15)?,
        sample_format: row.get(offset + 16)?,
        cue_sheet_id: row.get(offset + 17)?,
        start_frame: u64::try_from(row.get::<_, i64>(offset + 18)?).unwrap_or(0),
        end_frame: row
            .get::<_, Option<i64>>(offset + 19)?
            .and_then(|v| u64::try_from(v).ok()),
        cover_hash: row.get(offset + 20)?,
        last_modified_ns: row.get(offset + 21)?,
        file_size: u64::try_from(row.get::<_, i64>(offset + 22)?).unwrap_or(0),
    })
}

fn build_safe_fts_query(input: &str) -> Option<String> {
    let tokens: Vec<String> = input
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("\"{s}\"*"))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn trim_trailing_sep(path: &str) -> &str {
    path.trim_end_matches(['\\', '/'])
}

fn ensure_trailing_sep(path: &str) -> String {
    let trimmed = trim_trailing_sep(path);
    format!("{trimmed}\\")
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}
