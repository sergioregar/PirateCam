//! Built-in zero-dependency HTTP/1.1 IP Cam Server for `freecam-android`.
//!
//! Runs on the SAME TCP port (`7878`) as the binary `FCHD` protocol via 4-byte `peek()`:
//! - `GET /`             -> Clean Y2K web viewer with quick camera buttons
//! - `GET /video`        -> Standard `multipart/x-mixed-replace` MJPEG stream (Chrome, VLC, OBS)
//! - `GET /mjpegfeed`    -> Alias for `/video`
//! - `GET /snapshot.jpg` -> Single JPEG frame capture
//! - `GET /cmd?action=..`-> Quick camera actions (`af`, `torch_on`, `torch_off`, `switch`)

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;

pub struct HttpCamHub {
    tx: broadcast::Sender<Bytes>,
    latest_jpeg: Mutex<Option<Bytes>>,
    active_viewers: AtomicUsize,
}

impl HttpCamHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(4);
        Self {
            tx,
            latest_jpeg: Mutex::new(None),
            active_viewers: AtomicUsize::new(0),
        }
    }

    pub fn push_jpeg(&self, jpeg: Bytes) {
        if jpeg.is_empty() {
            return;
        }
        *self.latest_jpeg.lock() = Some(jpeg.clone());
        let _ = self.tx.send(jpeg);
    }

    pub fn active_viewer_count(&self) -> usize {
        self.active_viewers.load(Ordering::Acquire)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Bytes> {
        self.tx.subscribe()
    }

    pub fn latest(&self) -> Option<Bytes> {
        self.latest_jpeg.lock().clone()
    }

    pub fn clear_cache(&self) {
        *self.latest_jpeg.lock() = None;
    }
}

impl Default for HttpCamHub {
    fn default() -> Self {
        Self::new()
    }
}

struct ViewerDemandGuard<D: Fn(bool)> {
    hub: Arc<HttpCamHub>,
    on_demand_change: D,
}

impl<D: Fn(bool)> ViewerDemandGuard<D> {
    fn acquire(hub: Arc<HttpCamHub>, on_demand_change: D) -> Self {
        let prev = hub.active_viewers.fetch_add(1, Ordering::AcqRel);
        if prev == 0 {
            on_demand_change(true);
        }
        Self {
            hub,
            on_demand_change,
        }
    }
}

impl<D: Fn(bool)> Drop for ViewerDemandGuard<D> {
    fn drop(&mut self) {
        let prev = self.hub.active_viewers.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            (self.on_demand_change)(false);
        }
    }
}

pub async fn handle_http_connection<F, D>(
    mut stream: TcpStream,
    hub: Arc<HttpCamHub>,
    on_command: F,
    on_demand_change: D,
) where
    F: Fn(&str) + Send + Sync + 'static,
    D: Fn(bool) + Send + Sync + 'static,
{
    let mut buf = [0u8; 4096];
    let mut total = 0usize;

    let read_ok = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if total >= buf.len() {
                break;
            }
            let n = stream.read(&mut buf[total..]).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            total += n;
            if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
    })
    .await
    .is_ok();

    if !read_ok || total == 0 {
        return;
    }

    let req_str = String::from_utf8_lossy(&buf[..total]);
    let first_line = req_str.lines().next().unwrap_or("");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let (route, query) = path.split_once('?').unwrap_or((path, ""));

    match route {
        "/" | "/index.html" => {
            let body = INDEX_HTML.as_bytes();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(body).await;
        }
        "/video" | "/mjpegfeed" => {
            let _guard = ViewerDemandGuard::acquire(hub.clone(), on_demand_change);
            let mut rx = hub.subscribe();

            let hdr = b"HTTP/1.1 200 OK\r\n\
                Content-Type: multipart/x-mixed-replace; boundary=frame\r\n\
                Cache-Control: no-cache, no-store, must-revalidate\r\n\
                Pragma: no-cache\r\n\
                Access-Control-Allow-Origin: *\r\n\
                Connection: close\r\n\r\n";
            if stream.write_all(hdr).await.is_err() {
                return;
            }

            if let Some(cached) = hub.latest() {
                if write_mjpeg_part(&mut stream, &cached).await.is_err() {
                    return;
                }
            }

            loop {
                match rx.recv().await {
                    Ok(jpeg) => {
                        if write_mjpeg_part(&mut stream, &jpeg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
        "/snapshot.jpg" | "/shot.jpg" => {
            let _guard = ViewerDemandGuard::acquire(hub.clone(), on_demand_change);
            let mut rx = hub.subscribe();
            let jpeg = match hub.latest() {
                Some(existing) => Some(existing),
                None => tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        match rx.recv().await {
                            Ok(bytes) => return Some(bytes),
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                })
                .await
                .unwrap_or(None),
            };

            if let Some(bytes) = jpeg {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(&bytes).await;
            } else {
                let msg = b"Camera frame unavailable";
                let hdr = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    msg.len()
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(msg).await;
            }
        }
        "/cmd" => {
            let action = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("action="))
                .unwrap_or("");
            let cmd_json = match action {
                "af" => Some(r#"{"cmd":"tap_to_focus","norm_x":0.5,"norm_y":0.5}"#),
                "torch_on" => Some(r#"{"cmd":"set_torch","enabled":true,"strength":3}"#),
                "torch_off" => Some(r#"{"cmd":"set_torch","enabled":false,"strength":1}"#),
                "switch" => Some(r#"{"cmd":"cycle_camera"}"#),
                "zoom_in" => Some(r#"{"cmd":"step_zoom","delta":0.5}"#),
                "zoom_out" => Some(r#"{"cmd":"step_zoom","delta":-0.5}"#),
                _ => None,
            };
            if let Some(json) = cmd_json {
                on_command(json);
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            } else {
                let _ = stream
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 7\r\nConnection: close\r\n\r\nunknown")
                    .await;
            }
        }
        _ => {
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found")
                .await;
        }
    }
}

async fn write_mjpeg_part(stream: &mut TcpStream, jpeg: &[u8]) -> std::io::Result<()> {
    let part_hdr = format!(
        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        jpeg.len()
    );
    stream.write_all(part_hdr.as_bytes()).await?;
    stream.write_all(jpeg).await?;
    stream.write_all(b"\r\n").await?;
    Ok(())
}

const INDEX_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>PirateCam IP Cam</title>
<style>
  body { margin:0; padding:16px; background:#141518; color:#F0F2F5; font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; }
  .deck { max-width:920px; margin:0 auto; background:#1B1D21; border:1px solid #2E323A; border-radius:8px; padding:16px; }
  .top { display:flex; justify-content:space-between; align-items:center; margin-bottom:12px; }
  .title { font-size:16px; font-weight:600; }
  .badge { font-family:Consolas,monospace; font-size:13px; background:#0D0E10; color:#A7B0BE; border:1px solid #2E323A; padding:4px 8px; border-radius:4px; }
  .screen { background:#0D0E10; border:1px solid #2E323A; border-radius:6px; padding:8px; text-align:center; }
  .screen img { max-width:100%; max-height:72vh; border-radius:4px; }
  .bar { display:flex; flex-wrap:wrap; gap:8px; margin-top:12px; }
  button { font-size:13.5px; font-weight:500; padding:8px 14px; background:#24272D; color:#F0F2F5; border:1px solid #2E323A; border-radius:4px; cursor:pointer; }
  button:hover { background:#2D3139; }
  button.primary { background:#2563EB; color:#FFFFFF; border-color:#2563EB; }
</style>
</head>
<body>
<div class="deck">
  <div class="top">
    <div class="title">PirateCam IP Cam</div>
    <div class="badge">/video</div>
  </div>
  <div class="screen"><img src="/video" alt="PirateCam Live Video"></div>
  <div class="bar">
    <button class="primary" onclick="fetch('/cmd?action=af')">Auto Focus</button>
    <button onclick="fetch('/cmd?action=switch')">Switch Camera</button>
    <button onclick="fetch('/cmd?action=zoom_out')">Zoom -</button>
    <button onclick="fetch('/cmd?action=zoom_in')">Zoom +</button>
    <button onclick="fetch('/cmd?action=torch_on')">Flash ON</button>
    <button onclick="fetch('/cmd?action=torch_off')">Flash OFF</button>
    <button onclick="window.open('/snapshot.jpg','_blank')">Snapshot JPG</button>
  </div>
</div>
</body>
</html>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn http_ip_cam_serves_index_snapshot_and_mjpeg_video() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hub = Arc::new(HttpCamHub::new());
        let demand_calls = Arc::new(AtomicUsize::new(0));

        let srv_hub = hub.clone();
        let srv_demand = demand_calls.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let h = srv_hub.clone();
                let d = srv_demand.clone();
                tokio::spawn(async move {
                    handle_http_connection(
                        stream,
                        h,
                        |_| {},
                        move |need| {
                            if need {
                                d.fetch_add(1, Ordering::Relaxed);
                            }
                        },
                    )
                    .await;
                });
            }
        });

        // 1. Test GET /
        let mut s1 = TcpStream::connect(addr).await.unwrap();
        s1.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        let mut resp1 = String::new();
        s1.read_to_string(&mut resp1).await.unwrap();
        assert!(resp1.starts_with("HTTP/1.1 200 OK"));
        assert!(resp1.contains("<img src=\"/video\""));

        // 2. Test GET /video (MJPEG multipart stream)
        let mut s2 = TcpStream::connect(addr).await.unwrap();
        s2.write_all(b"GET /video HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(hub.active_viewer_count(), 1);
        assert!(demand_calls.load(Ordering::Relaxed) >= 1);

        let fake_jpg = Bytes::from_static(b"\xFF\xD8\xFF\xE0FAKEJPEG\xFF\xD9");
        hub.push_jpeg(fake_jpg.clone());

        let mut buf2 = [0u8; 512];
        let n2 = tokio::time::timeout(Duration::from_secs(2), s2.read(&mut buf2))
            .await
            .unwrap()
            .unwrap();
        let text2 = String::from_utf8_lossy(&buf2[..n2]);
        assert!(text2.contains("multipart/x-mixed-replace; boundary=frame"));
        drop(s2);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(hub.active_viewer_count(), 0);

        // 3. Test GET /snapshot.jpg returns cached JPEG frame
        let mut s3 = TcpStream::connect(addr).await.unwrap();
        s3.write_all(b"GET /snapshot.jpg HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut raw3 = Vec::new();
        s3.read_to_end(&mut raw3).await.unwrap();
        assert!(raw3.starts_with(b"HTTP/1.1 200 OK"));
        assert!(raw3.windows(fake_jpg.len()).any(|w| w == fake_jpg.as_ref()));
    }
}
