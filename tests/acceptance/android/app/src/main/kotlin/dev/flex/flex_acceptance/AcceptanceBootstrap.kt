package dev.flex.flex_acceptance

import dev.flex.runtime.BootstrapBinding
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.*
import org.json.JSONArray
import org.json.JSONObject

/** App host glue only. The Dart package has no Flutter plugin registration. */
internal object AcceptanceBootstrap {
    private val core = BootstrapBinding()
    private val ids = AtomicLong()
    private val config =
        JSONObject()
            .put("debug", JSONObject().put("enabled", true).put("remote", true))
            .put("realm", "app.flex.default")
            .put("role", "host")
            .put("backend", "abstract")
            .put("resources", JSONObject().put("data", JSONObject().put("validate_data", true)))
            .put(
                "credential",
                JSONArray(
                    ByteArray(32).also { SecureRandom().nextBytes(it) }.map { it.toInt() and 255 }
                ),
            )
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val ready = scope.async {
        ResourceAcceptance.run()
        core.command(1, input = config)
    }

    // Test host boot barrier: resource cases restart Core before Flutter opens a context.
    fun awaitReady() {
        runBlocking { ready.await() }
    }

    private var nativeReady: Deferred<Unit>? = null
    private var nativeContext: dev.flex.runtime.BootstrapContext? = null
    private var nativeRpc: dev.flex.runtime.Flex? = null

    @Synchronized
    fun startNative(context: android.content.Context): Deferred<Unit> {
        nativeReady?.let {
            return it
        }
        val result = scope.async {
            ready.await()
            DataAcceptance.run(context.assets)
            android.util.Log.i("FlexAcceptance", "FLEX_KOTLIN_DATA_PASS")
            nativeContext = core.openContext("acceptance.kotlin")
            nativeContext!!.register("platform.native")
            nativeRpc = RpcAcceptance.install()
            StreamAcceptance.run()
            remoteContext = context.applicationContext
            restartRemote()
            repeat(2) {
                context.startService(
                    android.content.Intent(context, SocketAcceptanceService::class.java)
                )
            }
            repeat(2) {
                context.startService(
                    android.content.Intent(context, LoaderAcceptanceService::class.java)
                )
            }
        }
        nativeReady = result
        result.invokeOnCompletion { error ->
            if (error != null) android.util.Log.e("FlexAcceptance", "FLEX_NATIVE_FAIL", error)
        }
        return result
    }

    private var remoteContext: android.content.Context? = null

    fun restartRemote() {
        val client = JSONObject(config.toString()).put("role", "client")
        remoteContext!!.startService(
            android.content
                .Intent(remoteContext, RemoteRpcService::class.java)
                .putExtra("config", client.toString())
        )
    }

    suspend fun stopBroker() = core.command(12, ready.await().handle)

    fun attach() = scope.async {
        ready.await()
        core.openContext("flutter.engine.${ids.incrementAndGet()}")
    }
}
