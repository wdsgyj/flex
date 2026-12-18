package dev.flex.flex_acceptance

import android.os.Bundle
import android.os.Handler
import android.os.Looper
import dev.flex.runtime.BootstrapContext
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.embedding.engine.dart.DartExecutor
import kotlinx.coroutines.*

class MainActivity : FlutterActivity() {
    private val ownerJob = SupervisorJob()
    private val scope = CoroutineScope(ownerJob + Dispatchers.Main.immediate)
    private var second: FlutterEngine? = null
    private var primaryOwner: Deferred<BootstrapContext>? = null
    private var secondaryOwner: Deferred<BootstrapContext>? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        if (intent.getBooleanExtra("flexDmE2E", false)) {
            DmAcceptance.install()
            super.onCreate(savedInstanceState)
            return
        }
        if (intent.getBooleanExtra("flexBenchmark", false)) {
            super.onCreate(savedInstanceState)
            // Keep this test Activity visible while sampling on physical devices.
            // This flag ends with the Activity; device sleep settings are untouched.
            window.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            if (android.os.Build.VERSION.SDK_INT >= 27) {
                setShowWhenLocked(true)
                setTurnScreenOn(true)
            } else {
                @Suppress("DEPRECATION")
                window.addFlags(
                    android.view.WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED or
                        android.view.WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON
                )
            }
            return
        }
        AcceptanceBootstrap.awaitReady()
        primaryOwner = AcceptanceBootstrap.attach()
        super.onCreate(savedInstanceState)
        secondaryOwner = AcceptanceBootstrap.attach()
        second =
            FlutterEngine(this).also {
                it.dartExecutor.executeDartEntrypoint(
                    DartExecutor.DartEntrypoint(
                        io.flutter.FlutterInjector.instance().flutterLoader().findAppBundlePath(),
                        "secondary",
                    )
                )
            }
        Handler(Looper.getMainLooper())
            .postDelayed(
                {
                    second?.destroy()
                    second = null
                    secondaryOwner?.let { owner -> scope.launch { owner.await().close() } }
                    secondaryOwner = null
                },
                10000,
            )
        AcceptanceBootstrap.startNative(applicationContext)
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        if (intent.getBooleanExtra("flexBenchmark", false)) {
            RpcBenchmark.install(
                flutterEngine,
                intent.getIntExtra("flexTrial", 0),
                applicationContext,
                intent.getBooleanExtra("flexValidateData", false),
            )
        }
    }

    override fun onDestroy() {
        if (intent.getBooleanExtra("flexBenchmark", false)) RpcBenchmark.close(applicationContext)
        primaryOwner?.let { owner -> scope.launch { owner.await().close() } }
        secondaryOwner?.let { owner -> scope.launch { owner.await().close() } }
        second?.destroy()
        ownerJob.complete()
        super.onDestroy()
    }
}
