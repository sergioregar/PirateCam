use std::net::SocketAddr;

use clap::Parser;
use freecam_protocol::{DEFAULT_RELAY_PORT, DEFAULT_RELAY_UDP_PORT};

#[derive(Parser, Debug)]
#[command(
    name = "freecam-relay",
    version,
    about = "FreeCamHD Public Network Signaling & Zero-Knowledge Encrypted Relay Server"
)]
struct Args {
    /// TCP bind address for room signaling and encrypted relay forwarding.
    #[arg(long, default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_RELAY_PORT)))]
    bind: SocketAddr,

    /// UDP bind address for STUN-like external NAT endpoint discovery (P2P hole-punching).
    #[arg(long, default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_RELAY_UDP_PORT)))]
    udp_bind: SocketAddr,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "freecam_relay=info,freecam_transport=info".into()),
        )
        .init();

    let args = Args::parse();
    freecam_relay::run_relay_server(args.bind, args.udp_bind).await
}
