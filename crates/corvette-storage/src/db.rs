//! Batched SQLite WAL recording segment metadata store.

use std::path::Path;
use std::sync::{Mutex, RwLock};
pub mod events;
mod playback;
pub use playback::Listed;
mod snapshots;
mod timeline;

use corvette_domain::CameraId;
use rusqlite::{Connection, params};

use crate::StorageError;

/// New recording segment metadata to persist in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRecordingSegment {
    /// Camera identifier.
    pub camera_id: CameraId,
    /// Relative path beneath `recordings_root`.
    pub relative_path: String,
    /// Segment start UNIX timestamp (seconds).
    pub start_time_s: i64,
    /// Segment end UNIX timestamp (seconds).
    pub end_time_s: i64,
    /// Motion frame/event count during segment.
    pub motion_count: u32,
    /// Tracked object count during segment.
    pub object_count: u32,
    /// Whether any Alert review item overlapped this segment.
    pub has_alert: bool,
    /// Whether any Detection review item overlapped this segment.
    pub has_detection: bool,
    /// Segment file size on disk in bytes.
    pub segment_size_bytes: u64,
    /// Whether this segment is protected (e.g. referenced by an active Export/Case).
    pub protected: bool,
}

/// Persisted recording segment row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSegment {
    /// Primary key row ID.
    pub id: i64,
    /// Camera identifier.
    pub camera_id: CameraId,
    /// Relative path beneath `recordings_root`.
    pub relative_path: String,
    /// Segment start UNIX timestamp (seconds).
    pub start_time_s: i64,
    /// Segment end UNIX timestamp (seconds).
    pub end_time_s: i64,
    /// Motion count during segment.
    pub motion_count: u32,
    /// Tracked object count during segment.
    pub object_count: u32,
    /// Whether an Alert overlapped this segment.
    pub has_alert: bool,
    /// Whether a Detection overlapped this segment.
    pub has_detection: bool,
    /// Segment file size in bytes.
    pub segment_size_bytes: u64,
    /// Whether protected from retention expiry.
    pub protected: bool,
}

/// Thread-safe SQLite WAL metadata store (`synchronous = NORMAL`).
pub struct StorageDb {
    conn: Mutex<Connection>,
    // Serialize event creation with retention snapshots through unlink, not recorder writes.
    pub(crate) retention: RwLock<()>,
}

impl StorageDb {
    /// Opens or creates a file-backed SQLite database configured for WAL + `synchronous = NORMAL`.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        Self::init_conn(conn)
    }

    /// Opens an in-memory SQLite database for deterministic unit/integration testing.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self, StorageError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS recording_segments (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 camera_id TEXT NOT NULL,
                 relative_path TEXT NOT NULL UNIQUE,
                 start_time_s INTEGER NOT NULL,
                 end_time_s INTEGER NOT NULL,
                 motion_count INTEGER NOT NULL DEFAULT 0,
                 object_count INTEGER NOT NULL DEFAULT 0,
                 has_alert INTEGER NOT NULL DEFAULT 0,
                 has_detection INTEGER NOT NULL DEFAULT 0,
                 segment_size_bytes INTEGER NOT NULL,
                 protected INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_segments_cam_time
                 ON recording_segments(camera_id, start_time_s);",
        )?;
        conn.execute_batch(events::SCHEMA)?;
        conn.execute_batch(timeline::SCHEMA)?;
        conn.execute_batch(snapshots::SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
            retention: RwLock::new(()),
        })
    }

    fn connection(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the active SQLite `journal_mode` (`"wal"` for file-backed DBs).
    pub fn journal_mode(&self) -> Result<String, StorageError> {
        let conn = self.connection();
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Inserts all `segments` inside a single SQLite transaction.
    pub fn insert_segments_batch(
        &self,
        segments: &[NewRecordingSegment],
    ) -> Result<usize, StorageError> {
        self.write_batch(segments, false)
    }

    pub(crate) fn write_batch(
        &self,
        segments: &[NewRecordingSegment],
        recover: bool,
    ) -> Result<usize, StorageError> {
        if segments.is_empty() {
            return Ok(0);
        }
        let mut conn = self.connection();
        let tx = conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut sql = String::from(
                "INSERT INTO recording_segments (
                    camera_id, relative_path, start_time_s, end_time_s,
                    motion_count, object_count, has_alert, has_detection,
                    segment_size_bytes, protected
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            );
            if recover {
                // A restart must never overwrite enrichment or protection flags.
                sql.push_str(" ON CONFLICT(relative_path) DO NOTHING");
            }
            let mut stmt = tx.prepare_cached(&sql)?;
            for seg in segments {
                inserted += stmt.execute(params![
                    seg.camera_id.as_str(),
                    seg.relative_path,
                    seg.start_time_s,
                    seg.end_time_s,
                    seg.motion_count,
                    seg.object_count,
                    i32::from(seg.has_alert),
                    i32::from(seg.has_detection),
                    i64::try_from(seg.segment_size_bytes).unwrap_or(i64::MAX),
                    i32::from(seg.protected),
                ])?;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Merge late analysis for one published file. Never insert, downgrade,
    /// or modify alert and protection decisions made by other writers.
    pub fn enrich_recording(&self, row: &NewRecordingSegment) -> Result<(), StorageError> {
        self.connection()
            .prepare_cached(
                "UPDATE recording_segments SET motion_count = max(motion_count, ?1),
             object_count = max(object_count, ?2), has_detection = max(has_detection, ?3)
             WHERE camera_id = ?4 AND relative_path = ?5",
            )?
            .execute(params![
                row.motion_count,
                row.object_count,
                row.has_detection,
                row.camera_id.as_str(),
                row.relative_path
            ])?;
        Ok(())
    }

    /// Recent timeline for the API. Keep paths and internal row IDs out of the result.
    pub fn recent_recordings(&self, camera: &CameraId) -> Result<Vec<(i64, i64)>, StorageError> {
        let conn = self.connection();
        let mut query = conn.prepare_cached(
            "SELECT start_time_s, end_time_s FROM recording_segments
             WHERE camera_id = ?1 ORDER BY start_time_s DESC, id DESC LIMIT 100",
        )?;
        let rows = query.query_map([camera.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Lists all segments for `camera_id` ordered by `start_time_s ASC`.
    pub fn list_segments_for_camera(
        &self,
        camera_id: &CameraId,
    ) -> Result<Vec<RecordingSegment>, StorageError> {
        let conn = self.connection();
        let mut stmt = conn.prepare_cached(
            "SELECT id, camera_id, relative_path, start_time_s, end_time_s,
                    motion_count, object_count, has_alert, has_detection,
                    segment_size_bytes, protected
             FROM recording_segments
             WHERE camera_id = ?1
             ORDER BY start_time_s, end_time_s, id",
        )?;
        let rows = stmt.query_map([camera_id.as_str()], |row| {
            let cam_raw: String = row.get(1)?;
            Ok((
                row.get::<_, i64>(0)?,
                cam_raw,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, u32>(5)?,
                row.get::<_, u32>(6)?,
                row.get::<_, i32>(7)? != 0,
                row.get::<_, i32>(8)? != 0,
                row.get::<_, i64>(9)?,
                row.get::<_, i32>(10)? != 0,
            ))
        })?;

        let mut out = Vec::new();
        for item in rows {
            let (
                id,
                cam_raw,
                relative_path,
                start_time_s,
                end_time_s,
                motion_count,
                object_count,
                has_alert,
                has_detection,
                size_i64,
                protected,
            ) = item?;
            let cam =
                CameraId::new(&cam_raw).map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
            out.push(RecordingSegment {
                id,
                camera_id: cam,
                relative_path,
                start_time_s,
                end_time_s,
                motion_count,
                object_count,
                has_alert,
                has_detection,
                segment_size_bytes: u64::try_from(size_i64).unwrap_or(0),
                protected,
            });
        }
        Ok(out)
    }

    /// Deletes segment rows matching `ids` in a single transaction.
    pub fn delete_segments_by_ids(&self, ids: &[i64]) -> Result<usize, StorageError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.connection();
        let tx = conn.transaction()?;
        let mut deleted = 0usize;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM recording_segments WHERE id = ?1")?;
            for id in ids {
                deleted += stmt.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }
}
