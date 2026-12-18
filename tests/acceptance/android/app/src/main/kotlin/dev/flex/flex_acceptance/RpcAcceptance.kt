package dev.flex.flex_acceptance

import dev.flex.runtime.*
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.collect

object RpcAcceptance {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    suspend fun install(): Flex {
        val flex = Flex()
        flex.registerCall("platform.rpc") { call ->
            when (call.method) {
                "echo" -> call.args
                "throw" -> throw IllegalStateException("unexpected native failure")
                "customError" ->
                    throw FlexRpcFailure(9001, "native business reason", "origin-native:42")
                else -> throw FlexRpcFailure.unknownMethod
            }
        }

        flex.registerCall("platform.async", scope) { call ->
            when (call.method) {
                "throwAsync" -> {
                    delay(1)
                    throw IllegalArgumentException("async native failure")
                }
                "echo" -> {
                    delay(30)
                    call.args
                }
                "restartRemote" -> {
                    AcceptanceBootstrap.restartRemote()
                    call.args
                }
                "stopBroker" -> {
                    AcceptanceBootstrap.stopBroker()
                    call.args
                }
                "roundtrip" -> flex.lookup("dart.rpc").call("echo", call.args)
                "verify" -> {
                    verify(flex, call.args)
                    call.args
                }
                else -> throw FlexRpcFailure.unknownMethod
            }
        }
        flex.registerStream("platform.stream", scope) { call, output ->
            if (call.method == "throw")
                throw FlexRpcFailure(9004, "stream remote failure", "stream-origin:42")
            if (call.method == "reverse") {
                val stream = flex.lookup("dart.stream").openStream("normal", call.args)
                var count = 0L
                stream.messages.collect { count++ }
                stream.awaitDone()
                output.send(flex.buildMap { it.putInt64("count", count) })
            } else {
                repeat(3) { output.send(call.args) }
            }
        }
        return flex
    }

    private suspend fun error(code: Int, body: suspend () -> Any?) {
        try {
            body()
            error("Expected RPC error $code")
        } catch (e: Exception) {
            var cause: Throwable = e
            while (cause.cause != null) cause = cause.cause!!
            check(cause is FlexRpcFailure && cause.code == code) { "Expected $code, got $cause" }
        }
    }

    private suspend fun verify(flex: Flex, args: FlexMap) {
        val dart = flex.lookup("dart.rpc")
        check(dart.call("async", args).getInt64("n") == 42L)
        coroutineScope {
            List(40) { async { check(dart.call("echo", args).getInt64("n") == 42L) } }.awaitAll()
        }
        error(35) { dart.call("unknown", args) }
        try {
            dart.call("throw", args)
            error("Expected Dart failure")
        } catch (failure: FlexRpcFailure) {
            check(failure.code == 36 && failure.message!!.contains("unexpected Dart failure"))
            check(failure.remoteStackTrace.isNotEmpty())
            check(failure.stackTraceToString().contains(failure.remoteStackTrace))
        }
        // UTF-8 truncation and suspend errors use the same runtime failure path.
        flex.registerCall("kotlin.error", scope) {
            throw FlexRpcFailure(9005, "😀".repeat(40000), "中文😀".repeat(40000))
        }

        try {
            flex.lookup("kotlin.error").call("throw", args)
            error("Expected Kotlin failure")
        } catch (failure: FlexRpcFailure) {
            check(failure.code == 9005)
            check(failure.message!!.toByteArray(Charsets.UTF_8).size <= 4096)
            check(failure.remoteStackTrace.toByteArray(Charsets.UTF_8).size <= 32768)
            check(!failure.message!!.contains('�') && !failure.remoteStackTrace.contains('�'))
        }
        coroutineScope {
            val pending = async(start = CoroutineStart.UNDISPATCHED) { dart.call("async", args) }
            pending.cancelAndJoin()
            check(pending.isCancelled)
        }
        error(32) { dart.call("async", args, timeoutMillis = 1) }
        flex.registerCall("kotlin.suspend", scope) { call -> dart.call("echo", call.args) }
        check(flex.lookup("kotlin.suspend").call("echo", args).getInt64("n") == 42L)
        CoroutineAcceptance.run(flex, args)
        val temporary = Flex()
        val registration = temporary.registerCall("kotlin.temporary") { it.args }
        val old = flex.lookup("kotlin.temporary")
        val retained = old.call("echo", args).getMap("child")
        registration.unregister()
        error(33) { old.call("echo", args) }
        temporary.registerCall("kotlin.temporary") { it.args }
        error(33) { old.call("echo", args) }
        temporary.close()
        check(retained.getString("s").toString() == "retained")
        val page = flex.debug.snapshot(limit = 4)
        check(page.complete && page.sources.single().resources.size <= 4)
        check(flex.debug.inspect("process:0")!!.kind == "process")
        check(flex.debug.inspect("storage:999999999") == null)
        check(flex.debug.explainRetention("process:0").resources.any { it.kind == "process" })
        android.util.Log.i("FlexAcceptance", "FLEX_KOTLIN_DEBUG_PASS")
        android.util.Log.i("FlexAcceptance", "FLEX_KOTLIN_RPC_PASS")
    }
}
