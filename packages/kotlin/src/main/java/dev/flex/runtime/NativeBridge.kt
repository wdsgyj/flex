package dev.flex.runtime

internal object NativeBridge {
    init {
        System.loadLibrary("flex_runtime")
    }

    @JvmStatic external fun rpcAttach(context: Long): Int

    @JvmStatic external fun rpc(op: Int, a: Long, b: Long, c: Long, text: String?): LongArray

    @JvmStatic external fun rpcEvent(context: Long, request: Long): ByteArray?

    @JvmStatic
    fun rpcNotify(context: Long, request: Long) {
        RpcClient.notify(context, request)
    }

    @JvmStatic external fun resourceLimits(): LongArray

    @JvmStatic external fun instance(): ByteArray

    @JvmStatic
    external fun command(
        expected: ByteArray,
        operation: Int,
        handle: Long,
        input: String,
    ): String

    @JvmStatic
    external fun writerBegin(kind: Int, initialCapacity: Int, state: LongArray): java.nio.ByteBuffer

    @JvmStatic
    external fun writerReserve(token: Long, bytes: Int, metadata: Int): java.nio.ByteBuffer

    @JvmStatic external fun writerCommit(token: Long, length: Int): Long

    @JvmStatic external fun writerAbort(token: Long)

    @JvmStatic external fun dataRead(kind: Int, bytes: ByteArray): Long

    @JvmStatic external fun dataBuffer(handle: Long): java.nio.ByteBuffer

    @JvmStatic external fun dataRelease(handle: Long)
}
