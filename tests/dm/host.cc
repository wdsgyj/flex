// Test-only driver for the SDK's existing internal session policy, ABI 8.
// Export only the three flex_dm_test_* functions; all VM definitions remain
// local to this Mach-O image. This library stays loaded for the process life.
#include "internal/dm_session.h"
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <mutex>
#include <string>
#include <thread>

static_assert(DM_ABI_VERSION == 8 && DM_PROTOCOL_VERSION == 4,
              "Update the test driver for this DM session ABI");

namespace {
struct Host {
  std::mutex lock;
  std::condition_variable changed;
  std::thread::id thread;
  uint64_t token = 0;
  bool ready = false, replied = false, closed = false, failed = false;
  std::string error;
  std::atomic<int> status{0};
};
Host host;
void fail(const std::string& message) {
  std::lock_guard<std::mutex> guard(host.lock);
  if (!host.failed) host.error = message;
  host.failed = true;
  host.changed.notify_one();
}
int32_t wake(void*, uint64_t token) {
  std::lock_guard<std::mutex> guard(host.lock);
  host.token = token;
  host.changed.notify_one();
  return 1;
}
int32_t current(void*) { return std::this_thread::get_id() == host.thread; }
void event(void*, const DmEvent* e) {
  std::lock_guard<std::mutex> guard(host.lock);
  if (e->kind == DM_EVENT_READY) host.ready = true;
  if (e->kind == DM_EVENT_CLOSED) host.closed = true;
  if (e->kind == DM_EVENT_REPLY) {
    host.replied = true;
    if (e->code != DM_OK || e->value.kind != DM_VALUE_UTF8 ||
        e->value.size != 4 || std::memcmp(e->value.data, "done", 4) != 0) {
      host.failed = true;
      host.error = std::string("DM peer failed: ") + (e->message ? e->message : "") +
                   " " + (e->stack_trace ? e->stack_trace : "");
    }
  }
  if (e->kind == DM_EVENT_ERROR || e->kind == DM_EVENT_UNHANDLED_EXCEPTION) {
    host.failed = true;
    host.error = std::string("DM event failed: ") + (e->message ? e->message : "") +
                 " " + (e->stack_trace ? e->stack_trace : "");
  }
  host.changed.notify_one();
}
void run(std::string path) {
  host.thread = std::this_thread::get_id();
  DmExecutorOptions executor_options{};
  executor_options.struct_size = sizeof(executor_options);
  executor_options.abi_version = DM_ABI_VERSION;
  executor_options.wake = wake;
  executor_options.is_current = current;
  DmExecutor* executor = nullptr;
  DmSession* session = nullptr;
  if (dm_executor_create(&executor_options, &executor) != DM_OK) {
    fail("DM executor creation failed");
    host.status.store(-1, std::memory_order_release);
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
    const auto end = std::chrono::steady_clock::now() + std::chrono::seconds(75);
    for (;;) {
      uint64_t token;
      bool ready, replied, closed, failed;
      {
        std::unique_lock<std::mutex> guard(host.lock);
        host.changed.wait_for(guard, std::chrono::milliseconds(20));
        token = host.token;
        host.token = 0;
        ready = host.ready;
        replied = host.replied;
        closed = host.closed;
        failed = host.failed;
      }
      if (token) dm_executor_pump(token);
      if (closed) break;
      if (std::chrono::steady_clock::now() >= end) {
        fail("DM session timed out");
        break;
      }
      if (ready && !sent && !closing) {
        sent = true;
        const auto arg = dm_value_utf8(path.data(), path.size());
        if (dm_session_send(session, 1, "flex.peer", &arg, 1) != DM_OK)
          fail("DM peer submission failed");
      }
      if ((replied || failed) && !closing) {
        closing = true;
        if (dm_session_close(session) != DM_OK) fail("DM session close failed");
      }
    }
  }
  bool closed;
  {
    std::lock_guard<std::mutex> guard(host.lock);
    closed = host.closed;
  }
  if (closed) {
    dm_session_release(session);
    dm_executor_release(executor);
    if (dm_runtime_shutdown() != DM_OK) fail("DM VM cleanup failed");
  } else {
    // Keep resources alive on failure; the test runner ends the process. Never
    // destroy an executor while its VM could still invoke it.
    fail("DM session did not reach CLOSED");
  }
  std::lock_guard<std::mutex> guard(host.lock);
  host.status.store(host.failed ? -1 : 2, std::memory_order_release);
}
}  // namespace

extern "C" int flex_dm_test_start(const char* path) {
  int expected = 0;
  if (!path || !host.status.compare_exchange_strong(expected, 1)) return -1;
  std::thread(run, std::string(path)).detach();
  return 0;
}
extern "C" int flex_dm_test_status() {
  return host.status.load(std::memory_order_acquire);
}
extern "C" const char* flex_dm_test_error() {
  // Only read after status reports terminal failure; the error is then frozen.
  return host.status.load(std::memory_order_acquire) == -1 ? host.error.c_str() : "";
}
