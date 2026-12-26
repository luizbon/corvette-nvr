//! Per-camera tracking in normalised full-frame coordinates.
use super::{
    Stationary, Zones,
    stationary::StationaryClassifier,
    zones::{Visit, Visits},
};
use corvette_domain::BoundingBox;
use std::{collections::BTreeMap, ops::RangeInclusive};

/// Detector output. Undo crop padding and apply masks before tracking.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Detection<'a> {
    pub bbox: BoundingBox,
    pub class_id: usize,
    pub label: &'a str,
    pub confidence: f32,
}

/// Inclusive geometry bounds and promotion floor. A low score is still
/// evidence for the rolling median, but cannot promote a track on its own.
#[derive(Clone)]
pub struct Filter {
    area: RangeInclusive<f32>,
    ratio: RangeInclusive<f32>,
    min_score: f32,
}

impl Filter {
    pub fn new(
        area: RangeInclusive<f32>,
        ratio: RangeInclusive<f32>,
        min_score: f32,
    ) -> Result<Self, &'static str> {
        if !valid(&area, 1.) || !valid(&ratio, f32::MAX) || !(0.0..=1.).contains(&min_score) {
            return Err("invalid object filter");
        }
        Ok(Self {
            area,
            ratio,
            min_score,
        })
    }
    fn accepts(&self, d: Detection<'_>) -> bool {
        (0.0..=1.).contains(&d.confidence)
            && self.area.contains(&d.bbox.area())
            && self.ratio.contains(&d.bbox.aspect_ratio())
    }
}
fn valid(range: &RangeInclusive<f32>, max: f32) -> bool {
    !range.is_empty() && *range.start() >= 0. && *range.end() <= max
}

// Steady-state constant-velocity Kalman filter (alpha=3/4, beta=1/2)
// at unit sample intervals. Predict through misses, record observations only.
#[derive(Default)]
struct Axis {
    position: f32,
    velocity: f32,
}
impl Axis {
    fn predict(&mut self) {
        self.position += self.velocity;
    }
    fn correct(&mut self, value: f32) -> f32 {
        let residual = value - self.position;
        self.velocity += 0.5 * residual;
        self.position = (self.position + 0.75 * residual).clamp(0., 1.);
        self.position
    }
}

type Point = (f32, f32);
const HISTORY: usize = 32;

pub struct Track {
    id: u64,
    class_id: usize,
    bbox: BoundingBox,
    missed: u16,
    fresh: bool,
    x: Axis,
    y: Axis,
    path: [Point; HISTORY],
    length: usize,
    scores: [f32; 5],
    score: f32,
    confirmed: bool,
    visits: Visits,
    still: StationaryClassifier,
}
impl Track {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn class_id(&self) -> usize {
        self.class_id
    }
    pub fn bbox(&self) -> BoundingBox {
        self.bbox
    }
    pub fn score(&self) -> f32 {
        self.score
    }
    /// Confidence measured in the latest sample. None when only predicted or parked.
    pub fn observed(&self) -> Option<f32> {
        self.fresh.then_some(self.scores[0])
    }
    pub fn confirmed(&self) -> bool {
        self.confirmed
    }
    /// Last 32 measured (smoothed) bottom centres, oldest first.
    pub fn path(&self) -> impl Iterator<Item = Point> + '_ {
        self.path.iter().take(self.length).copied()
    }

    pub fn stationary(&self) -> bool {
        self.still.parked
    }
    pub fn became_stationary(&self) -> bool {
        self.still.entered
    }
    fn classify(&mut self, d: Detection<'_>, policy: &Policy, pts: Option<i64>) {
        if self.confirmed {
            let pending = self.visits.observe(&policy.zones, d, pts);
            if let Some(config) = policy.stationary {
                self.still.observe(d.bbox, config, pending);
                // Do not extrapolate detector jitter across a long sleep.
                if self.stationary() {
                    self.x.velocity = 0.;
                    self.y.velocity = 0.;
                }
            }
        }
    }
    fn expired(&mut self, policy: &Policy) -> bool {
        if self.missed == 0 {
            return false;
        }
        if self.still.skip != 0 {
            self.missed = 0;
            self.visits.skip(&policy.zones);
        } else {
            self.visits = Visits::default();
        }
        self.still.absent() || self.missed > policy.max_disappeared
    }

    fn start(id: u64, d: Detection<'_>, floor: f32) -> Self {
        let (x, y) = d.bbox.bottom_centre();
        let mut t = Self {
            id,
            class_id: d.class_id,
            bbox: d.bbox,
            missed: 0,
            fresh: true,
            x: Axis {
                position: x,
                ..Axis::default()
            },
            y: Axis {
                position: y,
                ..Axis::default()
            },
            path: [(0., 0.); HISTORY],
            length: 0,
            scores: [0.; 5],
            score: 0.,
            confirmed: false,
            visits: Visits::default(),
            still: StationaryClassifier::default(),
        };
        t.observe(d, floor);
        t
    }
    fn observe(&mut self, d: Detection<'_>, floor: f32) {
        self.missed = 0;
        self.fresh = true;
        self.bbox = d.bbox;
        let (x, y) = d.bbox.bottom_centre();
        if self.length == HISTORY {
            self.path.rotate_left(1);
        } else {
            self.length += 1;
        }
        self.path[self.length - 1] = (self.x.correct(x), self.y.correct(y));
        self.scores.rotate_right(1);
        self.scores[0] = d.confidence;
        self.score = median(self.scores, self.length.min(self.scores.len()));
        self.confirmed |= d.confidence >= floor && self.score >= floor;
    }
    // Gate on prediction error in object widths/heights. Prefer overlap
    // with the last measurement for similarly plausible candidates.
    fn cost(&self, d: Detection<'_>) -> Option<f32> {
        if self.class_id != d.class_id {
            return None;
        }
        let (x, y) = d.bbox.bottom_centre();
        let dx = (x - self.x.position) / self.bbox.width();
        let dy = (y - self.y.position) / self.bbox.height();
        let distance = dx * dx + dy * dy;
        (distance <= 2.25).then(|| distance - 0.125 * self.bbox.iou(&d.bbox))
    }
}
fn median(mut scores: [f32; 5], n: usize) -> f32 {
    scores[..n].sort_unstable_by(f32::total_cmp);
    f32::midpoint(scores[(n - 1) / 2], scores[n / 2])
}

/// Post-NMS row bound, shared with the decoder and crop planner.
pub const MAX_DETECTIONS: usize = 256;
struct Policy {
    zones: Zones,
    stationary: Option<Stationary>,
    max_disappeared: u16,
}

/// Immutable construction policy for one camera and stream generation.
/// Each build starts with no active tracks or departed tracks.
#[derive(Clone)]
pub struct TrackerPolicy {
    max_active_tracks: usize,
    max_disappeared: u8,
    default_filter: Filter,
    filters: BTreeMap<String, Filter>,
    zones: Zones,
    stationary: Option<Stationary>,
}
impl TrackerPolicy {
    pub fn new(
        max_active_tracks: usize,
        max_disappeared: u8,
        default_filter: Filter,
        filters: BTreeMap<String, Filter>,
        zones: Zones,
        stationary: Option<Stationary>,
    ) -> Result<Self, &'static str> {
        if !matches!(max_active_tracks, 1..=MAX_DETECTIONS) {
            return Err("expected 1..=256 tracks");
        }
        Ok(Self {
            max_active_tracks,
            max_disappeared,
            default_filter,
            filters,
            zones,
            stationary,
        })
    }
    pub fn build(&self) -> Tracker {
        Tracker {
            max_active_tracks: self.max_active_tracks,
            policy: Policy {
                zones: self.zones.clone(),
                stationary: self.stationary,
                max_disappeared: self.max_disappeared.into(),
            },
            default_filter: self.default_filter.clone(),
            filters: self.filters.clone(),
            next: 1,
            active: Vec::with_capacity(self.max_active_tracks),
            gone: Vec::with_capacity(self.max_active_tracks),
            candidates: Vec::with_capacity(self.max_active_tracks * MAX_DETECTIONS),
        }
    }
}

/// One tracker per camera and stream generation. All buffers reserved at
/// construction; no label borrows survive a tick. IDs are local to this instance.
pub struct Tracker {
    max_active_tracks: usize,
    policy: Policy,
    default_filter: Filter,
    filters: BTreeMap<String, Filter>,
    next: u64,
    active: Vec<Track>,
    gone: Vec<Track>,
    candidates: Vec<(f32, usize, usize)>,
}
impl Tracker {
    pub fn new(
        max_active_tracks: usize,
        max_disappeared: u8,
        filter: Filter,
    ) -> Result<Self, &'static str> {
        Self::configured(
            max_active_tracks,
            max_disappeared,
            filter,
            Zones::default(),
            None,
        )
    }
    pub fn configured(
        max_active_tracks: usize,
        max_disappeared: u8,
        filter: Filter,
        zones: Zones,
        stationary: Option<Stationary>,
    ) -> Result<Self, &'static str> {
        TrackerPolicy::new(
            max_active_tracks,
            max_disappeared,
            filter,
            BTreeMap::new(),
            zones,
            stationary,
        )
        .map(|policy| policy.build())
    }
    pub fn active(&self) -> &[Track] {
        &self.active
    }
    fn filter_for(&self, label: &str) -> &Filter {
        self.filters.get(label).unwrap_or(&self.default_filter)
    }
    /// Named zone state for an active or departed track of this tracker.
    pub fn visits<'a>(&'a self, track: &'a Track) -> impl Iterator<Item = (&'a str, &'a Visit)> {
        track.visits.named(&self.policy.zones)
    }
    /// Call before each sample to wake parked tracks overlapping motion.
    pub fn requested(
        &mut self,
        mut motion: impl FnMut(BoundingBox) -> bool,
    ) -> impl Iterator<Item = BoundingBox> {
        self.active.iter_mut().filter_map(move |t| {
            if t.still.skip != 0 && motion(t.bbox) {
                t.still.skip = 0;
            }
            (t.still.skip == 0).then_some(t.bbox)
        })
    }
    /// As `tick`, with media presentation time in microseconds for speed.
    pub fn tick_at(&mut self, pts: i64, rows: &[Detection<'_>]) -> &[Track] {
        self.advance(Some(pts), rows)
    }
    /// Tick once per detector sample, including empty results. Input in
    /// descending confidence order; only the first 256 rows are considered.
    /// Returns the tracks that went away this tick, including tentative ones.
    pub fn tick(&mut self, rows: &[Detection<'_>]) -> &[Track] {
        self.advance(None, rows)
    }
    fn advance(&mut self, pts: Option<i64>, rows: &[Detection<'_>]) -> &[Track] {
        let mut available = [false; MAX_DETECTIONS];
        let rows = &rows[..rows.len().min(MAX_DETECTIONS)];
        self.associate(rows, &mut available, pts);
        self.gone.clear();
        self.gone
            .extend(self.active.extract_if(.., |t| t.expired(&self.policy)));
        for (&d, free) in rows.iter().zip(available) {
            if self.active.len() == self.max_active_tracks {
                break;
            }
            if free {
                let floor = self.filter_for(d.label).min_score;
                let mut t = Track::start(self.next, d, floor);
                t.classify(d, &self.policy, pts);
                self.active.push(t);
                self.next += 1;
            }
        }
        &self.gone
    }
    fn associate(&mut self, rows: &[Detection<'_>], available: &mut [bool], pts: Option<i64>) {
        self.candidates.clear();
        for t in &mut self.active {
            t.x.predict();
            t.y.predict();
            t.missed += 1;
            t.fresh = false;
        }
        for (j, &d) in rows.iter().enumerate() {
            if !self.filter_for(d.label).accepts(d) {
                continue;
            }
            available[j] = true;
            for (i, t) in self.active.iter().enumerate() {
                if let Some(cost) = t.cost(d) {
                    self.candidates.push((cost, i, j));
                }
            }
        }
        // Globally cheapest pair first. Break ties by track then input order.
        self.candidates
            .sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        for &(_, i, j) in &self.candidates {
            let floor = self.filter_for(rows[j].label).min_score;
            let t = &mut self.active[i];
            if available[j] && t.missed != 0 {
                t.observe(rows[j], floor);
                t.classify(rows[j], &self.policy, pts);
                available[j] = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // @REQ-TRK-001
    #[test]
    fn cost_weights_overlap_after_scaling_axes_independently() -> Result<(), &'static str> {
        let d = Detection {
            class_id: 1,
            label: "car",
            confidence: 0.75,
            bbox: BoundingBox::checked([0., 0., 0.5, 0.25])?,
        };
        let track = Track::start(1, d, 0.5);
        // dx=0.5, dy=0.5; intersection is a quarter of either box, IoU=1/7.
        let shifted = Detection {
            bbox: BoundingBox::checked([0.25, 0.125, 0.75, 0.375])?,
            ..d
        };
        assert_eq!(track.cost(shifted), Some(0.48214287));
        let far = Detection {
            bbox: BoundingBox::checked([0., 0.5, 0.5, 0.75])?,
            ..d
        };
        assert_eq!(track.cost(far), None);
        Ok(())
    }

    // @REQ-TRK-001
    #[test]
    fn full_matrix_and_expiry_reuse_reserved_storage() -> Result<(), &'static str> {
        let mut tracker = Tracker::new(3, 0, Filter::new(0.0..=1., 0.0..=1., 0.)?)?;
        let d = Detection {
            class_id: 0,
            label: "person",
            confidence: 1.,
            bbox: BoundingBox::checked([0., 0., 1., 1.])?,
        };
        let capacity = |t: &Tracker| {
            (
                t.active.capacity(),
                t.gone.capacity(),
                t.candidates.capacity(),
            )
        };
        let before = capacity(&tracker);
        for _ in 0..2 {
            tracker.tick(&[d; 257]);
            assert_eq!(tracker.active.len(), 3);
            tracker.tick(&[d; 257]);
            assert_eq!(tracker.candidates.len(), 3 * 256);
            assert_eq!(tracker.tick(&[]).len(), 3);
            assert_eq!(capacity(&tracker), before);
        }
        Ok(())
    }
}
