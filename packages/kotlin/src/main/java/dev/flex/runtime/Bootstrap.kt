package dev.flex.runtime

import java.util.concurrent.Executors
import java.util.concurrent.ThreadPoolExecutor
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.coroutines.suspendCoroutine
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import org.json.JSONObject

class BootstrapFailure(val code: Int, message: String) : RuntimeException(message)

data class BootstrapReply(val handle: Long, val data: Any?)

/** Platform/bootstrap adapter; not the eventual business data or RPC API. */
class BootstrapBinding(expectedInstance: ByteArray? = null) {
    val instance: ByteArray = NativeBridge.instance()

    init {
        require(expectedInstance == null || expectedInstance.contentEquals(instance)) {
            "Core instance mismatch"
        }
    }

    suspend fun command(operation: Int, handle: Long = 0, input: Any? = null): BootstrapReply {
        synchronized(worker) {
            val count = NativeBridge.resourceLimits()[10].toInt()
            if (count > worker.maximumPoolSize) {
                worker.maximumPoolSize = count
                worker.corePoolSize = count
            } else {
                worker.corePoolSize = count
                worker.maximumPoolSize = count
            }
        }
        // Queries can stop waiting; a canceled lookup must still retire its Connection.
        if (operation in listOf(5, 8, 11, 13, 14, 16)) {
            return suspendCancellableCoroutine { continuation ->
                worker.execute {
                    if (continuation.isActive) {
                        val result = runCatching { execute(operation, handle, input) }
                        result.fold(
                            { reply ->
                                continuation.resume(reply) { _, abandoned, _ ->
                                    if (operation == 11 && abandoned.handle != 0L)
                                        NativeBridge.rpc(3, abandoned.handle, 0, 0, null)
                                }
                            },
                            { continuation.resumeWithException(it) },
                        )
                    }
                }
            }
        }
        // Cleanup is always allowed. Other mutations must be active before beginning,
        // then commit atomically, so cancellation cannot abandon a context/upgrade.
        if (operation !in listOf(3, 6, 7, 9, 17)) currentCoroutineContext().ensureActive()
        return withContext(NonCancellable) {
            suspendCoroutine { continuation ->
                worker.execute {
                    val result = runCatching { execute(operation, handle, input) }
                    result.fold(
                        { continuation.resume(it) },
                        { continuation.resumeWithException(it) },
                    )
                }
            }
        }
    }

    private fun execute(operation: Int, handle: Long, input: Any?): BootstrapReply {
        val encoded =
            when (input) {
                null -> "null"
                is String -> JSONObject.quote(input)
                else -> input.toString()
            }
        val reply = JSONObject(NativeBridge.command(instance, operation, handle, encoded))
        val code = reply.getInt("code")
        if (code != 0) throw BootstrapFailure(code, reply.getString("data"))
        return BootstrapReply(reply.getLong("handle"), reply.get("data"))
    }

    suspend fun openContext(label: String): BootstrapContext =
        BootstrapContext(this, command(2, input = label).handle)

    companion object {
        private val worker =
            Executors.newFixedThreadPool(NativeBridge.resourceLimits()[10].toInt()) { r ->
                Thread(
                        r,
                        "flex-bootstrap",
                    )
                    .apply { isDaemon = true }
            } as ThreadPoolExecutor
    }
}

class BootstrapContext
internal constructor(internal val binding: BootstrapBinding, internal val handle: Long) {
    private val cleanup = ContextReaper.attach(this, binding, handle)

    suspend fun register(name: String) = binding.command(4, handle, name)

    suspend fun lookup(name: String) = binding.command(5, handle, name)

    suspend fun unregister(endpoint: BootstrapReply) = binding.command(6, handle, endpoint.data)

    suspend fun close(): BootstrapReply {
        val reply = binding.command(3, handle)
        ContextReaper.detach(cleanup)
        return reply
    }
}
