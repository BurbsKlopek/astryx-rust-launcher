package com.astryxtv.rustlauncher

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.media.MediaPlayer
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.VideoView
import org.json.JSONObject
import java.io.File
import java.lang.ref.WeakReference
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.URL
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.roundToInt

/**
 * Pure Android Framework fullscreen media & photo receiver activity
 * used by built-in AirPlay (Video/Photo) and Manticore Web Cast.
 */
class CastPlayerActivity : Activity() {

    companion object {
        private const val EXTRA_MODE = "cast_mode"
        private const val MODE_VIDEO = "video"
        private const val MODE_PHOTO = "photo"
        private const val EXTRA_URL = "cast_url"
        private const val EXTRA_TITLE = "cast_title"
        private const val EXTRA_SOURCE = "cast_source"
        private const val EXTRA_START_POS = "cast_start_pos"

        private val stateLock = Any()

        @Volatile
        var activeInstance: WeakReference<CastPlayerActivity>? = null

        @Volatile private var stateActive = false
        @Volatile private var stateIsVideo = false
        @Volatile private var stateIsPlaying = false
        @Volatile private var stateDurationSec = 0.0
        @Volatile private var statePositionSec = 0.0
        @Volatile private var stateRate = 0f
        @Volatile private var stateTitle = ""
        @Volatile private var stateSource = ""

        fun toJson(): String = synchronized(stateLock) {
            JSONObject().apply {
                put("active", stateActive)
                put("isVideo", stateIsVideo)
                put("isPlaying", stateIsPlaying)
                put("durationSec", stateDurationSec)
                put("positionSec", statePositionSec)
                put("rate", stateRate.toDouble())
                put("title", stateTitle)
                put("source", stateSource)
            }.toString()
        }

        private fun resetState() {
            synchronized(stateLock) {
                stateActive = false
                stateIsVideo = false
                stateIsPlaying = false
                stateDurationSec = 0.0
                statePositionSec = 0.0
                stateRate = 0f
                stateTitle = ""
                stateSource = ""
            }
        }

        private fun sanitizeSeconds(raw: Double): Double =
            if (raw.isFinite()) raw.coerceAtLeast(0.0) else 0.0

        private val mediaIoExecutor = Executors.newSingleThreadExecutor { r ->
            Thread(r, "AstryxCastWorker").apply { isDaemon = true }
        }
        private val inflightConn = AtomicReference<HttpURLConnection?>(null)

        private fun cancelInflightProbe() {
            val prev = inflightConn.getAndSet(null)
            if (prev != null) {
                runCatching { prev.disconnect() }
            }
        }

        private fun normalizeIp(addr: InetAddress): InetAddress {
            if (addr is Inet6Address) {
                val raw = addr.address
                val isV4Mapped = (0 until 10).all { raw[it].toInt() == 0 } &&
                    raw[10] == 0xff.toByte() && raw[11] == 0xff.toByte()
                if (isV4Mapped) {
                    return InetAddress.getByAddress(raw.copyOfRange(12, 16))
                }
            }
            return addr
        }

        private fun isForbiddenIp(ip: InetAddress): Boolean {
            val norm = normalizeIp(ip)
            if (norm.isLoopbackAddress || norm.isAnyLocalAddress || norm.isLinkLocalAddress ||
                norm.isMulticastAddress || norm.isSiteLocalAddress
            ) {
                return true
            }
            if (norm is Inet4Address) {
                val b = norm.address
                val b0 = b[0].toInt() and 0xFF
                val b1 = b[1].toInt() and 0xFF
                val b2 = b[2].toInt() and 0xFF
                if (b0 == 0 || b0 == 10 || b0 == 127) return true
                if (b0 == 100 && b1 in 64..127) return true
                if (b0 == 169 && b1 == 254) return true
                if (b0 == 172 && b1 in 16..31) return true
                if (b0 == 192 && b1 == 168) return true
                if (b0 == 192 && b1 == 0 && (b2 == 0 || b2 == 2)) return true
                if (b0 == 198 && (b1 == 18 || b1 == 19 || (b1 == 51 && b2 == 100))) return true
                if (b0 == 203 && b1 == 0 && b2 == 113) return true
                if (b0 >= 224) return true
                return false
            }
            if (norm is Inet6Address) {
                val b = norm.address
                val b0 = b[0].toInt() and 0xFF
                val b1 = b[1].toInt() and 0xFF
                val b2 = b[2].toInt() and 0xFF
                val b3 = b[3].toInt() and 0xFF
                if ((b0 and 0xFE) == 0xFC) return true
                if (b0 == 0x00 && b1 == 0x64 && b2 == 0xFF && b3 == 0x9B) return true
                return false
            }
            return true
        }

        private fun parseLiteralIp(raw: String): InetAddress? {
            val s = raw.trim().trimStart('[').trimEnd(']')
            if (s.isEmpty() || s.length > 45) return null
            if (!s.contains(':')) {
                val parts = s.split('.')
                if (parts.size != 4) return null
                val bytes = ByteArray(4)
                for (i in 0 until 4) {
                    val p = parts[i]
                    if (p.isEmpty() || p.length > 3 || !p.all { it.isDigit() }) return null
                    if (p.length > 1 && p.startsWith('0')) return null
                    val v = p.toIntOrNull() ?: return null
                    if (v !in 0..255) return null
                    bytes[i] = v.toByte()
                }
                return runCatching { InetAddress.getByAddress(bytes) }.getOrNull()
            }
            if (!s.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' || it == ':' || it == '.' }) return null
            val colonCount = s.count { it == ':' }
            if (colonCount < 2 || colonCount > 7) return null
            return runCatching { InetAddress.getByName("[$s]") }.getOrNull()
        }

        private fun isNonCanonicalNumericHost(host: String): Boolean {
            val h = host.trim().trimStart('[').trimEnd(']').trimEnd('.').lowercase(Locale.US)
            if (h.isEmpty()) return true
            if (h.toLongOrNull() != null || h.startsWith("0x")) return true
            val parts = h.split('.')
            if (parts.size in 2..4 && parts.all { p -> p.startsWith("0x", true) || (p.isNotEmpty() && p.all { it.isDigit() }) }) {
                if (parts.size != 4) return true
                for (p in parts) {
                    if (p.startsWith("0x", true)) return true
                    if (p.length > 1 && p.startsWith("0")) return true
                    val v = p.toIntOrNull() ?: return true
                    if (v !in 0..255) return true
                }
            }
            return false
        }

        private fun isAllowedMediaUrl(url: String): Boolean {
            val trimmed = url.trim()
            if (trimmed.isEmpty() || trimmed.length > 2048) return false
            if (trimmed.any { it.isWhitespace() || it.isISOControl() }) return false
            val parsed = try {
                Uri.parse(trimmed)
            } catch (_: Throwable) {
                return false
            }
            val scheme = parsed.scheme?.lowercase(Locale.US) ?: return false
            // Strictly enforce HTTPS for remote cast media URLs (matches network_security_config)
            if (scheme != "https") return false
            val auth = parsed.encodedAuthority ?: return false
            if (auth.contains('@') || !parsed.userInfo.isNullOrEmpty()) return false
            val rawHost = parsed.host?.trimEnd('.')?.lowercase(Locale.US) ?: return false
            val cleanHost = rawHost.removePrefix("[").removeSuffix("]")
            if (cleanHost.isEmpty() || cleanHost.contains('%')) return false
            if (cleanHost == "localhost" || cleanHost.endsWith(".localhost") || cleanHost.endsWith(".local") || cleanHost == "0.0.0.0") {
                return false
            }
            if (isNonCanonicalNumericHost(cleanHost)) return false
            val literalIp = parseLiteralIp(cleanHost)
            if (literalIp != null) {
                return !isForbiddenIp(literalIp)
            }
            return true
        }

        private fun resolveSafeVideoUrl(initialUrl: String): String? {
            var current = initialUrl.trim()
            for (hop in 0..5) {
                if (!isAllowedMediaUrl(current)) return null
                val parsedUrl = try {
                    URL(current)
                } catch (_: Throwable) {
                    return null
                }
                val host = parsedUrl.host.trimEnd('.').removePrefix("[").removeSuffix("]")
                val addrs = try {
                    InetAddress.getAllByName(host)
                } catch (_: Throwable) {
                    return null
                }
                if (addrs.isEmpty() || addrs.any { isForbiddenIp(it) }) {
                    return null
                }
                var conn: HttpURLConnection? = null
                try {
                    // Use bounded GET (Range: bytes=0-0) rather than HEAD to defeat HEAD-vs-GET redirect SSRF cloaking
                    conn = (parsedUrl.openConnection() as? HttpURLConnection) ?: return null
                    inflightConn.getAndSet(conn)?.let { old -> runCatching { old.disconnect() } }
                    conn.requestMethod = "GET"
                    conn.setRequestProperty("Range", "bytes=0-0")
                    conn.instanceFollowRedirects = false
                    conn.connectTimeout = 3000
                    conn.readTimeout = 3000
                    val code = conn.responseCode
                    if (code in listOf(301, 302, 303, 307, 308)) {
                        val loc = conn.getHeaderField("Location")?.trim() ?: return null
                        current = URL(parsedUrl, loc).toString()
                        continue
                    }
                    if (code !in 200..299) return null
                    // Reject playlist manifests that could cause MediaPlayer to fetch unvalidated internal sub-URIs
                    val ctype = conn.contentType?.lowercase(Locale.US).orEmpty()
                    val pathLower = parsedUrl.path.lowercase(Locale.US)
                    if (ctype.contains("mpegurl") || ctype.contains("dash+xml") ||
                        pathLower.endsWith(".m3u8") || pathLower.endsWith(".m3u") || pathLower.endsWith(".mpd")
                    ) {
                        return null
                    }
                    return current
                } catch (_: Throwable) {
                    return null
                } finally {
                    inflightConn.compareAndSet(conn, null)
                    try {
                        conn?.disconnect()
                    } catch (_: Throwable) {
                    }
                }
            }
            return null
        }

        private fun isInsideCacheDir(ctx: Context, filePath: String): Boolean = try {
            val target = File(filePath).canonicalFile.path
            val cacheRoot = ctx.cacheDir.canonicalFile.path + File.separator
            target.startsWith(cacheRoot)
        } catch (_: Throwable) {
            false
        }

        fun launchVideo(
            ctx: Context,
            url: String,
            title: String,
            source: String,
            startPosSec: Double,
        ): Boolean {
            val cleanUrl = url.trim()
            if (!isAllowedMediaUrl(cleanUrl)) return false
            val safeStart = sanitizeSeconds(startPosSec)
            return try {
                synchronized(stateLock) {
                    stateActive = true
                    stateIsVideo = true
                    stateIsPlaying = true
                    stateDurationSec = 0.0
                    statePositionSec = safeStart
                    stateRate = 1f
                    stateTitle = title.ifBlank { "Cast Video" }
                    stateSource = source.ifBlank { "AirPlay" }
                }
                val intent = Intent(ctx, CastPlayerActivity::class.java).apply {
                    putExtra(EXTRA_MODE, MODE_VIDEO)
                    putExtra(EXTRA_URL, cleanUrl)
                    putExtra(EXTRA_TITLE, title)
                    putExtra(EXTRA_SOURCE, source)
                    putExtra(EXTRA_START_POS, safeStart)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                }
                ctx.startActivity(intent)
                true
            } catch (_: Throwable) {
                resetState()
                false
            }
        }

        fun launchPhoto(ctx: Context, filePath: String, source: String): Boolean {
            if (filePath.isBlank() || !isInsideCacheDir(ctx, filePath)) return false
            return try {
                synchronized(stateLock) {
                    stateActive = true
                    stateIsVideo = false
                    stateIsPlaying = false
                    stateDurationSec = 0.0
                    statePositionSec = 0.0
                    stateRate = 0f
                    stateTitle = File(filePath).name
                    stateSource = source.ifBlank { "AirPlay" }
                }
                val intent = Intent(ctx, CastPlayerActivity::class.java).apply {
                    putExtra(EXTRA_MODE, MODE_PHOTO)
                    putExtra(EXTRA_URL, filePath)
                    putExtra(EXTRA_TITLE, "Shared Photo")
                    putExtra(EXTRA_SOURCE, source)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                }
                ctx.startActivity(intent)
                true
            } catch (_: Throwable) {
                resetState()
                false
            }
        }

        fun remoteSetRate(rate: Float) {
            val inst = activeInstance?.get() ?: return
            inst.runOnUiThread { inst.applyRate(rate) }
        }

        fun remoteSeek(posSec: Double) {
            val inst = activeInstance?.get() ?: return
            inst.runOnUiThread { inst.seekToSec(posSec) }
        }

        fun remoteStop() {
            val inst = activeInstance?.get()
            resetState()
            inst?.runOnUiThread {
                try {
                    inst.finish()
                } catch (_: Throwable) {
                }
            }
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var videoView: VideoView
    private lateinit var imageView: ImageView
    private lateinit var osdBar: LinearLayout
    private lateinit var badgeView: TextView
    private lateinit var titleView: TextView
    private lateinit var timeView: TextView
    private lateinit var progressBar: ProgressBar
    private lateinit var hintView: TextView

    private var currentBitmap: Bitmap? = null
    private var isVideoMode = false
    private var pendingSeekMs = 0
    private var videoPrepared = false

    @Volatile
    private var videoLoadGen = 0L

    private val hideOsdRunnable = Runnable {
        if (::osdBar.isInitialized) {
            osdBar.animate().alpha(0f).setDuration(260).withEndAction {
                osdBar.visibility = View.GONE
            }.start()
        }
    }

    private val pollRunnable = object : Runnable {
        override fun run() {
            if (isVideoMode && ::videoView.isInitialized) {
                try {
                    val posMs = videoView.currentPosition.coerceAtLeast(0)
                    val durMs = videoView.duration.coerceAtLeast(0)
                    val playing = videoView.isPlaying
                    synchronized(stateLock) {
                        statePositionSec = posMs / 1000.0
                        if (durMs > 0) stateDurationSec = durMs / 1000.0
                        stateIsPlaying = playing
                        stateRate = if (playing) 1f else 0f
                    }
                    updateOsdProgress(posMs, durMs, playing)
                } catch (_: Throwable) {
                }
                mainHandler.postDelayed(this, 500)
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        activeInstance = WeakReference(this)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        enterImmersiveMode()
        buildUi()
        handleCastIntent(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleCastIntent(intent)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) enterImmersiveMode()
    }

    override fun onDestroy() {
        cancelInflightProbe()
        mainHandler.removeCallbacks(hideOsdRunnable)
        mainHandler.removeCallbacks(pollRunnable)
        try {
            if (::videoView.isInitialized) videoView.stopPlayback()
        } catch (_: Throwable) {
        }
        if (::imageView.isInitialized) {
            imageView.setImageDrawable(null)
        }
        currentBitmap?.recycle()
        currentBitmap = null
        if (activeInstance?.get() === this) {
            activeInstance = null
            resetState()
        }
        super.onDestroy()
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

    private fun dp(v: Int): Int =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics).roundToInt()

    private fun buildUi() {
        val root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }

        videoView = VideoView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER,
            )
            visibility = View.GONE
        }
        root.addView(videoView)

        imageView = ImageView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER,
            )
            scaleType = ImageView.ScaleType.FIT_CENTER
            visibility = View.GONE
        }
        root.addView(imageView)

        val osdBg = GradientDrawable().apply {
            setColor(Color.argb(215, 14, 18, 32))
            cornerRadius = dp(18).toFloat()
            setStroke(dp(1), Color.argb(110, 56, 189, 248))
        }

        osdBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = osdBg
            setPadding(dp(20), dp(14), dp(20), dp(14))
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            ).apply {
                leftMargin = dp(42)
                rightMargin = dp(42)
                bottomMargin = dp(28)
            }
        }

        val topRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }

        val badgeBg = GradientDrawable().apply {
            setColor(Color.argb(64, 56, 189, 248))
            cornerRadius = dp(8).toFloat()
            setStroke(dp(1), Color.rgb(56, 189, 248))
        }
        badgeView = TextView(this).apply {
            text = "AIRPLAY"
            setTextColor(Color.rgb(125, 211, 252))
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            typeface = Typeface.DEFAULT_BOLD
            background = badgeBg
            setPadding(dp(10), dp(4), dp(10), dp(4))
        }
        topRow.addView(badgeView)

        titleView = TextView(this).apply {
            text = "Cast Media"
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 1
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                leftMargin = dp(12)
            }
        }
        topRow.addView(titleView)

        timeView = TextView(this).apply {
            text = ""
            setTextColor(Color.rgb(203, 213, 225))
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
        }
        topRow.addView(timeView)
        osdBar.addView(topRow)

        progressBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 1000
            progress = 0
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(6)).apply {
                topMargin = dp(10)
            }
        }
        osdBar.addView(progressBar)

        hintView = TextView(this).apply {
            text = "OK Play/Pause  ·  ◄ / ► ±15s  ·  BACK Close"
            setTextColor(Color.rgb(148, 163, 184))
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) }
        }
        osdBar.addView(hintView)

        root.addView(osdBar)
        setContentView(root)
    }

    private fun handleCastIntent(intent: Intent) {
        val mode = intent.getStringExtra(EXTRA_MODE) ?: MODE_VIDEO
        val url = intent.getStringExtra(EXTRA_URL)
        if (url.isNullOrBlank()) {
            finish()
            return
        }
        val title = intent.getStringExtra(EXTRA_TITLE) ?: ""
        val source = intent.getStringExtra(EXTRA_SOURCE) ?: "AirPlay"
        val startPosSec = intent.getDoubleExtra(EXTRA_START_POS, 0.0)

        badgeView.text = source.uppercase(Locale.US)
        if (mode == MODE_PHOTO) {
            showPhoto(url, title.ifBlank { "Shared Photo" }, source)
        } else {
            playVideo(url, title.ifBlank { "Cast Video" }, source, startPosSec)
        }
    }

    private fun playVideo(url: String, title: String, source: String, startPosSec: Double) {
        if (!isAllowedMediaUrl(url)) {
            resetState()
            finish()
            return
        }
        cancelInflightProbe()
        val gen = ++videoLoadGen
        isVideoMode = true
        videoPrepared = false
        pendingSeekMs = (sanitizeSeconds(startPosSec) * 1000.0).coerceAtMost(Int.MAX_VALUE.toDouble()).roundToInt()

        mainHandler.removeCallbacks(pollRunnable)
        imageView.visibility = View.GONE
        videoView.visibility = View.VISIBLE
        progressBar.visibility = View.VISIBLE
        titleView.text = title
        timeView.text = "Buffering..."
        hintView.text = "OK Play/Pause  ·  ◄ / ► ±15s  ·  BACK Close"

        try {
            videoView.stopPlayback()
        } catch (_: Throwable) {
        }

        videoView.setOnPreparedListener { mp: MediaPlayer ->
            if (videoLoadGen != gen || !isVideoMode || isFinishing || isDestroyed) return@setOnPreparedListener
            videoPrepared = true
            val durMs = mp.duration.coerceAtLeast(0)
            if (pendingSeekMs > 0 && (durMs == 0 || pendingSeekMs < durMs)) {
                try {
                    videoView.seekTo(pendingSeekMs)
                } catch (_: Throwable) {
                }
                pendingSeekMs = 0
            }
            synchronized(stateLock) {
                stateActive = true
                stateIsVideo = true
                stateIsPlaying = true
                stateDurationSec = durMs / 1000.0
                stateRate = 1f
                stateTitle = title
                stateSource = source
            }
            videoView.start()
            mainHandler.removeCallbacks(pollRunnable)
            mainHandler.post(pollRunnable)
            updateOsdProgress(videoView.currentPosition, durMs, true)
            showOsd(true)
        }

        videoView.setOnCompletionListener {
            if (videoLoadGen != gen || !isVideoMode) return@setOnCompletionListener
            synchronized(stateLock) {
                stateIsPlaying = false
                stateRate = 0f
            }
            showOsd(false)
            finish()
        }

        videoView.setOnErrorListener { _, what, extra ->
            if (videoLoadGen != gen || !isVideoMode) return@setOnErrorListener true
            timeView.text = "Playback error ($what/$extra)"
            synchronized(stateLock) {
                stateIsPlaying = false
                stateRate = 0f
            }
            showOsd(false)
            true
        }

        showOsd(true)
        val actRef = WeakReference(this)
        mediaIoExecutor.execute {
            val safeUrl = resolveSafeVideoUrl(url)
            mainHandler.post {
                val act = actRef.get() ?: return@post
                if (act.isFinishing || act.isDestroyed || !act.isVideoMode || act.videoLoadGen != gen) return@post
                if (safeUrl == null) {
                    act.timeView.text = "Blocked unsafe cast URL (HTTPS direct media required)"
                    synchronized(stateLock) {
                        stateActive = false
                        stateIsPlaying = false
                        stateRate = 0f
                    }
                    act.showOsd(true)
                    return@post
                }
                act.videoView.setVideoURI(Uri.parse(safeUrl))
                act.videoView.start()
                act.showOsd(true)
            }
        }
    }

    private fun showPhoto(filePath: String, title: String, source: String) {
        if (!isInsideCacheDir(applicationContext, filePath)) {
            finish()
            return
        }
        cancelInflightProbe()
        val gen = ++videoLoadGen
        isVideoMode = false
        videoPrepared = false
        mainHandler.removeCallbacks(pollRunnable)
        try {
            videoView.stopPlayback()
        } catch (_: Throwable) {
        }
        videoView.visibility = View.GONE
        imageView.visibility = View.VISIBLE
        progressBar.visibility = View.GONE

        titleView.text = title
        timeView.text = "Loading photo..."
        hintView.text = "BACK Close"
        synchronized(stateLock) {
            stateActive = true
            stateIsVideo = false
            stateIsPlaying = false
            stateDurationSec = 0.0
            statePositionSec = 0.0
            stateRate = 0f
            stateTitle = title
            stateSource = source
        }
        showOsd(true)

        val actRef = WeakReference(this)
        mediaIoExecutor.execute {
            val decoded = decodeSampledBitmap(filePath, 1920, 1080)
            mainHandler.post {
                val act = actRef.get()
                if (act == null || act.isFinishing || act.isDestroyed || act.isVideoMode || act.videoLoadGen != gen) {
                    decoded?.recycle()
                    return@post
                }
                if (decoded != null) {
                    val prev = act.currentBitmap
                    act.currentBitmap = decoded
                    act.imageView.setImageBitmap(decoded)
                    if (prev != null && prev !== decoded) prev.recycle()
                    act.timeView.text = "${decoded.width}×${decoded.height}"
                } else {
                    act.timeView.text = "Unable to decode photo"
                }
                act.showOsd(true)
            }
        }
    }

    private fun decodeSampledBitmap(path: String, reqW: Int, reqH: Int): Bitmap? = try {
        val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(path, opts)
        val h = opts.outHeight
        val w = opts.outWidth
        if (w <= 0 || h <= 0 || w > 16_384 || h > 16_384 || w.toLong() * h.toLong() > 32_000_000L) {
            null
        } else {
            var sample = 1
            while ((h / sample) > reqH || (w / sample) > reqW || ((w.toLong() / sample) * (h.toLong() / sample) * 4L) > 64_000_000L) {
                sample *= 2
            }
            val decOpts = BitmapFactory.Options().apply { inSampleSize = sample }
            val bmp = BitmapFactory.decodeFile(path, decOpts)
            if (bmp != null && bmp.byteCount > 64_000_000) {
                bmp.recycle()
                null
            } else {
                bmp
            }
        }
    } catch (_: Throwable) {
        null
    }

    private fun applyRate(rate: Float) {
        if (!rate.isFinite() || !isVideoMode || !::videoView.isInitialized) return
        try {
            if (rate <= 0.01f) {
                if (videoView.isPlaying) videoView.pause()
                synchronized(stateLock) {
                    stateIsPlaying = false
                    stateRate = 0f
                }
            } else {
                if (!videoView.isPlaying) videoView.start()
                synchronized(stateLock) {
                    stateIsPlaying = true
                    stateRate = 1f
                }
            }
            updateOsdProgress(videoView.currentPosition, videoView.duration, videoView.isPlaying)
            showOsd(true)
        } catch (_: Throwable) {
        }
    }

    private fun seekToSec(posSec: Double) {
        if (!isVideoMode || !::videoView.isInitialized) return
        val ms = (sanitizeSeconds(posSec) * 1000.0).coerceAtMost(Int.MAX_VALUE.toDouble()).roundToInt()
        if (!videoPrepared) {
            pendingSeekMs = ms
            return
        }
        try {
            val dur = videoView.duration.coerceAtLeast(0)
            val clamped = if (dur > 0) ms.coerceIn(0, dur) else ms
            videoView.seekTo(clamped)
            synchronized(stateLock) { statePositionSec = clamped / 1000.0 }
            updateOsdProgress(clamped, dur, videoView.isPlaying)
            showOsd(true)
        } catch (_: Throwable) {
        }
    }

    private fun updateOsdProgress(posMs: Int, durMs: Int, playing: Boolean) {
        if (!isVideoMode) return
        if (durMs > 0) {
            progressBar.progress = ((posMs.toDouble() / durMs.toDouble()) * 1000.0).roundToInt().coerceIn(0, 1000)
            val stateIcon = if (playing) "▶" else "⏸"
            timeView.text = "$stateIcon ${formatTime(posMs / 1000)} / ${formatTime(durMs / 1000)}"
        } else {
            progressBar.progress = 0
            timeView.text = if (playing) "▶ Live" else "⏸ Paused"
        }
    }

    private fun formatTime(sec: Int): String {
        val s = sec.coerceAtLeast(0)
        val h = s / 3600
        val m = (s % 3600) / 60
        val rem = s % 60
        return if (h > 0) String.format(Locale.US, "%d:%02d:%02d", h, m, rem)
        else String.format(Locale.US, "%02d:%02d", m, rem)
    }

    private fun showOsd(autoHide: Boolean) {
        mainHandler.removeCallbacks(hideOsdRunnable)
        osdBar.animate().cancel()
        osdBar.visibility = View.VISIBLE
        osdBar.alpha = 1f
        if (autoHide) mainHandler.postDelayed(hideOsdRunnable, 4500)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN) {
            when (event.keyCode) {
                KeyEvent.KEYCODE_BACK,
                KeyEvent.KEYCODE_ESCAPE,
                KeyEvent.KEYCODE_MEDIA_STOP,
                -> {
                    finish()
                    return true
                }
                KeyEvent.KEYCODE_DPAD_CENTER,
                KeyEvent.KEYCODE_ENTER,
                KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE,
                -> {
                    if (isVideoMode) applyRate(if (videoView.isPlaying) 0f else 1f) else showOsd(true)
                    return true
                }
                KeyEvent.KEYCODE_DPAD_LEFT,
                KeyEvent.KEYCODE_MEDIA_REWIND,
                -> {
                    if (isVideoMode) seekToSec((videoView.currentPosition / 1000.0) - 15.0)
                    return true
                }
                KeyEvent.KEYCODE_DPAD_RIGHT,
                KeyEvent.KEYCODE_MEDIA_FAST_FORWARD,
                -> {
                    if (isVideoMode) seekToSec((videoView.currentPosition / 1000.0) + 15.0)
                    return true
                }
                else -> showOsd(true)
            }
        }
        return super.dispatchKeyEvent(event)
    }
}
