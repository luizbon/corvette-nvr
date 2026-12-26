//! One projection per camera and tracker generation. Advance only via `tick`;
//! crop planning still borrows the original tracker between samples.
use crate::{Detection, MAX_DETECTIONS, Track, Tracker, valid_class_name};
use corvette_domain::{BoundingBox, CameraId, DomainEvent, Transition};
use std::collections::BTreeMap;

#[derive(Clone)]
pub struct Lifecycle {
    camera: CameraId,
    generation: u128,
    start_us: i64,
    objects: BTreeMap<u64, Object>,
}

#[derive(Clone)]
struct Object {
    id: CameraId,
    label: String,
    score: f32,
    sub_label: Option<String>,
}

impl Object {
    fn confirmed(generation: u128, track: &Track, rows: &[Detection<'_>]) -> Option<Self> {
        let label = rows
            .iter()
            .take(MAX_DETECTIONS)
            .find(|d| d.class_id == track.class_id())?
            .label;
        if !valid_class_name(label) {
            return None;
        }
        let id = CameraId::new(&format!("{:032x}-{:x}", generation, track.id())).ok()?;
        Some(Self {
            id,
            label: label.into(),
            score: track.score(),
            sub_label: None,
        })
    }

    fn event(&self, camera: &CameraId, time_us: i64, transition: Transition) -> DomainEvent {
        DomainEvent {
            camera: camera.clone(),
            id: self.id.clone(),
            label: self.label.clone(),
            score: self.score,
            time_us,
            transition,
        }
    }
}

impl Lifecycle {
    pub fn new(camera: CameraId, start_us: i64) -> Result<Self, getrandom::Error> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)?;
        Ok(Self {
            camera,
            generation: u128::from_le_bytes(nonce),
            start_us,
            objects: BTreeMap::new(),
        })
    }

    /// Rows come from one resolved class table, as for `Tracker::tick_at`.
    /// Retire old identities before processing replacements in the same frame.
    pub fn tick(
        &mut self,
        tracker: &mut Tracker,
        pts_us: i64,
        rows: &[Detection<'_>],
    ) -> Vec<DomainEvent> {
        let mut events = Vec::new();
        let time = self.start_us.saturating_add(pts_us);
        for track in tracker.tick_at(pts_us, rows) {
            if let Some(obj) = self.objects.remove(&track.id()) {
                events.push(obj.event(&self.camera, time, Transition::Gone));
            }
        }
        for track in tracker.active().iter().filter(|t| t.confirmed()) {
            self.observe(tracker, track, rows, time, &mut events);
        }
        events
    }

    fn observe(
        &mut self,
        tracker: &Tracker,
        track: &Track,
        rows: &[Detection<'_>],
        time: i64,
        events: &mut Vec<DomainEvent>,
    ) {
        use std::collections::btree_map::Entry;
        let obj = match self.objects.entry(track.id()) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(slot) => {
                let Some(obj) = Object::confirmed(self.generation, track, rows) else {
                    return;
                };
                events.push(obj.event(&self.camera, time, Transition::Visible));
                slot.insert(obj)
            }
        };
        obj.score = track.score();
        for (name, visit) in tracker.visits(track) {
            if visit.entered {
                events.push(obj.event(
                    &self.camera,
                    time,
                    Transition::EnteredZone { zone: name.into() },
                ));
            }
        }
        if track.became_stationary() {
            events.push(obj.event(&self.camera, time, Transition::Stationary));
        }
    }

    /// Late enrichment must reference the opaque ID, not a reusable tracker slot.
    pub fn attribute(
        &mut self,
        id: &CameraId,
        time_us: i64,
        sub_label: &str,
    ) -> Option<DomainEvent> {
        let obj = self.objects.values_mut().find(|o| &o.id == id)?;
        if !valid_class_name(sub_label) || obj.sub_label.as_deref() == Some(sub_label) {
            return None;
        }
        obj.sub_label = Some(sub_label.into());
        Some(obj.event(
            &self.camera,
            time_us,
            Transition::Attribute {
                sub_label: sub_label.into(),
            },
        ))
    }

    /// Confirmed objects measured in the latest sample, with that sample's
    /// confidence. Never pairs a predicted position with the current picture.
    pub fn sightings<'a>(
        &'a self,
        tracker: &'a Tracker,
    ) -> impl Iterator<Item = (&'a CameraId, f32, BoundingBox)> {
        tracker.active().iter().filter_map(|track| {
            let object = self.objects.get(&track.id())?;
            Some((&object.id, track.observed()?, track.bbox()))
        })
    }

    /// The stream clock used by every event from this lifecycle.
    pub fn start_us(&self) -> i64 {
        self.start_us
    }

    /// Close remaining confirmed objects on a stream discontinuity.
    pub fn finish(self, time_us: i64) -> Vec<DomainEvent> {
        self.objects
            .into_values()
            .map(|o| o.event(&self.camera, time_us, Transition::Gone))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::Filter;

    // @REQ-REC-004 @REQ-TRK-004
    #[test]
    fn sightings_exclude_tentative_and_merely_predicted_objects() {
        let filter = Filter::new(0.0..=1., 0.0..=f32::MAX, 0.5).expect("filter");
        let mut tracker = Tracker::new(4, 2, filter).expect("tracker");
        let camera = CameraId::new("door").expect("camera");
        let mut life = Lifecycle::new(camera, 0).expect("lifecycle");
        let row = |confidence| Detection {
            bbox: BoundingBox::new(0.1, 0.1, 0.5, 0.5).expect("box"),
            class_id: 5,
            label: "person",
            confidence,
        };
        let seen = |life: &Lifecycle, tracker: &Tracker| -> Vec<_> {
            life.sightings(tracker)
                .map(|(id, score, bbox)| (id.clone(), score, bbox))
                .collect()
        };
        life.tick(&mut tracker, 0, &[row(0.3)]);
        assert!(seen(&life, &tracker).is_empty(), "tentative");
        let visible = life.tick(&mut tracker, 1, &[row(0.9)]);
        life.tick(&mut tracker, 2, &[row(0.8)]);
        // The sample's own confidence, not the rolling median.
        let expected = (visible[0].id.clone(), 0.8, row(0.8).bbox);
        assert_eq!(seen(&life, &tracker), [expected]);
        life.tick(&mut tracker, 3, &[]);
        assert_eq!(tracker.active().len(), 1);
        assert!(seen(&life, &tracker).is_empty(), "predicted only");
        life.tick(&mut tracker, 4, &[row(0.6)]);
        assert_eq!(seen(&life, &tracker)[0].1, 0.6);
    }
}
