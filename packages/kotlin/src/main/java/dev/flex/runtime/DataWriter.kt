package dev.flex.runtime

import java.nio.ByteBuffer
import java.nio.ByteOrder

private fun uw(n: Int) = if (n <= 255) 1 else if (n <= 65535) 2 else 4

internal fun iw(n: Long) =
    if (n in -128L..127L) 1
    else if (n in -32768L..32767L) 2 else if (n in -2147483648L..2147483647L) 4 else 8

internal fun fw(n: Double) =
    if (!n.isNaN() && n.toFloat().toDouble().toRawBits() == n.toRawBits()) 4 else 8

internal class WV(val type: Int, val bits: Long, val width: Int) {
    val reference: Boolean
        get() = type != 0 && type != 1 && type != 2 && type != 3 && type != 26

    fun fits(slot: Int, w: Int) =
        if (reference) slot >= bits && uw(slot - bits.toInt()) <= w else width <= w

    fun packed(w: Int) = type.shl(2) or Integer.numberOfTrailingZeros(if (reference) width else w)
}

internal class WK(val at: Int, val length: Int)

internal class WE(val key: WK?, val value: WV)

internal class WF(kind: Int) {
    val type = if (kind == 6) 9 else 10
    val entries = ArrayList<WE>()
    val keys = HashSet<String>()
}

// A build owns one private direct buffer. Never retain a view across growth.
internal class DataWriter(kind: Int, initialCapacity: Int) {
    private val limits = NativeBridge.resourceLimits()

    init {
        if (initialCapacity <= 0) throw FlexFailure(20)
        if (initialCapacity.toLong() > limits[0]) throw FlexFailure(13)
    }

    val session = Session()
    val thread = Thread.currentThread()
    private val state = LongArray(2)
    private var buffer: ByteBuffer? =
        NativeBridge.writerBegin(kind, initialCapacity, state).order(ByteOrder.LITTLE_ENDIAN)
    private var token = state[0]
    private var grant = state[1].toInt()
    private var capacity = buffer!!.capacity()
    private var size = 0
    private var metadata = 0
    private var work = limits[3]
    val frames = ArrayList<WF>()
    private val keys = HashMap<String, WK>()

    fun close() {
        for (f in frames) {
            f.entries.clear()
            f.keys.clear()
        }
        frames.clear()
        keys.clear()
        buffer = null
        if (token != 0L) NativeBridge.writerAbort(token)
        token = 0
    }

    private fun charge(n: Int) {
        work -= n
        if (work < 0) throw FlexFailure(13)
    }

    private fun reserve(end: Int, meta: Int) {
        if (end.toLong() > limits[0] || meta.toLong() > limits[4]) throw FlexFailure(13)
        if (end <= capacity && meta <= grant) return
        val requested =
            if (meta > grant)
                (meta.toLong() * 2)
                    .coerceIn(limits[5], limits[4])
                    .coerceAtMost(Int.MAX_VALUE.toLong())
                    .toInt()
            else grant
        buffer = null
        buffer = NativeBridge.writerReserve(token, end, requested).order(ByteOrder.LITTLE_ENDIAN)
        capacity = buffer!!.capacity()
        grant = requested
    }

    private fun account(n: Int) {
        metadata += n
        reserve(size, metadata)
    }

    private fun room(n: Int) {
        charge(n)
        reserve(size + n, metadata)
    }

    private fun raw(bits: Long, w: Int) {
        room(w)
        when (w) {
            1 -> buffer!!.put(size, bits.toByte())
            2 -> buffer!!.putShort(size, bits.toShort())
            4 ->
                buffer!!.putInt(
                    size,
                    bits.toInt(),
                )
            else -> buffer!!.putLong(size, bits)
        }
        size += w
    }

    private fun align(w: Int) {
        val n = (-size) and (w - 1)
        room(n)
        repeat(n) { buffer!!.put(size++, 0) }
    }

    private fun value(v: WV, w: Int) {
        raw(
            if (v.reference) size - v.bits
            else if (v.type == 3 && w == 4) Double.fromBits(v.bits).toFloat().toRawBits().toLong()
            else v.bits,
            w,
        )
    }

    fun start(kind: Int): WF {
        if (frames.size.toLong() >= limits[1]) throw FlexFailure(13)
        account(256)
        val f = WF(kind)
        frames.add(f)
        return f
    }

    fun prepare(frame: WF, key: String?): WK? {
        if (frames.lastOrNull() !== frame) throw FlexFailure(28)
        if (frame.entries.size.toLong() >= limits[2]) throw FlexFailure(13)
        account(256)
        if (key == null) return null
        val n = validateText(key, true, limits[0])
        if (!frame.keys.add(key)) throw FlexFailure(26)
        keys[key]?.let {
            return it
        }
        account(n + 64)
        val k = WK(size, n)
        textBytes(key, n)
        raw(0, 1)
        keys[key] = k
        return k
    }

    private fun textBytes(s: String, n: Int) {
        room(n)
        var i = 0
        while (i < s.length) {
            var cp = s[i++].code
            if (cp in 0xd800..0xdbff)
                cp = 0x10000 + ((cp - 0xd800).shl(10)) + (s[i++].code - 0xdc00)
            val count = if (cp < 128) 1 else if (cp < 2048) 2 else if (cp < 65536) 3 else 4
            for (j in 0 until count) {
                val b =
                    if (j == 0)
                        when (count) {
                            1 -> cp
                            2 -> 0xc0 or cp.shr(6)
                            3 -> 0xe0 or cp.shr(12)
                            else -> 0xf0 or cp.shr(18)
                        }
                    else 0x80 or (cp.shr(6 * (count - j - 1)) and 63)
                buffer!!.put(size++, b.toByte())
            }
        }
    }

    fun text(s: String): WV {
        val n = validateText(s, maxBytes = limits[0])
        val w = uw(n)
        align(w)
        raw(n.toLong(), w)
        val at = size
        textBytes(s, n)
        raw(0, 1)
        return WV(5, at.toLong(), w)
    }

    fun blob(xs: ByteArray, string: Boolean): WV {
        if (xs.size.toLong() > limits[0]) throw FlexFailure(13)
        val w = uw(xs.size)
        align(w)
        raw(xs.size.toLong(), w)
        val at = size
        room(xs.size)
        buffer!!.position(size)
        buffer!!.put(xs)
        size += xs.size
        if (string) raw(0, 1)
        return WV(if (string) 5 else 25, at.toLong(), w)
    }

    fun ints(xs: LongArray): WV {
        if (xs.size.toLong() > limits[2]) throw FlexFailure(13)
        charge(xs.size * 4)
        var w = uw(xs.size)
        for (x in xs) w = maxOf(w, iw(x))
        align(w)
        raw(xs.size.toLong(), w)
        val at = size
        // Reserve once for numeric writes; snapshot inputs before the setter returns.
        room(xs.size * w)
        if (w == 8) {
            buffer!!.position(size)
            buffer!!.asLongBuffer().put(xs)
            size += xs.size * w
        } else
            for (x in xs) {
                when (w) {
                    1 -> buffer!!.put(size, x.toByte())
                    2 -> buffer!!.putShort(size, x.toShort())
                    else ->
                        buffer!!.putInt(
                            size,
                            x.toInt(),
                        )
                }
                size += w
            }
        return WV(11, at.toLong(), w)
    }

    fun floats(xs: DoubleArray): WV {
        if (xs.size.toLong() > limits[2]) throw FlexFailure(13)
        charge(xs.size * 4)
        var w = maxOf(4, uw(xs.size))
        for (x in xs) w = maxOf(w, fw(x))
        align(w)
        raw(xs.size.toLong(), w)
        val at = size
        room(xs.size * w)
        if (w == 8) {
            buffer!!.position(size)
            buffer!!.asDoubleBuffer().put(xs)
            size += xs.size * w
        } else
            for (x in xs) {
                buffer!!.putFloat(size, x.toFloat())
                size += 4
            }
        return WV(13, at.toLong(), w)
    }

    private fun vector(values: List<WV>, type: Int, keys: WV? = null): WV {
        charge(values.size * 4)
        val prefix = if (keys == null) 1 else 3
        var width = 0
        for (w in intArrayOf(1, 2, 4, 8)) {
            val start = size + ((-size) and (w - 1))
            if (uw(values.size) > w || (keys != null && !keys.fits(start, w))) continue
            var fits = true
            for (i in values.indices) if (!values[i].fits(start + (prefix + i) * w, w)) {
                fits = false
                break
            }
            if (fits) {
                width = w
                break
            }
        }
        if (width == 0) throw FlexFailure(13)
        align(width)
        if (keys != null) {
            value(keys, width)
            raw(keys.width.toLong(), width)
        }
        raw(values.size.toLong(), width)
        val at = size
        for (v in values) value(v, width)
        if (type == 9 || type == 10) for (v in values) raw(v.packed(width).toLong(), 1)
        return WV(type, at.toLong(), width)
    }

    private fun compare(a: WE, b: WE): Int {
        val x = a.key!!
        val y = b.key!!
        for (i in 0 until minOf(x.length, y.length)) {
            charge(1)
            val c =
                (buffer!!.get(x.at + i).toInt() and 255) - (buffer!!.get(y.at + i).toInt() and 255)
            if (c != 0) return c
        }
        charge(1)
        return x.length - y.length
    }

    fun finish(f: WF): WV {
        if (frames.lastOrNull() !== f) throw FlexFailure(28)
        var keyVector: WV? = null
        if (f.type == 9) {
            f.entries.sortWith(::compare)
            keyVector = vector(f.entries.map { WV(4, it.key!!.at.toLong(), 1) }, 14)
        }
        val v =
            vector(
                f.entries.map { it.value },
                f.type,
                keyVector,
            )
        frames.removeAt(frames.lastIndex)
        f.entries.clear()
        f.keys.clear()
        return v
    }

    fun commit(f: WF): Long {
        val v = finish(f)
        var w = 1
        while (!v.fits(size + ((-size) and (w - 1)), w)) {
            w *= 2
            if (w > 8) throw FlexFailure(13)
        }
        align(w)
        value(v, w)
        raw(v.packed(w).toLong(), 1)
        raw(w.toLong(), 1)
        buffer = null
        val t = token
        token = 0
        return NativeBridge.writerCommit(t, size)
    }
}
