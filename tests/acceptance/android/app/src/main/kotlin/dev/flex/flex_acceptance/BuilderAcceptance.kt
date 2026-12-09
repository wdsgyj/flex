package dev.flex.flex_acceptance

import dev.flex.runtime.*
import org.json.JSONArray
import org.json.JSONObject

// Same input corpus and expected results as Dart/Swift; no wire layout assumptions.
object BuilderAcceptance {
    private fun fails(code: Int, body: () -> Unit) {
        try {
            body()
        } catch (e: FlexFailure) {
            check(e.code == code)
            return
        }
        error("expected FlexFailure($code)")
    }

    fun run(flex: Flex, cases: JSONObject) {
        check(cases.getInt("version") == 1)
        fun checkRootList(l: FlexList) {
            check(l.length == 8 && l.getString(0).toString() == "head")
            check(l.getList(1).isEmpty && l.getMap(2).isEmpty)
            check(l.getInt64List(3).toList().contentEquals(longArrayOf(-128, 32768)))
            check(
                l.getFloat64List(4).isEmpty &&
                    l.getBytes(5).toBytes().contentEquals(byteArrayOf(0, -1))
            )
            check(
                l.getMap(6).getString("name").toString() == "tail" &&
                    l.getString(7).toString() == "尾"
            )
        }

        val rootList = flex.buildList { l ->
            l.addString("head")
            l.addList {}
            l.addMap {}
            l.addInt64List(longArrayOf(-128, 32768))
            l.addFloat64List(doubleArrayOf())
            l.addBytes(byteArrayOf(0, -1))
            l.addMap { it.putString("name", "tail") }
            l.addString("尾")
        }
        checkRootList(rootList)
        checkRootList(flex.readList(rootList.toBytes()))
        fun verify(name: String, map: FlexMap, test: (FlexMap) -> Unit) {
            try {
                test(map)
                test(flex.readMap(map.toBytes()))
            } catch (e: Throwable) {
                throw AssertionError("builder $name", e)
            }
        }

        val keyArray = cases.getJSONArray("keys")
        val keys = List(keyArray.length()) { keyArray.getString(it) }
        val encoded = keys.map { it.toByteArray(Charsets.UTF_8) }
        val sorted =
            keys.indices.sortedWith { a, b ->
                val x = encoded[a]
                val y = encoded[b]
                var result = 0
                for (i in 0 until minOf(x.size, y.size)) {
                    result = (x[i].toInt() and 255) - (y[i].toInt() and 255)
                    if (result != 0) break
                }
                if (result == 0) x.size - y.size else result
            }
        val orders =
            listOf(
                sorted,
                sorted.reversed(),
                listOf(0, 1).flatMap { p -> keys.indices.filter { it % 2 == p } },
            )
        for ((order, indices) in orders.withIndex()) {
            val map = flex.buildMap { m -> for (i in indices) m.putInt64(keys[i], i.toLong()) }
            verify("keys-$order", map) { m ->
                check(m.length == keys.size)
                for (i in keys.indices) {
                    check(m.getInt64(keys[i]) == i.toLong())
                    check(m.getInt64(FlexKey(keys[i])) == i.toLong())
                    check(m.keyAt(i).toString() == keys[sorted[i]])
                }
            }
        }
        val lengths = cases.getJSONArray("payload_lengths")
        for (index in 0 until lengths.length()) {
            val n = lengths.getInt(index)
            val bytes = ByteArray(n) { ((it * 37 + 11) and 255).toByte() }
            val text = "é😀".repeat(n / 6) + "x".repeat(n % 6)
            val map = flex.buildMap { m ->
                m.putMap("head") { it.putString("name", "先\u0000é😀") }
                m.putBytes("payload", bytes)
                m.putString("text", text)
                m.putMap("tail") {
                    it.putBool("name", true)
                    it.putString("", "尾")
                }
            }
            verify("growth-$n", map) { m ->
                check(m.length == 4)
                check(m.getMap("head").getString("name").toString() == "先\u0000é😀")
                check(m.getBytes("payload").toBytes().contentEquals(bytes))
                check(m.getString("text").length == n && m.getString("text").toString() == text)
                check(
                    m.getMap("tail").getBool("name") &&
                        m.getMap("tail").getString("").toString() == "尾"
                )
            }
        }
        val listLengths = cases.getJSONArray("list_lengths")
        for (index in 0 until listLengths.length()) {
            val n = listLengths.getInt(index)
            val ints = LongArray(n) { it.toLong() - 128 }
            val floats = DoubleArray(n) { it + 0.5 }
            val map = flex.buildMap { m ->
                m.putList("list") { l -> ints.forEach { l.addInt64(it) } }
                m.putInt64List("ints", ints)
                m.putFloat64List("floats", floats)
            }
            verify("list-$n", map) { m ->
                val l = m.getList("list")
                check(l.length == n)
                check(m.getInt64List("ints").toList().contentEquals(ints))
                check(m.getFloat64List("floats").toList().contentEquals(floats))
                for (i in ints.indices) check(l.getInt64(i) == ints[i])
            }
        }
        val integerArray = cases.getJSONArray("integers")
        val integers = LongArray(integerArray.length()) { integerArray.getString(it).toLong() }
        val floatBits = cases.getJSONArray("float_bits")
        val doubles =
            DoubleArray(floatBits.length()) {
                Double.fromBits(floatBits.getString(it).toULong(16).toLong())
            }
        val numeric = flex.buildMap { m ->
            integers.forEachIndexed { i, v -> m.putMap("i$i") { it.putInt64("v", v) } }
            doubles.forEachIndexed { i, v -> m.putMap("f$i") { it.putFloat64("v", v) } }
            m.putInt64List("ints", integers)
            m.putFloat64List("floats", doubles)
        }
        verify("numeric", numeric) { m ->
            integers.forEachIndexed { i, v ->
                check(m.getMap("i$i").getInt64("v") == v && m.getInt64List("ints").get(i) == v)
            }
            doubles.forEachIndexed { i, v ->
                val scalar = m.getMap("f$i").getFloat64("v")
                val typed = m.getFloat64List("floats").get(i)
                check(
                    if (v.isNaN()) scalar.isNaN() && typed.isNaN()
                    else scalar.toRawBits() == v.toRawBits() && typed.toRawBits() == v.toRawBits()
                )
            }
        }
        val count = cases.getInt("record_count")
        val records = flex.buildMap { m ->
            m.putList("records") { l ->
                repeat(count) { i ->
                    l.addMap { c ->
                        c.putInt64("id", i.toLong())
                        c.putString("name", "设置😀")
                        c.putInt64("é", i.toLong())
                        c.putInt64("e\u0301", -i.toLong() - 1)
                    }
                }
            }
        }
        verify("records", records) { m ->
            val l = m.getList("records")
            check(l.length == count)
            repeat(count) { i ->
                val c = l.getMap(i)
                check(c.length == 4 && c.getInt64("id") == i.toLong())
                check(c.getString("name").toString() == "设置😀")
                check(c.getInt64("é") == i.toLong() && c.getInt64("e\u0301") == -i.toLong() - 1)
            }
        }
        val bytes = byteArrayOf(0, -1)
        val ints = longArrayOf(-128, 32768)
        val floats = doubleArrayOf(-0.0, 1.5)
        val snapshot = flex.buildMap { m ->
            m.putBytes("bytes", bytes)
            m.putInt64List("ints", ints)
            m.putFloat64List("floats", floats)
            bytes[1] = 7
            ints[0] = 7
            floats[0] = 7.0
            m.putList("nested") { l ->
                l.addBytes(bytes)
                l.addInt64List(ints)
                l.addFloat64List(floats)
                bytes[1] = 9
                ints[0] = 9
                floats[0] = 9.0
            }
        }
        verify("snapshot-0", snapshot) { m ->
            check(m.getBytes("bytes").get(1) == 255 && m.getInt64List("ints").get(0) == -128L)
            check(m.getFloat64List("floats").get(0).toRawBits() == (-0.0).toRawBits())
            val l = m.getList("nested")
            check(
                l.getBytes(0).get(1) == 7 &&
                    l.getInt64List(1).get(0) == 7L &&
                    l.getFloat64List(2).get(0) == 7.0
            )
        }
        val random = cases.getJSONArray("random_models")
        repeat(random.length()) { i ->
            val model = random.getJSONArray(i)
            if (model.getString(0) == "m") {
                val m = flex.buildMap { emitModel(it, null, model) }
                DataAcceptance.collection(m, null, model)
                DataAcceptance.collection(
                    flex.readMap(m.toBytes()),
                    null,
                    model,
                )
            } else {
                val l = flex.buildList { emitModel(null, it, model) }
                DataAcceptance.collection(null, l, model)
                DataAcceptance.collection(
                    null,
                    flex.readList(l.toBytes()),
                    model,
                )
            }
        }
        val wideInts = longArrayOf(Long.MIN_VALUE, Long.MAX_VALUE)
        val wideFloats = doubleArrayOf(1e100, -1e100)
        val wide = flex.buildMap { m ->
            m.putInt64List("ints", wideInts)
            m.putFloat64List(
                "floats",
                wideFloats,
            )
            wideInts.fill(0)
            wideFloats.fill(0.0)
        }
        verify("snapshot-wide", wide) { m ->
            check(
                m.getInt64List("ints")
                    .toList()
                    .contentEquals(longArrayOf(Long.MIN_VALUE, Long.MAX_VALUE))
            )
            check(m.getFloat64List("floats").toList().contentEquals(doubleArrayOf(1e100, -1e100)))
        }
        var caught = false
        fails(26) {
            flex.buildMap { m ->
                m.putInt64("same", 1)
                m.putMap("child") { it.putInt64("same", 2) }
                fails(26) { m.putNull("same") }
                caught = true
                fails(26) { m.putNull("after") }
            }
        }
        check(caught) { "duplicate must fail at setter" }
        val sentinel = IllegalStateException("nested callback")
        try {
            flex.buildMap { m ->
                try {
                    m.putList("bad") { throw sentinel }
                } catch (e: Throwable) {
                    check(e === sentinel)
                }
            }
            error("swallowed nested failure")
        } catch (e: Throwable) {
            check(e === sentinel)
        }
        // Reject foreign-thread edits without poisoning this thread's build.
        val confined = flex.buildMap { m ->
            var failure: Throwable? = null
            val t = Thread {
                try {
                    m.putNull("wrong")
                } catch (e: Throwable) {
                    failure = e
                }
            }
            t.start()
            t.join()
            check(failure is FlexFailure && (failure as FlexFailure).code == 27)
            m.putInt64("ok", 42)
        }
        check(confined.length == 1 && confined.getInt64("ok") == 42L)
        var childBuilder: FlexMapBuilder? = null
        val stable =
            flex
                .buildMap { m ->
                    fails(26) {
                        flex.buildMap { c ->
                            c.putNull("x")
                            c.putNull("x")
                        }
                    }
                    m.putMap("child") { c ->
                        childBuilder = c
                        c.putString("value", "stable")
                    }
                }
                .getMap("child")
        fails(27) { childBuilder!!.putNull("late") }
        repeat(20) { i -> flex.buildMap { it.putBytes("scratch", ByteArray(4096 + i)) } }
        check(stable.getString("value").toString() == "stable")
    }

    private fun emitModel(m: FlexMapBuilder?, l: FlexListBuilder?, model: JSONArray) {
        val values = model.getJSONArray(1)
        repeat(values.length()) { i ->
            val entry = values.getJSONArray(i)
            val k = if (m == null) "" else entry.getString(0)
            val v = if (m == null) entry else entry.getJSONArray(1)
            when (v.getString(0)) {
                "n" -> if (m != null) m.putNull(k) else l!!.addNull()
                "b" ->
                    if (m != null) m.putBool(k, v.getBoolean(1)) else l!!.addBool(v.getBoolean(1))
                "i" -> if (m != null) m.putInt64(k, v.getLong(1)) else l!!.addInt64(v.getLong(1))
                "f" ->
                    if (m != null) m.putFloat64(k, v.getDouble(1))
                    else l!!.addFloat64(v.getDouble(1))
                "s" ->
                    if (m != null) m.putString(k, v.getString(1)) else l!!.addString(v.getString(1))
                "x" ->
                    if (m != null)
                        m.putBytes(
                            k,
                            v.getJSONArray(1).let { a ->
                                ByteArray(a.length()) { a.getInt(it).toByte() }
                            },
                        )
                    else
                        l!!.addBytes(
                            v.getJSONArray(1).let { a ->
                                ByteArray(a.length()) { a.getInt(it).toByte() }
                            }
                        )

                "il" ->
                    if (m != null)
                        m.putInt64List(
                            k,
                            v.getJSONArray(1).let { a -> LongArray(a.length()) { a.getLong(it) } },
                        )
                    else
                        l!!.addInt64List(
                            v.getJSONArray(1).let { a -> LongArray(a.length()) { a.getLong(it) } }
                        )

                "fl" ->
                    if (m != null)
                        m.putFloat64List(
                            k,
                            v.getJSONArray(1).let { a ->
                                DoubleArray(a.length()) { a.getDouble(it) }
                            },
                        )
                    else
                        l!!.addFloat64List(
                            v.getJSONArray(1).let { a ->
                                DoubleArray(a.length()) { a.getDouble(it) }
                            }
                        )

                "m" ->
                    if (m != null) m.putMap(k) { emitModel(it, null, v) }
                    else l!!.addMap { emitModel(it, null, v) }
                "l" ->
                    if (m != null) m.putList(k) { emitModel(null, it, v) }
                    else
                        l!!.addList {
                            emitModel(
                                null,
                                it,
                                v,
                            )
                        }

                else -> error("model")
            }
        }
    }
}
