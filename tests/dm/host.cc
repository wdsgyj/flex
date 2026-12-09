// Test-only driver for the SDK's existing internal session policy, ABI 8.
// Export only flex_dm_test_* and Android JNI_OnLoad; all VM definitions
// remain image-local. This library stays loaded for the process life.
#include "internal/dm_session.h"
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef __ANDROID__
#include <jni.h>
#endif

static_assert(DM_ABI_VERSION == 8 && DM_PROTOCOL_VERSION == 4,
              "Update the test driver for this DM session ABI");

namespace {
struct Host {
  pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
  pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
  pthread_t thread{};
  uint64_t token = 0;
  bool ready = false, replied = false, closed = false, failed = false;
  char error[8192]{};
  int status = 0;
};
Host host;
// No host C++ standard library: the embedded DM archive owns its C++ runtime.
class Guard {
public:
  Guard() { pthread_mutex_lock(&host.lock); }
  ~Guard() { pthread_mutex_unlock(&host.lock); }
};
#ifdef __ANDROID__
JavaVM *host_vm = nullptr;
// The embedding host owns this pinned root thread. Attach before session
// startup, reuse for its entire life, and leave JVM-owned threads attached to
// their owner.
class RootAttachment {
public:
  RootAttachment() {
    if (!host_vm)
      return;
    JNIEnv *env = nullptr;
    const auto status =
        host_vm->GetEnv(reinterpret_cast<void **>(&env), JNI_VERSION_1_6);
    if (status == JNI_OK) {
      ready = true;
      return;
    }
    if (status != JNI_EDETACHED)
      return;
    JavaVMAttachArgs args{JNI_VERSION_1_6, const_cast<char *>("flex-dm-root"),
                          nullptr};
    owned = host_vm->AttachCurrentThreadAsDaemon(&env, &args) == JNI_OK;
    ready = owned;
  }
  ~RootAttachment() {
    if (owned)
      host_vm->DetachCurrentThread();
  }
  bool ready = false;

private:
  bool owned = false;
};
#endif
void fail(const char *message) {
  Guard guard;
  if (!host.failed)
    snprintf(host.error, sizeof(host.error), "%s", message);
  host.failed = true;
  pthread_cond_signal(&host.changed);
}
int32_t wake(void *, uint64_t token) {
  Guard guard;
  host.token = token;
  pthread_cond_signal(&host.changed);
  return 1;
}
int32_t current(void *) { return pthread_equal(pthread_self(), host.thread); }
void event(void *, const DmEvent *e) {
  Guard guard;
  if (e->kind == DM_EVENT_READY)
    host.ready = true;
  if (e->kind == DM_EVENT_CLOSED)
    host.closed = true;
  if (e->kind == DM_EVENT_REPLY) {
    host.replied = true;
    if (e->code != DM_OK || e->value.kind != DM_VALUE_UTF8 ||
        e->value.size != 4 || memcmp(e->value.data, "done", 4) != 0) {
      host.failed = true;
      snprintf(host.error, sizeof(host.error), "DM peer failed: %s %s",
               e->message ? e->message : "",
               e->stack_trace ? e->stack_trace : "");
    }
  }
  if (e->kind == DM_EVENT_ERROR || e->kind == DM_EVENT_UNHANDLED_EXCEPTION) {
    host.failed = true;
    snprintf(host.error, sizeof(host.error), "DM event failed: %s %s",
             e->message ? e->message : "",
             e->stack_trace ? e->stack_trace : "");
  }
  pthread_cond_signal(&host.changed);
}
void run_session(const char *path) {
  host.thread = pthread_self();
  DmExecutorOptions executor_options{};
  executor_options.struct_size = sizeof(executor_options);
  executor_options.abi_version = DM_ABI_VERSION;
  executor_options.wake = wake;
  executor_options.is_current = current;
  DmExecutor *executor = nullptr;
  DmSession *session = nullptr;
  if (dm_executor_create(&executor_options, &executor) != DM_OK) {
    fail("DM executor creation failed");
    return;
  }
  DmSessionOptions options{};
  options.struct_size = sizeof(options);
  options.abi_version = DM_ABI_VERSION;
  options.program = dm_program_get();
  options.executor = executor;
  options.startup_timeout_ms = 10000;
  options.max_pending_requests = 8;
  if (dm_session_open(&options, event, nullptr, &session) != DM_OK) {
    fail("DM session open failed");
  } else {
    bool sent = false, closing = false;
    timespec end;
    clock_gettime(CLOCK_MONOTONIC, &end);
    end.tv_sec += 75;
    for (;;) {
      uint64_t token;
      bool ready, replied, closed, failed;
      {
        Guard guard;
        timespec wake_time;
        clock_gettime(CLOCK_REALTIME, &wake_time);
        wake_time.tv_nsec += 20000000;
        wake_time.tv_sec += wake_time.tv_nsec / 1000000000;
        wake_time.tv_nsec %= 1000000000;
        if (!host.token && !host.failed && !host.closed)
          pthread_cond_timedwait(&host.changed, &host.lock, &wake_time);
        token = host.token;
        host.token = 0;
        ready = host.ready;
        replied = host.replied;
        closed = host.closed;
        failed = host.failed;
      }
      if (token)
        dm_executor_pump(token);
      if (closed)
        break;
      timespec now;
      clock_gettime(CLOCK_MONOTONIC, &now);
      if (now.tv_sec > end.tv_sec ||
          (now.tv_sec == end.tv_sec && now.tv_nsec >= end.tv_nsec)) {
        fail("DM session timed out");
        break;
      }
      if (ready && !sent && !closing) {
        sent = true;
        const auto arg = dm_value_utf8(path, strlen(path));
        if (dm_session_send(session, 1, "flex.peer", &arg, 1) != DM_OK)
          fail("DM peer submission failed");
      }
      if ((replied || failed) && !closing) {
        closing = true;
        if (dm_session_close(session) != DM_OK)
          fail("DM session close failed");
      }
    }
  }
  bool closed;
  {
    Guard guard;
    closed = host.closed;
  }
  if (closed) {
    dm_session_release(session);
    dm_executor_release(executor);
    if (dm_runtime_shutdown() != DM_OK)
      fail("DM VM cleanup failed");
  } else {
    // Keep resources alive on failure; the test runner ends the process. Never
    // destroy an executor while its VM could still invoke it.
    fail("DM session did not reach CLOSED");
  }
}
void *run(void *raw_path) {
  const char *path = static_cast<const char *>(raw_path);
#ifdef __ANDROID__
  {
    RootAttachment attachment;
    if (!attachment.ready) {
      fail("DM root thread JVM attachment failed");
    } else {
      run_session(path);
    }
  } // Detach after DM shutdown, before publishing terminal status.
#else
  run_session(path);
#endif
  Guard guard;
  free(raw_path);
  __atomic_store_n(&host.status, host.failed ? -1 : 2, __ATOMIC_RELEASE);
  return nullptr;
}
} // namespace

#ifdef __ANDROID__
extern "C" JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *) {
  host_vm = vm;
  return JNI_VERSION_1_6;
}
#endif

extern "C" int flex_dm_test_start(const char *path) {
  int expected = 0;
  if (!path || !__atomic_compare_exchange_n(&host.status, &expected, 1, false,
                                            __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
    return -1;
  char *copied = strdup(path);
  pthread_t thread;
  if (!copied || pthread_create(&thread, nullptr, run, copied) != 0) {
    free(copied);
    fail("DM root thread creation failed");
    __atomic_store_n(&host.status, -1, __ATOMIC_RELEASE);
    return -1;
  }
  pthread_detach(thread);
  return 0;
}
extern "C" int flex_dm_test_status() {
  return __atomic_load_n(&host.status, __ATOMIC_ACQUIRE);
}
extern "C" const char *flex_dm_test_error() {
  // Only read after status reports terminal failure; the error is then frozen.
  return flex_dm_test_status() == -1 ? host.error : "";
}
