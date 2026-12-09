package dev.flex.flex_acceptance

import android.app.Service
import android.content.Intent
import android.os.*
import android.util.Log
import dev.flex.runtime.BootstrapBinding
import dev.flex.runtime.BootstrapContext
import java.io.File
import java.security.SecureRandom
import kotlinx.coroutines.*
import org.json.JSONArray
import org.json.JSONObject

/** Test-only services are private to this UID; credentials travel by explicit Intent. */
class SocketAcceptanceService : Service() {
    companion object {
        private val running = java.util.concurrent.atomic.AtomicBoolean()
    }

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (!running.compareAndSet(false, true)) return START_NOT_STICKY
        CoroutineScope(Dispatchers.IO).launch {
            try {
                val binding = BootstrapBinding()
                for (backend in listOf("abstract", "pathname")) {
                    val dir =
                        File(filesDir, "r").apply {
                            mkdirs()
                            setReadable(false, false)
                            setWritable(
                                false,
                                false,
                            )
                            setExecutable(false, false)
                            setReadable(true, true)
                            setWritable(
                                true,
                                true,
                            )
                            setExecutable(true, true)
                        }
                    val config =
                        JSONObject()
                            .put("realm", "dev.flex.acceptance.$backend")
                            .put("role", "host")
                            .put("backend", backend)
                            .put("directory", dir.canonicalPath)
                            .put(
                                "credential",
                                JSONArray(
                                    ByteArray(32)
                                        .also { SecureRandom().nextBytes(it) }
                                        .map { it.toInt() and 255 }
                                ),
                            )
                    val host = binding.command(1, input = config)
                    val observer = binding.openContext("socket.host")
                    observer.register("host.survivor")
                    val callback = HandlerThread("socket-result").apply { start() }
                    val ready = java.util.concurrent.CountDownLatch(1)
                    val messenger =
                        Messenger(
                            Handler(callback.looper) { msg ->
                                if (msg.sendingUid == android.os.Process.myUid()) ready.countDown()
                                true
                            }
                        )
                    config.put("role", "client")
                    // Each kill case has its own process. Socket EOF is not an
                    // ActivityManager acknowledgement that a dying Service can restart.
                    val clientClass =
                        if (backend == "abstract") SocketClientService::class.java
                        else SocketPathClientService::class.java
                    val clientIntent = Intent(this@SocketAcceptanceService, clientClass)
                    startService(
                        clientIntent
                            .putExtra("config", config.toString())
                            .putExtra("reply", messenger)
                    )
                    check(ready.await(10, java.util.concurrent.TimeUnit.SECONDS)) {
                        "client did not authenticate"
                    }
                    observer.lookup("client.endpoint")
                    // Client kills itself; no graceful cleanup hook should be necessary.
                    var gone = false
                    for (i in 0..100) {
                        try {
                            observer.lookup("client.endpoint")
                            Thread.sleep(50)
                        } catch (e: Exception) {
                            gone = true
                            break
                        }
                    }
                    check(gone) { "dead client retained service" }
                    stopService(clientIntent)
                    observer.lookup("host.survivor")
                    observer.close()
                    binding.command(7, host.handle)
                    callback.quitSafely()
                    Log.i("FlexAcceptance", "FLEX_SOCKET_PASS $backend")
                }
                Log.i("FlexAcceptance", "FLEX_ANDROID_SOCKET_ACCEPTANCE_PASS")
            } catch (e: Throwable) {
                Log.e("FlexAcceptance", "FLEX_SOCKET_FAIL", e)
            }
            stopSelf()
        }
        return START_NOT_STICKY
    }
}

class SocketClientService : SocketClientBaseService()

class SocketPathClientService : SocketClientBaseService()

abstract class SocketClientBaseService : Service() {
    // Keep the test owner alive until kill; GC must not simulate the EOF being tested.
    @Volatile private var held: BootstrapContext? = null

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        CoroutineScope(Dispatchers.IO).launch {
            try {
                val config = JSONObject(intent!!.getStringExtra("config")!!)
                val binding = BootstrapBinding()
                binding.command(1, input = config)
                val context = binding.openContext("socket.client")
                held = context
                context.register("client.endpoint")
                val reply = intent.getParcelableExtra<Messenger>("reply")!!
                reply.send(Message.obtain().apply { what = 1 })
                Thread.sleep(700)
                held!!.lookup("client.endpoint")
                android.os.Process.killProcess(android.os.Process.myPid())
            } catch (e: Throwable) {
                Log.e("FlexAcceptance", "FLEX_CLIENT_FAIL", e)
            }
        }
        return START_NOT_STICKY
    }
}
