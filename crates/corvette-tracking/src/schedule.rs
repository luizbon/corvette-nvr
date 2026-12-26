/// One monotonic media timeline. Reset on discontinuity or loss of decode references.
pub struct Schedule {
    eco: bool,
    fps: u8,
    until: i64,
    broken: bool,
    origin: Option<i64>,
    last_slot: Option<i128>,
}
impl Schedule {
    pub fn new(eco: bool, fps: u8) -> Self {
        Self {
            eco,
            fps,
            until: i64::MIN,
            broken: false,
            origin: None,
            last_slot: None,
        }
    }

    /// Demand renews the same five-second window as motion. After skipping an
    /// inter-frame, later ones lack a reference: wait for the next keyframe.
    pub fn decode(&mut self, pts: i64, keyframe: bool, track: bool) -> bool {
        if track {
            self.motion(pts);
        }
        let decode = keyframe || !self.broken && (!self.eco || pts < self.until);
        self.broken = !decode;
        decode
    }

    pub fn motion(&mut self, pts: i64) {
        self.until = pts.saturating_add(5_000_000);
    }

    /// Decode every reference in a burst but take at most one sample per
    /// target interval, without accumulating rounding error at fractional rates.
    pub fn sample(&mut self, pts: i64) -> bool {
        let origin = *self.origin.get_or_insert(pts);
        let slot = (i128::from(pts) - i128::from(origin)) * i128::from(self.fps) / 1_000_000;
        if self.last_slot.is_some_and(|last| slot <= last) {
            return false;
        }
        self.last_slot = Some(slot);
        true
    }
}
