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
import android.os.Build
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
import java.net.InetAddress
import java.net.URL
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Pure Android Framework fullscreen media & photo receiver activity
 * used by built-in AirPlay (Video/HLS/Photo) and Astryx Web Cast.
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

        @Volatile
        private var stateActive = false
        @Volatile
        private var stateIsVideo = false
        @Volatile
        private var stateIsPlaying = false
        @Volatile
        private var stateDurationSec = 0.0
        @Volatile
        private var statePositionSec = 0.0
        @Volatile
        private var stateRate = 0f
        @Volatile
        private var stateTitle = ""
        @Volatile
        private var stateSource = ""
        @Volatile
        private var stateMediaUrl = ""

        fun toJson(): String {
            synchronized(stateLock) {
                return JSONObject().apply {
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
                stateMediaUrl = ""
            }
        }

        private fun sanitizeSeconds(raw: Double): Double =
            if (raw.isFinite()) raw.coerceAtLeast(0.0) else 0.0

        private fun isForbiddenIp(ip: InetAddress): Boolean {
            return ip.isLoopbackAddress || ip.isAnyLocalAddress || ip.isLinkLocalAddress || ip.isMulticastAddress
        }

        private fun isNonCanonicalNumericHost(host: String): Boolean {
            val labels = host.split('.').filter { it.isNotEmpty() }
            if (labels.isEmpty()) return true
            val allNumeric = labels.all { lbl ->
                if (lbl.startsWith("0x", ignoreCase = true)) {
                    lbl.length > 2 && lbl.substring(2).all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
                } else {
                    lbl.all { it in '0'..'9' }
                }
            }
            if (!allNumeric) return false
            if (labels.size != 4) return true
            return labels.any { lbl ->
                (lbl.length > 1 && lbl.startsWith('0')) ||
                    lbl.startsWith("0x", ignoreCase = true) ||
                    (lbl.toIntOrNull()?.let { it !in 0..255 } ?: true)
            }
        }

        private fun isLiteralIpHost(host: String): Boolean {
            if (host.contains(':')) return true
            val labels = host.split('.')
            return labels.size == 4 && labels.all { it.isNotEmpty() && it.all { ch -> ch in '0'..'9' } }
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
            if (scheme != "http" && scheme != "https") return false
            val auth = parsed.encodedAuthority ?: return false
            if (auth.contains('@') || !parsed.userInfo.isNullOrEmpty()) return false
            val rawHost = parsed.host?.trimEnd('.')?.lowercase(Locale.US) ?: return false
            val cleanHost = rawHost.removePrefix("[").removeSuffix("]")
            if (cleanHost.isEmpty() || cleanHost.contains('%')) return false
            if (cleanHost == "localhost" || cleanHost.endsWith(".localhost") || cleanHost == "0.0.0.0") {
                return false
            }
            if (isNonCanonicalNumericHost(cleanHost)) return false
            if (isLiteralIpHost(cleanHost)) {
                return try {
                    !isForbiddenIp(InetAddress.getByName(cleanHost))
                } catch (_: Throwable) {
                    false
                }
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
                    conn = (parsedUrl.openConnection() as? HttpURLConnection) ?: return null
                    conn.requestMethod = "HEAD"
                    conn.instanceFollowRedirects = false
                    conn.connectTimeout = 3000
                    conn.readTimeout = 3000
                    val code = conn.responseCode
                    if (code in listOf(301, 302, 303, 307, 308)) {
                        val loc = conn.getHeaderField("Location")?.trim() ?: return null
                        current = URL(parsedUrl, loc).toString()
                        continue
                    }
                    return current
                } catch (_: Throwable) {
                    return null
                } finally {
                    try {
                        conn?.disconnect()
                    } catch (_: Throwable) {
                    }
                }
            }
            return null
        }

        private fun isInsideCacheDir(ctx: Context, filePath: String): Boolean {
            return try {
                val target = File(filePath).canonicalFile.path
                val cacheRoot = ctx.cacheDir.canonicalFile.path + File.separator
                target.startsWith(cacheRoot)
            } catch (_: Throwable) {
                false
            }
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
                    stateMediaUrl = cleanUrl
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

        fun launchPhoto(
            ctx: Context,
            filePath: String,
            source: String,
        ): Boolean {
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
                    stateMediaUrl = filePath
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
            inst.runOnUiThread {
                inst.applyRate(rate)
            }
        }

        fun remoteSeek(posSec: Double) {
            val inst = activeInstance?.get() ?: return
            inst.runOnUiThread {
                inst.seekToSec(posSec)
            }
        }

        fun remoteStop() {
            val inst = activeInstance?.get()
            resetState()
            if (inst != null) {
                inst.runOnUiThread {
                    try {
                        inst.finish()
                    } catch (_: Throwable) {
                    }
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

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intent != null) {
            handleCastIntent(intent)
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) enterImmersiveMode()
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(hideOsdRunnable)
        mainHandler.removeCallbacks(pollRunnable)
        try {
            videoView.stopPlayback()
        } catch (_: Throwable) {
        }
        currentBitmap?.recycle()
        currentBitmap = null
        if (activeInstance?.get() === this) {
            activeInstance = null
        }
        resetState()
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

    private fun dp(v: Int): Int {
        return TypedValue.applyDimension(
            TypedValue.COMPLEX_UNIT_DIP,
            v.toFloat(),
            resources.displayMetrics
        ).roundToInt()
    }

    private fun buildUi() {
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
        }

        videoView = VideoView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
            visibility = View.GONE
        }
        root.addView(videoView)

        imageView = ImageView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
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
                Gravity.BOTTOM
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
            layoutParams = LinearLayout.LayoutParams(
                0,
                LinearLayout.LayoutParams.WRAP_CONTENT,
                1f
            ).apply {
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
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(6)
            ).apply {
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
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                topMargin = dp(8)
            }
        }
        osdBar.addView(hintView)

        root.addView(osdBar)
        setContentView(root)
    }

    private fun handleCastIntent(intent: Intent) {
        val mode = intent.getStringExtra(EXTRA_MODE) ?: MODE_VIDEO
        val url = intent.getStringExtra(EXTRA_URL) ?: return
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
        val gen = ++videoLoadGen
        isVideoMode = true
        videoPrepared = false
        pendingSeekMs = (sanitizeSeconds(startPosSec) * 1000.0)
            .coerceAtMost(Int.MAX_VALUE.toDouble())
            .roundToInt()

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
                stateMediaUrl = url
            }
            videoView.start()
            updateOsdProgress(videoView.currentPosition, durMs, true)
            showOsd(true)
        }

        videoView.setOnCompletionListener {
            synchronized(stateLock) {
                stateIsPlaying = false
                stateRate = 0f
            }
            showOsd(false)
            finish()
        }

        videoView.setOnErrorListener { _, what, extra ->
            timeView.text = "Playback error ($what/$extra)"
            synchronized(stateLock) {
                stateIsPlaying = false
                stateRate = 0f
            }
            showOsd(false)
            true
        }

        showOsd(true)
        Thread {
            val safeUrl = resolveSafeVideoUrl(url)
            mainHandler.post {
                if (isFinishing || isDestroyed || !isVideoMode || videoLoadGen != gen) {
                    return@post
                }
                if (safeUrl == null) {
                    timeView.text = "Blocked unsafe cast URL"
                    synchronized(stateLock) {
                        stateActive = false
                        stateIsPlaying = false
                        stateRate = 0f
                    }
                    showOsd(true)
                    return@post
                }
                videoView.setVideoURI(Uri.parse(safeUrl))
                videoView.start()
                mainHandler.post(pollRunnable)
                showOsd(true)
            }
        }.start()
    }

    private fun showPhoto(filePath: String, title: String, source: String) {
        if (!isInsideCacheDir(applicationContext, filePath)) {
            finish()
            return
        }
        ++videoLoadGen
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

        val decoded = decodeSampledBitmap(filePath, 3840, 2160)
        if (decoded != null) {
            currentBitmap?.recycle()
            currentBitmap = decoded
            imageView.setImageBitmap(decoded)
            timeView.text = "${decoded.width}×${decoded.height}"
        } else {
            timeView.text = "Unable to decode photo"
        }

        titleView.text = title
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
            stateMediaUrl = filePath
        }
        showOsd(true)
    }

    private fun decodeSampledBitmap(path: String, reqW: Int, reqH: Int): Bitmap? {
        return try {
            val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeFile(path, opts)
            val h = opts.outHeight
            val w = opts.outWidth
            if (w <= 0 || h <= 0 || w > 16_384 || h > 16_384 || w.toLong() * h.toLong() > 32_000_000L) {
                return null
            }
            var sample = 1
            while (
                (h / sample) > reqH
                || (w / sample) > reqW
                || ((w.toLong() / sample) * (h.toLong() / sample) * 4L) > 64_000_000L
            ) {
                sample *= 2
            }
            val decOpts = BitmapFactory.Options().apply { inSampleSize = sample }
            val bmp = BitmapFactory.decodeFile(path, decOpts)
            if (bmp != null && bmp.byteCount > 64_000_000) {
                bmp.recycle()
                return null
            }
            bmp
        } catch (_: Throwable) {
            null
        }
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
        val ms = (sanitizeSeconds(posSec) * 1000.0)
            .coerceAtMost(Int.MAX_VALUE.toDouble())
            .roundToInt()
        if (!videoPrepared) {
            pendingSeekMs = ms
            return
        }
        try {
            val dur = videoView.duration.coerceAtLeast(0)
            val clamped = if (dur > 0) ms.coerceIn(0, dur) else ms
            videoView.seekTo(clamped)
            synchronized(stateLock) {
                statePositionSec = clamped / 1000.0
            }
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
        return if (h > 0) {
            String.format(Locale.US, "%d:%02d:%02d", h, m, rem)
        } else {
            String.format(Locale.US, "%02d:%02d", m, rem)
        }
    }

    private fun showOsd(autoHide: Boolean) {
        mainHandler.removeCallbacks(hideOsdRunnable)
        osdBar.animate().cancel()
        osdBar.visibility = View.VISIBLE
        osdBar.alpha = 1f
        if (autoHide) {
            mainHandler.postDelayed(hideOsdRunnable, 4500)
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN) {
            when (event.keyCode) {
                KeyEvent.KEYCODE_BACK,
                KeyEvent.KEYCODE_ESCAPE,
                KeyEvent.KEYCODE_MEDIA_STOP -> {
                    finish()
                    return true
                }
                KeyEvent.KEYCODE_DPAD_CENTER,
                KeyEvent.KEYCODE_ENTER,
                KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> {
                    if (isVideoMode) {
                        val nextRate = if (videoView.isPlaying) 0f else 1f
                        applyRate(nextRate)
                    } else {
                        showOsd(true)
                    }
                    return true
                }
                KeyEvent.KEYCODE_DPAD_LEFT,
                KeyEvent.KEYCODE_MEDIA_REWIND -> {
                    if (isVideoMode) {
                        seekToSec((videoView.currentPosition / 1000.0) - 15.0)
                    }
                    return true
                }
                KeyEvent.KEYCODE_DPAD_RIGHT,
                KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> {
                    if (isVideoMode) {
                        seekToSec((videoView.currentPosition / 1000.0) + 15.0)
                    }
                    return true
                }
                else -> showOsd(true)
            }
        }
        return super.dispatchKeyEvent(event)
    }
}
