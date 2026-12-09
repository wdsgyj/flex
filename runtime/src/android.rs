//! JNI_OnLoad only installs a small bridge; no broker or blocking bootstrap here.
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{JNI_ERR, JNI_VERSION_1_6, jbyteArray, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM, NativeMethod};
use std::ffi::c_void;
use std::sync::OnceLock;

extern "system" fn resource_limits(mut env: JNIEnv, _: JClass) -> jni::sys::jlongArray {
    let mut values = [0u64; 13];
    let code = unsafe { crate::resources::flex_resource_limits(values.as_mut_ptr()) };
    if code != 0 {
        let _ = env.throw_new(
            "java/lang/IllegalStateException",
            "Core resource policy unavailable",
        );
        return std::ptr::null_mut();
    }
    let Ok(array) = env.new_long_array(13) else {
        return std::ptr::null_mut();
    };
    let values = values.map(|n| n as i64);
    if env.set_long_array_region(&array, 0, &values).is_err() {
        return std::ptr::null_mut();
    }
    array.into_raw()
}

pub(crate) static VM: OnceLock<JavaVM> = OnceLock::new();

extern "system" fn instance(mut env: JNIEnv, _class: JClass) -> jbyteArray {
    match std::panic::catch_unwind(|| crate::bootstrap::shared().instance()) {
        Ok(id) => env
            .byte_array_from_slice(&id)
            .map(|a| a.into_raw())
            .unwrap_or(std::ptr::null_mut()),
        Err(_) => {
            let _ = env.throw_new(
                "java/lang/IllegalStateException",
                "Core initialization failed",
            );
            std::ptr::null_mut()
        }
    }
}

extern "system" fn command(
    mut env: JNIEnv,
    _class: JClass,
    expected: JByteArray,
    op: jint,
    handle: jlong,
    input: JString,
) -> jstring {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let id = env
            .convert_byte_array(expected)
            .ok()
            .and_then(|v| v.try_into().ok());
        let bytes: Option<String> = env.get_string(&input).ok().map(Into::into);
        let (code, handle, bytes) = match (id, bytes) {
            (Some(id), Some(s)) => crate::abi::run(id, op as u32, handle as u64, s.as_bytes()),
            _ => (1, 0, b"invalid JNI bootstrap request".to_vec()),
        };
        let data = if code == 0 {
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
        } else {
            serde_json::json!(String::from_utf8_lossy(&bytes))
        };
        env.new_string(serde_json::json!({"code":code,"handle":handle,"data":data}).to_string())
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or_else(|_| {
        let _ = env.throw_new("java/lang/IllegalStateException", "Core bridge failed");
        std::ptr::null_mut()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn JNI_OnLoad(
    vm: *mut jni::sys::JavaVM,
    _reserved: *mut c_void,
) -> jint {
    std::panic::catch_unwind(|| {
        // Never overwrite a previously installed bridge on a repeated OnLoad.
        if VM.get().is_some() {
            return JNI_ERR;
        }
        let vm = match unsafe { JavaVM::from_raw(vm) } {
            Ok(vm) => vm,
            Err(_) => return JNI_ERR,
        };
        {
            let mut env = match vm.get_env() {
                Ok(env) => env,
                Err(_) => return JNI_ERR,
            };
            let class = match env.find_class("dev/flex/runtime/NativeBridge") {
                Ok(c) => c,
                Err(_) => return JNI_ERR,
            };
            let mut methods = vec![
                NativeMethod {
                    name: "resourceLimits".into(),
                    sig: "()[J".into(),
                    fn_ptr: resource_limits as *mut c_void,
                },
                NativeMethod {
                    name: "instance".into(),
                    sig: "()[B".into(),
                    fn_ptr: instance as *mut c_void,
                },
                NativeMethod {
                    name: "command".into(),
                    sig: "([BIJLjava/lang/String;)Ljava/lang/String;".into(),
                    fn_ptr: command as *mut c_void,
                },
            ];
            methods.extend(crate::android_data::methods());
            methods.extend(crate::android_rpc::methods());
            if crate::android_rpc::install(&env, &class).is_err() {
                return JNI_ERR;
            }
            if env.register_native_methods(&class, &methods).is_err() {
                // Make rollback explicit even on VMs which registered a prefix.
                let exception = env.exception_occurred().ok();
                let _ = env.exception_clear();
                let _ = env.unregister_native_methods(&class);
                if let Some(exception) = exception
                    && !exception.is_null()
                {
                    let _ = env.throw(exception);
                }
                return JNI_ERR;
            }
        }
        if VM.set(vm).is_err() {
            return JNI_ERR;
        }
        JNI_VERSION_1_6
    })
    .unwrap_or(JNI_ERR)
}
