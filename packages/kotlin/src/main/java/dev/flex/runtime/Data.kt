package dev.flex.runtime

import java.lang.ref.PhantomReference
import java.lang.ref.ReferenceQueue
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

class FlexFailure(val code: Int) : RuntimeException("FlexFailure($code)")

enum class FlexType {
    Null,
    Bool,
    Int64,
    Float64,
    String,
    Bytes,
    Map,
    List,
    Int64List,
    Float64List,
}

private fun check(code: Int) {
    if (code != 0) throw FlexFailure(code)
}

internal fun validateText(
    value: String,
    key: Boolean = false,
    maxBytes: Long = Int.MAX_VALUE.toLong(),
): Int {
    var i = 0
    var count = 0L
    while (i < value.length) {
        val c = value[i++].code
        if (key && c == 0) throw FlexFailure(25)
        if (c in 0xd800..0xdbff) {
            if (i == value.length || value[i++].code !in 0xdc00..0xdfff) throw FlexFailure(25)
            count += 4
        } else if (c in 0xdc00..0xdfff) throw FlexFailure(25)
        else count += if (c < 128) 1 else if (c < 2048) 2 else 3
        if (count > maxBytes || count > Int.MAX_VALUE.toLong()) throw FlexFailure(13)
    }
    return count.toInt()
}

class FlexKey(value: String) {
    internal val bytes: ByteArray

    init {
        validateText(value, true)
        bytes = value.toByteArray(Charsets.UTF_8)
    }
}

internal object DataReaper {
    private val queue = ReferenceQueue<DataOwner>()
    private val handles = ConcurrentHashMap<PhantomReference<DataOwner>, Long>()

    // A volatile write after an unsafe-buffer read is an API26-compatible
    // reachability fence. It neither keeps an owner between calls nor uses the
    // newer Reference.reachabilityFence Android API.
    @Volatile private var fence: Any? = null

    fun keep(value: Any) {
        fence = value
        fence = null
    }

    init {
        Thread(
                {
                    while (true) {
                        @Suppress("UNCHECKED_CAST")
                        val ref = queue.remove() as PhantomReference<DataOwner>
                        handles.remove(ref)?.let { NativeBridge.dataRelease(it) }
                        ref.clear()
                    }
                },
                "flex-data-reaper",
            )
            .apply {
                isDaemon = true
                start()
            }
    }

    fun attach(owner: DataOwner, handle: Long) {
        handles[PhantomReference(owner, queue)] = handle
    }
}

internal class DataOwner(val handle: Long) {
    val limits = NativeBridge.resourceLimits()
    val bytes: ByteBuffer

    init {
        try {
            bytes =
                NativeBridge.dataBuffer(handle).asReadOnlyBuffer().order(ByteOrder.LITTLE_ENDIAN)
        } catch (e: Throwable) {
            NativeBridge.dataRelease(handle)
            throw e
        }
        DataReaper.attach(this, handle)
    }
}

internal class Node(
    val owner: DataOwner,
    val at: Int,
    val width: Int,
    val length: Int,
    val kind: Int,
    val keys: Int = 0,
    val keyWidth: Int = 0,
)

private fun u(o: DataOwner, at: Int, w: Int): Long {
    try {
        return when (w) {
            1 -> o.bytes.get(at).toLong() and 255
            2 -> o.bytes.getShort(at).toLong() and 65535
            4 -> o.bytes.getInt(at).toLong() and 0xffffffffL
            else -> o.bytes.getLong(at)
        }
    } finally {
        DataReaper.keep(o)
    }
}

private fun integer(o: DataOwner, at: Int, w: Int): Long {
    val bits = u(o, at, w)
    return bits.shl(64 - w * 8).shr(64 - w * 8)
}

private fun floating(o: DataOwner, at: Int, w: Int): Double =
    if (w == 4) Float.fromBits(u(o, at, w).toInt()).toDouble() else Double.fromBits(u(o, at, w))

private fun kind(t: Int): Int =
    when (t) {
        0 -> 0
        26 -> 1
        1,
        6 -> 2
        3,
        8 -> 3
        5 -> 4
        25 -> 5
        9 -> 6
        10 -> 7
        11,
        16,
        19,
        22 -> 8
        13,
        18,
        21,
        24 -> 9
        else -> throw FlexFailure(21)
    }

private fun decode(o: DataOwner, slot: Int, parent: Int, packed: Int): Node {
    val t = packed.shr(2)
    val w = 1.shl(packed and 3)
    val k = kind(t)
    if (t == 0 || t == 1 || t == 3 || t == 26) return Node(o, slot, parent, 0, k)
    val at = slot - u(o, slot, parent).toInt()
    if (t == 6 || t == 8) return Node(o, at, w, 0, k)
    val fixed =
        when (t) {
            16,
            18 -> 2
            19,
            21 -> 3
            22,
            24 -> 4
            else -> 0
        }
    val len = if (fixed == 0) u(o, at - w, w).toInt() else fixed
    if (t == 9) {
        val s = at - 3 * w
        return Node(o, at, w, len, k, s - u(o, s, w).toInt(), u(o, s + w, w).toInt())
    }
    return Node(o, at, w, len, k)
}

private fun root(o: DataOwner): Node {
    val end = o.bytes.capacity()
    val w = u(o, end - 1, 1).toInt()
    return decode(o, end - 2 - w, w, u(o, end - 2, 1).toInt())
}

private fun index(n: Node, i: Int): Int {
    if (i < 0 || i >= n.length) throw FlexFailure(24)
    return i
}

private fun packed(n: Node, i: Int): Int =
    if (n.kind == 8) 4
    else if (n.kind == 9) 12 else u(n.owner, n.at + n.length * n.width + i, 1).toInt()

private fun child(n: Node, i: Int): Node {
    index(n, i)
    return decode(n.owner, n.at + i * n.width, n.width, packed(n, i))
}

private fun typed(n: Node, i: Int, type: Int): Node {
    val c = child(n, i)
    if (c.kind != type) throw FlexFailure(22)
    return c
}

private fun intAt(n: Node, i: Int): Long {
    index(n, i)
    val p = packed(n, i)
    val t = p.shr(2)
    val slot = n.at + i * n.width
    if (t == 1) return integer(n.owner, slot, n.width)
    if (t == 6) return integer(n.owner, slot - u(n.owner, slot, n.width).toInt(), 1.shl(p and 3))
    throw FlexFailure(22)
}

private fun floatAt(n: Node, i: Int): Double {
    index(n, i)
    val p = packed(n, i)
    val t = p.shr(2)
    val slot = n.at + i * n.width
    if (t == 3) return floating(n.owner, slot, n.width)
    if (t == 8) return floating(n.owner, slot - u(n.owner, slot, n.width).toInt(), 1.shl(p and 3))
    throw FlexFailure(22)
}

private fun boolAt(n: Node, i: Int): Boolean {
    index(n, i)
    if (packed(n, i).shr(2) != 26) throw FlexFailure(22)
    return u(
        n.owner,
        n.at + i * n.width,
        n.width,
    ) == 1L
}

// Encoded comparison result carries its work count in primitive bits, avoiding
// a Pair, iterator, lambda or mutable budget object per lookup.
private fun compare(o: DataOwner, at: Int, key: String, budget: Long): Int {
    var pos = at
    var i = 0
    try {
        while (i < key.length) {
            var cp = key[i++].code
            if (cp < 128) {
                if (pos - at >= budget) throw FlexFailure(13)
                val stored = o.bytes.get(pos++).toInt() and 255
                if (stored != cp) return (pos - at).shl(2) or if (stored < cp) 2 else 1
                continue
            }
            if (cp in 0xd800..0xdbff)
                cp = 0x10000 + ((cp - 0xd800).shl(10)) + (key[i++].code - 0xdc00)
            val count = if (cp < 128) 1 else if (cp < 2048) 2 else if (cp < 65536) 3 else 4
            for (j in 0 until count) {
                if (pos - at >= budget) throw FlexFailure(13)
                val query =
                    if (j == 0)
                        when (count) {
                            1 -> cp
                            2 -> 0xc0 or cp.shr(6)
                            3 -> 0xe0 or cp.shr(12)
                            else -> 0xf0 or cp.shr(18)
                        }
                    else 0x80 or (cp.shr(6 * (count - j - 1)) and 63)
                val b = o.bytes.get(pos++).toInt() and 255
                if (b != query) return (pos - at).shl(2) or if (b < query) 2 else 1
            }
        }
        if (pos - at >= budget) throw FlexFailure(13)
        return (pos - at + 1).shl(2) or if (o.bytes.get(pos).toInt() == 0) 0 else 1
    } finally {
        DataReaper.keep(o)
    }
}

private fun compare(o: DataOwner, at: Int, key: ByteArray, budget: Long): Int {
    try {
        for (i in key.indices) {
            if (i >= budget) throw FlexFailure(13)
            val a = o.bytes.get(at + i).toInt() and 255
            val b = key[i].toInt() and 255
            if (a != b) return (i + 1).shl(2) or if (a < b) 2 else 1
        }
        if (key.size >= budget) throw FlexFailure(13)
        return (key.size + 1).shl(2) or if (o.bytes.get(at + key.size).toInt() == 0) 0 else 1
    } finally {
        DataReaper.keep(o)
    }
}

private fun locate(n: Node, key: Any): Int {
    if (key is String) validateText(key, true, n.owner.limits[0])
    else if (key !is FlexKey) throw FlexFailure(25)
    var lo = 0
    var hi = n.length
    var budget = n.owner.limits[3]
    while (lo < hi) {
        val mid = (lo + hi).ushr(1)
        val slot = n.keys + mid * n.keyWidth
        val at = slot - u(n.owner, slot, n.keyWidth).toInt()
        val result =
            if (key is String) compare(n.owner, at, key, budget)
            else
                compare(
                    n.owner,
                    at,
                    (key as FlexKey).bytes,
                    budget,
                )
        budget -= result.ushr(2)
        when (result and 3) {
            0 -> return mid
            2 -> lo = mid + 1
            else -> hi = mid
        }
    }
    return -1
}

private fun find(n: Node, key: Any): Int {
    val at = locate(n, key)
    if (at < 0) throw FlexFailure(23)
    return at
}

open class FlexView internal constructor(internal val node: Node) {
    val length: Int
        get() = node.length

    val isEmpty: Boolean
        get() = length == 0
}

class FlexString internal constructor(n: Node) : FlexView(n) {
    override fun toString(): String = String(toBytes(), Charsets.UTF_8)

    fun toBytes(): ByteArray = ByteArray(length) { u(node.owner, node.at + it, 1).toByte() }
}

class FlexBytes internal constructor(n: Node) : FlexView(n) {
    fun get(index: Int): Int = u(node.owner, node.at + index(node, index), 1).toInt()

    fun toBytes(): ByteArray = ByteArray(length) { u(node.owner, node.at + it, 1).toByte() }
}

class FlexInt64List internal constructor(n: Node) : FlexView(n) {
    fun get(index: Int): Long = intAt(node, index)

    fun toList(): LongArray = LongArray(length) { get(it) }
}

class FlexFloat64List internal constructor(n: Node) : FlexView(n) {
    fun get(index: Int): Double = floatAt(node, index)

    fun toList(): DoubleArray = DoubleArray(length) { get(it) }
}

class FlexMap internal constructor(n: Node) : FlexView(n) {
    fun typeOf(key: String): FlexType = FlexType.entries[kind(packed(node, find(node, key)).shr(2))]

    fun typeOf(key: FlexKey): FlexType =
        FlexType.entries[kind(packed(node, find(node, key)).shr(2))]

    fun isNull(key: String): Boolean = typeOf(key) == FlexType.Null

    fun isNull(key: FlexKey): Boolean = typeOf(key) == FlexType.Null

    fun getInt64(key: String): Long = intAt(node, find(node, key))

    fun getInt64(key: FlexKey): Long = intAt(node, find(node, key))

    fun getFloat64(key: String): Double = floatAt(node, find(node, key))

    fun getFloat64(key: FlexKey): Double = floatAt(node, find(node, key))

    fun getBool(key: String): Boolean = boolAt(node, find(node, key))

    fun getBool(key: FlexKey): Boolean = boolAt(node, find(node, key))

    fun getMap(key: String): FlexMap = FlexMap(typed(node, find(node, key), 6))

    fun getMap(key: FlexKey): FlexMap = FlexMap(typed(node, find(node, key), 6))

    fun getList(key: String): FlexList = FlexList(typed(node, find(node, key), 7))

    fun getList(key: FlexKey): FlexList = FlexList(typed(node, find(node, key), 7))

    fun getString(key: String): FlexString = FlexString(typed(node, find(node, key), 4))

    fun getString(key: FlexKey): FlexString = FlexString(typed(node, find(node, key), 4))

    fun getBytes(key: String): FlexBytes = FlexBytes(typed(node, find(node, key), 5))

    fun getBytes(key: FlexKey): FlexBytes = FlexBytes(typed(node, find(node, key), 5))

    fun getInt64List(key: String): FlexInt64List = FlexInt64List(typed(node, find(node, key), 8))

    fun getInt64List(key: FlexKey): FlexInt64List = FlexInt64List(typed(node, find(node, key), 8))

    fun getFloat64List(key: String): FlexFloat64List =
        FlexFloat64List(typed(node, find(node, key), 9))

    fun getFloat64List(key: FlexKey): FlexFloat64List =
        FlexFloat64List(typed(node, find(node, key), 9))

    fun containsKey(key: String): Boolean = locate(node, key) >= 0

    fun containsKey(key: FlexKey): Boolean = locate(node, key) >= 0

    fun getInt64Or(key: String, fallback: Long): Long {
        val at = locate(node, key)
        return if (at < 0) fallback else intAt(node, at)
    }

    fun getInt64Or(key: FlexKey, fallback: Long): Long {
        val at = locate(node, key)
        return if (at < 0) fallback else intAt(node, at)
    }

    /** Position in this Map's UTF-8 key order; -1 if absent. */
    fun indexOf(key: String): Int = locate(node, key)

    fun indexOf(key: FlexKey): Int = locate(node, key)

    fun typeAt(at: Int): FlexType = FlexType.entries[kind(packed(node, index(node, at)).shr(2))]

    fun isNullAt(at: Int): Boolean = typeAt(at) == FlexType.Null

    fun getInt64At(at: Int): Long = intAt(node, index(node, at))

    fun getFloat64At(at: Int): Double = floatAt(node, index(node, at))

    fun getBoolAt(at: Int): Boolean = boolAt(node, index(node, at))

    fun getMapAt(at: Int): FlexMap = FlexMap(typed(node, index(node, at), 6))

    fun getListAt(at: Int): FlexList = FlexList(typed(node, index(node, at), 7))

    fun getStringAt(at: Int): FlexString = FlexString(typed(node, index(node, at), 4))

    fun getBytesAt(at: Int): FlexBytes = FlexBytes(typed(node, index(node, at), 5))

    fun getInt64ListAt(at: Int): FlexInt64List = FlexInt64List(typed(node, index(node, at), 8))

    fun getFloat64ListAt(at: Int): FlexFloat64List =
        FlexFloat64List(typed(node, index(node, at), 9))

    fun keyAt(i: Int): FlexString {
        index(node, i)
        val slot = node.keys + i * node.keyWidth
        val at = slot - u(node.owner, slot, node.keyWidth).toInt()
        var end = at
        while (u(node.owner, end, 1) != 0L) end++
        return FlexString(Node(node.owner, at, 1, end - at, 4))
    }

    val keys: Sequence<FlexString>
        get() = (0 until length).asSequence().map { keyAt(it) }

    fun toBytes(): ByteArray {
        val r = root(node.owner)
        if (r.at == node.at && r.kind == node.kind)
            return ByteArray(node.owner.bytes.capacity()) {
                u(
                        node.owner,
                        it,
                        1,
                    )
                    .toByte()
            }
        val copy = Flex().build(node.kind) { copyNode(node, it) }
        return ByteArray(copy.owner.bytes.capacity()) { u(copy.owner, it, 1).toByte() }
    }
}

class FlexList internal constructor(n: Node) : FlexView(n) {
    fun typeOf(key: Int): FlexType = FlexType.entries[kind(packed(node, index(node, key)).shr(2))]

    fun isNull(key: Int): Boolean = typeOf(key) == FlexType.Null

    fun getInt64(key: Int): Long = intAt(node, index(node, key))

    fun getFloat64(key: Int): Double = floatAt(node, index(node, key))

    fun getBool(key: Int): Boolean = boolAt(node, index(node, key))

    fun getMap(key: Int): FlexMap = FlexMap(typed(node, index(node, key), 6))

    fun getList(key: Int): FlexList = FlexList(typed(node, index(node, key), 7))

    fun getString(key: Int): FlexString = FlexString(typed(node, index(node, key), 4))

    fun getBytes(key: Int): FlexBytes = FlexBytes(typed(node, index(node, key), 5))

    fun getInt64List(key: Int): FlexInt64List = FlexInt64List(typed(node, index(node, key), 8))

    fun getFloat64List(key: Int): FlexFloat64List =
        FlexFloat64List(typed(node, index(node, key), 9))

    fun toBytes(): ByteArray {
        val r = root(node.owner)
        if (r.at == node.at && r.kind == node.kind)
            return ByteArray(node.owner.bytes.capacity()) {
                u(
                        node.owner,
                        it,
                        1,
                    )
                    .toByte()
            }
        val copy = Flex().build(node.kind) { copyNode(node, it) }
        return ByteArray(copy.owner.bytes.capacity()) { u(copy.owner, it, 1).toByte() }
    }
}

internal class Session {
    var error: Throwable? = null
}

class Flex {
    val runtime: FlexRuntime
        get() = FlexRuntime()

    val debug: FlexDebug
        get() = FlexDebug()

    private val rpcLock = Mutex()
    private var client: RpcClient? = null
    private var rpcClosed = false

    private suspend fun rpcClient(): RpcClient {
        currentCoroutineContext().ensureActive()
        return withContext(NonCancellable) {
            rpcLock.withLock {
                if (rpcClosed) throw FlexRpcFailure(34)
                client
                    ?: try {
                        RpcClient(BootstrapBinding().openContext("kotlin.rpc")).also { client = it }
                    } catch (error: Throwable) {
                        throw rpcFailure(error)
                    }
            }
        }
    }

    /** Handler runs synchronously on the native calling thread. */
    suspend fun registerCall(name: String, handler: (FlexCall) -> FlexMap): Registration =
        rpcClient().registerCall(name, RpcHandler(handler))

    /** Handler inherits scope's dispatcher; unregister/close cancels its children. */
    suspend fun registerCall(
        name: String,
        scope: CoroutineScope,
        handler: suspend CoroutineScope.(FlexCall) -> FlexMap,
    ): Registration = rpcClient().registerCall(name, RpcHandler(scope, handler))

    suspend fun registerStream(
        name: String,
        scope: CoroutineScope,
        handler: suspend CoroutineScope.(FlexCall, FlexOutput) -> Unit,
    ): Registration = rpcClient().registerStream(name, RpcStreamHandler(scope, handler))

    suspend fun lookup(name: String): FlexConnection = rpcClient().lookup(name)

    suspend fun close() =
        withContext(NonCancellable) {
            rpcLock.withLock {
                if (!rpcClosed) {
                    rpcClosed = true
                    client?.close()
                    client = null
                }
            }
        }

    init {
        NativeBridge.instance()
    }

    internal fun build(kind: Int, initialCapacity: Int = 256, fill: (FlexBuilder) -> Unit): Node {
        val writer = DataWriter(kind, initialCapacity)
        var b: FlexBuilder? = null
        try {
            val frame = writer.start(kind)
            b = if (kind == 6) FlexMapBuilder(writer, frame) else FlexListBuilder(writer, frame)
            fill(b)
            writer.session.error?.let { throw it }
            b.active = false
            return root(DataOwner(writer.commit(frame)))
        } finally {
            b?.active = false
            writer.close()
        }
    }

    /**
     * Initial encoded byte capacity including nested containers; positive, subject to runtime
     * quotas, and grows automatically.
     */
    fun buildMap(initialCapacity: Int = 256, fill: (FlexMapBuilder) -> Unit): FlexMap =
        FlexMap(build(6, initialCapacity) { fill(it as FlexMapBuilder) })

    /** Same reservation semantics as buildMap. */
    fun buildList(initialCapacity: Int = 256, fill: (FlexListBuilder) -> Unit): FlexList =
        FlexList(build(7, initialCapacity) { fill(it as FlexListBuilder) })

    fun readMap(bytes: ByteArray): FlexMap =
        FlexMap(root(DataOwner(NativeBridge.dataRead(6, bytes))))

    fun readList(bytes: ByteArray): FlexList =
        FlexList(root(DataOwner(NativeBridge.dataRead(7, bytes))))
}

open class FlexBuilder
internal constructor(internal val writer: DataWriter, internal val frame: WF) {
    internal var active = true

    internal fun edit(key: String?, f: () -> WV) {
        if (Thread.currentThread() !== writer.thread) throw FlexFailure(27)
        if (!active) throw FlexFailure(27)
        writer.session.error?.let { throw it }
        try {
            val k = writer.prepare(frame, key)
            frame.entries.add(WE(k, f()))
        } catch (e: Throwable) {
            if (writer.session.error == null) writer.session.error = e
            throw e
        }
    }

    internal fun put(
        key: String?,
        type: Int,
        int: Long = 0,
        float: Double = 0.0,
        bytes: ByteArray? = null,
        ints: LongArray? = null,
        floats: DoubleArray? = null,
    ) {
        edit(key) {
            when (type) {
                0 -> WV(0, 0, 1)
                1 -> WV(26, int, 1)
                2 -> WV(1, int, iw(int))
                3 ->
                    WV(
                        3,
                        float.toRawBits(),
                        fw(float),
                    )

                4,
                5 ->
                    writer.blob(
                        bytes!!,
                        type == 4,
                    )
                8 -> writer.ints(ints!!)
                9 -> writer.floats(floats!!)
                else -> throw FlexFailure(20)
            }
        }
    }

    internal fun nested(key: String?, kind: Int, fill: (FlexBuilder) -> Unit) {
        edit(key) {
            val f = writer.start(kind)
            val b = if (kind == 6) FlexMapBuilder(writer, f) else FlexListBuilder(writer, f)
            try {
                fill(b)
                writer.session.error?.let { throw it }
                writer.finish(f)
            } finally {
                b.active = false
            }
        }
    }
}

class FlexMapBuilder internal constructor(writer: DataWriter, frame: WF) :
    FlexBuilder(writer, frame) {
    fun putNull(key: String) = put(key, 0)

    fun putBool(key: String, value: Boolean) = put(key, 1, int = if (value) 1 else 0)

    fun putInt64(key: String, value: Long) = put(key, 2, int = value)

    fun putFloat64(key: String, value: Double) = put(key, 3, float = value)

    fun putBytes(key: String, value: ByteArray) = put(key, 5, bytes = value)

    fun putInt64List(key: String, value: LongArray) = put(key, 8, ints = value)

    fun putFloat64List(key: String, value: DoubleArray) = put(key, 9, floats = value)

    fun putString(key: String, value: String) {
        edit(key) { writer.text(value) }
    }

    fun putMap(key: String, fill: (FlexMapBuilder) -> Unit) =
        nested(key, 6) { fill(it as FlexMapBuilder) }

    fun putList(key: String, fill: (FlexListBuilder) -> Unit) =
        nested(key, 7) { fill(it as FlexListBuilder) }
}

class FlexListBuilder internal constructor(writer: DataWriter, frame: WF) :
    FlexBuilder(writer, frame) {
    fun addNull() = put(null, 0)

    fun addBool(value: Boolean) = put(null, 1, int = if (value) 1 else 0)

    fun addInt64(value: Long) = put(null, 2, int = value)

    fun addFloat64(value: Double) = put(null, 3, float = value)

    fun addBytes(value: ByteArray) = put(null, 5, bytes = value)

    fun addInt64List(value: LongArray) = put(null, 8, ints = value)

    fun addFloat64List(value: DoubleArray) = put(null, 9, floats = value)

    fun addString(value: String) {
        edit(null) { writer.text(value) }
    }

    fun addMap(fill: (FlexMapBuilder) -> Unit) = nested(null, 6) { fill(it as FlexMapBuilder) }

    fun addList(fill: (FlexListBuilder) -> Unit) = nested(null, 7) { fill(it as FlexListBuilder) }
}

private fun copyNode(n: Node, b: FlexBuilder) {
    for (i in 0 until n.length) {
        val key = if (n.kind == 6) FlexMap(n).keyAt(i).toString() else null
        val c = child(n, i)
        when (c.kind) {
            0 -> b.put(key, 0)
            1 -> b.put(key, 1, int = if (boolAt(n, i)) 1 else 0)
            2 ->
                b.put(
                    key,
                    2,
                    int = intAt(n, i),
                )
            3 -> b.put(key, 3, float = floatAt(n, i))
            4 -> b.put(key, 4, bytes = FlexString(c).toBytes())
            5 -> b.put(key, 5, bytes = FlexBytes(c).toBytes())
            6,
            7 -> b.nested(key, c.kind) { copyNode(c, it) }
            8 -> b.put(key, 8, ints = FlexInt64List(c).toList())
            9 ->
                b.put(
                    key,
                    9,
                    floats = FlexFloat64List(c).toList(),
                )
        }
    }
}

internal fun adoptMap(token: Long) = FlexMap(root(DataOwner(token)))

internal fun <T> FlexMap.rpcBorrow(body: (Long) -> T): T {
    val r = root(node.owner)
    if (r.at == node.at && r.kind == node.kind) {
        try {
            return body(node.owner.handle)
        } finally {
            DataReaper.keep(node.owner)
        }
    }
    val map = Flex().readMap(toBytes())
    try {
        return body(map.node.owner.handle)
    } finally {
        DataReaper.keep(map.node.owner)
    }
}
