use flex_runtime::abi::*;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

fn signal() -> &'static (Mutex<Vec<u64>>, Condvar) {
    static S: OnceLock<(Mutex<Vec<u64>>, Condvar)> = OnceLock::new();
    S.get_or_init(Default::default)
}

unsafe extern "C" fn notify(token: u64, user: u64) {
    assert_eq!(user, 97);
    assert_eq!(flex_task_forget(token), 1); // no self-deadlock
    // Reentry proves no lifecycle/job locks are held while notifying.
    let id = flex_runtime::bootstrap::shared().instance();
    assert_eq!(run(id, 8, 0, b"null").0, 0);
    signal().0.lock().unwrap().push(token);
    signal().1.notify_all();
}

#[test]
fn ffi_layout_validation_and_async_one_shot_callback_lifetime() {
    assert_eq!(std::mem::size_of::<FlexReply>(), 32);
    assert_eq!(std::mem::offset_of!(FlexReply, data), 16);
    assert_eq!(std::mem::size_of::<flex_runtime::rpc::FlexRpcEvent>(), 32);
    let id = flex_runtime::bootstrap::shared().instance();
    assert_eq!(run([0; 16], 8, 0, b"null").0, 19);
    let mut out = FlexReply::default();
    unsafe {
        assert_eq!(flex_runtime_info(std::ptr::null_mut()), 1);
        assert_eq!(
            flex_command(id.as_ptr(), 8, 0, std::ptr::null(), 1, &mut out),
            1
        );
        assert!(!out.data.is_null());
        flex_reply_release(&mut out);
        assert!(out.data.is_null());
        assert_eq!(out.length, 0);
        flex_reply_release(&mut out);
        flex_reply_release(std::ptr::null_mut());
        let oversized = vec![
            b' ';
            flex_runtime::resources::Config::default()
                .bootstrap
                .input_bytes
                + 1
        ];
        assert_eq!(
            flex_command(
                id.as_ptr(),
                8,
                0,
                oversized.as_ptr(),
                oversized.len() as u64,
                &mut out
            ),
            13
        );
        flex_reply_release(&mut out);
        assert_eq!(
            flex_command(id.as_ptr(), 8, 0, std::ptr::null(), 0, std::ptr::null_mut()),
            1
        );
        assert_eq!(
            flex_command(std::ptr::null(), 8, 0, std::ptr::null(), 0, &mut out),
            1
        );
        flex_reply_release(&mut out);
        assert_eq!(
            flex_command(id.as_ptr(), 8, 0, std::ptr::null(), u64::MAX, &mut out),
            1
        );
        flex_reply_release(&mut out);
        let mut token = 0;
        assert_eq!(
            flex_task_submit(
                2,
                id.as_ptr(),
                8,
                0,
                std::ptr::null(),
                0,
                None,
                0,
                &mut token
            ),
            19
        );
        assert_eq!(
            flex_task_submit(
                1,
                id.as_ptr(),
                8,
                0,
                std::ptr::null(),
                1,
                None,
                0,
                &mut token
            ),
            1
        );
        assert_eq!(
            flex_task_submit(
                1,
                id.as_ptr(),
                8,
                0,
                b"null".as_ptr(),
                4,
                Some(notify),
                97,
                &mut token
            ),
            0
        );
        let (guard, wait) = signal();
        let done = guard.lock().unwrap();
        let (done, timeout) = wait
            .wait_timeout_while(done, Duration::from_secs(3), |v| !v.contains(&token))
            .unwrap();
        assert!(!timeout.timed_out());
        drop(done);
        assert_eq!(flex_task_take(token, &mut out), 0);
        let reply = std::slice::from_raw_parts(out.data, out.length as usize);
        assert!(serde_json::from_slice::<serde_json::Value>(reply).is_ok());
        flex_reply_release(&mut out);
        assert_eq!(flex_task_take(token, &mut out), 18);
        assert_eq!(flex_task_forget(token), 0);
        assert_eq!(flex_task_take(token, &mut out), 17);
        assert_eq!(flex_task_forget(token), 0);
    }
}
