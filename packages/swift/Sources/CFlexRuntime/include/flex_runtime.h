#ifndef FLEX_RUNTIME_H
#define FLEX_RUNTIME_H
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
#define FLEX_ABI_VERSION 1u
/* Binding-only bootstrap operations. UTF-8 JSON payload with runtime-configured limits.
 * 1 bootstrap, 2 open context, 3 close context, 4 register, 5 lookup,
 * 6 unregister, 7 host shutdown, 8 internal snapshot, 9 client detach,
 * 10 publish RPC, 11 resolve RPC, 12 stop discovery, 13 read-only Debug,
 * 14 resource policy, 15 enable cross-process, 16 export private client config,
 * 17 process shutdown. open context lazily initializes local mode. Operation 1
 * explicitly initializes once (duplicates fail); 15 upgrades local in place.
 * Equal effective upgrades join one result/idempotently succeed. Conflicts fail;
 * no downgrade. Failed upgrades preserve local state. Closed Core requires an
 * explicit initialize; finalizers and passive access cannot resurrect it.
 * IDs and JSON metadata are internal and must not enter business APIs.
 * Synchronous operations MUST run off UI/isolate event threads.
 * Valid aligned storage is required; null checks cannot validate foreign memory.
 * Input buffers are borrowed only for the call, then copied for async tasks.
 */
/* Caller zero-initializes replies and returns ownership exactly once after
 * every command/take, including failures. No physical-memory release promise.
 * Never edit the returned pointer or length. Reply size is runtime-configured. */
typedef struct FlexReply {
    uint32_t code, reserved;
    uint64_t handle;
    uint8_t *data;
    uint64_t length;
} FlexReply;
uint32_t flex_runtime_abi_version(void);
uint32_t flex_runtime_info(uint8_t out_instance[16]);
uint32_t flex_command(const uint8_t expected_instance[16], uint32_t operation,
    uint64_t handle, const uint8_t *input, uint64_t length, FlexReply *out);
void flex_reply_release(FlexReply *reply);
/* Optional lifecycle tasks notify once. take transfers one dynamic reply;
 * Pending=18, unknown/forgotten=17. forget waits for callback completion and
 * must not be called from that task's callback. */
typedef void (*FlexTaskNotify)(uint64_t token, uint64_t user);
uint32_t flex_task_submit(uint32_t abi, const uint8_t expected_instance[16],
    uint32_t operation, uint64_t handle, const uint8_t *data, uint64_t length,
    FlexTaskNotify notify, uint64_t user, uint64_t *out_token);
uint32_t flex_task_take(uint64_t token, FlexReply *out);
uint32_t flex_task_forget(uint64_t token);
void flex_context_finalizer(void *token);
/* Binding-only data ABI. No business-facing ownership operations.
 * Errors: 13 budget; 17 handle; 19 ABI/instance mismatch; 20 invalid data;
 * 21 unsupported wire type; 22 type mismatch; 23 missing key; 24 index;
 * 25 UTF-8/NUL key; 26 duplicate key; 27 ended builder; 28 builder scope;
 * 29 callback aborted. Success=0. Null output=1; unexpected panic faults Core=16.
 * Kind: null=0, bool=1, int64=2, float64=3, string=4, bytes=5,
 * map=6, list=7, int64List=8, float64List=9. No numeric coercion.
 * Inputs/outputs must be valid, aligned, non-overlapping storage; input buffers
 * stay immutable during the call. Null input is allowed only for zero length.
 * Output is zeroed on failure. settings=NULL selects defaults.
 */
typedef struct FlexDataLimits {
    uint64_t max_bytes, max_work, max_elements;
    uint32_t max_depth, reserved;
} FlexDataLimits;
typedef struct FlexSelect {
    const uint8_t *key;
    uint64_t key_length, index;
    uint32_t mode, reserved; /* 0 self/append, 1 key, 2 index; unused fields=0 */
} FlexSelect;
/* Immutable backing storage, NOT a serialization of a selected subtree.
 * Offsets are into bytes; length counts collection elements or string/blob bytes.
 * Pointer is valid while a retained handle for this owner is held. Binding must
 * prevent concurrent release of its last handle during borrowed access.
 * IDs/capacity are diagnostic, not allocation/release promises. No Rust layout.
 */
typedef struct FlexDataInfo {
    const uint8_t *bytes;
    uint64_t byte_length, owner, capacity, offset, length, keys_offset;
    uint32_t kind, width, key_width, reserved;
} FlexDataInfo;
uint32_t flex_data_import(uint32_t abi, const uint8_t expected_instance[16],
    const uint8_t *bytes, uint64_t length, const FlexDataLimits *settings,
    uint32_t root_kind, uint64_t *out_handle);
/* Retain returns a distinct token; release/finalizer are idempotent. Live tokens are runtime-limited. Child tokens keep storage alive independently of their root.
 * Lookup/getters are thread-safe; finalizers never invoke foreign callbacks.
 */
uint32_t flex_data_retain(uint64_t handle, uint64_t *out_handle);
uint32_t flex_data_release(uint64_t handle);
void flex_data_finalizer(void *token);
uint32_t flex_data_info(uint64_t handle, FlexDataInfo *out);
uint32_t flex_data_type(uint64_t handle, const FlexSelect *selection, uint32_t *out);
uint32_t flex_data_child(uint64_t handle, const FlexSelect *selection, uint32_t expected_kind, uint64_t *out);
uint32_t flex_data_key(uint64_t handle, uint64_t index, uint64_t *out_string);
uint32_t flex_data_int64(uint64_t handle, const FlexSelect *selection, int64_t *out);
uint32_t flex_data_float64(uint64_t handle, const FlexSelect *selection, double *out);
uint32_t flex_data_bool(uint64_t handle, const FlexSelect *selection, uint32_t *out);
/* Builder callbacks are synchronous on the calling thread, MUST NOT unwind or
 * throw across C, and return 0 on success (any other code aborts publication).
 * Callback token is valid only in its callback, on that thread. Parent cannot
 * be used during a nested callback. Any failed edit poisons the entire build.
 * Reentry into Core is supported; no global lock is held during callbacks.
 */
typedef uint32_t (*FlexBuildCallback)(uint64_t builder, uint64_t user);
uint32_t flex_data_build(uint32_t abi, const uint8_t expected_instance[16], uint32_t root_kind,
    const FlexDataLimits *settings, FlexBuildCallback callback, uint64_t user, uint64_t *out);
uint32_t flex_builder_null(uint64_t builder, const FlexSelect *selection);
uint32_t flex_builder_bool(uint64_t builder, const FlexSelect *selection, uint32_t value);
uint32_t flex_builder_int64(uint64_t builder, const FlexSelect *selection, int64_t value);
uint32_t flex_builder_float64(uint64_t builder, const FlexSelect *selection, double value);
uint32_t flex_builder_string(uint64_t builder, const FlexSelect *selection, const uint8_t *bytes, uint64_t length);
uint32_t flex_builder_bytes(uint64_t builder, const FlexSelect *selection, const uint8_t *bytes, uint64_t length);
uint32_t flex_builder_int64_list(uint64_t builder, const FlexSelect *selection, const int64_t *values, uint64_t length);
uint32_t flex_builder_float64_list(uint64_t builder, const FlexSelect *selection, const double *values, uint64_t length);
uint32_t flex_builder_container(uint64_t builder, const FlexSelect *selection, uint32_t child_kind,
    FlexBuildCallback callback, uint64_t user);
/* Local RPC adapter ABI. Callback trampolines have process lifetime; user is
 * numeric, never a borrowed foreign object. dart=1 uses Dart_PostCObject with
 * user=SendPort.nativePort. A closed Dart port safely rejects notification.
 * op: 1 prepare registration(a=context,b=0 call/1 stream), 2 abandon(a=context,b=registration),
 * 3 drop connection(a), 4 prepare call(a=context,b=connection,c=map),
 * 5 start(a=request,b=timeout ms,text=method), 6 take(a=request),
 * 7 complete(a=request,b=error or 0,c=result/error details map borrowed), 8 cancel(a),
 * start returns out=1 for async-only remote calls, otherwise 0. Bindings must
 * not take remote results inline even if already complete.
 * 11 prepare stream(a=context,b=connection,c=map),
 * 12 configure/open(a=request,b=timeout ms,text=method), 13 start stream(a=request,text=method),
 * 14 send(a=request,c=map borrowed),15 accept(a=request),16 handoff status(a=request),
 * 17 finish stream(a=request). Only one stream handoff may be in flight (Pending=30).
 * 39 invocation mode mismatch;40 StreamClosed.
 * 9 cancellation status(a), 10 invocation acquired(a=request). Pending=30; 31 canceled,32 deadline,33 endpoint
 * gone,34 context closed,35 unknown method,36 handler failure,37 unavailable,38 outcome unknown after submission.
 * take transfers one owned data token on success. On failure, out may transfer
 * an owned error-details Map token (message:String, stackTrace:String); out=0
 * means no details. Always consume/release a nonzero out, including failures.
 * complete errors may omit details with c=0; late completion borrows only.
 * Event kind 0 empty,1 invocation (owned args),2 completion (take separately),
 * 3 retired handler (registration),4 stream invocation,5 stream data (owned args),
 * 6 accepted,7 producer stop,8 stream ready. Acquire the foreign handler before op 10.
 */
typedef struct FlexRpcEvent {
    uint64_t request, registration, args;
    uint32_t kind, length;
} FlexRpcEvent;
void flex_rpc_connection_finalizer(void *connection);
uint32_t flex_rpc_attach(uint64_t context, uintptr_t callback, uint64_t user, uint32_t dart);
uint32_t flex_rpc(uint32_t op, uint64_t a, uint64_t b, uint64_t c, const uint8_t *text, uint32_t length, uint64_t *out);
/* Method UTF-8 goes into caller storage. Insufficient capacity terminates the
 * request with ResourceExhausted; events never expose a borrowed method pointer. */
uint32_t flex_rpc_event(uint64_t context, uint64_t request, FlexRpcEvent *out,
    uint8_t *method, uint64_t capacity);

/* Binding-internal storage lease.
 * All operations and writes are confined to the thread that began the lease.
 * Only one operation/write may execute at a time. Buffers are private to the
 * binding, never user-visible. reserve may relocate: discard all old pointers
 * and views before calling it. Preserve offsets only. Commit/abort consume the
 * token; discard ALL mutable aliases before either call and never write again.
 * commit checks length/root and consumes the lease even on failure. Our builders
 * must enforce wire correctness; resources.data.validate_data enables
 * the optional full wire validation (default false for every source). A null
 * output is an argument error and does not consume. Output structs must not
 * alias writable storage. Thread exit abandons remaining leases.
 * capacity is writable initialized bytes; metadata is the reserved conservative
 * language metadata budget. Both include global admission accounting. Limits
 * default to runtime data limits; concurrency is runtime-configured.
 * On reserve failure the old byte buffer remains valid; abort after failure.
 */
typedef struct FlexWriteBuffer {
    uint64_t token;
    uint8_t *bytes;
    uint64_t capacity;
    uint64_t metadata;
} FlexWriteBuffer;
/* initial_capacity must be positive and within data/storage quotas; it reserves
 * the entire encoded root up front, including nested data. Growth is automatic. */
uint32_t flex_writer_begin(uint32_t version, const uint8_t expected_instance[16],
    uint32_t root_kind, const FlexDataLimits *limits, uint64_t initial_capacity, FlexWriteBuffer *out);
uint32_t flex_writer_reserve(uint64_t token, uint64_t bytes, uint64_t metadata, FlexWriteBuffer *out);
uint32_t flex_writer_commit(uint64_t token, uint64_t length, uint64_t *out_handle);
uint32_t flex_writer_abort(uint64_t token);

/* Binding-only immutable policy snapshot, fourteen uint64_t entries:
 * max_bytes, max_depth, max_elements, max_work, metadata_bytes,
 * initial_metadata_bytes, method_bytes, call_timeout_ms,
 * debug_default_rows, debug_default_timeout_ms, bootstrap_binding_workers, error_message_bytes, error_stack_bytes, stream_sends.
 * Capture once per builder/owner. Pre-initialization reads return defaults. */
uint32_t flex_resource_limits(uint64_t out[14]);

#ifdef __cplusplus
}
#endif
#endif
