package dev.flex.runtime

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext

class FlexRpcFailure(
    val code: Int,
    message: String? = null,
    val remoteStackTrace: String = "",
) : RuntimeException(message ?: messageFor(code)) {
    override fun toString(): String =
        super.toString() +
            if (remoteStackTrace.isEmpty()) "" else "\nRemote stack:\n$remoteStackTrace"

    companion object {
        val unknownMethod
            get() = FlexRpcFailure(35)

        private fun messageFor(code: Int) =
            mapOf(
                1 to "InvalidConfig",
                6 to "RegistryUnavailable",
                10 to "DuplicateService",
                11 to "ServiceNotFound",
                12 to "EndpointGone",
                13 to "ResourceExhausted",
                14 to "DeadlineExceeded",
                15 to "ShuttingDown",
                19 to "AbiOrCoreMismatch",
                31 to "Canceled",
                32 to "DeadlineExceeded",
                33 to "EndpointGone",
                34 to "ContextClosed",
                35 to "UnknownMethod",
                36 to "HandlerFailure",
                37 to "PeerUnavailable",
                38 to "OutcomeUnknown",
                39 to "InvocationModeMismatch",
                40 to "StreamClosed",
            )[code] ?: "RuntimeFailure($code)"
    }
}

class FlexCall
internal constructor(val method: String, val args: FlexMap, private val request: Long) {
    val isCanceled: Boolean
        get() = NativeBridge.rpc(9, request, 0, 0, null)[0] != 0L
}

class Registration
internal constructor(
    private val client: RpcClient,
    private val endpoint: BootstrapReply,
    private val handlerToken: Long,
) {
    suspend fun unregister() = client.unregister(endpoint, handlerToken)
}

class FlexConnection internal constructor(private val client: RpcClient, private val token: Long) {
    private val cleanup = ConnectionReaper.attach(this, token)

    suspend fun openStream(method: String, args: FlexMap, timeoutMillis: Long = 0): FlexStream =
        client.openStream(token, method, args, timeoutMillis)

    /** Job cancellation stops waiting and signals Rust; execution already started may continue. */
    suspend fun call(method: String, args: FlexMap, timeoutMillis: Long = 0): FlexMap =
        client.call(token, method, args, timeoutMillis)
}

internal class RpcHandler {
    private val synchronous: ((FlexCall) -> FlexMap)?
    private val asynchronous: (suspend CoroutineScope.(FlexCall) -> FlexMap)?
    private val scope: CoroutineScope?

    constructor(handler: (FlexCall) -> FlexMap) {
        synchronous = handler
        asynchronous = null
        scope = null
    }

    constructor(parent: CoroutineScope, handler: suspend CoroutineScope.(FlexCall) -> FlexMap) {
        requireNotNull(parent.coroutineContext[Job]) { "Handler scope must have a Job" }
        parent.coroutineContext.ensureActive()
        synchronous = null
        asynchronous = handler
        scope =
            CoroutineScope(parent.coroutineContext + SupervisorJob(parent.coroutineContext[Job]))
    }

    fun invoke(call: FlexCall, publish: (FlexMap?, Throwable?) -> Unit) {
        val completed = AtomicBoolean()
        val complete: (FlexMap?, Throwable?) -> Unit = { value, error ->
            if (completed.compareAndSet(false, true)) publish(value, error)
        }
        val sync = synchronous
        if (sync != null) {
            try {
                complete(sync(call), null)
            } catch (error: Throwable) {
                complete(null, error)
            }
        } else {
            // invokeOnCompletion also covers cancellation before the body ever starts.
            scope!!
                .launch {
                    try {
                        complete(asynchronous!!.invoke(this, call), null)
                    } catch (error: Throwable) {
                        complete(null, error)
                    }
                }
                .invokeOnCompletion { error -> if (error != null) complete(null, error) }
        }
    }

    fun cancel() {
        scope?.cancel()
    }
}

internal object ConnectionReaper {
    private val queue = java.lang.ref.ReferenceQueue<FlexConnection>()
    private val handles = ConcurrentHashMap<java.lang.ref.PhantomReference<FlexConnection>, Long>()

    init {
        Thread(
                {
                    while (true) {
                        val ref = queue.remove()
                        handles.remove(ref)?.let { NativeBridge.rpc(3, it, 0, 0, null) }
                        ref.clear()
                    }
                },
                "flex-connection-reaper",
            )
            .apply {
                isDaemon = true
                start()
            }
    }

    fun attach(value: FlexConnection, token: Long): Any {
        val ref = java.lang.ref.PhantomReference(value, queue)
        handles[ref] = token
        return ref
    }
}

private fun receivedFailure(code: Int, token: Long): FlexRpcFailure {
    if (token == 0L) return FlexRpcFailure(code)
    return try {
        val map = adoptMap(token)
        FlexRpcFailure(
            code,
            map.getString("message").toString(),
            map.getString("stackTrace").toString(),
        )
    } catch (_: Throwable) {
        FlexRpcFailure(code)
    }
}

private fun errorPrefix(text: String, limit: Int): String {
    val result = StringBuilder()
    var used = 0
    var i = 0
    while (i < text.length) {
        val c = text[i]
        val paired =
            Character.isHighSurrogate(c) &&
                i + 1 < text.length &&
                Character.isLowSurrogate(text[i + 1])
        val point =
            if (paired) Character.toCodePoint(c, text[i + 1])
            else if (Character.isSurrogate(c)) 0xfffd else c.code
        val count = if (point < 0x80) 1 else if (point < 0x800) 2 else if (point < 0x10000) 3 else 4
        if (used + count > limit) break
        result.appendCodePoint(point)
        used += count
        i += if (paired) 2 else 1
    }
    return result.toString()
}

internal class RpcClient(val context: BootstrapContext) {
    private val handlers = ConcurrentHashMap<Long, RpcHandler>()
    private val streamHandlers = ConcurrentHashMap<Long, RpcStreamHandler>()
    private val streams = ConcurrentHashMap<Long, FlexStream>()
    private val outputs = ConcurrentHashMap<Long, FlexOutput>()
    private val waiters = ConcurrentHashMap<Long, CancellableContinuation<FlexMap>>()

    @Volatile private var closed = false

    init {
        clients[context.handle] = this
        val code = NativeBridge.rpcAttach(context.handle)
        if (code != 0) {
            clients.remove(context.handle)
            throw FlexRpcFailure(code)
        }
    }

    private fun rpc(op: Int, a: Long, b: Long = 0, c: Long = 0, text: String? = null): Long {
        val result =
            NativeBridge.rpc(
                op,
                a,
                b,
                c,
                text,
            )
        if (result[0] != 0L) throw FlexRpcFailure(result[0].toInt())
        return result[1]
    }

    suspend fun registerCall(name: String, handler: RpcHandler): Registration =
        register(name, handler, null)

    suspend fun registerStream(name: String, handler: RpcStreamHandler): Registration =
        register(name, null, handler)

    private suspend fun register(
        name: String,
        handler: RpcHandler?,
        streamHandler: RpcStreamHandler?,
    ): Registration {
        var token = 0L
        var endpoint: BootstrapReply? = null
        try {
            currentCoroutineContext().ensureActive()
            synchronized(waiters) {
                if (closed) throw FlexRpcFailure(34)
                token = rpc(1, context.handle, if (streamHandler == null) 0 else 1)
                if (handler != null) handlers[token] = handler
                if (streamHandler != null) streamHandlers[token] = streamHandler
            }
            endpoint =
                context.binding.command(
                    10,
                    context.handle,
                    org.json.JSONObject().put("name", name).put("registration", token),
                )
            currentCoroutineContext().ensureActive()
            if (closed) throw FlexRpcFailure(34)
            return Registration(this, endpoint, token)
        } catch (error: Throwable) {
            handler?.cancel()
            streamHandler?.cancel()
            streamHandlers.remove(token)
            handlers.remove(token)
            withContext(NonCancellable) {
                if (endpoint != null)
                    try {
                        context.unregister(endpoint)
                    } catch (_: Throwable) {}
                if (token != 0L) NativeBridge.rpc(2, context.handle, token, 0, null)
            }
            throw rpcFailure(error)
        }
    }

    suspend fun unregister(endpoint: BootstrapReply, token: Long) =
        withContext(NonCancellable) {
            try {
                context.unregister(endpoint)
            } catch (error: Throwable) {
                throw rpcFailure(error)
            } finally {
                handlers.remove(token)?.cancel()
                streamHandlers.remove(token)?.cancel()
            }
            Unit
        }

    suspend fun lookup(name: String): FlexConnection {
        currentCoroutineContext().ensureActive()
        if (closed) throw FlexRpcFailure(34)
        return try {
            val connection = context.binding.command(11, context.handle, name).handle
            if (closed) {
                NativeBridge.rpc(3, connection, 0, 0, null)
                throw FlexRpcFailure(34)
            }
            FlexConnection(this, connection)
        } catch (error: Throwable) {
            if (closed && error !is CancellationException) throw FlexRpcFailure(34)
            throw rpcFailure(error)
        }
    }

    suspend fun openStream(
        connection: Long,
        method: String,
        args: FlexMap,
        timeoutMillis: Long,
    ): FlexStream {
        currentCoroutineContext().ensureActive()
        if (
            method.isEmpty() ||
                method.indexOf(0.toChar()) >= 0 ||
                method.toByteArray(Charsets.UTF_8).size > NativeBridge.resourceLimits()[6] ||
                timeoutMillis < 0 ||
                timeoutMillis > NativeBridge.resourceLimits()[7]
        )
            throw FlexRpcFailure(1)
        val stream: FlexStream
        val request: Long
        synchronized(waiters) {
            if (closed) throw FlexRpcFailure(34)
            request = args.rpcBorrow { rpc(11, context.handle, connection, it) }
            stream = FlexStream(this, request, method)
            streams[request] = stream
        }
        try {
            rpc(12, request, timeoutMillis, 0, method)
            return stream.ready.await()
        } catch (error: Throwable) {
            NativeBridge.rpc(8, request, 0, 0, null)
            throw error
        }
    }

    suspend fun call(
        connection: Long,
        method: String,
        args: FlexMap,
        timeoutMillis: Long,
    ): FlexMap {
        currentCoroutineContext().ensureActive()
        return suspendCancellableCoroutine { continuation ->
            var request = 0L
            try {
                if (
                    timeoutMillis < 0 ||
                        timeoutMillis > NativeBridge.resourceLimits()[7] ||
                        method.isEmpty() ||
                        method.indexOf(0.toChar()) >= 0 ||
                        method.toByteArray(Charsets.UTF_8).size.toLong() >
                            NativeBridge.resourceLimits()[6]
                )
                    throw FlexRpcFailure(1)
                synchronized(waiters) {
                    if (closed) throw FlexRpcFailure(34)
                    request = args.rpcBorrow { rpc(4, context.handle, connection, it) }
                    waiters[request] = continuation
                }
                val id = request
                continuation.invokeOnCancellation { NativeBridge.rpc(8, id, 0, 0, null) }
                val result = NativeBridge.rpc(5, id, timeoutMillis, 0, method)
                if (result[0] != 0L) NativeBridge.rpc(7, id, result[0], 0, null)
            } catch (error: Throwable) {
                // A created request must reach a terminal state and be taken exactly once.
                if (request != 0L) NativeBridge.rpc(8, request, 0, 0, null)
                if (request == 0L || synchronized(waiters) { waiters.remove(request) } != null) {
                    if (request != 0L) {
                        val taken = NativeBridge.rpc(6, request, 0, 0, null)
                        if (taken[1] != 0L) NativeBridge.dataRelease(taken[1])
                    }
                    continuation.resumeWithException(error)
                }
            }
        }
    }

    private fun complete(request: Long, value: FlexMap?, error: Throwable?) {
        if (error != null) {
            val e = error
            val requested =
                if (e is CancellationException) 31L
                else (e as? FlexRpcFailure)?.code?.toLong() ?: 36L
            val code = if (requested == 0L || requested == 30L) 36L else requested and 0xffffffffL
            try {
                val limits = NativeBridge.resourceLimits()
                val message =
                    try {
                        e.message ?: e.toString()
                    } catch (_: Throwable) {
                        "HandlerFailure (exception formatting failed)"
                    }
                val stack =
                    (e as? FlexRpcFailure)?.remoteStackTrace?.takeIf { it.isNotEmpty() }
                        ?: e.stackTraceToString()
                val details =
                    Flex().buildMap {
                        it.putString("message", errorPrefix(message, limits[11].toInt()))
                        it.putString("stackTrace", errorPrefix(stack, limits[12].toInt()))
                    }
                val status = details.rpcBorrow { NativeBridge.rpc(7, request, code, it, null)[0] }
                if (status == 0L) return
            } catch (_: Throwable) {
                /* Preserve completion even if error encoding fails. */
            }
            NativeBridge.rpc(7, request, code, 0, null)
        } else if (value != null) {
            value.rpcBorrow { rpc(7, request, 0, it) }
        } else {
            NativeBridge.rpc(7, request, 36, 0, null)
        }
    }

    private fun drain(request: Long) {
        val bytes = NativeBridge.rpcEvent(context.handle, request) ?: return
        val e = ByteBuffer.wrap(bytes).order(ByteOrder.nativeOrder())
        val id = e.getLong(0)
        val kind = e.getInt(24)
        if (kind == 3) {
            handlers.remove(e.getLong(8))?.cancel()
            streamHandlers.remove(e.getLong(8))?.cancel()
            return
        }
        if (kind == 8) {
            streams[id]?.let { it.ready.complete(it) }
            return
        }
        if (kind == 6) {
            outputs[id]?.accepted()
            return
        }
        if (kind == 7) {
            outputs.remove(id)?.stop(true)
            return
        }
        if (kind == 5) {
            streams[id]?.accept(adoptMap(e.getLong(16)))
            return
        }
        if (kind == 4) {
            try {
                val args = adoptMap(e.getLong(16))
                val method = String(bytes, 32, e.getInt(28), Charsets.UTF_8)
                val handler = streamHandlers[e.getLong(8)] ?: throw FlexRpcFailure(33)
                NativeBridge.rpc(10, id, 0, 0, null)
                val output = FlexOutput(id)
                outputs[id] = output
                val job =
                    handler.scope.launch(start = kotlinx.coroutines.CoroutineStart.LAZY) {
                        try {
                            handler.body(this, FlexCall(method, args, id), output)
                            output.stop()
                            NativeBridge.rpc(17, id, 0, 0, null)
                        } catch (error: Throwable) {
                            output.stop()
                            complete(id, null, error)
                        } finally {
                            outputs.remove(id, output)
                        }
                    }
                output.job = job
                job.invokeOnCompletion { error ->
                    if (error != null) {
                        output.stop()
                        outputs.remove(id, output)
                        complete(id, null, error)
                    }
                }
                if (NativeBridge.rpc(9, id, 0, 0, null)[0] != 0L) output.stop(true)
                job.start()
            } catch (error: Throwable) {
                complete(id, null, error)
            }
            return
        }
        if (kind == 2) {
            val stream = streams.remove(id)
            if (stream != null) {
                val result = NativeBridge.rpc(6, id, 0, 0, null)
                stream.finish(
                    if (result[0] == 0L) null else receivedFailure(result[0].toInt(), result[1])
                )
                return
            }
            val waiter = synchronized(waiters) { waiters.remove(id) } ?: return
            val result = NativeBridge.rpc(6, id, 0, 0, null)
            if (result[0] == 0L) {
                try {
                    waiter.resume(adoptMap(result[1]))
                } catch (error: Throwable) {
                    waiter.resumeWithException(error)
                }
            } else {
                waiter.resumeWithException(receivedFailure(result[0].toInt(), result[1]))
            }
        } else if (kind == 1) {
            try {
                val args = adoptMap(e.getLong(16))
                val method = String(bytes, 32, e.getInt(28), Charsets.UTF_8)
                val handler = handlers[e.getLong(8)] ?: throw FlexRpcFailure(33)
                NativeBridge.rpc(10, id, 0, 0, null)
                handler.invoke(FlexCall(method, args, id)) { value, error ->
                    try {
                        complete(id, value, error)
                    } catch (failure: Throwable) {
                        complete(id, null, failure)
                    }
                }
            } catch (error: Throwable) {
                complete(id, null, error)
            }
        }
    }

    private fun invalidate() {
        val pending =
            synchronized(waiters) {
                closed = true
                val v = waiters.values.toList()
                waiters.clear()
                v
            }
        clients.remove(context.handle)
        val removed = handlers.values.toList()
        handlers.clear()
        streamHandlers.values.forEach { it.cancel() }
        streamHandlers.clear()
        streams.values.forEach { it.finish(FlexRpcFailure(34)) }
        streams.clear()
        outputs.values.forEach { it.stop(true) }
        outputs.clear()
        removed.forEach { it.cancel() }
        pending.forEach {
            it.resumeWithException(FlexRpcFailure(34))
        }
    }

    suspend fun close(): BootstrapReply {
        invalidate()
        return context.close()
    }

    companion object {
        private val clients = ConcurrentHashMap<Long, RpcClient>()

        fun notify(context: Long, request: Long) {
            try {
                val client = clients[context]
                if (request == 0L) client?.invalidate() else client?.drain(request)
            } catch (_: Throwable) {
                NativeBridge.rpc(7, request, 36, 0, null)
            }
        }
    }
}

internal fun rpcFailure(error: Throwable): Throwable =
    if (error is BootstrapFailure) FlexRpcFailure(error.code, error.message) else error
