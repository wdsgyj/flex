package dev.flex.flex_acceptance

import dev.flex.runtime.*
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.*

/** Runs against the actual JNI/Core on arm64, including coroutine cancellation races. */
internal object StreamAcceptance {
    private suspend fun failure(code: Int, body: suspend () -> Unit) {
        try {
            body()
            error("Expected stream failure $code")
        } catch (e: FlexRpcFailure) {
            check(e.code == code) { "$e (expected $code)" }
        }
    }

    suspend fun run() =
        withTimeout(15000) {
            val server = Flex()
            val client = Flex()
            val owner = CoroutineScope(SupervisorJob() + Dispatchers.Default)
            val args = server.buildMap { it.putInt64("n", 42) }
            val runs = AtomicInteger()
            var escaped: FlexOutput? = null
            var entered = CompletableDeferred<Unit>()
            var resume = CompletableDeferred<Unit>()
            try {
                val registration =
                    server.registerStream("kotlin.stream", owner) { call, output ->
                        runs.incrementAndGet()
                        escaped = output
                        when (call.method) {
                            "throw" ->
                                throw FlexRpcFailure(9004, "producer failed", "kotlin-stream:42")
                            "hold" -> {
                                entered.complete(Unit)
                                resume.await()
                                output.send(call.args)
                            }
                            "concurrent" ->
                                coroutineScope { repeat(12) { launch { output.send(call.args) } } }
                            "empty" -> Unit
                            "gated" -> {
                                output.send(call.args)
                                entered.complete(Unit)
                                resume.await()
                                repeat(2) { output.send(call.args) }
                            }
                            "quota" -> {
                                supervisorScope {
                                    val sends =
                                        (0..65).map {
                                            async(start = CoroutineStart.UNDISPATCHED) {
                                                runCatching { output.send(call.args) }
                                                    .exceptionOrNull()
                                            }
                                        }
                                    entered.complete(Unit)
                                    resume.await()
                                    check(
                                        sends.awaitAll().any { (it as? FlexRpcFailure)?.code == 13 }
                                    )
                                }
                            }
                            else -> repeat(3) { output.send(call.args) }
                        }
                    }
                val connection = client.lookup("kotlin.stream")
                failure(39) { connection.call("normal", args) }
                failure(10) { client.registerCall("kotlin.stream") { it.args } }
                val idle = connection.openStream("normal", args)
                check(runs.get() == 0)
                idle.close()
                idle.close()
                failure(31) { idle.awaitDone() }
                failure(40) { idle.messages.collect() }
                check(runs.get() == 0)
                val timed = connection.openStream("normal", args, 1)
                failure(32) { timed.awaitDone() }
                failure(32) { timed.messages.collect() }
                check(runs.get() == 0)
                for ((method, count) in listOf("normal" to 3, "empty" to 0, "concurrent" to 12)) {
                    val stream = connection.openStream(method, args)
                    val maps = stream.messages.toList()
                    stream.awaitDone()
                    check(maps.size == count) { "$method: ${maps.size}" }
                    check(maps.all { it.getInt64("n") == 42L })
                    check(stream.messages.toList().isEmpty())
                }
                failure(40) { escaped!!.send(args) }
                val failed = connection.openStream("throw", args)
                failure(9004) { failed.messages.collect() }
                failure(9004) { failed.awaitDone() }
                failure(9004) { failed.messages.collect() }
                entered = CompletableDeferred()
                resume = CompletableDeferred()
                val held = connection.openStream("hold", args)
                val listening = launch { failure(31) { held.messages.collect() } }
                entered.await()
                held.close()
                failure(31) { held.awaitDone() }
                listening.join()
                failure(40) { escaped!!.send(args) }
                // Standard Flow: collector failure stays local; producer continues without
                // subscribers.
                val stable = connection.openStream("normal", args)
                try {
                    stable.messages.collect { error("listener-only") }
                } catch (e: IllegalStateException) {
                    check(e.message == "listener-only")
                }
                stable.awaitDone()
                // Dropping all listeners neither closes nor restarts the session.
                entered = CompletableDeferred()
                resume = CompletableDeferred()
                val broadcast = connection.openStream("gated", args)
                val first = async { broadcast.messages.first() }
                check(first.await().getInt64("n") == 42L)
                entered.await()
                val before = runs.get()
                resume.complete(Unit)
                broadcast.awaitDone()
                check(runs.get() == before && broadcast.messages.toList().isEmpty())
                // Saturate send admission while the first collector is deliberately paused.
                entered = CompletableDeferred()
                resume = CompletableDeferred()
                val releaseCollector = CompletableDeferred<Unit>()
                val quota = connection.openStream("quota", args)
                val collecting = launch { quota.messages.collect { releaseCollector.await() } }
                entered.await()
                releaseCollector.complete(Unit)
                resume.complete(Unit)
                collecting.join()
                quota.awaitDone()
                // Canceling a producer scope must not strand an admitted, suspended send.
                val producer = CoroutineScope(SupervisorJob() + Dispatchers.Default)
                val collectingFirst = CompletableDeferred<Unit>()
                server.registerStream("kotlin.stream.scope", producer) { call, output ->
                    repeat(3) { output.send(call.args) }
                }
                val canceled = client.lookup("kotlin.stream.scope").openStream("normal", args)
                val slow = launch {
                    canceled.messages.collect {
                        collectingFirst.complete(Unit)
                        awaitCancellation()
                    }
                }
                collectingFirst.await()
                producer.cancel()
                failure(31) { canceled.awaitDone() }
                slow.cancelAndJoin()
                // Closing context also completes prepared streams which have never been collected.
                val closing = connection.openStream("normal", args)
                client.close()
                failure(34) { closing.awaitDone() }
                registration.unregister()
            } finally {
                owner.cancel()
                client.close()
                server.close()
            }
            android.util.Log.i("FlexAcceptance", "FLEX_KOTLIN_STREAM_PASS")
        }
}
