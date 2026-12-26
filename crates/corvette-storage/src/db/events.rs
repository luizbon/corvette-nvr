//! Custom events pin time intervals, never individual files. An open event's end
//! is its hard deadline until explicitly shortened. No timer or restart repair.
use crate::{RecordingSegment, StorageDb, StorageError};
use corvette_domain::CameraId;
use rusqlite::{OptionalExtension, params};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS custom_events (
    id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    camera TEXT NOT NULL,
    label TEXT NOT NULL,
    start_time INTEGER NOT NULL,
    pre_capture INTEGER NOT NULL,
    end_time INTEGER NOT NULL,
    days INTEGER NOT NULL,
    expires INTEGER GENERATED ALWAYS AS (end_time + days * 86400) STORED
);
CREATE INDEX IF NOT EXISTS events_by_camera ON custom_events(camera, expires);
CREATE INDEX IF NOT EXISTS events_by_expiry ON custom_events(expires);";

#[derive(Debug, serde::Serialize)]
pub struct Event {
    pub id: String,
    pub camera: String,
    pub label: String,
    pub start_time: i64,
    pub pre_capture: u32,
    pub end_time: Option<i64>,
}

pub struct EventWindow {
    duration: u32,
    pre_capture: u32,
    days: u16,
}

impl EventWindow {
    pub fn bounded(duration: Option<u32>, pre_capture: u32, days: u16) -> Option<Self> {
        const DAY: u32 = 86_400;
        let duration = duration.unwrap_or(DAY);
        if !matches!(duration, 1..=DAY) || pre_capture > 60 || days == 0 {
            return None;
        }
        Some(Self {
            duration,
            pre_capture,
            days: days.min(30),
        })
    }
}

pub(super) fn scope(cameras: &[String]) -> Result<String, StorageError> {
    serde_json::to_string(cameras).map_err(|_| StorageError::InvalidConfig("camera list".into()))
}

impl StorageDb {
    /// None when the camera has reached the retained-event quota.
    pub fn create_event(
        &self,
        camera: &CameraId,
        label: &str,
        window: EventWindow,
        now: i64,
    ) -> Result<Option<String>, StorageError> {
        let _exclusive = self
            .retention
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let conn = self.connection();
        let id = conn
            .query_row(
                "INSERT INTO custom_events (camera,label,start_time,pre_capture,end_time,days)
             SELECT ?1,?2,?3,?4,?3+?5,?6
             WHERE (SELECT count(*) FROM custom_events WHERE camera=?1 AND expires>?3) < 4096
             RETURNING id",
                params![
                    camera.as_str(),
                    label,
                    now,
                    window.pre_capture,
                    window.duration,
                    window.days
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id)
    }

    /// Conditional close is atomic and does not disclose IDs outside the grants.
    pub fn end_event(&self, id: &str, cameras: &[String], now: i64) -> Result<bool, StorageError> {
        let conn = self.connection();
        let changed = conn.execute(
            "UPDATE custom_events SET end_time=?3
             WHERE id=?1 AND camera IN (SELECT value FROM json_each(?2))
               AND start_time<=?3 AND end_time>?3",
            params![id, scope(cameras)?, now],
        )?;
        Ok(changed == 1)
    }

    pub fn events(
        &self,
        cameras: &[String],
        limit: u16,
        now: i64,
    ) -> Result<Vec<Event>, StorageError> {
        let conn = self.connection();
        let mut stmt = conn.prepare_cached(
            "SELECT id,camera,label,start_time,pre_capture,
            CASE WHEN end_time<=?3 THEN end_time END FROM custom_events
            WHERE camera IN (SELECT value FROM json_each(?1)) AND expires>?3
            ORDER BY start_time DESC,rowid DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![scope(cameras)?, limit, now], |row| {
            Ok(Event {
                id: row.get(0)?,
                camera: row.get(1)?,
                label: row.get(2)?,
                start_time: row.get(3)?,
                pre_capture: row.get(4)?,
                end_time: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn exclude_event_windows(
        &self,
        camera: &CameraId,
        now: i64,
        segments: &mut Vec<RecordingSegment>,
    ) -> Result<(), StorageError> {
        let windows = self.event_windows(camera, now)?;
        let mut windows = windows.into_iter().peekable();
        // Both lists ascend by start. A segment is half-open; event end is inclusive.
        segments.retain(|segment| {
            while windows
                .next_if(|&(_, end)| end < segment.start_time_s)
                .is_some()
            {}
            windows
                .peek()
                .is_none_or(|&(start, _)| start >= segment.end_time_s)
        });
        Ok(())
    }

    fn event_windows(&self, camera: &CameraId, now: i64) -> Result<Vec<(i64, i64)>, StorageError> {
        let conn = self.connection();
        conn.execute("DELETE FROM custom_events WHERE expires<=?1", [now])?;
        let mut stmt = conn.prepare_cached(
            "SELECT start_time-pre_capture,end_time FROM custom_events WHERE camera=?1 ORDER BY 1",
        )?;
        let rows = stmt.query_map([camera.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
