//! Time-addressed lookups for playback. Paths stay on the server.
use corvette_domain::CameraId;
use rusqlite::{OptionalExtension, params};

use crate::{
    StorageDb, StorageError,
    segment_file::{LONGEST_CHAIN_S, continues},
};

// Longer than any segment: twice the 60-second maximum target, plus rounding.
// It keeps the index scan short however long the archive is.
const LONGEST_S: u32 = 180;

/// One listed segment, in Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listed {
    pub start: i64,
    pub end: i64,
    /// Starts without a keyframe, so it needs the segments before it.
    pub continues: bool,
}

impl StorageDb {
    /// Segments overlapping `[start, end)` in seconds, oldest first. If the
    /// first one continues earlier footage, the segments it needs come before
    /// it. Bounds are rounded outwards, so neighbours can overlap. Pieces that
    /// share both bounds lie within one second and are listed once.
    pub fn recordings_between(
        &self,
        camera: &CameraId,
        start: u32,
        end: u32,
    ) -> Result<Vec<Listed>, StorageError> {
        let earliest = i64::from(start.saturating_sub(LONGEST_S));
        let mut rows = self.listed(camera, earliest, start.into(), end.into())?;
        if let Some(first) = rows.first().copied().filter(|row| row.continues)
            && let Some(head) = self.keyframe_before(camera, first.start)?
        {
            let mut chain = self.listed(camera, head, head, first.start)?;
            chain.append(&mut rows);
            rows = chain;
        }
        Ok(rows)
    }

    fn listed(
        &self,
        camera: &CameraId,
        earliest: i64,
        start: i64,
        end: i64,
    ) -> Result<Vec<Listed>, StorageError> {
        let conn = self.connection();
        // With max(), SQLite takes the path from the piece that is served.
        let mut query = conn.prepare_cached(
            "SELECT start_time_s, end_time_s, relative_path, max(segment_size_bytes)
             FROM recording_segments
             WHERE camera_id = ?1 AND start_time_s >= ?2 AND start_time_s < ?4 AND end_time_s > ?3
             GROUP BY start_time_s, end_time_s
             ORDER BY start_time_s, end_time_s LIMIT 7200",
        )?;
        let rows = query.query_map(params![camera.as_str(), earliest, start, end], |row| {
            Ok(Listed {
                start: row.get(0)?,
                end: row.get(1)?,
                continues: continues(&row.get::<_, String>(2)?),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn keyframe_before(&self, camera: &CameraId, start: i64) -> Result<Option<i64>, StorageError> {
        let conn = self.connection();
        let mut query = conn.prepare_cached(
            "SELECT start_time_s, relative_path FROM recording_segments
             WHERE camera_id = ?1 AND start_time_s < ?2 AND start_time_s >= ?3
             ORDER BY start_time_s DESC, end_time_s DESC",
        )?;
        let mut rows = query.query(params![camera.as_str(), start, start - LONGEST_CHAIN_S])?;
        while let Some(row) = rows.next()? {
            if !continues(&row.get::<_, String>(1)?) {
                return Ok(Some(row.get(0)?));
            }
        }
        Ok(None)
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
        let listed = db.recordings_between(&door, 1_000, 1_100).expect("range");
        assert!(listed.iter().all(|row| !row.continues));
        assert_eq!(
            listed.iter().map(|r| (r.start, r.end)).collect::<Vec<_>>(),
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

    // @REQ-REC-008 @REQ-REC-001
    #[test]
    fn a_range_starting_inside_a_long_gop_lists_back_to_its_keyframe() {
        let db = StorageDb::open_in_memory().expect("db");
        let door = CameraId::new("door").expect("camera");
        let yard = CameraId::new("yard").expect("camera");
        let row = |camera: &CameraId, kind, start: i64, end| NewRecordingSegment {
            camera_id: camera.clone(),
            relative_path: format!("{camera}/{kind}_{start}_{end}_1_0123456789ABCDEF.mp4"),
            start_time_s: start,
            end_time_s: end,
            motion_count: 0,
            object_count: 0,
            has_alert: false,
            has_detection: false,
            segment_size_bytes: 1,
            protected: false,
        };
        let starts = |start, end| {
            db.recordings_between(&door, start, end)
                .expect("range")
                .iter()
                .map(|row| (row.start, row.continues))
                .collect::<Vec<_>>()
        };
        db.insert_segments_batch(&[
            row(&door, "cv1", 10_000, 10_020),
            row(&door, "cv1", 10_020, 10_040),
            row(&door, "cv1c", 10_040, 10_060),
            row(&door, "cv1c", 10_060, 10_080),
            row(&yard, "cv1", 10_050, 10_060),
            row(&door, "cv1c", 13_620, 13_640),
            row(&door, "cv1c", 13_621, 13_641),
        ])
        .expect("rows");
        let chain = [(10_020, false), (10_040, true), (10_060, true)];
        assert_eq!(starts(10_070, 10_090), chain);
        assert_eq!(starts(10_050, 10_090), chain);
        assert_eq!(starts(10_030, 10_050), chain[..2]);
        // An hour back is the limit, inclusive.
        assert_eq!(starts(13_639, 13_640)[0], (10_020, false));
        assert_eq!(starts(13_640, 13_641), [(13_621, true)]);
    }
}
