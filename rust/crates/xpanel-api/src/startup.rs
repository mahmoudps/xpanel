//! Writer admission for an API process started during a lifecycle transition.

use std::time::Duration;
use xpanel_state::lifecycle_admission::{LifecycleAdmissionController, WriterAdmissionGuard};

pub(super) fn requires_admission(
    admission: &LifecycleAdmissionController,
    systemd_unit: bool,
) -> bool {
    systemd_unit || admission.is_managed()
}

/// A managed process cannot treat a disappearing lock or an unreadable
/// barrier as permission to initialize the control database.
pub(super) async fn admit(
    admission: &LifecycleAdmissionController,
) -> Option<WriterAdmissionGuard> {
    let controller = admission.clone();
    tokio::task::spawn_blocking(move || controller.try_enter_writer())
        .await
        .ok()?
        .ok()?
}

pub(super) async fn wait_for_admission(
    admission: &LifecycleAdmissionController,
) -> WriterAdmissionGuard {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Some(guard) = admit(admission).await {
            return guard;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use tower::ServiceExt;

    fn private_dir() -> TestDir {
        let dir = TestDir::new("xpanel-startup");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn install(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn only_a_local_unmanaged_process_can_boot_without_a_writer_lock() {
        let dir = private_dir();
        let lock = dir.join("writer.lock");
        let controller = LifecycleAdmissionController::new_with_paths(
            dir.as_ref(),
            dir.join("writer-barrier.json"),
            &lock,
        );
        assert!(!requires_admission(&controller, false));
        assert!(requires_admission(&controller, true));
        install(&lock, b"");
        assert!(requires_admission(&controller, false));
        assert!(requires_admission(&controller, true));
    }

    #[tokio::test]
    async fn startup_rechecks_the_barrier_and_holds_the_shared_lock_during_initialization() {
        let dir = private_dir();
        let barrier = dir.join("writer-barrier.json");
        let lock = dir.join("writer.lock");
        install(&lock, b"");
        let controller =
            LifecycleAdmissionController::new_with_paths(dir.as_ref(), &barrier, &lock);
        let payload = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "operationId": "11111111-2222-3333-4444-555555555555",
            "reference": "XP-JOB-2026-000001",
            "kind": "upgrade",
            "phase": "pending",
            "requestFingerprint": "a".repeat(64),
            "sequence": 1,
            "createdAt": "2026-12-15T00:00:00.000Z"
        }))
        .unwrap();
        install(&barrier, &payload);
        assert!(controller.is_managed());
        assert!(controller.read_barrier().unwrap().is_some());
        assert!(admit(&controller).await.is_none());
        let writer = fs::File::open(&lock).unwrap();
        writer.try_lock().unwrap();
        let wait = wait_for_admission(&controller);
        tokio::pin!(wait);
        fs::remove_file(&barrier).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(350), &mut wait)
                .await
                .is_err()
        );
        writer.unlock().unwrap();
        let guard = tokio::time::timeout(Duration::from_secs(3), wait)
            .await
            .unwrap();
        assert_eq!(controller.active_writers(), 1);
        assert!(writer.try_lock().is_err());
        drop(guard);
        assert_eq!(controller.active_writers(), 0);
        writer.try_lock().unwrap();
        writer.unlock().unwrap();
        install(&barrier, &payload);
        assert!(admit(&controller).await.is_none());
    }

    #[tokio::test]
    async fn startup_does_not_accept_missing_locks_or_invalid_barriers() {
        let dir = private_dir();
        let barrier = dir.join("writer-barrier.json");
        let lock = dir.join("writer.lock");
        install(&lock, b"");
        let controller =
            LifecycleAdmissionController::new_with_paths(dir.as_ref(), &barrier, &lock);
        assert!(controller.is_managed());
        install(&barrier, b"invalid");
        assert!(admit(&controller).await.is_none());
        fs::remove_file(&lock).unwrap();
        fs::remove_file(&barrier).unwrap();
        assert!(admit(&controller).await.is_none());
    }

    #[tokio::test]
    async fn startup_health_identifies_quarantine_and_all_other_requests_stay_closed() {
        for (path, status) in [
            ("/api/health", StatusCode::OK),
            ("/api/auth/context", StatusCode::SERVICE_UNAVAILABLE),
            ("/api/health?bypass=1", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = crate::build_quarantined_router()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            if status == StatusCode::OK {
                let body = to_bytes(response.into_body(), 1024).await.unwrap();
                let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(data["lifecycle"], "quarantined");
                assert_eq!(data["writable"], false);
            }
        }
    }
}
