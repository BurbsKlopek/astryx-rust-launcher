package com.astryxtv.rustlauncher

import android.Manifest
import android.app.ActivityManager
import android.app.NativeActivity
import android.app.PendingIntent
import android.app.role.RoleManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ApplicationInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import java.io.File
import java.io.FileInputStream
import java.net.Inet4Address
import java.net.NetworkInterface
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import kotlin.math.sqrt
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.StatFs
import android.provider.Settings
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.View
import android.view.Display
import android.hardware.display.DisplayManager
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.util.ArrayDeque
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Thin Android NativeActivity host for the Pure Native Rust OpenGL ES launcher.
 * Zero WebView. Only exposes Android PackageManager, ConnectivityManager,
 * RoleManager, and SharedPreferences to Rust via JNI.
 */
class RustLauncherActivity : NativeActivity() {

    companion object {
        private const val MAX_CAST_DEVICES = 32
        private const val MAX_RESOLVE_QUEUE = 64
        private const val MAX_TXT_ATTR_LEN = 128

        init {
            try {
                System.loadLibrary("astryx_tv_rust")
            } catch (_: UnsatisfiedLinkError) {
            }
        }
    }

    private val prefs by lazy {
        getSharedPreferences("astryx_tv_rust_prefs", Context.MODE_PRIVATE)
    }

    private external fun nativeOnBackPressed()
    private external fun nativeOnMenuPressed()
    private external fun nativeOnHomePressed()
    private external fun nativeOnStatusChanged()
    private external fun nativeOnPackagesChanged()
    private external fun nativeOnPaused()
    private external fun nativeOnResumed()

    private var netCallback: ConnectivityManager.NetworkCallback? = null
    private var packageReceiver: BroadcastReceiver? = null

    private fun notifyStatusChanged() {
        try {
            nativeOnStatusChanged()
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    private fun notifyPackagesChanged() {
        try {
            nativeOnPackagesChanged()
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    private fun notifyPaused() {
        try {
            nativeOnPaused()
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    private fun notifyResumed() {
        try {
            nativeOnResumed()
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK) {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                try {
                    nativeOnBackPressed()
                } catch (_: UnsatisfiedLinkError) {
                }
            }
            return true
        }
        if (event.keyCode == KeyEvent.KEYCODE_MENU) {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                try {
                    nativeOnMenuPressed()
                } catch (_: UnsatisfiedLinkError) {
                }
            }
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    @Suppress("DEPRECATION")
    override fun onBackPressed() {
        try {
            nativeOnBackPressed()
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    @Volatile private var activeRefreshRateHz: Float = 60f
    @Volatile private var maxRefreshRateHz: Float = 60f
    @Volatile private var minRefreshRateHz: Float = 60f
    @Volatile private var vrrSupported: Boolean = false
    @Volatile private var vrrEnabled: Boolean = true
    @Volatile private var activeSurface: Surface? = null
    @Volatile private var lastVotedFrameRateHz: Float = -1f
    private var displayListener: DisplayManager.DisplayListener? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        applyWindowDisplayMode()
        registerDisplayWatcher()
        enterImmersiveMode()
        registerNetworkWatcher()
        registerPackageWatcher()
    }

    override fun onResume() {
        super.onResume()
        notifyResumed()
        notifyStatusChanged()
    }

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        if (intent?.hasCategory(Intent.CATEGORY_HOME) == true) {
            try {
                nativeOnHomePressed()
            } catch (_: UnsatisfiedLinkError) {
            }
        }
    }

    override fun onPause() {
        rustStopVoiceSession()
        notifyPaused()
        super.onPause()
    }

    override fun onStop() {
        rustStopVoiceSession()
        notifyPaused()
        super.onStop()
    }

    override fun onDestroy() {
        rustStopVoiceSession()
        rustStopAirPlayNsd()
        stopGoogleCastDiscovery()
        rustAirPlayAudioStop()
        try {
            ttsEngine?.shutdown()
            ttsEngine = null
        } catch (_: Throwable) {
        }
        unregisterDisplayWatcher()
        unregisterPackageWatcher()
        unregisterNetworkWatcher()
        super.onDestroy()
    }

    private fun registerPackageWatcher() {
        try {
            val filter = IntentFilter().apply {
                addAction(Intent.ACTION_PACKAGE_ADDED)
                addAction(Intent.ACTION_PACKAGE_REMOVED)
                addAction(Intent.ACTION_PACKAGE_REPLACED)
                addAction(Intent.ACTION_PACKAGE_CHANGED)
                addDataScheme("package")
            }
            val recv = object : BroadcastReceiver() {
                override fun onReceive(context: Context?, intent: Intent?) {
                    notifyPackagesChanged()
                }
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(recv, filter, Context.RECEIVER_EXPORTED)
            } else {
                @Suppress("UnspecifiedRegisterReceiverFlag")
                registerReceiver(recv, filter)
            }
            packageReceiver = recv
        } catch (_: Throwable) {
        }
    }

    private fun unregisterPackageWatcher() {
        try {
            val recv = packageReceiver ?: return
            unregisterReceiver(recv)
            packageReceiver = null
        } catch (_: Throwable) {
        }
    }

    private fun registerNetworkWatcher() {
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            val req = NetworkRequest.Builder()
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .build()
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    notifyStatusChanged()
                }
                override fun onLost(network: Network) {
                    notifyStatusChanged()
                }
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                    notifyStatusChanged()
                }
            }
            cm.registerNetworkCallback(req, cb)
            netCallback = cb
        } catch (_: Throwable) {
        }
    }

    private fun unregisterNetworkWatcher() {
        try {
            val cb = netCallback ?: return
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            cm.unregisterNetworkCallback(cb)
            netCallback = null
        } catch (_: Throwable) {
        }
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        super.surfaceCreated(holder)
        notifyResumed()
        activeSurface = holder.surface
        lastVotedFrameRateHz = -1f
        applySurfaceFrameRate(holder.surface, maxRefreshRateHz, force = true)
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        activeSurface = null
        lastVotedFrameRateHz = -1f
        notifyPaused()
        super.surfaceDestroyed(holder)
    }

    private fun registerDisplayWatcher() {
        try {
            val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
            val listener = object : DisplayManager.DisplayListener {
                override fun onDisplayAdded(displayId: Int) {}
                override fun onDisplayRemoved(displayId: Int) {}
                override fun onDisplayChanged(displayId: Int) {
                    if (displayId == Display.DEFAULT_DISPLAY) {
                        refreshDisplayCapabilities()
                    }
                }
            }
            dm.registerDisplayListener(listener, null)
            displayListener = listener
        } catch (_: Throwable) {
        }
    }

    private fun unregisterDisplayWatcher() {
        try {
            val listener = displayListener ?: return
            val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
            dm?.unregisterDisplayListener(listener)
            displayListener = null
        } catch (_: Throwable) {
        }
    }

    private fun refreshDisplayCapabilities() {
        try {
            val d = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                display
            } else {
                @Suppress("DEPRECATION") windowManager.defaultDisplay
            } ?: return

            activeRefreshRateHz = d.refreshRate.coerceIn(20f, 240f)
            val modes = d.supportedModes
            val activeMode = d.mode
            val activePixels = (activeMode?.physicalWidth ?: 0) * (activeMode?.physicalHeight ?: 0)

            var bestPixels = 0
            if (modes != null) {
                for (m in modes) {
                    val px = m.physicalWidth * m.physicalHeight
                    if (px > bestPixels) bestPixels = px
                }
            }
            val targetPixels = if (activePixels > 0 && activePixels >= bestPixels) activePixels else bestPixels

            val rates = mutableListOf<Float>()
            var hasAltRates = false
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && activeMode != null) {
                val alts = activeMode.alternativeRefreshRates
                if (alts.isNotEmpty()) {
                    hasAltRates = true
                    for (r in alts) rates.add(r)
                }
            }
            if (modes != null) {
                for (m in modes) {
                    if (m.physicalWidth * m.physicalHeight == targetPixels || targetPixels == 0) {
                        rates.add(m.refreshRate)
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && m.alternativeRefreshRates.isNotEmpty()) {
                            hasAltRates = true
                            for (r in m.alternativeRefreshRates) rates.add(r)
                        }
                    }
                }
            }
            if (rates.isEmpty()) {
                rates.add(activeRefreshRateHz)
            }

            val maxHz = (rates.maxOrNull() ?: activeRefreshRateHz).coerceIn(24f, 240f)
            val minHz = (rates.minOrNull() ?: activeRefreshRateHz).coerceIn(20f, maxHz)
            maxRefreshRateHz = maxHz
            minRefreshRateHz = minHz

            var arrSupported = false
            try {
                val m = Display::class.java.methods.firstOrNull {
                    it.name == "hasArrSupport" && it.parameterCount == 0
                }
                if (m != null) {
                    arrSupported = (m.invoke(d) as? Boolean) == true
                }
            } catch (_: Throwable) {
            }

            val distinctRounded = rates.map { it.roundToInt() }.toSet().size
            vrrSupported = arrSupported || hasAltRates || distinctRounded > 1
        } catch (_: Throwable) {
        }
    }

    private fun applySurfaceFrameRate(surface: Surface?, targetHz: Float, force: Boolean = false) {
        try {
            if (surface == null || !surface.isValid || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
                return
            }
            val vote = if (!vrrEnabled || !vrrSupported) {
                maxRefreshRateHz.coerceIn(60f, 240f)
            } else if (targetHz <= 0.5f) {
                0f
            } else {
                targetHz.coerceIn(20f, maxRefreshRateHz.coerceAtLeast(60f))
            }
            if (!force && lastVotedFrameRateHz >= 0f && abs(vote - lastVotedFrameRateHz) < 0.75f && (vote == 0f) == (lastVotedFrameRateHz == 0f)) {
                return
            }
            lastVotedFrameRateHz = vote
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                surface.setFrameRate(
                    vote,
                    Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
                    Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
                )
            } else {
                surface.setFrameRate(
                    vote,
                    Surface.FRAME_RATE_COMPATIBILITY_DEFAULT
                )
            }
        } catch (_: Throwable) {
        }
    }

    private fun applyWindowDisplayMode() {
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                window.colorMode = android.content.pm.ActivityInfo.COLOR_MODE_WIDE_COLOR_GAMUT
            }
            refreshDisplayCapabilities()
            val lp = window.attributes
            if (vrrEnabled && vrrSupported) {
                // Allow SurfaceFlinger seamless VRR / ARR transitions instead of locking a single mode
                lp.preferredDisplayModeId = 0
                lp.preferredRefreshRate = 0f
                window.attributes = lp
                if (Build.VERSION.SDK_INT >= 35) {
                    try {
                        android.view.Window::class.java
                            .getMethod("setFrameRateBoostOnTouchEnabled", Boolean::class.javaPrimitiveType)
                            .invoke(window, true)
                    } catch (_: Throwable) {
                    }
                }
            } else {
                val d = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    display
                } else {
                    @Suppress("DEPRECATION") windowManager.defaultDisplay
                }
                val modes = d?.supportedModes
                val best = modes
                    ?.filter { it.refreshRate <= 240f }
                    ?.maxWithOrNull(compareBy<Display.Mode>({ it.physicalWidth * it.physicalHeight }, { it.refreshRate }))
                    ?: modes?.maxWithOrNull(compareBy<Display.Mode>({ it.physicalWidth * it.physicalHeight }, { it.refreshRate }))
                if (best != null) {
                    val fixedHz = best.refreshRate.coerceIn(24f, 240f)
                    activeRefreshRateHz = fixedHz
                    lp.preferredDisplayModeId = best.modeId
                    lp.preferredRefreshRate = fixedHz
                    window.attributes = lp
                } else {
                    lp.preferredDisplayModeId = 0
                    lp.preferredRefreshRate = maxRefreshRateHz.coerceIn(24f, 240f)
                    window.attributes = lp
                }
            }
        } catch (_: Throwable) {
        }
    }

    fun rustGetRefreshRate(): Float {
        return activeRefreshRateHz
    }

    fun rustGetMaxRefreshRate(): Float {
        return maxRefreshRateHz
    }

    fun rustIsVrrSupported(): Boolean {
        return vrrSupported
    }

    fun rustSetVrrEnabled(enabled: Boolean) {
        vrrEnabled = enabled
        runOnUiThread {
            applyWindowDisplayMode()
            applySurfaceFrameRate(
                activeSurface,
                if (enabled && vrrSupported) 0f else maxRefreshRateHz,
                force = true
            )
        }
    }

    fun rustSetTargetFrameRate(fps: Float) {
        applySurfaceFrameRate(activeSurface, fps, force = false)
    }

    fun rustSetFpsOverlay(enabled: Boolean, flags: Int): String {
        return try {
            val svcIntent = Intent(this, FpsOverlayService::class.java).apply {
                putExtra(FpsOverlayService.EXTRA_FLAGS, flags)
            }
            if (!enabled) {
                stopService(svcIntent)
                return "OFF"
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && !Settings.canDrawOverlays(this)) {
                try {
                    val permIntent = Intent(
                        Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                        Uri.parse("package:$packageName")
                    ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    startActivity(permIntent)
                } catch (_: Throwable) {
                }
                return "NEED_PERMISSION"
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(svcIntent)
            } else {
                startService(svcIntent)
            }
            "ON"
        } catch (t: Throwable) {
            "ERR:${t.message ?: t.javaClass.simpleName}"
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            enterImmersiveMode()
            notifyStatusChanged()
        }
    }

    @Suppress("DEPRECATION")
    private fun enterImmersiveMode() {
        window.decorView.systemUiVisibility = (
            View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                or View.SYSTEM_UI_FLAG_FULLSCREEN
                or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
            )
    }

    // --- JNI methods called directly from Rust (rust/src/bridge.rs) ---

    fun rustGetInstalledApps(): String {
        val pm = packageManager
        val seen = LinkedHashMap<String, JSONObject>()

        fun collect(intent: Intent, isLeanback: Boolean) {
            val resolved = pm.queryIntentActivities(intent, 0)
            for (ri in resolved) {
                val ai = ri.activityInfo ?: continue
                val pkg = ai.packageName ?: continue
                if (pkg == packageName) continue
                if (seen.containsKey(pkg)) continue

                val label = try {
                    ri.loadLabel(pm).toString().trim().ifEmpty { pkg }
                } catch (_: Throwable) {
                    pkg
                }
                val appInfo = ai.applicationInfo
                val isSystem = (appInfo.flags and ApplicationInfo.FLAG_SYSTEM) != 0
                val versionName = try {
                    pm.getPackageInfo(pkg, 0).versionName ?: ""
                } catch (_: Throwable) {
                    ""
                }

                val obj = JSONObject()
                obj.put("packageName", pkg)
                obj.put("label", label)
                obj.put("category", if (isLeanback) "tv" else "app")
                obj.put("isLeanback", isLeanback)
                obj.put("isSystemApp", isSystem)
                obj.put("versionName", versionName)
                seen[pkg] = obj
            }
        }

        collect(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LEANBACK_LAUNCHER), true)
        collect(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), false)

        val arr = JSONArray()
        for (obj in seen.values) arr.put(obj)
        return arr.toString()
    }

    private fun loadHighestResAppDrawable(pkg: String): Drawable? {
        val pm = packageManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.LOLLIPOP) {
            try {
                val la = getSystemService(Context.LAUNCHER_APPS_SERVICE) as? android.content.pm.LauncherApps
                val actInfo = la?.getActivityList(pkg, android.os.Process.myUserHandle())?.firstOrNull()
                if (actInfo != null) {
                    val hi = actInfo.getIcon(android.util.DisplayMetrics.DENSITY_XXXHIGH)
                    if (hi != null) return hi
                }
            } catch (_: Throwable) {
            }
        }
        try {
            val appInfo = pm.getApplicationInfo(pkg, 0)
            if (appInfo.icon != 0) {
                val res = pm.getResourcesForApplication(appInfo)
                val hi = res.getDrawableForDensity(appInfo.icon, android.util.DisplayMetrics.DENSITY_XXXHIGH, null)
                if (hi != null) return hi
            }
        } catch (_: Throwable) {
        }
        return try {
            pm.getApplicationIcon(pkg)
        } catch (_: Throwable) {
            try {
                pm.getApplicationBanner(pkg)
            } catch (_: Throwable) {
                null
            }
        }
    }

    fun rustGetAppIconRgba(pkg: String, targetSize: Int): ByteArray? {
        return try {
            val drawable: Drawable = loadHighestResAppDrawable(pkg) ?: return null

            val size = targetSize.coerceIn(128, 512)
            val bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
            val canvas = Canvas(bmp)

            // Clean dark-glass circular backdrop so transparent/irregular icons never look cut off
            val bgPaint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG)
            bgPaint.color = android.graphics.Color.rgb(22, 28, 44)
            canvas.drawRect(0f, 0f, size.toFloat(), size.toFloat(), bgPaint)

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                drawable is android.graphics.drawable.AdaptiveIconDrawable
            ) {
                // Adaptive icons use a 108dp canvas with a 66dp circular safe zone;
                // scale 1.25x centered so background fills edge-to-edge and logo sits cleanly inside!
                val inset = -(size * 0.14f).roundToInt()
                drawable.background?.let { bg ->
                    bg.setBounds(inset, inset, size - inset, size - inset)
                    bg.draw(canvas)
                }
                drawable.foreground?.let { fg ->
                    fg.setBounds(inset, inset, size - inset, size - inset)
                    fg.draw(canvas)
                }
            } else {
                // Render drawable to a temporary 1:1 bitmap to inspect whether corners are opaque or transparent
                val iw = drawable.intrinsicWidth.takeIf { it > 0 } ?: size
                val ih = drawable.intrinsicHeight.takeIf { it > 0 } ?: size
                val tmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
                val tmpCanvas = Canvas(tmp)
                val fitScale = minOf(size.toFloat() / iw.toFloat(), size.toFloat() / ih.toFloat())
                val fw = (iw * fitScale).roundToInt().coerceAtLeast(1)
                val fh = (ih * fitScale).roundToInt().coerceAtLeast(1)
                val fl = (size - fw) / 2
                val ft = (size - fh) / 2

                val hqFlags = android.graphics.Paint.ANTI_ALIAS_FLAG or
                    android.graphics.Paint.FILTER_BITMAP_FLAG or
                    android.graphics.Paint.DITHER_FLAG
                if (drawable is BitmapDrawable && drawable.bitmap != null) {
                    val paint = android.graphics.Paint(hqFlags)
                    tmpCanvas.drawBitmap(
                        drawable.bitmap,
                        null,
                        android.graphics.Rect(fl, ft, fl + fw, ft + fh),
                        paint
                    )
                } else {
                    drawable.setBounds(fl, ft, fl + fw, ft + fh)
                    drawable.draw(tmpCanvas)
                }

                // Sample mid-edges so both square AND rounded-square icons (e.g. VyseTV) fill the circle cleanly
                val mx = fl + fw / 2
                val my = ft + fh / 2
                val edgeInset = (size / 32).coerceAtLeast(4)
                val opaqueEdges = listOf(
                    android.graphics.Color.alpha(tmp.getPixel(mx, (ft + edgeInset).coerceIn(0, size - 1))),
                    android.graphics.Color.alpha(tmp.getPixel(mx, (ft + fh - edgeInset - 1).coerceIn(0, size - 1))),
                    android.graphics.Color.alpha(tmp.getPixel((fl + edgeInset).coerceIn(0, size - 1), my)),
                    android.graphics.Color.alpha(tmp.getPixel((fl + fw - edgeInset - 1).coerceIn(0, size - 1), my)),
                ).count { it >= 220 }

                val paint = android.graphics.Paint(hqFlags)
                if (opaqueEdges >= 3) {
                    // Opaque square / rounded-square icon (TizenTube, VyseTV, Astryx TV): fill circle edge-to-edge
                    val cropScale = maxOf(size.toFloat() / fw.toFloat(), size.toFloat() / fh.toFloat()) * 1.12f
                    val dw = (fw * cropScale).roundToInt()
                    val dh = (fh * cropScale).roundToInt()
                    val dl = (size - dw) / 2
                    val dt = (size - dh) / 2
                    canvas.drawBitmap(
                        tmp,
                        android.graphics.Rect(fl, ft, fl + fw, ft + fh),
                        android.graphics.Rect(dl, dt, dl + dw, dt + dh),
                        paint
                    )
                } else {
                    // Transparent/irregular logo (e.g. Play Store): center with comfortable 14% padding
                    val pad = (size * 0.14f).roundToInt()
                    canvas.drawBitmap(
                        tmp,
                        android.graphics.Rect(0, 0, size, size),
                        android.graphics.Rect(pad, pad, size - pad, size - pad),
                        paint
                    )
                }
                tmp.recycle()
            }

            val buf = java.nio.ByteBuffer.allocate(size * size * 4)
            bmp.copyPixelsToBuffer(buf)
            bmp.recycle()
            buf.array()
        } catch (_: Throwable) {
            null
        }
    }

    fun rustLaunchApp(pkg: String): Boolean {
        return try {
            val pm = packageManager
            val intent = pm.getLeanbackLaunchIntentForPackage(pkg)
                ?: pm.getLaunchIntentForPackage(pkg)
                ?: return false
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            startActivity(intent)
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun rustOpenAppInfo(pkg: String) {
        try {
            val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                data = Uri.parse("package:$pkg")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(intent)
        } catch (_: Throwable) {
        }
    }

    fun rustOpenUrl(url: String): Boolean {
        return try {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(intent)
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun rustUninstallApp(pkg: String) {
        try {
            val intent = Intent(Intent.ACTION_DELETE).apply {
                data = Uri.parse("package:$pkg")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(intent)
        } catch (_: Throwable) {
            try {
                @Suppress("DEPRECATION")
                val fallback = Intent(Intent.ACTION_UNINSTALL_PACKAGE).apply {
                    data = Uri.parse("package:$pkg")
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                startActivity(fallback)
            } catch (_: Throwable) {
                rustOpenAppInfo(pkg)
            }
        }
    }

    fun rustForceStopApp(pkg: String): String {
        if (pkg.isBlank()) return "ERR"
        if (pkg == packageName) return "SELF"
        return try {
            val am = getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            try {
                val forceStop = ActivityManager::class.java
                    .getMethod("forceStopPackage", String::class.java)
                forceStop.invoke(am, pkg)
                return "FORCED"
            } catch (_: Throwable) {
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                try {
                    am.killBackgroundProcesses(pkg)
                } catch (_: Throwable) {
                }
                rustOpenAppInfo(pkg)
                "SETTINGS"
            } else {
                am.killBackgroundProcesses(pkg)
                "KILLED"
            }
        } catch (_: Throwable) {
            rustOpenAppInfo(pkg)
            "SETTINGS"
        }
    }

    fun rustOpenSystemSettings(section: String) {
        val action = when (section) {
            "network" -> Settings.ACTION_WIFI_SETTINGS
            "apps" -> Settings.ACTION_APPLICATION_SETTINGS
            "display" -> Settings.ACTION_DISPLAY_SETTINGS
            "bluetooth" -> Settings.ACTION_BLUETOOTH_SETTINGS
            "dream" -> Settings.ACTION_DREAM_SETTINGS
            else -> Settings.ACTION_SETTINGS
        }
        try {
            startActivity(Intent(action).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (_: Throwable) {
            try {
                startActivity(Intent(Settings.ACTION_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            } catch (_: Throwable) {
            }
        }
    }

    fun rustGetLocalIp(): String {
        return try {
            val ifaces = NetworkInterface.getNetworkInterfaces()
            while (ifaces != null && ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                val name = iface.name.lowercase()
                if (name.contains("tun") || name.contains("ppp") || name.contains("nord")) continue
                val addrs = iface.inetAddresses
                while (addrs.hasMoreElements()) {
                    val addr = addrs.nextElement()
                    if (!addr.isLoopbackAddress && addr is Inet4Address) {
                        val ip = addr.hostAddress ?: continue
                        if (ip.startsWith("192.168.") || ip.startsWith("10.") || ip.startsWith("172.")) {
                            return ip
                        }
                    }
                }
            }
            "127.0.0.1"
        } catch (_: Throwable) {
            "127.0.0.1"
        }
    }

    fun rustIsMusicActive(): Boolean {
        return try {
            val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
            am.isMusicActive
        } catch (_: Throwable) {
            false
        }
    }

    fun rustMediaPlayPause() {
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
            val now = android.os.SystemClock.uptimeMillis()
            am.dispatchMediaKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE, 0))
            am.dispatchMediaKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE, 0))
        } catch (_: Throwable) {
        }
    }

    fun rustTriggerSleep() {
        try {
            val dream = Intent(Intent.ACTION_MAIN).apply {
                setClassName("com.android.systemui", "com.android.systemui.Somnambulator")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(dream)
        } catch (_: Throwable) {
            rustOpenSystemSettings("dream")
        }
    }

    fun rustOpenTvInputs(): Boolean {
        val candidates = listOf(
            Intent("com.android.tv.action.OPEN_INPUTS"),
            Intent(Intent.ACTION_VIEW, Uri.parse("content://android.media.tv/channel")),
            Intent(Intent.ACTION_VIEW, Uri.parse("content://android.media.tv/passthrough")),
            Intent(Settings.ACTION_DISPLAY_SETTINGS)
        )
        for (i in candidates) {
            try {
                i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                if (i.resolveActivity(packageManager) != null) {
                    startActivity(i)
                    return true
                }
            } catch (_: Throwable) {
            }
        }
        return false
    }

    fun rustExportBackup(json: String): String {
        return try {
            if (json.toByteArray(Charsets.UTF_8).size > 512 * 1024) {
                return "ERR:Backup exceeds 512 KiB size limit"
            }
            val f = File(filesDir, "astryx_launcher_backup.json")
            f.writeText(json)
            f.absolutePath
        } catch (t: Throwable) {
            "ERR:${t.message ?: "export failed"}"
        }
    }

    fun rustImportBackup(): String {
        return try {
            val f = File(filesDir, "astryx_launcher_backup.json")
            if (!f.isFile || f.length() <= 0L || f.length() > 512L * 1024L) {
                return ""
            }
            f.readText()
        } catch (_: Throwable) {
            ""
        }
    }

    fun rustIsDefaultHome(): Boolean {
        return try {
            val intent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
            val ri = packageManager.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)
            ri?.activityInfo?.packageName == packageName
        } catch (_: Throwable) {
            false
        }
    }

    fun rustOpenHomeSettings(): Boolean {
        val candidates = mutableListOf<Intent>()
        candidates.add(Intent(Settings.ACTION_HOME_SETTINGS))
        candidates.add(Intent(Settings.ACTION_MANAGE_DEFAULT_APPS_SETTINGS))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            try {
                val rm = getSystemService(RoleManager::class.java)
                if (rm != null && rm.isRoleAvailable(RoleManager.ROLE_HOME)) {
                    candidates.add(rm.createRequestRoleIntent(RoleManager.ROLE_HOME))
                }
            } catch (_: Throwable) {
            }
        }
        val pm = packageManager
        for (intent in candidates) {
            try {
                if (intent.resolveActivity(pm) != null) {
                    intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    startActivity(intent)
                    return true
                }
            } catch (_: Throwable) {
            }
        }
        // Final fallback: Android TV system chooser for HOME
        return try {
            val homeIntent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
            val chooser = Intent.createChooser(homeIntent, "Choose Default Home Launcher")
            chooser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            startActivity(chooser)
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun rustGetSystemStatus(): String {
        val obj = JSONObject()
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            val net = cm.activeNetwork
            val caps = if (net != null) cm.getNetworkCapabilities(net) else null
            val connected = caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            val netType = when {
                caps == null -> "Offline"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "Ethernet"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "Wi-Fi"
                else -> "Online"
            }
            var vpnActive = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
            if (!vpnActive) {
                @Suppress("DEPRECATION")
                for (n in cm.allNetworks) {
                    val c = cm.getNetworkCapabilities(n)
                    if (c != null && c.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
                        vpnActive = true
                        break
                    }
                }
            }

            val am = getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val mi = ActivityManager.MemoryInfo()
            am.getMemoryInfo(mi)
            val ramFreeMb = (mi.availMem / (1024L * 1024L)).toInt()
            val ramTotalMb = (mi.totalMem / (1024L * 1024L)).toInt()

            val stat = StatFs(Environment.getDataDirectory().path)
            val freeGb = ((stat.availableBytes.toDouble() / 1_073_741_824.0) * 10.0).roundToInt() / 10.0
            val totalGb = ((stat.totalBytes.toDouble() / 1_073_741_824.0) * 10.0).roundToInt() / 10.0

            obj.put("networkType", netType)
            obj.put("isConnected", connected)
            obj.put("isVpnActive", vpnActive)
            obj.put("deviceModel", Build.MODEL ?: "Android TV")
            obj.put("androidVersion", Build.VERSION.RELEASE ?: "12")
            obj.put("ramFreeMb", ramFreeMb)
            obj.put("ramTotalMb", ramTotalMb)
            obj.put("storageFreeGb", freeGb)
            obj.put("storageTotalGb", totalGb)
        } catch (_: Throwable) {
        }
        return obj.toString()
    }

    fun rustClearRam(): Int {
        return try {
            val am = getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val pm = packageManager
            val packages = pm.getInstalledApplications(0)
            for (app in packages) {
                val pkg = app.packageName ?: continue
                if (pkg == packageName) continue
                // Never kill active VPN services
                if (pkg.contains("vpn", ignoreCase = true)) continue
                try {
                    am.killBackgroundProcesses(pkg)
                } catch (_: Throwable) {
                }
            }
            Runtime.getRuntime().gc()
            val mi = ActivityManager.MemoryInfo()
            am.getMemoryInfo(mi)
            (mi.availMem / (1024L * 1024L)).toInt()
        } catch (_: Throwable) {
            0
        }
    }

    fun rustGetPref(key: String): String {
        return prefs.getString(key, "") ?: ""
    }

    fun rustSetPref(key: String, value: String) {
        prefs.edit().putString(key, value).apply()
    }

    fun rustGetAppVersion(): String {
        return try {
            packageManager.getPackageInfo(packageName, 0).versionName ?: "1.0.0"
        } catch (_: Throwable) {
            "1.0.0"
        }
    }

    fun rustGetCacheDir(): String {
        return cacheDir.absolutePath
    }

    fun rustInstallApk(apkPath: String): String {
        return try {
            val file = File(apkPath).canonicalFile
            val cachePrefix = cacheDir.canonicalFile.path + File.separator
            if (!file.path.startsWith(cachePrefix)) {
                return "ERR:Refused APK outside app cache directory"
            }
            if (!file.exists() || file.length() < 100_000L) {
                return "ERR:Downloaded APK file is missing or incomplete"
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !packageManager.canRequestPackageInstalls()) {
                val permIntent = Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:$packageName")
                ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                try {
                    startActivity(permIntent)
                } catch (_: Throwable) {
                }
                return "NEED_PERMISSION"
            }

            val installer = packageManager.packageInstaller
            val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
            params.setAppPackageName(packageName)
            params.setSize(file.length())
            val sessionId = installer.createSession(params)
            var session: PackageInstaller.Session? = null
            var committed = false
            try {
                session = installer.openSession(sessionId)
                session.openWrite("astryx_update", 0, file.length()).use { out ->
                    FileInputStream(file).use { input ->
                        val buf = ByteArray(65_536)
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            out.write(buf, 0, n)
                        }
                    }
                    session.fsync(out)
                }

                val callbackIntent = Intent(this, UpdateInstallReceiver::class.java)
                val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
                } else {
                    PendingIntent.FLAG_UPDATE_CURRENT
                }
                val pending = PendingIntent.getBroadcast(this, sessionId, callbackIntent, flags)
                session.commit(pending.intentSender)
                committed = true
                "OK"
            } finally {
                if (!committed) {
                    try {
                        session?.abandon()
                    } catch (_: Throwable) {
                    }
                }
                try {
                    session?.close()
                } catch (_: Throwable) {
                }
            }
        } catch (t: Throwable) {
            "ERR:${t.message ?: t.javaClass.simpleName}"
        }
    }

    // =========================================================================
    // Native Gemini Voice Capture (16kHz PCM -> WAV + VAD) & Expressive Audio Playback
    // =========================================================================

    @Volatile private var isRecordingVoice = false
    @Volatile private var voiceAutoStopped = false
    @Volatile private var currentMicLevel = 0f
    @Volatile private var recordedWavBytes: ByteArray = ByteArray(0)
    @Volatile private var recordThread: Thread? = null

    @Volatile private var isPlayingSpeech = false
    @Volatile private var stopSpeechRequested = false
    @Volatile private var currentSpeakLevel = 0f
    @Volatile private var activeAudioTrack: AudioTrack? = null
    @Volatile private var ttsEngine: TextToSpeech? = null
    @Volatile private var ttsReady = false

    private fun ensureTts() {
        if (ttsEngine != null) return
        runOnUiThread {
            try {
                if (ttsEngine == null) {
                    ttsEngine = TextToSpeech(applicationContext) { status ->
                        if (status == TextToSpeech.SUCCESS) {
                            ttsEngine?.language = Locale.UK
                            ttsEngine?.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
                                override fun onStart(utteranceId: String?) {
                                    isPlayingSpeech = true
                                    currentSpeakLevel = 0.55f
                                }
                                override fun onDone(utteranceId: String?) {
                                    isPlayingSpeech = false
                                    currentSpeakLevel = 0f
                                }
                                @Deprecated("Deprecated in Java")
                                override fun onError(utteranceId: String?) {
                                    isPlayingSpeech = false
                                    currentSpeakLevel = 0f
                                }
                            })
                            ttsReady = true
                        }
                    }
                }
            } catch (_: Throwable) {
            }
        }
    }

    fun rustStartVoiceRecording(): String {
        return try {
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                runOnUiThread {
                    try {
                        requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 901)
                    } catch (_: Throwable) {
                    }
                }
                return "NEED_MIC_PERMISSION"
            }
            rustStopSpeaking()
            if (isRecordingVoice) {
                return "OK"
            }

            val sampleRate = 16_000
            val minBuf = AudioRecord.getMinBufferSize(
                sampleRate,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT
            ).coerceAtLeast(3200)

            var recorder: AudioRecord? = null
            val sources = intArrayOf(
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                MediaRecorder.AudioSource.MIC,
                MediaRecorder.AudioSource.DEFAULT
            )
            for (src in sources) {
                try {
                    val r = AudioRecord(
                        src,
                        sampleRate,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        minBuf * 2
                    )
                    if (r.state == AudioRecord.STATE_INITIALIZED) {
                        recorder = r
                        break
                    } else {
                        r.release()
                    }
                } catch (_: Throwable) {
                }
            }
            val rec = recorder ?: return "ERR:No microphone found (connect BT mic/earbuds or use Phone Companion)"

            // Route Bluetooth headset/remote SCO mic if available
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            var scoStarted = false
            try {
                if (am != null && am.isBluetoothScoAvailableOffCall && !am.isBluetoothScoOn) {
                    @Suppress("DEPRECATION")
                    am.startBluetoothSco()
                    @Suppress("DEPRECATION")
                    am.isBluetoothScoOn = true
                    scoStarted = true
                }
            } catch (_: Throwable) {
            }

            recordedWavBytes = ByteArray(0)
            voiceAutoStopped = false
            currentMicLevel = 0f
            isRecordingVoice = true

            recordThread = Thread {
                val pcmOut = ByteArrayOutputStream(sampleRate * 2 * 8)
                val shortBuf = ShortArray(1024)
                val byteChunk = ByteArray(2048)
                var heardSpeech = false
                var speechFrames = 0
                var silenceSince = 0L
                val startedAt = System.currentTimeMillis()

                try {
                    rec.startRecording()
                    while (isRecordingVoice) {
                        val n = rec.read(shortBuf, 0, shortBuf.size)
                        if (n > 0) {
                            var sumSq = 0.0
                            for (i in 0 until n) {
                                val s = shortBuf[i].toInt()
                                byteChunk[i * 2] = (s and 0xFF).toByte()
                                byteChunk[i * 2 + 1] = ((s shr 8) and 0xFF).toByte()
                                val norm = s / 32768.0
                                sumSq += norm * norm
                            }
                            pcmOut.write(byteChunk, 0, n * 2)

                            val rms = sqrt(sumSq / n).toFloat()
                            val boosted = (rms * 5.2f).coerceIn(0f, 1f)
                            currentMicLevel = currentMicLevel * 0.55f + boosted * 0.45f

                            val now = System.currentTimeMillis()
                            if (boosted > 0.11f) {
                                speechFrames++
                                if (speechFrames >= 4) {
                                    heardSpeech = true
                                }
                                silenceSince = 0L
                            } else if (heardSpeech) {
                                if (silenceSince == 0L) {
                                    silenceSince = now
                                } else if (now - silenceSince >= 1250L) {
                                    voiceAutoStopped = true
                                    isRecordingVoice = false
                                    break
                                }
                            }
                            if (now - startedAt >= 12_000L) {
                                voiceAutoStopped = true
                                isRecordingVoice = false
                                break
                            }
                        } else {
                            Thread.sleep(15)
                        }
                    }
                } catch (_: Throwable) {
                } finally {
                    currentMicLevel = 0f
                    isRecordingVoice = false
                    try {
                        rec.stop()
                    } catch (_: Throwable) {
                    }
                    try {
                        rec.release()
                    } catch (_: Throwable) {
                    }
                    if (scoStarted) {
                        try {
                            @Suppress("DEPRECATION")
                            am?.isBluetoothScoOn = false
                            @Suppress("DEPRECATION")
                            am?.stopBluetoothSco()
                        } catch (_: Throwable) {
                        }
                    }
                    val pcm = pcmOut.toByteArray()
                    if (pcm.size >= 1600) {
                        recordedWavBytes = wrapPcmAsWav(pcm, sampleRate, 1, 16)
                    }
                }
            }.apply {
                name = "astryx-voice-rec"
                isDaemon = true
                start()
            }
            ensureTts()
            "OK"
        } catch (t: Throwable) {
            isRecordingVoice = false
            "ERR:${t.message ?: t.javaClass.simpleName}"
        }
    }

    fun rustStopVoiceRecording(): ByteArray {
        isRecordingVoice = false
        try {
            recordThread?.join(600)
        } catch (_: Throwable) {
        }
        recordThread = null
        currentMicLevel = 0f
        voiceAutoStopped = false
        val out = recordedWavBytes
        recordedWavBytes = ByteArray(0)
        return out
    }

    fun rustIsVoiceRecording(): Boolean = isRecordingVoice

    fun rustIsVoiceAutoStopped(): Boolean = voiceAutoStopped

    fun rustGetVoiceLevel(): Float = currentMicLevel

    private fun wrapPcmAsWav(pcm: ByteArray, sampleRate: Int, channels: Int, bitsPerSample: Int): ByteArray {
        val byteRate = sampleRate * channels * (bitsPerSample / 8)
        val blockAlign = (channels * (bitsPerSample / 8)).toShort()
        val out = ByteBuffer.allocate(44 + pcm.size).order(ByteOrder.LITTLE_ENDIAN)
        out.put("RIFF".toByteArray(Charsets.US_ASCII))
        out.putInt(36 + pcm.size)
        out.put("WAVE".toByteArray(Charsets.US_ASCII))
        out.put("fmt ".toByteArray(Charsets.US_ASCII))
        out.putInt(16)
        out.putShort(1) // PCM
        out.putShort(channels.toShort())
        out.putInt(sampleRate)
        out.putInt(byteRate)
        out.putShort(blockAlign)
        out.putShort(bitsPerSample.toShort())
        out.put("data".toByteArray(Charsets.US_ASCII))
        out.putInt(pcm.size)
        out.put(pcm)
        return out.array()
    }

    fun rustPlayWavBytes(wav: ByteArray): Boolean {
        if (wav.size < 48) return false
        return try {
            rustStopSpeaking()
            val bb = ByteBuffer.wrap(wav).order(ByteOrder.LITTLE_ENDIAN)
            if (wav[0] != 'R'.code.toByte() || wav[1] != 'I'.code.toByte()) return false
            var pos = 12
            var sampleRate = 24_000
            var channels = 1
            var dataStart = -1
            var dataLen = 0
            while (pos + 8 <= wav.size) {
                val c0 = wav[pos].toInt().toChar()
                val c1 = wav[pos + 1].toInt().toChar()
                val c2 = wav[pos + 2].toInt().toChar()
                val c3 = wav[pos + 3].toInt().toChar()
                val chunkSizeU = bb.getInt(pos + 4).toLong() and 0xFFFF_FFFFL
                val chunkDataLong = pos.toLong() + 8L
                val wavSizeLong = wav.size.toLong()
                if (chunkDataLong > wavSizeLong) break
                val chunkData = chunkDataLong.toInt()
                if (c0 == 'f' && c1 == 'm' && c2 == 't' && c3 == ' ' && chunkDataLong + 16L <= wavSizeLong) {
                    channels = bb.getShort(chunkData + 2).toInt().coerceIn(1, 2)
                    sampleRate = bb.getInt(chunkData + 4).coerceIn(8_000, 48_000)
                } else if (c0 == 'd' && c1 == 'a' && c2 == 't' && c3 == 'a') {
                    dataStart = chunkData
                    val avail = (wavSizeLong - chunkDataLong).coerceAtLeast(0L)
                    dataLen = minOf(chunkSizeU, avail).coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
                    break
                }
                val nextPos = chunkDataLong + chunkSizeU + (chunkSizeU and 1L)
                if (nextPos <= pos.toLong() || nextPos > wavSizeLong) break
                pos = nextPos.toInt()
            }
            if (dataStart < 0 || dataLen <= 0) return false

            val chMask = if (channels == 2) AudioFormat.CHANNEL_OUT_STEREO else AudioFormat.CHANNEL_OUT_MONO
            val minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
                .coerceAtLeast(4096)

            val track = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build()
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(sampleRate)
                        .setChannelMask(chMask)
                        .build()
                )
                .setBufferSizeInBytes(minBuf * 2)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build()

            activeAudioTrack = track
            stopSpeechRequested = false
            isPlayingSpeech = true

            Thread {
                try {
                    track.play()
                    var offset = dataStart
                    val end = dataStart + dataLen
                    val step = 2048
                    while (offset < end && !stopSpeechRequested) {
                        val n = (end - offset).coerceAtMost(step)
                        var sumSq = 0.0
                        val samples = n / 2
                        if (samples > 0) {
                            for (i in 0 until samples) {
                                val lo = wav[offset + i * 2].toInt() and 0xFF
                                val hi = wav[offset + i * 2 + 1].toInt()
                                val s = ((hi shl 8) or lo).toShort().toInt()
                                val norm = s / 32768.0
                                sumSq += norm * norm
                            }
                            val rms = sqrt(sumSq / samples).toFloat()
                            currentSpeakLevel = currentSpeakLevel * 0.5f + (rms * 4.2f).coerceIn(0.08f, 1f) * 0.5f
                        }
                        val written = track.write(wav, offset, n)
                        if (written <= 0) break
                        offset += written
                    }
                } catch (_: Throwable) {
                } finally {
                    currentSpeakLevel = 0f
                    isPlayingSpeech = false
                    try {
                        track.stop()
                    } catch (_: Throwable) {
                    }
                    try {
                        track.release()
                    } catch (_: Throwable) {
                    }
                    if (activeAudioTrack === track) {
                        activeAudioTrack = null
                    }
                }
            }.apply {
                name = "astryx-tts-play"
                isDaemon = true
                start()
            }
            true
        } catch (_: Throwable) {
            isPlayingSpeech = false
            currentSpeakLevel = 0f
            false
        }
    }

    fun rustSpeakFallbackTts(text: String) {
        ensureTts()
        runOnUiThread {
            try {
                if (ttsReady) {
                    ttsEngine?.speak(text, TextToSpeech.QUEUE_FLUSH, null, "gemini_reply")
                }
            } catch (_: Throwable) {
            }
        }
    }

    fun rustStopSpeaking() {
        stopSpeechRequested = true
        isPlayingSpeech = false
        currentSpeakLevel = 0f
        try {
            activeAudioTrack?.pause()
            activeAudioTrack?.flush()
            activeAudioTrack?.stop()
        } catch (_: Throwable) {
        }
        try {
            ttsEngine?.stop()
        } catch (_: Throwable) {
        }
    }

    fun rustStopVoiceSession() {
        isRecordingVoice = false
        rustStopSpeaking()
    }

    fun rustIsSpeaking(): Boolean = isPlayingSpeech

    fun rustGetSpeakLevel(): Float {
        if (!isPlayingSpeech) return 0f
        // If using system TTS fallback where PCM isn't directly sampled, synthesize smooth speech cadence
        if (activeAudioTrack == null) {
            val t = System.currentTimeMillis() / 110.0
            return (0.35 + 0.35 * kotlin.math.sin(t) * kotlin.math.cos(t * 1.7)).toFloat().coerceIn(0.1f, 0.85f)
        }
        return currentSpeakLevel
    }

    // =========================================================================
    // AirPlay (NSD/mDNS + RAOP AudioTrack) & Google Cast Discovery / Launcher
    // =========================================================================

    private val nsdManager: NsdManager? by lazy {
        getSystemService(Context.NSD_SERVICE) as? NsdManager
    }
    private val airPlayNsdLock = Any()
    private var airPlayVideoRegListener: NsdManager.RegistrationListener? = null
    private var airPlayAudioRegListener: NsdManager.RegistrationListener? = null
    private var multicastLock: WifiManager.MulticastLock? = null

    private var googleCastDiscListener: NsdManager.DiscoveryListener? = null
    private val discoveredCastDevices = ConcurrentHashMap<String, JSONObject>()
    private val resolveQueue = ArrayDeque<NsdServiceInfo>()
    private val resolveLock = Any()
    @Volatile
    private var isResolvingCast = false

    private var airPlayAudioTrack: AudioTrack? = null
    private val airPlayAudioLock = Any()

    fun rustGetAirPlayDeviceId(): String {
        val existing = prefs.getString("airplay_device_id", "") ?: ""
        if (existing.matches(Regex("^([0-9A-F]{2}:){5}[0-9A-F]{2}$"))) {
            return existing
        }
        val seed = try {
            @Suppress("HardwareIds")
            Settings.Secure.getString(contentResolver, Settings.Secure.ANDROID_ID)
                ?.filter { it.isLetterOrDigit() }
                ?.uppercase(Locale.US)
                .orEmpty()
        } catch (_: Throwable) {
            ""
        }.ifEmpty {
            UUID.randomUUID().toString().replace("-", "").uppercase(Locale.US)
        }
        val padded = (seed + "A57F01B2").take(8).padEnd(8, '0')
        val hex = padded.map {
            if (it in '0'..'9' || it in 'A'..'F') it else ((it.code % 6) + 'A'.code).toChar()
        }.joinToString("")
        val mac = "AA:57:${hex.substring(0, 2)}:${hex.substring(2, 4)}:${hex.substring(4, 6)}:${hex.substring(6, 8)}"
        prefs.edit().putString("airplay_device_id", mac).apply()
        return mac
    }

    fun rustStartAirPlayNsd(deviceName: String, deviceId: String, videoPort: Int, audioPort: Int): Boolean {
        synchronized(airPlayNsdLock) {
            rustStopAirPlayNsd()
            val mgr = nsdManager ?: return false
            return try {
                try {
                    val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                    val lock = wm?.createMulticastLock("astryx_airplay_mdns")
                    lock?.setReferenceCounted(false)
                    lock?.acquire()
                    multicastLock = lock
                } catch (_: Throwable) {
                }

                val cleanName = deviceName.trim().ifEmpty { "Astryx TV" }.take(48)
                val cleanId = deviceId.trim().ifEmpty { rustGetAirPlayDeviceId() }

                // Advertise strictly _raop._tcp. (Classic AirPlay 1 unencrypted PCM Audio)
                // so iOS/macOS does not attempt FairPlay/HomeKit /pair-setup on port 7000.
                val raopPrefix = cleanId.replace(":", "")
                val audioInfo = NsdServiceInfo().apply {
                    serviceName = "${raopPrefix}@${cleanName.take(40)}"
                    serviceType = "_raop._tcp."
                    port = audioPort
                    setAttribute("txtvers", "1")
                    setAttribute("ch", "2")
                    setAttribute("cn", "0")
                    setAttribute("et", "0")
                    setAttribute("md", "0,1,2")
                    setAttribute("pw", "false")
                    setAttribute("sm", "false")
                    setAttribute("sr", "44100")
                    setAttribute("ss", "16")
                    setAttribute("sv", "false")
                    setAttribute("tp", "UDP")
                    setAttribute("vn", "3")
                    setAttribute("vs", "130.14")
                    setAttribute("am", "Shairport")
                    setAttribute("sf", "0x4")
                }
                val audioListener = object : NsdManager.RegistrationListener {
                    override fun onServiceRegistered(info: NsdServiceInfo) {}
                    override fun onRegistrationFailed(info: NsdServiceInfo, errorCode: Int) {}
                    override fun onServiceUnregistered(info: NsdServiceInfo) {}
                    override fun onUnregistrationFailed(info: NsdServiceInfo, errorCode: Int) {}
                }
                airPlayAudioRegListener = audioListener
                mgr.registerService(audioInfo, NsdManager.PROTOCOL_DNS_SD, audioListener)
                true
            } catch (_: Throwable) {
                false
            }
        }
    }

    fun rustStopAirPlayNsd() {
        synchronized(airPlayNsdLock) {
            val mgr = nsdManager
            airPlayVideoRegListener?.let { listener ->
                try {
                    mgr?.unregisterService(listener)
                } catch (_: Throwable) {
                }
            }
            airPlayVideoRegListener = null

            airPlayAudioRegListener?.let { listener ->
                try {
                    mgr?.unregisterService(listener)
                } catch (_: Throwable) {
                }
            }
            airPlayAudioRegListener = null

            multicastLock?.let { lock ->
                try {
                    if (lock.isHeld) lock.release()
                } catch (_: Throwable) {
                }
            }
            multicastLock = null
        }
    }

    private fun stopGoogleCastDiscovery() {
        val mgr = nsdManager
        googleCastDiscListener?.let { listener ->
            try {
                mgr?.stopServiceDiscovery(listener)
            } catch (_: Throwable) {
            }
        }
        googleCastDiscListener = null
        synchronized(resolveLock) {
            resolveQueue.clear()
            isResolvingCast = false
        }
    }

    private fun processNextCastResolve() {
        val mgr = nsdManager ?: return
        val next: NsdServiceInfo?
        synchronized(resolveLock) {
            if (isResolvingCast || resolveQueue.isEmpty()) return
            isResolvingCast = true
            next = resolveQueue.removeFirst()
        }
        if (next == null) return
        try {
            @Suppress("DEPRECATION")
            mgr.resolveService(next, object : NsdManager.ResolveListener {
                override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                    synchronized(resolveLock) {
                        isResolvingCast = false
                    }
                    processNextCastResolve()
                }

                override fun onServiceResolved(resolved: NsdServiceInfo) {
                    try {
                        val attrs = resolved.attributes
                        fun attr(k: String): String {
                            val b = attrs[k] ?: return ""
                            return String(b, Charsets.UTF_8)
                                .replace(Regex("[\\u0000-\\u001F\\u007F]"), " ")
                                .trim()
                                .take(MAX_TXT_ATTR_LEN)
                        }
                        @Suppress("DEPRECATION")
                        val ip = (resolved.host?.hostAddress ?: "").take(64)
                        val localIp = rustGetLocalIp()
                        val rawName = resolved.serviceName
                            ?.replace(Regex("[\\u0000-\\u001F\\u007F]"), " ")
                            ?.trim()
                            ?.take(MAX_TXT_ATTR_LEN)
                            ?: "Google Cast Device"
                        val name = attr("fn").ifEmpty { rawName }
                        val model = attr("md").ifEmpty { "Chromecast" }
                        val status = attr("rs")
                        val key = "${rawName}@$ip:${resolved.port}"
                        if (discoveredCastDevices.size < MAX_CAST_DEVICES || discoveredCastDevices.containsKey(key)) {
                            val obj = JSONObject().apply {
                                put("name", name)
                                put("model", model)
                                put("status", status)
                                put("ip", ip)
                                put("port", resolved.port)
                                put("isThisTv", ip.isNotEmpty() && ip == localIp)
                            }
                            discoveredCastDevices[key] = obj
                            notifyStatusChanged()
                        }
                    } catch (_: Throwable) {
                    } finally {
                        synchronized(resolveLock) {
                            isResolvingCast = false
                        }
                        processNextCastResolve()
                    }
                }
            })
        } catch (_: Throwable) {
            synchronized(resolveLock) {
                isResolvingCast = false
            }
        }
    }

    fun rustRefreshGoogleCastDiscovery() {
        val mgr = nsdManager ?: return
        stopGoogleCastDiscovery()
        discoveredCastDevices.clear()
        try {
            val listener = object : NsdManager.DiscoveryListener {
                override fun onDiscoveryStarted(regType: String) {}
                override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                    synchronized(resolveLock) {
                        if (resolveQueue.size < MAX_RESOLVE_QUEUE) {
                            resolveQueue.addLast(serviceInfo)
                        }
                    }
                    processNextCastResolve()
                }
                override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                    val prefix = "${serviceInfo.serviceName}@"
                    discoveredCastDevices.keys.filter { it.startsWith(prefix) }.forEach {
                        discoveredCastDevices.remove(it)
                    }
                    notifyStatusChanged()
                }
                override fun onDiscoveryStopped(serviceType: String) {}
                override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                    stopGoogleCastDiscovery()
                }
                override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
            }
            googleCastDiscListener = listener
            mgr.discoverServices("_googlecast._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (_: Throwable) {
        }
    }

    fun rustGetCastEnvironmentJson(): String {
        val obj = JSONObject()
        try {
            val pm = packageManager
            var castInstalled = false
            var castVersion = ""
            try {
                val pi = pm.getPackageInfo("com.google.android.apps.mediashell", 0)
                if (pi.applicationInfo?.enabled != false) {
                    castInstalled = true
                    castVersion = pi.versionName ?: ""
                }
            } catch (_: Throwable) {
            }

            var friendlyName = ""
            var castStatus = ""
            val devicesArr = JSONArray()
            for (d in discoveredCastDevices.values) {
                devicesArr.put(d)
                if (d.optBoolean("isThisTv", false)) {
                    if (friendlyName.isEmpty()) friendlyName = d.optString("name", "")
                    if (castStatus.isEmpty()) castStatus = d.optString("status", "")
                }
            }

            if (friendlyName.isEmpty()) {
                friendlyName = try {
                    Settings.Global.getString(contentResolver, "device_name")?.trim().orEmpty()
                } catch (_: Throwable) {
                    ""
                }.ifEmpty { Build.MODEL ?: "Google TV" }
            }
            if (castStatus.isEmpty()) {
                castStatus = if (castInstalled) "Ready to Cast" else "Not Installed"
            }

            val thirdPartyCandidates = listOf(
                "com.ionitech.airscreen" to "AirScreen",
                "com.softmedia.receiver" to "AirPlay / DLNA Receiver",
                "com.waxrain.airplaydmr3" to "AirPin PRO",
                "com.waxrain.airplaydmr2" to "AirPin",
                "com.apowersoft.mirror.tv" to "ApowerMirror TV",
            )
            val thirdPartyArr = JSONArray()
            for ((pkg, fallbackLabel) in thirdPartyCandidates) {
                try {
                    val ai = pm.getApplicationInfo(pkg, 0)
                    val label = pm.getApplicationLabel(ai).toString().ifBlank { fallbackLabel }
                    thirdPartyArr.put(JSONObject().apply {
                        put("packageName", pkg)
                        put("label", label)
                    })
                } catch (_: Throwable) {
                }
            }

            obj.put("googleCastInstalled", castInstalled)
            obj.put("googleCastVersion", castVersion)
            obj.put("googleCastFriendlyName", friendlyName)
            obj.put("googleCastStatus", castStatus)
            obj.put("deviceMacId", rustGetAirPlayDeviceId())
            obj.put("discoveredCastDevices", devicesArr)
            obj.put("thirdPartyCastApps", thirdPartyArr)
        } catch (_: Throwable) {
        }
        return obj.toString()
    }

    fun rustOpenGoogleCast(): String {
        val pkg = "com.google.android.apps.mediashell"
        val installed = try {
            packageManager.getPackageInfo(pkg, 0)
            true
        } catch (_: Throwable) {
            false
        }
        if (!installed) {
            rustOpenCastSettings()
            return "NOT_INSTALLED"
        }

        val intents = listOfNotNull(
            Intent(Intent.ACTION_MAIN).apply {
                addCategory(Intent.CATEGORY_LAUNCHER)
                setClassName(pkg, "org.chromium.chromecast.shell.CastWebContentsActivity")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            },
            packageManager.getLeanbackLaunchIntentForPackage(pkg)?.apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            },
            packageManager.getLaunchIntentForPackage(pkg)?.apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        )
        for (i in intents) {
            try {
                if (i.resolveActivity(packageManager) != null) {
                    startActivity(i)
                    return "LAUNCHED"
                }
            } catch (_: Throwable) {
            }
        }
        rustOpenCastSettings()
        return "OPENED_SETTINGS"
    }

    fun rustOpenCastSettings(): Boolean {
        val candidates = mutableListOf(
            Intent(Settings.ACTION_CAST_SETTINGS),
        )
        try {
            packageManager.getPackageInfo("com.google.android.apps.mediashell", 0)
            candidates.add(
                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                    data = Uri.parse("package:com.google.android.apps.mediashell")
                }
            )
        } catch (_: Throwable) {
        }
        candidates.add(Intent(Settings.ACTION_DISPLAY_SETTINGS))
        candidates.add(Intent(Settings.ACTION_SETTINGS))

        for (i in candidates) {
            try {
                i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                if (i.resolveActivity(packageManager) != null) {
                    startActivity(i)
                    return true
                }
            } catch (_: Throwable) {
            }
        }
        return false
    }

    fun rustCastPlayVideo(url: String, title: String, source: String, startPosSec: Double): Boolean {
        return CastPlayerActivity.launchVideo(applicationContext, url, title, source, startPosSec)
    }

    fun rustCastShowPhoto(filePath: String, source: String): Boolean {
        return CastPlayerActivity.launchPhoto(applicationContext, filePath, source)
    }

    fun rustCastSetRate(rate: Float) {
        CastPlayerActivity.remoteSetRate(rate)
    }

    fun rustCastSeek(posSec: Double) {
        CastPlayerActivity.remoteSeek(posSec)
    }

    fun rustCastStop() {
        CastPlayerActivity.remoteStop()
    }

    fun rustGetCastPlaybackJson(): String {
        return CastPlayerActivity.toJson()
    }

    fun rustAirPlayAudioStart(sampleRate: Int, channels: Int): Boolean {
        val chMask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val rate = sampleRate.coerceIn(8_000, 48_000)
        synchronized(airPlayAudioLock) {
            val prev = airPlayAudioTrack
            airPlayAudioTrack = null
            if (prev != null) {
                try {
                    prev.pause()
                    prev.flush()
                    prev.stop()
                } catch (_: Throwable) {
                }
                try {
                    prev.release()
                } catch (_: Throwable) {
                }
            }
            return try {
                val minBuf = AudioTrack.getMinBufferSize(rate, chMask, AudioFormat.ENCODING_PCM_16BIT)
                    .coerceAtLeast(8192)
                val track = AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                            .build()
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(rate)
                            .setChannelMask(chMask)
                            .build()
                    )
                    .setBufferSizeInBytes(minBuf * 4)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()
                track.play()
                airPlayAudioTrack = track
                true
            } catch (_: Throwable) {
                false
            }
        }
    }

    fun rustAirPlayAudioWrite(pcmLe: ByteArray): Int {
        if (pcmLe.isEmpty()) return 0
        val track = synchronized(airPlayAudioLock) { airPlayAudioTrack } ?: return 0
        return try {
            track.write(pcmLe, 0, pcmLe.size)
        } catch (_: Throwable) {
            -1
        }
    }

    fun rustAirPlayAudioSetVolume(gain: Float) {
        val track = synchronized(airPlayAudioLock) { airPlayAudioTrack } ?: return
        try {
            track.setVolume(gain.coerceIn(0f, 1f))
        } catch (_: Throwable) {
        }
    }

    fun rustAirPlayAudioFlush() {
        val track = synchronized(airPlayAudioLock) { airPlayAudioTrack } ?: return
        try {
            track.pause()
            track.flush()
            track.play()
        } catch (_: Throwable) {
        }
    }

    fun rustAirPlayAudioStop() {
        val track = synchronized(airPlayAudioLock) {
            val t = airPlayAudioTrack
            airPlayAudioTrack = null
            t
        } ?: return
        try {
            track.pause()
            track.flush()
            track.stop()
        } catch (_: Throwable) {
        }
        try {
            track.release()
        } catch (_: Throwable) {
        }
    }
}
