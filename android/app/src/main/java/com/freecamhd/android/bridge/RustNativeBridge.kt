package com.freecamhd.android.bridge

import java.nio.ByteBuffer

/**
 * Callback interface invoked directly by Rust (`libfreecam_android.so`) via JNI.
 */
interface NativeEventListener {
    fun onNativeStatusChanged(status: String, connected: Boolean)
    fun onNativeCameraCommand(commandJson: String)
    fun onNativeCameraDemandChanged(needVideo: Boolean, needHttpJpeg: Boolean)
}

/**
 * Zero-copy JNI bridge to `crates/freecam-android` (`libfreecam_android.so`).
 */
object RustNativeBridge {
    init {
        System.loadLibrary("freecam_android")
    }

    @JvmStatic
    external fun nativeInit(
        deviceName: String,
        model: String,
        lensCount: Int,
        callback: NativeEventListener
    )

    @JvmStatic
    external fun nativeUpdateCapabilities(capsJson: String)

    @JvmStatic
    external fun nativeStartServer(
        port: Int,
        passphrase: String,
        enableE2ee: Boolean,
        transportHint: String,
        wifiDirectSsid: String
    )

    @JvmStatic
    external fun nativeConnectToDesktopServer(
        pcAddr: String,
        passphrase: String,
        enableE2ee: Boolean
    )

    @JvmStatic
    external fun nativeConnectPublicRelay(
        relayAddr: String,
        roomCode: String,
        passphrase: String
    )

    @JvmStatic
    external fun nativeStop()

    /**
     * Codec IDs: 0 = H.264, 1 = H.265 HEVC, 2 = MJPEG, 3 = Raw RGBA.
     */
    @JvmStatic
    external fun nativePushVideoFrame(
        directBuffer: ByteBuffer,
        size: Int,
        timestampUs: Long,
        isKeyframe: Boolean,
        isCodecConfig: Boolean,
        codecId: Int
    ): Boolean

    @JvmStatic
    external fun nativePushHttpJpegFrame(
        directBuffer: ByteBuffer,
        size: Int
    )

    @JvmStatic
    external fun nativePushAudioFrame(
        directBuffer: ByteBuffer,
        size: Int,
        timestampUs: Long,
        stereo: Boolean
    ): Boolean

    @JvmStatic
    external fun nativePushTelemetry(telemetryJson: String)
}
