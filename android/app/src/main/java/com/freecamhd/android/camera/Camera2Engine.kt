package com.freecamhd.android.camera

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.graphics.YuvImage
import android.hardware.camera2.*
import android.hardware.camera2.params.ColorSpaceTransform
import android.hardware.camera2.params.DynamicRangeProfiles
import android.hardware.camera2.params.MeteringRectangle
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.RggbChannelVector
import android.hardware.camera2.params.SessionConfiguration
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaFormat
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Range
import android.util.Rational
import android.util.Size
import android.view.Surface
import com.freecamhd.android.bridge.RustNativeBridge
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.ln
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.roundToLong

/**
 * Full-capability Android Camera2 Controller with Lazy Activation:
 * - Sleeps when no PC/Browser is connected so the phone stays cool & saves battery.
 * - Activates Hardware H.264/HEVC encoder on-demand for FreeCamHD Desktop clients,
 *   and on-demand JPEG ImageReader for `http://<IP>:7878/video` browser/OBS streams.
 */
class Camera2Engine(private val context: Context) {

    private val cameraManager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private val encoder = HardwareVideoEncoder()
    private val sessionExecutor = Executor { runnable ->
        postCamera("session_cb") { runnable.run() }
    }

    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var sessionGeneration: Long = 0L
    private var asyncErrorCount: Int = 0
    private var preferVariableHighSpeedRange: Boolean = false
    private var highSpeedStallRecoveries: Int = 0
    private var lastCaptureCallbackMs: Long = 0L
    private var watchdogRunnable: Runnable? = null
    private var hsPreviewSink: HighSpeedPreviewSink? = null
    private var nextOpenForceRegular: Boolean = false
    private var previewSurface: Surface? = null
    private var previewSurfaceTexture: SurfaceTexture? = null
    private var activeTargets: List<Surface> = emptyList()
    private var currentChars: CameraCharacteristics? = null
    private var tapFocusRegion: MeteringRectangle? = null
    private var capsPublishRunnable: Runnable? = null

    // Live 3A observation & hardware-verified fallback state for LIMITED OEM HALs
    private var lastAutoIso: Int = 400
    private var lastAutoExpNs: Long = 16_666_666L
    private var hasLiveAutoExposure: Boolean = false
    private var evBaselineIso: Int = 400
    private var evBaselineExpNs: Long = 16_666_666L
    private var evMismatchFrames: Int = 0
    private var halIgnoresHardwareEv: Boolean = false
    private var evSensorFallbackActive: Boolean = false
    private var aeLockMismatchFrames: Int = 0
    private var aeLockSensorFallbackActive: Boolean = false
    private var aeLockIso: Int = 400
    private var aeLockExpNs: Long = 16_666_666L
    private var lastAutoColorTransform: ColorSpaceTransform? = null
    private var lastAutoColorGains: RggbChannelVector? = null

    private var jpegReader: ImageReader? = null
    private var mjpegThread: HandlerThread? = null
    private var mjpegHandler: Handler? = null
    private val mjpegBusy = AtomicBoolean(false)
    private var nv21Scratch: ByteArray = ByteArray(0)
    private var jpegOutStream = ByteArrayOutputStream(256 * 1024)
    private var jpegDirectBuf: ByteBuffer = ByteBuffer.allocateDirect(512 * 1024)
    private var lastJpegMs = 0L
    private var lastMjpegVideoNs = 0L

    private var needVideo = false
    private var needHttpJpeg = false
    private var needLocalPreview = false
    private var previewHostActive = true
    private var activeVideoEnc = false
    private var activeVideoMjpeg = false
    private var activeHttpJpeg = false
    private var activeHighSpeedRange: Range<Int>? = null
    private var activeTargetFpsRange: Range<Int>? = null
    private val mjpegFrames = java.util.concurrent.atomic.AtomicLong(0L)
    private val mjpegBytes = java.util.concurrent.atomic.AtomicLong(0L)

    // Active camera parameters synced with Desktop (max 60fps; zero-delay 1080p60 default)
    var cameraId: String = "0"
    var physicalId: String? = null
    var width: Int = 1920
    var height: Int = 1080
    var fps: Int = 60
    var codecName: String = "h264"
    var bitrateKbps: Int = 10_000
    var zoomRatio: Float = 1.0f
    var exposureMode: String = "auto"
    var evCompensation: Int = 0
    var manualIso: Int = 400
    var manualExposureNs: Long = 16_666_666L
    var aeLock: Boolean = false
    var focusMode: String = "continuous_video"
    var manualFocusDiopters: Float = 0.0f
    var wbMode: String = "auto"
    var manualKelvin: Int = 5500
    var awbLock: Boolean = false
    var stabilization: String = "optical"
    var torchEnabled: Boolean = false
    var torchStrength: Int = 1
    var hdrEnabled: Boolean = false
    var audioEnabled: Boolean = true

    private var lastTelemetryMs = 0L
    private var lastFrameCount = 0L
    private var lastEncodedBytes = 0L
    var onAudioToggle: ((Boolean) -> Unit)? = null
    var onPreviewConfigChanged: ((bufferWidth: Int, bufferHeight: Int, sensorOrientationDeg: Int) -> Unit)? = null

    init {
        encoder.onAsyncError = { reason ->
            postCamera("encoder_async_error") {
                asyncErrorCount += 1
                Log.e("PirateCamCam2", "Async encoder error (#$asyncErrorCount): $reason; recovering")
                if (cameraDevice != null && needVideo && asyncErrorCount <= 3) {
                    when {
                        fps > 60 -> fps = 60
                        fps > 30 -> fps = 30
                        width > 1280 || height > 720 -> {
                            width = 1280
                            height = 720
                        }
                    }
                    createCaptureSession(forceRegular = true, fallbackAttempt = asyncErrorCount)
                }
            }
        }
    }

    private fun ensureThread() {
        if (cameraThread == null || cameraThread?.isAlive != true) {
            cameraThread = HandlerThread("FreeCamCamera2").apply {
                setUncaughtExceptionHandler { _, e ->
                    Log.e("PirateCamCam2", "Uncaught exception on FreeCamCamera2 thread", e)
                }
                start()
            }
            cameraHandler = Handler(cameraThread!!.looper)
        }
        val ids = runCatching { cameraManager.cameraIdList }.getOrDefault(emptyArray())
        if (ids.isNotEmpty() && !ids.contains(cameraId)) {
            cameraId = ids.first()
        }
    }

    private fun postCamera(tag: String, block: () -> Unit) {
        ensureThread()
        cameraHandler?.post {
            try {
                block()
            } catch (t: Throwable) {
                Log.e("PirateCamCam2", "Caught Camera2 exception in $tag", t)
            }
        }
    }

    /**
     * Lazy camera control: starts camera hardware ONLY when Desktop, HTTP `/video`,
     * or Local Preview requires frames; closes hardware immediately when idle.
     */
    fun setDemand(video: Boolean, httpJpeg: Boolean, localPreview: Boolean) {
        postCamera("setDemand") {
            needVideo = video
            needHttpJpeg = httpJpeg
            needLocalPreview = localPreview

            val shouldRun = needVideo || needHttpJpeg || needLocalPreview
            if (!shouldRun) {
                closeCameraOnly()
                return@postCamera
            }

            val wantEnc = needVideo && codecName != "mjpeg"
            val wantMjpeg = needVideo && codecName == "mjpeg"
            if (cameraDevice == null) {
                openActiveCamera()
            } else if (activeVideoEnc != wantEnc || activeVideoMjpeg != wantMjpeg || activeHttpJpeg != needHttpJpeg) {
                createCaptureSession()
            }
        }
    }

    fun updatePreviewSurface(surface: Surface?, surfaceTexture: SurfaceTexture? = null) {
        if (previewSurface === surface && previewSurfaceTexture === surfaceTexture) return
        previewSurface = surface
        previewSurfaceTexture = surfaceTexture
        postCamera("updatePreviewSurface") {
            if (cameraDevice != null && (needVideo || needHttpJpeg || needLocalPreview)) {
                createCaptureSession()
            }
        }
    }

    fun setPreviewHostActive(active: Boolean) {
        postCamera("setPreviewHostActive") {
            if (previewHostActive == active) return@postCamera
            previewHostActive = active
            if (cameraDevice != null && (needVideo || needHttpJpeg) && activeHighSpeedRange == null) {
                createCaptureSession()
            }
        }
    }

    fun cycleNextCamera(): String {
        val ids = runCatching { cameraManager.cameraIdList }.getOrDefault(emptyArray())
        if (ids.isEmpty()) return cameraId
        val curIdx = ids.indexOf(cameraId)
        val nextId = ids[(curIdx + 1) % ids.size]
        cameraId = nextId
        physicalId = null
        publishCapabilities()

        postCamera("cycleNextCamera") {
            if (cameraDevice != null && (needVideo || needHttpJpeg || needLocalPreview)) {
                openActiveCamera()
            }
        }
        return nextId
    }

    fun publishCapabilities(): Int {
        val (json, count) = CameraCapabilityInspector.buildCapabilitiesJson(context, buildActiveStateJson())
        RustNativeBridge.nativeUpdateCapabilities(json)
        return count
    }

    private fun schedulePublishCapabilities(delayMs: Long = 220L) {
        val handler = cameraHandler ?: return
        capsPublishRunnable?.let { handler.removeCallbacks(it) }
        val r = Runnable { publishCapabilities() }
        capsPublishRunnable = r
        handler.postDelayed(r, delayMs)
    }

    private fun choosePreviewSize(chars: CameraCharacteristics, targetW: Int, targetH: Int): Pair<Int, Int> {
        val streamMap = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            ?: return targetW to targetH
        val choices = runCatching { streamMap.getOutputSizes(SurfaceTexture::class.java) }.getOrNull()
            ?: return targetW to targetH
        if (choices.isEmpty()) return targetW to targetH
        val targetAspect = targetW.toFloat() / targetH.coerceAtLeast(1).toFloat()
        val matching = choices.filter { s ->
            val a = s.width.toFloat() / s.height.coerceAtLeast(1).toFloat()
            kotlin.math.abs(a - targetAspect) < 0.03f
        }
        val pool = if (matching.isNotEmpty()) matching else choices.toList()
        val maxPreviewW = if (targetW >= 3840 || targetH >= 2160) 960 else 1280
        val best = pool.filter { it.width <= maxPreviewW }.maxByOrNull { it.width * it.height }
            ?: pool.minByOrNull { it.width * it.height }
        return if (best != null) best.width to best.height else targetW to targetH
    }

    @SuppressLint("MissingPermission")
    private fun openActiveCamera() {
        closeCameraOnly()
        val handler = cameraHandler ?: return
        currentChars = runCatching {
            cameraManager.getCameraCharacteristics(physicalId ?: cameraId)
        }.getOrElse {
            cameraManager.getCameraCharacteristics(cameraId)
        }
        currentChars?.let { chars ->
            sanitizeProfileForActiveCamera()
            sanitizeOpticsForActiveCamera(chars)
            val (pw, ph) = choosePreviewSize(chars, width, height)
            val orient = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            onPreviewConfigChanged?.invoke(pw, ph, orient)
        }
        publishCapabilities()

        runCatching {
            cameraManager.openCamera(
                cameraId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(camera: CameraDevice) {
                        cameraDevice = camera
                        val forceReg = nextOpenForceRegular
                        nextOpenForceRegular = false
                        createCaptureSession(forceRegular = forceReg)
                    }

                    override fun onDisconnected(camera: CameraDevice) {
                        runCatching { camera.close() }
                        if (cameraDevice === camera) {
                            cameraDevice = null
                        }
                    }

                    override fun onError(camera: CameraDevice, error: Int) {
                        Log.e("PirateCamCam2", "CameraDevice.onError($error) on cam=$cameraId")
                        val wasHighSpeed = activeHighSpeedRange != null
                        runCatching { camera.close() }
                        if (cameraDevice === camera) {
                            cameraDevice = null
                        }
                        if (needVideo && (wasHighSpeed || highSpeedStallRecoveries <= 2)) {
                            nextOpenForceRegular = wasHighSpeed
                            cameraHandler?.postDelayed({
                                postCamera("reopen_after_error") {
                                    if (cameraDevice == null && (needVideo || needHttpJpeg || needLocalPreview)) {
                                        openActiveCamera()
                                    }
                                }
                            }, 500L)
                        }
                    }
                },
                handler
            )
        }.onFailure {
            Log.e("PirateCamCam2", "openCamera($cameraId) failed", it)
        }
    }

    /**
     * Checks whether the requested `(width, height, fps)` needs a Camera2 High-Speed session
     * (common on Realme/OPPO/Xiaomi/Qualcomm phones whose regular session caps at 30fps while
     * `SESSION_HIGH_SPEED` unlocks true 60/120fps at 1080p & 720p!).
     */
    private fun chooseJpegSize(chars: CameraCharacteristics, targetW: Int, targetH: Int): Pair<Int, Int> {
        val streamMap = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            ?: return targetW to targetH
        val choices = runCatching { streamMap.getOutputSizes(ImageFormat.JPEG) }.getOrNull()
            ?: return targetW to targetH
        if (choices.isEmpty()) return targetW to targetH
        choices.firstOrNull { it.width == targetW && it.height == targetH }?.let {
            return it.width to it.height
        }
        val targetPixels = targetW.toLong() * targetH.toLong()
        val best = choices
            .filter { it.width.toLong() * it.height.toLong() <= targetPixels }
            .maxByOrNull { it.width.toLong() * it.height.toLong() }
            ?: choices.minByOrNull { it.width.toLong() * it.height.toLong() }
        return if (best != null) best.width to best.height else targetW to targetH
    }

    private fun chooseYuvSize(chars: CameraCharacteristics, targetW: Int, targetH: Int): Pair<Int, Int> {
        val streamMap = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            ?: return targetW to targetH
        val choices = runCatching { streamMap.getOutputSizes(ImageFormat.YUV_420_888) }.getOrNull()
            ?: return targetW to targetH
        if (choices.isEmpty()) return targetW to targetH
        choices.firstOrNull { it.width == targetW && it.height == targetH }?.let {
            return it.width to it.height
        }
        val targetPixels = targetW.toLong() * targetH.toLong()
        val best = choices
            .filter { it.width.toLong() * it.height.toLong() <= targetPixels }
            .maxByOrNull { it.width.toLong() * it.height.toLong() }
            ?: choices.minByOrNull { it.width.toLong() * it.height.toLong() }
        return if (best != null) best.width to best.height else targetW to targetH
    }

    private fun selectHighSpeedRangeIfNeeded(): Range<Int>? {
        if (fps <= 30 || !needVideo || needHttpJpeg || codecName == "mjpeg") return null
        val chars = currentChars ?: return null
        val streamMap = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return null
        val regularRanges = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
        val minDurNs = runCatching {
            streamMap.getOutputMinFrameDuration(MediaCodec::class.java, Size(width, height))
        }.getOrDefault(0L)
        val vendorFps = CameraCapabilityInspector.queryVendorMaxVideoFps(chars, width, height)
        val maxFrameDurForFpsNs = 1_050_000_000L / fps.coerceAtLeast(1)
        val regularSupportsResFps = regularRanges != null &&
            regularRanges.any { it.upper >= fps } &&
            ((minDurNs in 1L..maxFrameDurForFpsNs) || vendorFps >= fps)
        if (regularSupportsResFps) {
            return null
        }
        val hsSize = runCatching { streamMap.highSpeedVideoSizes }
            .getOrDefault(emptyArray())
            .firstOrNull { it.width == width && it.height == height } ?: return null
        val hsRanges = runCatching { streamMap.getHighSpeedVideoFpsRangesFor(hsSize) }
            .getOrDefault(emptyArray())
            .filter { range ->
                range.upper >= fps && runCatching {
                    streamMap.getHighSpeedVideoSizesFor(range)
                        .any { s -> s.width == width && s.height == height }
                }.getOrDefault(true)
            }
        if (hsRanges.isEmpty()) return null

        // Prefer exact fixed [fps, fps] first; if that stalled on an OEM HAL (e.g. Kirin/Snapdragon),
        // flip to variable [30, fps] on retry before falling back to regular session!
        return if (preferVariableHighSpeedRange) {
            hsRanges.firstOrNull { it.lower < it.upper && it.upper == fps }
                ?: hsRanges.firstOrNull { it.lower < it.upper }
                ?: hsRanges.firstOrNull { it.lower == fps && it.upper == fps }
                ?: hsRanges.minByOrNull { it.upper }
        } else {
            hsRanges.firstOrNull { it.lower == fps && it.upper == fps }
                ?: hsRanges.filter { it.lower == it.upper }.minByOrNull { it.upper }
                ?: hsRanges.firstOrNull { it.upper == fps }
                ?: hsRanges.minByOrNull { it.upper }
        }
    }

    private fun sanitizeProfileForActiveCamera(preferFpsMatch: Boolean = false): Boolean {
        val chars = currentChars ?: return false
        if (codecName == "h265" && !CameraCapabilityInspector.hasHardwareEncoder(MediaFormat.MIMETYPE_VIDEO_HEVC)) {
            Log.w("PirateCamScan", "HEVC requested without hardware encoder; falling back to H.264")
            codecName = "h264"
        }
        val mime = if (codecName == "h265") MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val profiles = CameraCapabilityInspector.scanSupportedProfiles(
            chars = chars,
            mime = mime,
            camTag = physicalId?.let { "$cameraId/$it" } ?: cameraId
        )
        if (profiles.isEmpty()) return false

        val prevW = width
        val prevH = height
        val prevFps = fps

        val exactRes = profiles.filter { it.width == width && it.height == height }
        val exactSupportsFps = exactRes.any { it.maxFps >= fps }

        if (exactSupportsFps) {
            return false
        }

        if (preferFpsMatch && fps > 30) {
            // User explicitly switched to high FPS (e.g. 120fps): pick the highest resolution
            // that actually supports this FPS (e.g. 1280x720@120), or clamp FPS if none does.
            val fpsCandidates = profiles.filter { it.maxFps >= fps }
            if (fpsCandidates.isNotEmpty()) {
                val best = fpsCandidates.maxWithOrNull(
                    compareBy<CameraCapabilityInspector.ScannedProfile> {
                        it.width.toLong() * it.height.toLong()
                    }.thenBy { it.maxFps }
                )!!
                width = best.width
                height = best.height
            } else {
                // Camera lens does not support requested FPS at any resolution: keep/clamp resolution and clamp FPS.
                val resPool = if (exactRes.isNotEmpty()) exactRes else {
                    val reqPixels = width.toLong() * height.toLong()
                    val bestRes = profiles
                        .filter { it.width.toLong() * it.height.toLong() <= reqPixels }
                        .maxByOrNull { it.width.toLong() * it.height.toLong() }
                        ?: profiles.maxByOrNull { it.width.toLong() * it.height.toLong() }!!
                    width = bestRes.width
                    height = bestRes.height
                    profiles.filter { it.width == width && it.height == height }
                }
                val maxSupportedFps = resPool.maxOfOrNull { it.maxFps } ?: 30
                fps = fps.coerceAtMost(maxSupportedFps).coerceIn(24, 120)
            }
        } else {
            // Preserve requested resolution (or clamp to closest supported), then clamp FPS to its max.
            val (targetW, targetH) = if (exactRes.isNotEmpty()) {
                width to height
            } else {
                val reqPixels = width.toLong() * height.toLong()
                val best = profiles
                    .filter { it.width.toLong() * it.height.toLong() <= reqPixels }
                    .maxWithOrNull(
                        compareBy<CameraCapabilityInspector.ScannedProfile> {
                            it.width.toLong() * it.height.toLong()
                        }.thenBy { it.maxFps }
                    )
                    ?: profiles.maxWithOrNull(
                        compareBy<CameraCapabilityInspector.ScannedProfile> {
                            it.width.toLong() * it.height.toLong()
                        }.thenBy { it.maxFps }
                    )!!
                best.width to best.height
            }
            width = targetW
            height = targetH
            val maxAtRes = profiles
                .filter { it.width == width && it.height == height }
                .maxOfOrNull { it.maxFps } ?: 30
            if (fps > maxAtRes) {
                fps = maxAtRes.coerceIn(24, 120)
            }
        }

        val changed = width != prevW || height != prevH || fps != prevFps
        if (changed) {
            Log.w(
                "PirateCamScan",
                "Adjusted unsupported profile ${prevW}x${prevH}@${prevFps} -> ${width}x${height}@${fps} on cam=$cameraId"
            )
        }
        return changed
    }

    private fun resolveTargetFpsRange(chars: CameraCharacteristics, hsRange: Range<Int>?): Range<Int> {
        if (hsRange != null) return hsRange
        val availableFps = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?: return Range(fps.coerceAtMost(30), fps)

        if (fps <= 30) {
            return availableFps.firstOrNull { it.lower == fps && it.upper == fps }
                ?: availableFps.filter { it.upper == fps }.maxByOrNull { it.lower }
                ?: availableFps.filter { it.upper <= fps }.maxByOrNull { it.upper * 1000 + it.lower }
                ?: availableFps.minByOrNull { kotlin.math.abs(it.upper - fps) * 1000 - it.lower }
                ?: Range(fps.coerceAtMost(30), fps)
        }

        if (preferVariableHighSpeedRange) {
            availableFps.firstOrNull { it.lower < it.upper && it.upper == fps }?.let { return it }
        }

        return availableFps.firstOrNull { it.lower == fps && it.upper == fps }
            ?: availableFps.filter { it.upper == fps }.maxByOrNull { it.lower }
            ?: availableFps.filter { it.upper >= fps }.minByOrNull { it.upper * 1000 - it.lower }
            ?: availableFps.maxByOrNull { it.upper * 1000 + it.lower }
            ?: Range(fps.coerceAtMost(30), fps)
    }

    private fun cancelWatchdog() {
        watchdogRunnable?.let { cameraHandler?.removeCallbacks(it) }
        watchdogRunnable = null
    }

    /**
     * Monitors CONSTRAINED_HIGH_SPEED AND >=60fps Camera2 sessions for silent Camera3 HAL or OMX
     * encoder stalls. Automatically switches to variable FPS range ([30, fps]), regular session,
     * or safely steps down to 30fps so no phone ever freezes on 60fps/120fps!
     */
    private fun scheduleHighSpeedWatchdog(gen: Long) {
        cancelWatchdog()
        if (!activeVideoEnc || (activeHighSpeedRange == null && fps < 60)) return
        val handler = cameraHandler ?: return
        var prevEncFrames = encoder.encodedFrames.get()
        var stallTicks = 0
        val task = object : Runnable {
            override fun run() {
                if (gen != sessionGeneration || cameraDevice == null || !activeVideoEnc) {
                    return
                }
                if (activeHighSpeedRange == null && fps < 60) {
                    return
                }
                val now = System.currentTimeMillis()
                val curEncFrames = encoder.encodedFrames.get()
                val noNewEncFrames = curEncFrames == prevEncFrames
                val halSilentMs = if (lastCaptureCallbackMs > 0L) now - lastCaptureCallbackMs else 0L
                prevEncFrames = curEncFrames

                if (noNewEncFrames || halSilentMs >= 1600L) {
                    stallTicks += 1
                    Log.w(
                        "PirateCamFPS",
                        "Stream stall detected (gen=$gen fps=$fps encFrames=$curEncFrames halSilentMs=$halSilentMs ticks=$stallTicks hsRange=$activeHighSpeedRange)"
                    )
                    if (stallTicks >= 2) {
                        highSpeedStallRecoveries += 1
                        if (!preferVariableHighSpeedRange && highSpeedStallRecoveries == 1) {
                            preferVariableHighSpeedRange = true
                            Log.w("PirateCamFPS", "Retrying ${fps}fps with variable FPS AE range")
                            createCaptureSession(forceRegular = activeHighSpeedRange == null, fallbackAttempt = 1)
                        } else if (activeHighSpeedRange != null) {
                            preferVariableHighSpeedRange = false
                            Log.w("PirateCamFPS", "High-speed stalled; reopening cleanly in regular session")
                            nextOpenForceRegular = true
                            openActiveCamera()
                        } else {
                            preferVariableHighSpeedRange = false
                            Log.w("PirateCamFPS", "Regular ${fps}fps stalled; stepping down to 30fps")
                            fps = 30
                            createCaptureSession(forceRegular = true, fallbackAttempt = 2)
                        }
                        return
                    }
                } else {
                    stallTicks = 0
                }
                handler.postDelayed(this, 1000L)
            }
        }
        watchdogRunnable = task
        handler.postDelayed(task, 1800L)
    }

    private fun closeHsPreviewSink() {
        runCatching { hsPreviewSink?.release() }
        hsPreviewSink = null
    }

    private fun closeActiveSessionOnly() {
        cancelWatchdog()
        val old = captureSession
        captureSession = null
        if (old != null) {
            runCatching { old.stopRepeating() }
            // Avoid blocking abortCaptures() on a stalled CONSTRAINED_HIGH_SPEED HAL (can block 10s on Kirin)
            if (activeHighSpeedRange == null) {
                runCatching { old.abortCaptures() }
            }
            runCatching { old.close() }
        }
        closeHsPreviewSink()
    }

    private fun stepDownProfileForFallback(forceRegular: Boolean): Boolean {
        val chars = currentChars
        val regularMax = chars?.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?.maxOfOrNull { it.upper } ?: 30
        return when {
            codecName == "h265" -> {
                codecName = "h264"
                true
            }
            forceRegular && fps > regularMax -> {
                fps = regularMax.coerceIn(24, 60)
                true
            }
            fps > 60 -> {
                fps = 60
                true
            }
            fps > 30 -> {
                fps = 30
                true
            }
            width > 1920 || height > 1080 -> {
                width = 1920
                height = 1080
                true
            }
            width > 1280 || height > 720 -> {
                width = 1280
                height = 720
                true
            }
            else -> false
        }
    }

    private fun createCaptureSession(
        forceRegular: Boolean = false,
        fallbackAttempt: Int = 0,
        preferFpsMatch: Boolean = false
    ) {
        val camera = cameraDevice ?: return
        val handler = cameraHandler ?: return
        val gen = ++sessionGeneration

        // CRITICAL: Stop and close any existing CaptureSession BEFORE releasing the old
        // MediaCodec input Surface! Otherwise Camera2 HAL hits BufferQueue -19 / force-close
        // during rapid 60 <-> 120fps or codec switches.
        closeActiveSessionOnly()
        closeJpegReader()
        encoder.stop()
        activeVideoEnc = false
        val wantMjpegVideo = needVideo && codecName == "mjpeg"

        if (forceRegular) {
            val regularMax = currentChars
                ?.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                ?.maxOfOrNull { it.upper } ?: 30
            if (fps > regularMax) {
                fps = regularMax.coerceIn(24, 60)
            }
        }

        sanitizeProfileForActiveCamera(preferFpsMatch = preferFpsMatch && !forceRegular)

        val hsRange = if (forceRegular) null else selectHighSpeedRangeIfNeeded()
        activeHighSpeedRange = hsRange
        val useHighSpeed = hsRange != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
        val resolvedRange = currentChars?.let { resolveTargetFpsRange(it, hsRange) }
            ?: Range(fps.coerceAtMost(30), fps)
        activeTargetFpsRange = resolvedRange

        currentChars?.let { chars ->
            val (pw, ph) = choosePreviewSize(chars, width, height)
            val orient = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            runCatching { previewSurfaceTexture?.setDefaultBufferSize(pw, ph) }
            onPreviewConfigChanged?.invoke(pw, ph, orient)
        }
        publishCapabilities()

        val surfaces = mutableListOf<Surface>()
        if (useHighSpeed) {
            // Android CameraConstrainedHighSpeedCaptureSession & Kirin/Qualcomm Camera3 HALs
            // require a paired SurfaceTexture preview surface matching the exact high-speed size
            // alongside the MediaCodec recording surface; single-surface high-speed sessions
            // frequently stall after ~12-56 frames inside the ISP!
            val sink = runCatching { HighSpeedPreviewSink.create(width, height) }
                .onFailure { Log.w("PirateCamFPS", "HighSpeedPreviewSink init failed: ${it.message}") }
                .getOrNull()
            if (sink != null) {
                hsPreviewSink = sink
                surfaces.add(sink.surface)
            }
        } else if (previewHostActive && previewSurface?.isValid == true) {
            surfaces.add(previewSurface!!)
        } else if (needVideo && codecName != "mjpeg") {
            // Phone screen is off / backgrounded while streaming: attach lightweight background
            // SurfaceTexture sink (640x360) so OEM dual-stream Video Scene HALs stay active
            // with 0 UI/VSYNC buffer backpressure!
            val sink = runCatching { HighSpeedPreviewSink.create(640, 360) }.getOrNull()
            if (sink != null) {
                hsPreviewSink = sink
                surfaces.add(sink.surface)
            }
        }

        if (needVideo && !wantMjpegVideo) {
            lastTelemetryMs = 0L
            lastFrameCount = 0L
            lastEncodedBytes = 0L
            val sensorFps = resolvedRange.upper
            val encStart = runCatching {
                encoder.start(
                    width = width,
                    height = height,
                    fps = fps,
                    bitrateKbps = bitrateKbps,
                    useHevc = codecName == "h265",
                    captureFps = sensorFps
                )
            }
            if (encStart.isFailure) {
                Log.e(
                    "PirateCamScan",
                    "Encoder failed for ${width}x${height}@${fps} (attempt=$fallbackAttempt); stepping down safely",
                    encStart.exceptionOrNull()
                )
                encoder.stop()
                activeVideoEnc = false
                if (fallbackAttempt < 3 && stepDownProfileForFallback(forceRegular = true)) {
                    createCaptureSession(forceRegular = true, fallbackAttempt = fallbackAttempt + 1)
                }
                return
            }
            surfaces.add(encStart.getOrThrow())
            activeVideoEnc = true
        } else {
            activeVideoEnc = false
        }

        Log.w(
            "PirateCamFPS",
            "session gen=$gen cam=$cameraId ${width}x${height} targetFps=$fps codec=$codecName range=$resolvedRange hs=$useHighSpeed varHs=$preferVariableHighSpeedRange attempt=$fallbackAttempt"
        )

        if (wantMjpegVideo || (needHttpJpeg && !useHighSpeed)) {
            if (wantMjpegVideo) {
                lastTelemetryMs = 0L
                lastFrameCount = 0L
                lastEncodedBytes = 0L
                lastMjpegVideoNs = 0L
                mjpegFrames.set(0L)
                mjpegBytes.set(0L)
            }
            if (mjpegThread == null || mjpegThread?.isAlive != true) {
                mjpegThread = HandlerThread("FreeCamMjpeg").apply { start() }
                mjpegHandler = Handler(mjpegThread!!.looper)
            }
            mjpegBusy.set(false)
            val (jw, jh) = if (wantMjpegVideo) {
                currentChars?.let { chooseYuvSize(it, width.coerceAtMost(1920), height.coerceAtMost(1080)) }
                    ?: (width.coerceAtMost(1920) to height.coerceAtMost(1080))
            } else {
                1280 to 720
            }
            val reader = ImageReader.newInstance(jw, jh, ImageFormat.YUV_420_888, 3)
            reader.setOnImageAvailableListener({ r ->
                val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                try {
                    val nowMs = System.currentTimeMillis()
                    val imgNs = img.timestamp
                    val minMjpegIntervalNs = 1_000_000_000L / fps.coerceIn(15, 60)
                    val wantVideoNow = wantMjpegVideo && (lastMjpegVideoNs == 0L || (imgNs - lastMjpegVideoNs) >= (minMjpegIntervalNs * 85L) / 100L)
                    val pushHttpNow = needHttpJpeg && (nowMs - lastJpegMs >= 45L)
                    if ((!wantVideoNow && !pushHttpNow) || !mjpegBusy.compareAndSet(false, true)) {
                        return@setOnImageAvailableListener
                    }

                    val w = img.width
                    val h = img.height
                    val nv21Size = w * h * 3 / 2
                    if (nv21Scratch.size != nv21Size) {
                        nv21Scratch = ByteArray(nv21Size)
                    }
                    packYuv420888ToNv21(img, nv21Scratch)
                    val nv21Copy = nv21Scratch.copyOf()
                    if (wantVideoNow) {
                        lastMjpegVideoNs = imgNs
                    }
                    if (pushHttpNow) {
                        lastJpegMs = nowMs
                    }
                    val tsUs = imgNs / 1000L
                    val quality = if (wantVideoNow) {
                        ((bitrateKbps / 400) + 55).coerceIn(50, 92)
                    } else {
                        82
                    }
                    val worker = mjpegHandler
                    if (worker == null) {
                        mjpegBusy.set(false)
                        return@setOnImageAvailableListener
                    }
                    worker.post {
                        try {
                            jpegOutStream.reset()
                            val yuvImg = YuvImage(nv21Copy, ImageFormat.NV21, w, h, null)
                            if (yuvImg.compressToJpeg(Rect(0, 0, w, h), quality, jpegOutStream)) {
                                val bytes = jpegOutStream.toByteArray()
                                val sz = bytes.size
                                if (sz > 0) {
                                    if (jpegDirectBuf.capacity() < sz) {
                                        jpegDirectBuf = ByteBuffer.allocateDirect(sz + 65536)
                                    }
                                    jpegDirectBuf.clear()
                                    jpegDirectBuf.put(bytes)
                                    jpegDirectBuf.flip()
                                    if (wantVideoNow) {
                                        RustNativeBridge.nativePushVideoFrame(jpegDirectBuf, sz, tsUs, true, false, 2)
                                        mjpegFrames.incrementAndGet()
                                        mjpegBytes.addAndGet(sz.toLong())
                                    }
                                    if (pushHttpNow) {
                                        jpegDirectBuf.rewind()
                                        RustNativeBridge.nativePushHttpJpegFrame(jpegDirectBuf, sz)
                                    }
                                }
                            }
                        } catch (t: Throwable) {
                            Log.w("PirateCamMjpeg", "JPEG worker error: ${t.message}")
                        } finally {
                            mjpegBusy.set(false)
                        }
                    }
                } finally {
                    img.close()
                }
            }, handler)
            jpegReader = reader
            surfaces.add(reader.surface)
            activeVideoMjpeg = wantMjpegVideo
            activeHttpJpeg = needHttpJpeg
        } else {
            activeVideoMjpeg = false
            activeHttpJpeg = false
        }

        if (surfaces.isEmpty()) return

        activeTargets = surfaces.toList()

        val sessionCallback = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(session: CameraCaptureSession) {
                if (gen != sessionGeneration || cameraDevice == null) {
                    runCatching { session.close() }
                    return
                }
                asyncErrorCount = 0
                lastCaptureCallbackMs = System.currentTimeMillis()
                captureSession = session
                updateRepeatingRequest()
                scheduleHighSpeedWatchdog(gen)
            }

            override fun onConfigureFailed(session: CameraCaptureSession) {
                if (gen != sessionGeneration || cameraDevice == null) {
                    runCatching { session.close() }
                    return
                }
                if (useHighSpeed && fallbackAttempt < 3) {
                    Log.w(
                        "PirateCamFPS",
                        "High-speed session configure failed for ${width}x${height}@${fps}; falling back to regular Camera2 session"
                    )
                    postCamera("hs_configure_fallback") {
                        if (gen == sessionGeneration) {
                            createCaptureSession(forceRegular = true, fallbackAttempt = fallbackAttempt + 1)
                        }
                    }
                } else if (fallbackAttempt < 3 && stepDownProfileForFallback(forceRegular = true)) {
                    Log.w(
                        "PirateCamCam2",
                        "Capture session configure failed; stepping down to ${width}x${height}@${fps}"
                    )
                    postCamera("reg_configure_fallback") {
                        if (gen == sessionGeneration) {
                            createCaptureSession(forceRegular = true, fallbackAttempt = fallbackAttempt + 1)
                        }
                    }
                } else {
                    Log.e("PirateCamCam2", "Regular capture session configuration failed (exhausted fallbacks)")
                }
            }
        }

        val createRes = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val useHdr10 = !useHighSpeed && hdrEnabled && supportsHdr10(currentChars)
                val configs = surfaces.map { s ->
                    OutputConfiguration(s).apply {
                        val phys = physicalId
                        if (!useHighSpeed && !phys.isNullOrEmpty() && phys != cameraId) {
                            runCatching { setPhysicalCameraId(phys) }
                        }
                        if (useHdr10 && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                            runCatching { setDynamicRangeProfile(DynamicRangeProfiles.HLG10) }
                        }
                    }
                }
                val sessionType = if (useHighSpeed) {
                    SessionConfiguration.SESSION_HIGH_SPEED
                } else {
                    SessionConfiguration.SESSION_REGULAR
                }
                val sessionCfg = SessionConfiguration(
                    sessionType,
                    configs,
                    sessionExecutor,
                    sessionCallback
                )
                val isRegularVideoEnc = !useHighSpeed && activeVideoEnc && !activeVideoMjpeg
                val initTemplate = if (useHighSpeed || activeVideoEnc) {
                    CameraDevice.TEMPLATE_RECORD
                } else {
                    CameraDevice.TEMPLATE_PREVIEW
                }
                runCatching {
                    camera.createCaptureRequest(initTemplate).apply {
                        set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO)
                        set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                        set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, resolvedRange)
                        if (useHighSpeed || isRegularVideoEnc) {
                            set(
                                CaptureRequest.CONTROL_CAPTURE_INTENT,
                                CaptureRequest.CONTROL_CAPTURE_INTENT_VIDEO_RECORD
                            )
                            set(
                                CaptureRequest.CONTROL_SCENE_MODE,
                                CaptureRequest.CONTROL_SCENE_MODE_DISABLED
                            )
                        }
                        if (isRegularVideoEnc) {
                            applyHuaweiVideoVendorHints(this, fps)
                        }
                    }.build()
                }.getOrNull()?.let { initReq ->
                    runCatching { sessionCfg.setSessionParameters(initReq) }
                }
                camera.createCaptureSession(sessionCfg)
            } else {
                @Suppress("DEPRECATION")
                camera.createCaptureSession(surfaces, sessionCallback, handler)
            }
        }

        if (createRes.isFailure) {
            val err = createRes.exceptionOrNull()
            Log.e(
                "PirateCamFPS",
                "createCaptureSession threw (hs=$useHighSpeed ${width}x${height}@${fps} attempt=$fallbackAttempt)",
                err
            )
            val isDeviceDead = err is CameraAccessException &&
                (err.reason == CameraAccessException.CAMERA_ERROR ||
                    err.reason == CameraAccessException.CAMERA_DISCONNECTED)
            if (isDeviceDead) {
                nextOpenForceRegular = true
                cameraHandler?.postDelayed({
                    postCamera("reopen_after_create_err") {
                        if (needVideo || needHttpJpeg || needLocalPreview) {
                            openActiveCamera()
                        }
                    }
                }, 400L)
            } else if (useHighSpeed && fallbackAttempt < 3) {
                createCaptureSession(forceRegular = true, fallbackAttempt = fallbackAttempt + 1)
            } else if (fallbackAttempt < 3 && stepDownProfileForFallback(forceRegular = true)) {
                createCaptureSession(forceRegular = true, fallbackAttempt = fallbackAttempt + 1)
            }
        }
    }

    private fun supportsSensorManual(chars: CameraCharacteristics?): Boolean {
        if (chars == null) return false
        val aeModes = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_MODES) ?: IntArray(0)
        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        return aeModes.contains(CaptureRequest.CONTROL_AE_MODE_OFF) && isoRange != null && expRange != null
    }

    private fun supportsManualWb(chars: CameraCharacteristics?): Boolean {
        if (chars == null) return false
        val caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
        return caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_POST_PROCESSING)
    }

    private fun supportsHdr10(chars: CameraCharacteristics?): Boolean {
        if (chars == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return false
        val caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
        return caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_DYNAMIC_RANGE_TEN_BIT)
    }

    private fun sanitizeOpticsForActiveCamera(chars: CameraCharacteristics) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val zr = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
            if (zr != null) {
                zoomRatio = zoomRatio.coerceIn(zr.lower, zr.upper)
            }
        } else {
            val maxDig = chars.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 4.0f
            zoomRatio = zoomRatio.coerceIn(1.0f, maxDig)
        }

        val evRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        if (evRange != null) {
            evCompensation = evCompensation.coerceIn(evRange.lower, evRange.upper)
        }

        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        if (isoRange != null) {
            manualIso = manualIso.coerceIn(isoRange.lower, isoRange.upper)
        }
        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        if (expRange != null) {
            manualExposureNs = manualExposureNs.coerceIn(expRange.lower, expRange.upper)
        }

        val minFocus = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0.0f
        if (minFocus <= 0.0f) {
            manualFocusDiopters = 0.0f
            focusMode = "continuous_video"
        } else {
            manualFocusDiopters = manualFocusDiopters.coerceIn(0.0f, minFocus)
        }

        val hasFlash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) ?: false
        if (!hasFlash) {
            torchEnabled = false
            torchStrength = 1
        } else {
            val maxTorch = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                (chars.get(CameraCharacteristics.FLASH_INFO_STRENGTH_MAXIMUM_LEVEL) ?: 1).coerceAtLeast(1)
            } else {
                1
            }
            torchStrength = torchStrength.coerceIn(1, maxTorch)
        }

        val oisModes = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION) ?: IntArray(0)
        val eisModes = chars.get(CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES) ?: IntArray(0)
        val hasOis = oisModes.contains(CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON)
        val hasEis = eisModes.contains(CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE_ON)
        stabilization = when (stabilization) {
            "optical" -> if (hasOis) "optical" else if (hasEis) "electronic" else "off"
            "electronic" -> if (hasEis) "electronic" else if (hasOis) "optical" else "off"
            "hybrid" -> when {
                hasOis && hasEis -> "hybrid"
                hasOis -> "optical"
                hasEis -> "electronic"
                else -> "off"
            }
            else -> "off"
        }

        if (!supportsHdr10(chars)) {
            hdrEnabled = false
        }

        tapFocusRegion = null
        hasLiveAutoExposure = false
        evMismatchFrames = 0
        halIgnoresHardwareEv = false
        evSensorFallbackActive = false
        aeLockMismatchFrames = 0
        aeLockSensorFallbackActive = false
        lastAutoColorTransform = null
        lastAutoColorGains = null
    }

    /**
     * Creates a brand-new [CaptureRequest.Builder] for every request so stale manual keys
     * (SENSOR_SENSITIVITY, SENSOR_EXPOSURE_TIME, LENS_FOCUS_DISTANCE, COLOR_CORRECTION_GAINS,
     * CONTROL_AF_REGIONS, etc.) NEVER leak across mode switches.
     */
    private fun createFreshRequestBuilder(): CaptureRequest.Builder? {
        val camera = cameraDevice ?: return null
        val targets = activeTargets.filter { it.isValid }
        if (targets.isEmpty()) return null
        val template = if (activeHighSpeedRange != null || activeVideoEnc) {
            CameraDevice.TEMPLATE_RECORD
        } else {
            CameraDevice.TEMPLATE_PREVIEW
        }
        val builder = runCatching { camera.createCaptureRequest(template) }
            .onFailure { Log.e("PirateCamCam2", "createCaptureRequest failed", it) }
            .getOrNull() ?: return null
        targets.forEach { builder.addTarget(it) }
        return builder
    }

    private fun applyHuaweiVideoVendorHints(builder: CaptureRequest.Builder, targetFps: Int) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        fun <T> setVendor(name: String, cls: Class<T>, value: T) {
            runCatching { builder.set(CaptureRequest.Key(name, cls), value) }
        }
        val manualExposureActive =
            exposureMode == "manual" || evSensorFallbackActive || aeLockSensorFallbackActive
        if (!manualExposureActive) {
            setVendor("com.huawei.capture.metadata.cameraSessionSceneMode", Int::class.javaObjectType, 28)
            setVendor("com.huawei.capture.metadata.cameraSceneMode", Int::class.javaObjectType, 28)
        }
        setVendor("com.huawei.capture.metadata.hw-video-fps", Int::class.javaObjectType, targetFps)
        setVendor("com.huawei.capture.metadata.hw-snapshot-mode", Int::class.javaObjectType, 0)
        setVendor(
            "com.huawei.capture.metadata.hwVideo4kMode",
            Int::class.javaObjectType,
            if (width >= 3840 || height >= 2160) 1 else 0
        )
        setVendor("com.huawei.capture.metadata.hw-video-dynamic-fps-mode", Int::class.javaObjectType, 0)
        setVendor("com.huawei.capture.metadata.hwVideoReductionFpsEscape", Byte::class.javaObjectType, 1.toByte())
        setVendor("com.huawei.capture.metadata.hwRecordingStatus", Byte::class.javaObjectType, 1.toByte())
    }

    /**
     * Computes hardware sensor `(ISO, exposureTimeNs)` equivalent to `evSteps` relative to
     * `(baseIso, baseExpNs)` when a LIMITED OEM HAL ignores `CONTROL_AE_EXPOSURE_COMPENSATION`.
     */
    private fun computeEvFallbackExposure(
        chars: CameraCharacteristics,
        baseIso: Int,
        baseExpNs: Long,
        evSteps: Int
    ): Pair<Int, Long> {
        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        val isoMin = isoRange?.lower ?: 50
        val isoMax = isoRange?.upper ?: 6400
        val expMin = expRange?.lower ?: 100_000L
        val expMax = expRange?.upper ?: 200_000_000L
        val evStep = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toFloat() ?: 0.333f

        val safeIso = baseIso.coerceIn(isoMin, isoMax)
        val safeExp = baseExpNs.coerceIn(expMin, expMax)
        val stops = (evSteps.toDouble() * evStep.toDouble()).coerceIn(-4.0, 4.0)
        val factor = 2.0.pow(stops)
        val targetProduct = safeIso.toDouble() * safeExp.toDouble() * factor

        val frameBudgetNs = (1_000_000_000L / fps.coerceIn(15, 60)).coerceIn(expMin, expMax)
        val maxSmoothExp = expMax.coerceAtMost(100_000_000L).coerceAtLeast(frameBudgetNs)

        var outIso: Int
        var outExp: Long
        if (factor < 1.0) {
            // Darken cleanly: drop ISO first for lower noise, then shorten shutter speed.
            outExp = safeExp
            val desiredIso = (targetProduct / outExp.toDouble()).roundToInt()
            if (desiredIso >= isoMin) {
                outIso = desiredIso.coerceIn(isoMin, isoMax)
            } else {
                outIso = isoMin
                outExp = (targetProduct / outIso.toDouble()).roundToLong().coerceIn(expMin, expMax)
            }
        } else {
            // Brighten cleanly: lengthen shutter up to frame budget first, then raise ISO, then extend shutter.
            val capExp = maxOf(safeExp, frameBudgetNs)
            val desiredExp = (targetProduct / safeIso.toDouble()).roundToLong()
            if (desiredExp <= capExp) {
                outExp = desiredExp.coerceIn(expMin, expMax)
                outIso = safeIso
            } else {
                outExp = capExp.coerceIn(expMin, expMax)
                val desiredIso = (targetProduct / outExp.toDouble()).roundToInt()
                if (desiredIso <= isoMax) {
                    outIso = desiredIso.coerceIn(isoMin, isoMax)
                } else {
                    outIso = isoMax
                    outExp = (targetProduct / outIso.toDouble()).roundToLong().coerceIn(expMin, maxSmoothExp)
                }
            }
        }
        return outIso to outExp
    }

    private fun applyAllParametersToBuilder(builder: CaptureRequest.Builder) {
        val chars = currentChars ?: return

        // Strict CameraConstrainedHighSpeedCaptureSession compliance:
        // Many OEM Camera3 HALs (Huawei Kirin, Qualcomm, Samsung) freeze after ~50-60 frames
        // in CONSTRAINED_HIGH_SPEED mode if OIS, FACE_PRIORITY scene mode, AF_REGIONS, or
        // non-record capture intent are attached to high-speed bursts!
        val isHighSpeed = activeHighSpeedRange != null
        if (isHighSpeed) {
            val targetRange = activeTargetFpsRange ?: activeHighSpeedRange!!
            val evRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
            val aeLockAvail = chars.get(CameraCharacteristics.CONTROL_AE_LOCK_AVAILABLE) ?: true
            val awbModes = chars.get(CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES) ?: IntArray(0)
            val awbLockAvail = chars.get(CameraCharacteristics.CONTROL_AWB_LOCK_AVAILABLE) ?: true
            val minFocusDist = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0.0f
            val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)

            builder.set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO)
            builder.set(CaptureRequest.CONTROL_CAPTURE_INTENT, CaptureRequest.CONTROL_CAPTURE_INTENT_VIDEO_RECORD)
            builder.set(CaptureRequest.CONTROL_SCENE_MODE, CaptureRequest.CONTROL_SCENE_MODE_DISABLED)
            builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
            builder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, targetRange)
            val clampedEv = if (evRange != null) evCompensation.coerceIn(evRange.lower, evRange.upper) else evCompensation
            builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, clampedEv)
            if (aeLockAvail) {
                builder.set(CaptureRequest.CONTROL_AE_LOCK, aeLock)
            }
            val hsAwb = when (wbMode) {
                "daylight" -> CaptureRequest.CONTROL_AWB_MODE_DAYLIGHT
                "cloudy" -> CaptureRequest.CONTROL_AWB_MODE_CLOUDY_DAYLIGHT
                "incandescent" -> CaptureRequest.CONTROL_AWB_MODE_INCANDESCENT
                "fluorescent" -> CaptureRequest.CONTROL_AWB_MODE_FLUORESCENT
                "shade" -> CaptureRequest.CONTROL_AWB_MODE_SHADE
                else -> CaptureRequest.CONTROL_AWB_MODE_AUTO
            }
            builder.set(
                CaptureRequest.CONTROL_AWB_MODE,
                if (awbModes.contains(hsAwb)) hsAwb else CaptureRequest.CONTROL_AWB_MODE_AUTO
            )
            if (awbLockAvail) {
                builder.set(CaptureRequest.CONTROL_AWB_LOCK, awbLock && wbMode == "auto")
            }
            when {
                (focusMode == "manual" || focusMode == "infinity") && afModes.contains(CaptureRequest.CONTROL_AF_MODE_OFF) -> {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                    val targetD = if (focusMode == "infinity") {
                        if (minFocusDist > 0.01f) 0.01f else 0.0f
                    } else if (minFocusDist > 0.01f) {
                        manualFocusDiopters.coerceIn(0.01f, minFocusDist)
                    } else {
                        0.0f
                    }
                    builder.set(CaptureRequest.LENS_FOCUS_DISTANCE, targetD)
                }
                afModes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO) ->
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
                afModes.contains(CaptureRequest.CONTROL_AF_MODE_OFF) ->
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
            }
            val oisModes = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION) ?: IntArray(0)
            if (oisModes.isNotEmpty()) {
                builder.set(CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE, CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_OFF)
            }
            val eisModes = chars.get(CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES) ?: IntArray(0)
            if (eisModes.isNotEmpty()) {
                builder.set(CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE, CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE_OFF)
            }
            val hasFlash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) ?: false
            builder.set(
                CaptureRequest.FLASH_MODE,
                if (hasFlash && torchEnabled) CaptureRequest.FLASH_MODE_TORCH else CaptureRequest.FLASH_MODE_OFF
            )
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val zRange = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                val clamped = if (zRange != null) zoomRatio.coerceIn(zRange.lower, zRange.upper) else zoomRatio
                builder.set(CaptureRequest.CONTROL_ZOOM_RATIO, clamped)
            }
            return
        }

        if (activeVideoEnc && !activeVideoMjpeg) {
            builder.set(
                CaptureRequest.CONTROL_CAPTURE_INTENT,
                CaptureRequest.CONTROL_CAPTURE_INTENT_VIDEO_RECORD
            )
            builder.set(
                CaptureRequest.CONTROL_SCENE_MODE,
                CaptureRequest.CONTROL_SCENE_MODE_DISABLED
            )
            applyHuaweiVideoVendorHints(builder, fps)
        }

        if (activeVideoMjpeg || activeHttpJpeg) {
            val orient = if (activeVideoMjpeg) {
                0
            } else {
                chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            }
            val quality = if (activeVideoMjpeg) {
                ((bitrateKbps / 400) + 55).coerceIn(50, 92).toByte()
            } else {
                82.toByte()
            }
            builder.set(CaptureRequest.JPEG_ORIENTATION, orient)
            builder.set(CaptureRequest.JPEG_QUALITY, quality)
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val zRange = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
            val clamped = if (zRange != null) zoomRatio.coerceIn(zRange.lower, zRange.upper) else zoomRatio
            builder.set(CaptureRequest.CONTROL_ZOOM_RATIO, clamped)
        } else {
            val activeRect = chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
            if (activeRect != null) {
                val maxDig = chars.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 4.0f
                val z = zoomRatio.coerceIn(1.0f, maxDig)
                val cropW = (activeRect.width() / z).toInt()
                val cropH = (activeRect.height() / z).toInt()
                val dx = (activeRect.width() - cropW) / 2
                val dy = (activeRect.height() - cropH) / 2
                builder.set(
                    CaptureRequest.SCALER_CROP_REGION,
                    Rect(dx, dy, dx + cropW, dy + cropH)
                )
            }
        }

        // --- Exposure (Manual / Sensor EV Fallback / Sensor AE Lock Fallback / Hardware Auto AE) ---
        val canManualSensor = supportsSensorManual(chars) && activeHighSpeedRange == null
        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        val evRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        val aeLockAvail = chars.get(CameraCharacteristics.CONTROL_AE_LOCK_AVAILABLE) ?: true
        val minFrameDurNs = 1_000_000_000L / fps.coerceIn(15, 120)

        when {
            exposureMode == "manual" && canManualSensor -> {
                val clampedIso = if (isoRange != null) manualIso.coerceIn(isoRange.lower, isoRange.upper) else manualIso
                val clampedExp = if (expRange != null) manualExposureNs.coerceIn(expRange.lower, expRange.upper) else manualExposureNs
                builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
                builder.set(CaptureRequest.SENSOR_SENSITIVITY, clampedIso)
                builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, clampedExp)
                builder.set(CaptureRequest.SENSOR_FRAME_DURATION, maxOf(clampedExp, minFrameDurNs))
            }
            exposureMode == "auto" && aeLock && aeLockSensorFallbackActive && canManualSensor -> {
                val clampedIso = if (isoRange != null) aeLockIso.coerceIn(isoRange.lower, isoRange.upper) else aeLockIso
                val clampedExp = if (expRange != null) aeLockExpNs.coerceIn(expRange.lower, expRange.upper) else aeLockExpNs
                builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
                builder.set(CaptureRequest.SENSOR_SENSITIVITY, clampedIso)
                builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, clampedExp)
                builder.set(CaptureRequest.SENSOR_FRAME_DURATION, maxOf(clampedExp, minFrameDurNs))
            }
            exposureMode == "auto" && evCompensation != 0 && evSensorFallbackActive && canManualSensor -> {
                val (evIso, evExp) = computeEvFallbackExposure(chars, evBaselineIso, evBaselineExpNs, evCompensation)
                builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
                builder.set(CaptureRequest.SENSOR_SENSITIVITY, evIso)
                builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, evExp)
                builder.set(CaptureRequest.SENSOR_FRAME_DURATION, maxOf(evExp, minFrameDurNs))
            }
            else -> {
                val targetRange = activeTargetFpsRange ?: resolveTargetFpsRange(chars, activeHighSpeedRange)
                builder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, targetRange)
                builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                val clampedEv = if (evRange != null) {
                    evCompensation.coerceIn(evRange.lower, evRange.upper)
                } else {
                    evCompensation
                }
                builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, clampedEv)
                if (aeLockAvail) {
                    builder.set(CaptureRequest.CONTROL_AE_LOCK, aeLock)
                }
            }
        }

        // --- Focus ---
        builder.set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO)
        builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
        val minFocusDist = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0.0f
        val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
        val maxAfRegions = chars.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AF) ?: 0

        when (focusMode) {
            "manual" -> {
                if (afModes.contains(CaptureRequest.CONTROL_AF_MODE_OFF)) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                }
                // Many LIMITED OEM HALs (e.g. Unisoc/Spreadtrum) treat exact 0.0f as "unset" and skip
                // driving the VCM motor back from macro. Using 0.01 D (~100m, well beyond hyperfocal)
                // reliably moves the lens to true optical infinity on all devices.
                val clampedDist = if (minFocusDist > 0.01f) {
                    manualFocusDiopters.coerceIn(0.01f, minFocusDist)
                } else if (minFocusDist > 0.0f) {
                    manualFocusDiopters.coerceIn(0.0f, minFocusDist)
                } else {
                    0.0f
                }
                builder.set(CaptureRequest.LENS_FOCUS_DISTANCE, clampedDist)
            }
            "infinity" -> {
                if (afModes.contains(CaptureRequest.CONTROL_AF_MODE_OFF)) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                }
                val infDist = if (minFocusDist > 0.01f) 0.01f else 0.0f
                builder.set(CaptureRequest.LENS_FOCUS_DISTANCE, infDist)
            }
            "auto" -> {
                val chosenAf = when {
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_AUTO) -> CaptureRequest.CONTROL_AF_MODE_AUTO
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO) -> CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_OFF) -> CaptureRequest.CONTROL_AF_MODE_OFF
                    else -> null
                }
                if (chosenAf != null) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, chosenAf)
                }
                if (maxAfRegions > 0 && tapFocusRegion != null) {
                    builder.set(CaptureRequest.CONTROL_AF_REGIONS, arrayOf(tapFocusRegion!!))
                }
            }
            else -> {
                val chosenAf = when {
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO) -> CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE) -> CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_AUTO) -> CaptureRequest.CONTROL_AF_MODE_AUTO
                    afModes.contains(CaptureRequest.CONTROL_AF_MODE_OFF) -> CaptureRequest.CONTROL_AF_MODE_OFF
                    else -> null
                }
                if (chosenAf != null) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, chosenAf)
                }
            }
        }

        // --- White Balance ---
        val awbModes = chars.get(CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES) ?: IntArray(0)
        val awbLockAvail = chars.get(CameraCharacteristics.CONTROL_AWB_LOCK_AVAILABLE) ?: true
        val hasManualWb = supportsManualWb(chars)

        fun setAwbPreset(modeConst: Int) {
            val chosen = if (awbModes.contains(modeConst)) modeConst else CaptureRequest.CONTROL_AWB_MODE_AUTO
            builder.set(CaptureRequest.CONTROL_AWB_MODE, chosen)
            if (hasManualWb) {
                builder.set(CaptureRequest.COLOR_CORRECTION_MODE, CaptureRequest.COLOR_CORRECTION_MODE_FAST)
            }
        }

        when (wbMode) {
            "manual_kelvin" -> {
                if (hasManualWb && awbModes.contains(CaptureRequest.CONTROL_AWB_MODE_OFF)) {
                    builder.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_OFF)
                    builder.set(
                        CaptureRequest.COLOR_CORRECTION_MODE,
                        CaptureRequest.COLOR_CORRECTION_MODE_TRANSFORM_MATRIX
                    )
                    builder.set(
                        CaptureRequest.COLOR_CORRECTION_TRANSFORM,
                        lastAutoColorTransform ?: IDENTITY_COLOR_TRANSFORM
                    )
                    builder.set(
                        CaptureRequest.COLOR_CORRECTION_GAINS,
                        kelvinToRggbGains(manualKelvin)
                    )
                } else {
                    // LIMITED devices without MANUAL_POST_PROCESSING ignore COLOR_CORRECTION_GAINS.
                    // Lock hardware WB to fixed Daylight (5500K neutral) so Auto AWB stops drifting
                    // while Desktop applies exact constant-luminance Kelvin chromatic adaptation.
                    if (awbModes.contains(CaptureRequest.CONTROL_AWB_MODE_DAYLIGHT)) {
                        builder.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_DAYLIGHT)
                    } else {
                        builder.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO)
                        if (awbLockAvail) {
                            builder.set(CaptureRequest.CONTROL_AWB_LOCK, true)
                        }
                    }
                }
            }
            "daylight" -> setAwbPreset(CaptureRequest.CONTROL_AWB_MODE_DAYLIGHT)
            "cloudy" -> setAwbPreset(CaptureRequest.CONTROL_AWB_MODE_CLOUDY_DAYLIGHT)
            "incandescent" -> setAwbPreset(CaptureRequest.CONTROL_AWB_MODE_INCANDESCENT)
            "fluorescent" -> setAwbPreset(CaptureRequest.CONTROL_AWB_MODE_FLUORESCENT)
            "shade" -> setAwbPreset(CaptureRequest.CONTROL_AWB_MODE_SHADE)
            else -> {
                builder.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO)
                if (awbLockAvail) {
                    builder.set(CaptureRequest.CONTROL_AWB_LOCK, awbLock)
                }
                if (hasManualWb) {
                    builder.set(CaptureRequest.COLOR_CORRECTION_MODE, CaptureRequest.COLOR_CORRECTION_MODE_FAST)
                }
            }
        }

        // --- Optical & Electronic Stabilization (only apply hardware-supported modes!) ---
        val oisModes = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION) ?: IntArray(0)
        val eisModes = chars.get(CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES) ?: IntArray(0)
        val wantOis = (stabilization == "optical" || stabilization == "hybrid") &&
            oisModes.contains(CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON)
        val wantEis = activeHighSpeedRange == null &&
            (stabilization == "electronic" || stabilization == "hybrid") &&
            eisModes.contains(CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE_ON)

        if (oisModes.isNotEmpty()) {
            builder.set(
                CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE,
                if (wantOis) CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON else CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_OFF
            )
        }
        if (eisModes.isNotEmpty()) {
            builder.set(
                CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE,
                if (wantEis) CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE_ON else CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE_OFF
            )
        }

        // --- Torch / Flash (never call CameraManager.turnOnTorchWithStrengthLevel while camera is open!) ---
        val hasFlash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) ?: false
        if (hasFlash && torchEnabled) {
            builder.set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_TORCH)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) {
                val maxStrength = chars.get(CameraCharacteristics.FLASH_INFO_STRENGTH_MAXIMUM_LEVEL) ?: 1
                if (maxStrength > 1) {
                    runCatching {
                        builder.set(CaptureRequest.FLASH_STRENGTH_LEVEL, torchStrength.coerceIn(1, maxStrength))
                    }
                }
            }
        } else {
            builder.set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_OFF)
        }
    }

    private fun updateRepeatingRequest() {
        val session = captureSession ?: return
        val handler = cameraHandler ?: return
        val builder = createFreshRequestBuilder() ?: return

        applyAllParametersToBuilder(builder)
        val cb = object : CameraCaptureSession.CaptureCallback() {
            override fun onCaptureCompleted(
                session: CameraCaptureSession,
                request: CaptureRequest,
                result: TotalCaptureResult
            ) {
                lastCaptureCallbackMs = System.currentTimeMillis()
                observeCaptureResultForOptics(result)
                maybePushTelemetry(result)
            }
        }
        runCatching {
            if (session is CameraConstrainedHighSpeedCaptureSession) {
                val burst = session.createHighSpeedRequestList(builder.build())
                session.setRepeatingBurst(burst, cb, handler)
            } else {
                session.setRepeatingRequest(builder.build(), cb, handler)
            }
        }.onFailure { err ->
            Log.e("PirateCamCam2", "updateRepeatingRequest failed", err)
            if (session is CameraConstrainedHighSpeedCaptureSession) {
                val failedGen = sessionGeneration
                postCamera("hs_repeating_fallback") {
                    if (failedGen == sessionGeneration && cameraDevice != null) {
                        Log.w("PirateCamFPS", "High-speed repeating burst failed; falling back to regular session")
                        createCaptureSession(forceRegular = true, fallbackAttempt = 1)
                    }
                }
            }
        }
    }

    private fun observeCaptureResultForOptics(result: TotalCaptureResult) {
        val chars = currentChars ?: return

        val resIso = result.get(CaptureResult.SENSOR_SENSITIVITY)
        val resExp = result.get(CaptureResult.SENSOR_EXPOSURE_TIME)

        // Seed live AE baseline immediately from frame #1 even if EV compensation was pre-applied
        if (!hasLiveAutoExposure && resIso != null && resIso > 0 && resExp != null && resExp > 0L) {
            lastAutoIso = resIso
            lastAutoExpNs = resExp
            evBaselineIso = resIso
            evBaselineExpNs = resExp
            hasLiveAutoExposure = true
        }

        // Track clean live Auto-AE exposure whenever hardware Auto AE is running freely
        if (exposureMode == "auto" && evCompensation == 0 && !aeLock
            && !evSensorFallbackActive && !aeLockSensorFallbackActive
        ) {
            if (resIso != null && resIso > 0 && resExp != null && resExp > 0L) {
                lastAutoIso = resIso
                lastAutoExpNs = resExp
                hasLiveAutoExposure = true
            }
        }

        // Capture neutral sensor color transform & RGGB gains during Auto AWB for FULL/LEVEL_3 manual K
        if (wbMode == "auto" && !awbLock && supportsManualWb(chars)) {
            result.get(CaptureResult.COLOR_CORRECTION_TRANSFORM)?.let { lastAutoColorTransform = it }
            result.get(CaptureResult.COLOR_CORRECTION_GAINS)?.let { gains ->
                if (gains.red > 0.25f && gains.greenEven > 0.25f && gains.blue > 0.25f) {
                    lastAutoColorGains = gains
                }
            }
        }

        // Detect OEM HALs that either ignore CONTROL_AE_EXPOSURE_COMPENSATION or echo it without
        // actually altering sensor exposure (ISO * exposureTime).
        if (exposureMode == "auto" && evCompensation != 0 && !aeLock
            && !evSensorFallbackActive && activeHighSpeedRange == null && supportsSensorManual(chars)
        ) {
            val repEv = result.get(CaptureResult.CONTROL_AE_EXPOSURE_COMPENSATION) ?: 0
            val metadataMatched = repEv == evCompensation || (repEv != 0 && (repEv > 0) == (evCompensation > 0))
            val evStep = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toFloat() ?: 0.333f
            val expMoved = if (metadataMatched && resIso != null && resExp != null &&
                hasLiveAutoExposure && kotlin.math.abs(evCompensation * evStep) >= 0.6f
            ) {
                val curProd = resIso.toDouble() * resExp.toDouble()
                val baseProd = evBaselineIso.toDouble() * evBaselineExpNs.toDouble()
                if (evCompensation > 0) curProd >= baseProd * 1.12 else curProd <= baseProd * 0.88
            } else {
                metadataMatched
            }
            if (expMoved) {
                evMismatchFrames = 0
            } else {
                evMismatchFrames += 1
                val threshold = if (metadataMatched) 14 else 6
                if (evMismatchFrames >= threshold) {
                    halIgnoresHardwareEv = true
                    evSensorFallbackActive = true
                    Log.i(
                        "PirateCamCam2",
                        "HAL ineffective EV=$evCompensation (reported $repEv); engaging sensor EV fallback from ISO=$evBaselineIso exp=${evBaselineExpNs / 1000}us"
                    )
                    updateRepeatingRequest()
                    return
                }
            }
        }

        // Detect OEM HALs that fail to lock exposure on CONTROL_AE_LOCK
        if (exposureMode == "auto" && aeLock && !aeLockSensorFallbackActive
            && activeHighSpeedRange == null && supportsSensorManual(chars)
        ) {
            val aeState = result.get(CaptureResult.CONTROL_AE_STATE) ?: CaptureResult.CONTROL_AE_STATE_INACTIVE
            if (aeState == CaptureResult.CONTROL_AE_STATE_LOCKED) {
                aeLockMismatchFrames = 0
            } else {
                aeLockMismatchFrames += 1
                if (aeLockMismatchFrames >= 8) {
                    aeLockIso = if (resIso != null && resIso > 0) resIso else lastAutoIso
                    aeLockExpNs = if (resExp != null && resExp > 0L) resExp else lastAutoExpNs
                    aeLockSensorFallbackActive = true
                    Log.i(
                        "PirateCamCam2",
                        "HAL AE Lock state=$aeState; engaging sensor AE lock at ISO=$aeLockIso exp=${aeLockExpNs / 1000}us"
                    )
                    updateRepeatingRequest()
                }
            }
        }
    }

    private fun maybePushTelemetry(result: TotalCaptureResult) {
        if (!activeVideoEnc && !activeVideoMjpeg) return
        val now = System.currentTimeMillis()
        if (lastTelemetryMs == 0L) {
            lastTelemetryMs = now
            lastFrameCount = if (activeVideoMjpeg) mjpegFrames.get() else encoder.encodedFrames.get()
            lastEncodedBytes = if (activeVideoMjpeg) mjpegBytes.get() else encoder.encodedBytes.get()
            return
        }
        if (now - lastTelemetryMs < 500L) return
        val elapsedSec = ((now - lastTelemetryMs).coerceAtLeast(1L)) / 1000.0
        lastTelemetryMs = now

        val curFrames = if (activeVideoMjpeg) mjpegFrames.get() else encoder.encodedFrames.get()
        val curBytes = if (activeVideoMjpeg) mjpegBytes.get() else encoder.encodedBytes.get()
        val actualFps = ((curFrames - lastFrameCount) / elapsedSec).toFloat()
        val measuredKbps = (((curBytes - lastEncodedBytes).coerceAtLeast(0L) * 8.0) / elapsedSec / 1000.0).toInt()
        lastFrameCount = curFrames
        lastEncodedBytes = curBytes

        val (batPct, charging, tempC) = readBatteryStats()
        val curIso = result.get(CaptureResult.SENSOR_SENSITIVITY) ?: manualIso
        val curExp = result.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: manualExposureNs
        val curFocus = result.get(CaptureResult.LENS_FOCUS_DISTANCE) ?: manualFocusDiopters
        val curZoom = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            result.get(CaptureResult.CONTROL_ZOOM_RATIO) ?: zoomRatio
        } else {
            zoomRatio
        }

        val tel = JSONObject().apply {
            put("actual_fps", actualFps.toDouble())
            put("bitrate_kbps", measuredKbps)
            put("dropped_frames", if (activeVideoMjpeg) 0L else encoder.droppedFrames.get())
            put("battery_percent", batPct)
            put("is_charging", charging)
            put("thermal_celsius", tempC.toDouble())
            put("current_iso", curIso)
            put("current_exposure_ns", curExp)
            put("current_focus_diopters", curFocus.toDouble())
            put("current_zoom", curZoom.toDouble())
            put("wifi_rssi_dbm", JSONObject.NULL)
        }
        RustNativeBridge.nativePushTelemetry(tel.toString())
    }

    /**
     * Handles real-time JSON `CameraCommand` dispatched from Desktop or HTTP viewer via Rust JNI.
     */
    fun handleCommandJson(cmdJson: String) {
        val obj = runCatching { JSONObject(cmdJson) }.getOrNull() ?: return
        val cmd = obj.optString("cmd")

        postCamera("cmd:$cmd") {
            when (cmd) {
                "cycle_camera" -> {
                    cycleNextCamera()
                }
                "switch_camera" -> {
                    cameraId = obj.optString("camera_id", cameraId)
                    physicalId = if (obj.isNull("physical_id")) null else obj.optString("physical_id")
                    if (cameraDevice != null) openActiveCamera() else publishCapabilities()
                }
                "set_stream_profile" -> {
                    val prevW = width
                    val prevH = height
                    val prevFps = fps
                    width = obj.optInt("width", width)
                    height = obj.optInt("height", height)
                    fps = obj.optInt("fps", fps).coerceIn(24, 120)
                    codecName = obj.optString("codec", codecName)
                    bitrateKbps = obj.optInt("bitrate_kbps", bitrateKbps)
                    preferVariableHighSpeedRange = false
                    highSpeedStallRecoveries = 0
                    val resChanged = width != prevW || height != prevH
                    val fpsRaised = fps > prevFps
                    if (cameraDevice != null) {
                        createCaptureSession(preferFpsMatch = fpsRaised && !resChanged)
                    } else {
                        publishCapabilities()
                    }
                }
                "set_bitrate" -> {
                    bitrateKbps = obj.optInt("bitrate_kbps", bitrateKbps).coerceIn(250, 50_000)
                    if (activeVideoMjpeg) {
                        updateRepeatingRequest()
                    } else {
                        val cfg = encoder.configuredBitrateKbps.coerceAtLeast(1)
                        val needReconfig = activeVideoEnc && cameraDevice != null && (
                            bitrateKbps < (cfg * 0.65f) ||
                            bitrateKbps > (cfg * 1.55f) ||
                            (bitrateKbps <= 2500 && cfg != bitrateKbps)
                        )
                        if (needReconfig) {
                            createCaptureSession()
                        } else {
                            encoder.updateBitrate(bitrateKbps)
                        }
                    }
                }
                "set_zoom" -> {
                    val req = obj.optDouble("ratio", zoomRatio.toDouble()).toFloat()
                    val chars = currentChars
                    zoomRatio = if (chars != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        val zr = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                        if (zr != null) req.coerceIn(zr.lower, zr.upper) else req.coerceAtLeast(0.5f)
                    } else {
                        val maxDig = chars?.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 10.0f
                        req.coerceIn(1.0f, maxDig)
                    }
                    updateRepeatingRequest()
                }
                "step_zoom" -> {
                    val delta = obj.optDouble("delta", 0.0).toFloat()
                    val chars = currentChars
                    val req = zoomRatio + delta
                    zoomRatio = if (chars != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        val zr = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                        if (zr != null) req.coerceIn(zr.lower, zr.upper) else req.coerceIn(0.5f, 10.0f)
                    } else {
                        val maxDig = chars?.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 10.0f
                        req.coerceIn(1.0f, maxDig)
                    }
                    updateRepeatingRequest()
                }
                "set_exposure_mode" -> {
                    val nextMode = obj.optString("mode", "auto")
                    val prevMode = exposureMode
                    exposureMode = nextMode
                    evMismatchFrames = 0
                    aeLockMismatchFrames = 0
                    aeLockSensorFallbackActive = false
                    if (nextMode == "manual") {
                        aeLock = false
                        evSensorFallbackActive = false
                        if (prevMode != "manual" && hasLiveAutoExposure) {
                            val chars = currentChars
                            val isoRange = chars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                            val expRange = chars?.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
                            manualIso = if (isoRange != null) lastAutoIso.coerceIn(isoRange.lower, isoRange.upper) else lastAutoIso
                            manualExposureNs = if (expRange != null) lastAutoExpNs.coerceIn(expRange.lower, expRange.upper) else lastAutoExpNs
                        }
                        if (activeHighSpeedRange != null && cameraDevice != null) {
                            createCaptureSession(forceRegular = true)
                            return@postCamera
                        }
                    } else {
                        if (evCompensation == 0) {
                            evSensorFallbackActive = false
                        } else if (halIgnoresHardwareEv) {
                            evBaselineIso = lastAutoIso
                            evBaselineExpNs = lastAutoExpNs
                            evSensorFallbackActive = true
                        }
                    }
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_manual_exposure" -> {
                    exposureMode = "manual"
                    aeLock = false
                    evSensorFallbackActive = false
                    aeLockSensorFallbackActive = false
                    val chars = currentChars
                    val isoRange = chars?.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                    val expRange = chars?.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
                    val reqIso = obj.optInt("iso", manualIso)
                    val reqExp = obj.optLong("exposure_time_ns", manualExposureNs)
                    manualIso = if (isoRange != null) reqIso.coerceIn(isoRange.lower, isoRange.upper) else reqIso.coerceAtLeast(50)
                    manualExposureNs = if (expRange != null) reqExp.coerceIn(expRange.lower, expRange.upper) else reqExp.coerceAtLeast(100_000L)
                    if (activeHighSpeedRange != null && cameraDevice != null) {
                        createCaptureSession(forceRegular = true)
                    } else {
                        updateRepeatingRequest()
                        schedulePublishCapabilities()
                    }
                }
                "set_exposure_compensation" -> {
                    val chars = currentChars
                    val evRange = chars?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
                    val reqEv = obj.optInt("ev_steps", 0)
                    val clampedEv = if (evRange != null) reqEv.coerceIn(evRange.lower, evRange.upper) else reqEv
                    val wasZero = evCompensation == 0
                    evCompensation = clampedEv
                    if (clampedEv == 0) {
                        evMismatchFrames = 0
                        evSensorFallbackActive = false
                    } else {
                        if (wasZero && hasLiveAutoExposure) {
                            evBaselineIso = lastAutoIso
                            evBaselineExpNs = lastAutoExpNs
                        }
                        if (halIgnoresHardwareEv && !aeLock) {
                            evSensorFallbackActive = true
                        } else {
                            evMismatchFrames = 0
                        }
                    }
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_ae_lock" -> {
                    val nextLock = obj.optBoolean("locked", false)
                    aeLock = nextLock
                    aeLockMismatchFrames = 0
                    if (nextLock) {
                        val chars = currentChars
                        if (evSensorFallbackActive && chars != null) {
                            val (curIso, curExp) = computeEvFallbackExposure(chars, evBaselineIso, evBaselineExpNs, evCompensation)
                            aeLockIso = curIso
                            aeLockExpNs = curExp
                            aeLockSensorFallbackActive = true
                        } else {
                            aeLockSensorFallbackActive = false
                        }
                    } else {
                        aeLockSensorFallbackActive = false
                    }
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_focus_mode" -> {
                    val prevMode = focusMode
                    val nextMode = obj.optString("mode", "continuous_video")
                    tapFocusRegion = null
                    focusMode = nextMode
                    when (nextMode) {
                        "auto" -> {
                            // AF-S MUST trigger a single-shot AF scan & lock; otherwise AF_MODE_AUTO stays idle!
                            triggerSingleShotAf()
                        }
                        "manual", "infinity" -> {
                            if (prevMode != "manual" && prevMode != "infinity") {
                                cancelAfLockOnce()
                            }
                            updateRepeatingRequest()
                        }
                        else -> {
                            // Returning to AF-C from AF-S/Manual/Infinity: cancel any prior AF lock so continuous tracking resumes
                            if (prevMode != "continuous_video") {
                                cancelAfLockOnce()
                            }
                            updateRepeatingRequest()
                        }
                    }
                    schedulePublishCapabilities()
                }
                "set_manual_focus" -> {
                    val prevMode = focusMode
                    val maxDiopters = currentChars?.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 10.0f
                    tapFocusRegion = null
                    focusMode = "manual"
                    val requested = obj.optDouble("diopters", 0.0).toFloat()
                    manualFocusDiopters = if (maxDiopters > 0.0f) {
                        requested.coerceIn(0.0f, maxDiopters)
                    } else {
                        0.0f
                    }
                    if (prevMode != "manual") {
                        cancelAfLockOnce()
                    }
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "tap_to_focus" -> {
                    val nx = obj.optDouble("norm_x", 0.5).toFloat().coerceIn(0f, 1f)
                    val ny = obj.optDouble("norm_y", 0.5).toFloat().coerceIn(0f, 1f)
                    triggerTapToFocus(nx, ny)
                    schedulePublishCapabilities()
                }
                "set_white_balance" -> {
                    wbMode = obj.optString("mode", "auto")
                    if (wbMode != "auto") {
                        awbLock = false
                    }
                    if (!obj.isNull("kelvin")) {
                        manualKelvin = obj.optInt("kelvin", manualKelvin).coerceIn(2500, 9000)
                    }
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_awb_lock" -> {
                    awbLock = obj.optBoolean("locked", false)
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_stabilization" -> {
                    stabilization = obj.optString("mode", "off")
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_torch" -> {
                    val hasFlash = currentChars?.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) ?: false
                    torchEnabled = hasFlash && obj.optBoolean("enabled", false)
                    torchStrength = obj.optInt("strength", 1).coerceAtLeast(1)
                    updateRepeatingRequest()
                    schedulePublishCapabilities()
                }
                "set_hdr" -> {
                    val nextHdr = obj.optBoolean("enabled", false)
                    if (nextHdr != hdrEnabled) {
                        hdrEnabled = nextHdr
                        if (cameraDevice != null && supportsHdr10(currentChars)) {
                            createCaptureSession()
                        } else {
                            schedulePublishCapabilities()
                        }
                    }
                }
                "set_audio_enabled" -> {
                    audioEnabled = obj.optBoolean("enabled", true)
                    onAudioToggle?.invoke(audioEnabled)
                    schedulePublishCapabilities()
                }
                "request_keyframe" -> {
                    encoder.requestKeyframe()
                }
            }
        }
    }

    private fun submitOneShotCapture(builder: CaptureRequest.Builder) {
        val session = captureSession ?: return
        val handler = cameraHandler ?: return
        runCatching {
            if (session is CameraConstrainedHighSpeedCaptureSession) {
                val burst = session.createHighSpeedRequestList(builder.build())
                session.captureBurst(burst, null, handler)
            } else {
                session.capture(builder.build(), null, handler)
            }
        }.onFailure {
            Log.e("PirateCamCam2", "submitOneShotCapture failed", it)
        }
    }

    private fun cancelAfLockOnce() {
        val chars = currentChars ?: return
        val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
        if (!afModes.contains(CaptureRequest.CONTROL_AF_MODE_AUTO)
            && !afModes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
        ) {
            return
        }
        val builder = createFreshRequestBuilder() ?: return
        applyAllParametersToBuilder(builder)
        builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_CANCEL)
        submitOneShotCapture(builder)
    }

    private fun triggerSingleShotAf() {
        val chars = currentChars ?: return
        val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
        val minFocus = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0.0f
        if (minFocus <= 0.0f || !afModes.contains(CaptureRequest.CONTROL_AF_MODE_AUTO)) {
            updateRepeatingRequest()
            return
        }

        // 1. Cancel any previous AF lock
        val cancelBuilder = createFreshRequestBuilder() ?: return
        applyAllParametersToBuilder(cancelBuilder)
        cancelBuilder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_AUTO)
        cancelBuilder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_CANCEL)
        submitOneShotCapture(cancelBuilder)

        // 2. Trigger fresh AF scan & lock
        val startBuilder = createFreshRequestBuilder() ?: return
        applyAllParametersToBuilder(startBuilder)
        startBuilder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_AUTO)
        startBuilder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_START)
        submitOneShotCapture(startBuilder)

        // 3. Resume repeating request with AF_MODE_AUTO + IDLE to hold locked focus
        updateRepeatingRequest()
    }

    private fun triggerTapToFocus(normX: Float, normY: Float) {
        val chars = currentChars ?: return
        val active = chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE) ?: return
        val minFocus = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0.0f
        val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
        if (minFocus <= 0.0f || !afModes.contains(CaptureRequest.CONTROL_AF_MODE_AUTO)) {
            return
        }

        focusMode = "auto"

        // Account for digital zoom ratio so tapping the zoomed preview targets the exact visible subject
        val z = zoomRatio.coerceAtLeast(1.0f)
        val visW = active.width() / z
        val visH = active.height() / z
        val visLeft = (active.width() - visW) * 0.5f
        val visTop = (active.height() - visH) * 0.5f
        val cx = (visLeft + normX * visW).roundToInt()
        val cy = (visTop + normY * visH).roundToInt()
        val half = (minOf(visW, visH) * 0.12f).roundToInt().coerceAtLeast(60)
        val rect = Rect(
            (cx - half).coerceAtLeast(0),
            (cy - half).coerceAtLeast(0),
            (cx + half).coerceAtMost(active.width()),
            (cy + half).coerceAtMost(active.height())
        )
        tapFocusRegion = MeteringRectangle(rect, MeteringRectangle.METERING_WEIGHT_MAX - 1)
        triggerSingleShotAf()
    }

    private fun kelvinToRggbGains(kelvin: Int): RggbChannelVector {
        fun blackbodyNorm(k: Int): Triple<Double, Double, Double> {
            val t = k.coerceIn(2000, 10000) / 100.0
            val r = if (t <= 66.0) 255.0 else (329.698727446 * (t - 60.0).pow(-0.1332047592)).coerceIn(1.0, 255.0)
            val g = if (t <= 66.0) {
                (99.4708025861 * ln(t) - 161.1195681661).coerceIn(1.0, 255.0)
            } else {
                (288.1221695283 * (t - 60.0).pow(-0.0755148492)).coerceIn(1.0, 255.0)
            }
            val b = when {
                t >= 66.0 -> 255.0
                t <= 19.0 -> 1.0
                else -> (138.5177312231 * ln(t - 10.0) - 305.0447927307).coerceIn(1.0, 255.0)
            }
            return Triple(r / g, 1.0, b / g)
        }

        val (r55, _, b55) = blackbodyNorm(5500)
        val (rk, _, bk) = blackbodyNorm(kelvin.coerceIn(2500, 9000))
        // Lower Kelvin (2500K tungsten) => lower R gain, higher B gain (cooler image).
        // Higher Kelvin (9000K shade)   => higher R gain, lower B gain (warmer image).
        val rMul = (r55 / rk).coerceIn(0.45, 2.2).toFloat()
        val bMul = (b55 / bk).coerceIn(0.45, 2.6).toFloat()

        val base = lastAutoColorGains
        val baseR = base?.red ?: 1.65f
        val baseGe = base?.greenEven ?: 1.0f
        val baseGo = base?.greenOdd ?: 1.0f
        val baseB = base?.blue ?: 1.50f

        val rGain = (baseR * rMul).coerceIn(0.5f, 4.0f)
        val geGain = baseGe.coerceIn(0.8f, 1.4f)
        val goGain = baseGo.coerceIn(0.8f, 1.4f)
        val bGain = (baseB * bMul).coerceIn(0.5f, 4.0f)
        return RggbChannelVector(rGain, geGain, goGain, bGain)
    }

    companion object {
        private val IDENTITY_COLOR_TRANSFORM = ColorSpaceTransform(
            arrayOf(
                Rational(1, 1), Rational(0, 1), Rational(0, 1),
                Rational(0, 1), Rational(1, 1), Rational(0, 1),
                Rational(0, 1), Rational(0, 1), Rational(1, 1)
            )
        )
    }

    private fun readBatteryStats(): Triple<Int, Boolean, Float> {
        val intent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, 100) ?: 100
        val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, 100) ?: 100
        val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val tempTenths = intent?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 330) ?: 330
        val pct = ((level * 100) / scale.coerceAtLeast(1)).coerceIn(0, 100)
        val charging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
            status == BatteryManager.BATTERY_STATUS_FULL
        return Triple(pct, charging, tempTenths / 10.0f)
    }

    private fun buildActiveStateJson(): JSONObject = JSONObject().apply {
        put("camera_id", cameraId)
        put("physical_id", physicalId ?: JSONObject.NULL)
        put("width", width)
        put("height", height)
        put("fps", fps)
        put("codec", codecName)
        put("bitrate_kbps", bitrateKbps)
        put("keyframe_interval_sec", 1)
        put("zoom_ratio", zoomRatio.toDouble())
        put("exposure_mode", exposureMode)
        put("ev_compensation", evCompensation)
        put("manual_iso", manualIso)
        put("manual_exposure_ns", manualExposureNs)
        put("ae_lock", aeLock)
        put("focus_mode", focusMode)
        put("manual_focus_diopters", manualFocusDiopters.toDouble())
        put("white_balance_mode", wbMode)
        put("manual_kelvin", manualKelvin)
        put("awb_lock", awbLock)
        put("stabilization", stabilization)
        put("torch_enabled", torchEnabled)
        put("torch_strength", torchStrength)
        put("hdr_enabled", hdrEnabled)
        put("rotation_deg", 0)
        put("mirror_horizontal", false)
        put("mirror_vertical", false)
        put("audio_enabled", audioEnabled)
    }

    private fun packYuv420888ToNv21(image: android.media.Image, outNv21: ByteArray) {
        val w = image.width
        val h = image.height
        val yPlane = image.planes[0]
        val uPlane = image.planes[1]
        val vPlane = image.planes[2]
        val yBuf = yPlane.buffer
        val uBuf = uPlane.buffer
        val vBuf = vPlane.buffer
        val yRowStride = yPlane.rowStride
        val yPixStride = yPlane.pixelStride
        var dstPos = 0
        if (yPixStride == 1 && yRowStride == w) {
            yBuf.position(0)
            yBuf.get(outNv21, 0, w * h)
            dstPos = w * h
        } else {
            for (row in 0 until h) {
                val base = row * yRowStride
                if (yPixStride == 1) {
                    yBuf.position(base)
                    yBuf.get(outNv21, dstPos, w)
                    dstPos += w
                } else {
                    for (col in 0 until w) {
                        outNv21[dstPos++] = yBuf.get(base + col * yPixStride)
                    }
                }
            }
        }
        val uvH = h / 2
        val uvW = w / 2
        val uRowStride = uPlane.rowStride
        val vRowStride = vPlane.rowStride
        val uPixStride = uPlane.pixelStride
        val vPixStride = vPlane.pixelStride
        for (row in 0 until uvH) {
            val uBase = row * uRowStride
            val vBase = row * vRowStride
            for (col in 0 until uvW) {
                outNv21[dstPos++] = vBuf.get(vBase + col * vPixStride)
                outNv21[dstPos++] = uBuf.get(uBase + col * uPixStride)
            }
        }
    }

    private fun closeJpegReader() {
        runCatching { jpegReader?.close() }
        jpegReader = null
        activeVideoMjpeg = false
        activeHttpJpeg = false
        mjpegBusy.set(false)
    }

    private fun closeCameraOnly() {
        sessionGeneration += 1
        closeActiveSessionOnly()
        runCatching { cameraDevice?.close() }
        cameraDevice = null
        encoder.stop()
        activeVideoEnc = false
        closeJpegReader()
    }

    fun stop() {
        closeCameraOnly()
        mjpegThread?.quitSafely()
        mjpegThread = null
        mjpegHandler = null
        cameraThread?.quitSafely()
        cameraThread = null
        cameraHandler = null
    }

    /**
     * Ultra-lightweight headless EGL + SurfaceTexture drainer for `CONSTRAINED_HIGH_SPEED` sessions.
     * Supplies the exact-resolution `SurfaceTexture` preview target required by OEM Camera3 HALs
     * (Huawei Kirin, Qualcomm, Samsung) at 120fps and immediately recycles every buffer via
     * `updateTexImage()` with zero rendering overhead.
     */
    private class HighSpeedPreviewSink private constructor(
        private val glThread: HandlerThread,
        private val glHandler: Handler,
        private val eglDisplay: EGLDisplay,
        private val eglContext: EGLContext,
        private val eglSurface: EGLSurface,
        private val texId: Int,
        private val surfaceTexture: SurfaceTexture,
        val surface: Surface
    ) {
        @Volatile
        private var released = false

        fun release() {
            if (released) return
            released = true
            runCatching { surfaceTexture.setOnFrameAvailableListener(null) }
            runCatching { surface.release() }
            glHandler.post {
                runCatching { surfaceTexture.release() }
                runCatching { GLES20.glDeleteTextures(1, intArrayOf(texId), 0) }
                runCatching {
                    EGL14.eglMakeCurrent(
                        eglDisplay,
                        EGL14.EGL_NO_SURFACE,
                        EGL14.EGL_NO_SURFACE,
                        EGL14.EGL_NO_CONTEXT
                    )
                }
                runCatching { EGL14.eglDestroySurface(eglDisplay, eglSurface) }
                runCatching { EGL14.eglDestroyContext(eglDisplay, eglContext) }
                runCatching { EGL14.eglTerminate(eglDisplay) }
                glThread.quitSafely()
            }
        }

        companion object {
            fun create(width: Int, height: Int): HighSpeedPreviewSink {
                val thread = HandlerThread("FreeCamHsPreviewSink").apply {
                    setUncaughtExceptionHandler { _, e ->
                        Log.w("PirateCamFPS", "HighSpeedPreviewSink uncaught: ${e.message}")
                    }
                    start()
                }
                val handler = Handler(thread.looper)
                val latch = java.util.concurrent.CountDownLatch(1)
                var sinkOut: HighSpeedPreviewSink? = null
                var errOut: Throwable? = null

                handler.post {
                    try {
                        val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
                        val version = IntArray(2)
                        check(EGL14.eglInitialize(display, version, 0, version, 1)) { "eglInitialize failed" }
                        val cfgAttribs = intArrayOf(
                            EGL14.EGL_RED_SIZE, 8,
                            EGL14.EGL_GREEN_SIZE, 8,
                            EGL14.EGL_BLUE_SIZE, 8,
                            EGL14.EGL_ALPHA_SIZE, 8,
                            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                            EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT,
                            EGL14.EGL_NONE
                        )
                        val configs = arrayOfNulls<EGLConfig>(1)
                        val numCfg = IntArray(1)
                        check(EGL14.eglChooseConfig(display, cfgAttribs, 0, configs, 0, 1, numCfg, 0) && numCfg[0] > 0) {
                            "eglChooseConfig failed"
                        }
                        val ctxAttribs = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE)
                        val context = EGL14.eglCreateContext(display, configs[0], EGL14.EGL_NO_CONTEXT, ctxAttribs, 0)
                        val pbAttribs = intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE)
                        val eglSurf = EGL14.eglCreatePbufferSurface(display, configs[0], pbAttribs, 0)
                        check(EGL14.eglMakeCurrent(display, eglSurf, eglSurf, context)) { "eglMakeCurrent failed" }

                        val tex = IntArray(1)
                        GLES20.glGenTextures(1, tex, 0)
                        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, tex[0])
                        val st = SurfaceTexture(tex[0])
                        st.setDefaultBufferSize(width, height)
                        val outSurf = Surface(st)
                        val sink = HighSpeedPreviewSink(thread, handler, display, context, eglSurf, tex[0], st, outSurf)
                        st.setOnFrameAvailableListener({ texture ->
                            if (!sink.released) {
                                runCatching { texture.updateTexImage() }
                            }
                        }, handler)
                        sinkOut = sink
                    } catch (t: Throwable) {
                        errOut = t
                        thread.quitSafely()
                    } finally {
                        latch.countDown()
                    }
                }
                latch.await(2000L, java.util.concurrent.TimeUnit.MILLISECONDS)
                errOut?.let { throw it }
                return sinkOut ?: throw IllegalStateException("HighSpeedPreviewSink init timed out")
            }
        }
    }
}
