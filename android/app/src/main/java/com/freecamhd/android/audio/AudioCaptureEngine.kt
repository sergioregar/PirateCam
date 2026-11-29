package com.freecamhd.android.audio

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import com.freecamhd.android.bridge.RustNativeBridge
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Low-latency 48kHz PCM microphone capture streaming zero-copy DirectByteBuffers into Rust.
 */
class AudioCaptureEngine {
    private val running = AtomicBoolean(false)
    private var worker: Thread? = null
    private var recorder: AudioRecord? = null

    @SuppressLint("MissingPermission")
    fun start() {
        if (running.getAndSet(true)) return

        val sampleRate = 48_000
        val channelConfig = AudioFormat.CHANNEL_IN_MONO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val minBuf = AudioRecord.getMinBufferSize(sampleRate, channelConfig, encoding)
            .coerceAtLeast(3840)
        val chunkBytes = 1920 // 20ms @ 48kHz mono 16-bit

        val rec = AudioRecord(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
            sampleRate,
            channelConfig,
            encoding,
            minBuf * 2
        )
        if (rec.state != AudioRecord.STATE_INITIALIZED) {
            running.set(false)
            rec.release()
            return
        }
        recorder = rec
        rec.startRecording()

        worker = Thread({
            val directBuf = ByteBuffer.allocateDirect(chunkBytes)
            while (running.get()) {
                directBuf.clear()
                val read = rec.read(directBuf, chunkBytes)
                if (read > 0) {
                    val tsUs = System.nanoTime() / 1000L
                    RustNativeBridge.nativePushAudioFrame(directBuf, read, tsUs, false)
                }
            }
            runCatching { rec.stop() }
            runCatching { rec.release() }
        }, "FreeCamAudioCapture").apply { start() }
    }

    fun stop() {
        running.set(false)
        worker?.join(300)
        worker = null
        recorder = null
    }
}
