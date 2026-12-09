use std::sync::{Arc, Barrier};
use std::thread;

use flex_runtime::registry::*;

fn config() -> RegistryConfig {
    RegistryConfig::in_process("test.app", Credential::generate().unwrap())
}

#[test]
fn concurrent_initializers_share_one_instance_and_epoch() {
    let runtime = Arc::new(RegistryRuntime::default());
    let config = config();
    let barrier = Arc::new(Barrier::new(16));
    let handles: Vec<_> = (0..16)
        .map(|_| {
            let runtime = runtime.clone();
            let config = config.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                runtime.initialize(config).unwrap()
            })
        })
        .collect();
    let registries: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(registries.iter().all(|r| Arc::ptr_eq(r, &registries[0])));
    assert_eq!(registries[0].snapshot().phase, Phase::Ready);
    runtime.shutdown().unwrap();
    assert_eq!(registries[0].snapshot().phase, Phase::Stopped);
}

#[test]
fn conflicting_initialization_does_not_modify_existing_service() {
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config()).unwrap();
    let session = registry.open_local_session().unwrap();
    let endpoint = session.register("app.storage").unwrap();
    assert_eq!(
        runtime.initialize(config()).err().unwrap().code,
        ErrorCode::ConfigurationConflict
    );
    assert_eq!(session.lookup("app.storage").unwrap(), endpoint);
}

#[test]
fn session_end_withdraws_only_its_endpoints() {
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config()).unwrap();
    let first = registry.open_local_session().unwrap();
    let second = registry.open_local_session().unwrap();
    first.register("app.first").unwrap();
    let retained = second.register("app.second").unwrap();
    drop(first);
    assert_eq!(
        second.lookup("app.first").unwrap_err().code,
        ErrorCode::ServiceNotFound
    );
    assert_eq!(second.lookup("app.second").unwrap(), retained);
    assert_eq!(registry.snapshot().sessions, 1);
}

#[test]
fn duplicate_and_stale_or_foreign_unregister_cannot_remove_replacement() {
    let runtime = RegistryRuntime::default();
    let registry = runtime.initialize(config()).unwrap();
    let first = registry.open_local_session().unwrap();
    let other = registry.open_local_session().unwrap();
    let old = first.register("app.storage").unwrap();
    assert_eq!(
        other.register("app.storage").unwrap_err().code,
        ErrorCode::DuplicateService
    );
    assert_eq!(
        other.unregister(&old).unwrap_err().code,
        ErrorCode::EndpointGone
    );
    first.unregister(&old).unwrap();
    let replacement = first.register("app.storage").unwrap();
    assert_ne!(old.id, replacement.id);
    assert_eq!(
        first.unregister(&old).unwrap_err().code,
        ErrorCode::EndpointGone
    );
    assert_eq!(first.lookup("app.storage").unwrap(), replacement);
}

#[test]
fn shutdown_is_idempotent_rejects_old_sessions_and_restart_changes_epoch() {
    let runtime = RegistryRuntime::default();
    let config = config();
    let old = runtime.initialize(config.clone()).unwrap();
    let session = old.open_local_session().unwrap();
    let old_id = session.register("app.storage").unwrap().id;
    runtime.shutdown().unwrap();
    runtime.shutdown().unwrap();
    assert_eq!(old.snapshot().phase, Phase::Stopped);
    assert_eq!(
        session.lookup("app.storage").unwrap_err().code,
        ErrorCode::ShuttingDown
    );
    let new = runtime.initialize(config).unwrap();
    let new_session = new.open_local_session().unwrap();
    let new_endpoint = new_session.register("app.storage").unwrap();
    assert_ne!(old_id.epoch, new_endpoint.id.epoch);
    drop(session); // Old session destruction must not affect the new generation.
    assert_eq!(new_session.lookup("app.storage").unwrap(), new_endpoint);
}

#[test]
fn failed_initialization_does_not_poison_retry() {
    let runtime = RegistryRuntime::default();
    let mut invalid = config();
    invalid.max_sessions = 0;
    assert_eq!(
        runtime.initialize(invalid).err().unwrap().code,
        ErrorCode::InvalidConfig
    );
    assert_eq!(
        runtime.initialize(config()).unwrap().snapshot().phase,
        Phase::Ready
    );
}

#[test]
fn session_and_endpoint_limits_recover_after_owner_ends() {
    let runtime = RegistryRuntime::default();
    let mut config = config();
    config.max_sessions = 2;
    config.max_endpoints_per_session = 1;
    config.max_endpoints = 2;
    let registry = runtime.initialize(config).unwrap();
    let one = registry.open_local_session().unwrap();
    let two = registry.open_local_session().unwrap();
    assert_eq!(
        registry.open_local_session().err().unwrap().code,
        ErrorCode::ResourceExhausted
    );
    one.register("one").unwrap();
    two.register("two").unwrap();
    assert_eq!(
        one.register("three").unwrap_err().code,
        ErrorCode::ResourceExhausted
    );
    drop(one);
    let three = registry.open_local_session().unwrap();
    three.register("three").unwrap();
    assert_eq!(registry.snapshot().endpoints.len(), 2);
}

#[test]
fn manager_drop_stops_registry_even_when_views_remain() {
    let registry = {
        let runtime = RegistryRuntime::default();
        runtime.initialize(config()).unwrap()
    };
    assert_eq!(registry.snapshot().phase, Phase::Stopped);
}

#[test]
fn snapshot_does_not_hold_session_alive_and_credentials_are_redacted() {
    let runtime = RegistryRuntime::default();
    let config = config();
    assert!(format!("{config:?}").contains("REDACTED"));
    let registry = runtime.initialize(config).unwrap();
    let session = registry.open_local_session().unwrap();
    session.register("one").unwrap();
    let snapshot = registry.snapshot();
    assert!(snapshot.ownership.contains_key("one"));
    drop(session);
    assert_eq!(snapshot.endpoints.len(), 1);
    assert!(registry.snapshot().endpoints.is_empty());
}
