//! Foreign ABI semantics, lifetime and reentry through the actual exported API.
use flex_runtime::{
    abi::flex_runtime_info,
    data::{self, abi::*},
};
use std::{
    ptr::null,
    sync::atomic::{AtomicU64, Ordering},
};

fn key(k: &str) -> FlexSelect {
    FlexSelect {
        key: k.as_ptr(),
        key_length: k.len() as u64,
        index: 0,
        mode: 1,
        reserved: 0,
    }
}

fn own() -> FlexSelect {
    FlexSelect {
        key: null(),
        key_length: 0,
        index: 0,
        mode: 0,
        reserved: 0,
    }
}

static SAVED: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn child(t: u64, _: u64) -> u32 {
    let bytes = b"owned";
    unsafe { flex_builder_string(t, &key("s"), bytes.as_ptr(), bytes.len() as u64) }
}

unsafe extern "C" fn build(t: u64, _: u64) -> u32 {
    SAVED.store(t, Ordering::Relaxed);
    let a = unsafe { flex_builder_int64(t, &key("i"), i64::MIN) };
    if a != 0 {
        return a;
    }
    unsafe { flex_builder_container(t, &key("child"), 6, Some(child), 0) }
}

unsafe extern "C" fn duplicate(t: u64, _: u64) -> u32 {
    let _ = unsafe { flex_builder_null(t, &key("k")) };
    let _ = unsafe { flex_builder_int64(t, &key("k"), 42) };
    0 // swallowed edit errors must still abort the entire transaction
}

unsafe extern "C" fn invalid_utf8(t: u64, _: u64) -> u32 {
    let _ = unsafe { flex_builder_string(t, &key("k"), [255].as_ptr(), 1) };
    0
}

unsafe extern "C" fn invalid_bool(t: u64, _: u64) -> u32 {
    let _ = unsafe { flex_builder_bool(t, &key("k"), 2) };
    0
}

unsafe extern "C" fn wrong_thread(t: u64, _: u64) -> u32 {
    let code = std::thread::spawn(move || unsafe { flex_builder_null(t, &key("cross")) })
        .join()
        .unwrap_or(16);
    if code == 27 {
        unsafe { flex_builder_bool(t, &key("ok"), 1) }
    } else {
        29
    }
}

unsafe extern "C" fn parent_during_child(t: u64, parent: u64) -> u32 {
    let _ = unsafe { flex_builder_null(parent, &key("bad")) };
    unsafe { flex_builder_null(t, &key("child")) }
}

unsafe extern "C" fn suspended(t: u64, _: u64) -> u32 {
    let _ = unsafe { flex_builder_container(t, &key("c"), 6, Some(parent_during_child), t) };
    0
}

unsafe extern "C" fn aborted(_: u64, _: u64) -> u32 {
    99
}

unsafe extern "C" fn empty(_: u64, _: u64) -> u32 {
    0
}

#[test]
fn abi_handles_borrowed_storage_reentry_and_validation() {
    unsafe {
        assert_eq!(std::mem::size_of::<FlexDataLimits>(), 32);
        assert_eq!(std::mem::size_of::<FlexSelect>(), 32);
        assert_eq!(std::mem::size_of::<FlexDataInfo>(), 72);
        let mut id = [0; 16];
        assert_eq!(flex_runtime_info(id.as_mut_ptr()), 0);
        let mut h = 0;
        assert_eq!(
            flex_data_build(1, id.as_ptr(), 6, null(), Some(build), 0, &mut h),
            0
        );
        assert_ne!(h, 0);
        assert_eq!(
            flex_builder_null(SAVED.load(Ordering::Relaxed), &key("late")),
            27
        );
        let mut info = FlexDataInfo::default();
        assert_eq!(flex_data_info(h, &mut info), 0);
        assert_eq!(info.kind, 6);
        assert_eq!(info.length, 2);
        assert!(info.capacity >= info.byte_length);
        let owner = info.owner;
        let snapshot = flex_runtime::bootstrap::shared()
            .execute(8, 0, b"null")
            .unwrap()
            .data;
        assert_eq!(snapshot["data"]["handle_count"], 1);
        assert_eq!(snapshot["data"]["storage_count"], 1);
        assert_eq!(snapshot["data"]["handles"][0]["owner"], owner);
        let mut i = 9;
        assert_eq!(flex_data_int64(h, &key("i"), &mut i), 0);
        assert_eq!(i, i64::MIN);
        i = 9;
        assert_eq!(flex_data_int64(h, &key("missing"), &mut i), 23);
        assert_eq!(i, 0);
        let mut f = 9.0;
        assert_eq!(flex_data_float64(h, &key("i"), &mut f), 22);
        assert_eq!(f, 0.0);
        let mut typ = 99;
        assert_eq!(flex_data_type(h, &key("child"), &mut typ), 0);
        assert_eq!(typ, 6);
        let mut c = 0;
        assert_eq!(flex_data_child(h, &key("child"), 6, &mut c), 0);
        let mut string = 0;
        assert_eq!(flex_data_child(c, &key("s"), 4, &mut string), 0);
        let mut retained = 0;
        assert_eq!(flex_data_retain(h, &mut retained), 0);
        assert_ne!(h, retained);
        assert_eq!(flex_data_release(h), 0);
        assert_eq!(flex_data_release(h), 0);
        assert_eq!(flex_data_info(h, &mut info), 17);
        assert!(info.bytes.is_null());
        assert_eq!(info.owner, 0);
        assert_eq!(flex_data_info(retained, &mut info), 0);
        assert_eq!(info.owner, owner);
        assert_eq!(flex_data_release(retained), 0);
        assert_eq!(flex_data_release(c), 0);
        assert_eq!(flex_data_info(string, &mut info), 0);
        assert_eq!(info.owner, owner);
        assert_eq!(
            std::slice::from_raw_parts(info.bytes.add(info.offset as usize), info.length as usize),
            b"owned"
        );
        // Read concurrently through independently retained handles, then finalize.
        let mut threads = Vec::new();
        for _ in 0..8 {
            let mut h = 0;
            assert_eq!(flex_data_retain(string, &mut h), 0);
            threads.push(std::thread::spawn(move || {
                let mut i = FlexDataInfo::default();
                let code = flex_data_info(h, &mut i);
                let owner = i.owner;
                flex_data_finalizer(h as usize as *mut std::ffi::c_void);
                (code, owner)
            }));
        }
        assert_eq!(flex_data_release(string), 0);
        for thread in threads {
            assert_eq!(thread.join().unwrap(), (0, owner));
        }
        for (cb, expected) in [
            (duplicate as BuildCallback, 26),
            (invalid_utf8, 25),
            (invalid_bool, 20),
            (suspended, 28),
            (aborted, 29),
        ] {
            h = 999;
            assert_eq!(
                flex_data_build(1, id.as_ptr(), 6, null(), Some(cb), 0, &mut h),
                expected
            );
            assert_eq!(h, 0);
        }
        assert_eq!(
            flex_data_build(1, id.as_ptr(), 6, null(), Some(wrong_thread), 0, &mut h),
            0
        );
        flex_data_release(h);
        assert_eq!(
            flex_data_build(99, id.as_ptr(), 6, null(), Some(empty), 0, &mut h),
            19
        );
        assert_eq!(h, 0);
        assert_eq!(
            flex_data_build(1, [0; 16].as_ptr(), 6, null(), Some(empty), 0, &mut h),
            19
        );
        assert_eq!(
            flex_data_build(1, id.as_ptr(), 1, null(), Some(empty), 0, &mut h),
            22
        );
        assert_eq!(
            flex_data_build(1, id.as_ptr(), 6, null(), None, 0, &mut h),
            20
        );
        assert_eq!(
            flex_data_build(
                1,
                id.as_ptr(),
                6,
                null(),
                Some(empty),
                0,
                std::ptr::null_mut()
            ),
            1
        );
        let root = data::build_map(data::Limits::default(), |m| m.put_int64("x", 42)).unwrap();
        let bytes = root.wire_bytes();
        assert_eq!(
            flex_data_import(
                1,
                id.as_ptr(),
                bytes.as_ptr(),
                bytes.len() as u64,
                null(),
                6,
                &mut h
            ),
            0
        );
        assert_eq!(flex_data_int64(h, &key("x"), &mut i), 0);
        assert_eq!(i, 42);
        let mut k = 0;
        assert_eq!(flex_data_key(h, 0, &mut k), 0);
        flex_data_release(k);
        let s = FlexSelect {
            reserved: 1,
            ..key("x")
        };
        assert_eq!(flex_data_int64(h, &s, &mut i), 20);
        assert_eq!(i, 0);
        assert_eq!(flex_data_type(h, null(), &mut typ), 20);
        assert_eq!(typ, 0);
        assert_eq!(flex_data_child(h, &own(), 2, &mut k), 22);
        assert_eq!(k, 0);
        flex_data_release(h);
        for (ptr, n, expected) in [(null(), 1, 20), (null(), u64::MAX, 13), (null(), 0, 20)] {
            h = 999;
            assert_eq!(
                flex_data_import(1, id.as_ptr(), ptr, n, null(), 6, &mut h),
                expected
            );
            assert_eq!(h, 0);
        }
        let l = FlexDataLimits {
            max_bytes: 16 << 20,
            max_work: 64 << 20,
            max_depth: 64,
            max_elements: 1_000_000,
            reserved: 1,
        };
        assert_eq!(
            flex_data_import(
                1,
                id.as_ptr(),
                bytes.as_ptr(),
                bytes.len() as u64,
                &l,
                6,
                &mut h
            ),
            20
        );
        // Table is bounded; rejection and stale-handle reuse cannot revive old tokens.
        let mut handles = Vec::new();
        let mut rejected = false;
        for _ in 0..4097 {
            let code = flex_data_build(1, id.as_ptr(), 6, null(), Some(empty), 0, &mut h);
            if code == 13 {
                assert_eq!(h, 0);
                rejected = true;
                break;
            }
            assert_eq!(code, 0);
            handles.push(h);
        }
        assert!(rejected);
        for h in handles {
            assert_eq!(flex_data_release(h), 0);
        }
        let final_snapshot = flex_runtime::bootstrap::shared()
            .execute(8, 0, b"null")
            .unwrap()
            .data;
        assert_eq!(final_snapshot["data"]["handle_count"], 0);
        assert_eq!(final_snapshot["data"]["storage_count"], 0);
        // A retained diagnostic JSON result must not retain the Owner.
        assert_eq!(snapshot["data"]["handle_count"], 1);
    }
}
