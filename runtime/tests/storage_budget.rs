//! Real builders and published Views share one capacity budget; rejection cannot
//! invalidate existing data or leave temporary construction capacity charged.
use flex_runtime::{
    bootstrap::shared,
    data::{self, Error, Limits},
};
use serde_json::json;

#[test]
fn delayed_owners_bound_building_and_active_capacity() {
    let config = json!({"realm":"storage.budget","role":"host","backend":"local","credential":vec![91;32],
        "resources":{"storage":{"budget_bytes":1<<20,"session_bytes":512<<10,"idle_bytes":0}}});
    let host = shared()
        .execute(1, 0, config.to_string().as_bytes())
        .unwrap()
        .handle;
    let root = data::build_map(Limits::default(), |m| {
        m.put_map("child", |m| m.put_bytes("bytes", &vec![0x55; 65536]))
    })
    .unwrap();
    let child = root.get_map("child").unwrap();
    drop(root);
    let baseline = shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"]
        .as_u64()
        .unwrap();
    for _ in 0..20 {
        let result = data::build_map(Limits::default(), |m| {
            m.put_bytes("too-large", &vec![0; 2 << 20])
        });
        assert!(matches!(result, Err(Error::ResourceExhausted)));
        assert_eq!(
            shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"],
            baseline
        );
        assert!(
            child
                .get_bytes("bytes")
                .unwrap()
                .as_slice()
                .iter()
                .all(|b| *b == 0x55)
        );
    }
    // Small scalar wire values still need descriptor/key-table memory while
    // building. Reject that metadata pressure before publishing a partial Map.
    let high_cardinality = data::build_map(Limits::default(), |m| {
        for n in 0..20000 {
            m.put_int64(&format!("k{n}"), n)?;
        }
        Ok(())
    });
    assert!(matches!(high_cardinality, Err(Error::ResourceExhausted)));
    assert_eq!(
        shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"],
        baseline
    );
    let numeric = data::build_map(Limits::default(), |m| {
        m.put_int64_list("values", &vec![1; 100000])
    });
    assert!(matches!(numeric, Err(Error::ResourceExhausted)));
    assert_eq!(
        shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"],
        baseline
    );
    // Long-lived owners apply pressure; ending them restores admission capacity.
    let mut held = Vec::new();
    while let Ok(map) =
        data::build_map(Limits::default(), |m| m.put_bytes("bytes", &vec![3; 65536]))
    {
        held.push(map);
    }
    assert!(!held.is_empty());
    assert!(held.len() < 16);
    held.clear();
    assert!(data::build_map(Limits::default(), |m| m.put_bytes("bytes", &vec![3; 65536])).is_ok());
    drop(child);
    assert_eq!(
        shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"],
        0
    );
    shared().execute(7, host, b"").unwrap();
}
