package dev.flex.flex_acceptance

import dev.flex.runtime.BootstrapBinding
import dev.flex.runtime.Flex
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.BasicMessageChannel
import io.flutter.plugin.common.BinaryCodec
import io.flutter.plugin.common.MethodChannel
import java.nio.ByteBuffer
import java.security.SecureRandom
import kotlinx.coroutines.*
import org.json.JSONArray
import org.json.JSONObject

/** Same fixtures through MethodChannel, in-process JNI and a private remote process. */
internal object RpcBenchmark {
    private var flex: Flex? = null
    private var reverse: dev.flex.runtime.FlexConnection? = null
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private var service: android.content.ServiceConnection? = null

    fun close(context: android.content.Context) {
        service?.let { context.unbindService(it) }
        service = null
    }

    fun install(engine: FlutterEngine, trial: Int, context: android.content.Context) {
        val messenger = engine.dartExecutor.binaryMessenger
        val config =
            JSONObject()
                .put("realm", "flex.benchmark")
                .put("role", "host")
                .put("backend", "abstract")
                .put(
                    "resources",
                    JSONObject()
                        .put(
                            "storage",
                            JSONObject()
                                .put("budget_bytes", 512.shl(20))
                                .put("session_bytes", 128.shl(20)),
                        ),
                )
                .put(
                    "credential",
                    JSONArray(
                        ByteArray(32)
                            .also { SecureRandom().nextBytes(it) }
                            .map { it.toInt() and 255 }
                    ),
                )
        scope.launch {
            try {
                BootstrapBinding().command(1, input = config)
                val runtime = Flex()
                flex = runtime
                runtime.register("bench.local") { call ->
                    check(call.args.getInt64("n") == 42L)
                    call.args
                }
                runtime.registerAsync("bench.reverse", scope) { call ->
                    if (call.method == "prepare") {
                        reverse = runtime.lookup("dart.remote")
                        call.args
                    } else reverse!!.call("echo", call.args)
                }
                // Binding owns only test service lifetime. Payloads still use Flex RPC,
                // never Binder. Started-only services can be stopped behind keyguard.
                val connection =
                    object : android.content.ServiceConnection {
                        override fun onServiceConnected(
                            name: android.content.ComponentName,
                            binder: android.os.IBinder,
                        ) {}

                        override fun onServiceDisconnected(name: android.content.ComponentName) {}
                    }
                val intent =
                    android.content
                        .Intent(context, RemoteRpcService::class.java)
                        .putExtra(
                            "config",
                            JSONObject(config.toString()).put("role", "client").toString(),
                        )
                        .putExtra("benchmark", true)
                check(
                    context.bindService(
                        intent,
                        connection,
                        android.content.Context.BIND_AUTO_CREATE,
                    )
                )
                service = connection
            } catch (error: Throwable) {
                android.util.Log.e("FlexAcceptance", "FLEX_BENCHMARK_FAIL", error)
            }
        }
        MethodChannel(messenger, "flex.bench.method").setMethodCallHandler { call, reply ->
            when (call.method) {
                "report" -> {
                    try {
                        val directory = checkNotNull(context.getExternalFilesDir(null))
                        val pending = java.io.File(directory, "rpc-benchmark.json.pending")
                        pending.writeText(call.arguments as String, Charsets.UTF_8)
                        check(pending.renameTo(java.io.File(directory, "rpc-benchmark.json")))
                        reply.success(null)
                    } catch (error: Exception) {
                        reply.error("report", error.toString(), null)
                    }
                }

                "caseBoundary" -> {
                    // Test-only heap reset between cases, never in timed operations.
                    // Kotlin PhantomReferences alone do not account for Rust memory.
                    System.gc()
                    engine.dartExecutor.notifyLowMemoryWarning()
                    reply.success(null)
                }

                "trial" -> reply.success(trial)
                "processId" -> reply.success(android.os.Process.myPid())
                "metrics" ->
                    reply.success(
                        mapOf(
                            "native_live_bytes" to android.os.Debug.getNativeHeapAllocatedSize(),
                            "native_allocated_bytes" to android.os.Debug.getNativeHeapSize(),
                        )
                    )

                else -> {
                    val args = call.arguments as? Map<*, *>
                    if ((args?.get("n") as? Number)?.toLong() == 42L) reply.success(args)
                    else reply.error("fixture", null, null)
                }
            }
        }
        BasicMessageChannel(messenger, "flex.bench.binary", BinaryCodec.INSTANCE)
            .setMessageHandler { message, reply ->
                try {
                    val data = requireNotNull(message)
                    val input = ByteArray(data.remaining())
                    data.get(input)
                    val map = flex!!.readMap(input)
                    check(map.getInt64("n") == 42L)
                    val bytes = map.toBytes()
                    reply.reply(ByteBuffer.allocateDirect(bytes.size).apply { put(bytes) })
                } catch (error: Exception) {
                    android.util.Log.e("FlexAcceptance", "FLEX_BENCHMARK_FAIL", error)
                    reply.reply(null)
                }
            }
    }
}
