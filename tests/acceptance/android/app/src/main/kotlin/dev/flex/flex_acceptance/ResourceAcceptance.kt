package dev.flex.flex_acceptance

import dev.flex.runtime.*
import org.json.JSONArray
import org.json.JSONObject

/** Runs before the application host initializes; never changes a live host policy. */
internal object ResourceAcceptance {
    suspend fun run() {
        val binding = BootstrapBinding()
        val flex = Flex()
        val before = flex.buildMap { it.putString("key", "stable") }
        fun config(resources: String) =
            JSONObject()
                .put("realm", "kotlin.resources")
                .put("role", "host")
                .put("backend", "local")
                .put("credential", JSONArray(List(32) { 76 }))
                .put("debug", JSONObject().put("enabled", true))
                .put("resources", JSONObject(resources))

        var host =
            binding.command(
                1,
                input =
                    config(
                        """{"data":{"max_bytes":1024,"max_elements":2,"max_depth":2,"metadata_bytes":4096,"max_work":4096},"diagnostics":{"default_rows":1,"page_rows":2},"bootstrap":{"binding_workers":3}}"""
                    ),
            )

        check(before.getString("key").toString() == "stable")
        fun rejected(action: () -> Unit) {
            try {
                action()
            } catch (e: FlexFailure) {
                check(e.code == 13)
                return
            }
            error("expected quota rejection")
        }
        rejected { flex.buildMap(initialCapacity = 1025) {} }
        rejected { flex.buildList(initialCapacity = 1025) {} }
        rejected { flex.buildMap { it.putString("s", "x".repeat(1024)) } }
        rejected {
            flex.buildList {
                it.addNull()
                it.addNull()
                it.addNull()
            }
        }
        rejected { flex.buildList { it.addList { it.addList {} } } }
        check(flex.buildMap { it.putInt64("n", 42) }.getInt64("n") == 42L)
        check(flex.debug.snapshot().sources.single().resources.size == 1)
        binding.command(7, host.handle)
        host =
            binding.command(
                1,
                input =
                    config(
                        """{"data":{"max_bytes":33554432,"max_depth":256,"max_work":134217728},"call":{"method_bytes":512,"error_message_bytes":7,"error_stack_bytes":9},"bootstrap":{"input_bytes":65536,"result_bytes":131072,"binding_workers":1},"registry":{"name_bytes":20000}}"""
                    ),
            )

        fun fill(b: FlexListBuilder, n: Int) {
            if (n == 0) b.addInt64(42) else b.addList { fill(it, n - 1) }
        }

        val deep = flex.buildList { fill(it, 100) }
        check(flex.readList(deep.toBytes()).length == 1)
        val large = flex.buildMap {
            it.putBytes(
                "b",
                ByteArray((16 shl 20) + 1) { 7 },
            )
        }
        check(large.getBytes("b").length == (16 shl 20) + 1)
        val server = Flex()
        val client = Flex()
        val method = "m".repeat(512)
        server.registerCall("resource.echo") { call ->
            check(call.method == method)
            call.args
        }

        val connection = client.lookup("resource.echo")
        check(connection.call(method, before).getString("key").toString() == "stable")
        server.registerCall("resource.error") { throw FlexRpcFailure(9001, "😀😀😀", "中文😀abc") }
        try {
            client.lookup("resource.error").call("throw", before)
            error("Expected configured error")
        } catch (failure: FlexRpcFailure) {
            check(
                failure.code == 9001 && failure.message == "😀" && failure.remoteStackTrace == "中文"
            )
        }
        val context = binding.openContext("large.bootstrap")
        val endpoint = context.register("n".repeat(18000))
        check(endpoint.data.toString().length > 16384)
        context.close()
        server.close()
        client.close()
        binding.command(7, host.handle)
        android.util.Log.i("FlexAcceptance", "FLEX_KOTLIN_RESOURCES_PASS")
    }
}
