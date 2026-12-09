package dev.flex.flex_acceptance

import android.content.res.AssetManager
import dev.flex.runtime.*
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

// Every language consumes the same UTF8 query and independent wire corpus.
object DataAcceptance {
    private fun fails(code: Int, f: () -> Unit) {
        try {
            f()
        } catch (e: FlexFailure) {
            check(e.code == code) { "${e.code}, expected $code" }
            return
        }
        error("expected $code")
    }

    suspend fun run(assets: AssetManager) {
        val flex = Flex()
        val callback: (FlexMapBuilder) -> Unit = { it.putInt64("n", 42) }
        check(flex.buildMap(fill = callback).getInt64("n") == 42L)
        val payload = ByteArray(8192) { it.toByte() }
        for (capacity in listOf(1, 256, 4096, 65536)) {
            val map =
                flex.buildMap(initialCapacity = capacity) {
                    it.putBytes(
                        "bytes",
                        payload,
                    )
                    it.putList("nested") { it.addInt64(42) }
                }
            val list =
                flex.buildList(initialCapacity = capacity) {
                    it.addBytes(payload)
                    it.addMap { it.putInt64("n", 42) }
                }
            check(
                map.getBytes("bytes").get(8191) == 255 && map.getList("nested").getInt64(0) == 42L
            )
            check(list.getMap(1).getInt64("n") == 42L)
            check(flex.readMap(map.toBytes()).getBytes("bytes").length == 8192)
            check(flex.readList(list.toBytes()).getBytes(0).get(8191) == 255)
        }
        var invoked = false
        for (capacity in listOf(-1, 0, Int.MAX_VALUE)) {
            val code = if (capacity <= 0) 20 else 13
            fails(code) { flex.buildMap(initialCapacity = capacity) { invoked = true } }
            fails(code) { flex.buildList(initialCapacity = capacity) { invoked = true } }
        }
        check(!invoked)
        fun load(name: String) = assets.open(name).use { it.readBytes() }
        val query = JSONObject(String(load("queries.json"), Charsets.UTF_8))
        val keys = query.getJSONArray("keys")
        val map = flex.buildMap { m ->
            for (i in 0 until keys.length()) m.putInt64(keys.getString(i), i.toLong())
        }
        val queries = query.getJSONArray("queries")
        for (i in 0 until queries.length()) {
            val q = queries.getJSONObject(i)
            val k = q.getString("key")
            if (q.has("error")) {
                fails(q.getInt("error")) { map.getInt64(k) }
                fails(q.getInt("error")) { map.getInt64(FlexKey(k)) }
                check(!map.containsKey(k))
            } else {
                check(map.getInt64(k) == q.getLong("value"))
                check(map.getInt64(FlexKey(k)) == q.getLong("value"))
            }
        }
        val invalid = query.getJSONArray("invalid_utf16")
        for (i in 0 until invalid.length()) {
            val a = invalid.getJSONArray(i)
            val k = String(CharArray(a.length()) { a.getInt(it).toChar() })
            fails(25) { map.containsKey(k) }
            fails(25) { FlexKey(k) }
        }
        val sorted =
            (0 until keys.length())
                .map { keys.getString(it) }
                .sortedWith { a, b ->
                    val x = a.toByteArray(Charsets.UTF_8)
                    val y = b.toByteArray(Charsets.UTF_8)
                    var result = 0
                    for (i in 0 until minOf(x.size, y.size)) {
                        result = (x[i].toInt() and 255) - (y[i].toInt() and 255)
                        if (result != 0) break
                    }
                    if (result == 0) x.size - y.size else result
                }
        for (i in sorted.indices) check(map.keyAt(i).toString() == sorted[i])
        val cases =
            JSONObject(String(load("wire/cases.json"), Charsets.UTF_8)).getJSONArray("cases")
        for (i in 0 until cases.length()) {
            val c = cases.getJSONObject(i)
            val data = load("wire/" + c.getString("file"))
            if (c.has("error")) fails(c.getInt("error")) { flex.readMap(data) }
            else {
                val m = flex.readMap(data)
                collection(
                    m,
                    null,
                    c.getJSONArray("value"),
                )
                collection(flex.readMap(m.toBytes()), null, c.getJSONArray("value"))
            }
        }
        BuilderAcceptance.run(flex, JSONObject(String(load("builders.json"), Charsets.UTF_8)))
        var escaped: FlexMapBuilder? = null
        val built = flex.buildMap { m ->
            escaped = m
            m.putNull("null")
            m.putBool("bool", true)
            m.putInt64(
                "min",
                Long.MIN_VALUE,
            )
            m.putInt64("max", Long.MAX_VALUE)
            m.putFloat64("f", -0.0)
            m.putString("s", "hello\u0000你好😀")
            m.putBytes("b", byteArrayOf(0, -1))
            m.putInt64List("i", longArrayOf(Long.MIN_VALUE, Long.MAX_VALUE))
            m.putFloat64List(
                "d",
                doubleArrayOf(-0.0, 1.5, 1e100),
            )
            m.putMap("c") {
                it.putList("l") { l ->
                    l.addInt64(3)
                    l.addMap { it.putString("x", "alive") }
                }
            }
        }
        check(built.isNull("null") && built.getBool("bool"))
        check(built.getInt64("min") == Long.MIN_VALUE && built.getInt64("max") == Long.MAX_VALUE)
        check(built.getFloat64("f").toRawBits() == (-0.0).toRawBits())
        check(built.getString("s").toString() == "hello\u0000你好😀")
        check(built.getBytes("b").get(1) == 255)
        check(
            built
                .getInt64List("i")
                .toList()
                .contentEquals(longArrayOf(Long.MIN_VALUE, Long.MAX_VALUE))
        )
        check(built.getFloat64List("d").get(2) == 1e100)
        check(built.getInt64Or("missing", 42) == 42L)
        fails(27) { escaped!!.putNull("late") }
        fails(22) {
            built.getInt64Or(
                "null",
                42,
            )
        }
        fails(23) { built.getString("missing") }
        fails(24) { built.keyAt(-1) }
        fails(26) {
            flex.buildMap { m ->
                m.putNull("x")
                try {
                    m.putNull("x")
                } catch (_: FlexFailure) {}
            }
        }
        fails(25) {
            flex.buildMap { m ->
                try {
                    m.putString("x", String(charArrayOf('\uD800')))
                } catch (_: FlexFailure) {}
            }
        }
        fails(28) { flex.buildMap { m -> m.putMap("c") { m.putNull("late") } } }
        val sentinel = IllegalStateException("callback")
        try {
            flex.buildMap { throw sentinel }
            error("swallowed callback")
        } catch (e: IllegalStateException) {
            check(e === sentinel)
        }
        val child = flex.buildMap { it.putMap("c") { it.putString("x", "alive") } }.getMap("c")
        check(flex.readMap(child.toBytes()).getString("x").toString() == "alive")
        val pool = Executors.newFixedThreadPool(8)
        try {
            val tasks =
                (0..7).map {
                    pool.submit {
                        repeat(2000) {
                            check(child.getString("x").toString() == "alive")
                            check(built.getInt64("max") == Long.MAX_VALUE)
                        }
                    }
                }
            repeat(300) { flex.buildMap { it.putBytes("padding", ByteArray(16384)) } }
            System.gc()
            tasks.forEach { it.get() }
            check(child.getString("x").toString() == "alive")
        } finally {
            pool.shutdown()
        }
        // Verify the phantom queue actually retires unreachable native tokens.
        // Dart's concurrent test may still hold its 300 temporary roots, so the
        // process-wide threshold deliberately leaves space for those owners.
        repeat(1100) { flex.buildMap { it.putInt64("temporary", 1) } }
        suspend fun owners(): Int =
            (BootstrapBinding().command(8).data as JSONObject)
                .getJSONObject("data")
                .getInt("handle_count")

        var cleaned = false
        for (attempt in 0 until 100) {
            System.gc()
            if (owners() < 500) {
                cleaned = true
                break
            }
            Thread.sleep(20)
        }
        check(cleaned) { "Kotlin native owner cleanup did not converge" }
        val empty = flex.buildMap {
            it.putInt64List("i", longArrayOf())
            it.putFloat64List("f", doubleArrayOf())
        }
        check(empty.getInt64List("i").isEmpty && empty.getFloat64List("f").isEmpty)
    }

    internal fun collection(m: FlexMap?, l: FlexList?, model: JSONArray) {
        val values = model.getJSONArray(1)
        check((m?.length ?: l!!.length) == values.length())
        for (i in 0 until values.length()) {
            val key = if (m != null) values.getJSONArray(i).getString(0) else ""
            val v =
                if (m != null) values.getJSONArray(i).getJSONArray(1) else values.getJSONArray(i)
            when (v.getString(0)) {
                "n" -> check(if (m != null) m.isNull(key) else l!!.isNull(i))
                "b" -> check((if (m != null) m.getBool(key) else l!!.getBool(i)) == v.getBoolean(1))
                "i" -> check((if (m != null) m.getInt64(key) else l!!.getInt64(i)) == v.getLong(1))
                "f" ->
                    check(
                        (if (m != null) m.getFloat64(key) else l!!.getFloat64(i)) == v.getDouble(1)
                    )
                "s" ->
                    check(
                        (if (m != null) m.getString(key) else l!!.getString(i)).toString() ==
                            v.getString(1)
                    )
                "x" -> {
                    val a = if (m != null) m.getBytes(key) else l!!.getBytes(i)
                    val b = v.getJSONArray(1)
                    check(a.length == b.length())
                    for (j in 0 until a.length) check(a.get(j) == b.getInt(j))
                }

                "m" -> collection(if (m != null) m.getMap(key) else l!!.getMap(i), null, v)
                "l" -> collection(null, if (m != null) m.getList(key) else l!!.getList(i), v)
                "il" -> {
                    val a = if (m != null) m.getInt64List(key) else l!!.getInt64List(i)
                    val b = v.getJSONArray(1)
                    check(a.length == b.length())
                    for (j in 0 until a.length) check(a.get(j) == b.getLong(j))
                }

                "fl" -> {
                    val a = if (m != null) m.getFloat64List(key) else l!!.getFloat64List(i)
                    val b = v.getJSONArray(1)
                    check(a.length == b.length())
                    for (j in 0 until a.length) check(a.get(j) == b.getDouble(j))
                }

                else -> error("unknown model")
            }
        }
    }
}
