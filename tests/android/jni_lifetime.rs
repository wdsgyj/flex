//! Exercises the production notifier on ART; unused RPC entrypoints are inert.
use jni::{
    JNIEnv, JavaVM,
    objects::{JClass, JValue},
    sys::jint,
};
use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

mod android {
    pub(crate) static VM: super::OnceLock<super::JavaVM> = super::OnceLock::new();
}

// The test invokes only notification/attachment, not the RPC state machine.
// Full RPC semantics are separately exercised by Android/DM App acceptance.
mod rpc {
    #[derive(Default)]
    #[repr(C)]
    pub struct FlexRpcEvent {
        request: u64,
        registration: u64,
        args: u64,
        kind: u32,
        pub length: u32,
    }

    pub unsafe fn flex_rpc_attach(_: u64, callback: usize, _: u64, _: u64) -> u32 {
        super::NOTIFY.store(callback, super::Ordering::SeqCst);
        0
    }

    pub unsafe fn flex_rpc(
        _: u32,
        _: u64,
        _: u64,
        _: u64,
        _: *const u8,
        _: u32,
        _: *mut u64,
    ) -> u32 {
        0
    }

    pub unsafe fn flex_rpc_event(_: u64, _: u64, _: *mut FlexRpcEvent, _: *mut u8, _: u64) -> u32 {
        0
    }
}

mod resources {
    pub struct Call {
        pub method_bytes: usize,
    }

    pub struct Limits {
        pub call: Call,
    }

    pub fn current() -> Limits {
        Limits {
            call: Call { method_bytes: 256 },
        }
    }
}

#[path = "../../runtime/src/android_rpc.rs"]
mod production;

static NOTIFY: AtomicUsize = AtomicUsize::new(0);

fn notify(request: u64) {
    let callback = NOTIFY.load(Ordering::SeqCst);
    assert_ne!(callback, 0);
    let notify: unsafe extern "C" fn(u64, u64) = unsafe { std::mem::transmute(callback) };
    unsafe { notify(1, request) };
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_flex_runtime_NativeBridge_nested(_: JNIEnv, _: JClass) {
    notify(2);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_flex_runtime_NativeBridge_run(
    mut env: JNIEnv,
    class: JClass,
) -> jint {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        android::VM.set(env.get_java_vm().unwrap()).ok().unwrap();
        production::install(&env, &class).unwrap();
        env.register_native_methods(&class, &production::methods())
            .unwrap();
        env.call_static_method(&class, "rpcAttach", "(J)I", &[JValue::Long(1)])
            .unwrap();
        let vm = android::VM.get().unwrap();
        assert_eq!(vm.threads_attached(), 0);
        let main_env = env.get_raw();
        notify(0); // Already JVM-owned: never detach or take ownership.
        assert_eq!(vm.get_env().unwrap().get_raw(), main_env);
        assert_eq!(vm.threads_attached(), 0);
        for _ in 0..3 {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(|| {
                        let vm = android::VM.get().unwrap();
                        assert!(vm.get_env().is_err());
                        notify(1); // Throws in Java; must clear it before returning over FFI.
                        let raw = vm.get_env().unwrap().get_raw();
                        for _ in 0..5000 {
                            notify(0);
                        }
                        notify(3); // Nested JNI -> native -> JNI local frames.
                        let env = vm.get_env().unwrap();
                        assert_eq!(env.get_raw(), raw);
                        assert!(!env.exception_check().unwrap());
                    })
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
            assert_eq!(vm.threads_attached(), 0, "Native thread exit must detach");
        }
        assert_eq!(vm.get_env().unwrap().get_raw(), main_env);
    }));
    if result.is_ok() { 0 } else { -1 }
}
