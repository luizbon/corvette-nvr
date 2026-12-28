//! One pre-filtered projection per identity. Never store raw configuration or URLs.
pub(crate) mod events;
use crate::{Lease, Privacy};
use axum::http::StatusCode;
use corvette_config::{EffectiveCameraConfig, HttpsConfig};
use corvette_domain::CameraId;
use corvette_media::{StreamHealthSnapshot, StreamStatus, live::Feed};
use corvette_storage::StorageDb;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Instant};
use tokio::sync::{broadcast, watch};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) struct Sample {
    health: StreamHealthSnapshot,
    fps: f64,
}

// PTS starts at zero on every connection. Count the intervals between frames,
// not the number of packets or wakeups within an arbitrary recorder batch.
fn stream_fps(frames: u64, pts_us: i64) -> f64 {
    if pts_us == 0 {
        return 0.0;
    }
    frames.saturating_sub(1) as f64
        / std::time::Duration::from_micros(pts_us.unsigned_abs()).as_secs_f64()
}

#[derive(Clone, Copy, Default)]
pub struct DecodeStats {
    pub requested: Option<corvette_domain::DecodeBackend>,
    pub pending: bool,
    pub evidence: corvette_media::decode::DecodeEvidence,
    pub frames: u64,
    pub keyframe_frames: u64,
    pub inter_frames: u64,
    pub decode_wait_us: u64,
    pub decode_us: u64,
    pub inter_decode_us: u64,
    pub motion_us: u64,
    pub model_load_us: u64,
    pub skipped: u64,
    pub samples: u64,
    pub motion: u64,
    pub regions: u64,
    pub inference_runs: u64,
    pub inference_busy: u64,
    pub inference_errors: u64,
    pub inference_us: u64,
    pub detections: u64,
    pub snapshots_skipped: u64,
    pub errors: u64,
    pub dropped: u64,
}

struct Camera {
    decode: Option<watch::Sender<DecodeStats>>,
    enabled: bool,
    record: bool,
    event_days: Option<u16>,
    snapshots: bool,
    fps: u8,
    live: Feed,
    health: watch::Sender<Option<Sample>>,
    privacy: Arc<Privacy>,
}

impl Camera {
    fn status(&self) -> StreamStatus {
        if let Some(status) = self.privacy.status() {
            return status;
        }
        self.health
            .borrow()
            .as_ref()
            .map_or(StreamStatus::Offline, |s| s.health.status)
    }

    fn stats(&self) -> Value {
        let status = self.status();
        let sample = self.health.borrow();
        let public = !matches!(status, StreamStatus::Private | StreamStatus::PrivacyUnknown);
        let current = sample.as_ref().filter(|_| public);
        let decode = self
            .decode
            .as_ref()
            .filter(|_| public)
            .map(|d| *d.borrow())
            .unwrap_or_default();
        let evidence = decode.evidence;
        json!({
            "decode_requested": decode.requested.map_or("none", corvette_domain::DecodeBackend::as_str),
            "decode_pending": decode.pending,
            "decode_fallbacks": evidence.fallbacks,
            "decode_last_failure": evidence.last_failure,
            "decode_codec": evidence.codec,
            "va_last_open_failure": evidence.last_open_failure,
            "va_reuses": evidence.reuses,
            "decode_backend": evidence.backend.map_or("none", corvette_domain::DecodeBackend::as_str),
            "decode_fallback": evidence.fallback,
            "eco_skipped":decode.skipped,"motion_samples":decode.samples,"motion_frames":decode.motion,
            "detection_regions":decode.regions,
            "decode_wait_us":decode.decode_wait_us,"decode_us":decode.decode_us,
            "va_open_us":evidence.va.open_us,"va_reset_us":evidence.va.reset_us,
            "va_submit_us":evidence.va.submit_us,"va_output_us":evidence.va.output_us,
            "keyframe_decode_us":evidence.keyframe_decode_us,"inter_decode_us":decode.inter_decode_us,
            "motion_us":decode.motion_us,"model_load_us":decode.model_load_us,
            "inference_runs":decode.inference_runs, "inference_busy":decode.inference_busy,
            "inference_errors":decode.inference_errors, "inference_us":decode.inference_us,
            "detections":decode.detections,
            "snapshots_skipped":decode.snapshots_skipped,
            "decoded_frames":decode.frames,
            "keyframe_frames":decode.keyframe_frames,"inter_frames":decode.inter_frames,
            "decode_errors":decode.errors, "decode_dropped":decode.dropped,
            "status": status,
            "packets_received": current.map_or(0, |s| s.health.packets_received),
            "packets_dropped": current.map_or(0, |s| s.health.packets_dropped),
            "quality_score": current.map_or(0, |s| s.health.quality_score),
            "camera_fps": current.map_or(0.0, |s| s.fps),
            "detection_fps": 0.0, "process_fps": 0.0, "skipped_fps": 0.0
        })
    }
}

/// A writer for one authorized camera. Overwrite the last sample, never queue video.
#[derive(Clone)]
pub struct HealthFeed {
    pub decode: Option<watch::Sender<DecodeStats>>,
    pub(crate) health: watch::Sender<Option<Sample>>,
    pub live: Feed,
}

pub(crate) fn purge(
    live: &Feed,
    health: &watch::Sender<Option<Sample>>,
    decode: Option<&watch::Sender<DecodeStats>>,
) {
    live.purge();
    health.send_replace(None);
    if let Some(stats) = decode {
        stats.send_replace(DecodeStats::default());
    }
}

impl HealthFeed {
    pub fn publish(&self, health: StreamHealthSnapshot, pts_us: i64) {
        let fps = stream_fps(health.packets_received, pts_us);
        self.health.send_replace(Some(Sample { health, fps }));
    }
    pub fn disconnect(&self) {
        self.live.disconnect();
        self.health.send_modify(|last| {
            if let Some(sample) = last {
                sample.fps = 0.0;
                sample.health.status = StreamStatus::Offline;
                sample.health.quality_score = 0;
            }
        });
    }
}

/// Only granted camera IDs enter this map. Both HTTP and WS use the same projection.
pub struct Catalog {
    cameras: HashMap<String, Arc<Camera>>,
    started: Instant,
    recordings: Option<Arc<StorageDb>>,
    images: Option<crate::snapshots::Images>,
    pub(crate) clips: Option<crate::playback::Clips>,
    reviews: broadcast::Sender<(CameraId, String)>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            cameras: HashMap::new(),
            started: Instant::now(),
            recordings: None,
            images: None,
            clips: None,
            reviews: broadcast::channel(32).0,
        }
    }
}

impl Catalog {
    pub fn register(
        &mut self,
        https: &HttpsConfig,
        cam: &EffectiveCameraConfig,
        privacy: Arc<Privacy>,
    ) -> Option<HealthFeed> {
        if privacy.objects.camera != cam.id {
            return None;
        }
        if let Some(grants) = &https.allowed_cameras
            && !grants.contains(&cam.id)
        {
            return None;
        }
        let (tx, _) = watch::channel(None);
        let live = Feed::default();
        let decode = cam.decode.then(|| watch::channel(DecodeStats::default()).0);
        self.cameras.insert(
            cam.id.to_string(),
            Arc::new(Camera {
                decode: decode.clone(),
                enabled: cam.enabled,
                record: cam.record.enabled,
                event_days: (cam.enabled && cam.record.continuous())
                    .then_some(cam.record.alerts_days),
                snapshots: cam.snapshots.enabled,
                fps: cam.detect_fps,
                live: live.clone(),
                health: tx.clone(),
                privacy,
            }),
        );
        Some(HealthFeed {
            health: tx,
            live,
            decode,
        })
    }

    pub fn attach_recordings(&mut self, index: Arc<StorageDb>, root: std::path::PathBuf) {
        self.clips = Some(crate::playback::Clips::new(index.clone(), root.clone()));
        self.images = Some(crate::snapshots::Images::new(index.clone(), root));
        self.recordings = Some(index);
    }

    pub(crate) fn images(&self) -> Option<&crate::snapshots::Images> {
        self.images.as_ref()
    }

    fn camera(&self, id: &CameraId) -> Result<&Arc<Camera>, StatusCode> {
        self.cameras.get(id.as_str()).ok_or(StatusCode::FORBIDDEN)
    }

    pub(crate) fn authorize(&self, id: &CameraId) -> Result<(), StatusCode> {
        self.camera(id).map(|_| ())
    }

    pub(crate) fn live(&self, id: &CameraId) -> Result<(&Feed, Lease), StatusCode> {
        let camera = self.camera(id)?;
        let lease = camera
            .privacy
            .acquire()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        Ok((&camera.live, lease))
    }

    pub(crate) fn approve(&self, id: &CameraId, user: &str) -> Result<StatusCode, StatusCode> {
        let approved = self.camera(id)?.privacy.approve();
        tracing::info!(target:"audit", camera=%id, %user, approved, "privacy_resume");
        if approved {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(StatusCode::CONFLICT)
        }
    }

    pub(crate) async fn set_hold(
        &self,
        id: CameraId,
        user: String,
        hold: bool,
    ) -> Result<StatusCode, StatusCode> {
        let camera = self.camera(&id)?.clone();
        // A disconnected HTTP client must not leave a half-applied change.
        tokio::spawn(async move {
            let result = camera.privacy.set(hold, || {
                purge(&camera.live, &camera.health, camera.decode.as_ref());
            }).await;
            tracing::info!(target:"audit", camera=%id, %user, hold, success=result.is_ok(), "camera_privacy");
            result
        }).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(StatusCode::NO_CONTENT)
    }

    pub(crate) async fn recordings(
        &self,
        camera: CameraId,
        range: Option<(u32, u32)>,
    ) -> Result<Value, axum::http::StatusCode> {
        self.authorize(&camera)?;
        let Some(db) = self.recordings.clone() else {
            return Ok(json!([]));
        };
        tokio::task::spawn_blocking(move || {
            let row = |start, end| json!({"camera":camera,"start_time":start,"end_time":end});
            let rows = match range {
                Some((start, end)) => db.recordings_between(&camera, start, end).map(|rows| {
                    rows.into_iter()
                        .map(|listed| {
                            let mut value = row(listed.start, listed.end);
                            value["continues"] = json!(listed.continues);
                            value
                        })
                        .collect()
                }),
                None => db.recent_recordings(&camera).map(|rows| {
                    rows.into_iter()
                        .map(|(start, end)| row(start, end))
                        .collect()
                }),
            };
            rows.map(Value::Array)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    }

    /// Compile the intersection once, sharing the live watch receivers, not video data.
    pub(crate) fn restrict(&self, ids: &[CameraId]) -> Self {
        let cameras = ids
            .iter()
            .filter_map(|id| self.cameras.get_key_value(id.as_str()))
            .map(|(name, camera)| (name.clone(), camera.clone()))
            .collect();
        Self {
            cameras,
            started: self.started,
            recordings: self.recordings.clone(),
            images: self.images.clone(),
            clips: self.clips.clone(),
            reviews: self.reviews.clone(),
        }
    }

    /// Typed server-side event, never a client-supplied topic or arbitrary payload.
    /// The review aggregator will produce these in M3.
    pub fn review_started(&self, camera: &CameraId, id: &str, start_time: u64) {
        if self.cameras.contains_key(camera.as_str()) {
            let data = json!({"type":"new","before":null,"after":{
                "camera":camera,"id":id,"start_time":start_time
            }});
            let _ = self.reviews.send((camera.clone(), data.to_string()));
        }
    }

    // Subscribe only to granted cameras. Activity elsewhere must not even
    // cause lag or disconnect a restricted client.
    pub(crate) fn objects(&self) -> crate::objects::Streams {
        self.cameras
            .values()
            .map(|cam| cam.privacy.objects.subscribe())
            .collect()
    }

    pub(crate) fn reviews(&self) -> broadcast::Receiver<(CameraId, String)> {
        self.reviews.subscribe()
    }

    pub(crate) fn status(&self, id: &str) -> Option<StreamStatus> {
        self.cameras.get(id).map(|c| c.status())
    }

    fn project(&self, render: impl Fn(&str, &Camera) -> Value) -> Value {
        Value::Object(
            self.cameras
                .iter()
                .map(|(id, cam)| (id.clone(), render(id, cam)))
                .collect(),
        )
    }

    pub(crate) fn config(&self) -> Value {
        let cameras = self.project(|id, cam| {
            json!({
                "name":id,"enabled":cam.enabled,"detect":{"enabled":false,"fps":cam.fps},
                "snapshots":{"enabled":cam.snapshots},"record":{"enabled":cam.record},"zones":{}
            })
        });
        json!({"cameras":cameras,"detectors":{},"mqtt":{"enabled":false},"auth":{"enabled":true}})
    }

    pub(crate) fn live_view(&self) -> HashMap<&str, u64> {
        self.cameras
            .iter()
            .filter_map(|(id, cam)| Some((id.as_str(), cam.privacy.generation()?)))
            .collect()
    }

    pub(crate) fn stats(&self) -> Value {
        let cameras = self.project(|_, cam| cam.stats());
        json!({"cameras":cameras,"service":{"version":VERSION,"uptime":self.started.elapsed().as_secs()},"detectors":{},"detection_fps":0.0})
    }

    pub(crate) fn activity(&self) -> Value {
        self.project(|_, cam| json!({
            "status":cam.status(),"motion":false,"objects":[],
            "config":{"enabled":cam.enabled,"detect":false,"snapshots":cam.snapshots,"record":cam.record}
        }))
    }
}

// @REQ-ING-006 @REQ-ING-003
#[tokio::test]
#[allow(clippy::expect_used)]
async fn hold_erases_decoder_history_before_re_admission() {
    use crate::privacy::External;
    use corvette_domain::DecodeBackend;
    use corvette_media::MediaCodec;
    use corvette_media::decode::{VaFailure, VaOpenFailure, VaOpenStage};
    use tokio::time::{Duration, timeout};
    let root = tempfile::tempdir().expect("root");
    let id = CameraId::new("door").expect("camera");
    let config = corvette_config::CorvetteConfig::from_yaml_str(
        "https: {port: 9443, certificate: cert.pem, private_key: key.pem}\ncameras: {door: {enabled: false}}",
    ).expect("config");
    let mut cam = config.effective_camera_state(&id).expect("state");
    cam.decode = true;
    let gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let mut catalog = Catalog::default();
    let feed = catalog
        .register(config.https.as_ref().expect("https"), &cam, gate.clone())
        .expect("feed");
    let decoder = feed.decode.as_ref().expect("decoder");
    for external in [false, true] {
        assert!(gate.acquire().is_some(), "admitted before hold");
        decoder.send_modify(|s| {
            s.requested = Some(DecodeBackend::Vaapi);
            s.pending = true;
            s.evidence.backend = Some(DecodeBackend::Cpu);
            s.evidence.fallback = true;
            s.evidence.last_failure = VaFailure::VaapiOpen;
            s.evidence.codec = Some(MediaCodec::H264);
            s.evidence.last_open_failure = Some(VaOpenFailure {
                codec: MediaCodec::H265,
                stage: VaOpenStage::NoDecodeEntrypoint,
            });
            s.evidence.fallbacks = 3;
            s.evidence.reuses = 2;
        });
        let visible = &catalog.stats()["cameras"]["door"];
        assert_eq!(visible["decode_pending"], true);
        assert_eq!(visible["decode_backend"], "cpu");
        assert_eq!(visible["decode_fallbacks"], 3);
        assert_eq!(visible["va_reuses"], 2);
        assert_eq!(visible["decode_last_failure"], "vaapi_open");
        assert_eq!(visible["decode_codec"], "h264");
        assert_eq!(
            visible["va_last_open_failure"],
            json!({"codec":"h265", "stage":"no_decode_entrypoint"})
        );
        for hold in [true, false] {
            if external {
                gate.external(
                    if hold { External::On } else { External::Clear },
                    Some(&feed),
                );
            } else {
                timeout(
                    Duration::from_secs(3),
                    catalog.set_hold(id.clone(), "admin".into(), hold),
                )
                .await
                .expect("drain current leases")
                .expect("change");
            }
            if !hold {
                timeout(Duration::from_secs(1), gate.admitted())
                    .await
                    .expect("resume");
            }
            let hidden = &catalog.stats()["cameras"]["door"];
            assert_eq!(hidden["decode_requested"], "none");
            assert_eq!(hidden["decode_pending"], false);
            assert_eq!(hidden["decode_backend"], "none");
            assert_eq!(hidden["decode_fallback"], false);
            assert_eq!(hidden["decode_fallbacks"], 0);
            assert_eq!(hidden["va_reuses"], 0);
            assert_eq!(hidden["decode_last_failure"], "none");
            assert!(hidden["decode_codec"].is_null());
            assert!(hidden["va_last_open_failure"].is_null());
        }
    }
}

// @REQ-SEC-006
#[test]
#[allow(clippy::expect_used)]
fn https_allowlist_keeps_excluded_camera_out_of_catalog() {
    let root = tempfile::tempdir().expect("root");
    let id = CameraId::new("door").expect("camera");
    let config = corvette_config::CorvetteConfig::from_yaml_str(
        "https: {port: 9443, certificate: cert.pem, private_key: key.pem, allowed_cameras: []}\ncameras: {door: {enabled: false}}",
    )
    .expect("config");
    let cam = config.effective_camera_state(&id).expect("state");
    let gate = Privacy::load_policy(root.path(), &id, true, false, false).expect("policy");
    let mut catalog = Catalog::default();
    assert!(
        catalog
            .register(config.https.as_ref().expect("https"), &cam, gate)
            .is_none()
    );
    assert!(catalog.authorize(&id).is_err());
}
