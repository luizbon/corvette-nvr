//! Per-camera evidence. Never hold a picture, block the decoder on disk, or
//! delay publishing a recording while waiting for a model result.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak, mpsc};

use corvette_media::VideoStream;
use corvette_storage::{
    NewRecordingSegment, SegmentLimits, StorageDb, StorageError, recorder::SampleSpan,
};

const HISTORY: usize = 128;

pub(crate) enum Observation {
    Motion,
    Boxes(usize),
}

struct Sample {
    video: Weak<VideoStream>,
    pts: i64,
    absolute_pts: Option<i64>,
    admission: u64,
    epoch: u64,
    observation: Observation,
}

struct ReporterState {
    admission: u64,
    source: Option<Weak<VideoStream>>,
    epoch: u64,
}

struct ReporterInner {
    tx: mpsc::SyncSender<Sample>,
    state: Mutex<ReporterState>,
    independent: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Reporter(Option<Arc<ReporterInner>>);

impl Reporter {
    pub(crate) fn subscribe(&mut self, queue_packets: usize, independent: bool) -> Activity {
        // One motion and one model result per sample, plus recorder queue lead.
        let capacity = 2 * (SegmentLimits::default().max_samples + queue_packets);
        let (tx, inbox) = mpsc::sync_channel(capacity);
        self.0 = Some(Arc::new(ReporterInner {
            tx,
            state: Mutex::new(ReporterState {
                admission: 0,
                source: None,
                epoch: 0,
            }),
            independent,
        }));
        Activity {
            inbox,
            capacity,
            waiting: VecDeque::new(),
            history: VecDeque::new(),
            independent,
            reporter: self.0.clone(),
            epoch: 0,
            admission: 0,
            recording_source: None,
        }
    }

    pub(crate) fn observe(&self, source: Option<&Arc<VideoStream>>, admission: u64) {
        let Some(inner) = &self.0 else {
            return;
        };
        let source = source.map(Arc::downgrade);
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = state.admission != admission
            || match (&state.source, &source) {
                (None, None) => false,
                (Some(old), Some(new)) => !old.ptr_eq(new),
                _ => true,
            };
        if changed {
            state.admission = admission;
            state.source = source;
            state.epoch = state.epoch.wrapping_add(1);
        }
    }

    pub(crate) fn invalidate(&self) {
        let Some(inner) = &self.0 else {
            return;
        };
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.epoch = state.epoch.wrapping_add(1);
    }

    pub(crate) fn report(
        &self,
        source: Option<&Arc<VideoStream>>,
        pts: i64,
        admission: u64,
        observation: Observation,
    ) {
        let (Some(inner), Some(video)) = (&self.0, source) else {
            return;
        };
        let absolute_pts = (video.start_unix_us > 0)
            .then(|| video.start_unix_us.checked_add(pts))
            .flatten();
        let state = inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let same_source = state
            .source
            .as_ref()
            .is_some_and(|current| current.ptr_eq(&Arc::downgrade(video)));
        // Independent evidence must not let a late worker change the source.
        // Shared sources retain their pointer-based late-result behavior.
        if state.admission != admission || (inner.independent && !same_source) {
            return;
        }
        let sample = Sample {
            video: Arc::downgrade(video),
            pts,
            absolute_pts,
            admission: state.admission,
            epoch: state.epoch,
            observation,
        };
        drop(state);
        if inner.tx.try_send(sample).is_err() {
            tracing::warn!("recording activity queue unavailable");
        }
    }
}

struct Closed {
    span: SampleSpan,
    row: NewRecordingSegment,
    dirty: bool,
    admission: u64,
    epoch: u64,
}

impl Closed {
    fn matches(&self, sample: &Sample, independent: bool) -> bool {
        if self.admission != sample.admission {
            return false;
        }
        if self.span.video.ptr_eq(&sample.video) {
            return self.span.pts.contains(&sample.pts);
        }
        independent
            && self.epoch == sample.epoch
            && self
                .span
                .absolute
                .as_ref()
                .is_some_and(|span| sample.absolute_pts.is_some_and(|pts| span.contains(&pts)))
    }

    fn apply(&mut self, sample: &Sample) {
        match sample.observation {
            Observation::Motion => self.row.motion_count = self.row.motion_count.saturating_add(1),
            Observation::Boxes(count) => {
                let boxes = u32::try_from(count).unwrap_or(u32::MAX);
                self.row.object_count = self.row.object_count.saturating_add(boxes);
                self.row.has_detection = self.row.object_count != 0;
            }
        }
    }
}

pub(crate) struct Activity {
    capacity: usize,
    inbox: mpsc::Receiver<Sample>,
    waiting: VecDeque<Sample>,
    history: VecDeque<Closed>,
    independent: bool,
    reporter: Option<Arc<ReporterInner>>,
    epoch: u64,
    admission: u64,
    recording_source: Option<Weak<VideoStream>>,
}

impl Activity {
    fn sync_epoch(&mut self) {
        let Some(reporter) = &self.reporter else {
            return;
        };
        let epoch = reporter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .epoch;
        if epoch != self.epoch {
            if self.independent {
                self.waiting.clear();
                self.history.clear();
            }
            self.epoch = epoch;
        }
    }

    fn collect(&mut self) {
        self.sync_epoch();
        for sample in self.inbox.try_iter().take(self.capacity) {
            if let Some(closed) = self
                .history
                .iter_mut()
                .find(|c| c.matches(&sample, self.independent))
            {
                closed.apply(&sample);
                closed.dirty = true;
            } else {
                if self.waiting.len() == self.capacity {
                    self.waiting.pop_front();
                }
                self.waiting.push_back(sample);
            }
        }
    }

    pub(super) fn admit(&mut self, admission: u64) {
        if self.admission != admission {
            self.admission = admission;
            self.waiting.clear();
            self.history.clear();
        }
    }

    pub(super) fn invalidate(&mut self) {
        if !self.independent {
            return;
        }
        self.waiting.clear();
        self.history.clear();
        self.recording_source = None;
        while self.inbox.try_recv().is_ok() {}
    }

    /// Call when a packet arrives, after closing the segment it ended.
    pub(super) fn follow(&mut self, video: &Arc<VideoStream>) {
        let video = Arc::downgrade(video);
        if self
            .recording_source
            .as_ref()
            .is_some_and(|old| !old.ptr_eq(&video))
        {
            self.invalidate();
        }
        self.recording_source = Some(video);
    }

    pub(super) fn close(
        &mut self,
        span: SampleSpan,
        row: NewRecordingSegment,
    ) -> NewRecordingSegment {
        self.collect();
        let mut closed = Closed {
            span,
            row,
            dirty: false,
            admission: self.admission,
            epoch: self.epoch,
        };
        self.waiting.retain(|sample| {
            if closed.matches(sample, self.independent) {
                closed.apply(sample);
                return false;
            }
            sample.video.strong_count() != 0 && (!self.independent || sample.epoch == self.epoch)
        });
        let row = closed.row.clone();
        self.history.push_front(closed);
        row
    }

    // Only after the insert transaction. Absolute updates are safe to retry,
    // and cannot resurrect a row deleted by the emergency reaper.
    pub(super) fn persist(&mut self, db: &StorageDb) -> Result<(), StorageError> {
        self.collect();
        for closed in self.history.iter_mut().filter(|c| c.dirty) {
            db.enrich_recording(&closed.row)?;
            closed.dirty = false;
        }
        self.history.truncate(HISTORY);
        Ok(())
    }

    pub(super) fn reset(&mut self) {
        self.waiting.clear();
        self.history.clear();
        self.recording_source = None;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::{Observation::*, *};
    use corvette_domain::CameraId;
    use corvette_media::{MediaCodec, StreamDescriptor};

    fn video() -> Arc<VideoStream> {
        video_at(0)
    }

    fn video_at(start_unix_us: i64) -> Arc<VideoStream> {
        Arc::new(VideoStream {
            parameters: None,
            start_unix_us,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: None,
                clock_rate: 90_000,
                extradata: Default::default(),
            },
        })
    }

    fn span(video: &Arc<VideoStream>, pts: std::ops::RangeInclusive<i64>) -> SampleSpan {
        SampleSpan {
            video: Arc::downgrade(video),
            pts,
            absolute: None,
        }
    }

    fn segment(name: &str) -> NewRecordingSegment {
        NewRecordingSegment {
            camera_id: CameraId::new("door").expect("id"),
            relative_path: format!("door/{name}.mp4"),
            start_time_s: 0,
            end_time_s: 1,
            motion_count: 0,
            object_count: 0,
            has_detection: false,
            has_alert: false,
            protected: false,
            segment_size_bytes: 1,
        }
    }

    fn report(
        tx: &Reporter,
        source: Option<&Arc<VideoStream>>,
        pts: i64,
        admission: u64,
        observation: Observation,
    ) {
        tx.observe(source, admission);
        tx.report(source, pts, admission, observation);
    }

    // @REQ-REC-001 @REQ-REC-002
    #[test]
    fn late_results_enrich_only_the_closed_file_in_the_same_generation() {
        let db = StorageDb::open_in_memory().expect("db");
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, false);
        let first = video();
        let next = video(); // equal parameters, equal wall times, new source
        for pts in [0, 99, 100] {
            report(&tx, Some(&first), pts, 0, Motion);
        }
        report(&tx, Some(&next), 10, 0, Boxes(0));
        let a = activity.close(span(&first, 0..=99), segment("a"));
        let b = activity.close(span(&first, 100..=140), segment("b"));
        let c = activity.close(span(&next, 0..=99), segment("c"));
        assert_eq!((a.motion_count, b.motion_count, c.motion_count), (2, 1, 0));
        assert!(!c.has_detection);
        let id = a.camera_id.clone();
        db.insert_segments_batch(&[a, b, c]).expect("publish");
        activity.persist(&db).expect("initial");
        report(&tx, Some(&first), 99, 0, Boxes(2));
        report(&tx, Some(&first), 0, 0, Boxes(3));
        report(&tx, Some(&first), 141, 0, Boxes(99)); // unrecorded gap
        report(&tx, Some(&first), 100, 0, Motion);
        activity.persist(&db).expect("late");
        activity.persist(&db).expect("idempotent");
        let mut rows = db.list_segments_for_camera(&id).expect("rows");
        rows.sort_by_key(|r| r.id);
        assert_eq!(
            rows.iter()
                .map(|r| (r.motion_count, r.object_count, r.has_detection, r.has_alert))
                .collect::<Vec<_>>(),
            [
                (2, 5, true, false),
                (2, 0, false, false),
                (0, 0, false, false)
            ]
        );
        activity.reset();
        assert!(activity.history.is_empty() && activity.waiting.is_empty());
    }

    // @REQ-REC-002
    #[test]
    fn queue_covers_a_full_segment_plus_lead_and_evicts_oldest_unmatched() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, false);
        let video = video();
        let samples = SegmentLimits::default().max_samples + 2;
        for pts in 0..samples as i64 {
            report(&tx, Some(&video), pts, 0, Motion);
            report(&tx, Some(&video), pts, 0, Boxes(1));
        }
        report(&tx, Some(&video), 0, 0, Boxes(99)); // full, must not block or overwrite
        activity.collect();
        assert_eq!(activity.waiting.len(), 2 * samples);
        report(&tx, Some(&video), 1, 0, Motion);
        activity.collect();
        let first = activity.close(span(&video, 0..=0), segment("first"));
        assert_eq!((first.motion_count, first.object_count), (0, 1));
        assert_eq!(activity.waiting.len(), 2 * samples - 1);
        assert_eq!(Arc::strong_count(&video), 1);
    }

    // @REQ-REC-002
    #[test]
    fn independent_sources_use_checked_absolute_microseconds() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        let detect = video_at(2_000_000);
        // Relative PTS is outside the recording span, but absolute time is inside.
        report(&tx, Some(&detect), 1_500_000, 1, Motion);
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..4_000_000),
            },
            segment("absolute"),
        );
        assert_eq!(row.motion_count, 1);
        // The rotation keyframe is exclusive and belongs to the next segment.
        report(&tx, Some(&detect), 2_000_000, 1, Motion);
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..4_000_000),
            },
            segment("boundary"),
        );
        assert_eq!(row.motion_count, 0);
    }

    // @REQ-REC-002 @REQ-ING-006
    #[test]
    fn independent_sources_reject_stale_admissions_and_replacements() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        let detect = video_at(2_000_000);
        report(&tx, Some(&detect), 100, 0, Motion);
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..4_000_000),
            },
            segment("stale-admission"),
        );
        assert_eq!(row.motion_count, 0);
        activity.admit(2);
        report(&tx, Some(&detect), 100, 2, Motion);
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..4_000_000),
            },
            segment("current"),
        );
        assert_eq!(row.motion_count, 1);
        let replacement = video_at(0);
        report(&tx, Some(&replacement), 100, 2, Boxes(2));
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..4_000_000),
            },
            segment("replacement"),
        );
        assert_eq!((row.motion_count, row.object_count), (0, 0));
    }

    // @REQ-REC-002
    #[test]
    fn independent_gaps_and_quiet_neighbours_do_not_cross_segments() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        let detect = video_at(2_000_000);
        report(&tx, Some(&detect), 500_000, 1, Motion);
        let first = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..2_000_000),
            },
            segment("first"),
        );
        assert_eq!(first.motion_count, 0);
        let second = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 1_000_000..=2_000_000,
                absolute: Some(2_000_000..3_000_000),
            },
            segment("second"),
        );
        assert_eq!(second.motion_count, 1);
        activity.reset();
        report(&tx, Some(&detect), 3_000_000, 1, Motion);
        let gap = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..2_000_000),
            },
            segment("gap"),
        );
        assert_eq!(gap.motion_count, 0);
    }

    // @REQ-REC-002
    #[test]
    fn independent_delayed_writes_enrich_without_resurrecting_rows() {
        let db = StorageDb::open_in_memory().expect("db");
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        let detect = video_at(2_000_000);
        report(&tx, Some(&detect), 500_000, 1, Boxes(2));
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..3_000_000),
            },
            segment("delayed"),
        );
        let id = row.camera_id.clone();
        db.insert_segments_batch(&[row]).expect("insert");
        activity.persist(&db).expect("initial");
        report(&tx, Some(&detect), 500_000, 1, Motion);
        activity.persist(&db).expect("late");
        let rows = db.list_segments_for_camera(&id).expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].motion_count, rows[0].object_count), (1, 2));
        let row_id = rows[0].id;
        db.delete_segments_by_ids(&[row_id]).expect("expire");
        report(&tx, Some(&detect), 500_000, 1, Motion);
        activity.persist(&db).expect("expired update");
        assert!(db.list_segments_for_camera(&id).expect("rows").is_empty());
    }

    // @REQ-REC-002 @REQ-ING-006
    #[test]
    fn independent_recording_replacement_drops_pending_evidence() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let first = video_at(1_000_000);
        let second = video_at(2_000_000);
        let detect = video_at(3_000_000);
        activity.close(
            SampleSpan {
                video: Arc::downgrade(&first),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..2_000_000),
            },
            segment("old-recording"),
        );
        report(&tx, Some(&detect), 100, 1, Motion);
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&second),
                pts: 0..=1_000_000,
                absolute: Some(2_000_000..3_000_000),
            },
            segment("new-recording"),
        );
        assert_eq!(row.motion_count, 0);
    }

    // @REQ-REC-002 @REQ-ING-006
    #[test]
    fn independent_missing_or_overflowing_clocks_never_match() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        for detect in [video_at(0), video_at(i64::MAX)] {
            report(&tx, Some(&detect), 1, 1, Motion);
            let row = activity.close(
                SampleSpan {
                    video: Arc::downgrade(&record),
                    pts: 0..=1_000_000,
                    absolute: Some(1_000_000..2_000_000),
                },
                segment("unknown-clock"),
            );
            assert_eq!(row.motion_count, 0);
        }
    }

    // @REQ-REC-002 @REQ-ING-006
    #[test]
    fn independent_discontinuity_and_recording_loss_drop_pending_evidence() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        let detect = video_at(2_000_000);
        report(&tx, Some(&detect), 500_000, 1, Motion);
        activity.collect();
        tx.invalidate();
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..3_000_000),
            },
            segment("detect-loss"),
        );
        assert_eq!(row.motion_count, 0);
        report(&tx, Some(&detect), 500_000, 1, Motion);
        activity.collect();
        activity.invalidate();
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..3_000_000),
            },
            segment("recording-loss"),
        );
        assert_eq!(row.motion_count, 0);
    }

    // @REQ-REC-002 @REQ-ING-006
    #[test]
    fn late_report_cannot_replace_the_current_source_or_discard_evidence() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let old = video_at(1_000_000);
        let current = video_at(2_000_000);
        tx.observe(Some(&old), 1);
        tx.observe(Some(&current), 1);
        tx.report(Some(&old), 500_000, 1, Motion);
        tx.report(Some(&current), 500_000, 1, Boxes(1));
        tx.report(Some(&old), 500_000, 1, Motion);
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&old),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..4_000_000),
            },
            segment("late-source"),
        );
        assert_eq!((row.motion_count, row.object_count), (0, 1));
    }

    // @REQ-REC-002
    #[test]
    fn shared_source_keeps_pointer_matching_after_an_epoch_invalidation() {
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, false);
        let video = video_at(1_000_000);
        report(&tx, Some(&video), 100, 0, Motion);
        activity.collect();
        tx.invalidate();
        let row = activity.close(span(&video, 0..=1_000_000), segment("shared"));
        assert_eq!(row.motion_count, 1);
    }

    // @REQ-REC-002
    #[test]
    fn enrichment_preserves_protection_and_alert_decisions() {
        let db = StorageDb::open_in_memory().expect("db");
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2, true);
        activity.admit(1);
        let record = video_at(1_000_000);
        let detect = video_at(2_000_000);
        let mut protected = segment("protected");
        protected.protected = true;
        protected.has_alert = true;
        report(&tx, Some(&detect), 500_000, 1, Boxes(1));
        let row = activity.close(
            SampleSpan {
                video: Arc::downgrade(&record),
                pts: 0..=1_000_000,
                absolute: Some(1_000_000..3_000_000),
            },
            protected,
        );
        let id = row.camera_id.clone();
        db.insert_segments_batch(&[row]).expect("insert");
        activity.persist(&db).expect("enrich");
        let rows = db.list_segments_for_camera(&id).expect("rows");
        assert!(rows[0].protected && rows[0].has_alert && rows[0].has_detection);
    }
}
