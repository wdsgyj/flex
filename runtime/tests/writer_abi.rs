//! Exercise the storage writer ABI, including failed admission/publication and TLS exit.
use flex_runtime::{
    bootstrap::shared,
    data::{self, Limits, abi::*, writer::*},
};
use std::ptr::null;

fn used() -> u64 {
    shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"]
        .as_u64()
        .unwrap()
}

unsafe fn begin(kind: u32) -> FlexWriteBuffer {
    let mut out = FlexWriteBuffer::default();
    assert_eq!(
        unsafe { flex_writer_begin(1, shared().instance().as_ptr(), kind, null(), 256, &mut out) },
        0
    );
    out
}

#[test]
fn private_storage_leases_are_transactional_and_thread_confined() {
    let config = serde_json::json!({"realm":"writer.budget","role":"host","backend":"local","credential":vec![61;32],
        "resources":{"storage":{"budget_bytes":1<<20,"session_bytes":512<<10,"idle_bytes":0}},"debug":{"enabled":true}});
    let host = shared()
        .execute(1, 0, config.to_string().as_bytes())
        .unwrap()
        .handle;
    let baseline = used();
    unsafe {
        assert_eq!(std::mem::size_of::<FlexWriteBuffer>(), 32);
        let mut out = FlexWriteBuffer::default();
        assert_eq!(
            flex_writer_begin(2, shared().instance().as_ptr(), 6, null(), 256, &mut out),
            19
        );
        assert_eq!(
            flex_writer_begin(1, [0; 16].as_ptr(), 6, null(), 256, &mut out),
            19
        );
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 4, null(), 256, &mut out),
            22
        );
        assert_eq!(used(), baseline);
        for capacity in [1, 256, 4096, 65536] {
            assert_eq!(
                flex_writer_begin(
                    1,
                    shared().instance().as_ptr(),
                    6,
                    null(),
                    capacity,
                    &mut out
                ),
                0
            );
            assert_eq!(out.capacity, capacity);
            let token = out.token;
            let pointer = out.bytes;
            assert_eq!(
                flex_writer_reserve(token, capacity, out.metadata, &mut out),
                0
            );
            assert_eq!(out.bytes, pointer);
            assert_eq!(out.capacity, capacity);
            assert_eq!(flex_writer_abort(token), 0);
            assert_eq!(used(), baseline);
        }
        for (capacity, code) in [(0, 20), (u64::MAX, 13), (2 << 20, 13)] {
            assert_eq!(
                flex_writer_begin(
                    1,
                    shared().instance().as_ptr(),
                    7,
                    null(),
                    capacity,
                    &mut out
                ),
                code
            );
            assert_eq!(out.token, 0);
            assert!(out.bytes.is_null());
            assert_eq!(used(), baseline);
        }
        let limits = FlexDataLimits {
            max_bytes: 1024,
            max_work: 4096,
            max_elements: 100,
            max_depth: 8,
            reserved: 0,
        };
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 6, &limits, 1025, &mut out),
            13
        );
        assert_eq!(used(), baseline);
        let root = data::build_map(Limits::default(), |m| m.put_int64("value", 42)).unwrap();
        let wire = root.wire_bytes();
        let mut lease = begin(6);
        let t = lease.token;
        assert!(!lease.bytes.is_null());
        assert!(
            std::slice::from_raw_parts(lease.bytes, lease.capacity as usize)
                .iter()
                .all(|b| *b == 0)
        );
        std::ptr::copy_nonoverlapping(wire.as_ptr(), lease.bytes, wire.len());
        let query = serde_json::json!({"action":"inspect","id":format!("writer:{t}")});
        let detail = shared()
            .execute(13, 0, query.to_string().as_bytes())
            .unwrap()
            .data;
        assert_eq!(detail["sources"][0]["data"]["resource"]["kind"], "writer");
        assert!(
            detail["sources"][0]["data"]["resource"]["links"]
                .as_array()
                .unwrap()
                .len()
                >= 3
        );
        let charged = used();
        let p = lease.bytes;
        assert_eq!(flex_writer_reserve(t, 2 << 20, 8192, &mut out), 13);
        assert!(out.bytes.is_null());
        assert_eq!(used(), charged);
        assert_eq!(std::slice::from_raw_parts(p, wire.len()), wire);
        // Thread affinity failure cannot consume or modify another thread's lease.
        assert_eq!(
            std::thread::spawn(move || {
                let mut out = FlexWriteBuffer::default();
                assert_eq!(flex_writer_abort(t), 27);
                let mut h = 1;
                assert_eq!(flex_writer_commit(t, 0, &mut h), 27);
                assert_eq!(h, 0);
                flex_writer_reserve(t, 512, 4096, &mut out)
            })
            .join()
            .unwrap(),
            27
        );
        assert_eq!(flex_writer_reserve(t, 65536, 8192, &mut lease), 0);
        assert_eq!(std::slice::from_raw_parts(lease.bytes, wire.len()), wire);
        assert!(
            std::slice::from_raw_parts(
                lease.bytes.add(wire.len()),
                lease.capacity as usize - wire.len()
            )
            .iter()
            .all(|b| *b == 0)
        );
        let before = used();
        // Real global-budget failure also rolls back a larger metadata grant.
        assert_eq!(flex_writer_reserve(t, 1 << 20, 16384, &mut out), 13);
        assert_eq!(used(), before);
        let mut h = 0;
        assert_eq!(
            flex_writer_commit(t, wire.len() as u64, null::<u64>().cast_mut()),
            1
        );
        assert_eq!(flex_writer_commit(t, wire.len() as u64, &mut h), 0);
        assert_eq!(flex_writer_abort(t), 27);
        assert_eq!(flex_writer_reserve(t, 512, 4096, &mut out), 27);
        let gone = shared()
            .execute(13, 0, query.to_string().as_bytes())
            .unwrap()
            .data;
        assert_eq!(gone["sources"][0]["data"]["gone"], true);
        // Subsequent storage activity cannot change a published owner's bytes.
        let mut info = FlexDataInfo::default();
        assert_eq!(flex_data_info(h, &mut info), 0);
        assert_eq!(
            std::slice::from_raw_parts(info.bytes, info.byte_length as usize),
            wire
        );
        let lease = begin(6);
        assert_ne!(lease.token, t);
        assert_eq!(flex_writer_abort(lease.token), 0);
        assert_eq!(
            std::slice::from_raw_parts(info.bytes, info.byte_length as usize),
            wire
        );
        // Publication-table exhaustion consumes the writer and its reservations.
        let mut handles = vec![];
        for _ in 1..4096 {
            let mut copy = 0;
            assert_eq!(flex_data_retain(h, &mut copy), 0);
            handles.push(copy);
        }
        let lease = begin(6);
        let t = lease.token;
        std::ptr::copy_nonoverlapping(wire.as_ptr(), lease.bytes, wire.len());
        let charged = used();
        let mut failed = 99;
        assert_eq!(flex_writer_commit(t, wire.len() as u64, &mut failed), 13);
        assert_eq!(failed, 0);
        assert!(used() < charged);
        assert_eq!(flex_writer_abort(t), 27);
        for copy in handles {
            assert_eq!(flex_data_release(copy), 0);
        }
        assert_eq!(flex_data_release(h), 0);
        // Malformed wire, root mismatch and out-of-bounds length consume leases.
        for (kind, len, copy, code) in [
            (6, 1, false, 20),
            (7, wire.len(), true, 22),
            (6, 257, false, 20),
        ] {
            let lease = begin(kind);
            if copy {
                std::ptr::copy_nonoverlapping(wire.as_ptr(), lease.bytes, wire.len());
            }
            let mut h = 1;
            assert_eq!(flex_writer_commit(lease.token, len as u64, &mut h), code);
            assert_eq!(h, 0);
            assert_eq!(flex_writer_abort(lease.token), 27);
        }
        drop(root);
        assert_eq!(used(), baseline);
        // Begin rejection under real budget pressure, followed by recovery.
        let mut lease = begin(6);
        assert_eq!(
            flex_writer_reserve(lease.token, (1 << 20) - 8192, 4096, &mut out),
            0
        );
        let t = lease.token;
        let before = used();
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut lease),
            13
        );
        assert_eq!(used(), before);
        assert_eq!(flex_writer_abort(t), 0);
        assert_eq!(used(), baseline);
        // Unfinished leases are reclaimed on native-thread exit.
        std::thread::spawn(|| {
            let _ = begin(6);
        })
        .join()
        .unwrap();
        assert_eq!(used(), baseline);
        let mut tokens = vec![];
        for _ in 0..128 {
            tokens.push(begin(6).token);
        }
        assert_eq!(
            flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut out),
            13
        );
        for t in tokens {
            assert_eq!(flex_writer_abort(t), 0);
        }
        assert_eq!(used(), baseline);
    }
    shared().execute(7, host, b"").unwrap();
}
