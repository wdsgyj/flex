package dev.flex.flex_acceptance

import android.os.Process
import dev.flex.runtime.Flex
import dev.flex.runtime.FlexRpcFailure
import kotlinx.coroutines.runBlocking

/** Android DM host: JNI_OnLoad receives the VM before its native root thread starts. */
internal object DmAcceptance {
    private var runtime: Flex? = null

    fun install() = runBlocking {
        val flex = Flex() // Load the shared Core and its JNI class before starting DM.
        System.loadLibrary("flex_dm_test")
        flex.registerCall("kotlin.dm") { call ->
            check(Thread.currentThread().name == "flex-dm-root")
            when (call.method) {
                "identity" ->
                    flex.buildMap {
                        it.putInt64("tid", Process.myTid().toLong())
                        it.putString("thread", Thread.currentThread().name)
                    }
                "echo" -> call.args
                "failure" -> throw IllegalStateException("DM Kotlin exception")
                else -> throw FlexRpcFailure.unknownMethod
            }
        }
        runtime = flex
    }
}
