package dev.flex.flex_acceptance

import android.os.Looper
import dev.flex.runtime.*
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.*

/** Real JNI/Core cases, including dispatch and terminal races; no mocked RPC completion. */
internal object CoroutineAcceptance {
    private suspend fun failure(code: Int, body: suspend () -> Unit) {
        try {
            body()
            error("Expected RPC error $code")
        } catch (error: FlexRpcFailure) {
            check(error.code == code) { "Expected $code, got $error" }
        }
    }

    suspend fun run(client: Flex, args: FlexMap) =
        withTimeout(15000) {
            Executors.newSingleThreadExecutor { Thread(it, "flex-coroutine-handler") }
                .asCoroutineDispatcher()
                .use { dispatcher ->
                    val owner = CoroutineScope(SupervisorJob() + dispatcher)
                    val server = Flex()
                    var started = CompletableDeferred<Unit>()
                    var stopped = CompletableDeferred<Unit>()
                    val entered = AtomicInteger()
                    try {
                        val registration =
                            server.registerCall("kotlin.coroutines", owner) { call ->
                                check(Thread.currentThread().name == "flex-coroutine-handler")
                                entered.incrementAndGet()
                                when (call.method) {
                                    "wait" -> {
                                        val done = stopped
                                        started.complete(Unit)
                                        try {
                                            awaitCancellation()
                                        } finally {
                                            done.complete(Unit)
                                        }
                                    }
                                    "fail" -> {
                                        yield()
                                        throw IllegalStateException("isolated handler failure")
                                    }
                                    "cancel" -> throw CancellationException("handler canceled")
                                    "echo" -> {
                                        yield()
                                        call.args
                                    }
                                    else -> throw FlexRpcFailure.unknownMethod
                                }
                            }
                        val job = owner.coroutineContext[Job]!!
                        val childCount = job.children.count()
                        failure(10) { server.registerCall("kotlin.coroutines", owner) { it.args } }
                        check(job.children.count() == childCount)
                        val connection = client.lookup("kotlin.coroutines")
                        // Main-safe suspension, caller resumes on its dispatcher, not the handler
                        // thread.
                        withContext(Dispatchers.Main.immediate) {
                            check(connection.call("echo", args).getInt64("n") == 42L)
                            check(Looper.myLooper() == Looper.getMainLooper())
                        }
                        supervisorScope {
                            val bad = async { failure(36) { connection.call("fail", args) } }
                            val good = async {
                                check(connection.call("echo", args).getInt64("n") == 42L)
                            }
                            awaitAll(bad, good)
                        }
                        check(owner.isActive)
                        failure(31) { connection.call("cancel", args) }
                        failure(1) { connection.call("", args) }
                        failure(1) { connection.call("echo", args, timeoutMillis = -1) }
                        coroutineScope {
                            val before = entered.get()
                            val canceled =
                                async(start = CoroutineStart.LAZY) { connection.call("echo", args) }
                            canceled.cancelAndJoin()
                            check(entered.get() == before)
                            val pending =
                                async(start = CoroutineStart.UNDISPATCHED) {
                                    connection.call("wait", args)
                                }
                            started.await()
                            pending.cancelAndJoin()
                            check(pending.isCancelled && !stopped.isCompleted)
                            // Caller cancellation stops waiting; unregister cancels this handler's
                            // Job.
                            registration.unregister()
                            stopped.await()
                        }
                        val query = server.registerCall("kotlin.registration.query") { it.args }
                        repeat(20) { index ->
                            coroutineScope {
                                val name = "kotlin.canceled.registration.$index"
                                val registering =
                                    async(start = CoroutineStart.UNDISPATCHED) {
                                        server.registerCall(name, owner) { it.args }
                                    }
                                registering.cancelAndJoin()
                                if (registering.isCancelled) failure(11) { client.lookup(name) }
                                else registering.await().unregister()
                                val lookup =
                                    async(start = CoroutineStart.UNDISPATCHED) {
                                        client.lookup("kotlin.registration.query")
                                    }
                                lookup.cancelAndJoin()
                            }
                        }
                        query.unregister()
                        failure(33) { connection.call("echo", args) }
                        // Scope cancellation does not cancel an unrelated caller's coroutine.
                        started = CompletableDeferred()
                        stopped = CompletableDeferred()
                        server.registerCall("kotlin.scope", owner) {
                            started.complete(Unit)
                            try {
                                awaitCancellation()
                            } finally {
                                stopped.complete(Unit)
                            }
                        }
                        val scoped = client.lookup("kotlin.scope")
                        coroutineScope {
                            val pending = async { failure(31) { scoped.call("wait", args) } }
                            started.await()
                            owner.cancel()
                            stopped.await()
                            pending.await()
                        }
                        // Includes the path where the canceled scope never starts a handler body.
                        failure(31) { scoped.call("wait", args) }
                        try {
                            server.registerCall("kotlin.invalid.scope", owner) { it.args }
                            error("Canceled scope accepted")
                        } catch (_: CancellationException) {}
                        // Every synchronous handler executes on the thread that calls Core.
                        val sync =
                            server.registerCall("kotlin.same.thread") {
                                check(Thread.currentThread().name == "flex-coroutine-handler")
                                it.args
                            }
                        val inline = client.lookup("kotlin.same.thread")
                        withContext(dispatcher) {
                            check(inline.call("echo", args).getInt64("n") == 42L)
                        }
                        sync.unregister()
                    } finally {
                        owner.cancel()
                        server.close()
                    }
                }
            closeAndRaces(client, args)
            android.util.Log.i("FlexAcceptance", "FLEX_KOTLIN_COROUTINES_PASS")
        }

    private suspend fun closeAndRaces(client: Flex, args: FlexMap) = coroutineScope {
        val owner = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val server = Flex()
        try {
            var started = CompletableDeferred<Unit>()
            var stopped = CompletableDeferred<Unit>()
            server.registerCall("kotlin.close", owner) { call ->
                if (call.method == "echo") {
                    yield()
                    call.args
                } else {
                    val done = stopped
                    started.complete(Unit)
                    try {
                        awaitCancellation()
                    } finally {
                        done.complete(Unit)
                    }
                }
            }
            val c = client.lookup("kotlin.close")
            // Deadline and withTimeout remain distinct: RPC status versus local Job cancellation.
            failure(32) { c.call("wait", args, timeoutMillis = 1) }
            started.await()
            started = CompletableDeferred()
            try {
                withTimeout(10) { c.call("wait", args) }
                error("Expected timeout")
            } catch (_: TimeoutCancellationException) {}
            // Cancellation may win before or after an immediately available result.
            repeat(100) {
                val racing = async(start = CoroutineStart.UNDISPATCHED) { c.call("echo", args) }
                racing.cancelAndJoin()
            }
            val adapter = Flex()
            val remote = adapter.lookup("kotlin.close")
            started = CompletableDeferred()
            val pending = async { failure(34) { remote.call("wait", args) } }
            started.await()
            adapter.close()
            pending.await()
            failure(34) { adapter.lookup("kotlin.close") }
            server.close()
            stopped.await()
            // Closing versus the first RPC initialization cannot create an orphan context.
            repeat(20) {
                val flex = Flex()
                coroutineScope {
                    val open = async {
                        try {
                            flex.lookup("kotlin.same.thread")
                        } catch (error: FlexRpcFailure) {
                            check(error.code in listOf(11, 34)) {
                                "lookup/close race returned ${error.code}: $error"
                            }
                        }
                    }
                    val close = async { flex.close() }
                    awaitAll(open, close)
                }
                flex.close()
                failure(34) { flex.lookup("anything") }
            }
        } finally {
            owner.cancel()
            server.close()
        }
    }
}
