use crate::bridge;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const WEB_COMPANION_PORT: u16 = 8787;
const MAX_WEB_CONNS: usize = 16;
const MAX_CONNS_PER_IP: usize = 4;
const MAX_WEB_HEADERS: usize = 64;
const MAX_WEB_LINE_BYTES: usize = 8192;
const MAX_WEB_BODY_BYTES: usize = 16 * 1024 * 1024;
const SECURITY_HEADERS: &str = "X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\n";

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(crate) struct ConnTracker {
    total: usize,
    per_ip: HashMap<IpAddr, usize>,
}

pub(crate) struct ConnGuard {
    tracker: Arc<Mutex<ConnTracker>>,
    ip: IpAddr,
}

impl ConnGuard {
    pub(crate) fn try_acquire(
        tracker: &Arc<Mutex<ConnTracker>>,
        ip: IpAddr,
        max_total: usize,
        max_per_ip: usize,
    ) -> Option<Self> {
        let mut g = tracker.lock().ok()?;
        let cur_ip = *g.per_ip.get(&ip).unwrap_or(&0);
        if g.total >= max_total || cur_ip >= max_per_ip {
            return None;
        }
        g.total += 1;
        g.per_ip.insert(ip, cur_ip + 1);
        Some(Self {
            tracker: Arc::clone(tracker),
            ip,
        })
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.tracker.lock() {
            g.total = g.total.saturating_sub(1);
            if let Some(c) = g.per_ip.get_mut(&self.ip) {
                if *c <= 1 {
                    g.per_ip.remove(&self.ip);
                } else {
                    *c -= 1;
                }
            }
        }
    }
}

pub(crate) fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                IpAddr::V4(v4)
            } else {
                IpAddr::V6(v6)
            }
        }
        v4 => v4,
    }
}

pub(crate) fn is_lan_peer_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => (allow_loopback && v4.is_loopback()) || v4.is_private(),
        IpAddr::V6(v6) => {
            (allow_loopback && v6.is_loopback())
                || ((v6.segments()[0] & 0xfe00) == 0xfc00) // ULA fc00::/7
        }
    }
}

pub(crate) fn sanitize_log_str(s: &str, max_len: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect()
}

pub(crate) fn write_atomic_cache_file(cache_dir: &str, file_name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = Path::new(cache_dir);
    let _ = fs::create_dir_all(dir);
    let final_path = dir.join(file_name);
    let tmp_path = dir.join(format!("{file_name}.tmp"));
    if fs::write(&tmp_path, bytes).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return None;
    }
    if fs::rename(&tmp_path, &final_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return None;
    }
    Some(final_path)
}

pub(crate) fn cleanup_prefixed_files(cache_dir: &str, prefix: &str, keep_name: Option<&str>) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(prefix) && keep_name != Some(name_str.as_ref()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn now_millis_stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub(crate) fn read_line_limited<R: BufRead>(
    reader: &mut R,
    stream: &TcpStream,
    max_len: usize,
    deadline: Instant,
) -> Option<String> {
    let rem = deadline.checked_duration_since(Instant::now())?;
    if rem.is_zero() {
        return None;
    }
    let _ = stream.set_read_timeout(Some(rem));
    let mut buf = Vec::with_capacity(256);
    let n = reader
        .by_ref()
        .take((max_len + 1) as u64)
        .read_until(b'\n', &mut buf)
        .ok()?;
    if n == 0 || buf.len() > max_len {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn read_body_chunked<R: Read>(
    reader: &mut R,
    stream: &TcpStream,
    len: usize,
    deadline: Instant,
) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(len.min(8192));
    let mut buf = [0u8; 8192];
    let mut remaining = len;
    while remaining > 0 {
        let rem_time = deadline.checked_duration_since(Instant::now())?;
        if rem_time.is_zero() {
            return None;
        }
        let _ = stream.set_read_timeout(Some(rem_time));
        let want = remaining.min(buf.len());
        let n = reader.read(&mut buf[..want]).ok()?;
        if n == 0 {
            return None;
        }
        out.extend_from_slice(&buf[..n]);
        remaining -= n;
    }
    Some(out)
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => {
            let [b0, b1, b2, _] = v4.octets();
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || b0 == 0
                || (b0 == 100 && (64..=127).contains(&b1))
                || (b0 == 192 && b1 == 0 && (b2 == 0 || b2 == 2))
                || (b0 == 198 && (b1 == 18 || b1 == 19 || (b1 == 51 && b2 == 100)))
                || (b0 == 203 && b1 == 0 && b2 == 113)
                || b0 >= 224
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || ((s[0] & 0xfe00) == 0xfc00) // ULA fc00::/7
                || ((s[0] & 0xffc0) == 0xfe80) // Link-local fe80::/10
                || ((s[0] & 0xffc0) == 0xfec0) // Site-local fec0::/10
                || (s[0] == 0x0064 && s[1] == 0xff9b) // NAT64 64:ff9b::/96
        }
    }
}

fn is_non_canonical_numeric_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.is_empty() {
        return true;
    }
    let all_numeric = labels.iter().all(|lbl| {
        if let Some(hex) = lbl.strip_prefix("0x").or_else(|| lbl.strip_prefix("0X")) {
            !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
        } else {
            lbl.chars().all(|c| c.is_ascii_digit())
        }
    });
    if !all_numeric {
        return false;
    }
    if host.parse::<Ipv4Addr>().is_err() {
        return true;
    }
    labels.iter().any(|lbl| lbl.len() > 1 && lbl.starts_with('0'))
}

pub(crate) fn is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    // Enforce HTTPS-only for remote cast media URLs (matches network_security_config.xml)
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let default_port = 443u16;
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = extract_host_without_port(authority);
    if host.is_empty() || host.contains('%') {
        return false;
    }
    let port = if host.starts_with('[') {
        authority
            .strip_prefix(host)
            .and_then(|s| s.strip_prefix(':'))
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port)
    } else if let Some((_, p)) = authority.trim().rsplit_once(':') {
        p.parse::<u16>().unwrap_or(default_port)
    } else {
        default_port
    };
    let lower = host
        .trim_matches(['[', ']'].as_ref())
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower == "0.0.0.0"
        || is_non_canonical_numeric_host(&lower)
    {
        return false;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return !is_forbidden_ip(ip);
    }
    let Ok(addrs) = (lower.as_str(), port).to_socket_addrs() else {
        return false;
    };
    let mut saw_addr = false;
    for sa in addrs {
        saw_addr = true;
        if is_forbidden_ip(sa.ip()) {
            return false;
        }
    }
    saw_addr
}

fn extract_host_without_port(authority: &str) -> &str {
    let clean = authority.trim();
    if clean.starts_with('[') {
        if let Some(end) = clean.find(']') {
            return &clean[..=end];
        }
        return "";
    }
    match clean.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => clean,
    }
}

pub(crate) fn is_allowed_host(host: &str, local_ip: &str, expected_port: u16, allow_loopback: bool) -> bool {
    let clean = host.trim();
    if clean.is_empty() || clean.contains(['/', '\\', '@', '?', '#']) {
        return false;
    }
    let (hostname, port_opt) = if clean.starts_with('[') {
        let Some(end) = clean.find(']') else {
            return false;
        };
        let h = &clean[..=end];
        let rest = &clean[end + 1..];
        let port = if let Some(p) = rest.strip_prefix(':') {
            Some(p)
        } else if rest.is_empty() {
            None
        } else {
            return false;
        };
        (h, port)
    } else if let Some((h, p)) = clean.rsplit_once(':') {
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        (h, Some(p))
    } else {
        (clean, None)
    };
    // Require explicit matching port for non-80/443 companion & AirPlay HTTP endpoints
    match port_opt {
        Some(p_str) if p_str.parse::<u16>().ok() == Some(expected_port) => {}
        _ => return false,
    }
    let lower = hostname.to_ascii_lowercase();
    if allow_loopback && (lower == "localhost" || lower == "127.0.0.1" || lower == "[::1]") {
        return true;
    }
    let lip = local_ip.trim();
    if !lip.is_empty() {
        if lower == lip.to_ascii_lowercase() || lower == format!("[{}]", lip.to_ascii_lowercase()) {
            return true;
        }
    }
    if let Ok(ip) = lower.trim_matches(['[', ']'].as_ref()).parse::<IpAddr>() {
        return is_lan_peer_ip(ip, allow_loopback);
    }
    false
}

fn is_same_origin(origin: &str, host: &str) -> bool {
    let clean_host = host.trim();
    if clean_host.is_empty() {
        return false;
    }
    let trimmed = origin.trim();
    let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    else {
        return false;
    };
    let origin_authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !origin_authority.is_empty() && origin_authority.eq_ignore_ascii_case(clean_host)
}

fn generate_pairing_token() -> String {
    let mut bytes = [0u8; 16];
    let read_ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !read_ok {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed) as u128;
        let pid = std::process::id() as u128;
        let mut x = nanos ^ (seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)) ^ (pid << 64);
        for b in &mut bytes {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x & 0xff) as u8;
        }
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone)]
pub enum WebCmd {
    SetCity(String),
    ClearRam,
    ToggleOverlay,
    SetScene(String),
    SetTheme(String),
    CustomWallpaperUploaded(String),
    ImportConfigJson(String),
    TriggerSleep,
    SetScreensaverStyle(String),
    CastVideoUrl(String, String),
    CastPhotoUploaded(String),
    CastPlayPause,
    CastStop,
    ToggleAirPlay,
    SetAirPlayName(String),
}

pub struct WebCompanionController {
    stop_flag: Arc<AtomicBool>,
    token: Arc<Mutex<String>>,
    bound_peer_ip: Arc<Mutex<Option<IpAddr>>>,
    local_ip: Arc<Mutex<String>>,
    handle: Option<JoinHandle<()>>,
}

impl Default for WebCompanionController {
    fn default() -> Self {
        Self::new()
    }
}

impl WebCompanionController {
    pub fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            token: Arc::new(Mutex::new(String::new())),
            bound_peer_ip: Arc::new(Mutex::new(None)),
            local_ip: Arc::new(Mutex::new(String::new())),
            handle: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.handle.is_some() && !self.stop_flag.load(Ordering::Acquire)
    }

    pub fn token(&self) -> String {
        self.token.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn rotate_token(&self) -> String {
        let fresh = generate_pairing_token();
        if let Ok(mut g) = self.token.lock() {
            *g = fresh.clone();
        }
        if let Ok(mut b) = self.bound_peer_ip.lock() {
            *b = None;
        }
        fresh
    }

    pub fn set_local_ip(&self, ip: &str) {
        if let Ok(mut g) = self.local_ip.lock() {
            *g = ip.trim().to_string();
        }
    }

    pub fn start(
        &mut self,
        tx: SyncSender<WebCmd>,
        ctx: egui::Context,
        cache_dir: String,
        config_snapshot: Arc<Mutex<String>>,
        local_ip: &str,
    ) {
        self.stop();
        self.set_local_ip(local_ip);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = Arc::clone(&stop);

        let tok_ref = Arc::clone(&self.token);
        if let Ok(mut g) = tok_ref.lock() {
            *g = generate_pairing_token();
        }
        let bound_ref = Arc::clone(&self.bound_peer_ip);
        if let Ok(mut b) = bound_ref.lock() {
            *b = None;
        }
        let ip_ref = Arc::clone(&self.local_ip);

        let jh = std::thread::spawn(move || {
            let listener = match TcpListener::bind(("::", WEB_COMPANION_PORT))
                .or_else(|_| TcpListener::bind(("0.0.0.0", WEB_COMPANION_PORT)))
            {
                Ok(l) => l,
                Err(e) => {
                    log::warn!("Web Companion bind failed on port {WEB_COMPANION_PORT}: {e}");
                    return;
                }
            };
            let _ = listener.set_nonblocking(true);
            log::info!(
                "Manticore Phone Web Companion listening on {:?}",
                listener.local_addr()
            );
            let tracker = Arc::new(Mutex::new(ConnTracker::default()));
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, addr)) => {
                        let peer_ip = normalize_ip(addr.ip());
                        // Reject loopback so untrusted local TV apps cannot probe companion routes
                        if !is_lan_peer_ip(peer_ip, false) {
                            drop(stream);
                            continue;
                        }
                        let Some(guard) =
                            ConnGuard::try_acquire(&tracker, peer_ip, MAX_WEB_CONNS, MAX_CONNS_PER_IP)
                        else {
                            drop(stream);
                            continue;
                        };
                        let tx_c = tx.clone();
                        let ctx_c = ctx.clone();
                        let dir_c = cache_dir.clone();
                        let snap_c = config_snapshot.clone();
                        let tok_c = Arc::clone(&tok_ref);
                        let bound_c = Arc::clone(&bound_ref);
                        let ip_c = Arc::clone(&ip_ref);
                        std::thread::spawn(move || {
                            let _guard = guard;
                            handle_client(
                                stream, peer_ip, &tx_c, &ctx_c, &dir_c, &snap_c, &tok_c, &bound_c,
                                &ip_c,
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
        });
        self.handle = Some(jh);
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Ok(mut g) = self.token.lock() {
            g.clear();
        }
        if let Ok(mut b) = self.bound_peer_ip.lock() {
            *b = None;
        }
    }
}

impl Drop for WebCompanionController {
    fn drop(&mut self) {
        self.stop();
    }
}

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width,initial-scale=1"/>
<title>Manticore TV Companion</title>
<style>
  *{box-sizing:border-box;margin:0;padding:0}
  body{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;background:radial-gradient(circle at 20% 10%,#122347,#070b14 60%);color:#f1f5f9;min-height:100vh;padding:20px 16px 40px}
  .wrap{max-width:520px;margin:0 auto;display:flex;flex-direction:column;gap:14px}
  h1{font-size:24px;font-weight:800;background:linear-gradient(120deg,#fff,#38bdf8,#a855f7);-webkit-background-clip:text;-webkit-text-fill-color:transparent}
  .sub{font-size:12.5px;color:#94a3b8;margin-top:2px}
  .card{background:rgba(15,23,42,.72);border:1px solid rgba(255,255,255,.14);border-radius:18px;padding:15px;backdrop-filter:blur(16px);display:flex;flex-direction:column;gap:10px}
  .card h2{font-size:13px;text-transform:uppercase;letter-spacing:.08em;color:#38bdf8;font-weight:800}
  .row{display:flex;gap:8px;flex-wrap:wrap}
  input,textarea,select{width:100%;background:rgba(255,255,255,.07);border:1px solid rgba(255,255,255,.16);border-radius:12px;color:#fff;padding:10px 12px;font-size:14px;outline:none}
  button{background:linear-gradient(135deg,#38bdf8,#6366f1);color:#fff;border:none;border-radius:12px;padding:10px 14px;font-weight:700;font-size:13.5px;cursor:pointer;flex:1;min-width:110px}
  button.sec{background:rgba(255,255,255,.1);border:1px solid rgba(255,255,255,.18)}
  #msg{position:fixed;bottom:16px;left:50%;transform:translateX(-50%);background:#0f172a;border:1px solid #38bdf8;padding:10px 16px;border-radius:999px;font-size:13px;font-weight:700;display:none}
</style>
</head>
<body>
<div class="wrap">
  <div>
    <h1>Manticore TV Companion</h1>
    <div class="sub">Local Wi-Fi Remote &amp; 4K Configurator</div>
  </div>

  <div class="card" id="paircard">
    <h2>🔒 Pairing Token</h2>
    <div class="row">
      <input id="pairtok" type="password" autocomplete="off" placeholder="Scan QR on TV or paste pairing token..."/>
      <button class="sec" onclick="saveTok()">Pair</button>
    </div>
  </div>

  <div class="card">
    <h2>Quick TV Actions</h2>
    <div class="row">
      <button onclick="post('/api/clear-ram','')">⚡ Clear RAM</button>
      <button class="sec" onclick="post('/api/toggle-overlay','')">📊 HUD Overlay</button>
      <button class="sec" onclick="post('/api/sleep','')">🌙 Sleep TV</button>
    </div>
  </div>

  <div class="card" id="cast">
    <h2>📡 Cast &amp; AirPlay to TV</h2>
    <div class="row">
      <input id="casturl" placeholder="Direct HTTPS video URL (https://...mp4)"/>
    </div>
    <div class="row">
      <input id="casttitle" placeholder="Optional title"/>
      <button onclick="castVideo()">▶ Cast Video URL</button>
    </div>
    <div class="row">
      <input type="file" id="castphoto" accept="image/*"/>
      <button class="sec" onclick="castPhoto()">🖼 Cast Photo to TV</button>
    </div>
    <div class="row">
      <button class="sec" onclick="post('/api/cast-playpause','')">⏯ Play / Pause</button>
      <button class="sec" onclick="post('/api/cast-stop','')">⏹ Stop Cast</button>
    </div>
    <div class="row">
      <input id="apname" placeholder="AirPlay TV Name (e.g. Manticore TV)"/>
      <button class="sec" onclick="post('/api/airplay-name',document.getElementById('apname').value)">Set AirPlay Name</button>
      <button class="sec" onclick="post('/api/airplay-toggle','')">Toggle AirPlay ON/OFF</button>
    </div>
  </div>

  <div class="card">
    <h2>Weather City</h2>
    <div class="row">
      <input id="city" placeholder="e.g. London, Manchester, New York, Tokyo"/>
      <button onclick="post('/api/city',document.getElementById('city').value)">Set City</button>
    </div>
  </div>

  <div class="card">
    <h2>Theme &amp; Live Wallpaper</h2>
    <div class="row">
      <button class="sec" onclick="post('/api/theme','Gothic')">Gothic</button>
      <button class="sec" onclick="post('/api/theme','Y2k')">Y2K</button>
      <button class="sec" onclick="post('/api/theme','Matcha')">Matcha</button>
      <button class="sec" onclick="post('/api/theme','Neutral')">Neutral</button>
    </div>
    <div class="row">
      <button class="sec" onclick="post('/api/scene','LiveUkSat')">UK Sat 1km</button>
      <button class="sec" onclick="post('/api/scene','AuroraBorealis')">Aurora Shader</button>
      <button class="sec" onclick="post('/api/scene','LiquidMesh')">Liquid Mesh</button>
      <button class="sec" onclick="post('/api/scene','DeepSpace')">Deep Space</button>
      <button class="sec" onclick="post('/api/scene','OceanCaustics')">Abyssal Caustics</button>
      <button class="sec" onclick="post('/api/scene','SolarPlasma')">Solar Corona</button>
      <button class="sec" onclick="post('/api/scene','CyberGrid')">Synthwave Grid</button>
      <button class="sec" onclick="post('/api/scene','BiolumWave')">Silk Ribbons</button>
    </div>
    <div class="row">
      <button class="sec" onclick="post('/api/scene','Rain')">Rain</button>
      <button class="sec" onclick="post('/api/scene','Storm')">Storm</button>
      <button class="sec" onclick="post('/api/scene','Snow')">Snow</button>
      <button class="sec" onclick="post('/api/scene','Golden')">Golden</button>
      <button class="sec" onclick="post('/api/scene','Fog')">Fog</button>
      <button class="sec" onclick="post('/api/scene','Cloudy')">Cloudy</button>
      <button class="sec" onclick="post('/api/scene','ClearDay')">Clear Day</button>
      <button class="sec" onclick="post('/api/scene','ClearNight')">Starry Night</button>
    </div>
    <div class="row">
      <button class="sec" onclick="post('/api/screensaver-style','Astrolabe')">SS: Astrolabe</button>
      <button class="sec" onclick="post('/api/screensaver-style','FlipClock')">SS: Flip Clock</button>
      <button class="sec" onclick="post('/api/screensaver-style','Orrery')">SS: Orrery</button>
      <button class="sec" onclick="post('/api/screensaver-style','TelemetryHud')">SS: Telemetry</button>
      <button class="sec" onclick="post('/api/screensaver-style','GlassBento')">SS: Glass Bento</button>
    </div>
  </div>

  <div class="card">
    <h2>Upload Custom 4K Wallpaper</h2>
    <input type="file" id="wp" accept="image/*"/>
    <button onclick="uploadWp()">Upload &amp; Apply to TV</button>
  </div>

  <div class="card">
    <h2>Backup &amp; Restore Config</h2>
    <div class="row">
      <button class="sec" onclick="downloadCfg()">⬇ Download Backup JSON</button>
      <button class="sec" onclick="restoreCfg()">⬆ Restore JSON</button>
    </div>
    <textarea id="cfg" rows="3" placeholder="Paste exported config JSON here to restore..."></textarea>
  </div>
</div>
<div id="msg"></div>
<script>
(function initTok(){
  try{
    let t='';
    const hash=window.location.hash.replace(/^#/,'');
    if(hash){
      const hp=new URLSearchParams(hash);
      t=hp.get('token')||'';
    }
    if(!t){
      const qp=new URLSearchParams(window.location.search);
      t=qp.get('token')||'';
    }
    if(t){
      sessionStorage.setItem('astryx_token',t.trim());
      history.replaceState(null,'',window.location.pathname);
    }
    const stored=sessionStorage.getItem('astryx_token')||'';
    if(stored){
      document.getElementById('pairtok').value=stored;
      document.getElementById('paircard').style.display='none';
    }
  }catch(_){}
})();
function getTok(){return (sessionStorage.getItem('astryx_token')||document.getElementById('pairtok').value||'').trim();}
function saveTok(){
  const v=document.getElementById('pairtok').value.trim();
  if(!v){toast('Enter pairing token shown on TV');return;}
  sessionStorage.setItem('astryx_token',v);
  document.getElementById('paircard').style.display='none';
  toast('Pairing token saved');
}
function toast(t){const m=document.getElementById('msg');m.textContent=t;m.style.display='block';setTimeout(()=>m.style.display='none',2400);}
async function post(url,body){
  const r=await fetch(url,{method:'POST',headers:{'X-Astryx-Token':getTok()},body});
  if(r.status===401||r.status===403)document.getElementById('paircard').style.display='flex';
  toast(await r.text());
}
async function downloadCfg(){
  const r=await fetch('/api/config',{headers:{'X-Astryx-Token':getTok()}});
  if(!r.ok){if(r.status===401||r.status===403)document.getElementById('paircard').style.display='flex';toast(await r.text());return;}
  const blob=await r.blob();
  const objUrl=URL.createObjectURL(blob);
  const a=document.createElement('a');
  a.href=objUrl;
  a.download='astryx_backup.json';
  a.click();
  setTimeout(()=>URL.revokeObjectURL(objUrl),5000);
}
async function uploadWp(){
  const f=document.getElementById('wp').files[0];
  if(!f){toast('Choose an image first');return;}
  toast('Uploading wallpaper...');
  const buf=await f.arrayBuffer();
  const r=await fetch('/api/wallpaper',{method:'POST',headers:{'X-Astryx-Token':getTok()},body:buf});
  if(r.status===401||r.status===403)document.getElementById('paircard').style.display='flex';
  toast(await r.text());
}
async function restoreCfg(){
  const txt=document.getElementById('cfg').value.trim();
  if(!txt){toast('Paste JSON first');return;}
  await post('/api/import-config',txt);
}
async function castVideo(){
  const u=document.getElementById('casturl').value.trim();
  const t=document.getElementById('casttitle').value.trim();
  if(!u){toast('Paste a video URL first');return;}
  await post('/api/cast-video',JSON.stringify({url:u,title:t}));
}
async function castPhoto(){
  const f=document.getElementById('castphoto').files[0];
  if(!f){toast('Choose a photo first');return;}
  toast('Casting photo to TV...');
  const buf=await f.arrayBuffer();
  const r=await fetch('/api/cast-photo',{method:'POST',headers:{'X-Astryx-Token':getTok()},body:buf});
  if(r.status===401||r.status===403)document.getElementById('paircard').style.display='flex';
  toast(await r.text());
}
</script>
</body>
</html>
"#;

fn route_body_cap(method: &str, path: &str) -> (usize, Duration) {
    match (method, path) {
        ("POST", "/api/wallpaper") | ("POST", "/api/cast-photo") => {
            (MAX_WEB_BODY_BYTES, Duration::from_secs(30))
        }
        ("POST", "/api/import-config") => (256 * 1024, Duration::from_secs(15)),
        ("POST", "/api/cast-video") => (4096, Duration::from_secs(15)),
        ("POST", "/api/city")
        | ("POST", "/api/theme")
        | ("POST", "/api/scene")
        | ("POST", "/api/screensaver-style")
        | ("POST", "/api/airplay-name") => (256, Duration::from_secs(15)),
        _ => (1024, Duration::from_secs(15)),
    }
}

fn send_web_cmd(
    stream: &mut TcpStream,
    tx: &SyncSender<WebCmd>,
    ctx: &egui::Context,
    cmd: WebCmd,
) -> bool {
    if bridge::is_paused() {
        respond(
            stream,
            "503 Service Unavailable",
            "text/plain",
            b"TV launcher is currently backgrounded",
        );
        return false;
    }
    match tx.try_send(cmd) {
        Ok(()) => {
            ctx.request_repaint();
            true
        }
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            respond(
                stream,
                "503 Service Unavailable",
                "text/plain",
                b"TV command queue busy, try again",
            );
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_client(
    mut stream: TcpStream,
    peer_ip: IpAddr,
    tx: &SyncSender<WebCmd>,
    ctx: &egui::Context,
    cache_dir: &str,
    config_snapshot: &Arc<Mutex<String>>,
    token_ref: &Arc<Mutex<String>>,
    bound_peer_ip: &Arc<Mutex<Option<IpAddr>>>,
    local_ip_ref: &Arc<Mutex<String>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let header_deadline = Instant::now() + Duration::from_secs(15);
    let Some(req_line) = read_line_limited(&mut reader, &stream, MAX_WEB_LINE_BYTES, header_deadline) else {
        return;
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    if method.is_empty() {
        return;
    }
    let path = raw_target.split_once('?').map(|(p, _)| p).unwrap_or(raw_target);

    let mut content_len_seen = false;
    let mut content_len: usize = 0;
    let mut invalid_framing = false;
    let mut host_seen = false;
    let mut origin_seen = false;
    let mut fetch_site_seen = false;
    let mut token_seen = false;
    let mut host_hdr = String::new();
    let mut origin_hdr = String::new();
    let mut fetch_site_hdr = String::new();
    let mut token_hdr = String::new();
    let mut hdr_count = 0usize;

    loop {
        let Some(h) = read_line_limited(&mut reader, &stream, MAX_WEB_LINE_BYTES, header_deadline) else {
            return;
        };
        let trimmed = h.trim();
        if trimmed.is_empty() {
            break;
        }
        hdr_count += 1;
        if hdr_count > MAX_WEB_HEADERS {
            respond(&mut stream, "400 Bad Request", "text/plain", b"Too many headers");
            return;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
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
            } else if k.eq_ignore_ascii_case("Host") {
                if host_seen {
                    invalid_framing = true;
                }
                host_seen = true;
                host_hdr = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("Origin") {
                if origin_seen {
                    invalid_framing = true;
                }
                origin_seen = true;
                origin_hdr = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("Sec-Fetch-Site") {
                if fetch_site_seen {
                    invalid_framing = true;
                }
                fetch_site_seen = true;
                fetch_site_hdr = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("X-Astryx-Token") {
                if token_seen {
                    invalid_framing = true;
                }
                token_seen = true;
                token_hdr = v.trim().to_string();
            }
        }
    }

    if invalid_framing {
        respond(&mut stream, "400 Bad Request", "text/plain", b"Invalid request framing");
        return;
    }

    let expected_ip = local_ip_ref.lock().map(|g| g.clone()).unwrap_or_default();
    if !is_allowed_host(&host_hdr, &expected_ip, WEB_COMPANION_PORT, false) {
        respond(&mut stream, "403 Forbidden", "text/plain", b"Untrusted Host header");
        return;
    }

    let is_api_or_post = method.eq_ignore_ascii_case("POST") || path.starts_with("/api/");
    if is_api_or_post {
        if !fetch_site_hdr.is_empty()
            && !fetch_site_hdr.eq_ignore_ascii_case("same-origin")
            && !fetch_site_hdr.eq_ignore_ascii_case("none")
        {
            respond(&mut stream, "403 Forbidden", "text/plain", b"Cross-site request blocked");
            return;
        }
        if !origin_hdr.is_empty() && !is_same_origin(&origin_hdr, &host_hdr) {
            respond(&mut stream, "403 Forbidden", "text/plain", b"Cross-origin request blocked");
            return;
        }
    }

    if path.starts_with("/api/") {
        let active_tok = token_ref.lock().map(|g| g.clone()).unwrap_or_default();
        if active_tok.is_empty() || !ct_eq(token_hdr.as_bytes(), active_tok.as_bytes()) {
            respond(&mut stream, "401 Unauthorized", "text/plain", b"Missing or invalid pairing token");
            return;
        }
        if let Ok(mut bound) = bound_peer_ip.lock() {
            match *bound {
                None => *bound = Some(peer_ip),
                Some(existing) if existing != peer_ip => {
                    respond(
                        &mut stream,
                        "403 Forbidden",
                        "text/plain",
                        b"Pairing token bound to another device; rotate token on TV",
                    );
                    return;
                }
                Some(_) => {}
            }
        }
    }

    let (cap, body_timeout) = route_body_cap(method, path);
    if content_len > cap {
        respond(&mut stream, "413 Payload Too Large", "text/plain", b"Payload Too Large");
        return;
    }

    let body_deadline = Instant::now() + body_timeout;
    let Some(body) = read_body_chunked(&mut reader, &stream, content_len, body_deadline) else {
        respond(&mut stream, "408 Request Timeout", "text/plain", b"Request body incomplete");
        return;
    };

    match (method, path) {
        ("GET", "/") => {
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.as_bytes());
        }
        ("GET", "/api/config") => {
            let json = config_snapshot
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "{}".to_string());
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Disposition: attachment; filename=\"astryx_backup.json\"\r\n{SECURITY_HEADERS}Content-Length: {}\r\nConnection: close\r\n\r\n",
                json.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(json.as_bytes());
        }
        ("POST", "/api/clear-ram") => {
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::ClearRam) {
                respond(&mut stream, "200 OK", "text/plain", b"Clearing TV RAM...");
            }
        }
        ("POST", "/api/toggle-overlay") => {
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::ToggleOverlay) {
                respond(&mut stream, "200 OK", "text/plain", b"Toggled HUD Overlay");
            }
        }
        ("POST", "/api/sleep") => {
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::TriggerSleep) {
                respond(&mut stream, "200 OK", "text/plain", b"Starting TV Ambient Sleep");
            }
        }
        ("POST", "/api/city") => {
            let city = sanitize_log_str(&String::from_utf8_lossy(&body), 120).trim().to_string();
            if city.is_empty() {
                respond(&mut stream, "400 Bad Request", "text/plain", b"Enter a city name");
            } else if send_web_cmd(&mut stream, tx, ctx, WebCmd::SetCity(city.clone())) {
                respond(
                    &mut stream,
                    "200 OK",
                    "text/plain",
                    format!("Updating weather to {city}...").as_bytes(),
                );
            }
        }
        ("POST", "/api/theme") => {
            let t = sanitize_log_str(&String::from_utf8_lossy(&body), 48).trim().to_string();
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::SetTheme(t.clone())) {
                respond(&mut stream, "200 OK", "text/plain", format!("Theme -> {t}").as_bytes());
            }
        }
        ("POST", "/api/scene") => {
            let s = sanitize_log_str(&String::from_utf8_lossy(&body), 48).trim().to_string();
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::SetScene(s.clone())) {
                respond(&mut stream, "200 OK", "text/plain", format!("Wallpaper -> {s}").as_bytes());
            }
        }
        ("POST", "/api/screensaver-style") => {
            let s = sanitize_log_str(&String::from_utf8_lossy(&body), 48).trim().to_string();
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::SetScreensaverStyle(s.clone())) {
                respond(
                    &mut stream,
                    "200 OK",
                    "text/plain",
                    format!("Screensaver style -> {s}").as_bytes(),
                );
            }
        }
        ("POST", "/api/wallpaper") => {
            if bridge::is_paused() {
                respond(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    b"TV launcher is currently backgrounded",
                );
            } else if body.len() < 1024 {
                respond(&mut stream, "400 Bad Request", "text/plain", b"Image too small");
            } else if let Err(msg) = crate::weather::validate_image_header(&body) {
                respond(&mut stream, "400 Bad Request", "text/plain", msg.as_bytes());
            } else {
                let fname = format!("custom_wallpaper_{}.img", now_millis_stamp());
                match write_atomic_cache_file(cache_dir, &fname, &body) {
                    Some(p) => {
                        cleanup_prefixed_files(cache_dir, "custom_wallpaper", Some(&fname));
                        let path_s = p.to_string_lossy().to_string();
                        if send_web_cmd(&mut stream, tx, ctx, WebCmd::CustomWallpaperUploaded(path_s)) {
                            respond(&mut stream, "200 OK", "text/plain", b"Applying 4K custom wallpaper...");
                        }
                    }
                    None => respond(&mut stream, "500 Internal Server Error", "text/plain", b"Write failed"),
                }
            }
        }
        ("POST", "/api/import-config") => {
            let json = String::from_utf8_lossy(&body).to_string();
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::ImportConfigJson(json)) {
                respond(&mut stream, "200 OK", "text/plain", b"Restored backup config!");
            }
        }
        ("POST", "/api/cast-video") => {
            if bridge::is_paused() && !bridge::get_cast_playback().active {
                respond(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    b"TV launcher is currently backgrounded",
                );
            } else {
                let raw = String::from_utf8_lossy(&body).trim().to_string();
                let (url, title) = if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    (
                        v.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
                        v.get("title").and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
                    )
                } else {
                    (raw, String::new())
                };
                if url.is_empty() {
                    respond(&mut stream, "400 Bad Request", "text/plain", b"Missing video URL");
                } else if !is_safe_http_url(&url) {
                    respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"Invalid or disallowed HTTPS URL",
                    );
                } else {
                    let lbl = if title.is_empty() {
                        "Manticore Web Cast".to_string()
                    } else {
                        sanitize_log_str(&title, 64)
                    };
                    if bridge::cast_play_video(&url, &lbl, "Manticore Cast", 0.0) {
                        let _ = tx.try_send(WebCmd::CastVideoUrl(url, lbl));
                        ctx.request_repaint();
                        respond(&mut stream, "200 OK", "text/plain", b"Casting video to TV...");
                    } else {
                        respond(&mut stream, "500 Internal Server Error", "text/plain", b"Failed to start video cast");
                    }
                }
            }
        }
        ("POST", "/api/cast-photo") => {
            if bridge::is_paused() && !bridge::get_cast_playback().active {
                respond(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    b"TV launcher is currently backgrounded",
                );
            } else if body.len() < 128 {
                respond(&mut stream, "400 Bad Request", "text/plain", b"Photo too small");
            } else if let Err(msg) = crate::weather::validate_image_header(&body) {
                respond(&mut stream, "400 Bad Request", "text/plain", msg.as_bytes());
            } else {
                let fname = format!("web_cast_photo_{}.img", now_millis_stamp());
                match write_atomic_cache_file(cache_dir, &fname, &body) {
                    Some(p) => {
                        cleanup_prefixed_files(cache_dir, "web_cast_photo", Some(&fname));
                        let path_s = p.to_string_lossy().to_string();
                        if bridge::cast_show_photo(&path_s, "Manticore Cast") {
                            let _ = tx.try_send(WebCmd::CastPhotoUploaded(path_s));
                            ctx.request_repaint();
                            respond(&mut stream, "200 OK", "text/plain", b"Displaying photo on TV!");
                        } else {
                            let _ = fs::remove_file(&p);
                            respond(&mut stream, "500 Internal Server Error", "text/plain", b"Failed to display cast photo");
                        }
                    }
                    None => respond(&mut stream, "500 Internal Server Error", "text/plain", b"Write failed"),
                }
            }
        }
        ("POST", "/api/cast-playpause") => {
            let pb = bridge::get_cast_playback();
            if bridge::is_paused() && !pb.active {
                respond(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    b"TV launcher is currently backgrounded",
                );
            } else {
                let msg: &[u8] = if pb.active && pb.is_video {
                    let next_rate = if pb.is_playing { 0.0 } else { 1.0 };
                    bridge::cast_set_rate(next_rate);
                    if next_rate > 0.0 {
                        b"Resumed TV Cast"
                    } else {
                        b"Paused TV Cast"
                    }
                } else {
                    bridge::media_play_pause();
                    b"Toggled Play / Pause"
                };
                let _ = tx.try_send(WebCmd::CastPlayPause);
                ctx.request_repaint();
                respond(&mut stream, "200 OK", "text/plain", msg);
            }
        }
        ("POST", "/api/cast-stop") => {
            if bridge::is_paused() && !bridge::get_cast_playback().active {
                respond(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    b"TV launcher is currently backgrounded",
                );
            } else {
                bridge::cast_stop();
                crate::airplay::stop_active_audio_session();
                cleanup_prefixed_files(cache_dir, "web_cast_photo", None);
                cleanup_prefixed_files(cache_dir, "airplay_photo", None);
                let _ = tx.try_send(WebCmd::CastStop);
                ctx.request_repaint();
                respond(&mut stream, "200 OK", "text/plain", b"Stopped TV Cast");
            }
        }
        ("POST", "/api/airplay-toggle") => {
            if send_web_cmd(&mut stream, tx, ctx, WebCmd::ToggleAirPlay) {
                respond(&mut stream, "200 OK", "text/plain", b"Toggled AirPlay Receiver");
            }
        }
        ("POST", "/api/airplay-name") => {
            let name = sanitize_log_str(&String::from_utf8_lossy(&body), 48).trim().to_string();
            if name.is_empty() {
                respond(&mut stream, "400 Bad Request", "text/plain", b"Enter a TV name");
            } else if send_web_cmd(&mut stream, tx, ctx, WebCmd::SetAirPlayName(name.clone())) {
                respond(
                    &mut stream,
                    "200 OK",
                    "text/plain",
                    format!("AirPlay Name -> {name}").as_bytes(),
                );
            }
        }
        _ => {
            respond(&mut stream, "404 Not Found", "text/plain", b"Not Found");
        }
    }
}

fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n{SECURITY_HEADERS}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
}
