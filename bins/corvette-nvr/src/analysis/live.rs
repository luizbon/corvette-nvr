//! One CPU model shared across cameras. Reserve it before handing off any planes.
use super::{Arc, Crop, DecodeStats, Inference, JoinSet, Masks, elapsed};
use corvette_inference::{I420, ModelError, legacy::MobileNet};
use corvette_tracking::Rect;
use std::{path::Path, time::Instant};
use tokio::sync::Mutex;

type Count = dyn FnMut(&I420<'_>, Rect, &Masks) -> Result<usize, ModelError> + Send;
pub(crate) type Model = Arc<Worker>;

pub(crate) struct Worker {
    pub(super) load_us: u64,
    count: Arc<Mutex<Box<Count>>>,
}

pub(crate) fn load(base: &Path) -> Result<Model, &'static str> {
    let start = Instant::now();
    let mut model =
        MobileNet::load(base, &[]).map_err(|_| "cannot load pinned mobilenet.tflite")?;
    let count: Box<Count> =
        Box::new(move |picture, area, masks| Ok(model.detect(picture, area, masks)?.count()));
    Ok(Arc::new(Worker {
        load_us: elapsed(start),
        count: Arc::new(Mutex::new(count)),
    }))
}

impl Worker {
    pub(super) fn submit(
        &self,
        jobs: &mut JoinSet<Option<Inference>>,
        crop: Crop,
        masks: &Masks,
        stats: &mut DecodeStats,
    ) {
        let Ok(mut count) = self.count.clone().try_lock_owned() else {
            stats.inference_busy += 1;
            return;
        };
        let masks = masks.clone();
        jobs.spawn_blocking(move || {
            let start = Instant::now();
            let frame = crop.frame;
            let [u, v] = crop.chroma?;
            let picture =
                I420::from_planes((frame.stride, frame.height), [&frame.y, &u, &v]).ok()?;
            let boxes = count(&picture, crop.area, &masks).ok()?;
            Some(Inference {
                boxes,
                elapsed_us: elapsed(start),
                pts_us: frame.pts_us,
            })
        });
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::analysis::Plan;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use corvette_config::CorvetteConfig;
    use corvette_domain::{CameraId, HardwareTier, StreamRole};
    use corvette_media::{
        EncodedPacket, MediaCodec, PacketBus, StreamDescriptor, VideoDimensions, VideoStream,
    };
    use std::{sync::mpsc, time::Duration};
    use tokio::sync::{Semaphore, watch};

    fn source() -> Arc<VideoStream> {
        let sps = STANDARD
            .decode("Z0LACtkJbARAAAADAEAAAAMBA8SJkg==")
            .expect("sps");
        let pps = STANDARD.decode("aMuDyyA=").expect("pps");
        let mut config = vec![1, 66, 192, 10, 255, 225, 0, sps.len() as u8];
        config.extend(sps);
        config.extend([1, 0, pps.len() as u8]);
        config.extend(pps);
        Arc::new(VideoStream {
            parameters: None,
            start_unix_us: 0,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: Some(VideoDimensions::new(32, 32).expect("dimensions")),
                clock_rate: 90_000,
                extradata: config.into(),
            },
        })
    }

    // Alternate black and an 8x8 white square, each an independent IDR.
    fn send(bus: &PacketBus, video: &Arc<VideoStream>, index: u64) {
        let slice = if index.is_multiple_of(2) {
            "ZYiEBTyYoAA/vyddeA=="
        } else {
            "ZYiCP/x8AHFRQABBD/A4ABwAAQHwAIZdwcAA6AAIDxHw//yEgrrw"
        };
        let nal = STANDARD.decode(slice).expect("idr");
        let mut payload = (nal.len() as u32).to_be_bytes().to_vec();
        payload.extend(nal);
        let pts_us = index as i64 * 1_000_000;
        let report = bus.publish(Arc::new(EncodedPacket {
            camera_id: bus.camera_id().clone(),
            role: StreamRole::Detect,
            codec: MediaCodec::H264,
            video: Some(video.clone()),
            pts_us,
            dts_us: pts_us,
            is_keyframe: true,
            payload: payload.into(),
        }));
        assert_eq!((report.delivered, report.dropped_oldest), (1, 0));
    }

    fn setup(count: Box<Count>) -> (Plan, PacketBus, watch::Receiver<DecodeStats>) {
        let id = CameraId::new("door").expect("id");
        let cfg =
            CorvetteConfig::from_yaml_str("cameras: {door: {enabled: false}}").expect("config");
        let (tx, rx) = watch::channel(DecodeStats::default());
        let mut plan = Plan::new(
            &cfg.effective_camera_state(&id).expect("camera"),
            HardwareTier::EcoLegacy,
            tx,
            Arc::new(Semaphore::new(1)),
        );
        plan.model = Some(Arc::new(Worker {
            load_us: 42,
            count: Arc::new(Mutex::new(count)),
        }));
        (plan, PacketBus::new(id), rx)
    }

    async fn wait(
        rx: &mut watch::Receiver<DecodeStats>,
        ready: impl Fn(&DecodeStats) -> bool,
    ) -> DecodeStats {
        *tokio::time::timeout(Duration::from_secs(3), rx.wait_for(ready))
            .await
            .expect("progress while model blocked")
            .expect("active admission")
    }

    // @REQ-DET-001 @REQ-ING-002 @REQ-ING-006
    #[tokio::test]
    async fn slow_model_never_stalls_decode_or_crosses_a_generation() {
        for reconnect in [false, true] {
            let (release, hold) = mpsc::channel();
            let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
            let (plan, bus, mut rx) = setup(Box::new(move |_, _, _| {
                entered.send(()).expect("signal");
                Ok(hold.recv_timeout(Duration::from_secs(5)).expect("released"))
            }));
            let start = || tokio::spawn(plan.clone().run(bus.subscribe_decode().expect("queue")));
            let mut task = start();
            let video = source();
            send(&bus, &video, 0);
            send(&bus, &video, 1);
            let first = wait(&mut rx, |s| s.frames == 2).await;
            assert_eq!((first.model_load_us, first.motion), (42, 1));
            tokio::time::timeout(Duration::from_secs(2), started.recv())
                .await
                .expect("worker")
                .expect("first crop");
            for i in 2..10 {
                send(&bus, &video, i);
                let s = wait(&mut rx, |s| s.frames == i + 1).await;
                assert_eq!(
                    (
                        s.inference_busy,
                        s.inference_runs,
                        s.dropped,
                        s.errors,
                        s.skipped
                    ),
                    (i - 1, 0, 0, 0, 0)
                );
            }
            let prior = if reconnect {
                task.abort();
                assert!(task.await.expect_err("cancelled").is_cancelled());
                task = start();
                0
            } else {
                10
            };
            let new = source();
            send(&bus, &new, 0);
            let fresh = wait(&mut rx, |s| s.frames == prior + 1).await;
            assert_eq!(fresh.samples, prior + 1);
            release.send(99).expect("old inference");
            drop(plan.model.as_ref().expect("model").count.lock().await);
            release.send(2).expect("new inference");
            send(&bus, &new, 1);
            let s = wait(&mut rx, |s| s.detections >= 2).await;
            assert_eq!(
                (
                    s.inference_runs,
                    s.detections,
                    s.inference_errors,
                    s.dropped
                ),
                (1, 2, 0, 0)
            );
            task.abort();
        }
    }

    // @REQ-DET-003
    #[tokio::test]
    async fn malformed_planes_and_model_errors_are_not_successful_runs() {
        let (plan, bus, mut rx) = setup(Box::new(|_, _, _| Err(ModelError::Run)));
        let mut session = plan.session();
        let mut stats = DecodeStats::default();
        let sub = bus.subscribe_decode().expect("queue");
        let video = source();
        for i in 0..4 {
            send(&bus, &video, i);
            let packet = sub.recv().await.expect("packet");
            let crops = session
                .decode(&packet, plan.motion, &mut stats)
                .expect("picture");
            let Some(mut crop) = crops.into_iter().next() else {
                continue;
            };
            if i == 1 {
                crop.chroma = None;
            }
            if i == 2 {
                crop.chroma = Some([vec![], vec![0]]);
            }
            plan.model.as_ref().expect("model").submit(
                &mut session.jobs,
                crop,
                &plan.masks,
                &mut stats,
            );
            tokio::select! {
                _ = session.next(&sub,&plan.stats,&mut stats) => unreachable!(),
                _ = wait(&mut rx, |s| s.inference_errors==i) => {}
            }
            assert_eq!(
                (
                    stats.inference_runs,
                    stats.detections,
                    stats.inference_us,
                    stats.errors
                ),
                (0, 0, 0, 0)
            );
        }
        assert_eq!(stats.inference_errors, 3);
    }
}
