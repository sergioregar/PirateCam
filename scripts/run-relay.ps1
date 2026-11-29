param(
    [string]$Bind = "0.0.0.0:7890",
    [string]$UdpBind = "0.0.0.0:7891"
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Push-Location $Root
try {
    cargo run --release -p freecam-relay -- --bind $Bind --udp-bind $UdpBind
} finally {
    Pop-Location
}
