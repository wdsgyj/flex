package dev.flex.flex_acceptance

import android.app.Service
import android.content.Intent
import android.util.Log
import dev.flex.runtime.*
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.collect
import org.json.JSONObject

/** Independent Core instance, private to the App UID. */
class RemoteRpcService : Service() {
    companion object {
        private val running = java.util.concurrent.atomic.AtomicBoolean()
    }

    private var flex: Flex? = null
    private var registration: Registration? = null

    @Volatile private var reverse: FlexConnection? = null
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): android.os.IBinder {
        onStartCommand(intent, 0, 0)
        return android.os.Binder()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (!running.compareAndSet(false, true)) return START_NOT_STICKY
        scope.launch {
            try {
                BootstrapBinding()
                    .command(1, input = JSONObject(intent!!.getStringExtra("config")!!))

                val f = Flex()
                flex = f
                registration =
                    f.registerCall("remote.rpc") { call ->
                        when (call.method) {
                            "echo" -> call.args
                            "throw" -> throw IllegalStateException("unexpected remote")
                            "customError" ->
                                throw FlexRpcFailure(
                                    9001,
                                    "remote business reason",
                                    "origin-remote:42",
                                )
                            else -> throw FlexRpcFailure.unknownMethod
                        }
                    }

                f.registerStream("remote.stream", scope) { call, output ->
                    if (call.method == "throw")
                        throw FlexRpcFailure(9004, "stream remote failure", "stream-origin:42")
                    if (call.method == "hold") {
                        delay(30000)
                        return@registerStream
                    }
                    if (call.method == "reverse") {
                        val stream = f.lookup("dart.stream").openStream("normal", call.args)
                        var count = 0L
                        stream.messages.collect { count++ }
                        stream.awaitDone()
                        output.send(f.buildMap { it.putInt64("count", count) })
                    } else {
                        repeat(3) { output.send(call.args) }
                    }
                }
                f.registerCall("remote.keep", scope) { call ->
                    when (call.method) {
                        "identity" ->
                            f.buildMap { it.putInt64("pid", android.os.Process.myPid().toLong()) }
                        "validationPolicy" -> {
                            check(intent!!.getBooleanExtra("benchmark", false))
                            val data =
                                (BootstrapBinding().command(14).data as JSONObject).getJSONObject(
                                    "data"
                                )
                            f.buildMap {
                                it.putBool("validate_data", data.getBoolean("validate_data"))
                            }
                        }
                        "collect" -> {
                            check(intent!!.getBooleanExtra("benchmark", false))
                            System.gc()
                            delay(20)
                            val data =
                                (BootstrapBinding().command(8).data as JSONObject).getJSONObject(
                                    "data"
                                )
                            f.buildMap {
                                it.putInt64("handles", data.getLong("handle_count"))
                                it.putInt64("capacity", data.getLong("capacity"))
                            }
                        }
                        "echo" -> call.args
                        "throwAsync" -> {
                            delay(1)
                            throw IllegalArgumentException("async remote failure")
                        }
                        "forwardError" -> reverse!!.call("throw", call.args)
                        "async" -> {
                            delay(100)
                            call.args
                        }
                        "prepare" -> {
                            reverse = f.lookup("dart.remote")
                            call.args
                        }
                        "roundtrip" -> reverse!!.call("async", call.args)
                        "verify" -> {
                            verify(call.args)
                            call.args
                        }
                        "withdraw" -> {
                            registration!!.unregister()
                            registration = null
                            call.args
                        }
                        "replace" -> {
                            registration = f.registerCall("remote.rpc") { it.args }
                            call.args
                        }
                        "die" -> {
                            android.os.Process.killProcess(android.os.Process.myPid())
                            awaitCancellation()
                        }
                        else -> throw FlexRpcFailure.unknownMethod
                    }
                }
            } catch (error: Throwable) {
                Log.e("FlexAcceptance", "FLEX_REMOTE_FAIL", error)
            }
        }
        return START_NOT_STICKY
    }

    private suspend fun error(code: Int, action: suspend () -> Any?) {
        try {
            action()
            error("Expected $code")
        } catch (e: Exception) {
            var t: Throwable = e
            while (t.cause != null) t = t.cause!!
            check(t is FlexRpcFailure && t.code == code) { "Expected $code got $t" }
        }
    }

    private suspend fun verify(args: FlexMap) {
        val conn = reverse!!
        for (method in listOf("echo", "async")) check(conn.call(method, args).getInt64("n") == 42L)
        error(35) { conn.call("unknown", args) }
        error(32) { conn.call("async", args, timeoutMillis = 1) }
        coroutineScope {
            val pending = async(start = CoroutineStart.UNDISPATCHED) { conn.call("async", args) }
            pending.cancelAndJoin()
            check(pending.isCancelled)
        }
    }
}
