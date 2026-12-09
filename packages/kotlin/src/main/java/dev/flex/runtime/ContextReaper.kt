package dev.flex.runtime

import java.lang.ref.PhantomReference
import java.lang.ref.ReferenceQueue
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.runBlocking

/** API26-compatible cleanup; no public memory disposal semantics. */
internal object ContextReaper {
    private val queue = ReferenceQueue<BootstrapContext>()
    private val owners =
        ConcurrentHashMap<PhantomReference<BootstrapContext>, Pair<BootstrapBinding, Long>>()

    init {
        Thread(
                {
                    while (true) {
                        @Suppress("UNCHECKED_CAST")
                        val reference = queue.remove() as PhantomReference<BootstrapContext>
                        owners.remove(reference)?.let { (binding, handle) ->
                            try {
                                runBlocking { binding.command(3, handle) }
                            } catch (_: Throwable) {
                                /* Already shut down. */
                            }
                        }
                        reference.clear()
                    }
                },
                "flex-context-reaper",
            )
            .apply {
                isDaemon = true
                start()
            }
    }

    fun attach(
        owner: BootstrapContext,
        binding: BootstrapBinding,
        handle: Long,
    ): PhantomReference<BootstrapContext> =
        PhantomReference(owner, queue).also { owners[it] = Pair(binding, handle) }

    fun detach(reference: PhantomReference<BootstrapContext>) {
        owners.remove(reference)
        reference.clear()
    }
}
