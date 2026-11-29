package com.freecamhd.android

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Matrix
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.hardware.display.DisplayManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.Bundle
import android.view.Surface
import android.view.TextureView
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import com.freecamhd.android.audio.AudioCaptureEngine
import com.freecamhd.android.bridge.NativeEventListener
import com.freecamhd.android.bridge.RustNativeBridge
import com.freecamhd.android.camera.Camera2Engine
import com.freecamhd.android.network.WifiDirectGroupInfo
import com.freecamhd.android.service.StreamingForegroundService
import java.net.Inet4Address
import java.net.NetworkInterface
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.pow
import kotlin.math.sin

data class PhoneNetworkInfo(
    val wifiIp: String?,
    val deviceIp: String?,
    val wifiConnected: Boolean
)

class MainActivity : ComponentActivity(), NativeEventListener {

    private lateinit var cameraEngine: Camera2Engine
    private lateinit var audioEngine: AudioCaptureEngine
    private lateinit var connectivityManager: ConnectivityManager
    private lateinit var displayManager: DisplayManager

    private val statusText = mutableStateOf("")
    private val isConnected = mutableStateOf(false)
    private val needVideoDemand = mutableStateOf(false)
    private val needHttpDemand = mutableStateOf(false)
    private val localPreviewEnabled = mutableStateOf(false)
    private val wifiDirectInfo = mutableStateOf<WifiDirectGroupInfo?>(null)
    private val phoneNetwork = mutableStateOf(PhoneNetworkInfo(null, null, false))
    private val activePort = mutableIntStateOf(7878)

    private val previewBufferWidth = mutableIntStateOf(1280)
    private val previewBufferHeight = mutableIntStateOf(720)
    private val previewSensorOrientation = mutableIntStateOf(90)
    private val displayRotation = mutableIntStateOf(Surface.ROTATION_0)

    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var displayListener: DisplayManager.DisplayListener? = null

    private val permissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions()
    ) { grants ->
        if (grants[Manifest.permission.CAMERA] == true) {
            bootServer()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        cameraEngine = Camera2Engine(this)
        audioEngine = AudioCaptureEngine()
        connectivityManager = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        displayManager = getSystemService(Context.DISPLAY_SERVICE) as DisplayManager

        cameraEngine.onAudioToggle = { enabled ->
            if (enabled && (needVideoDemand.value || needHttpDemand.value)) {
                audioEngine.start()
            } else {
                audioEngine.stop()
            }
        }
        cameraEngine.onPreviewConfigChanged = { bw, bh, orient ->
            runOnUiThread {
                previewBufferWidth.intValue = bw
                previewBufferHeight.intValue = bh
                previewSensorOrientation.intValue = orient
            }
        }

        registerDisplayObserver()
        refreshDisplayRotation()
        registerNetworkObserver()
        refreshPhoneNetwork()
        requestRequiredPermissions()

        setContent {
            PirateCamDarkTheme {
                PirateCamMainScreen()
            }
        }
    }

    override fun onStart() {
        super.onStart()
        cameraEngine.setPreviewHostActive(true)
    }

    override fun onStop() {
        cameraEngine.setPreviewHostActive(false)
        super.onStop()
    }

    override fun onResume() {
        super.onResume()
        refreshPhoneNetwork()
        refreshDisplayRotation()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        refreshDisplayRotation()
    }

    private fun currentDisplayRotation(): Int {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            display?.rotation ?: Surface.ROTATION_0
        } else {
            @Suppress("DEPRECATION")
            windowManager.defaultDisplay.rotation
        }
    }

    private fun refreshDisplayRotation() {
        val rot = currentDisplayRotation()
        runOnUiThread { displayRotation.intValue = rot }
    }

    private fun registerDisplayObserver() {
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}
            override fun onDisplayRemoved(displayId: Int) {}
            override fun onDisplayChanged(displayId: Int) = refreshDisplayRotation()
        }
        displayListener = listener
        runCatching { displayManager.registerDisplayListener(listener, null) }
    }

    private fun registerNetworkObserver() {
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = refreshPhoneNetwork()
            override fun onLost(network: Network) = refreshPhoneNetwork()
            override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) = refreshPhoneNetwork()
            override fun onCapabilitiesChanged(network: Network, nc: NetworkCapabilities) = refreshPhoneNetwork()
        }
        networkCallback = cb
        val req = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addTransportType(NetworkCapabilities.TRANSPORT_CELLULAR)
            .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
            .build()
        runCatching { connectivityManager.registerNetworkCallback(req, cb) }
    }

    private fun refreshPhoneNetwork() {
        val info = detectPhoneNetwork()
        runOnUiThread { phoneNetwork.value = info }
    }

    private fun requestRequiredPermissions() {
        val perms = mutableListOf(
            Manifest.permission.CAMERA,
            Manifest.permission.RECORD_AUDIO
        )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            perms.add(Manifest.permission.NEARBY_WIFI_DEVICES)
            perms.add(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            perms.add(Manifest.permission.ACCESS_FINE_LOCATION)
        }
        val missing = perms.filter {
            ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
        }
        if (missing.isEmpty()) {
            bootServer()
        } else {
            permissionLauncher.launch(missing.toTypedArray())
        }
    }

    private fun bootServer() {
        val count = cameraEngine.publishCapabilities()
        RustNativeBridge.nativeInit(
            "${Build.MANUFACTURER} ${Build.MODEL}",
            Build.MODEL,
            count,
            this
        )
        cameraEngine.publishCapabilities()
        startForegroundServiceCompat()

        RustNativeBridge.nativeStartServer(activePort.intValue, "", true, "wifi_lan", "")
    }

    private fun startForegroundServiceCompat() {
        val svc = Intent(this, StreamingForegroundService::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(svc)
        } else {
            startService(svc)
        }
    }

    private fun syncLazyCameraDemand() {
        val needVid = needVideoDemand.value
        val needHttp = needHttpDemand.value
        val localPrev = localPreviewEnabled.value
        cameraEngine.setDemand(needVid, needHttp, localPrev)

        if (needVid && cameraEngine.audioEnabled) {
            audioEngine.start()
        } else {
            audioEngine.stop()
        }
    }

    override fun onNativeStatusChanged(status: String, connected: Boolean) {
        runOnUiThread {
            val cleaned = if (!connected && status.startsWith("Ready", ignoreCase = true)) {
                ""
            } else {
                status
            }
            statusText.value = cleaned
            isConnected.value = connected
        }
    }

    override fun onNativeCameraCommand(commandJson: String) {
        cameraEngine.handleCommandJson(commandJson)
    }

    override fun onNativeCameraDemandChanged(needVideo: Boolean, needHttpJpeg: Boolean) {
        runOnUiThread {
            needVideoDemand.value = needVideo
            needHttpDemand.value = needHttpJpeg
            syncLazyCameraDemand()
        }
    }

    override fun onDestroy() {
        networkCallback?.let { runCatching { connectivityManager.unregisterNetworkCallback(it) } }
        networkCallback = null
        displayListener?.let { runCatching { displayManager.unregisterDisplayListener(it) } }
        displayListener = null
        RustNativeBridge.nativeStop()
        audioEngine.stop()
        cameraEngine.stop()
        stopService(Intent(this, StreamingForegroundService::class.java))
        super.onDestroy()
    }

    @Composable
    private fun PirateCamMainScreen() {
        val netInfo = phoneNetwork.value
        val wdInfo = wifiDirectInfo.value
        val port = activePort.intValue
        val streamingActive = needVideoDemand.value || needHttpDemand.value || localPreviewEnabled.value

        // Minimalist flat Obsidian Black / Pirate Crimson Red / Warm Skin / Pure White palette
        val bgBase = Color(0xFF09090B)
        val panelGlass = Color(0xCC101014)
        val surfaceRaised = Color(0xFF1A1A20)
        val inkPrimary = Color(0xFFFFFFFF)
        val inkSecondary = Color(0xFFD1D5DB)
        val inkMuted = Color(0xFF9CA3AF)
        val accent = Color(0xFFDC2626)
        val accentBright = Color(0xFFEF4444)

        val wifiReady = (wdInfo?.active == true) || (netInfo.wifiConnected && netInfo.wifiIp != null)
        val wifiDisplayIp = wdInfo?.groupOwnerIp ?: netInfo.wifiIp

        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(bgBase)
        ) {
            if (streamingActive) {
                val bw = previewBufferWidth.intValue.coerceAtLeast(1)
                val bh = previewBufferHeight.intValue.coerceAtLeast(1)
                val orient = previewSensorOrientation.intValue
                val rot = displayRotation.intValue

                val isLandscapeDisp = rot == Surface.ROTATION_90 || rot == Surface.ROTATION_270
                val sensorSwapsAtNatural = (orient % 180) == 90
                val visualIsPortrait = if (sensorSwapsAtNatural) !isLandscapeDisp else isLandscapeDisp
                val visualAspect = if (visualIsPortrait) {
                    bh.toFloat() / bw.toFloat()
                } else {
                    bw.toFloat() / bh.toFloat()
                }

                BoxWithConstraints(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(Color.Black),
                    contentAlignment = Alignment.Center
                ) {
                    val boxW = maxWidth
                    val boxH = maxHeight
                    val boxAspect = if (boxH.value > 0f) boxW.value / boxH.value else 1f
                    val (fitW, fitH) = if (boxAspect > visualAspect) {
                        (boxH * visualAspect) to boxH
                    } else {
                        boxW to (boxW / visualAspect)
                    }

                    AndroidView(
                        factory = { ctx ->
                            TextureView(ctx).apply {
                                surfaceTextureListener = object : TextureView.SurfaceTextureListener {
                                    private var ownedSurface: Surface? = null

                                    override fun onSurfaceTextureAvailable(
                                        st: SurfaceTexture,
                                        w: Int,
                                        h: Int
                                    ) {
                                        st.setDefaultBufferSize(
                                            previewBufferWidth.intValue,
                                            previewBufferHeight.intValue
                                        )
                                        val s = Surface(st)
                                        ownedSurface = s
                                        cameraEngine.updatePreviewSurface(s, st)
                                        configureTextureTransform(
                                            this@apply,
                                            w,
                                            h,
                                            previewBufferWidth.intValue,
                                            previewBufferHeight.intValue,
                                            displayRotation.intValue
                                        )
                                    }

                                    override fun onSurfaceTextureSizeChanged(
                                        st: SurfaceTexture,
                                        w: Int,
                                        h: Int
                                    ) {
                                        configureTextureTransform(
                                            this@apply,
                                            w,
                                            h,
                                            previewBufferWidth.intValue,
                                            previewBufferHeight.intValue,
                                            displayRotation.intValue
                                        )
                                    }

                                    override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                                        cameraEngine.updatePreviewSurface(null, null)
                                        ownedSurface?.release()
                                        ownedSurface = null
                                        return true
                                    }

                                    override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
                                }
                            }
                        },
                        update = { tv ->
                            if (tv.width > 0 && tv.height > 0) {
                                configureTextureTransform(tv, tv.width, tv.height, bw, bh, rot)
                            }
                        },
                        modifier = Modifier.size(fitW, fitH)
                    )
                }

                // Compact, clean 2-button dock while streaming (Switch Lens + Stop; Connect button removed)
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .navigationBarsPadding()
                        .padding(horizontal = 16.dp, vertical = 10.dp)
                ) {
                    Surface(
                        modifier = Modifier.align(Alignment.BottomCenter),
                        shape = RoundedCornerShape(10.dp),
                        color = panelGlass
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Button(
                                onClick = {
                                    val next = cameraEngine.cycleNextCamera()
                                    statusText.value = "Lens #$next"
                                },
                                modifier = Modifier.height(34.dp),
                                shape = RoundedCornerShape(6.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = surfaceRaised,
                                    contentColor = inkPrimary
                                ),
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 0.dp)
                            ) {
                                Text(
                                    "Switch Lens",
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    softWrap = false
                                )
                            }

                            Button(
                                onClick = {
                                    localPreviewEnabled.value = false
                                    RustNativeBridge.nativeStop()
                                    RustNativeBridge.nativeStartServer(activePort.intValue, "", true, "wifi_lan", "")
                                },
                                modifier = Modifier.height(34.dp),
                                shape = RoundedCornerShape(6.dp),
                                contentPadding = PaddingValues(horizontal = 16.dp, vertical = 0.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = accent,
                                    contentColor = Color.White
                                )
                            ) {
                                Text(
                                    "Stop",
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    softWrap = false
                                )
                            }
                        }
                    }
                }
            } else {
                // Full-screen obsidian + slow crimson & warm skin-tone 3D vertex wave
                PirateCamWaveBackdrop(
                    modifier = Modifier.fillMaxSize(),
                    animate = true
                )

                // Clean minimal top Network info + open centered No Signal above wave
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .navigationBarsPadding()
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(
                                Brush.verticalGradient(
                                    0.0f to Color(0xEE09090B),
                                    0.78f to Color(0xB809090B),
                                    1.0f to Color.Transparent
                                )
                            )
                            .statusBarsPadding()
                            .padding(horizontal = 20.dp)
                            .padding(top = 54.dp, bottom = 18.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = "Network",
                                color = inkPrimary,
                                fontWeight = FontWeight.SemiBold,
                                fontSize = 20.sp
                            )
                            Text(
                                text = "Port $port",
                                color = inkMuted,
                                fontFamily = FontFamily.Monospace,
                                fontSize = 13.sp
                            )
                        }

                        Column(
                            modifier = Modifier.fillMaxWidth(),
                            verticalArrangement = Arrangement.spacedBy(7.dp)
                        ) {
                            if (wifiReady && wifiDisplayIp != null) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text("Wi-Fi IP", color = inkMuted, fontSize = 13.5.sp)
                                    Text(
                                        text = wifiDisplayIp,
                                        color = inkPrimary,
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.Medium
                                    )
                                }
                                netInfo.deviceIp?.let { devIp ->
                                    if (devIp != wifiDisplayIp) {
                                        Row(
                                            modifier = Modifier.fillMaxWidth(),
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                            verticalAlignment = Alignment.CenterVertically
                                        ) {
                                            Text("Device IP", color = inkMuted, fontSize = 13.5.sp)
                                            Text(
                                                text = devIp,
                                                color = inkSecondary,
                                                fontFamily = FontFamily.Monospace,
                                                fontSize = 14.sp
                                            )
                                        }
                                    }
                                }
                                Spacer(Modifier.height(2.dp))
                                Text(
                                    text = "IP Cam Access",
                                    color = inkMuted,
                                    fontSize = 12.5.sp
                                )
                                Text(
                                    text = "http://$wifiDisplayIp:$port/\nhttp://$wifiDisplayIp:$port/video",
                                    color = accentBright,
                                    fontFamily = FontFamily.Monospace,
                                    fontSize = 13.sp,
                                    lineHeight = 19.sp
                                )
                            } else {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text("Device IP", color = inkMuted, fontSize = 13.5.sp)
                                    Text(
                                        text = netInfo.deviceIp ?: "Ready on port $port",
                                        color = inkPrimary,
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.Medium
                                    )
                                }
                            }

                            wdInfo?.takeIf { it.active }?.let { wd ->
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text("Direct SSID", color = inkMuted, fontSize = 13.sp)
                                    Text(
                                        text = "${wd.ssid}  |  ${wd.passphrase}",
                                        color = inkSecondary,
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 12.5.sp
                                    )
                                }
                            }
                        }
                    }

                    // Lower wave viewport area: centered No Signal guaranteed clear of Network header
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f)
                            .padding(horizontal = 24.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Column(
                            modifier = Modifier.offset(y = (-14).dp),
                            horizontalAlignment = Alignment.CenterHorizontally
                        ) {
                            StudioCamcorderIcon(tint = inkMuted, modifier = Modifier.size(54.dp))
                            Spacer(Modifier.height(10.dp))
                            Text(
                                text = "No Signal",
                                color = inkPrimary,
                                fontSize = 21.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                            val msg = statusText.value
                            if (msg.isNotBlank()) {
                                Spacer(Modifier.height(6.dp))
                                Text(
                                    text = msg,
                                    color = inkSecondary,
                                    fontSize = 14.sp,
                                    textAlign = TextAlign.Center
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    private fun configureTextureTransform(
        tv: TextureView,
        viewW: Int,
        viewH: Int,
        bufW: Int,
        bufH: Int,
        rotation: Int
    ) {
        if (viewW <= 0 || viewH <= 0 || bufW <= 0 || bufH <= 0) return
        val matrix = Matrix()
        val viewRect = RectF(0f, 0f, viewW.toFloat(), viewH.toFloat())
        val bufferRect = RectF(0f, 0f, bufH.toFloat(), bufW.toFloat())
        val centerX = viewRect.centerX()
        val centerY = viewRect.centerY()
        if (rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270) {
            bufferRect.offset(centerX - bufferRect.centerX(), centerY - bufferRect.centerY())
            matrix.setRectToRect(viewRect, bufferRect, Matrix.ScaleToFit.FILL)
            val scale = maxOf(
                viewH.toFloat() / bufH.toFloat(),
                viewW.toFloat() / bufW.toFloat()
            )
            matrix.postScale(scale, scale, centerX, centerY)
            matrix.postRotate(90f * (rotation - 2), centerX, centerY)
        } else if (rotation == Surface.ROTATION_180) {
            matrix.postRotate(180f, centerX, centerY)
        }
        tv.setTransform(matrix)
    }

    private fun detectPhoneNetwork(): PhoneNetworkInfo {
        var wifiIp: String? = null
        var deviceIp: String? = null
        var hasActiveWifiTransport = false

        runCatching {
            val networks = connectivityManager.allNetworks
            for (net in networks) {
                val caps = connectivityManager.getNetworkCapabilities(net) ?: continue
                val lp = connectivityManager.getLinkProperties(net) ?: continue
                val v4 = lp.linkAddresses
                    .mapNotNull { it.address as? Inet4Address }
                    .firstOrNull { !it.isLoopbackAddress }
                    ?.hostAddress ?: continue
                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
                    hasActiveWifiTransport = true
                    if (wifiIp == null) wifiIp = v4
                } else if (deviceIp == null) {
                    deviceIp = v4
                }
            }
        }

        // Interface scan fallback for Wi-Fi Direct / hotspot / USB RNDIS
        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces().toList()
            for (iface in ifaces) {
                if (!iface.isUp || iface.isLoopback) continue
                val addrs = iface.inetAddresses.toList().filterIsInstance<Inet4Address>()
                for (addr in addrs) {
                    if (addr.isLoopbackAddress) continue
                    val ip = addr.hostAddress ?: continue
                    val name = iface.name.lowercase()
                    if (name.startsWith("wlan") || name.startsWith("ap") || name.startsWith("p2p")) {
                        if (wifiIp == null && (hasActiveWifiTransport || name.startsWith("p2p") || name.startsWith("ap"))) {
                            wifiIp = ip
                        }
                        if (hasActiveWifiTransport && wifiIp == null) {
                            wifiIp = ip
                        }
                    } else if (deviceIp == null) {
                        deviceIp = ip
                    }
                }
            }
        }

        val wifiConnected = hasActiveWifiTransport && wifiIp != null
        return PhoneNetworkInfo(
            wifiIp = if (wifiConnected) wifiIp else null,
            deviceIp = deviceIp,
            wifiConnected = wifiConnected
        )
    }
}

private data class ProjectedWavePoint(
    val x: Float = 0f,
    val y: Float = 0f,
    val r: Int = 0,
    val g: Int = 0,
    val b: Int = 0,
    val alpha: Float = 0f,
    val radius: Float = 1f,
    val visible: Boolean = false
)

/**
 * Full-bleed animated Obsidian Black backdrop with Pirate Crimson Red & Warm Skin-Tone
 * silk waves, slowly undulating 3D wireframe vertex fields, and soft radial bokeh motes.
 */
@Composable
private fun PirateCamWaveBackdrop(modifier: Modifier = Modifier, animate: Boolean) {
    var phase by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(animate) {
        if (!animate) return@LaunchedEffect
        var lastNs = 0L
        while (true) {
            withFrameNanos { nowNs ->
                if (lastNs != 0L) {
                    val dt = ((nowNs - lastNs) / 1_000_000_000f).coerceIn(0f, 0.05f)
                    phase += dt * 0.42f
                }
                lastNs = nowNs
            }
        }
    }

    val nxA = 28
    val nzA = 12
    val nxB = 26
    val nzB = 11
    val gridA = remember { Array(nxA * nzA) { ProjectedWavePoint() } }
    val gridB = remember { Array(nxB * nzB) { ProjectedWavePoint() } }

    Canvas(modifier = modifier) {
        val w = size.width.coerceAtLeast(1f)
        val h = size.height.coerceAtLeast(1f)
        val t = phase

        // 1. Deep Obsidian Black backdrop + lower warm crimson atmosphere
        drawRect(
            brush = Brush.verticalGradient(
                0.0f to Color(0xFF09090B),
                0.55f to Color(0xFF0B0A0D),
                1.0f to Color(0xFF1A0B0E)
            )
        )

        // 2. Flowing Crimson & Warm Skin-Tone Silk Horizon Waves
        val segs = 48
        val crest1 = Path()
        val fill1 = Path()
        val crest2 = Path()
        val fill2 = Path()

        for (i in 0..segs) {
            val u = i.toFloat() / segs.toFloat()
            val x = u * w
            val y1 = h * (0.72f
                - 0.085f * sin(u * 3.6f + t * 0.22f + 0.35f)
                - 0.036f * cos(u * 6.4f - t * 0.16f)
                - 0.03f * u)
            val y2 = h * (0.83f
                - 0.068f * cos(u * 4.1f - t * 0.19f + 1.9f)
                - 0.025f * sin(u * 7.1f + t * 0.14f))

            if (i == 0) {
                crest1.moveTo(x, y1)
                fill1.moveTo(x, y1)
                crest2.moveTo(x, y2)
                fill2.moveTo(x, y2)
            } else {
                crest1.lineTo(x, y1)
                fill1.lineTo(x, y1)
                crest2.lineTo(x, y2)
                fill2.lineTo(x, y2)
            }
        }
        fill1.lineTo(w, h); fill1.lineTo(0f, h); fill1.close()
        fill2.lineTo(w, h); fill2.lineTo(0f, h); fill2.close()

        drawPath(
            path = fill1,
            brush = Brush.verticalGradient(
                0f to Color(0x52DC2626),
                1f to Color(0x1E450A0E)
            )
        )
        drawPath(
            path = crest1,
            color = Color(0x88EF4444),
            style = Stroke(width = 1.6.dp.toPx(), cap = StrokeCap.Round)
        )

        drawPath(
            path = fill2,
            brush = Brush.verticalGradient(
                0f to Color(0x36E8B298),
                1f to Color(0x10140E0D)
            )
        )
        drawPath(
            path = crest2,
            color = Color(0x5CEFBCA3),
            style = Stroke(width = 1.2.dp.toPx(), cap = StrokeCap.Round)
        )

        // 3. Projected 3D Undulating Crimson & Warm Skin-Tone Vertex Wave Fields
        val camY = 1.95f
        val camZ = -2.1f
        val pitch = 0.25f
        val cosP = cos(pitch)
        val sinP = sin(pitch)
        val focal = minOf(w, h) * 1.15f
        val cx = w * 0.5f
        val cy = h * 0.56f

        fun projectSheet(
            grid: Array<ProjectedWavePoint>,
            nx: Int,
            nz: Int,
            isCrimson: Boolean
        ) {
            for (iz in 0 until nz) {
                val vz = iz.toFloat() / (nz - 1).toFloat()
                val wz = if (isCrimson) 1.15f + vz * 7.2f else 1.25f + vz * 6.9f
                val halfW = 4.1f + wz * 0.72f
                val depthFade = (1f - vz * 0.70f).pow(0.75f) * minOf(1f, vz * 6f + 0.2f)

                for (ix in 0 until nx) {
                    val ux = ix.toFloat() / (nx - 1).toFloat()
                    val wx = (ux * 2f - 1f) * halfW
                    val edgeFade = (1f - maxOf(0f, abs(ux * 2f - 1f) - 0.80f) / 0.20f).coerceIn(0f, 1f)

                    val wy = if (isCrimson) {
                        0.46f * sin(wx * 0.70f + t * 0.38f + wz * 0.34f) +
                            0.26f * cos(wz * 0.86f - t * 0.27f + wx * 0.21f)
                    } else {
                        0.04f + 0.42f * sin(wx * 0.66f - t * 0.31f + wz * 0.38f + 1.55f) +
                            0.28f * cos(wz * 0.82f + t * 0.23f - wx * 0.24f)
                    }

                    val dy = wy - camY
                    val dz = wz - camZ
                    val cyRot = dy * cosP + dz * sinP
                    val czRot = -dy * sinP + dz * cosP
                    if (czRot <= 0.35f) {
                        grid[iz * nx + ix] = ProjectedWavePoint(visible = false)
                        continue
                    }
                    val invZ = focal / czRot
                    val sx = cx + wx * invZ
                    val sy = cy - cyRot * invZ
                    if (sx < -20f || sx > w + 20f || sy < -20f || sy > h + 20f) {
                        grid[iz * nx + ix] = ProjectedWavePoint(visible = false)
                        continue
                    }

                    val crest = ((wy + 0.75f) / 1.50f).coerceIn(0f, 1f)
                    val (cr, cg, cb) = if (isCrimson) {
                        Triple(
                            (170f + crest * 85f).toInt().coerceIn(0, 255),
                            (24f + crest * crest * 54f).toInt().coerceIn(0, 255),
                            (26f + crest * crest * 46f).toInt().coerceIn(0, 255)
                        )
                    } else {
                        Triple(
                            (196f + crest * 59f).toInt().coerceIn(0, 255),
                            (138f + crest * 76f).toInt().coerceIn(0, 255),
                            (114f + crest * 74f).toInt().coerceIn(0, 255)
                        )
                    }
                    val alpha = ((0.38f + crest * 0.60f) * depthFade * edgeFade).coerceIn(0f, 1f)
                    val radius = (7.2f / czRot).coerceIn(1.3f, 3.6f)

                    grid[iz * nx + ix] = ProjectedWavePoint(
                        x = sx,
                        y = sy,
                        r = cr,
                        g = cg,
                        b = cb,
                        alpha = alpha,
                        radius = radius,
                        visible = true
                    )
                }
            }

            val lineStroke = 0.85.dp.toPx()
            for (iz in 0 until nz) {
                val row = iz * nx
                for (ix in 0 until nx) {
                    val a = grid[row + ix]
                    if (!a.visible || a.alpha <= 0.02f) continue
                    if (ix + 1 < nx) {
                        val b = grid[row + ix + 1]
                        if (b.visible && b.alpha > 0.02f) {
                            val la = ((a.alpha + b.alpha) * 0.5f * 0.28f).coerceIn(0f, 1f)
                            drawLine(
                                color = Color(a.r, a.g, a.b, (la * 255f).toInt()),
                                start = Offset(a.x, a.y),
                                end = Offset(b.x, b.y),
                                strokeWidth = lineStroke
                            )
                        }
                    }
                    if (iz + 1 < nz && ix % 2 == 0) {
                        val c = grid[(iz + 1) * nx + ix]
                        if (c.visible && c.alpha > 0.02f) {
                            val la = ((a.alpha + c.alpha) * 0.5f * 0.14f).coerceIn(0f, 1f)
                            drawLine(
                                color = Color(a.r, a.g, a.b, (la * 255f).toInt()),
                                start = Offset(a.x, a.y),
                                end = Offset(c.x, c.y),
                                strokeWidth = lineStroke
                            )
                        }
                    }
                }
            }

            for (v in grid) {
                if (!v.visible || v.alpha <= 0.03f) continue
                val center = Offset(v.x, v.y)
                val coreCol = Color(v.r, v.g, v.b, (v.alpha * 225f).toInt().coerceIn(0, 255))
                val haloCol = Color(v.r, v.g, v.b, (v.alpha * 78f).toInt().coerceIn(0, 255))
                val haloR = v.radius * 2.4f
                drawCircle(
                    brush = Brush.radialGradient(
                        0.0f to coreCol,
                        0.45f to haloCol,
                        1.0f to Color.Transparent,
                        center = center,
                        radius = haloR
                    ),
                    radius = haloR,
                    center = center
                )
            }
        }

        projectSheet(gridA, nxA, nzA, isCrimson = true)
        projectSheet(gridB, nxB, nzB, isCrimson = false)

        // 4. Soft radial glowing Crimson & Warm Skin-Tone Bokeh Motes
        for (i in 0 until 26) {
            val fi = i.toFloat()
            val h1 = abs(sin(fi * 12.9898f) * 43758.547f) % 1f
            val h2 = abs(sin(fi * 78.233f) * 29341.173f) % 1f
            val dir = if (i % 2 == 0) 1f else -0.7f
            val mx = (((h1 + t * (0.015f + h1 * 0.015f) * dir) % 1f) + 1f) % 1f * w
            val my = (((h2 - t * (0.010f + h2 * 0.012f)) % 1f) + 1f) % 1f * (h * 0.88f) + h * 0.04f
            val twinkle = 0.45f + 0.55f * sin(t * (0.5f + h1 * 0.5f) + fi * 1.7f).pow(2)
            val a = ((0.24f + h1 * 0.30f) * twinkle * 255f).toInt().coerceIn(0, 255)
            val col = if (i % 2 == 0) Color(244, 198, 174, a) else Color(238, 52, 54, a)
            val center = Offset(mx, my)
            val glowR = (1.6f + h2 * 2.2f).dp.toPx() * 3.0f
            drawCircle(
                brush = Brush.radialGradient(
                    0.0f to col,
                    0.38f to col.copy(alpha = (col.alpha / 255f) * 0.28f),
                    1.0f to Color.Transparent,
                    center = center,
                    radius = glowR
                ),
                radius = glowR,
                center = center
            )
        }
    }
}

@Composable
private fun StudioCamcorderIcon(tint: Color, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        val w = size.width
        val h = size.height
        val sw = w * 0.048f
        val bodyW = w * 0.58f
        val bodyH = h * 0.46f
        val bodyLeft = w * 0.08f
        val bodyTop = (h - bodyH) * 0.5f
        drawRoundRect(
            color = tint,
            topLeft = Offset(bodyLeft, bodyTop),
            size = Size(bodyW, bodyH),
            cornerRadius = CornerRadius(w * 0.10f, w * 0.10f),
            style = Stroke(width = sw)
        )
        val coneStart = bodyLeft + bodyW + w * 0.04f
        val conePath = Path().apply {
            moveTo(coneStart, h * 0.42f)
            lineTo(w * 0.92f, h * 0.31f)
            lineTo(w * 0.92f, h * 0.69f)
            lineTo(coneStart, h * 0.58f)
            close()
        }
        drawPath(
            path = conePath,
            color = tint,
            style = Stroke(width = sw, cap = StrokeCap.Round)
        )
    }
}

@Composable
private fun PirateCamDarkTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = darkColorScheme(
            primary = Color(0xFFDC2626),
            onPrimary = Color.White,
            background = Color(0xFF09090B),
            surface = Color(0xFF121216),
            onBackground = Color.White,
            onSurface = Color.White
        ),
        content = content
    )
}
