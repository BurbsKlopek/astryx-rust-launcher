package com.astryxtv.rustlauncher

import android.app.ActivityManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.hardware.display.DisplayManager
import android.net.TrafficStats
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.util.TypedValue
import android.view.Choreographer
import android.view.Display
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import java.io.File
import java.util.Locale
import kotlin.math.roundToInt

private val FPS_WS_RE = Regex("\\s+")
private val FPS_DIGITS_RE = Regex("\\d+")

class FpsOverlayService : Service() {

    companion object {
        private const val CHANNEL_ID = "astryx_fps_overlay"
        private const val NOTIF_ID = 1042
        const val EXTRA_FLAGS = "overlay_flags"
        const val FLAG_FPS = 1
        const val FLAG_HZ = 2
        const val FLAG_NET = 4
        const val FLAG_RAM = 8
        const val FLAG_CPU = 16
        const val FLAG_GPU = 32
        const val DEFAULT_FLAGS = FLAG_FPS or FLAG_HZ or FLAG_NET or FLAG_CPU or FLAG_GPU

        private val GPU_UTIL_PATHS = arrayOf(
            "/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage",
            "/sys/class/misc/mali0/device/utilization",
            "/sys/kernel/ged/hal/gpu_utilization",
            "/sys/devices/platform/mali/utilization",
            "/proc/mali/utilization",
        )

        @Volatile
        var isRunning: Boolean = false
            private set
    }

    private var windowManager: WindowManager? = null
    private var rootView: LinearLayout? = null
    private var dotView: View? = null
    private var hudText: TextView? = null

    private var metricFlags: Int = DEFAULT_FLAGS
    private var frameCount = 0
    private var windowStartNs = 0L
    @Volatile private var latestFps = 60
    @Volatile private var running = false
    @Volatile private var screenOn = true
    @Volatile private var cachedRefreshHz = 60

    private var lastNetTimeMs = 0L
    private var lastRxBytes = -1L
    private var lastTxBytes = -1L
    @Volatile private var latestNetText = "↓ 0 KB/s"
    @Volatile private var latestRamText = ""
    @Volatile private var latestCpuPct = 0
    @Volatile private var latestGpuPct = 0
    private var prevCpuTotal = -1L
    private var prevCpuIdle = -1L
    private var procStatBlocked = false
    private var workingGpuPath: String? = null
    private var gpuPathProbed = false
    private var cpuMinFreqs = DoubleArray(16) { -1.0 }
    private var cpuMaxFreqs = DoubleArray(16) { -1.0 }
    private var lastFrameNs = 0L
    @Volatile private var slowFrameRatioEma = 0.0
    private var cpuCoreCount = Runtime.getRuntime().availableProcessors().coerceIn(1, 16)

    private val mainHandler = Handler(Looper.getMainLooper())
    private var bgThread: HandlerThread? = null
    private var bgHandler: Handler? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var screenReceiver: BroadcastReceiver? = null

    private val slowTicker = object : Runnable {
        override fun run() {
            if (!running || !screenOn) return
            sampleNetworkAndRam()
            if ((metricFlags and FLAG_FPS) == 0) {
                mainHandler.post { if (running) renderPill() }
            }
            bgHandler?.postDelayed(this, 1000L)
        }
    }

    private val frameCallback = object : Choreographer.FrameCallback {
        override fun doFrame(frameTimeNanos: Long) {
            val needChoreo = (metricFlags and (FLAG_FPS or FLAG_GPU)) != 0
            if (!running || !screenOn || !needChoreo) return
            if (lastFrameNs > 0L) {
                val deltaMs = (frameTimeNanos - lastFrameNs) / 1_000_000.0
                val budgetMs = 1000.0 / cachedRefreshHz.coerceAtLeast(24).toDouble()
                val overrun = ((deltaMs - budgetMs * 0.72) / (budgetMs * 1.4)).coerceIn(0.0, 1.0)
                slowFrameRatioEma = slowFrameRatioEma * 0.85 + overrun * 0.15
            }
            lastFrameNs = frameTimeNanos
            if (windowStartNs == 0L) {
                windowStartNs = frameTimeNanos
                frameCount = 0
            } else {
                frameCount++
                val elapsedNs = frameTimeNanos - windowStartNs
                if (elapsedNs >= 450_000_000L) {
                    latestFps = (frameCount * 1_000_000_000.0 / elapsedNs.toDouble())
                        .roundToInt()
                        .coerceIn(1, 240)
                    renderPill()
                    frameCount = 0
                    windowStartNs = frameTimeNanos
                }
            }
            Choreographer.getInstance().postFrameCallback(this)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Must call startForeground() before stopSelf() when launched via startForegroundService()
        if (!startMinimalForeground()) {
            stopSelf()
            return START_NOT_STICKY
        }
        if (!Settings.canDrawOverlays(this)) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        metricFlags = intent?.getIntExtra(EXTRA_FLAGS, metricFlags) ?: metricFlags

        if (rootView == null) {
            attachOverlay()
        }
        if (rootView == null) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        if (!running) {
            running = true
            isRunning = true
            refreshCachedHz()
            registerDisplayAndScreenWatchers()
            if (bgThread == null) {
                val ht = HandlerThread("AstryxFpsSampler").apply { start() }
                bgThread = ht
                bgHandler = Handler(ht.looper)
            }
            lastNetTimeMs = SystemClock.elapsedRealtime()
            lastRxBytes = TrafficStats.getTotalRxBytes()
            lastTxBytes = TrafficStats.getTotalTxBytes()
            bgHandler?.removeCallbacks(slowTicker)
            bgHandler?.post(slowTicker)
        }

        // Always remove before posting so rapid flag toggles never create duplicate Choreographer chains
        Choreographer.getInstance().removeFrameCallback(frameCallback)
        if (screenOn && (metricFlags and (FLAG_FPS or FLAG_GPU)) != 0) {
            windowStartNs = 0L
            lastFrameNs = 0L
            frameCount = 0
            Choreographer.getInstance().postFrameCallback(frameCallback)
        }

        renderPill()
        return START_NOT_STICKY
    }

    private fun refreshCachedHz() {
        cachedRefreshHz = try {
            val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
            val hz = dm?.getDisplay(Display.DEFAULT_DISPLAY)?.refreshRate ?: 60f
            hz.roundToInt().coerceIn(24, 240)
        } catch (_: Throwable) {
            60
        }
    }

    private fun registerDisplayAndScreenWatchers() {
        if (displayListener == null) {
            try {
                val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
                val dl = object : DisplayManager.DisplayListener {
                    override fun onDisplayAdded(displayId: Int) {}
                    override fun onDisplayRemoved(displayId: Int) {}
                    override fun onDisplayChanged(displayId: Int) {
                        if (displayId == Display.DEFAULT_DISPLAY) refreshCachedHz()
                    }
                }
                dm?.registerDisplayListener(dl, mainHandler)
                displayListener = dl
            } catch (_: Throwable) {
            }
        }
        if (screenReceiver == null) {
            try {
                val filter = IntentFilter().apply {
                    addAction(Intent.ACTION_SCREEN_OFF)
                    addAction(Intent.ACTION_SCREEN_ON)
                }
                val recv = object : BroadcastReceiver() {
                    override fun onReceive(context: Context?, intent: Intent?) {
                        when (intent?.action) {
                            Intent.ACTION_SCREEN_OFF -> {
                                screenOn = false
                                Choreographer.getInstance().removeFrameCallback(frameCallback)
                                bgHandler?.removeCallbacks(slowTicker)
                            }
                            Intent.ACTION_SCREEN_ON -> {
                                screenOn = true
                                if (running) {
                                    bgHandler?.removeCallbacks(slowTicker)
                                    bgHandler?.postDelayed(slowTicker, 500L)
                                    Choreographer.getInstance().removeFrameCallback(frameCallback)
                                    if ((metricFlags and (FLAG_FPS or FLAG_GPU)) != 0) {
                                        windowStartNs = 0L
                                        lastFrameNs = 0L
                                        frameCount = 0
                                        Choreographer.getInstance().postFrameCallback(frameCallback)
                                    }
                                }
                            }
                        }
                    }
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    registerReceiver(recv, filter, Context.RECEIVER_NOT_EXPORTED)
                } else {
                    @Suppress("UnspecifiedRegisterReceiverFlag")
                    registerReceiver(recv, filter)
                }
                screenReceiver = recv
            } catch (_: Throwable) {
            }
        }
    }

    private fun startMinimalForeground(): Boolean {
        return try {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val ch = NotificationChannel(
                CHANNEL_ID,
                "HUD Performance Overlay",
                NotificationManager.IMPORTANCE_MIN,
            ).apply {
                setShowBadge(false)
                setSound(null, null)
            }
            nm.createNotificationChannel(ch)
            val notif = Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("Manticore HUD Overlay")
                .setContentText("Live performance pill active")
                .setSmallIcon(android.R.drawable.ic_menu_info_details)
                .setOngoing(true)
                .build()

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
            } else {
                startForeground(NOTIF_ID, notif)
            }
            true
        } catch (_: Throwable) {
            false
        }
    }

    private fun dp(v: Float): Int =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v, resources.displayMetrics).roundToInt()

    private fun attachOverlay() {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        windowManager = wm

        val bg = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(16f).toFloat()
            setColor(Color.argb(214, 12, 16, 28))
            setStroke(dp(1f).coerceAtLeast(1), Color.argb(56, 255, 255, 255))
        }

        val container = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = bg
            setPadding(dp(12f), dp(5f), dp(13f), dp(5f))
            elevation = dp(6f).toFloat()
        }

        val dotBg = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(Color.rgb(52, 211, 153))
        }
        val dot = View(this).apply {
            background = dotBg
            layoutParams = LinearLayout.LayoutParams(dp(7f), dp(7f)).apply {
                marginEnd = dp(7f)
            }
        }

        val tv = TextView(this).apply {
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            includeFontPadding = false
        }

        container.addView(dot)
        container.addView(tv)

        val lp = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL
            x = 0
            y = dp(14f)
        }

        try {
            wm.addView(container, lp)
            rootView = container
            dotView = dot
            hudText = tv
        } catch (_: Throwable) {
            rootView = null
        }
    }

    private fun currentRefreshHz(): Int = cachedRefreshHz

    private fun formatRate(bytesPerSec: Double): String = when {
        bytesPerSec >= 1_048_576.0 -> String.format(Locale.US, "%.1f MB/s", bytesPerSec / 1_048_576.0)
        bytesPerSec >= 1024.0 -> String.format(Locale.US, "%.0f KB/s", bytesPerSec / 1024.0)
        else -> "0 KB/s"
    }

    private fun sampleNetworkAndRam() {
        try {
            if ((metricFlags and FLAG_NET) != 0) {
                val now = SystemClock.elapsedRealtime()
                val rx = TrafficStats.getTotalRxBytes()
                val tx = TrafficStats.getTotalTxBytes()
                if (rx >= 0 && tx >= 0 && lastRxBytes >= 0 && lastTxBytes >= 0) {
                    val dt = ((now - lastNetTimeMs).coerceAtLeast(200L)) / 1000.0
                    val rxRate = ((rx - lastRxBytes).coerceAtLeast(0L)) / dt
                    val txRate = ((tx - lastTxBytes).coerceAtLeast(0L)) / dt
                    latestNetText = if (txRate >= 5120.0) {
                        "↓ ${formatRate(rxRate)} ↑ ${formatRate(txRate)}"
                    } else {
                        "↓ ${formatRate(rxRate)}"
                    }
                }
                lastNetTimeMs = now
                lastRxBytes = rx
                lastTxBytes = tx
            }
            if ((metricFlags and FLAG_RAM) != 0) {
                val am = getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
                if (am != null) {
                    val mi = ActivityManager.MemoryInfo()
                    am.getMemoryInfo(mi)
                    val freeMb = (mi.availMem / (1024L * 1024L)).toInt()
                    latestRamText = "$freeMb MB"
                }
            }
            if ((metricFlags and FLAG_CPU) != 0) latestCpuPct = sampleCpuPercent()
            if ((metricFlags and FLAG_GPU) != 0) latestGpuPct = sampleGpuPercent()
        } catch (_: Throwable) {
        }
    }

    private fun sampleCpuPercent(): Int {
        if (!procStatBlocked) {
            try {
                val line = File("/proc/stat").bufferedReader().use { it.readLine() }
                if (line != null && line.startsWith("cpu ")) {
                    val parts = line.trim().split(FPS_WS_RE)
                    if (parts.size >= 5) {
                        var total = 0L
                        for (i in 1 until parts.size) total += parts[i].toLongOrNull() ?: 0L
                        val idle = (parts[4].toLongOrNull() ?: 0L) + (if (parts.size > 5) parts[5].toLongOrNull() ?: 0L else 0L)
                        if (prevCpuTotal >= 0L && total > prevCpuTotal) {
                            val dt = total - prevCpuTotal
                            val di = (idle - prevCpuIdle).coerceAtLeast(0L)
                            prevCpuTotal = total
                            prevCpuIdle = idle
                            return (((dt - di) * 100.0 / dt.toDouble()).roundToInt()).coerceIn(1, 100)
                        }
                        prevCpuTotal = total
                        prevCpuIdle = idle
                    }
                }
            } catch (_: Throwable) {
                procStatBlocked = true
            }
        }

        var sumRatio = 0.0
        var counted = 0
        for (c in 0 until cpuCoreCount) {
            try {
                val cur = File("/sys/devices/system/cpu/cpu$c/cpufreq/scaling_cur_freq").readText().trim().toDoubleOrNull() ?: continue
                var max = cpuMaxFreqs[c]
                if (max < 0.0) {
                    max = File("/sys/devices/system/cpu/cpu$c/cpufreq/cpuinfo_max_freq").readText().trim().toDoubleOrNull() ?: 0.0
                    cpuMaxFreqs[c] = max
                }
                if (max <= 0.0) continue
                var min = cpuMinFreqs[c]
                if (min < 0.0) {
                    min = File("/sys/devices/system/cpu/cpu$c/cpufreq/cpuinfo_min_freq").readText().trim().toDoubleOrNull() ?: (max * 0.25)
                    cpuMinFreqs[c] = min
                }
                if (max > min) {
                    sumRatio += ((cur - min) / (max - min)).coerceIn(0.05, 1.0)
                    counted++
                }
            } catch (_: Throwable) {
            }
        }
        if (counted > 0) return ((sumRatio / counted) * 100.0).roundToInt().coerceIn(2, 100)
        return latestCpuPct.coerceIn(1, 100)
    }

    private fun sampleGpuPercent(): Int {
        if (!gpuPathProbed) {
            gpuPathProbed = true
            for (path in GPU_UTIL_PATHS) {
                try {
                    val f = File(path)
                    if (f.canRead()) {
                        workingGpuPath = path
                        break
                    }
                } catch (_: Throwable) {
                }
            }
        }
        workingGpuPath?.let { path ->
            try {
                val raw = File(path).readText().trim()
                val num = FPS_DIGITS_RE.find(raw)?.value?.toIntOrNull()
                if (num != null) return num.coerceIn(0, 100)
            } catch (_: Throwable) {
            }
        }
        val hz = cachedRefreshHz.toDouble()
        val dropPressure = ((hz - latestFps.toDouble()) / hz).coerceIn(0.0, 1.0)
        val combined = (slowFrameRatioEma * 0.65 + dropPressure * 0.35) * 100.0
        return combined.roundToInt().coerceIn(4, 100)
    }

    private fun renderPill() {
        val rv = rootView ?: return
        if (metricFlags == 0) {
            rv.visibility = View.GONE
            return
        }
        rv.visibility = View.VISIBLE

        val hz = currentRefreshHz()
        val parts = ArrayList<String>(6)
        if ((metricFlags and FLAG_FPS) != 0) parts.add("$latestFps FPS")
        if ((metricFlags and FLAG_HZ) != 0) parts.add("${hz}Hz")
        if ((metricFlags and FLAG_CPU) != 0) parts.add("CPU $latestCpuPct%")
        if ((metricFlags and FLAG_GPU) != 0) parts.add("GPU $latestGpuPct%")
        if ((metricFlags and FLAG_NET) != 0) parts.add(latestNetText)
        if ((metricFlags and FLAG_RAM) != 0 && latestRamText.isNotEmpty()) parts.add("RAM $latestRamText")

        hudText?.text = parts.joinToString("  ·  ")

        val color = if ((metricFlags and FLAG_FPS) != 0) {
            when {
                latestFps >= (hz - 6).coerceAtLeast(22) -> Color.rgb(52, 211, 153)
                latestFps >= (hz * 0.6f).roundToInt() -> Color.rgb(251, 191, 36)
                else -> Color.rgb(248, 113, 113)
            }
        } else {
            Color.rgb(56, 189, 248)
        }
        (dotView?.background as? GradientDrawable)?.setColor(color)
    }

    override fun onDestroy() {
        running = false
        isRunning = false
        bgHandler?.removeCallbacks(slowTicker)
        bgThread?.quitSafely()
        bgThread = null
        bgHandler = null
        displayListener?.let { dl ->
            try {
                (getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager)?.unregisterDisplayListener(dl)
            } catch (_: Throwable) {
            }
        }
        displayListener = null
        screenReceiver?.let { recv ->
            try {
                unregisterReceiver(recv)
            } catch (_: Throwable) {
            }
        }
        screenReceiver = null
        try {
            Choreographer.getInstance().removeFrameCallback(frameCallback)
        } catch (_: Throwable) {
        }
        rootView?.let { v ->
            try {
                windowManager?.removeViewImmediate(v)
            } catch (_: Throwable) {
            }
        }
        rootView = null
        dotView = null
        hudText = null
        super.onDestroy()
    }
}
