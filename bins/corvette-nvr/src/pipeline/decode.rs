//! Build one live analysis plan without opening storage.
use super::Authority;
use crate::analysis::Plan;
use crate::recording::{Archive, Snapshots};
use corvette_api::DecodeStats;
use corvette_config::EffectiveCameraConfig;
use corvette_domain::HardwareTier;
use std::sync::Arc;
use tokio::sync::watch;

pub(super) fn decode_plan(
    cam: &EffectiveCameraConfig,
    tier: HardwareTier,
    slots: Arc<tokio::sync::Semaphore>,
    feed: Option<&corvette_api::HealthFeed>,
    authority: Option<&Authority>,
    archive: Option<&Arc<Archive>>,
    #[cfg(unix)] model: Option<&crate::analysis::live::Model>,
) -> Result<Plan, &'static str> {
    let stats = feed
        .and_then(|f| f.decode.clone())
        .unwrap_or_else(|| watch::channel(DecodeStats::default()).0);
    let mut plan = Plan::new(cam, tier, stats, slots).map_err(|_| "invalid tracker policy")?;
    plan.object_db = archive.map(|store| store.db.clone());
    plan.snapshots = archive.and_then(|store| Snapshots::configured(store, cam));
    #[cfg(unix)]
    if cam.mobilenet {
        plan.model = model.cloned();
    }
    if let Some(Authority::Broker(client)) = authority {
        plan.controls = client.camera(&cam.id);
    }
    Ok(plan)
}
