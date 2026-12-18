package dev.flex.runtime

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.emitAll
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.onSubscription
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** A single broadcast session. Stopping collection does not close the session. */
class FlexStream
internal constructor(
    private val client: RpcClient,
    private val request: Long,
    private val method: String,
) {
    internal val ready = CompletableDeferred<FlexStream>()
    private val completion = CompletableDeferred<Unit>()
    private val events = MutableSharedFlow<FlexMap?>(replay = 0, extraBufferCapacity = 0)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val started = AtomicBoolean()
    private val closed = AtomicBoolean()
    private val ended = AtomicBoolean()

    val messages: Flow<FlexMap> = flow {
        if (closed.get()) throw FlexRpcFailure(40)
        emitAll(
            events
                .onSubscription {
                    if (ended.get()) emit(null)
                    else if (started.compareAndSet(false, true) && !closed.get()) {
                        val status = NativeBridge.rpc(13, request, 0, 0, method)[0]
                        if (status != 0L) close()
                    }
                }
                .takeWhile { it != null }
                .filterNotNull()
        )
        completion.await()
    }

    suspend fun awaitDone() {
        completion.await()
    }

    fun close() {
        if (closed.compareAndSet(false, true)) NativeBridge.rpc(8, request, 0, 0, null)
    }

    internal fun accept(map: FlexMap) {
        scope.launch {
            if (!ended.get() && !closed.get()) events.emit(map)
            NativeBridge.rpc(15, request, 0, 0, null)
        }
    }

    internal fun finish(error: Throwable?) {
        if (!ended.compareAndSet(false, true)) return
        if (!ready.isCompleted) {
            if (error == null) ready.complete(this) else ready.completeExceptionally(error)
        }
        if (error == null) completion.complete(Unit) else completion.completeExceptionally(error)
        scope.launch {
            events.emit(null)
            scope.cancel()
        }
    }
}

/** Await sends inside the handler; the output expires when its handler completes. */
class FlexOutput internal constructor(private val request: Long) {
    private val mutex = Mutex()
    private val pending = AtomicInteger()
    private val active = AtomicBoolean(true)
    private val limit = NativeBridge.resourceLimits()[13].toInt()
    @Volatile private var ack: CompletableDeferred<Unit>? = null
    @Volatile internal var job: Job? = null

    suspend fun send(map: FlexMap) {
        if (!active.get()) throw FlexRpcFailure(40)
        if (pending.incrementAndGet() > limit) {
            pending.decrementAndGet()
            throw FlexRpcFailure(13)
        }
        try {
            mutex.withLock {
                if (!active.get()) throw FlexRpcFailure(40)
                // Cancellation of an admitted handoff closes the session before
                // another sender can acquire the mutex.
                run {
                    val accepted = CompletableDeferred<Unit>()
                    ack = accepted
                    try {
                        val result = map.rpcBorrow { NativeBridge.rpc(14, request, 0, it, null) }
                        if (result[0] != 0L) throw FlexRpcFailure(result[0].toInt())
                        try {
                            accepted.await()
                        } catch (error: CancellationException) {
                            NativeBridge.rpc(8, request, 0, 0, null)
                            throw error
                        }
                    } finally {
                        ack = null
                    }
                }
            }
        } finally {
            pending.decrementAndGet()
        }
    }

    internal fun accepted() {
        ack?.complete(Unit)
    }

    internal fun stop(cancelJob: Boolean = false) {
        active.set(false)
        ack?.completeExceptionally(FlexRpcFailure(40))
        if (cancelJob) job?.cancel()
    }
}

internal class RpcStreamHandler(
    parent: CoroutineScope,
    val body: suspend CoroutineScope.(FlexCall, FlexOutput) -> Unit,
) {
    val scope: CoroutineScope

    init {
        requireNotNull(parent.coroutineContext[Job]) { "Handler scope must have a Job" }
        parent.coroutineContext.ensureActive()
        scope =
            CoroutineScope(parent.coroutineContext + SupervisorJob(parent.coroutineContext[Job]))
    }

    fun cancel() {
        scope.cancel()
    }
}
