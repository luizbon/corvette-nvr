//! Time-addressed lookups for playback. Paths stay on the server.
use corvette_domain::CameraId;
use rusqlite::{OptionalExtension, params};

use crate::{StorageDb, StorageError};

// Longer than any segment: twice the 60-second maximum target, plus rounding.
// It keeps the index scan short however long the archive is.
const LONGEST_S: u32 = 180;

impl StorageDb {
    /// Segments overlapping `[start, end)` in seconds, oldest first. Bounds are
    /// rounded outwards, so neighbours can overlap. Pieces that share both
    /// bounds lie within one second and are listed once.
    pub fn recordings_between(
        &self,
        camera: &CameraId,
        start: u32,
        end: u32,
    ) -> Result<Vec<(i64, i64)>, StorageError> {
        let conn = self.connection();
        let mut query = conn.prepare_cached(
            "SELECT DISTINCT start_time_s, end_time_s FROM recording_segments
             WHERE camera_id = ?1 AND start_time_s >= ?2 AND start_time_s < ?4 AND end_time_s > ?3
             ORDER BY start_time_s, end_time_s LIMIT 7200",
        )?;
        let earliest = start.saturating_sub(LONGEST_S);
        let rows = query.query_map(params![camera.as_str(), earliest, start, end], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Relative path of the segment with exactly these bounds. Of several
    /// pieces within the same second, take the largest.
    pub fn recording_path(
        &self,
        camera: &CameraId,
        start: u32,
        end: u32,
    ) -> Result<Option<String>, StorageError> {
        Ok(self
            .connection()
            .prepare_cached(
                "SELECT relative_path FROM recording_segments
                 WHERE camera_id = ?1 AND start_time_s = ?2 AND end_time_s = ?3
                 ORDER BY segment_size_bytes DESC, id LIMIT 1",
            )?
            .query_row(params![camera.as_str(), start, end], |row| row.get(0))
            .optional()?)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::NewRecordingSegment;

    // @REQ-REC-008
    #[test]
    fn ranges_are_half_open_ordered_and_scoped_to_one_camera() {
        let db = StorageDb::open_in_memory().expect("db");
        let door = CameraId::new("door").expect("camera");
        let yard = CameraId::new("yard").expect("camera");
        let row = |camera: &CameraId, start, end, size| NewRecordingSegment {
            camera_id: camera.clone(),
            relative_path: format!("{camera}/{start}-{end}-{size}"),
            start_time_s: start,
            end_time_s: end,
            motion_count: 0,
            object_count: 0,
            has_alert: false,
            has_detection: false,
            segment_size_bytes: size,
            protected: false,
        };
        db.insert_segments_batch(&[
            row(&door, 1_020, 1_031, 1),
            row(&door, 880, 1_001, 1),
            row(&door, 990, 1_000, 1),
            row(&door, 1_010, 1_021, 1),
            row(&door, 1_040, 1_041, 5),
            row(&door, 1_040, 1_041, 9),
            row(&door, 1_100, 1_110, 1),
            row(&yard, 1_015, 1_025, 1),
        ])
        .expect("rows");
        assert_eq!(
            db.recordings_between(&door, 1_000, 1_100).expect("range"),
            [(880, 1_001), (1_010, 1_021), (1_020, 1_031), (1_040, 1_041)]
        );
        assert!(
            db.recordings_between(&door, 0, 880)
                .expect("before")
                .is_empty()
        );
        assert_eq!(
            db.recordings_between(&door, 0, 881).expect("first").len(),
            1
        );
        let path = |camera, start, end| db.recording_path(camera, start, end).expect("lookup");
        assert_eq!(path(&door, 1_040, 1_041), Some("door/1040-1041-9".into()));
        assert_eq!(path(&door, 1_015, 1_025), None);
        assert_eq!(path(&door, 1_020, 1_021), None);
    }
}
