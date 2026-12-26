//! One admission gate for the whole camera, including non-HTTP consumers.
use corvette_domain::{Admission, CameraId};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

/// A fresh token per generation. Cancellation is irreversible, including after resume.
#[derive(Clone)]
pub struct Lease {
    pub(crate) objects: Arc<crate::objects::Objects>,
    pub(crate) attributes: crate::attributes::Attributes,
    pub revoked: CancellationToken,
    generation: u64,
    _active: watch::Receiver<()>,
}

impl Lease {
    /// Identifies one privacy admission. Transport reconnects keep this value.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum External {
    Clear,
    Unknown,
    On,
    Pending,
}

struct State {
    local: bool,
    hidden: bool,
    external: External,
    draining: bool,
    generation: u64,
    admission: Admission,
    lease: Option<Lease>,
}

pub struct Privacy {
    pub(crate) objects: Arc<crate::objects::Objects>,
    enabled: bool,
    configured: bool,
    marker: PathBuf,
    state: watch::Sender<State>,
    active: watch::Sender<()>,
    change: Mutex<()>,
    finalized: AtomicBool,
}

// Atomic mkdir/rmdir: no partial value can be parsed as permission to stream.
// The only mutable name is derived from a validated CameraId, never a URL.
fn held(marker: &Path) -> io::Result<bool> {
    match marker.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn persist(marker: &Path, hold: bool) -> io::Result<()> {
    if held(marker)? != hold {
        if hold {
            fs::create_dir(marker)?;
        } else {
            fs::remove_dir(marker)?;
        }
    }
    #[cfg(unix)]
    fs::File::open(marker.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
    Ok(())
}

impl Privacy {
    pub fn load(
        base: &Path,
        id: &CameraId,
        enabled: bool,
        configured: bool,
    ) -> io::Result<Arc<Self>> {
        Self::load_policy(base, id, enabled, configured, false)
    }

    pub fn load_policy(
        base: &Path,
        id: &CameraId,
        enabled: bool,
        configured: bool,
        bound: bool,
    ) -> io::Result<Arc<Self>> {
        let external = if bound {
            External::Unknown
        } else {
            External::Clear
        };
        let marker = base.join(format!(".corvette-private-{id}"));
        let local = held(&marker)?;
        let gate = Arc::new(Self {
            objects: Arc::new(crate::objects::Objects::new(id)),
            enabled,
            configured,
            marker,
            state: watch::channel(State {
                local,
                hidden: false,
                external,
                draining: false,
                generation: 0,
                admission: Admission::Private,
                lease: None,
            })
            .0,
            active: watch::channel(()).0,
            change: Mutex::new(()),
            finalized: AtomicBool::new(true),
        });
        gate.reconcile(|_| {});
        Ok(gate)
    }

    fn reconcile(&self, update: impl FnOnce(&mut State)) {
        self.state.send_if_modified(|state| {
            update(state);
            let held = state.external != External::Clear || state.draining;
            let admission = Admission::resolve(self.enabled, self.configured || held, state.local);
            if state.admission == admission {
                return false;
            }
            if let Some(old) = state.lease.take() {
                old.revoked.cancel();
            }
            state.admission = admission;
            state.lease = (admission == Admission::Ready).then(|| {
                state.generation += 1;
                Lease {
                    objects: self.objects.clone(),
                    attributes: watch::Sender::new(None),
                    revoked: CancellationToken::new(),
                    generation: state.generation,
                    _active: self.active.subscribe(),
                }
            });
            true
        });
    }

    /// A display hint never reconciles admission, cancels a lease or purges media.
    pub(crate) fn hide_tile(&self, hidden: bool) {
        self.state.send_modify(|state| {
            if state.hidden && !hidden {
                // Even an entire hide/show between polls replaces the player.
                state.generation += 1;
            }
            state.hidden = hidden;
        });
    }

    /// Live grid identity only. Access to video always requires an actual lease.
    pub(crate) fn generation(&self) -> Option<u64> {
        let state = self.state.borrow();
        state
            .lease
            .as_ref()
            .filter(|_| !state.hidden)
            .map(|_| state.generation)
    }

    pub(crate) fn status(&self) -> Option<corvette_media::StreamStatus> {
        use corvette_media::StreamStatus;
        let state = self.state.borrow();
        if state.external == External::Unknown {
            return Some(StreamStatus::PrivacyUnknown);
        }
        (state.admission == Admission::Private).then_some(StreamStatus::Private)
    }

    /// Revoke synchronously, even when persistence or a previous drain is slow.
    /// Only the first revocation has a lease. A rapid off must wait for cleanup.
    pub(crate) fn external(self: &Arc<Self>, value: External, feed: Option<&crate::HealthFeed>) {
        let mut drain = false;
        self.reconcile(|state| {
            state.external = value;
            if value != External::Clear && state.lease.is_some() {
                state.draining = true;
                drain = true;
            }
        });
        if drain {
            let gate = self.clone();
            let feed = feed.cloned();
            tokio::spawn(async move {
                gate.active.closed().await;
                if let Some(feed) = feed {
                    crate::catalog::purge(&feed.live, &feed.health, feed.decode.as_ref());
                }
                gate.reconcile(|state| state.draining = false);
            });
        }
    }

    pub(crate) fn approve(&self) -> bool {
        let mut approved = false;
        self.reconcile(|state| {
            if state.external == External::Pending {
                state.external = External::Clear;
                approved = true;
            }
        });
        approved
    }

    pub(crate) fn acquire(&self) -> Option<Lease> {
        self.state.borrow().lease.clone()
    }

    pub async fn admitted(&self) -> Lease {
        let mut state = self.state.subscribe();
        loop {
            if let Some(lease) = state.borrow_and_update().lease.clone() {
                return lease;
            }
            // This gate owns the sender for the lifetime of this wait.
            let _ = state.changed().await;
        }
    }

    /// Never unlock before persistence; never acknowledge a hold before all readers
    /// and the worker (including recording finalisation) have dropped their leases.
    pub(crate) async fn set(&self, hold: bool, purge: impl FnOnce()) -> io::Result<()> {
        let _change = self.change.lock().await;
        if hold {
            self.reconcile(|s| s.local = true);
        }
        let marker = self.marker.clone();
        let saved = tokio::task::spawn_blocking(move || persist(&marker, hold)).await;
        if hold {
            self.active.closed().await;
            purge();
            if !self.finalized.load(Ordering::Acquire) {
                return Err(io::Error::other("recording finalization failed"));
            }
        }
        saved??;
        if !hold {
            self.reconcile(|s| s.local = false);
        }
        Ok(())
    }

    /// Updated by the sole camera writer before it releases the session lease.
    pub fn recording_finalized(&self, success: bool) {
        self.finalized.store(success, Ordering::Release);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod policy_tests {
    use super::*;
    use tokio::time::{Duration, timeout};

    // spawn_blocking keeps Tokio's paused clock stationary during real fsyncs.
    // Log wall time separately so a slow write isn't confused with a stuck lease.
    async fn stage<T>(name: &str, task: impl Future<Output = T>) -> T {
        let start = std::time::Instant::now();
        eprintln!("privacy: starting {name}");
        let result = timeout(Duration::from_secs(3), task).await;
        eprintln!("privacy: {name} wall time {:?}", start.elapsed());
        result.expect(name)
    }

    // @REQ-ING-006
    #[tokio::test(start_paused = true)]
    async fn hold_waits_for_last_lease_then_clear_respects_config_and_disabled() {
        let dir = tempfile::tempdir().expect("root");
        let id = CameraId::new("door").expect("id");
        let load = |enabled, configured| {
            Privacy::load(dir.path(), &id, enabled, configured).expect("policy")
        };
        let gate = load(true, false);
        let session = stage("initial admission", gate.admitted()).await;
        let reader = session.clone();
        let old = session.revoked.clone();
        let purged = std::cell::Cell::new(false);
        let change = gate.set(true, || purged.set(true));
        tokio::pin!(change);
        assert!(futures_util::poll!(&mut change).is_pending());
        assert!(old.is_cancelled());
        assert!(gate.acquire().is_none());
        drop(session);

        // Once persistence finishes, virtual time can advance. The remaining
        // reader must still prevent both purge and acknowledgement.
        eprintln!("privacy: persisting hold with one reader");
        assert!(
            timeout(Duration::from_millis(1), &mut change)
                .await
                .is_err()
        );
        assert!(load(true, false).acquire().is_none());
        assert!(!purged.get());
        drop(reader);
        stage("drain after last reader", change)
            .await
            .expect("hold");
        assert!(purged.get());
        for (enabled, configured) in [(true, true), (false, false)] {
            let gate = load(enabled, configured);
            assert!(gate.status().is_some());
            stage(
                "clear under policy",
                gate.set(false, || panic!("purge on clear")),
            )
            .await
            .expect("clear");
            assert_eq!(gate.status().is_some(), configured);
            assert!(gate.acquire().is_none());
            stage("restore hold", gate.set(true, || ()))
                .await
                .expect("hold again");
        }
        stage("resume", gate.set(false, || ()))
            .await
            .expect("resume");
        let active = gate.acquire().expect("unheld");
        stage("duplicate clear", gate.set(false, || ()))
            .await
            .expect("duplicate");
        assert!(old.is_cancelled());
        assert!(!active.revoked.is_cancelled());
        assert!(!load(true, false).status().is_some());
    }

    // @REQ-ING-006
    #[tokio::test(start_paused = true)]
    async fn invalid_marker_fails_closed_and_never_removes_a_file() {
        stage("invalid marker and finalization", exercise_errors()).await;
    }

    async fn exercise_errors() {
        let dir = tempfile::tempdir().expect("root");
        let id = CameraId::new("cam").expect("id");
        let load = || Privacy::load(dir.path(), &id, true, false);
        let gate = load().expect("initial");
        assert!(gate.acquire().is_some());
        fs::write(&gate.marker, "invalid").expect("file");
        assert!(load().is_err());
        assert!(Privacy::load(&gate.marker, &id, true, false).is_err());
        for hold in [true, false] {
            assert!(gate.set(hold, || ()).await.is_err());
            assert!(gate.status().is_some());
        }
        assert!(gate.marker.is_file());
        fs::remove_file(&gate.marker).expect("repair");
        gate.recording_finalized(false);
        assert!(gate.set(true, || ()).await.is_err());
        assert!(load().expect("still persisted").status().is_some());
        gate.recording_finalized(true);
        gate.set(true, || ()).await.expect("recovered");
    }
}

// @REQ-INT-006
#[tokio::test]
async fn external_hold_drains_before_resume_and_never_clears_local_holds() -> io::Result<()> {
    use External::{Clear, On, Pending};
    use corvette_media::StreamStatus::*;
    let root = tempfile::tempdir()?;
    let id = CameraId::new("door").map_err(io::Error::other)?;
    for configured in [true, false] {
        let gate = Privacy::load_policy(root.path(), &id, true, configured, true)?;
        assert_eq!(gate.status(), Some(PrivacyUnknown));
        assert!(!gate.approve());
        assert!(gate.acquire().is_none());
        gate.external(On, None);
        assert_eq!(gate.status(), Some(Private));
        assert!(!gate.approve());
        gate.external(Pending, None);
        gate.set(true, || {}).await?;
        assert!(gate.approve());
        assert!(!gate.approve());
        assert!(gate.acquire().is_none());
        gate.set(false, || {}).await?;
        assert_eq!(gate.acquire().is_none(), configured);
        if configured {
            continue;
        }
        let active =
            tokio::time::timeout(std::time::Duration::from_secs(1), gate.admitted()).await?;
        gate.external(Clear, None);
        assert!(!active.revoked.is_cancelled());
        gate.external(On, None);
        assert!(active.revoked.is_cancelled());
        gate.external(Clear, None);
        assert!(gate.acquire().is_none());
        drop(active);
        tokio::time::timeout(std::time::Duration::from_secs(1), gate.admitted()).await?;
        assert_eq!(gate.generation(), Some(2));
    }
    Ok(())
}
