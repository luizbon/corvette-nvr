//! Per-camera evidence. Never hold a picture, block the decoder on disk, or
//! delay publishing a recording while waiting for a model result.
use std::collections::VecDeque;
use std::sync::{Arc, Weak, mpsc};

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
    observation: Observation,
}

#[derive(Clone, Default)]
pub(crate) struct Reporter(Option<mpsc::SyncSender<Sample>>);

impl Reporter {
    pub(crate) fn subscribe(&mut self, queue_packets: usize) -> Activity {
        // One motion and one model result per sample, plus recorder queue lead.
        let capacity = 2 * (SegmentLimits::default().max_samples + queue_packets);
        let (tx, inbox) = mpsc::sync_channel(capacity);
        self.0 = Some(tx);
        Activity {
            inbox,
            capacity,
            waiting: VecDeque::new(),
            history: VecDeque::new(),
        }
    }

    pub(crate) fn report(
        &self,
        source: Option<&Arc<VideoStream>>,
        pts: i64,
        observation: Observation,
    ) {
        let (Some(reporter), Some(video)) = (&self.0, source) else {
            return;
        };
        let sample = Sample {
            video: Arc::downgrade(video),
            pts,
            observation,
        };
        if reporter.try_send(sample).is_err() {
            tracing::warn!("recording activity queue unavailable");
        }
    }
}

struct Closed {
    span: SampleSpan,
    row: NewRecordingSegment,
    dirty: bool,
}

impl Closed {
    fn matches(&self, sample: &Sample) -> bool {
        self.span.0.ptr_eq(&sample.video) && self.span.1.contains(&sample.pts)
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
}

impl Activity {
    fn collect(&mut self) {
        for sample in self.inbox.try_iter().take(self.capacity) {
            if let Some(closed) = self.history.iter_mut().find(|c| c.matches(&sample)) {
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
        };
        self.waiting.retain(|sample| {
            if closed.matches(sample) {
                closed.apply(sample);
                return false;
            }
            sample.video.strong_count() != 0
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
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::{Observation::*, *};
    use corvette_domain::CameraId;
    use corvette_media::{MediaCodec, StreamDescriptor};

    fn video() -> Arc<VideoStream> {
        Arc::new(VideoStream {
            parameters: None,
            start_unix_us: 0,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: None,
                clock_rate: 90_000,
                extradata: Default::default(),
            },
        })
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

    // @REQ-REC-001 @REQ-REC-002
    #[test]
    fn late_results_enrich_only_the_closed_file_in_the_same_generation() {
        let db = StorageDb::open_in_memory().expect("db");
        let mut tx = Reporter::default();
        let mut activity = tx.subscribe(2);
        let first = video();
        let next = video(); // equal parameters, equal wall times, new source
        for pts in [0, 99, 100] {
            tx.report(Some(&first), pts, Motion);
        }
        tx.report(Some(&next), 10, Boxes(0));
        let a = activity.close((Arc::downgrade(&first), 0..=99), segment("a"));
        let b = activity.close((Arc::downgrade(&first), 100..=140), segment("b"));
        let c = activity.close((Arc::downgrade(&next), 0..=99), segment("c"));
        assert_eq!((a.motion_count, b.motion_count, c.motion_count), (2, 1, 0));
        assert!(!c.has_detection);
        let id = a.camera_id.clone();
        db.insert_segments_batch(&[a, b, c]).expect("publish");
        activity.persist(&db).expect("initial");
        tx.report(Some(&first), 99, Boxes(2));
        tx.report(Some(&first), 0, Boxes(3));
        tx.report(Some(&first), 141, Boxes(99)); // unrecorded gap
        tx.report(Some(&first), 100, Motion);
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
        let mut activity = tx.subscribe(2);
        let video = video();
        let samples = SegmentLimits::default().max_samples + 2;
        for pts in 0..samples as i64 {
            tx.report(Some(&video), pts, Motion);
            tx.report(Some(&video), pts, Boxes(1));
        }
        tx.report(Some(&video), 0, Boxes(99)); // full, must not block or overwrite
        activity.collect();
        assert_eq!(activity.waiting.len(), 2 * samples);
        tx.report(Some(&video), 1, Motion);
        activity.collect();
        let first = activity.close((Arc::downgrade(&video), 0..=0), segment("first"));
        assert_eq!((first.motion_count, first.object_count), (0, 1));
        assert_eq!(activity.waiting.len(), 2 * samples - 1);
        assert_eq!(Arc::strong_count(&video), 1);
    }
}
