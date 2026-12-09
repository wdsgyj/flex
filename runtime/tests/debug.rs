//! The Debug API returns bounded copies, never ownership of the resources it describes.
use flex_runtime::{
    bootstrap::shared,
    data::{self, Limits, abi::*},
    rpc::*,
};
use serde_json::{Value, json};

fn command(q: Value) -> Value {
    shared()
        .execute(13, 0, q.to_string().as_bytes())
        .unwrap()
        .data
}

fn page(q: Value) -> Value {
    command(q)["sources"][0]["data"].clone()
}

fn op(op: u32, a: u64, b: u64, c: u64, text: &str) -> (u32, u64) {
    let mut out = 0;
    let code = unsafe { flex_rpc(op, a, b, c, text.as_ptr(), text.len() as u32, &mut out) };
    (code, out)
}

unsafe extern "C" fn noop(_: u64, _: u64) {}

fn attach(label: &str) -> u64 {
    let c = shared()
        .execute(2, 0, json!(label).to_string().as_bytes())
        .unwrap()
        .handle;
    assert_eq!(
        unsafe { flex_rpc_attach(c, noop as *const () as usize, c, 0) },
        0
    );
    c
}

fn scan() -> Vec<Value> {
    let mut cursor = String::new();
    let mut rows = Vec::new();
    for _ in 0..1000 {
        let p = page(json!({"cursor":cursor,"limit":4}));
        assert!(p["resources"].as_array().unwrap().len() <= 4);
        rows.extend(p["resources"].as_array().unwrap().iter().cloned());
        if let Some(next) = p["nextCursor"].as_str() {
            assert!(next > cursor.as_str());
            cursor = next.into();
        } else {
            return rows;
        }
    }
    panic!("pagination did not terminate")
}

#[test]
fn permission_ownership_limits_nonretaining_and_concurrent_churn() {
    assert!(shared().execute(13, 0, b"{}").is_err());
    #[cfg(all(unix, not(target_os = "ios")))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("flex-p8-failed-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(path.join("r.sock"), b"owned by someone else").unwrap();
        let failed = json!({"realm":"debug.failed","role":"host","backend":"pathname","directory":path,"credential":vec![142;32],"debug":{"enabled":true}});
        assert!(
            shared()
                .execute(1, 0, failed.to_string().as_bytes())
                .is_err()
        );
        let process = page(json!({"action":"inspect","id":"process:0"}));
        assert_eq!(process["resource"]["attributes"]["last_error"], 3);
        assert_eq!(
            process["resource"]["attributes"]["stage"],
            "cross-process-upgrade"
        );
        assert!(page(json!({"action":"inspect","id":"registry:0"}))["resource"].is_object());
        shared().execute(17, 0, b"null").unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
    let config = json!({"realm":"debug.test","role":"host","backend":"local","credential":vec![141;32],"debug":{"enabled":true},"resources":{"rpc":{"requests":8,"context_requests":2,"connections":8,"context_connections":2,"registrations":4,"context_registrations":4,"session_requests":4}}});
    let host = shared()
        .execute(1, 0, config.to_string().as_bytes())
        .unwrap()
        .handle;
    let server = attach("server");
    let caller = attach("caller");
    let registration = op(1, server, 0, 0, "").1;
    shared()
        .execute(
            10,
            server,
            json!({"name":"debug.service","registration":registration})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let connection = shared()
        .execute(11, caller, b"\"debug.service\"")
        .unwrap()
        .handle;
    let second = shared()
        .execute(11, caller, b"\"debug.service\"")
        .unwrap()
        .handle;
    assert!(shared().execute(11, caller, b"\"debug.service\"").is_err());
    op(3, second, 0, 0, "");
    let root = data::build_map(Limits::default(), |b| {
        b.put_string("secret.payload", "DO_NOT_COLLECT")
    })
    .unwrap();
    let mut args = 0;
    assert_eq!(
        unsafe {
            flex_data_import(
                1,
                shared().instance().as_ptr(),
                root.wire_bytes().as_ptr(),
                root.wire_bytes().len() as u64,
                std::ptr::null(),
                6,
                &mut args,
            )
        },
        0
    );
    let request = op(4, caller, connection, args, "").1;
    assert_eq!(op(5, request, 0, 0, "secret.method").0, 0);
    let another = op(4, caller, connection, args, "").1;
    assert_eq!(op(4, caller, connection, args, "").0, 13);
    let own = command(json!({}))["sources"][0]["source"].clone();
    let own_only = command(json!({"source":own,"include_peers":true}));
    assert_eq!(own_only["complete"], true);
    let rows = scan();
    for kind in [
        "process",
        "context",
        "session",
        "endpoint",
        "registration",
        "connection",
        "request",
        "storage",
        "owner",
        "handle",
        "pool",
    ] {
        assert!(rows.iter().any(|r| r["kind"] == kind), "missing {kind}");
    }
    let serialized = serde_json::to_string(&rows).unwrap();
    assert!(
        !serialized.contains("secret.method")
            && !serialized.contains("DO_NOT_COLLECT")
            && !serialized.contains("secret.payload")
            && !serialized.contains("credential")
    );
    let held = rows
        .iter()
        .find(|r| r["id"] == format!("request:{request}"))
        .unwrap();
    let owner = held["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["relation"] == "holds")
        .unwrap()["target"]
        .as_str()
        .unwrap();
    let owner = page(json!({"action":"inspect","id":owner}))["resource"].clone();
    let storage = owner["links"][0]["target"].as_str().unwrap().to_owned();
    let report = page(json!({"action":"explainRetention","id":storage}));
    assert!(
        report["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == format!("request:{request}"))
    );
    assert_eq!(op(8, request, 0, 0, "").0, 0);
    assert_eq!(op(6, request, 0, 0, "").0, CANCELED);
    op(8, another, 0, 0, "");
    assert_eq!(op(6, another, 0, 0, "").0, CANCELED);
    assert_eq!(
        page(json!({"action":"inspect","id":format!("request:{request}")}))["gone"],
        true
    );
    flex_data_release(args);
    drop(root);
    assert_eq!(
        page(json!({"action":"inspect","id":storage}))["gone"],
        true,
        "reports kept storage alive"
    );
    // Repeated snapshots race real creation/destruction. All metadata remains bounded.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..1500 {
                    let m = data::build_map(Limits::default(), |b| b.put_int64("n", 1)).unwrap();
                    assert_eq!(m.get_int64("n").unwrap(), 1);
                }
            });
        }
        scope.spawn(|| {
            for _ in 0..200 {
                let s = command(json!({"limit":16}));
                assert!(serde_json::to_vec(&s).unwrap().len() < 16384);
            }
        });
    });
    // Withdrawal notifications reserve slots until drained, including a stalled
    // language dispatcher. Repeated register/withdraw cannot grow an unbounded queue.
    for n in 0..3 {
        let reg = op(1, server, 0, 0, "").1;
        let endpoint = shared()
            .execute(
                10,
                server,
                json!({"name":format!("churn.{n}"),"registration":reg})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap()
            .data;
        shared()
            .execute(6, server, endpoint.to_string().as_bytes())
            .unwrap();
    }
    assert_eq!(op(1, server, 0, 0, "").0, 13);
    for _ in 0..3 {
        let mut event = FlexRpcEvent::default();
        assert_eq!(
            unsafe { flex_rpc_event(server, 0, &mut event, std::ptr::null_mut(), 0) },
            0
        );
        assert_eq!(event.kind, 3);
    }
    let reg = op(1, server, 0, 0, "");
    assert_eq!(reg.0, 0);
    op(2, server, reg.1, 0, "");
    for _ in 0..200 {
        assert!(shared().execute(5, caller, b"\"missing\"").is_err());
    }
    let events = page(json!({}))["events"].clone();
    assert!(events["dropped"].as_u64().unwrap() > 0);
    assert!(events["items"].as_array().unwrap().len() <= 8);
    assert!(events["errors"]["31"].as_u64().unwrap() >= 2);
    assert!(shared().execute(13, 0, b"{\"limit\":17}").is_err());
    let partial = command(json!({"include_peers":true}));
    #[cfg(not(target_os = "ios"))]
    assert_eq!(partial["missingSources"][0]["code"], 5);
    for bytes in [
        b"null".as_slice(),
        b"[]",
        b"{\"action\":\"mutate\"}",
        b"{\"timeout_ms\":0}",
        b"{\"cursor\":1}",
        b"{\"limit\":-1}",
    ] {
        assert!(shared().execute(13, 0, bytes).is_err());
    }
    let mut seed = 0x9e3779b97f4a7c15u64;
    for n in 0..4000 {
        let mut bytes = vec![0; n % 128];
        for b in &mut bytes {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            *b = seed as u8;
        }
        let reply = flex_runtime::abi::run(shared().instance(), 13, 0, &bytes);
        assert!(reply.2.len() <= flex_runtime::resources::current().bootstrap.result_bytes);
    }
    shared().execute(7, host, b"").unwrap();
    let final_rows = scan();
    assert!(!final_rows.iter().any(|r| matches!(
        r["kind"].as_str().unwrap(),
        "context" | "request" | "handle" | "storage"
    )));
}
