package dev.flex.flex_acceptance

import android.app.Service
import android.content.Intent
import android.os.Handler
import android.os.Looper
import android.util.Log
import dalvik.system.InMemoryDexClassLoader
import dev.flex.runtime.BootstrapBinding
import dev.flex.runtime.CrossProcessOptions
import dev.flex.runtime.Flex
import dev.flex.runtime.FlexRuntime
import io.flutter.FlutterInjector
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.embedding.engine.dart.DartExecutor
import java.io.File
import java.nio.ByteBuffer
import kotlinx.coroutines.*
import org.json.JSONObject

/** Separate process: Dart dlopen must happen before the first System.loadLibrary. */
class LoaderAcceptanceService : Service() {
    companion object {
        private val running = java.util.concurrent.atomic.AtomicBoolean()
    }

    private var engine: FlutterEngine? = null

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (!running.compareAndSet(false, true)) return START_NOT_STICKY
        val marker = File(cacheDir, "ffi-first.json").apply { delete() }
        File(marker.path + ".upgrade").delete()
        File(marker.path + ".done").delete()
        val loader = FlutterInjector.instance().flutterLoader()
        loader.startInitialization(applicationContext)
        loader.ensureInitializationComplete(applicationContext, null)
        engine =
            FlutterEngine(this, null, false).also {
                it.dartExecutor.executeDartEntrypoint(
                    DartExecutor.DartEntrypoint(loader.findAppBundlePath(), "ffiFirst"),
                    listOf(marker.path),
                )
            }
        CoroutineScope(Dispatchers.IO).launch {
            try {
                for (i in 0..200) {
                    if (marker.exists()) break
                    Thread.sleep(50)
                }
                check(marker.exists()) { "Dart FFI-first marker missing" }
                val data = JSONObject(marker.readText())
                val id = data.getJSONArray("instance")
                val binding = BootstrapBinding(ByteArray(16) { id.getInt(it).toByte() })
                val context = binding.openContext("loader.kotlin")
                val before = context.lookup("loader.dart").data.toString()
                context.register("loader.kotlin")
                val flex = Flex()
                val connection = flex.lookup("loader.echo")
                val value = flex.buildMap { it.putInt64("n", 42) }
                val runtime = FlexRuntime()
                File(marker.path + ".upgrade").writeText("start")
                val options = CrossProcessOptions.server(realm = "loader.acceptance")
                val upgrades = List(12) { async { runtime.enableCrossProcess(options) } }
                upgrades.awaitAll()
                for (i in 0..200) {
                    if (File(marker.path + ".done").exists()) break
                    Thread.sleep(10)
                }
                check(File(marker.path + ".done").exists()) { "Dart/Kotlin shared upgrade failed" }
                check(context.lookup("loader.dart").data.toString() == before)
                check(connection.call("echo", value).getInt64("n") == 42L)
                val exported = runtime.exportClientConfiguration()
                check(exported.toString() == "ClientConfiguration(<private>)")
                // This copy is test-only. Production bindings must load exactly one Core.
                val copy = File.createTempFile("flex_jni_failure_", ".so", codeCacheDir)
                File(applicationInfo.nativeLibraryDir, "libflex_runtime.so")
                    .copyTo(copy, overwrite = true)
                val filtering =
                    object : ClassLoader(javaClass.classLoader) {
                        override fun loadClass(name: String, resolve: Boolean): Class<*> {
                            if (name == "dev.flex.runtime.NativeBridge")
                                throw ClassNotFoundException(name)
                            return super.loadClass(name, resolve)
                        }
                    }
                val dex = assets.open("loader-probe.dex").use { it.readBytes() }
                val isolated = InMemoryDexClassLoader(ByteBuffer.wrap(dex), filtering)
                var rejected = false
                var diagnostic = "No loading error"
                try {
                    isolated
                        .loadClass("dev.flex.probe.LoaderProbe")
                        .getMethod("load", String::class.java)
                        .invoke(null, copy.path)
                } catch (e: java.lang.reflect.InvocationTargetException) {
                    diagnostic =
                        generateSequence(e.targetException) { it.cause }
                            .joinToString(" -> ") { it.toString() }
                    var failure: Throwable = e.targetException
                    while (failure.cause != null) failure = failure.cause!!
                    rejected =
                        failure.toString().contains("NativeBridge") ||
                            failure.toString().contains("JNI_ERR")
                }
                check(rejected) { "JNI registration failure was not diagnosed: $diagnostic" }
                copy.delete()
                context.lookup("loader.dart") // Failed copy cannot damage the actual Core.
                context.close()
                flex.close()
                runtime.shutdown()
                // Abstract listener addresses must be reusable immediately,
                // including when restarting the same process Core instance.
                repeat(4) {
                    runtime.initialize()
                    runtime.enableCrossProcess(options)
                    runtime.shutdown()
                }
                marker.delete()
                File(marker.path + ".upgrade").delete()
                File(marker.path + ".done").delete()
                Log.i("FlexAcceptance", "FLEX_SHARED_UPGRADE_PASS")
                Log.i("FlexAcceptance", "FLEX_ANDROID_LOADER_ACCEPTANCE_PASS")
            } catch (e: Throwable) {
                Log.e("FlexAcceptance", "FLEX_LOADER_FAIL", e)
            }
            Handler(Looper.getMainLooper()).post {
                engine?.destroy()
                engine = null
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }
}
