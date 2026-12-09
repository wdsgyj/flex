//! JNI only builds/imports owners. Read access remains in the language's bounded
//! read-only buffer, with no JNI calls or retained child handles per getter.
use crate::data::abi::*;
use jni::{
    JNIEnv, NativeMethod,
    objects::{JByteArray, JClass, JLongArray, JThrowable, JValue},
    sys::{jint, jlong, jobject},
};
use std::{ffi::c_void, ptr::null};

fn failure(env: &mut JNIEnv, code: u32) {
    if let Ok(e) = env.new_object(
        "dev/flex/runtime/FlexFailure",
        "(I)V",
        &[JValue::Int(code as i32)],
    ) {
        let _ = env.throw(JThrowable::from(e));
    }
}

fn guard<T: Default>(env: &mut JNIEnv, f: impl FnOnce(&mut JNIEnv) -> Result<T, u32>) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(env))) {
        Ok(Ok(v)) => v,
        Ok(Err(code)) => {
            failure(env, code);
            T::default()
        }
        Err(_) => {
            failure(env, 16);
            T::default()
        }
    }
}

fn bytes(env: &JNIEnv, input: &JByteArray) -> Result<Vec<u8>, u32> {
    if input.is_null() {
        return Err(20);
    }
    if env.get_array_length(input).map_err(|_| 20u32)? as usize
        > crate::resources::current().data.max_bytes
    {
        return Err(13);
    }
    env.convert_byte_array(input).map_err(|_| 20)
}

extern "system" fn read(mut env: JNIEnv, _: JClass, kind: jint, input: JByteArray) -> jlong {
    guard(&mut env, |env| {
        let bytes = bytes(env, &input)?;
        let mut handle = 0;
        let id = crate::bootstrap::shared().instance();
        let code = unsafe {
            flex_data_import(
                1,
                id.as_ptr(),
                bytes.as_ptr(),
                bytes.len() as u64,
                null(),
                kind as u32,
                &mut handle,
            )
        };
        if code == 0 {
            Ok(handle as jlong)
        } else {
            Err(code)
        }
    })
}

extern "system" fn buffer(mut env: JNIEnv, _: JClass, handle: jlong) -> jobject {
    guard(&mut env, |env| {
        let mut info = FlexDataInfo::default();
        let code = unsafe { flex_data_info(handle as u64, &mut info) };
        if code != 0 {
            return Err(code);
        }
        unsafe { env.new_direct_byte_buffer(info.bytes.cast_mut(), info.byte_length as usize) }
            .map(|b| b.into_raw())
            .map_err(|_| 16)
    })
}

extern "system" fn release(_env: JNIEnv, _: JClass, handle: jlong) {
    let _ = flex_data_release(handle as u64);
}

extern "system" fn writer_begin(
    mut env: JNIEnv,
    _: JClass,
    kind: jint,
    initial_capacity: jint,
    state: JLongArray,
) -> jobject {
    guard(&mut env, |env| {
        if env.get_array_length(&state).map_err(|_| 20u32)? != 2 {
            return Err(20);
        }
        if initial_capacity <= 0 {
            return Err(20);
        }
        let mut info = crate::data::writer::FlexWriteBuffer::default();
        let id = crate::bootstrap::shared().instance();
        let code = unsafe {
            crate::data::writer::flex_writer_begin(
                crate::abi::VERSION,
                id.as_ptr(),
                kind as u32,
                null(),
                initial_capacity as u64,
                &mut info,
            )
        };
        if code != 0 {
            return Err(code);
        }
        let result = (|| {
            env.set_long_array_region(&state, 0, &[info.token as jlong, info.metadata as jlong])
                .map_err(|_| 16u32)?;
            unsafe { env.new_direct_byte_buffer(info.bytes, info.capacity as usize) }
                .map(|b| b.into_raw())
                .map_err(|_| 16u32)
        })();
        if result.is_err() {
            crate::data::writer::flex_writer_abort(info.token);
        }
        result
    })
}

extern "system" fn writer_reserve(
    mut env: JNIEnv,
    _: JClass,
    token: jlong,
    bytes: jint,
    metadata: jint,
) -> jobject {
    guard(&mut env, |env| {
        let mut info = crate::data::writer::FlexWriteBuffer::default();
        let code = unsafe {
            crate::data::writer::flex_writer_reserve(
                token as u64,
                bytes as u64,
                metadata as u64,
                &mut info,
            )
        };
        if code != 0 {
            return Err(code);
        }
        unsafe { env.new_direct_byte_buffer(info.bytes, info.capacity as usize) }
            .map(|b| b.into_raw())
            .map_err(|_| 16u32)
    })
}

extern "system" fn writer_commit(mut env: JNIEnv, _: JClass, token: jlong, length: jint) -> jlong {
    guard(&mut env, |_| {
        let mut handle = 0;
        let code = unsafe {
            crate::data::writer::flex_writer_commit(token as u64, length as u64, &mut handle)
        };
        if code == 0 {
            Ok(handle as jlong)
        } else {
            Err(code)
        }
    })
}

extern "system" fn writer_abort(_env: JNIEnv, _: JClass, token: jlong) {
    crate::data::writer::flex_writer_abort(token as u64);
}

pub(crate) fn methods() -> Vec<NativeMethod> {
    [
        (
            "writerBegin",
            "(II[J)Ljava/nio/ByteBuffer;",
            writer_begin as *mut c_void,
        ),
        (
            "writerReserve",
            "(JII)Ljava/nio/ByteBuffer;",
            writer_reserve as *mut c_void,
        ),
        ("writerCommit", "(JI)J", writer_commit as *mut c_void),
        ("writerAbort", "(J)V", writer_abort as *mut c_void),
        ("dataRead", "(I[B)J", read as *mut c_void),
        (
            "dataBuffer",
            "(J)Ljava/nio/ByteBuffer;",
            buffer as *mut c_void,
        ),
        ("dataRelease", "(J)V", release as *mut c_void),
    ]
    .into_iter()
    .map(|(name, sig, fn_ptr)| NativeMethod {
        name: name.into(),
        sig: sig.into(),
        fn_ptr,
    })
    .collect()
}
