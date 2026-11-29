package com.freecamhd.android.camera

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Surface
import com.freecamhd.android.bridge.RustNativeBridge
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Zero-copy GPU Surface hardware encoder (`video/avc` H.264 / `video/hevc` H.265).
 * Feeds encoded Annex-B NAL units straight into Rust (`libfreecam_android.so`) via DirectByteBuffer.
 */
class HardwareVideoEncoder {
    private val codecLock = Any()
    private var codec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var callbackThread: HandlerThread? = null
    private var codecId: Int = 0 // 0 = H.264, 1 = H.265
    private val running = AtomicBoolean(false)
    private var lastDropKeyframeReqMs: Long = 0L

    // Reusable DirectByteBuffer for zero-copy JNI handoff
    private var directScratch: ByteBuffer = ByteBuffer.allocateDirect(2 * 1024 * 1024)

    @Volatile
    var configuredBitrateKbps: Int = 0
        private set

    var onAsyncError: ((String) -> Unit)? = null

    val encodedFrames = AtomicLong(0)
    val encodedBytes = AtomicLong(0)
    val droppedFrames = AtomicLong(0)

    private data class EncoderCapsInfo(
        val codecName: String,
        val videoCaps: MediaCodecInfo.VideoCapabilities?,
        val profileLevels: Array<MediaCodecInfo.CodecProfileLevel>
    )

    fun start(
        width: Int,
        height: Int,
        fps: Int,
        bitrateKbps: Int,
        useHevc: Boolean,
        captureFps: Int = fps
    ): Surface {
        stop()

        val mime = if (useHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        if (useHevc && !CameraCapabilityInspector.hasHardwareEncoder(mime)) {
            throw IllegalStateException("Hardware HEVC encoder unavailable on this device")
        }
        codecId = if (useHevc) 1 else 0

        val capsInfo = inspectPreferredEncoder(mime)
        val hwEncoderName = CameraCapabilityInspector.findBestHardwareEncoderName(mime, width, height)
            ?: capsInfo?.codecName
        val clampedBitrateBps = clampBitrateBps(capsInfo?.videoCaps, bitrateKbps)
        configuredBitrateKbps = (clampedBitrateBps / 1000).coerceAtLeast(250)
        encodedFrames.set(0)
        encodedBytes.set(0)
        droppedFrames.set(0)
        lastDropKeyframeReqMs = 0L

        val thread = HandlerThread("FreeCamEncoder").apply {
            setUncaughtExceptionHandler { _, e ->
                Log.e("PirateCamEnc", "Uncaught exception on FreeCamEncoder thread", e)
            }
            start()
        }
        callbackThread = thread
        val cbHandler = Handler(thread.looper)

        // Multi-tier fresh MediaCodec creation & configuration:
        // - OEM encoders like OMX.hisi (Huawei/Honor) reject ConstrainedBaseline (65536),
        //   KEY_VIDEO_QP_*, and KEY_LOW_LATENCY/KEY_LATENCY with EINVAL (-22), while fully
        //   supporting KEY_MAX_B_FRAMES=0 + KEY_PREPEND_HEADER_TO_SYNC_FRAMES=1 + KEY_OPERATING_RATE!
        // - Creating a fresh codec per tier avoids Android's MediaCodec error-state IllegalStateException.
        data class ConfigTier(
            val label: String,
            val forceProfileLevel: Boolean,
            val forceCbr: Boolean,
            val includeQpRange: Boolean,
            val includeMaxBFramesZero: Boolean,
            val includePrependHeader: Boolean,
            val includeLowLatencyKeys: Boolean,
            val includeOperatingRate: Boolean
        )

        val tiers = listOf(
            ConfigTier("T1-Prof-CBR-QP-LL", !useHevc, true, true, true, true, true, true),
            ConfigTier("T2-Default-VBR-LL", false, false, false, true, true, true, true),
            ConfigTier("T3-ZeroB-OpRate", false, false, false, true, false, false, true),
            ConfigTier("T4-OpRate-Only", false, false, false, false, false, false, true),
            ConfigTier("T5-Minimal-Universal", false, false, false, false, false, false, false)
        )

        var lastError: Throwable? = null
        for (tier in tiers) {
            var candidate: MediaCodec? = null
            var candidateSurface: Surface? = null
            try {
                val mc = if (!hwEncoderName.isNullOrEmpty()) {
                    runCatching { MediaCodec.createByCodecName(hwEncoderName) }
                        .getOrElse { MediaCodec.createEncoderByType(mime) }
                } else {
                    MediaCodec.createEncoderByType(mime)
                }
                candidate = mc
                mc.setCallback(createCallback(), cbHandler)

                val fmt = buildFormat(
                    mime = mime,
                    width = width,
                    height = height,
                    fps = fps,
                    bitrateBps = clampedBitrateBps,
                    useHevc = useHevc,
                    captureFps = captureFps,
                    capsInfo = capsInfo,
                    forceProfileLevel = tier.forceProfileLevel,
                    forceCbr = tier.forceCbr,
                    includeQpRange = tier.includeQpRange,
                    includeMaxBFramesZero = tier.includeMaxBFramesZero,
                    includePrependHeader = tier.includePrependHeader,
                    includeLowLatencyKeys = tier.includeLowLatencyKeys,
                    includeOperatingRate = tier.includeOperatingRate
                )
                mc.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                val surface = mc.createInputSurface()
                candidateSurface = surface
                synchronized(codecLock) {
                    codec = mc
                    inputSurface = surface
                    running.set(true)
                    mc.start()
                }
                Log.w(
                    "PirateCamEnc",
                    "Encoder started (${tier.label} on ${hwEncoderName ?: capsInfo?.codecName ?: "default"}): ${width}x${height}@${fps}fps (cap=${captureFps}) ${configuredBitrateKbps}kbps mime=$mime"
                )
                return surface
            } catch (t: Throwable) {
                lastError = t
                synchronized(codecLock) {
                    running.set(false)
                    if (codec === candidate) codec = null
                    if (inputSurface === candidateSurface) inputSurface = null
                }
                Log.w(
                    "PirateCamEnc",
                    "Encoder tier ${tier.label} failed for ${width}x${height}@${fps}fps: ${t.javaClass.simpleName}: ${t.message}"
                )
                runCatching { candidateSurface?.release() }
                runCatching { candidate?.release() }
            }
        }

        callbackThread?.quitSafely()
        callbackThread = null
        throw (lastError ?: IllegalStateException("All MediaCodec encoder tiers failed for ${width}x${height}@${fps}fps"))
    }

    private fun createCallback(): MediaCodec.Callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
            // Unused when feeding via GPU Input Surface
        }

        override fun onOutputBufferAvailable(
            mc: MediaCodec,
            index: Int,
            info: MediaCodec.BufferInfo
        ) {
            synchronized(codecLock) {
                if (!running.get() || codec !== mc) {
                    runCatching { mc.releaseOutputBuffer(index, false) }
                    return
                }
                try {
                    val outBuf = mc.getOutputBuffer(index)
                    if (outBuf != null && info.size > 0) {
                        val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                        val isKey = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                        val pushBuf = if (outBuf.isDirect && info.offset == 0) {
                            outBuf
                        } else {
                            if (directScratch.capacity() < info.size) {
                                directScratch = ByteBuffer.allocateDirect(info.size + 65536)
                            }
                            directScratch.clear()
                            outBuf.position(info.offset)
                            outBuf.limit(info.offset + info.size)
                            directScratch.put(outBuf)
                            directScratch.flip()
                            directScratch
                        }

                        val accepted = RustNativeBridge.nativePushVideoFrame(
                            pushBuf,
                            info.size,
                            info.presentationTimeUs,
                            isKey,
                            isConfig,
                            codecId
                        )
                        if (accepted) {
                            if (!isConfig) {
                                encodedFrames.incrementAndGet()
                            }
                            encodedBytes.addAndGet(info.size.toLong())
                        } else if (!isConfig) {
                            droppedFrames.incrementAndGet()
                            val now = System.currentTimeMillis()
                            if (now - lastDropKeyframeReqMs >= 500L) {
                                lastDropKeyframeReqMs = now
                                requestKeyframe()
                            }
                        }
                    }
                } catch (t: Throwable) {
                    Log.w("PirateCamEnc", "onOutputBufferAvailable caught: ${t.javaClass.simpleName}: ${t.message}")
                } finally {
                    runCatching { mc.releaseOutputBuffer(index, false) }
                }
            }
        }

        override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
            Log.e("PirateCamEnc", "MediaCodec async error: ${e.diagnosticInfo}", e)
            if (running.compareAndSet(true, false)) {
                onAsyncError?.invoke(e.diagnosticInfo ?: e.message ?: "MediaCodec error")
            }
        }

        override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {}
    }

    private fun inspectPreferredEncoder(mime: String): EncoderCapsInfo? {
        return runCatching {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            val encoders = list.codecInfos.filter { info ->
                info.isEncoder && info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
            }
            val preferred = encoders.firstOrNull { info ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    !info.isSoftwareOnly
                } else {
                    !info.name.startsWith("OMX.google.", ignoreCase = true) &&
                        !info.name.startsWith("c2.android.", ignoreCase = true)
                }
            } ?: encoders.firstOrNull() ?: return null
            val matchedType = preferred.supportedTypes.firstOrNull { it.equals(mime, ignoreCase = true) }
                ?: return null
            val caps = preferred.getCapabilitiesForType(matchedType)
            EncoderCapsInfo(
                codecName = preferred.name,
                videoCaps = caps.videoCapabilities,
                profileLevels = caps.profileLevels ?: emptyArray()
            )
        }.getOrNull()
    }

    private fun clampBitrateBps(videoCaps: MediaCodecInfo.VideoCapabilities?, bitrateKbps: Int): Int {
        val reqBps = (bitrateKbps.coerceIn(250, 60_000).toLong()) * 1000L
        val range = videoCaps?.bitrateRange
        return if (range != null) {
            reqBps.coerceIn(
                range.lower.toLong().coerceAtLeast(250_000L),
                range.upper.toLong().coerceAtMost(60_000_000L)
            ).toInt()
        } else {
            reqBps.coerceIn(250_000L, 50_000_000L).toInt()
        }
    }

    private fun selectSupportedAvcProfileLevel(
        capsInfo: EncoderCapsInfo?,
        width: Int,
        height: Int,
        fps: Int
    ): Pair<Int, Int>? {
        val pls = capsInfo?.profileLevels ?: return null
        if (pls.isEmpty()) return null

        val is4k = width >= 3840 || height >= 2160
        val desiredLevel = when {
            is4k && fps >= 50 -> MediaCodecInfo.CodecProfileLevel.AVCLevel52
            is4k || (fps >= 100 && width >= 1920) || (fps >= 50 && width >= 2560) ->
                MediaCodecInfo.CodecProfileLevel.AVCLevel51
            fps >= 50 -> MediaCodecInfo.CodecProfileLevel.AVCLevel42
            else -> MediaCodecInfo.CodecProfileLevel.AVCLevel41
        }

        // Prefer ConstrainedBaseline -> Baseline -> High (only if actually advertised with >= desiredLevel!)
        val preferredProfiles = mutableListOf<Int>()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            preferredProfiles.add(MediaCodecInfo.CodecProfileLevel.AVCProfileConstrainedBaseline)
        }
        preferredProfiles.add(MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
        preferredProfiles.add(MediaCodecInfo.CodecProfileLevel.AVCProfileMain)
        preferredProfiles.add(MediaCodecInfo.CodecProfileLevel.AVCProfileHigh)

        for (prof in preferredProfiles) {
            val matching = pls.filter { it.profile == prof && it.level >= desiredLevel }
            if (matching.isNotEmpty()) {
                val bestLevel = matching.minOf { it.level }
                return prof to bestLevel
            }
        }
        return null
    }

    private fun buildFormat(
        mime: String,
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        useHevc: Boolean,
        captureFps: Int,
        capsInfo: EncoderCapsInfo?,
        forceProfileLevel: Boolean,
        forceCbr: Boolean,
        includeQpRange: Boolean,
        includeMaxBFramesZero: Boolean,
        includePrependHeader: Boolean,
        includeLowLatencyKeys: Boolean,
        includeOperatingRate: Boolean
    ): MediaFormat {
        return MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrateBps)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
            setInteger(MediaFormat.KEY_PRIORITY, 0) // Realtime priority

            if (forceCbr) {
                setInteger(
                    MediaFormat.KEY_BITRATE_MODE,
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                )
            }
            if (includeQpRange && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setInteger(MediaFormat.KEY_VIDEO_QP_MIN, 10)
                setInteger(MediaFormat.KEY_VIDEO_QP_MAX, 51)
                setInteger(MediaFormat.KEY_VIDEO_QP_I_MIN, 10)
                setInteger(MediaFormat.KEY_VIDEO_QP_I_MAX, 51)
                setInteger(MediaFormat.KEY_VIDEO_QP_P_MIN, 10)
                setInteger(MediaFormat.KEY_VIDEO_QP_P_MAX, 51)
                setInteger(MediaFormat.KEY_VIDEO_QP_B_MIN, 10)
                setInteger(MediaFormat.KEY_VIDEO_QP_B_MAX, 51)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                if (includeMaxBFramesZero) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
                if (includePrependHeader) {
                    setInteger(MediaFormat.KEY_PREPEND_HEADER_TO_SYNC_FRAMES, 1)
                }
                if (includeMaxBFramesZero || includeOperatingRate) {
                    // Always enforce target output FPS even when Camera2 runs faster (e.g. 60->30fps)
                    setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER, fps.toFloat())
                    if (captureFps > fps) {
                        setFloat(MediaFormat.KEY_CAPTURE_RATE, captureFps.toFloat())
                    }
                }
            }
            if (includeLowLatencyKeys && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LATENCY, 1)
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            if (includeOperatingRate) {
                setFloat(MediaFormat.KEY_OPERATING_RATE, captureFps.coerceAtLeast(fps).toFloat())
            }

            if (forceProfileLevel && !useHevc) {
                selectSupportedAvcProfileLevel(capsInfo, width, height, fps)?.let { (prof, lvl) ->
                    setInteger(MediaFormat.KEY_PROFILE, prof)
                    setInteger(MediaFormat.KEY_LEVEL, lvl)
                }
            }
        }
    }

    fun updateBitrate(bitrateKbps: Int) {
        val mime = if (codecId == 1) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val safeBps = clampBitrateBps(inspectPreferredEncoder(mime)?.videoCaps, bitrateKbps)
        configuredBitrateKbps = (safeBps / 1000).coerceAtLeast(250)
        val params = Bundle().apply {
            putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, safeBps)
            putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
        }
        runCatching { codec?.setParameters(params) }
    }

    fun requestKeyframe() {
        val params = Bundle().apply {
            putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
        }
        runCatching { codec?.setParameters(params) }
    }

    fun stop() {
        running.set(false)
        val (oldCodec, oldSurf) = synchronized(codecLock) {
            val c = codec
            val s = inputSurface
            codec = null
            inputSurface = null
            c to s
        }
        runCatching { oldCodec?.stop() }
        runCatching { oldCodec?.release() }
        runCatching { oldSurf?.release() }
        val thread = callbackThread
        callbackThread = null
        thread?.quitSafely()
        runCatching { thread?.join(300) }
    }
}
