use hbb_common::log;
use scrap::Display;
use std::time::Duration;

use warp::Filter;

// futures crate is included for possible future extensions

use warp::ws::Ws;
use serde_json::Value;
use hbb_common::message_proto::{MouseEvent, KeyEvent, ControlKey, KeyboardMode};
use crate::input::*;
use crate::server::input_service;

// Minimal web frontend: a page that connects to the server and shows images
const INDEX_HTML: &str = r#"
<!doctype html>
<html>
  <head>
    <meta charset=\"utf-8\" />
    <title>RustDesk Desktop-WS</title>
  </head>
  <body>
    <h2>RustDesk Desktop (websocket) - minimal</h2>
    <img id=\"img\" style=\"max-width:100%;height:auto\"/>
        <script>
            const ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws');
      const img = document.getElementById('img');
      ws.binaryType = 'arraybuffer';
      ws.onopen = () => console.info('ws ready');
      ws.onmessage = (e) => {
        // We assume the server returns JPEG binary frames
        const blob = new Blob([e.data], { type: 'image/jpeg' });
        const url = URL.createObjectURL(blob);
        img.src = url;
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      };
      ws.onclose = () => console.info('ws closed');
            ws.onerror = (e) => console.info('ws error', e);

            // Send input events
            let lastMove = 0;
            let sendMove = function(x,y){
                const now = Date.now();
                if (now - lastMove < 30) return; // throttle
                lastMove = now;
                const msg = { type: 'mouse', action: 'move', x: x, y: y };
                ws.send(JSON.stringify(msg));
            };
            window.addEventListener('mousemove', (e)=>{
                sendMove(e.clientX, e.clientY);
            });
            window.addEventListener('mousedown', (e)=>{
                const btn = e.button == 0 ? 'left' : e.button == 2 ? 'right' : 'middle';
                const msg = { type: 'mouse', action: 'down', button: btn, x: e.clientX, y: e.clientY };
                ws.send(JSON.stringify(msg));
            });
            window.addEventListener('mouseup', (e)=>{
                const btn = e.button == 0 ? 'left' : e.button == 2 ? 'right' : 'middle';
                const msg = { type: 'mouse', action: 'up', button: btn, x: e.clientX, y: e.clientY };
                ws.send(JSON.stringify(msg));
            });
            window.addEventListener('wheel', (e)=>{
                const msg = { type: 'mouse', action: 'wheel', x: e.deltaX, y: e.deltaY };
                ws.send(JSON.stringify(msg));
            });
            window.addEventListener('keydown', (e)=>{
                e.preventDefault();
                const msg = { type: 'key', key: e.key, down: true };
                ws.send(JSON.stringify(msg));
            });
            window.addEventListener('keyup', (e)=>{
                e.preventDefault();
                const msg = { type: 'key', key: e.key, down: false };
                ws.send(JSON.stringify(msg));
            });
    </script>
  </body>
</html>
"#;

#[tokio::main]
async fn main() {
    if !crate::common::global_init() {
        eprintln!("Global initialization failed.");
        return;
    }
    // Initialize logging using repo's common log
    // using hbb_common::init_log through common (already configured by global_init)

    // Serve the index html and websocket server
    let index = warp::path::end().map(|| warp::reply::html(INDEX_HTML));

    // Allow optional token param via query `?token=...`
    let ws_route = warp::path("ws")
        .and(warp::ws())
        .and(warp::query::raw())
        .and_then(|ws: Ws, raw: String| async move {
            // raw is the query string like `token=abc`
            match parse_query_token(&raw) {
                Some(t) => {
                    // If server requires token, check, otherwise allow
                    if let Ok(req_token) = std::env::var("RUSTDESK_WS_TOKEN") {
                        if !req_token.is_empty() && req_token != t {
                            // token mismatch
                            return Err(warp::reject::custom(InvalidToken));
                        }
                    }
                }
                None => {
                    // If required, reject
                    if let Ok(req_token) = std::env::var("RUSTDESK_WS_TOKEN") {
                        if !req_token.is_empty() {
                            return Err(warp::reject::custom(InvalidToken));
                        }
                    }
                }
            }
            Ok::<_, warp::Rejection>(ws.on_upgrade(handle_ws))
        });

    let routes = index.or(ws_route);

    let port = std::env::var("RUSTDESK_WS_PORT").ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(8080);
    let host = ([0, 0, 0, 0], port);
    if let (Ok(cert), Ok(key)) = (std::env::var("RUSTDESK_WS_TLS_CERT"), std::env::var("RUSTDESK_WS_TLS_KEY")) {
        if !cert.is_empty() && !key.is_empty() {
            log::info!("Starting desktop-ws (tls) on 0.0.0.0:{}", port);
            warp::serve(routes).tls().cert_path(cert).key_path(key).run(host).await;
            common::global_clean();
            return;
        }
    }
    log::info!("Starting desktop-ws on 0.0.0.0:{}", port);
    warp::serve(routes).run(host).await;

    common::global_clean();
}

async fn handle_ws(ws: warp::ws::WebSocket) {
    log::info!("New websocket client connected");
    // spawn a background task to send frames to this client
    tokio::spawn(async move {
        send_frames(ws).await;
    });
}

/// Parse query string and return the `token` param if present
fn parse_query_token(raw: &str) -> Option<String> {
    for kv in raw.split('&') {
        if let Some(pos) = kv.find('=') {
            let (k, v) = (&kv[..pos], &kv[pos + 1..]);
            if k == "token" {
                return Some(v.to_string());
            }
        }
    }
    None
}

// custom rejection for invalid token
#[derive(Debug)]
struct InvalidToken;
impl warp::reject::Reject for InvalidToken {}

// NOTE: The warp::ws::WebSocket has a compatible split() that returns sinks and streams
// We'll implement a helper to receive and send frames from scrap capturer

async fn send_frames(mut ws: warp::ws::WebSocket) {
    // Get default display
    if let Ok(displays) = Display::all() {
        if displays.is_empty() {
            log::error!("No displays found");
            return;
        }
        let display = displays.into_iter().next().unwrap();
        if let Ok(mut capturer) = scrap::Capturer::new(display) {
                    // Read env settings for FPS and JPEG quality
                    let fps = std::env::var("RUSTDESK_WS_FPS").ok().and_then(|s| s.parse::<u32>().ok()).unwrap_or(15);
                    let jquality = std::env::var("RUSTDESK_WS_JPEG_QUALITY").ok().and_then(|s| s.parse::<u8>().ok()).unwrap_or(75u8);
                    let scale = std::env::var("RUSTDESK_WS_SCALE").ok().and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
                    let mut interval = tokio::time::interval(Duration::from_millis(1000 / fps as u64));
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        // capture and send a frame
                    }
                    Some(msg) = ws.next() => {
                        if let Ok(msg) = msg {
                            if msg.is_text() {
                                        if let Ok(s) = msg.to_str() {
                                            if let Ok(v) = serde_json::from_str::<Value>(s) {
                                                // process commands such as { type: "mouse", x, y, action, button }
                                                if let Err(e) = process_incoming_cmd(&v).await {
                                                    log::error!("Failed process incoming cmd: {}", e);
                                                }
                                            }
                                }
                            }
                            if msg.is_close() {
                                log::info!("client closed");
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                match capturer.frame() {
                    Ok(frame) => {
                        // Convert to PNG/JPEG and send
                        if let Ok(jpeg) = rgba_to_jpeg(frame, jquality, scale).map(|mut b| { /* just pass through */ b }) {
                            if ws.send(warp::ws::Message::binary(jpeg)).await.is_err() {
                                log::info!("ws send error, closing");
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        // ignore WouldBlock
                        if e.kind() != std::io::ErrorKind::WouldBlock {
                            log::error!("capturer frame error: {:?}", e);
                            break;
                        }
                    }
                }
            }
        }
    } else {
        log::error!("Failed to enumerate displays");
    }
}

// Convert scrap::Frame to jpeg bytes
fn rgba_to_jpeg(frame: scrap::Frame, quality: u8, scale: f32) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    match frame {
        scrap::Frame::PixelBuffer(pb) => {
            // convert to RGBA (already) and feed into image::ImageBuffer
            let w = pb.width();
            let h = pb.height();
            let stride_opt = pb.stride().get(0).copied();
            // If stride equals w*4, it's tightly packed
            let rgb = if let Some(stride) = stride_opt {
                if stride as usize == w * 4 {
                    let mut rgba = vec![];
                    scrap::convert(&pb, scrap::Pixfmt::RGBA, &mut rgba)?;
                    rgba
                } else {
                    // handle non-tight stride
                    let mut rgba = vec![0u8; w * h * 4];
                    let data = pb.data();
                    let s = stride as usize;
                    let mut pos = 0usize;
                    for y in 0..h {
                        for x in 0..w {
                            let i = s * y + 4 * x;
                            rgba[pos] = data[i + 2];
                            rgba[pos + 1] = data[i + 1];
                            rgba[pos + 2] = data[i];
                            rgba[pos + 3] = data[i + 3];
                            pos += 4;
                        }
                    }
                    rgba
                }
            } else {
                let mut rgba = vec![];
                scrap::convert(&pb, scrap::Pixfmt::RGBA, &mut rgba)?;
                rgba
            };

            use image::{ImageEncoder, RgbaImage, ImageBuffer};
            let mut img: RgbaImage = ImageBuffer::from_raw(w as u32, h as u32, rgb)
                .ok_or("from_raw failed")?;
            if scale > 0.0 && (scale - 1.0).abs() > std::f32::EPSILON {
                use image::imageops::FilterType;
                let new_w = ((w as f32) * scale).max(1.0) as u32;
                let new_h = ((h as f32) * scale).max(1.0) as u32;
                img = image::imageops::resize(&img, new_w, new_h, FilterType::Triangle);
            }
            // encode to jpeg
            let mut out: Vec<u8> = vec![];
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode(
                &img.into_raw(),
                w as u32,
                h as u32,
                image::ColorType::Rgba8,
            )?;
            Ok(out)
        }
        scrap::Frame::Texture(_) => Err("Texture frame not supported in simple ws server".into()),
    }
}

async fn process_incoming_cmd(v: &Value) -> Result<(), String> {
    if let Some(t) = v.get("type").and_then(|x| x.as_str()) {
        match t {
            "mouse" => {
                let x = v.get("x").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
                let y = v.get("y").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
                let action = v.get("action").and_then(|x| x.as_str()).unwrap_or("move");
                let button = v.get("button").and_then(|x| x.as_str()).unwrap_or("");
                let mut mask = 0;
                let mtype = match action {
                    "move" => MOUSE_TYPE_MOVE,
                    "down" => MOUSE_TYPE_DOWN,
                    "up" => MOUSE_TYPE_UP,
                    "wheel" => MOUSE_TYPE_WHEEL,
                    _ => MOUSE_TYPE_MOVE,
                };
                mask |= mtype;
                let btn = match button {
                    "left" => MOUSE_BUTTON_LEFT,
                    "right" => MOUSE_BUTTON_RIGHT,
                    "middle" => MOUSE_BUTTON_WHEEL,
                    "back" => MOUSE_BUTTON_BACK,
                    "forward" => MOUSE_BUTTON_FORWARD,
                    _ => 0,
                };
                mask |= btn << 3;
                let alt = v.get("alt").and_then(|x| x.as_bool()).unwrap_or(false);
                let ctrl = v.get("ctrl").and_then(|x| x.as_bool()).unwrap_or(false);
                let shift = v.get("shift").and_then(|x| x.as_bool()).unwrap_or(false);
                let cmd = v.get("meta").and_then(|x| x.as_bool()).unwrap_or(false);

                let mut evt = MouseEvent::default();
                evt.mask = mask;
                evt.x = x;
                evt.y = y;
                if alt {
                    evt.modifiers.push(ControlKey::Alt.into());
                }
                if ctrl {
                    evt.modifiers.push(ControlKey::Control.into());
                }
                if shift {
                    evt.modifiers.push(ControlKey::Shift.into());
                }
                if cmd {
                    evt.modifiers.push(ControlKey::Meta.into());
                }
                // simulate as -1 conn
                input_service::handle_mouse(&evt, -1, "".to_string(), 0, true, false);
                Ok(())
            }
            "key" => {
                let down = v.get("down").and_then(|x| x.as_bool()).unwrap_or(false);
                if let Some(k) = v.get("key") {
                    if let Some(s) = k.as_str() {
                        // Try to map a single character to chr
                        let mut kv = KeyEvent::new();
                        kv.mode = KeyboardMode::Legacy.into();
                        if s.len() == 1 {
                            kv.chr = s.chars().next().unwrap() as i32;
                            kv.down = down;
                        } else {
                            // map common control names
                            match s {
                                "Enter" => {
                                    kv.set_control_key(ControlKey::Return);
                                    kv.down = down;
                                }
                                "Backspace" => {
                                    kv.set_control_key(ControlKey::Backspace);
                                    kv.down = down;
                                }
                                "Tab" => {
                                    kv.set_control_key(ControlKey::Tab);
                                    kv.down = down;
                                }
                                "Escape" | "Esc" => {
                                    kv.set_control_key(ControlKey::Escape);
                                    kv.down = down;
                                }
                                "Space" => {
                                    kv.set_control_key(ControlKey::Space);
                                    kv.down = down;
                                }
                                "ArrowLeft" => {
                                    kv.set_control_key(ControlKey::LeftArrow);
                                    kv.down = down;
                                }
                                "ArrowRight" => {
                                    kv.set_control_key(ControlKey::RightArrow);
                                    kv.down = down;
                                }
                                "ArrowUp" => {
                                    kv.set_control_key(ControlKey::UpArrow);
                                    kv.down = down;
                                }
                                "ArrowDown" => {
                                    kv.set_control_key(ControlKey::DownArrow);
                                    kv.down = down;
                                }
                                "Delete" => {
                                    kv.set_control_key(ControlKey::Delete);
                                    kv.down = down;
                                }
                                "Home" => {
                                    kv.set_control_key(ControlKey::Home);
                                    kv.down = down;
                                }
                                "End" => {
                                    kv.set_control_key(ControlKey::End);
                                    kv.down = down;
                                }
                                "PageUp" => {
                                    kv.set_control_key(ControlKey::PageUp);
                                    kv.down = down;
                                }
                                "PageDown" => {
                                    kv.set_control_key(ControlKey::PageDown);
                                    kv.down = down;
                                }
                                _ => {
                                    // unknown multi-key string, ignore
                                }
                            }
                        }
                        input_service::handle_key(&kv);
                    }
                }
                Ok(())
            }
            _ => Err(format!("Unknown type: {}", t)),
        }
    } else {
        Err("Missing type".to_string())
    }
}
