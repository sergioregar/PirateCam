package com.freecamhd.android.camera

import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLExt
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.FloatBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Zero-copy GPU Surface frame-rate pacer between Camera2 and MediaCodec.
 *
 * Camera2 renders directly into a `GL_TEXTURE_EXTERNAL_OES` backed [inputSurface].
 * Frames exceeding [targetFps] are consumed via `updateTexImage()` (preventing any Camera2
 * BufferQueue stall) and silently skipped BEFORE `eglSwapBuffers`, so MediaCodec only ever
 * encodes clean, evenly spaced frames at [targetFps] with intact H.264/HEVC GOPs.
 */
class GlFramePacerSurface(
    outputSurface: Surface,
    private val width: Int,
    private val height: Int,
    targetFps: Int
) {
    private val clampedFps = targetFps.coerceIn(1, 240)
    private val stepNs = 1_000_000_000L / clampedFps.toLong()
    private val tolNs = (stepNs / 6L).coerceAtMost(2_000_000L)

    private val released = AtomicBoolean(false)
    private val glThread = HandlerThread("PirateCamGlPacer").apply { start() }
    private val glHandler = Handler(glThread.looper)

    private var eglDisplay: EGLDisplay = EGL14.EGL_NO_DISPLAY
    private var eglContext: EGLContext = EGL14.EGL_NO_CONTEXT
    private var eglSurface: EGLSurface = EGL14.EGL_NO_SURFACE
    private var oesTexId: Int = 0
    private var programId: Int = 0
    private var uTexMatrixHandle: Int = -1
    private var aPositionHandle: Int = -1
    private var aTexCoordHandle: Int = -1
    private var surfaceTexture: SurfaceTexture? = null
    private var createdInputSurface: Surface? = null

    val inputSurface: Surface
    val inputFrames = AtomicLong(0)
    val emittedFrames = AtomicLong(0)

    private var gateInitialized = false
    private var lastTsNs = 0L
    private var nextDueNs = 0L
    private val stMatrix = FloatArray(16)

    private val quadVertices: FloatBuffer = ByteBuffer
        .allocateDirect(QUAD_COORDS.size * 4)
        .order(ByteOrder.nativeOrder())
        .asFloatBuffer()
        .apply {
            put(QUAD_COORDS)
            position(0)
        }

    init {
        var createdSurface: Surface? = null
        var initError: Throwable? = null
        val latch = CountDownLatch(1)

        glHandler.post {
            try {
                initEglAndGl(outputSurface)
                val st = SurfaceTexture(oesTexId).apply {
                    setDefaultBufferSize(width, height)
                }
                surfaceTexture = st
                val surf = Surface(st)
                createdInputSurface = surf
                createdSurface = surf
                st.setOnFrameAvailableListener({ tex ->
                    onCameraFrameAvailable(tex)
                }, glHandler)
            } catch (t: Throwable) {
                initError = t
                cleanupGlOnThread()
            } finally {
                latch.countDown()
            }
        }

        if (!latch.await(1500, TimeUnit.MILLISECONDS)) {
            release()
            throw IllegalStateException("Timed out initializing GlFramePacerSurface")
        }
        initError?.let {
            release()
            throw it
        }
        inputSurface = createdSurface
            ?: throw IllegalStateException("Failed to create GlFramePacerSurface input Surface")
    }

    private fun initEglAndGl(outputSurface: Surface) {
        eglDisplay = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        if (eglDisplay == EGL14.EGL_NO_DISPLAY) {
            throw IllegalStateException("eglGetDisplay failed")
        }
        val version = IntArray(2)
        if (!EGL14.eglInitialize(eglDisplay, version, 0, version, 1)) {
            throw IllegalStateException("eglInitialize failed")
        }

        val configAttribs = intArrayOf(
            EGL14.EGL_RED_SIZE, 8,
            EGL14.EGL_GREEN_SIZE, 8,
            EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_ALPHA_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGL_RECORDABLE_ANDROID, 1,
            EGL14.EGL_NONE
        )
        val configs = arrayOfNulls<EGLConfig>(1)
        val numConfigs = IntArray(1)
        if (!EGL14.eglChooseConfig(eglDisplay, configAttribs, 0, configs, 0, 1, numConfigs, 0)
            || numConfigs[0] <= 0 || configs[0] == null
        ) {
            throw IllegalStateException("eglChooseConfig failed")
        }

        val ctxAttribs = intArrayOf(
            EGL14.EGL_CONTEXT_CLIENT_VERSION, 2,
            EGL14.EGL_NONE
        )
        eglContext = EGL14.eglCreateContext(
            eglDisplay,
            configs[0],
            EGL14.EGL_NO_CONTEXT,
            ctxAttribs,
            0
        )
        if (eglContext == EGL14.EGL_NO_CONTEXT) {
            throw IllegalStateException("eglCreateContext failed")
        }

        val surfAttribs = intArrayOf(EGL14.EGL_NONE)
        eglSurface = EGL14.eglCreateWindowSurface(eglDisplay, configs[0], outputSurface, surfAttribs, 0)
        if (eglSurface == EGL14.EGL_NO_SURFACE) {
            throw IllegalStateException("eglCreateWindowSurface failed")
        }

        if (!EGL14.eglMakeCurrent(eglDisplay, eglSurface, eglSurface, eglContext)) {
            throw IllegalStateException("eglMakeCurrent failed")
        }

        val texIds = IntArray(1)
        GLES20.glGenTextures(1, texIds, 0)
        oesTexId = texIds[0]
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, oesTexId)
        GLES20.glTexParameteri(
            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
            GLES20.GL_TEXTURE_MIN_FILTER,
            GLES20.GL_LINEAR
        )
        GLES20.glTexParameteri(
            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
            GLES20.GL_TEXTURE_MAG_FILTER,
            GLES20.GL_LINEAR
        )
        GLES20.glTexParameteri(
            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
            GLES20.GL_TEXTURE_WRAP_S,
            GLES20.GL_CLAMP_TO_EDGE
        )
        GLES20.glTexParameteri(
            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
            GLES20.GL_TEXTURE_WRAP_T,
            GLES20.GL_CLAMP_TO_EDGE
        )

        val vs = compileShader(GLES20.GL_VERTEX_SHADER, VERTEX_SHADER)
        val fs = compileShader(GLES20.GL_FRAGMENT_SHADER, FRAGMENT_SHADER)
        programId = GLES20.glCreateProgram()
        GLES20.glAttachShader(programId, vs)
        GLES20.glAttachShader(programId, fs)
        GLES20.glLinkProgram(programId)
        GLES20.glDeleteShader(vs)
        GLES20.glDeleteShader(fs)

        val linkStatus = IntArray(1)
        GLES20.glGetProgramiv(programId, GLES20.GL_LINK_STATUS, linkStatus, 0)
        if (linkStatus[0] == 0) {
            val log = GLES20.glGetProgramInfoLog(programId)
            throw IllegalStateException("GL program link failed: $log")
        }

        aPositionHandle = GLES20.glGetAttribLocation(programId, "aPosition")
        aTexCoordHandle = GLES20.glGetAttribLocation(programId, "aTexCoord")
        uTexMatrixHandle = GLES20.glGetUniformLocation(programId, "uTexMatrix")
    }

    private fun compileShader(type: Int, src: String): Int {
        val shader = GLES20.glCreateShader(type)
        GLES20.glShaderSource(shader, src)
        GLES20.glCompileShader(shader)
        val compiled = IntArray(1)
        GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, compiled, 0)
        if (compiled[0] == 0) {
            val log = GLES20.glGetShaderInfoLog(shader)
            GLES20.glDeleteShader(shader)
            throw IllegalStateException("Shader compile failed: $log")
        }
        return shader
    }

    private fun shouldEmitNs(tsNs: Long): Boolean {
        if (!gateInitialized || tsNs < lastTsNs || (tsNs - lastTsNs) > 500_000_000L) {
            gateInitialized = true
            lastTsNs = tsNs
            nextDueNs = tsNs + stepNs
            return true
        }
        lastTsNs = tsNs
        if (tsNs + tolNs >= nextDueNs) {
            nextDueNs += stepNs
            if (nextDueNs < tsNs) {
                nextDueNs = tsNs + stepNs
            }
            return true
        }
        return false
    }

    private fun onCameraFrameAvailable(st: SurfaceTexture) {
        if (released.get()) return
        try {
            st.updateTexImage()
        } catch (_: Throwable) {
            return
        }
        inputFrames.incrementAndGet()

        val rawTs = st.timestamp
        val tsNs = if (rawTs > 0L) rawTs else System.nanoTime()
        if (!shouldEmitNs(tsNs)) {
            return
        }

        st.getTransformMatrix(stMatrix)
        GLES20.glViewport(0, 0, width, height)
        GLES20.glUseProgram(programId)

        GLES20.glActiveTexture(GLES20.GL_TEXTURE0)
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, oesTexId)

        quadVertices.position(0)
        GLES20.glVertexAttribPointer(aPositionHandle, 2, GLES20.GL_FLOAT, false, 16, quadVertices)
        GLES20.glEnableVertexAttribArray(aPositionHandle)

        quadVertices.position(2)
        GLES20.glVertexAttribPointer(aTexCoordHandle, 2, GLES20.GL_FLOAT, false, 16, quadVertices)
        GLES20.glEnableVertexAttribArray(aTexCoordHandle)

        GLES20.glUniformMatrix4fv(uTexMatrixHandle, 1, false, stMatrix, 0)
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)

        EGLExt.eglPresentationTimeANDROID(eglDisplay, eglSurface, tsNs)
        EGL14.eglSwapBuffers(eglDisplay, eglSurface)
        emittedFrames.incrementAndGet()
    }

    private fun cleanupGlOnThread() {
        runCatching { surfaceTexture?.setOnFrameAvailableListener(null) }
        runCatching { createdInputSurface?.release() }
        createdInputSurface = null
        runCatching { surfaceTexture?.release() }
        surfaceTexture = null

        if (programId != 0) {
            runCatching { GLES20.glDeleteProgram(programId) }
            programId = 0
        }
        if (oesTexId != 0) {
            runCatching { GLES20.glDeleteTextures(1, intArrayOf(oesTexId), 0) }
            oesTexId = 0
        }
        if (eglDisplay != EGL14.EGL_NO_DISPLAY) {
            runCatching {
                EGL14.eglMakeCurrent(
                    eglDisplay,
                    EGL14.EGL_NO_SURFACE,
                    EGL14.EGL_NO_SURFACE,
                    EGL14.EGL_NO_CONTEXT
                )
            }
            if (eglSurface != EGL14.EGL_NO_SURFACE) {
                runCatching { EGL14.eglDestroySurface(eglDisplay, eglSurface) }
                eglSurface = EGL14.EGL_NO_SURFACE
            }
            if (eglContext != EGL14.EGL_NO_CONTEXT) {
                runCatching { EGL14.eglDestroyContext(eglDisplay, eglContext) }
                eglContext = EGL14.EGL_NO_CONTEXT
            }
            runCatching { EGL14.eglTerminate(eglDisplay) }
            eglDisplay = EGL14.EGL_NO_DISPLAY
        }
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        val latch = CountDownLatch(1)
        val posted = glHandler.post {
            cleanupGlOnThread()
            latch.countDown()
        }
        if (posted) {
            runCatching { latch.await(300, TimeUnit.MILLISECONDS) }
        }
        runCatching { glThread.quitSafely() }
    }

    companion object {
        private const val EGL_RECORDABLE_ANDROID = 0x3142

        // Vertex positions (x, y) + texture coordinates (u, v)
        private val QUAD_COORDS = floatArrayOf(
            -1f, -1f, 0f, 0f,
             1f, -1f, 1f, 0f,
            -1f,  1f, 0f, 1f,
             1f,  1f, 1f, 1f
        )

        private const val VERTEX_SHADER = """
            attribute vec4 aPosition;
            attribute vec4 aTexCoord;
            uniform mat4 uTexMatrix;
            varying vec2 vTexCoord;
            void main() {
                gl_Position = aPosition;
                vTexCoord = (uTexMatrix * aTexCoord).xy;
            }
        """

        private const val FRAGMENT_SHADER = """
            #extension GL_OES_EGL_image_external : require
            precision mediump float;
            varying vec2 vTexCoord;
            uniform samplerExternalOES sTexture;
            void main() {
                gl_FragColor = texture2D(sTexture, vTexCoord);
            }
        """
    }
}
