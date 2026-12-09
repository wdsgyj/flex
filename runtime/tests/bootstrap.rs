use flex_runtime::bootstrap::Bootstrap;
use flex_runtime::registry::ErrorCode;
use serde_json::{Value, json};

fn run(
    core: &Bootstrap,
    op: u32,
    handle: u64,
    data: Value,
) -> flex_runtime::registry::Result<flex_runtime::bootstrap::Reply> {
    core.execute(op, handle, &serde_json::to_vec(&data).unwrap())
}

fn config() -> Value {
    json!({"realm":"dev.flex.test","role":"host","backend":"local","credential":vec![42;32]})
}

#[test]
fn contexts_are_independent_and_old_host_capability_cannot_stop_new_host() {
    let core = Bootstrap::default();
    let host = run(&core, 1, 0, config()).unwrap().handle;
    assert_eq!(
        run(&core, 1, 0, config()).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    let first = run(&core, 2, 0, json!("engine-1/isolate-a"))
        .unwrap()
        .handle;
    let second = run(&core, 2, 0, json!("engine-2/isolate-b"))
        .unwrap()
        .handle;
    let endpoint = run(&core, 4, first, json!("app.first")).unwrap().data;
    run(&core, 4, second, json!("app.second")).unwrap();
    assert_eq!(
        run(&core, 5, second, json!("app.first")).unwrap().data,
        endpoint
    );
    assert_eq!(
        run(&core, 6, second, endpoint.clone()).unwrap_err().code,
        ErrorCode::EndpointGone
    );
    run(&core, 3, first, Value::Null).unwrap();
    run(&core, 3, first, Value::Null).unwrap();
    assert_eq!(
        run(&core, 5, second, json!("app.first")).unwrap_err().code,
        ErrorCode::ServiceNotFound
    );
    run(&core, 5, second, json!("app.second")).unwrap();
    assert_eq!(
        run(&core, 7, second, Value::Null).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    run(&core, 7, host, Value::Null).unwrap();
    let new = run(&core, 1, 0, config()).unwrap().handle;
    assert_ne!(host, new);
    assert_eq!(
        run(&core, 7, host, Value::Null).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert!(run(&core, 4, second, json!("stale")).is_err());
    run(&core, 7, new, Value::Null).unwrap();
}

#[test]
fn failed_bootstrap_is_diagnostic_and_does_not_publish_context() {
    let core = Bootstrap::default();
    let mut invalid = config();
    invalid["credential"] = json!([1]);
    assert!(run(&core, 1, 0, invalid).is_err());
    let snapshot = run(&core, 8, 0, Value::Null).unwrap().data;
    assert_eq!(snapshot["contexts"].as_array().unwrap().len(), 0);
    assert_eq!(snapshot["events"][0]["error"], "InvalidConfig");
    assert!(!snapshot.to_string().contains("credential"));
    let context = run(&core, 2, 0, json!("context")).unwrap().handle;
    run(&core, 4, context, json!("lazy.service")).unwrap();
    assert_eq!(
        run(&core, 1, 0, config()).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    run(&core, 17, 0, Value::Null).unwrap();
}

#[test]
fn conflict_and_limits_do_not_damage_existing_contexts() {
    let core = Bootstrap::default();
    let mut cfg = config();
    cfg["resources"] = json!({"bootstrap":{"contexts":1}});
    let host = run(&core, 1, 0, cfg.clone()).unwrap().handle;
    let id = run(&core, 2, 0, json!("owner")).unwrap().handle;
    cfg["realm"] = json!("other");
    assert_eq!(
        run(&core, 1, 0, cfg).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    assert_eq!(
        run(&core, 2, 0, json!("extra")).unwrap_err().code,
        ErrorCode::ResourceExhausted
    );
    run(&core, 4, id, json!("alive")).unwrap();
    for _ in 0..100 {
        run(&core, 8, 0, Value::Null).unwrap();
    }
    let snapshot = run(&core, 8, 0, Value::Null).unwrap().data;
    assert_eq!(snapshot["events"].as_array().unwrap().len(), 64);
    assert!(snapshot["lost_events"].as_u64().unwrap() > 0);
    run(&core, 7, host, Value::Null).unwrap();
}
