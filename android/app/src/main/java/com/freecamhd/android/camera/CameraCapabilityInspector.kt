package com.freecamhd.android.camera

import android.content.Context
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.roundToInt

/**
 * Exhaustively enumerates EVERY logical and physical Camera2 lens on the device
 * (Ultra-Wide, Wide, Telephoto, Macro, Front, External) plus sensor ISO, shutter speed,
 * focus diopters, OIS/EIS, HDR10, torch levels, and 4K/60/120fps profiles.
 */
object CameraCapabilityInspector {

    data class ScannedProfile(
        val width: Int,
        val height: Int,
        val maxFps: Int,
        val highSpeed: Boolean
    )

    fun buildCapabilitiesJson(
        context: Context,
        activeState: JSONObject
    ): Pair<String, Int> {
        val manager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
        val camerasArray = JSONArray()

        for (logicalId in manager.cameraIdList) {
            val chars = runCatching { manager.getCameraCharacteristics(logicalId) }.getOrNull()
                ?: continue
            camerasArray.put(inspectSingleCamera(logicalId, null, chars))

            // Expose all underlying physical cameras on multi-camera systems (API 28+)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val physicalIds = chars.physicalCameraIds
                if (physicalIds.size > 1) {
                    for (physId in physicalIds) {
                        val physChars = runCatching {
                            manager.getCameraCharacteristics(physId)
                        }.getOrNull() ?: continue
                        camerasArray.put(inspectSingleCamera(logicalId, physId, physChars))
                    }
                }
            }
        }

        val supportedCodecs = JSONArray().apply {
            if (hasHardwareEncoder(MediaFormat.MIMETYPE_VIDEO_AVC) || hasAnyEncoder(MediaFormat.MIMETYPE_VIDEO_AVC)) {
                put("h264")
            }
            if (hasHardwareEncoder(MediaFormat.MIMETYPE_VIDEO_HEVC)) {
                put("h265")
            }
            put("mjpeg")
        }
        Log.i("PirateCamScan", "HW supported codecs=$supportedCodecs")

        val root = JSONObject().apply {
            put("device_name", "${Build.MANUFACTURER} ${Build.MODEL}")
            put("manufacturer", Build.MANUFACTURER)
            put("model", Build.MODEL)
            put("android_sdk", Build.VERSION.SDK_INT)
            put("app_version", "1.0.0")
            put("supported_codecs", supportedCodecs)
            put("supports_audio", true)
            put("audio_sample_rate", 48000)
            put("audio_channels", 1)
            put("cameras", camerasArray)
            put("active_state", activeState)
        }
        return root.toString() to camerasArray.length()
    }

    private fun inspectSingleCamera(
        logicalId: String,
        physicalId: String?,
        chars: CameraCharacteristics
    ): JSONObject {
        val facingInt = chars.get(CameraCharacteristics.LENS_FACING)
            ?: CameraCharacteristics.LENS_FACING_BACK
        val facing = when (facingInt) {
            CameraCharacteristics.LENS_FACING_FRONT -> "front"
            CameraCharacteristics.LENS_FACING_EXTERNAL -> "external"
            else -> "back"
        }

        val focalLengths = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
        val focalMm = focalLengths?.firstOrNull() ?: 4.5f
        val apertures = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_APERTURES)
        val aperture = apertures?.firstOrNull() ?: 2.0f
        val sensorOrientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90

        val (minZoom, maxZoom) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val zr = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
            (zr?.lower ?: 1.0f) to (zr?.upper ?: 4.0f)
        } else {
            val maxDig = chars.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 4.0f
            1.0f to maxDig
        }

        val caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
        val aeModes = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_MODES) ?: IntArray(0)

        val isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val isoMin = isoRange?.lower ?: 100
        val isoMax = isoRange?.upper ?: 3200

        val expRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        val expMinNs = expRange?.lower ?: 125_000L
        val expMaxNs = expRange?.upper ?: 500_000_000L

        val supportsManual =
            caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR) ||
                (aeModes.contains(CameraMetadata.CONTROL_AE_MODE_OFF) && isoRange != null && expRange != null)
        val supportsManualWb =
            caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_POST_PROCESSING)
        val supportsAeLock = chars.get(CameraCharacteristics.CONTROL_AE_LOCK_AVAILABLE) ?: true
        val supportsAwbLock = chars.get(CameraCharacteristics.CONTROL_AWB_LOCK_AVAILABLE) ?: true

        val evRange = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        val evStep = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toFloat() ?: 0.333f

        val minFocusDiopters =
            chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0.0f

        val hasFlash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) ?: false
        val maxTorchStrength = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && hasFlash) {
            chars.get(CameraCharacteristics.FLASH_INFO_STRENGTH_MAXIMUM_LEVEL) ?: 1
        } else if (hasFlash) {
            1
        } else {
            0
        }

        val oisModes = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
            ?: IntArray(0)
        val supportsOis = oisModes.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON)

        val eisModes = chars.get(CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES)
            ?: IntArray(0)
        val supportsEis = eisModes.contains(CameraMetadata.CONTROL_VIDEO_STABILIZATION_MODE_ON)

        val supportsHdr10 = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_DYNAMIC_RANGE_TEN_BIT)
        } else {
            false
        }

        val profilesArray = JSONArray()
        val scanned = scanSupportedProfiles(
            chars = chars,
            mime = null,
            camTag = physicalId?.let { "$logicalId/$it" } ?: logicalId
        )
        for (prof in scanned) {
            profilesArray.put(JSONObject().apply {
                put("width", prof.width)
                put("height", prof.height)
                put("max_fps", prof.maxFps)
                put("high_speed", prof.highSpeed)
            })
        }

        val roleTag = when {
            facing == "front" -> "Front"
            physicalId != null && focalMm < 2.6f -> "Back Ultra-Wide"
            physicalId != null && focalMm > 6.5f -> "Back Telephoto"
            physicalId != null -> "Back Physical #$physicalId"
            else -> "Back Logical #$logicalId"
        }
        val label = "$roleTag (${"%.1f".format(focalMm)}mm f/${"%.1f".format(aperture)})"

        return JSONObject().apply {
            put("camera_id", logicalId)
            put("physical_id", physicalId ?: JSONObject.NULL)
            put("label", label)
            put("facing", facing)
            put("focal_length_mm", focalMm.toDouble())
            put("aperture", aperture.toDouble())
            put("sensor_orientation_deg", sensorOrientation)
            put("min_zoom_ratio", minZoom.toDouble())
            put("max_zoom_ratio", maxZoom.toDouble())
            put("supports_manual_sensor", supportsManual)
            put("supports_manual_wb", supportsManualWb)
            put("supports_ae_lock", supportsAeLock)
            put("supports_awb_lock", supportsAwbLock)
            put("iso_min", isoMin)
            put("iso_max", isoMax)
            put("exposure_time_min_ns", expMinNs)
            put("exposure_time_max_ns", expMaxNs)
            put("ev_min", evRange?.lower ?: -12)
            put("ev_max", evRange?.upper ?: 12)
            put("ev_step", evStep.toDouble())
            put("min_focus_distance_diopters", minFocusDiopters.toDouble())
            put("has_flash", hasFlash)
            put("max_torch_strength", maxTorchStrength)
            put("supports_ois", supportsOis)
            put("supports_eis", supportsEis)
            put("supports_hdr10", supportsHdr10)
            put("supported_profiles", profilesArray)
        }
    }

    fun scanSupportedProfiles(
        chars: CameraCharacteristics,
        mime: String? = null,
        camTag: String = "active"
    ): List<ScannedProfile> {
        val results = mutableListOf<ScannedProfile>()
        val seen = HashSet<String>()
        val streamMap = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        val encoderCapsList: List<MediaCodecInfo.VideoCapabilities> = if (mime != null) {
            listOfNotNull(findBestEncoderVideoCaps(mime))
        } else {
            buildList {
                findBestEncoderVideoCaps(MediaFormat.MIMETYPE_VIDEO_AVC)?.let(::add)
                if (hasHardwareEncoder(MediaFormat.MIMETYPE_VIDEO_HEVC)) {
                    findBestEncoderVideoCaps(MediaFormat.MIMETYPE_VIDEO_HEVC)?.let(::add)
                }
            }
        }

        if (streamMap != null) {
            val videoSizes = streamMap.getOutputSizes(MediaCodec::class.java) ?: emptyArray()
            val hsSizes = runCatching { streamMap.highSpeedVideoSizes }.getOrDefault(emptyArray())
            val regularRanges = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                ?: emptyArray()
            val regularMaxRangeUpper = regularRanges.maxOfOrNull { it.upper } ?: 30

            val candidateSizes = listOf(
                3840 to 2160,
                2560 to 1440,
                1920 to 1080,
                1280 to 720,
                640 to 480
            )

            for ((tw, th) in candidateSizes) {
                val matched = videoSizes.firstOrNull { it.width == tw && it.height == th } ?: continue
                if (encoderCapsList.isNotEmpty()) {
                    val sizeOk = encoderCapsList.any { caps ->
                        runCatching { caps.isSizeSupported(tw, th) }.getOrElse { true }
                    }
                    if (!sizeOk) continue
                }

                val minDurNs = streamMap.getOutputMinFrameDuration(MediaCodec::class.java, matched)
                val regularMaxFps = if (minDurNs > 0) {
                    (1_000_000_000.0 / minDurNs.toDouble()).roundToInt().coerceIn(24, 120)
                } else {
                    30
                }
                val vendorMaxFps = queryVendorMaxVideoFps(chars, tw, th)
                val effectiveRegularMaxFps = maxOf(regularMaxFps, vendorMaxFps)
                val hsMatch = hsSizes.firstOrNull { it.width == tw && it.height == th }
                val hsMaxFps = if (hsMatch != null) {
                    runCatching {
                        streamMap.getHighSpeedVideoFpsRangesFor(hsMatch).maxOfOrNull { it.upper } ?: 0
                    }.getOrDefault(0)
                } else {
                    0
                }

                for (fps in listOf(120, 60, 30, 24)) {
                    val camSupports = when {
                        fps <= 24 -> regularMaxRangeUpper >= 24 && effectiveRegularMaxFps >= 24
                        fps <= 30 -> regularMaxRangeUpper >= 30 && effectiveRegularMaxFps >= 29
                        else -> (regularMaxRangeUpper >= fps && effectiveRegularMaxFps >= fps) || hsMaxFps >= fps
                    }
                    if (!camSupports) continue

                    val encSupports = encoderCapsList.isEmpty() || encoderCapsList.any { caps ->
                        runCatching {
                            caps.areSizeAndRateSupported(tw, th, fps.toDouble())
                        }.getOrElse { true }
                    }
                    if (!encSupports) continue

                    val key = "${tw}x${th}@$fps"
                    if (seen.add(key)) {
                        results.add(
                            ScannedProfile(
                                width = tw,
                                height = th,
                                maxFps = fps,
                                highSpeed = fps > 30 && hsMaxFps >= fps && regularMaxRangeUpper < fps
                            )
                        )
                    }
                }
            }
        }

        if (results.isEmpty()) {
            results.add(ScannedProfile(1280, 720, 30, false))
        }

        Log.i(
            "PirateCamScan",
            "cam=$camTag mime=$mime profiles=${results.joinToString { "${it.width}x${it.height}@${it.maxFps}" }}"
        )
        return results
    }

    private fun findBestEncoderVideoCaps(mime: String): MediaCodecInfo.VideoCapabilities? {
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
        return runCatching { preferred.getCapabilitiesForType(matchedType).videoCapabilities }.getOrNull()
    }

    fun hasHardwareEncoder(mime: String): Boolean {
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        return list.codecInfos.any { info ->
            if (!info.isEncoder) return@any false
            if (info.supportedTypes.none { it.equals(mime, ignoreCase = true) }) return@any false
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                !info.isSoftwareOnly
            } else {
                !info.name.startsWith("OMX.google.", ignoreCase = true) &&
                    !info.name.startsWith("c2.android.", ignoreCase = true)
            }
        }
    }

    fun findBestHardwareEncoderName(mime: String, width: Int, height: Int): String? {
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        val encoders = list.codecInfos.filter { info ->
            info.isEncoder &&
                info.supportedTypes.any { it.equals(mime, ignoreCase = true) } &&
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    !info.isSoftwareOnly
                } else {
                    !info.name.startsWith("OMX.google.", ignoreCase = true) &&
                        !info.name.startsWith("c2.android.", ignoreCase = true)
                }
        }
        return encoders.firstOrNull { info ->
            val t = info.supportedTypes.firstOrNull { it.equals(mime, ignoreCase = true) } ?: return@firstOrNull false
            runCatching {
                val caps = info.getCapabilitiesForType(t)
                caps.colorFormats.contains(MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface) &&
                    (caps.videoCapabilities?.isSizeSupported(width, height) ?: true)
            }.getOrDefault(false)
        }?.name ?: encoders.firstOrNull()?.name
    }

    private fun hasAnyEncoder(mime: String): Boolean {
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        return list.codecInfos.any { info ->
            info.isEncoder && info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
        }
    }

    fun queryVendorMaxVideoFps(chars: CameraCharacteristics, width: Int, height: Int): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return 0
        val arr = runCatching {
            chars.get(
                CameraCharacteristics.Key(
                    "com.huawei.device.capabilities.videoResolutionFpsSupported",
                    IntArray::class.java
                )
            )
        }.getOrNull() ?: return 0
        var best = 0
        var i = 0
        while (i + 2 < arr.size) {
            if (arr[i] == width && arr[i + 1] == height) {
                best = maxOf(best, arr[i + 2])
            }
            i += 3
        }
        return best
    }
}
