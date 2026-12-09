//! JNI RPC reuses JVM attachment for the native thread lifetime.
//! JVM-owned/host-attached threads remain owned by their original creator.
use crate::rpc::*;
use jni::{
    JNIEnv, NativeMethod,
    objects::{GlobalRef, JClass, JString, JValue},
    sys::{jbyteArray, jint, jlong, jlongArray},
};
use std::{ffi::c_void, sync::OnceLock};
static CLASS: OnceLock<GlobalRef> = OnceLock::new();

pub(crate) fn install(env: &JNIEnv, class: &JClass) -> jni::errors::Result<()> {
    let _ = CLASS.set(env.new_global_ref(class)?);
    Ok(())
}

unsafe extern "C" fn notify(context: u64, request: u64) {
    let Some(vm) = crate::android::VM.get() else {
        return;
    };
    // jni-rs reuses an existing attachment and detaches only its own attachments
    // at native thread exit. No guard may detach between callbacks on a DM root
    // thread or a transport worker; no JNIEnv is shared across threads.
    let Ok(mut env) = vm.attach_current_thread_as_daemon() else {
        return;
    };
    let Some(class) = CLASS.get() else {
        return;
    };
    let class: &JClass = class.as_obj().into();
    // A long-lived attachment does not have a Java native-method return to
    // clear local references. Bound each callback, including nested notifications.
    let _: jni::errors::Result<()> = env.with_local_frame(0, |env| {
        let result = env.call_static_method(
            class,
            "rpcNotify",
            "(JJ)V",
            &[
                JValue::Long(context as jlong),
                JValue::Long(request as jlong),
            ],
        );
        // Never carry a Java exception through a Dart FFI caller's ABI frame.
        if env.exception_check()? {
            env.exception_clear()?;
        }
        result.map(|_| ())
    });
    // PushLocalFrame itself can fail (e.g. OOM), before the closure executes.
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

extern "system" fn attach(_env: JNIEnv, _: JClass, context: jlong) -> jint {
    (unsafe {
        flex_rpc_attach(
            context as u64,
            notify as *const () as usize,
            context as u64,
            0,
        )
    }) as jint
}

extern "system" fn command(
    mut env: JNIEnv,
    _: JClass,
    op: jint,
    a: jlong,
    b: jlong,
    c: jlong,
    text: JString,
) -> jlongArray {
    let mut out = 0;
    let bytes: Option<String> = if text.is_null() {
        Some(String::new())
    } else {
        env.get_string(&text).ok().map(Into::into)
    };
    let code = match bytes {
        Some(s) => unsafe {
            flex_rpc(
                op as u32,
                a as u64,
                b as u64,
                c as u64,
                s.as_ptr(),
                s.len().min(u32::MAX as usize) as u32,
                &mut out,
            )
        },
        None => 25,
    };
    match env.new_long_array(2) {
        Ok(array) => {
            if env
                .set_long_array_region(&array, 0, &[code as i64, out as i64])
                .is_err()
            {
                return std::ptr::null_mut();
            }
            array.into_raw()
        }
        Err(_) => std::ptr::null_mut(),
    }
}

extern "system" fn event(env: JNIEnv, _: JClass, context: jlong, request: jlong) -> jbyteArray {
    let mut event = FlexRpcEvent::default();
    let mut method = vec![0; crate::resources::current().call.method_bytes];
    let code = unsafe {
        flex_rpc_event(
            context as u64,
            request as u64,
            &mut event,
            method.as_mut_ptr(),
            method.len() as u64,
        )
    };
    if code != 0 {
        return std::ptr::null_mut();
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&event as *const FlexRpcEvent).cast::<u8>(),
            std::mem::size_of::<FlexRpcEvent>(),
        )
    };
    let mut output = bytes[..32].to_vec();
    output.extend_from_slice(&method[..event.length as usize]);
    env.byte_array_from_slice(&output)
        .map(|a| a.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

pub(crate) fn methods() -> Vec<NativeMethod> {
    vec![
        NativeMethod {
            name: "rpcAttach".into(),
            sig: "(J)I".into(),
            fn_ptr: attach as *mut c_void,
        },
        NativeMethod {
            name: "rpc".into(),
            sig: "(IJJJLjava/lang/String;)[J".into(),
            fn_ptr: command as *mut c_void,
        },
        NativeMethod {
            name: "rpcEvent".into(),
            sig: "(JJ)[B".into(),
            fn_ptr: event as *mut c_void,
        },
    ]
}
