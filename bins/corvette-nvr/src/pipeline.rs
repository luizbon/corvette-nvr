//! Application wiring: one recorder subscription per effective recording source.
use crate::analysis::Plan;
use crate::recording::{Archive, Gallery, Recording};
#[cfg(test)]
use corvette_api::DecodeStats;
use corvette_api::restream::{Mounts, Publisher};
use corvette_config::{CorvetteConfig, EffectiveCameraConfig};
use corvette_domain::{CameraId, StreamRole};
use corvette_media::{
    IngestStats, MAX_PACKET_PAYLOAD_BYTES, MediaError, PacketBus, PacketSubscription,
    RtspIngestConfig, StreamStatus, StreamWatchdog, run_rtsp_ingest, validate_rtsp_endpoint,
};
use corvette_runtime::{CameraWorker, FlushHook, RuntimeError, supervisor::BoxFuture};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
#[cfg(test)]
use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Input {
    privacy: Arc<corvette_api::Privacy>,
    config: RtspIngestConfig,
    decode: Option<Plan>,
    audio: bool,
    capacity: usize,
    recording: Option<Recording>,
    publisher: Option<Publisher>,
    feed: Option<corvette_api::HealthFeed>,
}

pub(crate) struct Cameras {
    pub(crate) authority: Option<Authority>,
    pub(crate) mounts: Arc<Mounts>,
    pub(crate) catalog: Arc<corvette_api::Catalog>,
    inputs: BTreeMap<CameraId, Option<Input>>,
    secondary: Workers,
    gallery: Option<Gallery>,
}

fn source(
    cam: &EffectiveCameraConfig,
    live: bool,
) -> Result<Option<RtspIngestConfig>, &'static str> {
    let record = cam.record.continuous();
    let has_role = |role| cam.streams.iter().any(|s| s.roles.contains(&role));
    if record && !has_role(StreamRole::Record) {
        return Err("continuous recording requires a record input");
    }
    let mut sources = cam.streams.iter().filter(|s| {
        (record && s.roles.contains(&StreamRole::Record))
            || (live && s.roles.contains(&StreamRole::Live))
    });
    let Some(input) = sources.next() else {
        return Ok(None);
    };
    if sources.any(|s| s.url != input.url) {
        return Err("record and live require a shared RTSP source");
    }
    endpoint(
        cam,
        input,
        if record {
            StreamRole::Record
        } else {
            StreamRole::Live
        },
    )
    .map(Some)
}

fn independent_sources(
    record: Option<&RtspIngestConfig>,
    detect: Option<&RtspIngestConfig>,
) -> bool {
    match (record, detect) {
        (Some(record), Some(detect)) => record.url != detect.url,
        _ => false,
    }
}

fn detect(cam: &EffectiveCameraConfig) -> Result<Option<RtspIngestConfig>, &'static str> {
    if !cam.decode {
        return Ok(None);
    }
    let mut candidates = cam
        .streams
        .iter()
        .filter(|s| s.roles.contains(&StreamRole::Detect));
    let input = candidates.next().ok_or("decode requires a detect input")?;
    if candidates.any(|s| s.url != input.url) {
        return Err("decode requires one detect source");
    }
    endpoint(cam, input, StreamRole::Detect).map(Some)
}

fn endpoint(
    cam: &EffectiveCameraConfig,
    input: &corvette_config::StreamInputConfig,
    role: StreamRole,
) -> Result<RtspIngestConfig, &'static str> {
    let endpoint = validate_rtsp_endpoint(&input.url).map_err(|_| "invalid recording endpoint")?;
    if endpoint.scheme() != "rtsp" {
        return Err("recording requires RTSP; TLS transport is unavailable");
    }
    Ok(RtspIngestConfig {
        camera_id: cam.id.clone(),
        role,
        url: input.url.clone(),
        max_payload_bytes: MAX_PACKET_PAYLOAD_BYTES,
    })
}

pub(crate) enum Authority {
    Direct(corvette_api::HomeAssistant),
    Broker(corvette_api::MqttSource),
}

impl Authority {
    fn configured(cfg: &CorvetteConfig, base: &Path) -> Result<Option<Self>, &'static str> {
        if let Some(config) = &cfg.frigate_mqtt {
            return Ok(Some(Self::Broker(corvette_api::MqttSource::frigate(
                config, base,
            )?)));
        }
        Ok(match (&cfg.ha_privacy, &cfg.mqtt_privacy) {
            (Some(ha), None) => Some(Authority::Direct(corvette_api::HomeAssistant::new(
                ha.clone(),
                base,
            )?)),
            (None, Some(mqtt)) => Some(Authority::Broker(corvette_api::MqttSource::new(
                mqtt.clone(),
                base,
            )?)),
            (None, None) => None,
            _ => return Err("conflicting camera privacy sources"),
        })
    }

    pub(crate) async fn serve(self) -> ! {
        match self {
            Self::Direct(client) => client.serve().await,
            Self::Broker(client) => client.serve().await,
        }
    }
}

mod decode;
use decode::decode_plan;

impl Cameras {
    pub(crate) fn prepare(
        cfg: &CorvetteConfig,
        base: &Path,
        profile: corvette_runtime::RuntimeProfile,
    ) -> Result<Self, &'static str> {
        let mut catalog = corvette_api::Catalog::default();
        let mut mounts = Mounts::default();
        let mut authority = Authority::configured(cfg, base)?;
        let mut plans = Vec::new();
        for name in cfg.cameras.keys() {
            let id = CameraId::new(name).map_err(|_| "invalid camera")?;
            let cam = cfg.effective_camera_state(&id).ok_or("missing camera")?;
            let bound = cfg.ha_privacy.as_ref().and_then(|ha| ha.bindings.get(&id));
            let topic = cfg.mqtt_privacy.as_ref().and_then(|c| c.bindings.get(&id));
            let privacy = corvette_api::Privacy::load_policy(
                base,
                &id,
                cam.enabled,
                cam.privacy_hold,
                bound.is_some() || topic.is_some_and(|binding| !binding.advisory),
            )
            .map_err(|_| "cannot load camera privacy policy")?;
            let feed = cfg
                .https
                .as_ref()
                .and_then(|https| catalog.register(https, &cam, privacy.clone()));
            match (&mut authority, bound, topic) {
                (Some(Authority::Direct(client)), Some(binding), None) => {
                    client.bind(binding, privacy.clone(), feed.clone())
                }
                (Some(Authority::Broker(client)), None, Some(binding)) => {
                    client.bind(binding, privacy.clone(), feed.clone())
                }
                (_, None, None) => (),
                _ => return Err("unbound camera privacy policy"),
            }
            if cam.enabled {
                let publisher = cfg
                    .restream
                    .as_ref()
                    .and_then(|service| service.streams.get(&id))
                    .map(|secret| mounts.register(&id, secret, privacy.clone()));
                let plan = source(&cam, feed.is_some() || publisher.is_some())?;
                if publisher.is_some() && plan.is_none() {
                    return Err("restream requires a live or active recording source");
                }
                let detection = detect(&cam)?;
                plans.push((plan, cam, feed, publisher, privacy, detection));
            }
        }
        let requested = plans.iter().filter(|(_, cam, ..)| cam.mobilenet).count();
        let model_slots = profile.max_concurrent_inferences.min(requested);
        let has_requested = requested > 0;
        #[cfg(unix)]
        let model = has_requested
            .then(|| crate::analysis::live::load(base, model_slots))
            .transpose()?;
        #[cfg(not(unix))]
        if has_requested {
            return Err("MobileNet requires Unix");
        }
        // Resolve every source and requested model before opening storage. An idle NVR needs no archive.
        let archive = plans
            .iter()
            .any(|(plan, ..)| plan.as_ref().is_some_and(|p| p.role == StreamRole::Record))
            .then(|| Archive::open(base, &cfg.storage, profile.max_snapshot_bytes))
            .transpose()
            .map_err(|_| "cannot open recording storage")?;
        if let Some(store) = &archive {
            catalog.attach_recordings(store.db.clone(), store.root.clone());
        }
        let catalog = Arc::new(catalog);
        let mut inputs = BTreeMap::new();
        let mut secondary = BTreeMap::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(profile.max_concurrent_decodes));
        for (plan, cam, feed, publisher, privacy, detection) in plans {
            let mut decode = detection
                .as_ref()
                .map(|_| {
                    decode_plan(
                        &cam,
                        profile.tier,
                        slots.clone(),
                        feed.as_ref(),
                        authority.as_ref(),
                        archive.as_ref(),
                        #[cfg(unix)]
                        model.as_ref(),
                    )
                })
                .transpose()?;
            let independent = independent_sources(plan.as_ref(), detection.as_ref());
            let activity = decode.as_mut().map(|plan| {
                plan.reporter
                    .subscribe(cfg.storage.queue_packets, independent)
            });
            if let (Some(main), Some(config)) = (&plan, &detection)
                && main.url != config.url
            {
                secondary.insert(
                    cam.id.clone(),
                    Some(Input {
                        privacy: privacy.clone(),
                        config: config.clone(),
                        audio: false,
                        capacity: cfg.storage.queue_packets,
                        recording: None,
                        publisher: None,
                        feed: None,
                        decode: decode.take(),
                    }),
                );
            }
            let plan = plan.or(detection);
            let input = if let Some(config) = plan {
                let recording = archive
                    .as_ref()
                    .filter(|_| config.role == StreamRole::Record)
                    .map(|store| {
                        Recording::recover(
                            Arc::clone(store),
                            cam.id.clone(),
                            &cam.record,
                            &cfg.storage,
                            // Separate detect URLs share evidence, not a media clock.
                            activity,
                        )
                    })
                    .transpose()
                    .map_err(|_| "cannot recover recording index")?;
                Some(Input {
                    decode,
                    privacy,
                    audio: cam
                        .streams
                        .iter()
                        .any(|s| s.roles.contains(&StreamRole::Audio) && s.url == config.url),
                    config,
                    capacity: cfg.storage.queue_packets,
                    recording,
                    publisher,
                    feed,
                })
            } else {
                None
            };
            inputs.insert(cam.id, input);
        }
        Ok(Self {
            authority,
            inputs,
            secondary: Workers(secondary),
            gallery: archive.map(|store| store.gallery.clone()),
            mounts: Arc::new(mounts),
            catalog,
        })
    }

    pub(crate) fn split(self) -> (Workers, Workers) {
        (Workers(self.inputs), self.secondary)
    }

    pub(crate) fn hooks(&self) -> Vec<Arc<dyn FlushHook>> {
        self.inputs
            .values()
            .flatten()
            .filter_map(|i| i.recording.clone())
            .map(|recording| Arc::new(recording) as Arc<dyn FlushHook>)
            // Recordings first: the shutdown deadline is shared.
            .chain(
                self.gallery
                    .clone()
                    .map(|gallery| Arc::new(gallery) as Arc<dyn FlushHook>),
            )
            .collect()
    }
}

pub(crate) struct Workers(BTreeMap<CameraId, Option<Input>>);
impl Workers {
    pub(crate) fn ids(&self) -> Vec<CameraId> {
        self.0.keys().cloned().collect()
    }
}
impl CameraWorker for Workers {
    fn run(
        &self,
        id: CameraId,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<(), RuntimeError>> {
        let input = self.0.get(&id).cloned().flatten();
        Box::pin(async move {
            if let Some(input) = input {
                input.run(cancel).await
            } else {
                // No enabled consumer for this camera.
                cancel.cancelled().await;
                Ok(())
            }
        })
    }
}

type IngestResult = Result<IngestStats, MediaError>;

fn input_error(reason: &'static str) -> RuntimeError {
    RuntimeError::WorkerFailed(format!("input: {reason}"))
}

// Separate record and detect URLs retry independently, so say which one failed.
fn in_stream(role: StreamRole, error: RuntimeError) -> RuntimeError {
    match error {
        RuntimeError::WorkerFailed(reason) => {
            RuntimeError::WorkerFailed(format!("{role:?} stream: {reason}"))
        }
        other => other,
    }
}

// Media errors can include credentials, request URLs or raw packet data. Only
// static categories may cross the boundary to the supervisor's error log.
fn media_failure(error: MediaError) -> RuntimeError {
    input_error(match error {
        MediaError::InvalidEndpoint(_) => "invalid endpoint",
        MediaError::IngestIo(_) => "RTSP I/O",
        MediaError::Demux => "RTSP demux",
        MediaError::InvalidPacket(_) => "invalid packet",
        MediaError::InvalidTimestamp => "invalid timestamp",
        MediaError::InvalidDimensions(_) => "invalid dimensions",
        MediaError::MalformedStream(_) => "invalid stream parameters",
        MediaError::InvalidCapacity(_) => "invalid queue capacity",
        MediaError::InvalidTimeout(_) => "invalid watchdog timeout",
    })
}

fn ingest_exit(exit: Option<Result<IngestResult, JoinError>>) -> RuntimeError {
    match exit {
        Some(Ok(Ok(_))) => input_error("source EOF"),
        Some(Ok(Err(error))) => media_failure(error),
        Some(Err(_)) | None => input_error("ingest task failed"),
    }
}

fn check_transition(
    change: Option<corvette_media::watchdog::StreamStatusChange>,
) -> Result<(), RuntimeError> {
    if let Some(change) = change {
        tracing::info!(camera = %change.camera_id, role = ?change.role, status = ?change.current, "stream status");
        if change.current == StreamStatus::Offline {
            return Err(input_error("watchdog expired"));
        }
    }
    Ok(())
}

impl Input {
    async fn run(self, cancel: CancellationToken) -> Result<(), RuntimeError> {
        loop {
            let lease = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(()),
                lease = self.privacy.admitted() => lease,
            };
            let result = self.session(&cancel, &lease).await;
            if !lease.revoked.is_cancelled() {
                return result.map_err(|error| in_stream(self.config.role, error));
            }
            // A policy stop is not a failed stream. Park here, outside the retry loop.
        }
    }

    async fn finalize(&self) -> Result<(), RuntimeError> {
        if let Some(recording) = &self.recording {
            let result = recording.finish().await;
            self.privacy.recording_finalized(result.is_ok());
            result?;
        }
        Ok(())
    }

    async fn session(
        &self,
        cancel: &CancellationToken,
        lease: &corvette_api::Lease,
    ) -> Result<(), RuntimeError> {
        let revoked = &lease.revoked;
        self.finalize().await?;
        if let Some(recording) = &self.recording {
            recording.admit(lease.generation());
        }
        let bus = Arc::new(PacketBus::scoped(
            self.config.camera_id.clone(),
            revoked.clone(),
        ));
        let sub = bus.subscribe_video(self.capacity).map_err(media_failure)?;
        let mut relay = JoinSet::new();
        if let Some(plan) = &self.decode {
            let detect = bus.subscribe_decode().map_err(media_failure)?;
            relay.spawn(plan.clone().run(detect, Some(lease.clone())));
        }
        if let Some(feed) = &self.feed
            && self.config.role != StreamRole::Detect
        {
            let live = bus.subscribe_live(self.audio).map_err(media_failure)?;
            relay.spawn(feed.live.clone().relay(live));
        }
        if let Some(publisher) = &self.publisher {
            publisher.set_source(Some(bus.clone()));
        }
        let mut session = JoinSet::new();
        let ingest = run_rtsp_ingest(self.config.clone(), bus, cancel.child_token());
        let stop = revoked.clone();
        session.spawn(async move {
            tokio::select! {
                biased;
                () = stop.cancelled() => Ok(IngestStats::default()),
                result = ingest => result,
            }
        });
        let result = self.pump(&mut session, &sub, cancel, revoked).await;
        if let Some(publisher) = &self.publisher {
            publisher.set_source(None);
        }
        relay.shutdown().await;
        if let Some(feed) = &self.feed {
            feed.disconnect();
        }
        // Stop the producer before draining; DESCRIBE/SETUP may still be pending.
        session.shutdown().await;
        let drained = self.drain(&sub).await;
        self.finalize().await?;
        drained.and(result)
    }

    async fn drain(&self, sub: &PacketSubscription) -> Result<(), RuntimeError> {
        while let Some(first) = sub.try_recv() {
            self.batch(first, sub).await?;
        }
        Ok(())
    }

    async fn batch(
        &self,
        first: Arc<corvette_media::EncodedPacket>,
        sub: &PacketSubscription,
    ) -> Result<(u64, i64), RuntimeError> {
        let packets: Vec<_> = std::iter::once(first)
            .chain(std::iter::from_fn(|| sub.try_recv()))
            .take(self.capacity)
            .collect();
        let count = packets.len() as u64;
        let last_pts = packets
            .last()
            .ok_or_else(|| input_error("empty batch"))?
            .pts_us;
        if let Some(recording) = &self.recording {
            recording.write(packets).await?;
        }
        Ok((count, last_pts))
    }

    async fn pump(
        &self,
        session: &mut JoinSet<IngestResult>,
        sub: &PacketSubscription,
        cancel: &CancellationToken,
        revoked: &CancellationToken,
    ) -> Result<(), RuntimeError> {
        let mut health = StreamWatchdog::new(
            self.config.camera_id.clone(),
            self.config.role,
            Duration::from_secs(5),
            Duration::from_secs(10),
            Instant::now().into_std(),
        )
        .map_err(media_failure)?;
        let mut check = tokio::time::interval(Duration::from_secs(1));
        let mut retention = tokio::time::interval(Duration::from_secs(60));
        let mut dropped = 0;
        loop {
            tokio::select! {
                biased;
                () = revoked.cancelled() => return Ok(()),
                () = cancel.cancelled() => return Ok(()),
                exit = session.join_next() => return Err(ingest_exit(exit)),
                packet = sub.recv() => {
                    // The video queue only closes on DisconnectSlow eviction.
                    let packet = packet.ok_or_else(|| input_error("video queue overflow"))?;
                    let now = Instant::now().into_std();
                    let lost = sub.dropped_count();
                    if dropped != lost {
                        if let Some(recording) = &self.recording {
                            recording.invalidate();
                        }
                        dropped = lost;
                    }
                    let (count, last_pts) = self.batch(packet, sub).await?;
                    let (snapshot, change) = health.record_batch(now, count, lost);
                    if let Some(feed) = &self.feed {
                        feed.publish(snapshot, last_pts);
                    }
                    check_transition(change)?;
                }
                _ = check.tick() => {
                    let (snapshot, change) = health.evaluate(Instant::now().into_std());
                    if let (Some(feed), Some(_)) = (&self.feed, &change) {
                        feed.publish(snapshot, 0);
                    }
                    check_transition(change)?;
                }
                _ = retention.tick() => {
                    if let Some(recording)=&self.recording && let Err(error) = recording.reap().await {
                        tracing::warn!(%error, "recording retention failed");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use corvette_media::{
        EncodedPacket, MediaCodec, StreamDescriptor, VideoDimensions, VideoStream,
    };
    use corvette_storage::StorageDb;

    fn prepare(cfg: &CorvetteConfig, base: &Path) -> Result<Cameras, &'static str> {
        Cameras::prepare(
            cfg,
            base,
            corvette_runtime::RuntimeProfile::for_tier(corvette_domain::HardwareTier::EcoLegacy, 1),
        )
    }

    fn config(policy: &str) -> CorvetteConfig {
        CorvetteConfig::from_yaml_str(&format!("cameras:\n  door:\n    record: {{{policy}}}\n    streams: [{{url: 'rtsp://192.0.2.1/video', roles: [record]}}]\n")).expect("config")
    }

    // @REQ-REC-001 @REQ-REC-002
    #[test]
    fn source_independence_compares_record_and_detect_urls() {
        let endpoint = |url: &str, role| RtspIngestConfig {
            camera_id: CameraId::new("door").expect("camera"),
            role,
            url: corvette_security::RedactedUrl::parse(url).expect("endpoint"),
            max_payload_bytes: 1024,
        };
        let record = endpoint("rtsp://192.0.2.1/video", StreamRole::Record);
        let shared_detect = endpoint("rtsp://192.0.2.1/video", StreamRole::Detect);
        let separate_detect = endpoint("rtsp://192.0.2.2/video", StreamRole::Detect);
        assert!(!independent_sources(Some(&record), Some(&shared_detect)));
        assert!(independent_sources(Some(&record), Some(&separate_detect)));
        assert!(!independent_sources(None, Some(&separate_detect)));
        assert!(!independent_sources(Some(&record), None));
    }

    // @REQ-DET-003 @REQ-DET-001 @REQ-ING-003 @REQ-FND-001
    #[cfg(unix)]
    #[test]
    fn only_opted_in_enabled_cameras_share_the_pinned_model() {
        let root = tempfile::tempdir().expect("root");
        let yaml = "cameras:
  door:
    decode: true
    mobilenet: true
    streams: [{url: 'rtsp://192.0.2.1/video', roles: [detect]}]
  yard:
    decode: true
    mobilenet: true
    streams: [{url: 'rtsp://192.0.2.2/video', roles: [detect]}]
  gate:
    decode: true
    streams: [{url: 'rtsp://192.0.2.3/video', roles: [detect]}]";
        assert!(
            CorvetteConfig::from_yaml_str(&yaml.replace("decode: true", "decode: false")).is_err()
        );
        let inactive = CorvetteConfig::from_yaml_str(
            &yaml.replace("mobilenet: true", "mobilenet: true\n    enabled: false"),
        )
        .expect("disabled");
        let inactive_cameras = prepare(&inactive, root.path()).expect("disabled");
        let gate = inactive_cameras.inputs[&CameraId::new("gate").expect("id")]
            .as_ref()
            .expect("input");
        assert!(gate.decode.as_ref().expect("plan").model.is_none());
        let cfg = CorvetteConfig::from_yaml_str(yaml).expect("opt-in");
        assert!(prepare(&cfg, root.path()).is_err());
        std::fs::write(root.path().join("mobilenet.tflite"), b"wrong").expect("file");
        assert!(prepare(&cfg, root.path()).is_err());
        std::fs::copy(
            "../../crates/corvette-inference/fixtures/coral/mobilenet.tflite",
            root.path().join("mobilenet.tflite"),
        )
        .expect("pinned");
        let cameras = Cameras::prepare(
            &cfg,
            root.path(),
            corvette_runtime::RuntimeProfile::for_tier(corvette_domain::HardwareTier::Balanced, 8),
        )
        .expect("model");
        let model = |name: &str| {
            cameras.inputs[&CameraId::new(name).expect("id")]
                .as_ref()
                .expect("input")
                .decode
                .as_ref()
                .expect("plan")
                .model
                .as_ref()
        };
        assert!(Arc::ptr_eq(
            model("door").expect("door"),
            model("yard").expect("yard")
        ));
        assert!(model("gate").is_none());
        assert_eq!(model("door").expect("door").slot_count(), 2);
    }

    // @REQ-TRK-004 @REQ-SEC-006
    #[cfg(unix)]
    #[tokio::test]
    async fn object_storage_is_independent_of_https_visibility() {
        for allowed in [false, true] {
            let root = tempfile::tempdir().expect("root");
            std::fs::copy(
                "../../crates/corvette-inference/fixtures/coral/mobilenet.tflite",
                root.path().join("mobilenet.tflite"),
            )
            .expect("pinned model");
            let https = if allowed {
                "https: {port: 9443, certificate: chain.pem, private_key: key.pem, allowed_cameras: []}\n"
            } else {
                ""
            };
            let cfg = CorvetteConfig::from_yaml_str(&format!(
                "{https}cameras:\n  door:\n    decode: true\n    mobilenet: true\n    record: {{enabled: true, continuous_days: 1}}\n    streams: [{{url: 'rtsp://192.0.2.1/video', roles: [record, detect]}}]"
            ))
            .expect("config");
            let cameras = prepare(&cfg, root.path()).expect("prepared");
            let id = CameraId::new("door").expect("id");
            let input = cameras.inputs[&id].as_ref().expect("input");
            // No feed means the admin catalog has no entry for this camera.
            assert!(input.feed.is_none());
            let db = input
                .decode
                .as_ref()
                .expect("plan")
                .object_db
                .clone()
                .expect("storage");
            let lease = input.privacy.admitted().await;
            let writer = corvette_api::ObjectWriter::new(lease, db.clone(), None);
            let event = corvette_domain::DomainEvent {
                camera: id.clone(),
                id: CameraId::new("car_1").expect("object"),
                label: "car".into(),
                score: 0.75,
                time_us: 1,
                transition: corvette_domain::Transition::Visible,
            };
            writer
                .commit(std::slice::from_ref(&event))
                .expect("admitted commit");
            let timeline = db.timeline(&id, &event.id).expect("timeline");
            assert_eq!(timeline.len(), 1);
            assert_eq!(timeline[0].transition, corvette_domain::Transition::Visible);
        }
    }

    // @REQ-MOT-002 @REQ-INT-001
    #[test]
    fn only_the_granted_detect_worker_gets_a_controller() {
        let root = tempfile::tempdir().expect("root");
        let cfg = CorvetteConfig::from_yaml_str(
            "cameras:
  door:
    decode: true
    streams: [{url: 'rtsp://192.0.2.1/video', roles: [detect]}]
    masks: {tree: {points: [[0,0],[1,0],[1,1]]}}
  yard:
    decode: true
    streams: [{url: 'rtsp://192.0.2.2/video', roles: [detect]}]
frigate_mqtt:
  ip: 10.2.1.1
  port: 8883
  ca: ca.pem
  username: reader
  password: fake-test-credential
  bindings: {door: {motion_masks: [tree]}}
",
        )
        .expect("cfg");
        assert!(prepare(&cfg, root.path()).is_err());
        let pair = rcgen::generate_simple_self_signed(vec!["10.2.1.1".into()]).expect("fixture");
        std::fs::write(root.path().join("ca.pem"), pair.cert.pem()).expect("certificate");
        let cameras = prepare(&cfg, root.path()).expect("prepared");
        assert!(matches!(cameras.authority, Some(Authority::Broker(_))));
        for (name, grant) in [("door", true), ("yard", false)] {
            let input = cameras.inputs[&CameraId::new(name).expect("id")]
                .as_ref()
                .expect("input");
            assert_eq!(
                input.decode.as_ref().expect("decode").controls.is_some(),
                grant
            );
        }
    }

    // @REQ-INT-006
    #[tokio::test]
    async fn privacy_precedes_eco_worker_admission() {
        let root = tempfile::tempdir().expect("root");
        let pair =
            rcgen::generate_simple_self_signed(vec!["ha.example.org".into()]).expect("fixture");
        std::fs::write(root.path().join("ha.pem"), pair.cert.pem()).expect("certificate");
        let base = "https: {port: 9443, certificate: chain.pem, private_key: key.pem}
cameras:
  door: {streams: [{url: 'rtsp://192.0.2.1/video', roles: [live]}]}
";
        let ha = "ha_privacy:
  name: ha.example.org
  ip: 10.2.1.1
  port: 8123
  ca: ha.pem
  token: 'fake-test-credential'
  bindings: {door: {entity: switch.door_privacy_mode}}
";
        let mqtt = "mqtt_privacy:
  ip: 10.2.1.1
  port: 8883
  ca: ha.pem
  username: reader
  password: fake-test-credential
  bindings: {door: {key: opaque_1}}
";
        let display = mqtt.replace("key: opaque_1", "key: opaque_1, advisory: true");
        for source in [ha, mqtt, "", display.as_str()] {
            let bound = !source.is_empty();
            let cfg = CorvetteConfig::from_yaml_str(&format!("{base}{source}")).expect("cfg");
            let cameras = prepare(&cfg, root.path()).expect("prepared offline");
            assert_eq!(cameras.authority.is_some(), bound);
            let input = cameras.inputs[&CameraId::new("door").expect("door")]
                .as_ref()
                .expect("input");
            assert_eq!(
                tokio::time::timeout(Duration::from_millis(15), input.privacy.admitted())
                    .await
                    .is_err(),
                bound && source != display
            );
        }
    }

    // @REQ-CFG-003 @REQ-STR-001
    #[test]
    fn no_writer_without_continuous_recording_and_no_ambiguous_sources() {
        let dir = tempfile::tempdir().expect("root");
        for policy in [
            "enabled: true, continuous_days: 0",
            "enabled: false, continuous_days: 1",
        ] {
            let cameras = prepare(&config(policy), dir.path()).expect("idle");
            assert!(cameras.hooks().is_empty());
            assert!(cameras.inputs.values().all(Option::is_none));
            assert_eq!(cameras.inputs.len(), 1);
        }
        let mut cfg = config("enabled: true, continuous_days: 1");
        let streams = &mut cfg.cameras.get_mut("door").expect("door").streams;
        let mut other = streams[0].clone();
        other.url =
            corvette_security::RedactedUrl::parse("rtsp://192.0.2.2/video").expect("endpoint");
        streams.push(other);
        assert!(prepare(&cfg, dir.path()).is_err());
        assert!(!dir.path().join("recordings").exists());
    }

    // @REQ-STR-002 @REQ-STR-001
    #[test]
    fn live_requires_a_permitted_source_and_explicit_audio_from_that_input() {
        let dir = tempfile::tempdir().expect("root");
        let id = CameraId::new("door").expect("cam");
        for (roles, enabled, audio) in [
            ("record", false, false),
            ("detect", false, false),
            ("live", true, false),
            ("live,audio", true, true),
        ] {
            let cfg=CorvetteConfig::from_yaml_str(&format!("https: {{port: 8971, certificate: chain.pem, private_key: key.pem}}\ncameras:\n  door:\n    record: {{enabled: false, continuous_days: 0}}\n    streams: [{{url: 'rtsp://192.0.2.1/video', roles: [{roles}]}},{{url: 'rtsp://192.0.2.2/audio', roles: [audio]}}]\n")).expect("config");
            let cameras = prepare(&cfg, dir.path()).expect("prepare");
            assert_eq!(
                cameras.inputs[&id].as_ref().map(|p| p.audio),
                enabled.then_some(audio)
            );
        }
        let mut cfg = config("enabled: true, continuous_days: 1");
        cfg.cameras.get_mut("door").expect("camera").streams.clear();
        assert!(prepare(&cfg, dir.path()).is_err());
    }

    // @REQ-ING-001 @REQ-ING-004 @REQ-ING-005
    #[tokio::test(start_paused = true)]
    async fn ingest_exits_are_distinct_and_never_include_source_details() {
        let dir = tempfile::tempdir().expect("root");
        let cameras =
            prepare(&config("enabled: true, continuous_days: 1"), dir.path()).expect("prepare");
        let id = CameraId::new("door").expect("camera");
        let input = cameras.inputs[&id].as_ref().expect("input");
        let bus = PacketBus::new(id);
        let sub = bus.subscribe_video(1).expect("subscription");
        let token = CancellationToken::new();
        let secret = "rtsp://operator:secret@camera/private";
        for (exit, reason) in [
            (Ok(IngestStats::default()), "source EOF"),
            (Err(MediaError::IngestIo(secret.into())), "RTSP I/O"),
            (Err(MediaError::Demux), "RTSP demux"),
            (Err(MediaError::InvalidTimestamp), "invalid timestamp"),
            (
                Err(MediaError::InvalidCapacity(secret.into())),
                "invalid queue capacity",
            ),
            (
                Err(MediaError::InvalidTimeout(secret.into())),
                "invalid watchdog timeout",
            ),
            (
                Err(MediaError::InvalidEndpoint(secret.into())),
                "invalid endpoint",
            ),
            (
                Err(MediaError::InvalidPacket(secret.into())),
                "invalid packet",
            ),
            (
                Err(MediaError::InvalidDimensions(secret.into())),
                "invalid dimensions",
            ),
            (
                Err(MediaError::MalformedStream(secret.into())),
                "invalid stream parameters",
            ),
        ] {
            let mut session = JoinSet::new();
            session.spawn(async move { exit });
            assert_eq!(
                input.pump(&mut session, &sub, &token, &token).await,
                Err(RuntimeError::WorkerFailed(format!("input: {reason}")))
            );
        }
        let mut session = JoinSet::new();
        session.spawn(std::future::pending());
        session.abort_all();
        assert_eq!(
            input.pump(&mut session, &sub, &token, &token).await,
            Err(RuntimeError::WorkerFailed(
                "input: ingest task failed".into()
            ))
        );
        token.cancel();
        assert_eq!(
            input
                .pump(&mut session, &sub, &token, &CancellationToken::new())
                .await,
            Ok(())
        );
        assert_eq!(
            input
                .pump(&mut session, &sub, &CancellationToken::new(), &token)
                .await,
            Ok(())
        );
    }

    // @REQ-ING-005
    #[test]
    fn status_changes_log_the_stream_role() {
        let log = tempfile::NamedTempFile::new().expect("log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.reopen().expect("writer"))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        for role in [StreamRole::Record, StreamRole::Detect] {
            let change = corvette_media::watchdog::StreamStatusChange {
                camera_id: CameraId::new("door").expect("camera"),
                role,
                previous: StreamStatus::Online,
                current: StreamStatus::Stalled,
            };
            assert_eq!(check_transition(Some(change)), Ok(()));
        }
        let messages = std::fs::read_to_string(log.path()).expect("messages");
        for role in ["Record", "Detect"] {
            let line = format!("stream status camera=door role={role} status=Stalled");
            assert!(messages.contains(&line), "{messages}");
        }
        assert!(!messages.contains("recording stream"), "{messages}");
    }

    // @REQ-FND-001 @REQ-ING-005
    #[tokio::test]
    async fn separate_streams_name_their_role_when_they_fail() {
        let dir = tempfile::tempdir().expect("root");
        let cfg = CorvetteConfig::from_yaml_str(
            "cameras:
  door:
    decode: true
    record: {enabled: true, continuous_days: 1}
    streams:
      - {url: 'rtsp://192.0.2.1/main', roles: [record]}
      - {url: 'rtsp://192.0.2.1/sub', roles: [detect]}",
        )
        .expect("config");
        let (primary, secondary) = prepare(&cfg, dir.path()).expect("prepare").split();
        let id = CameraId::new("door").expect("camera");
        for (mut workers, role) in [
            (primary, StreamRole::Record),
            (secondary, StreamRole::Detect),
        ] {
            // The outbound guard rejects loopback, so this fails without a network.
            let input = workers.0.get_mut(&id).expect("entry").as_mut();
            input.expect("input").config.url =
                corvette_security::RedactedUrl::parse("rtsp://operator:secret@127.0.0.1/private")
                    .expect("url");
            let run = workers.run(id.clone(), CancellationToken::new());
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(5), run)
                    .await
                    .expect("a failed stream returns to the supervisor"),
                Err(RuntimeError::WorkerFailed(format!(
                    "{role:?} stream: input: invalid endpoint"
                )))
            );
        }
    }

    // @REQ-ING-005
    #[tokio::test(start_paused = true)]
    async fn slow_video_queue_is_not_a_source_disconnect() {
        let dir = tempfile::tempdir().expect("root");
        let cameras =
            prepare(&config("enabled: true, continuous_days: 1"), dir.path()).expect("prepare");
        let id = CameraId::new("door").expect("camera");
        let input = cameras.inputs[&id].as_ref().expect("input");
        let bus = PacketBus::new(id.clone());
        let sub = bus.subscribe_video(1).expect("subscription");
        let packet = Arc::new(EncodedPacket {
            camera_id: id,
            role: StreamRole::Live,
            codec: MediaCodec::H264,
            video: None,
            pts_us: 0,
            dts_us: 0,
            is_keyframe: false,
            payload: vec![1].into(),
        });
        bus.publish(packet.clone());
        assert_eq!(bus.publish(packet.clone()).disconnected_slow, 1);
        assert_eq!(sub.try_recv(), Some(packet));
        let mut session = JoinSet::new();
        session.spawn(std::future::pending());
        let token = CancellationToken::new();
        assert_eq!(
            input.pump(&mut session, &sub, &token, &token).await,
            Err(RuntimeError::WorkerFailed(
                "input: video queue overflow".into()
            ))
        );
    }

    // @REQ-ING-005 @REQ-STR-001 @REQ-REC-002
    #[tokio::test(start_paused = true)]
    async fn drain_then_flush_queued_packets_and_reap_expired_media_during_stall() {
        let dir = tempfile::tempdir().expect("root");
        let mut cfg = config("enabled: true, continuous_days: 1");
        cfg.storage.segment_seconds = 2;
        let cameras = prepare(&cfg, dir.path()).expect("prepare");
        assert!(prepare(&cfg, dir.path()).is_err(), "exclusive writer");
        let id = CameraId::new("door").expect("camera");
        let input = cameras.inputs[&id].as_ref().expect("recording");
        let bus = PacketBus::new(id.clone());
        let sub = bus.subscribe_video(2).expect("queue");
        let video = Arc::new(VideoStream {
            parameters: None,
            start_unix_us: 1_000_000,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                clock_rate: 90_000,
                extradata: vec![1, 66, 0, 10].into(),
            },
        });
        // A keyframe at 1.5 s must not rotate a two-second segment early.
        for pts in [0, 1_500_000] {
            bus.publish(Arc::new(EncodedPacket {
                camera_id: id.clone(),
                role: StreamRole::Record,
                codec: MediaCodec::H264,
                video: Some(video.clone()),
                pts_us: pts,
                dts_us: pts,
                is_keyframe: true,
                payload: vec![0, 0, 0, 1, 0x65].into(),
            }));
        }
        input.drain(&sub).await.expect("drain");
        assert!(sub.try_recv().is_none());
        let root = dir.path().join("recordings");
        let db = StorageDb::open(&root.join("index.sqlite")).expect("db");
        assert!(
            db.list_segments_for_camera(&id)
                .expect("before target")
                .is_empty()
        );
        let hook = &cameras.hooks()[0];
        assert_eq!(hook.name(), "recording");
        hook.flush().await.expect("flush");
        let rows = db.list_segments_for_camera(&id).expect("segments");
        assert_eq!(rows.len(), 1);
        let file = root.join(&rows[0].relative_path);
        assert!(file.exists());
        let mut session = JoinSet::new();
        session.spawn(std::future::pending());
        let start = Instant::now();
        let cancel = CancellationToken::new();
        let result = tokio::time::timeout(
            Duration::from_secs(12),
            input.pump(&mut session, &sub, &cancel, &CancellationToken::new()),
        )
        .await
        .expect("watchdog deadline");
        assert_eq!(
            result,
            Err(RuntimeError::WorkerFailed("input: watchdog expired".into()))
        );
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        assert!(!file.exists());
        assert!(db.list_segments_for_camera(&id).expect("reaped").is_empty());
    }

    // @REQ-ING-003
    #[test]
    fn decode_only_accepts_one_explicit_source() {
        let mut cfg = config("enabled: false, continuous_days: 0");
        let id = CameraId::new("door").expect("id");
        let mut cam = cfg.effective_camera_state(&id).expect("cam");
        cam.decode = true;
        assert!(detect(&cam).is_err());
        cam.streams[0].roles.push(StreamRole::Detect);
        cam.streams.push(cam.streams[0].clone());
        assert!(detect(&cam).expect("duplicate").is_some());
        cam.streams[1].url =
            corvette_security::RedactedUrl::parse("rtsp://192.0.2.2/video").expect("second");
        assert!(detect(&cam).is_err());
        cfg.cameras.get_mut("door").expect("door").streams = cam.streams;
        assert!(
            detect(&cfg.effective_camera_state(&id).expect("cam"))
                .expect("disabled")
                .is_none()
        );
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[tokio::test]
    async fn overrun_and_decode_errors_are_reported_separately() {
        let id = CameraId::new("cam").expect("id");
        let bus = PacketBus::new(id.clone());
        let sub = bus.subscribe_decode().expect("queue");
        for pts_us in 0..6 {
            bus.publish(Arc::new(EncodedPacket {
                camera_id: id.clone(),
                role: StreamRole::Detect,
                codec: MediaCodec::H264,
                video: None,
                pts_us,
                dts_us: pts_us,
                is_keyframe: true,
                payload: vec![1].into(),
            }));
        }
        let (tx, mut stats) = watch::channel(DecodeStats::default());
        let cam = config("enabled: false, continuous_days: 0")
            .effective_camera_state(&CameraId::new("door").expect("id"))
            .expect("policy");
        let plan = Plan::new(
            &cam,
            corvette_domain::HardwareTier::EcoLegacy,
            tx,
            Arc::new(tokio::sync::Semaphore::new(1)),
        )
        .expect("plan");
        let task = tokio::spawn(plan.run(sub, None));
        tokio::time::timeout(Duration::from_secs(1), stats.wait_for(|s| s.errors == 4))
            .await
            .expect("decode deadline")
            .expect("metrics");
        assert_eq!(stats.borrow().dropped, 2);
        assert_eq!(stats.borrow().frames, 0);
        task.abort();
    }
}
