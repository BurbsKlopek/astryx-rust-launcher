use crate::bridge;
use crate::weather::{validate_image_header, MAX_WALLPAPER_BYTES};
use crate::web_server::{
    cleanup_prefixed_files, is_allowed_host, is_lan_peer_ip, is_safe_http_url, normalize_ip,
    now_millis_stamp, read_body_chunked, read_line_limited, sanitize_log_str,
    write_atomic_cache_file, ConnGuard, ConnTracker,
};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const AIRPLAY_VIDEO_PORT: u16 = 7000;
pub const AIRPLAY_AUDIO_PORT: u16 = 5000;
const MAX_AIRPLAY_HTTP_CONNS: usize = 8;
const MAX_RAOP_CONNS: usize = 8;
const MAX_CONNS_PER_IP: usize = 4;
const MAX_AIRPLAY_HEADERS: usize = 64;
const MAX_AIRPLAY_LINE_BYTES: usize = 8192;
const AIRPLAY_SEC_HEADERS: &str = "X-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\n";

static RAOP_SEQ: AtomicU64 = AtomicU64::new(1);

fn sanitize_cseq(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(12)
        .collect();
    if clean.is_empty() {
        "1".to_string()
    } else {
        clean
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn generate_session_id() -> String {
    let mut bytes = [0u8; 8];
    let ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !ok {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let seq = RAOP_SEQ.fetch_add(1, Ordering::Relaxed);
        let val = nanos ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (std::process::id() as u64);
        bytes = val.to_be_bytes();
    }
    let mut out = String::with_capacity(16);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct AirPlayStatus {
    pub running: bool,
    pub nsd_ok: bool,
    pub device_name: String,
    #[allow(dead_code)]
    pub device_id: String,
    pub audio_active: bool,
    pub video_active: bool,
    pub photo_active: bool,
    pub now_playing_title: String,
    pub now_playing_artist: String,
    pub client_ip: String,
    pub last_event: String,
}

struct ActiveRaopSession {
    session_id: String,
    client_ip: IpAddr,
    stop: Arc<AtomicBool>,
    last_activity_ms: Arc<AtomicU64>,
}

static GLOBAL_RAOP_SESSION: OnceLock<Arc<Mutex<Option<ActiveRaopSession>>>> = OnceLock::new();

fn global_raop_session() -> Arc<Mutex<Option<ActiveRaopSession>>> {
    Arc::clone(GLOBAL_RAOP_SESSION.get_or_init(|| Arc::new(Mutex::new(None))))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn stop_active_audio_session() {
    let sess = global_raop_session();
    if let Ok(mut guard) = sess.lock() {
        if let Some(cur) = guard.take() {
            cur.stop.store(true, Ordering::SeqCst);
        }
    }
    bridge::airplay_audio_stop();
}

pub struct AirPlayController {
    stop_flag: Arc<AtomicBool>,
    status: Arc<Mutex<AirPlayStatus>>,
    worker_handles: Vec<JoinHandle<()>>,
}

impl Default for AirPlayController {
    fn default() -> Self {
        Self::new()
    }
}

impl AirPlayController {
    pub fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Mutex::new(AirPlayStatus::default())),
            worker_handles: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> AirPlayStatus {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn start(
        &mut self,
        device_name: &str,
        cache_dir: String,
        ctx: egui::Context,
        video_enabled: bool,
        local_ip: String,
    ) {
        self.stop();

        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = stop.clone();

        let clean_name: String = if device_name.trim().is_empty() {
            "Manticore TV".to_string()
        } else {
            sanitize_log_str(device_name.trim(), 48)
        };
        let device_id = bridge::get_airplay_device_id();

        if let Ok(mut st) = self.status.lock() {
            *st = AirPlayStatus {
                running: true,
                nsd_ok: false,
                device_name: clean_name.clone(),
                device_id: device_id.clone(),
                last_event: "Starting AirPlay...".to_string(),
                ..Default::default()
            };
        }

        // Only spawn AirPlay HTTP video/photo server (:7000) when explicitly opted in
        if video_enabled {
            let stop_v = stop.clone();
            let st_v = self.status.clone();
            let dev_id_v = device_id.clone();
            let cache_v = cache_dir;
            let ctx_v = ctx.clone();
            let ip_v = local_ip;
            self.worker_handles.push(std::thread::spawn(move || {
                run_airplay_video_server(stop_v, st_v, dev_id_v, cache_v, ctx_v, ip_v);
            }));
        }

        // Spawn RAOP Audio RTSP server on port 5000
        let stop_a = stop.clone();
        let st_a = self.status.clone();
        let ctx_a = ctx.clone();
        self.worker_handles.push(std::thread::spawn(move || {
            run_raop_audio_server(stop_a, st_a, ctx_a);
        }));

        // Advertise _raop._tcp via Android NsdManager on a background thread
        let st_n = self.status.clone();
        let ctx_n = ctx;
        self.worker_handles.push(std::thread::spawn(move || {
            let ok = bridge::start_airplay_nsd(
                &clean_name,
                &device_id,
                if video_enabled { AIRPLAY_VIDEO_PORT as i32 } else { 0 },
                AIRPLAY_AUDIO_PORT as i32,
            );
            if let Ok(mut st) = st_n.lock() {
                st.nsd_ok = ok;
                st.last_event = if ok {
                    format!("Advertising AirPlay Audio \"{clean_name}\" on :{AIRPLAY_AUDIO_PORT}")
                } else {
                    "mDNS advertisement unavailable".to_string()
                };
            }
            ctx_n.request_repaint();
        }));
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        stop_active_audio_session();
        bridge::stop_airplay_nsd();
        for h in self.worker_handles.drain(..) {
            let _ = h.join();
        }
        if let Ok(mut st) = self.status.lock() {
            st.running = false;
            st.nsd_ok = false;
            st.audio_active = false;
            st.video_active = false;
            st.photo_active = false;
            st.last_event = "Stopped".to_string();
        }
    }
}

impl Drop for AirPlayController {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bind_with_retry(port: u16, stop: &AtomicBool) -> Option<TcpListener> {
    for _ in 0..8 {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        match TcpListener::bind(("::", port)).or_else(|_| TcpListener::bind(("0.0.0.0", port))) {
            Ok(l) => {
                let _ = l.set_nonblocking(true);
                if let Ok(addr) = l.local_addr() {
                    log::info!("AirPlay TCP bound on {addr}");
                }
                return Some(l);
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }
    None
}

fn bind_udp_dual_stack() -> Option<UdpSocket> {
    UdpSocket::bind(("::", 0))
        .or_else(|_| UdpSocket::bind(("0.0.0.0", 0)))
        .ok()
}

fn run_airplay_video_server(
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<AirPlayStatus>>,
    device_id: String,
    cache_dir: String,
    ctx: egui::Context,
    local_ip: String,
) {
    let listener = match bind_with_retry(AIRPLAY_VIDEO_PORT, &stop) {
        Some(l) => l,
        None => {
            log::warn!("AirPlay Video HTTP failed to bind port {AIRPLAY_VIDEO_PORT}");
            if let Ok(mut st) = status.lock() {
                st.last_event = format!("Port {AIRPLAY_VIDEO_PORT} bind failed");
            }
            return;
        }
    };
    log::info!("Manticore AirPlay Video/Photo server listening on port {AIRPLAY_VIDEO_PORT}");

    let tracker = Arc::new(Mutex::new(ConnTracker::default()));
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, addr)) => {
                let peer_ip = normalize_ip(addr.ip());
                if !is_lan_peer_ip(peer_ip, false) {
                    drop(stream);
                    continue;
                }
                let Some(guard) =
                    ConnGuard::try_acquire(&tracker, peer_ip, MAX_AIRPLAY_HTTP_CONNS, MAX_CONNS_PER_IP)
                else {
                    drop(stream);
                    continue;
                };
                let stop_c = stop.clone();
                let st_c = status.clone();
                let id_c = device_id.clone();
                let cache_c = cache_dir.clone();
                let ctx_c = ctx.clone();
                let lip_c = local_ip.clone();
                let ip_str = peer_ip.to_string();
                std::thread::spawn(move || {
                    let _guard = guard;
                    handle_airplay_http_conn(
                        stream, &ip_str, &lip_c, &stop_c, &st_c, &id_c, &cache_c, &ctx_c,
                    );
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }
}

fn airplay_http_body_cap(method: &str, path: &str) -> (usize, Duration) {
    match (method, path) {
        ("PUT", "/photo") => (MAX_WALLPAPER_BYTES, Duration::from_secs(30)),
        ("POST", "/play") => (64 * 1024, Duration::from_secs(15)),
        _ => (4096, Duration::from_secs(15)),
    }
}

fn handle_airplay_http_conn(
    mut stream: TcpStream,
    client_ip: &str,
    local_ip: &str,
    stop: &AtomicBool,
    status: &Arc<Mutex<AirPlayStatus>>,
    device_id: &str,
    cache_dir: &str,
    ctx: &egui::Context,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut empty_lines = 0usize;
    while !stop.load(Ordering::SeqCst) {
        let hdr_deadline = Instant::now() + Duration::from_secs(15);
        let Some(req_line) = read_line_limited(&mut reader, &stream, MAX_AIRPLAY_LINE_BYTES, hdr_deadline) else {
            break;
        };
        let req_trimmed = req_line.trim();
        if req_trimmed.is_empty() {
            empty_lines += 1;
            if empty_lines > 3 {
                break;
            }
            continue;
        }
        empty_lines = 0;

        let mut parts = req_trimmed.split_whitespace();
        let method = parts.next().unwrap_or("GET").to_string();
        let raw_target = parts.next().unwrap_or("/");
        let http_version = parts.next().unwrap_or("HTTP/1.1");
        let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));
        log::info!(
            "AirPlay HTTP {} {} from {}",
            sanitize_log_str(&method, 16),
            sanitize_log_str(path, 64),
            client_ip
        );

        let mut content_len_seen = false;
        let mut content_len: usize = 0;
        let mut invalid_framing = false;
        let mut close_conn = false;
        let mut host_seen = false;
        let mut host_hdr = String::new();
        let mut browser_origin_hdr = false;
        let mut hdr_count = 0usize;

        loop {
            let Some(hdr) = read_line_limited(&mut reader, &stream, MAX_AIRPLAY_LINE_BYTES, hdr_deadline) else {
                return;
            };
            let h = hdr.trim();
            if h.is_empty() {
                break;
            }
            hdr_count += 1;
            if hdr_count > MAX_AIRPLAY_HEADERS {
                return;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("Transfer-Encoding") {
                    invalid_framing = true;
                } else if k.eq_ignore_ascii_case("Content-Length") {
                    if content_len_seen {
                        invalid_framing = true;
                    }
                    content_len_seen = true;
                    match v.trim().parse::<usize>() {
                        Ok(n) => content_len = n,
                        Err(_) => invalid_framing = true,
                    }
                } else if k.eq_ignore_ascii_case("Connection")
                    && v.trim().eq_ignore_ascii_case("close")
                {
                    close_conn = true;
                } else if k.eq_ignore_ascii_case("Host") {
                    if host_seen {
                        invalid_framing = true;
                    }
                    host_seen = true;
                    host_hdr = v.trim().to_string();
                } else if k.eq_ignore_ascii_case("Origin")
                    || k.eq_ignore_ascii_case("Referer")
                    || k.eq_ignore_ascii_case("Sec-Fetch-Site")
                {
                    browser_origin_hdr = true;
                }
            }
        }

        if invalid_framing {
            send_http(&mut stream, "400 Bad Request", "text/plain", b"Invalid request framing", true);
            break;
        }
        if browser_origin_hdr {
            send_http(&mut stream, "403 Forbidden", "text/plain", b"Cross-origin requests disallowed", true);
            break;
        }
        if host_hdr.is_empty() {
            if http_version.eq_ignore_ascii_case("HTTP/1.1") {
                send_http(&mut stream, "400 Bad Request", "text/plain", b"Missing Host header", true);
                break;
            }
        } else if !is_allowed_host(&host_hdr, local_ip, AIRPLAY_VIDEO_PORT, false) {
            send_http(&mut stream, "403 Forbidden", "text/plain", b"Untrusted Host header", true);
            break;
        }

        let (cap, body_dur) = airplay_http_body_cap(&method, path);
        if content_len > cap {
            send_http(&mut stream, "413 Payload Too Large", "text/plain", b"Payload Too Large", true);
            break;
        }

        let body_deadline = Instant::now() + body_dur;
        let Some(body) = read_body_chunked(&mut reader, &stream, content_len, body_deadline) else {
            break;
        };

        match (method.as_str(), path) {
            ("GET", "/server-info") | ("GET", "/info") => {
                let esc_id = xml_escape(device_id);
                let plist = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>deviceid</key><string>{esc_id}</string>\n\
  <key>features</key><integer>59</integer>\n\
  <key>macAddress</key><string>{esc_id}</string>\n\
  <key>model</key><string>AppleTV3,2</string>\n\
  <key>protovers</key><string>1.0</string>\n\
  <key>srcvers</key><string>220.68</string>\n\
</dict>\n\
</plist>\n"
                );
                send_http(&mut stream, "200 OK", "text/x-apple-plist+xml", plist.as_bytes(), close_conn);
            }
            ("POST", "/play") => {
                let snap = bridge::get_cast_playback();
                if snap.active && snap.source != "AirPlay" {
                    send_http(&mut stream, "409 Conflict", "text/plain", b"Active non-AirPlay session", close_conn);
                } else {
                    let (url, start_pos) = parse_airplay_play_body(&body);
                    if url.is_empty() {
                        send_http(&mut stream, "400 Bad Request", "text/plain", b"Missing Content-Location", close_conn);
                    } else if !is_safe_http_url(&url) {
                        send_http(&mut stream, "400 Bad Request", "text/plain", b"Invalid Content-Location URL", close_conn);
                    } else {
                        let title = extract_title_from_url(&url);
                        let ok = bridge::cast_play_video(&url, &title, "AirPlay", start_pos);
                        if let Ok(mut st) = status.lock() {
                            st.video_active = ok;
                            st.photo_active = false;
                            st.now_playing_title = title.clone();
                            st.client_ip = client_ip.to_string();
                            st.last_event = if ok {
                                format!("Playing video from {client_ip}")
                            } else {
                                "Failed to start video player".to_string()
                            };
                        }
                        ctx.request_repaint();
                        send_http(&mut stream, "200 OK", "text/parameters", b"", close_conn);
                    }
                }
            }
            ("POST", "/rate") => {
                let snap = bridge::get_cast_playback();
                if snap.active && snap.source != "AirPlay" {
                    send_http(&mut stream, "409 Conflict", "text/plain", b"Active non-AirPlay session", close_conn);
                } else if let Some(rate) = query_param(query, "value")
                    .and_then(|v| v.parse::<f32>().ok())
                    .filter(|r| r.is_finite())
                {
                    let clamped_rate = rate.clamp(0.0, 2.0);
                    bridge::cast_set_rate(clamped_rate);
                    if let Ok(mut st) = status.lock() {
                        st.last_event = if clamped_rate <= 0.01 {
                            "AirPlay Paused".to_string()
                        } else {
                            "AirPlay Playing".to_string()
                        };
                    }
                    ctx.request_repaint();
                    send_http(&mut stream, "200 OK", "text/parameters", b"", close_conn);
                } else {
                    send_http(&mut stream, "400 Bad Request", "text/plain", b"Invalid rate", close_conn);
                }
            }
            ("GET", "/scrub") => {
                let snap = bridge::get_cast_playback();
                let owned = !snap.active || snap.source == "AirPlay";
                let dur = if owned { snap.duration_sec.max(0.0) } else { 0.0 };
                let pos = if owned { snap.position_sec.max(0.0) } else { 0.0 };
                let resp = format!("duration: {dur:.6}\nposition: {pos:.6}\n");
                send_http(&mut stream, "200 OK", "text/parameters", resp.as_bytes(), close_conn);
            }
            ("POST", "/scrub") => {
                let snap = bridge::get_cast_playback();
                if snap.active && snap.source != "AirPlay" {
                    send_http(&mut stream, "409 Conflict", "text/plain", b"Active non-AirPlay session", close_conn);
                } else if let Some(pos) = query_param(query, "position")
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|p| p.is_finite() && *p >= 0.0)
                {
                    bridge::cast_seek(pos);
                    send_http(&mut stream, "200 OK", "text/parameters", b"", close_conn);
                } else {
                    send_http(&mut stream, "400 Bad Request", "text/plain", b"Invalid position", close_conn);
                }
            }
            ("POST", "/stop") => {
                let snap = bridge::get_cast_playback();
                if snap.active && snap.source != "AirPlay" {
                    send_http(&mut stream, "409 Conflict", "text/plain", b"Active non-AirPlay session", close_conn);
                } else {
                    bridge::cast_stop();
                    cleanup_prefixed_files(cache_dir, "airplay_photo", None);
                    if let Ok(mut st) = status.lock() {
                        st.video_active = false;
                        st.photo_active = false;
                        st.now_playing_title.clear();
                        st.last_event = "AirPlay Stopped".to_string();
                    }
                    ctx.request_repaint();
                    send_http(&mut stream, "200 OK", "text/parameters", b"", close_conn);
                }
            }
            ("PUT", "/photo") => {
                let snap = bridge::get_cast_playback();
                if snap.active && snap.source != "AirPlay" {
                    send_http(&mut stream, "409 Conflict", "text/plain", b"Active non-AirPlay session", close_conn);
                } else if body.len() < 32 {
                    send_http(&mut stream, "400 Bad Request", "text/plain", b"Empty photo", close_conn);
                } else if let Err(msg) = validate_image_header(&body) {
                    send_http(&mut stream, "400 Bad Request", "text/plain", msg.as_bytes(), close_conn);
                } else {
                    let fname = format!("airplay_photo_{}.img", now_millis_stamp());
                    if let Some(p) = write_atomic_cache_file(cache_dir, &fname, &body) {
                        cleanup_prefixed_files(cache_dir, "airplay_photo", Some(&fname));
                        let path_str = p.to_string_lossy().to_string();
                        if bridge::cast_show_photo(&path_str, "AirPlay") {
                            if let Ok(mut st) = status.lock() {
                                st.photo_active = true;
                                st.video_active = false;
                                st.now_playing_title = "AirPlay Photo".to_string();
                                st.client_ip = client_ip.to_string();
                                st.last_event = format!("Displaying photo from {client_ip}");
                            }
                            ctx.request_repaint();
                            send_http(&mut stream, "200 OK", "text/parameters", b"", close_conn);
                        } else {
                            let _ = fs::remove_file(&p);
                            send_http(&mut stream, "500 Internal Server Error", "text/plain", b"Photo failed", close_conn);
                        }
                    } else {
                        send_http(&mut stream, "500 Internal Server Error", "text/plain", b"Photo failed", close_conn);
                    }
                }
            }
            ("GET", "/playback-info") => {
                let snap = bridge::get_cast_playback();
                let visible = snap.active && snap.source == "AirPlay";
                let dur = if visible { snap.duration_sec.max(0.0) } else { 0.0 };
                let pos = if visible { snap.position_sec.max(0.0) } else { 0.0 };
                let rate = if visible && snap.is_playing { 1.0 } else { 0.0 };
                let ready = if visible { "true" } else { "false" };
                let plist = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>duration</key><real>{dur:.3}</real>\n\
  <key>position</key><real>{pos:.3}</real>\n\
  <key>rate</key><real>{rate:.1}</real>\n\
  <key>readyToPlay</key><{ready}/>\n\
  <key>playbackBufferEmpty</key><false/>\n\
  <key>playbackBufferFull</key><true/>\n\
  <key>playbackLikelyToKeepUp</key><true/>\n\
  <key>loadedTimeRanges</key>\n\
  <array><dict><key>duration</key><real>{dur:.3}</real><key>start</key><real>0.0</real></dict></array>\n\
  <key>seekableTimeRanges</key>\n\
  <array><dict><key>duration</key><real>{dur:.3}</real><key>start</key><real>0.0</real></dict></array>\n\
</dict>\n\
</plist>\n"
                );
                send_http(&mut stream, "200 OK", "text/x-apple-plist+xml", plist.as_bytes(), close_conn);
            }
            ("POST", "/reverse") => {
                let hdr = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: PTTH/1.0\r\nConnection: Upgrade\r\n\r\n";
                let _ = stream.write_all(hdr.as_bytes());
                break;
            }
            ("PUT", "/setProperty") | ("POST", "/getProperty") => {
                let empty_plist = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict/></plist>\n";
                send_http(&mut stream, "200 OK", "text/x-apple-plist+xml", empty_plist.as_bytes(), close_conn);
            }
            _ => {
                send_http(&mut stream, "404 Not Found", "text/plain", b"Not Found", close_conn);
            }
        }

        if close_conn {
            break;
        }
    }
}

fn send_http(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8], close_conn: bool) {
    let conn = if close_conn { "close" } else { "keep-alive" };
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n{AIRPLAY_SEC_HEADERS}Content-Length: {}\r\nConnection: {conn}\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn sanitize_finite_pos(val: f64) -> f64 {
    if val.is_finite() && val >= 0.0 {
        val
    } else {
        0.0
    }
}

fn parse_airplay_play_body(body: &[u8]) -> (String, f64) {
    let text = String::from_utf8_lossy(body);
    let mut url = String::new();
    let mut start_pos = 0.0_f64;

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("Content-Location") {
                url = v.trim().to_string();
            } else if key.eq_ignore_ascii_case("Start-Position") {
                if let Ok(p) = v.trim().parse::<f64>() {
                    start_pos = sanitize_finite_pos(p);
                }
            }
        }
    }

    if url.is_empty() {
        if let Some(val) = extract_xml_plist_value(&text, "Content-Location", "string") {
            url = val;
        }
        if let Some(pos_str) = extract_xml_plist_value(&text, "Start-Position", "real")
            .or_else(|| extract_xml_plist_value(&text, "Start-Position", "integer"))
        {
            if let Ok(p) = pos_str.parse::<f64>() {
                start_pos = sanitize_finite_pos(p);
            }
        }
    }

    if url.is_empty() {
        for scheme in ["https://", "http://"] {
            if let Some(idx) = text.find(scheme) {
                let slice = &text[idx..];
                let end = slice
                    .find(|c: char| c.is_control() || c.is_whitespace() || c == '<' || c == '"')
                    .unwrap_or(slice.len());
                url = slice[..end].to_string();
                break;
            }
        }
    }

    (url, sanitize_finite_pos(start_pos))
}

fn extract_xml_plist_value(xml: &str, key: &str, tag: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let pos = xml.find(&needle)?;
    let rest = &xml[pos + needle.len()..];
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = rest.find(&open)? + open.len();
    let e = rest[s..].find(&close)?;
    let unescaped = rest[s..s + e]
        .trim()
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    Some(unescaped)
}

fn extract_title_from_url(url: &str) -> String {
    let no_q = url.split('?').next().unwrap_or(url);
    let seg = no_q.rsplit('/').next().unwrap_or("").trim();
    if seg.is_empty() || seg.len() > 48 {
        "AirPlay Video".to_string()
    } else {
        sanitize_log_str(seg, 48)
    }
}

// =========================================================================
// RAOP AirPlay Audio RTSP + RTP PCM Receiver (Port 5000)
// =========================================================================

fn run_raop_audio_server(
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<AirPlayStatus>>,
    ctx: egui::Context,
) {
    let listener = match bind_with_retry(AIRPLAY_AUDIO_PORT, &stop) {
        Some(l) => l,
        None => {
            log::warn!("AirPlay RAOP Audio failed to bind port {AIRPLAY_AUDIO_PORT}");
            return;
        }
    };
    log::info!("Manticore AirPlay RAOP Audio server listening on port {AIRPLAY_AUDIO_PORT}");

    let tracker = Arc::new(Mutex::new(ConnTracker::default()));
    let active_session = global_raop_session();

    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, addr)) => {
                let peer_ip = normalize_ip(addr.ip());
                if !is_lan_peer_ip(peer_ip, false) {
                    drop(stream);
                    continue;
                }
                let Some(guard) =
                    ConnGuard::try_acquire(&tracker, peer_ip, MAX_RAOP_CONNS, MAX_CONNS_PER_IP)
                else {
                    drop(stream);
                    continue;
                };
                let stop_c = stop.clone();
                let st_c = status.clone();
                let ctx_c = ctx.clone();
                let sess_c = Arc::clone(&active_session);
                std::thread::spawn(move || {
                    let _guard = guard;
                    handle_raop_rtsp_conn(stream, peer_ip, stop_c, &st_c, &sess_c, &ctx_c);
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }
}

fn rtsp_body_cap(method: &str) -> usize {
    match method {
        "SET_PARAMETER" => 64 * 1024,
        "ANNOUNCE" => 16 * 1024,
        _ => 8 * 1024,
    }
}

fn read_rtsp_req_line_polling<R: BufRead>(
    reader: &mut R,
    stream: &TcpStream,
    global_stop: &AtomicBool,
    setup_stop: &Option<Arc<AtomicBool>>,
    last_activity_ms: &Option<Arc<AtomicU64>>,
) -> Option<String> {
    let idle_start = Instant::now();
    let mut buf = Vec::with_capacity(256);
    loop {
        if global_stop.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(ref s) = setup_stop {
            if s.load(Ordering::SeqCst) {
                return None;
            }
        }
        if let Some(ref act) = last_activity_ms {
            // Keep active audio streaming sessions alive indefinitely while RTP packets flow;
            // tear down after 180s with neither RTSP nor RTP audio activity.
            let last = act.load(Ordering::Acquire);
            if now_epoch_ms().saturating_sub(last) > 180_000 {
                return None;
            }
        } else if idle_start.elapsed() >= Duration::from_secs(25) {
            return None;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        match reader
            .by_ref()
            .take((MAX_AIRPLAY_LINE_BYTES.saturating_sub(buf.len()) + 1) as u64)
            .read_until(b'\n', &mut buf)
        {
            Ok(0) => return None,
            Ok(_) => {
                if buf.len() > MAX_AIRPLAY_LINE_BYTES {
                    return None;
                }
                if buf.ends_with(b"\n") {
                    return Some(String::from_utf8_lossy(&buf).into_owned());
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return None,
        }
    }
}

fn stop_and_join_workers(
    setup_stop: &mut Option<Arc<AtomicBool>>,
    workers: &mut Vec<JoinHandle<()>>,
) {
    if let Some(s) = setup_stop.take() {
        s.store(true, Ordering::SeqCst);
    }
    for h in workers.drain(..) {
        let _ = h.join();
    }
}

fn handle_raop_rtsp_conn(
    mut stream: TcpStream,
    peer_ip: IpAddr,
    global_stop: Arc<AtomicBool>,
    status: &Arc<Mutex<AirPlayStatus>>,
    active_session: &Arc<Mutex<Option<ActiveRaopSession>>>,
    ctx: &egui::Context,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let client_ip_str = peer_ip.to_string();
    let mut owned_session_id: Option<String> = None;
    let mut setup_stop: Option<Arc<AtomicBool>> = None;
    let mut session_activity_ms: Option<Arc<AtomicU64>> = None;
    let mut udp_workers: Vec<JoinHandle<()>> = Vec::new();
    let mut empty_lines = 0usize;

    while !global_stop.load(Ordering::SeqCst) {
        if let Some(ref s) = setup_stop {
            if s.load(Ordering::SeqCst) {
                break;
            }
        }
        let Some(req_line) = read_rtsp_req_line_polling(
            &mut reader,
            &stream,
            &global_stop,
            &setup_stop,
            &session_activity_ms,
        ) else {
            break;
        };
        if let Some(ref act) = session_activity_ms {
            act.store(now_epoch_ms(), Ordering::Release);
        }
        let req_deadline = Instant::now() + Duration::from_secs(25);
        let req_trimmed = req_line.trim();
        if req_trimmed.is_empty() {
            empty_lines += 1;
            if empty_lines > 3 {
                break;
            }
            continue;
        }
        empty_lines = 0;

        let mut req_parts = req_trimmed.split_whitespace();
        let method = req_parts.next().unwrap_or("");
        let uri = req_parts.next().unwrap_or("*");

        let mut cseq_seen = false;
        let mut cseq = String::from("1");
        let mut content_len_seen = false;
        let mut content_len: usize = 0;
        let mut invalid_framing = false;
        let mut content_type = String::new();
        let mut has_challenge = false;
        let mut transport_req = String::new();
        let mut session_seen = false;
        let mut req_session = String::new();
        let mut hdr_count = 0usize;

        loop {
            let Some(hdr) = read_line_limited(&mut reader, &stream, MAX_AIRPLAY_LINE_BYTES, req_deadline) else {
                invalid_framing = true;
                break;
            };
            let h = hdr.trim();
            if h.is_empty() {
                break;
            }
            hdr_count += 1;
            if hdr_count > MAX_AIRPLAY_HEADERS {
                invalid_framing = true;
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("CSeq") {
                    if cseq_seen {
                        invalid_framing = true;
                    }
                    cseq_seen = true;
                    cseq = sanitize_cseq(v);
                } else if k.eq_ignore_ascii_case("Transfer-Encoding") {
                    invalid_framing = true;
                } else if k.eq_ignore_ascii_case("Content-Length") {
                    if content_len_seen {
                        invalid_framing = true;
                    }
                    content_len_seen = true;
                    match v.trim().parse::<usize>() {
                        Ok(n) => content_len = n,
                        Err(_) => invalid_framing = true,
                    }
                } else if k.eq_ignore_ascii_case("Content-Type") {
                    content_type = v.trim().to_string();
                } else if k.eq_ignore_ascii_case("Apple-Challenge") {
                    has_challenge = true;
                } else if k.eq_ignore_ascii_case("Transport") {
                    transport_req = v.trim().to_string();
                } else if k.eq_ignore_ascii_case("Session") {
                    if session_seen {
                        invalid_framing = true;
                    }
                    session_seen = true;
                    req_session = v.trim().to_string();
                }
            }
        }

        if invalid_framing {
            send_rtsp_status(&mut stream, "400 Bad Request", &cseq, &[], &[]);
            break;
        }
        if content_len > rtsp_body_cap(method) {
            send_rtsp_status(&mut stream, "413 Request Entity Too Large", &cseq, &[], &[]);
            break;
        }
        let Some(body) = read_body_chunked(&mut reader, &stream, content_len, req_deadline) else {
            break;
        };

        log::info!(
            "AirPlay RTSP {} {} from {} (cseq={}, challenge={}, transport={})",
            sanitize_log_str(method, 16),
            sanitize_log_str(uri, 64),
            client_ip_str,
            cseq,
            has_challenge,
            sanitize_log_str(&transport_req, 96)
        );

        let verify_session = |owned: &Option<String>, hdr_sess: &str| -> bool {
            let Some(ref my_id) = owned else {
                return false;
            };
            hdr_sess.is_empty() || hdr_sess == my_id
        };

        match method {
            "OPTIONS" => {
                send_rtsp(
                    &mut stream,
                    &cseq,
                    &[
                        (
                            "Public",
                            "ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER",
                        ),
                        ("Audio-Jack-Status", "connected; type=analog"),
                    ],
                );
            }
            "ANNOUNCE" => {
                if let Ok(mut st) = status.lock() {
                    st.client_ip = client_ip_str.clone();
                    st.last_event = format!("AirPlay Audio handshake from {client_ip_str}");
                }
                send_rtsp(&mut stream, &cseq, &[]);
            }
            "SETUP" => {
                // Stop and join any prior SETUP workers on this connection before spawning replacements
                stop_and_join_workers(&mut setup_stop, &mut udp_workers);

                let now_ms = now_epoch_ms();
                let new_sess_id = generate_session_id();
                let new_stop = Arc::new(AtomicBool::new(false));
                let new_activity = Arc::new(AtomicU64::new(now_ms));

                let (Some(audio_udp), Some(ctrl_udp), Some(timing_udp)) = (
                    bind_udp_dual_stack(),
                    bind_udp_dual_stack(),
                    bind_udp_dual_stack(),
                ) else {
                    send_rtsp_status(&mut stream, "500 Internal Server Error", &cseq, &[], &[]);
                    continue;
                };
                let (Ok(a_addr), Ok(c_addr), Ok(t_addr)) = (
                    audio_udp.local_addr(),
                    ctrl_udp.local_addr(),
                    timing_udp.local_addr(),
                ) else {
                    send_rtsp_status(&mut stream, "500 Internal Server Error", &cseq, &[], &[]);
                    continue;
                };
                let audio_port = a_addr.port();
                let ctrl_port = c_addr.port();
                let timing_port = t_addr.port();

                // Check active RAOP session ownership across connections (allow preemption after 20s idle)
                let mut busy_other = false;
                if let Ok(mut guard) = active_session.lock() {
                    if let Some(ref cur) = *guard {
                        let idle_ms = now_ms.saturating_sub(cur.last_activity_ms.load(Ordering::Acquire));
                        if cur.client_ip != peer_ip
                            && !cur.stop.load(Ordering::SeqCst)
                            && idle_ms < 20_000
                        {
                            busy_other = true;
                        } else {
                            cur.stop.store(true, Ordering::SeqCst);
                        }
                    }
                    if !busy_other {
                        *guard = Some(ActiveRaopSession {
                            session_id: new_sess_id.clone(),
                            client_ip: peer_ip,
                            stop: Arc::clone(&new_stop),
                            last_activity_ms: Arc::clone(&new_activity),
                        });
                    }
                }
                if busy_other {
                    send_rtsp_status(&mut stream, "453 Not Enough Bandwidth", &cseq, &[], &[]);
                    continue;
                }

                owned_session_id = Some(new_sess_id.clone());
                setup_stop = Some(Arc::clone(&new_stop));
                session_activity_ms = Some(Arc::clone(&new_activity));

                bridge::airplay_audio_start(44_100, 2);
                {
                    let g_stop = Arc::clone(&global_stop);
                    let s_stop = Arc::clone(&new_stop);
                    let act_ref = Arc::clone(&new_activity);
                    udp_workers.push(std::thread::spawn(move || {
                        let _ = audio_udp.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut pkt = [0u8; 4096];
                        let mut le_pcm = Vec::with_capacity(4096);
                        let mut pinned_ssrc: Option<u32> = None;
                        let mut last_act_bump = Instant::now();
                        while !g_stop.load(Ordering::SeqCst) && !s_stop.load(Ordering::SeqCst) {
                            match audio_udp.recv_from(&mut pkt) {
                                Ok((n, src)) if normalize_ip(src.ip()) == peer_ip && n > 12 && (pkt[1] & 0x7F) == 96 => {
                                    let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                                    match pinned_ssrc {
                                        None => pinned_ssrc = Some(ssrc),
                                        Some(expected) if expected != ssrc => continue,
                                        _ => {}
                                    }
                                    if last_act_bump.elapsed() >= Duration::from_secs(1) {
                                        act_ref.store(now_epoch_ms(), Ordering::Release);
                                        last_act_bump = Instant::now();
                                    }
                                    let payload = &pkt[12..n];
                                    let even_len = payload.len() & !1;
                                    if even_len > 0 {
                                        le_pcm.clear();
                                        for chunk in payload[..even_len].chunks_exact(2) {
                                            le_pcm.push(chunk[1]);
                                            le_pcm.push(chunk[0]);
                                        }
                                        bridge::airplay_audio_write(&le_pcm);
                                    }
                                }
                                Ok(_) => {}
                                Err(ref e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                                Err(_) => break,
                            }
                        }
                    }));
                }

                {
                    let g_stop = Arc::clone(&global_stop);
                    let s_stop = Arc::clone(&new_stop);
                    udp_workers.push(std::thread::spawn(move || {
                        let _ = ctrl_udp.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut buf = [0u8; 1024];
                        while !g_stop.load(Ordering::SeqCst) && !s_stop.load(Ordering::SeqCst) {
                            match ctrl_udp.recv_from(&mut buf) {
                                Ok((_n, src)) if normalize_ip(src.ip()) == peer_ip => {}
                                Ok(_) => {}
                                Err(ref e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                                Err(_) => break,
                            }
                        }
                    }));
                }

                {
                    let g_stop = Arc::clone(&global_stop);
                    let s_stop = Arc::clone(&new_stop);
                    udp_workers.push(std::thread::spawn(move || {
                        let _ = timing_udp.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut buf = [0u8; 256];
                        while !g_stop.load(Ordering::SeqCst) && !s_stop.load(Ordering::SeqCst) {
                            match timing_udp.recv_from(&mut buf) {
                                Ok((n, peer))
                                    if normalize_ip(peer.ip()) == peer_ip
                                        && n >= 32
                                        && (buf[1] & 0x7F) == 0x52 =>
                                {
                                    let now_ntp = current_ntp_64();
                                    let mut resp = [0u8; 32];
                                    resp[0] = 0x80;
                                    resp[1] = 0xD3;
                                    resp[2] = buf[2];
                                    resp[3] = buf[3];
                                    resp[8..16].copy_from_slice(&buf[24..32]);
                                    resp[16..24].copy_from_slice(&now_ntp);
                                    resp[24..32].copy_from_slice(&now_ntp);
                                    let _ = timing_udp.send_to(&resp, peer);
                                }
                                Ok(_) => {}
                                Err(ref e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                                Err(_) => break,
                            }
                        }
                    }));
                }

                let transport_hdr = format!(
                    "RTP/AVP/UDP;unicast;mode=record;server_port={audio_port};control_port={ctrl_port};timing_port={timing_port}"
                );
                send_rtsp(
                    &mut stream,
                    &cseq,
                    &[
                        ("Transport", &transport_hdr),
                        ("Session", &new_sess_id),
                        ("Audio-Jack-Status", "connected; type=analog"),
                    ],
                );
            }
            "RECORD" => {
                if !verify_session(&owned_session_id, &req_session) {
                    send_rtsp_status(&mut stream, "454 Session Not Found", &cseq, &[], &[]);
                    continue;
                }
                if let Ok(mut st) = status.lock() {
                    st.audio_active = true;
                    st.client_ip = client_ip_str.clone();
                    st.last_event = format!("Streaming AirPlay Audio from {client_ip_str}");
                }
                ctx.request_repaint();
                send_rtsp(
                    &mut stream,
                    &cseq,
                    &[
                        ("Audio-Latency", "11025"),
                        ("Audio-Jack-Status", "connected; type=analog"),
                    ],
                );
            }
            "GET_PARAMETER" => {
                let req_txt = String::from_utf8_lossy(&body);
                if req_txt.contains("volume") {
                    let resp_body = b"volume: 0.000000\r\n";
                    send_rtsp_body(
                        &mut stream,
                        &cseq,
                        &[("Content-Type", "text/parameters")],
                        resp_body,
                    );
                } else {
                    send_rtsp(&mut stream, &cseq, &[]);
                }
            }
            "POST" => {
                send_rtsp(&mut stream, &cseq, &[]);
            }
            "GET" => {
                let dev_name = xml_escape(
                    &status
                        .lock()
                        .map(|g| g.device_name.clone())
                        .unwrap_or_else(|_| "Manticore TV".to_string()),
                );
                let plist = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>audioLatencies</key><array><dict><key>inputLatencyMicros</key><integer>0</integer><key>outputLatencyMicros</key><integer>250000</integer><key>type</key><integer>100</integer></dict></array>\n\
  <key>features</key><integer>59</integer>\n\
  <key>model</key><string>Shairport</string>\n\
  <key>name</key><string>{dev_name}</string>\n\
  <key>sourceVersion</key><string>130.14</string>\n\
</dict>\n\
</plist>\n"
                );
                send_rtsp_body(
                    &mut stream,
                    &cseq,
                    &[("Content-Type", "text/x-apple-plist+xml")],
                    plist.as_bytes(),
                );
            }
            "SET_PARAMETER" => {
                if !verify_session(&owned_session_id, &req_session) {
                    send_rtsp_status(&mut stream, "454 Session Not Found", &cseq, &[], &[]);
                    continue;
                }
                if content_type.contains("text/parameters") {
                    let txt = String::from_utf8_lossy(&body);
                    for line in txt.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("volume") {
                                if let Ok(db) = v.trim().parse::<f32>().map(|x| x) {
                                    if db.is_finite() {
                                        let gain = if db <= -144.0 {
                                            0.0
                                        } else {
                                            10_f32.powf(db / 20.0).clamp(0.0, 1.0)
                                        };
                                        bridge::airplay_audio_set_volume(gain);
                                    }
                                }
                            }
                        }
                    }
                } else if content_type.contains("application/x-dmap-tagged") {
                    let mut title = None;
                    let mut artist = None;
                    parse_dmap_metadata(&body, &mut title, &mut artist, 0);
                    if title.is_some() || artist.is_some() {
                        if let Ok(mut st) = status.lock() {
                            if let Some(t) = title {
                                st.now_playing_title = t;
                            }
                            if let Some(a) = artist {
                                st.now_playing_artist = a;
                            }
                        }
                        ctx.request_repaint();
                    }
                }
                send_rtsp(&mut stream, &cseq, &[]);
            }
            "FLUSH" => {
                if !verify_session(&owned_session_id, &req_session) {
                    send_rtsp_status(&mut stream, "454 Session Not Found", &cseq, &[], &[]);
                    continue;
                }
                bridge::airplay_audio_flush();
                send_rtsp(&mut stream, &cseq, &[]);
            }
            "PAUSE" => {
                if !verify_session(&owned_session_id, &req_session) {
                    send_rtsp_status(&mut stream, "454 Session Not Found", &cseq, &[], &[]);
                    continue;
                }
                bridge::airplay_audio_flush();
                send_rtsp(&mut stream, &cseq, &[]);
            }
            "TEARDOWN" => {
                if !verify_session(&owned_session_id, &req_session) {
                    send_rtsp_status(&mut stream, "454 Session Not Found", &cseq, &[], &[]);
                    continue;
                }
                send_rtsp(&mut stream, &cseq, &[]);
                break;
            }
            _ => {
                send_rtsp(&mut stream, &cseq, &[]);
            }
        }
    }

    stop_and_join_workers(&mut setup_stop, &mut udp_workers);

    // Only stop shared AudioTrack and reset status if this connection still owns the active session
    let mut owned_released = false;
    if let Some(ref my_id) = owned_session_id {
        if let Ok(mut guard) = active_session.lock() {
            if guard.as_ref().map(|cur| cur.session_id == *my_id).unwrap_or(false) {
                *guard = None;
                owned_released = true;
            }
        }
    }
    if owned_released {
        bridge::airplay_audio_stop();
        if let Ok(mut st) = status.lock() {
            st.audio_active = false;
            st.now_playing_title.clear();
            st.now_playing_artist.clear();
            if st.running {
                st.last_event = "AirPlay Audio Ready".to_string();
            }
        }
        ctx.request_repaint();
    }
}

fn current_ntp_64() -> [u8; 8] {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ntp_secs = dur.as_secs().saturating_add(2_208_988_800) as u32;
    let ntp_frac = (((dur.subsec_nanos() as u64) << 32) / 1_000_000_000) as u32;
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&ntp_secs.to_be_bytes());
    out[4..8].copy_from_slice(&ntp_frac.to_be_bytes());
    out
}

fn send_rtsp(stream: &mut TcpStream, cseq: &str, headers: &[(&str, &str)]) {
    send_rtsp_body(stream, cseq, headers, &[]);
}

fn send_rtsp_body(stream: &mut TcpStream, cseq: &str, headers: &[(&str, &str)], body: &[u8]) {
    send_rtsp_status(stream, "200 OK", cseq, headers, body);
}

fn send_rtsp_status(
    stream: &mut TcpStream,
    status_line: &str,
    cseq: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut msg = format!("RTSP/1.0 {status_line}\r\nCSeq: {cseq}\r\nServer: AirTunes/130.14\r\n");
    for (k, v) in headers {
        msg.push_str(k);
        msg.push_str(": ");
        msg.push_str(v);
        msg.push_str("\r\n");
    }
    if !body.is_empty() {
        msg.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    msg.push_str("\r\n");
    let _ = stream.write_all(msg.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
}

fn sanitize_dmap_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect()
}

fn parse_dmap_metadata(
    data: &[u8],
    title: &mut Option<String>,
    artist: &mut Option<String>,
    depth: usize,
) {
    if depth >= 8 {
        return;
    }
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let tag = &data[pos..pos + 4];
        let len = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let val_start = pos + 8;
        let val_end = val_start.saturating_add(len).min(data.len());
        let val = &data[val_start..val_end];
        match tag {
            b"mlit" | b"mdcl" | b"cmst" => {
                parse_dmap_metadata(val, title, artist, depth + 1);
            }
            b"minm" => {
                let s = sanitize_dmap_text(val);
                if !s.is_empty() {
                    *title = Some(s);
                }
            }
            b"asar" => {
                let s = sanitize_dmap_text(val);
                if !s.is_empty() {
                    *artist = Some(s);
                }
            }
            _ => {}
        }
        if val_end <= pos + 8 && len == 0 {
            pos += 8;
        } else {
            pos = val_end;
        }
    }
}
