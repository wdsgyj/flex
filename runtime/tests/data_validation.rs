//! One process policy covers publication and every data admission path.
use flex_runtime::{
    bootstrap::shared,
    data::{self, Error, FlexMap, Limits, abi::*, writer::*},
};
use serde_json::json;
use std::ptr::null;

fn used() -> u64 {
    shared().execute(8, 0, b"").unwrap().data["storage"]["capacity"]
        .as_u64()
        .unwrap()
}

unsafe fn commit(bytes: &[u8]) -> (u32, u64, u64) {
    let mut lease = FlexWriteBuffer::default();
    assert_eq!(
        unsafe { flex_writer_begin(1, shared().instance().as_ptr(), 6, null(), 256, &mut lease) },
        0
    );
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), lease.bytes, bytes.len()) };
    let mut handle = 99;
    let code = unsafe { flex_writer_commit(lease.token, bytes.len() as u64, &mut handle) };
    (code, handle, lease.token)
}

#[test]
fn default_and_explicit_data_policy_cover_all_sources_and_reclaim_leases() {
    for setting in [None, Some(false), Some(true), Some(false)] {
        let mut config = json!({"realm":"builder.policy","role":"host","backend":"local","credential":vec![62;32],
            "resources":{"storage":{"idle_bytes":0}}});
        if let Some(value) = setting {
            config["resources"]["data"] = json!({"validate_data":value});
        }
        let host = shared()
            .execute(1, 0, config.to_string().as_bytes())
            .unwrap()
            .handle;
        let validate = setting.unwrap_or(false);
        assert_eq!(
            shared().execute(14, 0, b"").unwrap().data["data"]["validate_data"],
            validate
        );
        let baseline = used();
        let root = data::build_map(Limits::default(), |m| {
            m.put_int64("value", 42)?;
            m.put_list("nested", |l| l.add_string("hello"))
        })
        .unwrap();
        assert_eq!(root.get_int64("value").unwrap(), 42);
        let wire = root.wire_bytes().to_vec();
        drop(root);
        assert_eq!(used(), baseline);
        unsafe {
            let (code, handle, token) = commit(&wire);
            assert_eq!(code, 0);
            assert_eq!(flex_writer_abort(token), 27);
            let mut info = FlexDataInfo::default();
            assert_eq!(flex_data_info(handle, &mut info), 0);
            assert_eq!(
                std::slice::from_raw_parts(info.bytes, info.byte_length as usize),
                wire
            );
            assert_eq!(flex_data_release(handle), 0);
            assert_eq!(used(), baseline);
            // Valid root metadata, malformed nested UTF-8: only a full walk finds it.
            // This deliberately bypasses our builder; never expose it to fast readers.
            for text in [b"value".as_slice(), b"hello".as_slice()] {
                let mut invalid = wire.clone();
                let index = invalid.windows(text.len()).position(|s| s == text).unwrap();
                invalid[index] = 0xff;
                let (code, handle, token) = commit(&invalid);
                assert_eq!(code, if validate { 25 } else { 0 });
                assert_eq!(flex_writer_abort(token), 27);
                if validate {
                    assert_eq!(handle, 0);
                } else {
                    assert_eq!(flex_data_release(handle), 0);
                }
                assert_eq!(used(), baseline);
                for imported in [
                    FlexMap::from_bytes(&invalid, Limits::default()),
                    FlexMap::from_owned(invalid.clone(), Limits::default()),
                ] {
                    if validate {
                        assert!(matches!(imported, Err(Error::InvalidString)));
                    } else {
                        // Admission intentionally skips nested validation; do not read.
                        drop(imported.unwrap());
                    }
                }
                let mut imported = 99;
                assert_eq!(
                    flex_data_import(
                        1,
                        shared().instance().as_ptr(),
                        invalid.as_ptr(),
                        invalid.len() as u64,
                        null(),
                        6,
                        &mut imported
                    ),
                    if validate { 25 } else { 0 }
                );
                if validate {
                    assert_eq!(imported, 0);
                } else {
                    assert_eq!(flex_data_release(imported), 0);
                }
                assert_eq!(used(), baseline);
            }
        }
        // Construction still rejects duplicate keys even when the rescan is off.
        assert!(matches!(
            data::build_map(Limits::default(), |m| {
                m.put_int64("same", 1)?;
                m.put_int64("same", 2)
            }),
            Err(Error::DuplicateKey)
        ));
        assert_eq!(used(), baseline);
        shared().execute(7, host, b"").unwrap();
    }
}
