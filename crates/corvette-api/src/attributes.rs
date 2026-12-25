//! Scoped input to the existing single-writer tracker. Never edit the journal
//! directly or hold a privacy lease while waiting for a worker to respond.
use crate::{Catalog, ObjectWriter, rest::NoParams};
use axum::{
    Extension, Json,
    extract::{Path, Query},
    http::StatusCode,
};
use corvette_domain::CameraId;
use corvette_tracking::{Lifecycle, valid_class_name};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Label {
    sub_label: String,
}

pub struct AttributeRequest {
    id: CameraId,
    label: String,
    reply: oneshot::Sender<StatusCode>,
}

/// Each admission starts empty. Each tracker generation replaces the sender;
/// queued commands stay with the old receiver and are never replayed.
pub(crate) type Attributes = watch::Sender<Option<mpsc::Sender<AttributeRequest>>>;

impl ObjectWriter {
    pub fn attribute_inbox(&self) -> mpsc::Receiver<AttributeRequest> {
        let (tx, rx) = mpsc::channel(8);
        self.lease.attributes.send_replace(Some(tx));
        rx
    }

    /// Called by the session on its blocking worker. Stage the edit on a copy
    /// of the bounded tracker projection so a failed commit can be retried.
    pub fn apply_attribute(&self, request: AttributeRequest, life: &mut Lifecycle, pts_us: i64) {
        if request.reply.is_closed() {
            return;
        }
        let mut staged = life.clone();
        let time = life.start_us().saturating_add(pts_us);
        let status = match staged.attribute(&request.id, time, &request.label) {
            None => StatusCode::CONFLICT,
            Some(event) => match self.commit(&[event]) {
                Ok(()) => {
                    *life = staged;
                    StatusCode::NO_CONTENT
                }
                Err(_) => UNAVAILABLE,
            },
        };
        let _ = request.reply.send(status);
    }
}

fn submit(
    attributes: &Attributes,
    id: CameraId,
    label: String,
) -> Result<oneshot::Receiver<StatusCode>, StatusCode> {
    let (reply, response) = oneshot::channel();
    let current = attributes.borrow();
    let sender = current.as_ref().ok_or(StatusCode::CONFLICT)?;
    sender
        .try_send(AttributeRequest { id, label, reply })
        .map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => StatusCode::TOO_MANY_REQUESTS,
            mpsc::error::TrySendError::Closed(_) => StatusCode::CONFLICT,
        })?;
    Ok(response)
}

pub(crate) async fn assign(
    Extension(view): Extension<Arc<Catalog>>,
    Path((camera, id)): Path<(CameraId, CameraId)>,
    _: Query<NoParams>,
    Json(label): Json<Label>,
) -> Result<StatusCode, StatusCode> {
    let response = {
        let (_, lease) = view.live(&camera)?;
        if !valid_class_name(&label.sub_label) {
            return Err(StatusCode::BAD_REQUEST);
        }
        submit(&lease.attributes, id, label.sub_label)?
    };
    tokio::time::timeout(Duration::from_secs(3), response)
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::Privacy;
    use corvette_domain::{BoundingBox, Transition};
    use corvette_storage::StorageDb;
    use corvette_tracking::{Detection, Filter, Tracker};

    fn camera() -> CameraId {
        CameraId::new("door").expect("id")
    }

    async fn writer(db: Arc<StorageDb>) -> ObjectWriter {
        let root = tempfile::tempdir().expect("root");
        let gate = Privacy::load(root.path(), &camera(), true, false).expect("policy");
        ObjectWriter::new(gate.admitted().await, db, None)
    }

    // @REQ-TRK-004
    #[tokio::test]
    async fn overload_and_reconnect_do_not_replay_commands() {
        let writer = writer(Arc::new(StorageDb::open_in_memory().expect("db"))).await;
        let queue = &writer.lease.attributes;
        let send = || submit(queue, camera(), "parcel".into());
        let old = writer.attribute_inbox();
        let pending: Vec<_> = (0..8).map(|_| send().expect("space")).collect();
        assert_eq!(send().expect_err("full"), StatusCode::TOO_MANY_REQUESTS);
        let mut fresh = writer.attribute_inbox();
        drop(old);
        for response in pending {
            assert!(response.await.is_err());
        }
        assert!(matches!(
            fresh.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        drop(fresh);
        assert_eq!(send().expect_err("closed"), StatusCode::CONFLICT);
    }

    // @REQ-TRK-004 @REQ-ING-006
    #[tokio::test]
    async fn only_committed_edits_change_the_active_person_before_departure() {
        let db = Arc::new(StorageDb::open_in_memory().expect("db"));
        let active = writer(db.clone()).await;
        let mut inbox = active.attribute_inbox();
        let mut tracker = Tracker::configured(
            1,
            1,
            Filter::new(0.0..=1., 0.0..=10., 0.5).expect("filter"),
            serde_json::from_str(r#"{"porch":{"points":[[0,0],[1,0],[1,1],[0,1]]}}"#)
                .expect("zone"),
            None,
        )
        .expect("tracker");
        let mut life = Lifecycle::new(camera(), 1000).expect("lifecycle");
        let rows = life.tick(
            &mut tracker,
            10,
            &[Detection {
                bbox: BoundingBox::new(0.1, 0.1, 0.5, 0.5).expect("box"),
                class_id: 1,
                label: "person",
                confidence: 0.875,
            }],
        );
        let id = rows[0].id.clone();
        active.commit(&rows).expect("visible");
        let send =
            || submit(&active.lease.attributes, id.clone(), "courier".into()).expect("queue");
        drop(send());
        active.apply_attribute(inbox.try_recv().expect("cancelled"), &mut life, 11);
        let denied = writer(db.clone()).await;
        denied.lease.revoked.cancel();
        let failed = send();
        denied.apply_attribute(inbox.try_recv().expect("denied"), &mut life, 12);
        assert_eq!(failed.await.expect("rejected"), UNAVAILABLE);
        let saved = send();
        active.apply_attribute(inbox.try_recv().expect("retry"), &mut life, 13);
        assert_eq!(saved.await.expect("saved"), StatusCode::NO_CONTENT);
        active.commit(&life.finish(1020)).expect("gone");
        let timeline = db.timeline(&camera(), &id).expect("timeline");
        let actual: Vec<_> = timeline
            .into_iter()
            .map(|e| {
                assert_eq!(e.label, "person");
                assert_eq!(e.score, 0.875);
                (e.time_us, e.transition)
            })
            .collect();
        assert_eq!(
            actual,
            [
                (1010, Transition::Visible),
                (
                    1010,
                    Transition::EnteredZone {
                        zone: "porch".into()
                    }
                ),
                (
                    1013,
                    Transition::Attribute {
                        sub_label: "courier".into()
                    }
                ),
                (1020, Transition::Gone),
            ]
        );
    }
}
