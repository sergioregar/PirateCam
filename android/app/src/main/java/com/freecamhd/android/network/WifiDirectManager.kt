package com.freecamhd.android.network

import android.annotation.SuppressLint
import android.content.Context
import android.net.wifi.p2p.WifiP2pGroup
import android.net.wifi.p2p.WifiP2pManager
import android.os.Looper

data class WifiDirectGroupInfo(
    val active: Boolean,
    val ssid: String,
    val passphrase: String,
    val groupOwnerIp: String = "192.168.49.1"
)

/**
 * Manages an Android Wi-Fi Direct Group (Phone = Group Owner at 192.168.49.1)
 * so the Windows Desktop PC can connect directly to the phone's Wi-Fi Direct SSID
 * with zero router and ultra-low latency.
 */
class WifiDirectManager(private val context: Context) {
    private val manager: WifiP2pManager? =
        context.getSystemService(Context.WIFI_P2P_SERVICE) as? WifiP2pManager
    private var channel: WifiP2pManager.Channel? = null

    @SuppressLint("MissingPermission")
    fun startGroup(onResult: (WifiDirectGroupInfo) -> Unit, onError: (String) -> Unit) {
        val mgr = manager ?: run {
            onError("Wi-Fi Direct is not supported on this device")
            return
        }
        if (channel == null) {
            channel = mgr.initialize(context, Looper.getMainLooper(), null)
        }
        val ch = channel ?: return

        mgr.removeGroup(ch, object : WifiP2pManager.ActionListener {
            override fun onSuccess() = createInternal(mgr, ch, onResult, onError)
            override fun onFailure(reason: Int) = createInternal(mgr, ch, onResult, onError)
        })
    }

    @SuppressLint("MissingPermission")
    private fun createInternal(
        mgr: WifiP2pManager,
        ch: WifiP2pManager.Channel,
        onResult: (WifiDirectGroupInfo) -> Unit,
        onError: (String) -> Unit
    ) {
        mgr.createGroup(ch, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {
                mgr.requestGroupInfo(ch) { group: WifiP2pGroup? ->
                    if (group != null) {
                        onResult(
                            WifiDirectGroupInfo(
                                active = true,
                                ssid = group.networkName ?: "DIRECT-FreeCamHD",
                                passphrase = group.passphrase ?: "",
                                groupOwnerIp = "192.168.49.1"
                            )
                        )
                    } else {
                        onResult(
                            WifiDirectGroupInfo(
                                active = true,
                                ssid = "DIRECT-FreeCamHD",
                                passphrase = "(check Wi-Fi Direct settings)",
                                groupOwnerIp = "192.168.49.1"
                            )
                        )
                    }
                }
            }

            override fun onFailure(reason: Int) {
                onError("Failed to create Wi-Fi Direct group (code $reason). Ensure Wi-Fi is enabled.")
            }
        })
    }

    @SuppressLint("MissingPermission")
    fun stopGroup() {
        val mgr = manager ?: return
        val ch = channel ?: return
        mgr.removeGroup(ch, null)
    }
}
