//! One row per clean image. The row is committed before the file appears and
//! removed after it is gone, so a crash can never leave an unindexed image.
//! Readers must tolerate a row without a file.
use super::events::scope;
use crate::{
    RetentionConfig, StorageDb, StorageError,
    retention::SECONDS_PER_DAY,
    segment_file::camera_dir,
    snapshot::{BestSnapshot, FrameInfo, file_name},
};
use corvette_domain::{BoundingBox, CameraId};
use rusqlite::{OptionalExtension, params};
use std::{fs, io, path::Path};

/// Retained images per camera, independent of age.
const MAX_IMAGES: i64 = 2048;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS object_snapshots (
    camera TEXT NOT NULL,
    object_id TEXT NOT NULL,
    time_us INTEGER NOT NULL,
    score REAL NOT NULL,
    x0 REAL NOT NULL, y0 REAL NOT NULL, x1 REAL NOT NULL, y1 REAL NOT NULL,
    PRIMARY KEY(camera, object_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS snapshots_by_time ON object_snapshots(camera, time_us);";

impl StorageDb {
    /// Blocking encode and publication, once per object. Never call it from
    /// ingest. The database lock is not held while encoding.
    pub fn publish_snapshot(
        &self,
        root: &Path,
        best: &BestSnapshot,
    ) -> Result<Option<FrameInfo>, StorageError> {
        let Some(info) = best.info() else {
            return Ok(None);
        };
        let [x0, y0, x1, y1] = info.bbox.edges();
        self.connection()
            .prepare_cached("INSERT INTO object_snapshots VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?
            .execute(params![
                best.camera().as_str(),
                best.object().as_str(),
                info.time_us,
                info.score,
                x0,
                y0,
                x1,
                y1
            ])?;
        let published = best.publish(root);
        if published.is_err() {
            self.forget_snapshot(best.camera(), best.object().as_str())?;
        }
        published
    }

    /// Metadata of one object's image.
    pub fn snapshot(
        &self,
        camera: &CameraId,
        object: &CameraId,
    ) -> Result<Option<FrameInfo>, StorageError> {
        let found = self.find_snapshot(object, &[camera.to_string()])?;
        Ok(found.map(|(_, info)| info))
    }

    /// Resolve an opaque object ID within the granted cameras only. An image
    /// elsewhere is indistinguishable from an unknown one.
    pub fn find_snapshot(
        &self,
        object: &CameraId,
        cameras: &[String],
    ) -> Result<Option<(CameraId, FrameInfo)>, StorageError> {
        let row = self
            .connection()
            .prepare_cached(
                "SELECT camera,time_us,score,x0,y0,x1,y1 FROM object_snapshots
                 WHERE object_id=?1 AND camera IN (SELECT value FROM json_each(?2))",
            )?
            .query_row([object.as_str(), &scope(cameras)?], |row| {
                let edges = [row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?];
                Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?, edges))
            })
            .optional()?;
        row.map(|(camera, time_us, score, edges)| {
            let invalid = || StorageError::InvalidConfig("stored snapshot".into());
            let info = FrameInfo {
                time_us,
                score,
                bbox: BoundingBox::checked(edges).map_err(|_| invalid())?,
            };
            Ok((CameraId::new(&camera).map_err(|_| invalid())?, info))
        })
        .transpose()
    }

    /// Remove this camera's expired images and the oldest beyond its quota.
    pub fn reap_snapshots(
        &self,
        root: &Path,
        camera: &CameraId,
        policy: &RetentionConfig,
        now_unix_s: i64,
    ) -> Result<usize, StorageError> {
        self.reap_beyond(root, camera, policy, now_unix_s, MAX_IMAGES)
    }

    fn reap_beyond(
        &self,
        root: &Path,
        camera: &CameraId,
        policy: &RetentionConfig,
        now_unix_s: i64,
        keep: i64,
    ) -> Result<usize, StorageError> {
        let age = i64::from(policy.snapshot_days()) * SECONDS_PER_DAY;
        let cutoff_us = now_unix_s.saturating_sub(age).saturating_mul(1_000_000);
        let expired = self
            .connection()
            .prepare_cached(
                "SELECT object_id FROM (
                    SELECT object_id, time_us,
                        row_number() OVER (ORDER BY time_us DESC, object_id) AS place
                    FROM object_snapshots WHERE camera=?1
                 ) WHERE time_us<?2 OR place>?3",
            )?
            .query_map(params![camera.as_str(), cutoff_us, keep], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if expired.is_empty() {
            return Ok(0);
        }
        let dir = camera_dir(root, camera)?;
        for object in &expired {
            let id = CameraId::new(object)
                .map_err(|_| StorageError::InvalidConfig("stored snapshot".into()))?;
            match fs::remove_file(dir.join(file_name(camera, &id))) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => self.forget_snapshot(camera, object)?,
            }
        }
        Ok(expired.len())
    }

    fn forget_snapshot(&self, camera: &CameraId, object: &str) -> Result<(), StorageError> {
        self.connection().execute(
            "DELETE FROM object_snapshots WHERE camera=?1 AND object_id=?2",
            [camera.as_str(), object],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    const DAY_US: i64 = 86_400_000_000;

    fn id(value: &str) -> CameraId {
        CameraId::new(value).expect("id")
    }

    fn best(camera: &str, object: &str, time_us: i64) -> BestSnapshot {
        let mut best = BestSnapshot::new(id(camera), id(object), 100).expect("policy");
        let info = FrameInfo {
            time_us,
            score: 0.75,
            bbox: BoundingBox::new(0.1, 0.2, 0.7, 0.9).expect("box"),
        };
        best.consider(info, (1, 1), [1, 2, 3].into())
            .expect("frame");
        best
    }

    fn policy(continuous_days: u16, detections_days: u16) -> RetentionConfig {
        RetentionConfig {
            continuous_days,
            motion_days: 90,
            detections_days,
            alerts_days: 90,
            emergency_free_min_bytes: 0,
            emergency_high_water_bytes: 0,
        }
    }

    fn images(root: &Path, camera: &str) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(root.join(camera))
            .expect("camera")
            .map(|e| e.expect("entry").file_name().into_string().expect("name"))
            .collect();
        names.sort();
        names
    }

    // @REQ-REC-004
    #[test]
    fn index_and_image_are_published_once_or_not_at_all() {
        let dir = tempfile::tempdir().expect("root");
        let root = dir.path();
        let db = StorageDb::open_in_memory().expect("db");
        let empty = BestSnapshot::new(id("door"), id("a"), 100).expect("policy");
        assert_eq!(db.publish_snapshot(root, &empty).expect("empty"), None);
        assert_eq!(db.snapshot(&id("door"), &id("a")).expect("index"), None);

        let first = best("door", "a", 5);
        let info = first.info();
        assert!(info.is_some());
        assert_eq!(db.publish_snapshot(root, &first).expect("publish"), info);
        assert_eq!(db.snapshot(&id("door"), &id("a")).expect("index"), info);
        assert_eq!(db.snapshot(&id("yard"), &id("a")).expect("index"), None);
        // A repeated object must not disturb the indexed original.
        assert!(db.publish_snapshot(root, &best("door", "a", 9)).is_err());
        assert_eq!(db.snapshot(&id("door"), &id("a")).expect("index"), info);
        assert_eq!(images(root, "door"), ["door-a-clean.webp"]);

        // A failed file publication leaves no row behind.
        fs::write(root.join("door/door-b-clean.webp"), b"old").expect("conflict");
        assert!(db.publish_snapshot(root, &best("door", "b", 5)).is_err());
        assert_eq!(db.snapshot(&id("door"), &id("b")).expect("index"), None);
    }

    // @REQ-REC-004 @REQ-SEC-006
    #[test]
    fn lookup_never_leaves_the_granted_cameras() {
        let dir = tempfile::tempdir().expect("root");
        let db = StorageDb::open_in_memory().expect("db");
        let image = best("door", "a", 5);
        db.publish_snapshot(dir.path(), &image).expect("publish");
        let find = |object: &str, cameras: &[&str]| {
            let cameras: Vec<_> = cameras.iter().map(ToString::to_string).collect();
            db.find_snapshot(&id(object), &cameras).expect("lookup")
        };
        let found = Some((id("door"), image.info().expect("frame")));
        assert_eq!(find("a", &["yard", "door"]), found);
        assert_eq!(find("a", &["yard"]), None);
        assert_eq!(find("a", &[]), None);
        assert_eq!(find("b", &["door"]), None);
    }

    // @REQ-REC-004 @REQ-REC-002
    #[test]
    fn age_and_quota_remove_images_of_one_camera_only() {
        let dir = tempfile::tempdir().expect("root");
        let root = dir.path();
        let db = StorageDb::open_in_memory().expect("db");
        for (camera, object, time) in [
            ("door", "a", 0),
            ("door", "b", DAY_US),
            ("door", "c", DAY_US),
            ("door", "d", 2 * DAY_US),
            ("yard", "a", 0),
        ] {
            db.publish_snapshot(root, &best(camera, object, time))
                .expect("publish");
        }
        let door = id("door");
        let reap = |days: (u16, u16), now, keep| {
            db.reap_beyond(root, &door, &policy(days.0, days.1), now, keep)
        };
        // Exactly at the limit survives; the longer of both tiers applies.
        assert_eq!(reap((0, 2), 2 * 86_400, 4).expect("limit"), 0);
        assert_eq!(reap((2, 0), 2 * 86_400, 4).expect("limit"), 0);
        // An image already removed by hand must not block its row.
        fs::remove_file(root.join("door/door-a-clean.webp")).expect("remove");
        assert_eq!(reap((1, 2), 2 * 86_400 + 1, 4).expect("expired"), 1);
        assert_eq!(db.snapshot(&door, &id("a")).expect("index"), None);
        assert_eq!(reap((0, 9), 0, 2).expect("quota"), 1);
        assert_eq!(
            images(root, "door"),
            ["door-b-clean.webp", "door-d-clean.webp"]
        );
        assert_eq!(db.snapshot(&door, &id("c")).expect("index"), None);
        assert_eq!(images(root, "yard"), ["yard-a-clean.webp"]);
        // The public entry point applies age with the full quota.
        let now = 4 * 86_400;
        assert_eq!(
            db.reap_snapshots(root, &door, &policy(0, 2), now)
                .expect("public"),
            1
        );
        assert_eq!(images(root, "door"), ["door-d-clean.webp"]);
        // Keep the row when its file cannot be removed.
        fs::remove_file(root.join("door/door-d-clean.webp")).expect("remove");
        fs::create_dir(root.join("door/door-d-clean.webp")).expect("obstacle");
        assert!(reap((0, 0), 9 * 86_400, 4).is_err());
        assert!(db.snapshot(&door, &id("d")).expect("index").is_some());
    }
}
