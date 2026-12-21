use serde::Deserialize;
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

pub const GITHUB_REPO: &str = "BurbsKlopek/manticore-rust-launcher";
const RELEASES_API_URL: &str =
    "https://api.github.com/repos/BurbsKlopek/manticore-rust-launcher/releases/latest";
const MAX_APK_BYTES: u64 = 120 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub title: String,
    pub notes: String,
    pub published_date: String,
    pub apk_name: String,
    pub apk_url: String,
    pub apk_size: u64,
    pub apk_sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckOutcome {
    UpToDate {
        #[allow(dead_code)]
        current: String,
        latest: Option<String>,
    },
    Available(ReleaseInfo),
    Error(String),
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: Option<String>,
    name: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    assets: Option<Vec<GhAsset>>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(hex, "{word:08x}");
        }
        hex
    }
}

fn parse_sha256_digest(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    let hex = s.strip_prefix("sha256:").or_else(|| s.strip_prefix("SHA256:"))?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_semver(v: &str) -> (u32, u32, u32, Option<String>) {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let no_build = clean.split('+').next().unwrap_or(clean);
    let (core, pre) = match no_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p.to_ascii_lowercase())),
        _ => (no_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch, pre)
}

fn compare_semver(a: &str, b: &str) -> Ordering {
    let (a_maj, a_min, a_pat, a_pre) = parse_semver(a);
    let (b_maj, b_min, b_pat, b_pre) = parse_semver(b);
    match (a_maj, a_min, a_pat).cmp(&(b_maj, b_min, b_pat)) {
        Ordering::Equal => match (a_pre, b_pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(ap), Some(bp)) => ap.cmp(&bp),
        },
        ord => ord,
    }
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    compare_semver(latest, current) == Ordering::Greater
}

pub fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

pub fn check_for_update(current_version: &str) -> UpdateCheckOutcome {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12))
        .build();

    let resp = match agent
        .get(RELEASES_API_URL)
        .set("User-Agent", &format!("Manticore-Rust-Launcher/{current_version}"))
        .set("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => {
            return UpdateCheckOutcome::UpToDate {
                current: current_version.to_string(),
                latest: None,
            };
        }
        Err(ureq::Error::Status(403, _)) => {
            return UpdateCheckOutcome::Error(
                "GitHub API rate limit reached — try again in a few minutes.".to_string(),
            );
        }
        Err(e) => {
            return UpdateCheckOutcome::Error(format!("Could not reach GitHub: {e}"));
        }
    };

    let mut raw_meta = Vec::new();
    if let Err(e) = resp
        .into_reader()
        .take((2 * 1024 * 1024 + 1) as u64)
        .read_to_end(&mut raw_meta)
    {
        return UpdateCheckOutcome::Error(format!("Invalid release metadata: {e}"));
    }
    if raw_meta.len() > 2 * 1024 * 1024 {
        return UpdateCheckOutcome::Error("Release metadata exceeded size limit.".to_string());
    }
    let gh: GhRelease = match serde_json::from_slice(&raw_meta) {
        Ok(v) => v,
        Err(e) => {
            return UpdateCheckOutcome::Error(format!("Invalid release metadata: {e}"));
        }
    };

    let tag = gh.tag_name.unwrap_or_default();
    if tag.is_empty() {
        return UpdateCheckOutcome::UpToDate {
            current: current_version.to_string(),
            latest: None,
        };
    }

    let clean_ver = tag.trim().trim_start_matches(['v', 'V']).to_string();
    if !is_newer_version(current_version, &clean_ver) {
        return UpdateCheckOutcome::UpToDate {
            current: current_version.to_string(),
            latest: Some(clean_ver),
        };
    }

    let apk = gh.assets.unwrap_or_default().into_iter().find(|a| {
        a.name.to_ascii_lowercase().ends_with(".apk")
            && is_trusted_update_url(&a.browser_download_url)
    });

    let Some(asset) = apk else {
        return UpdateCheckOutcome::Error(format!(
            "Release {tag} was found, but no .apk file is attached yet."
        ));
    };

    let published_date = gh
        .published_at
        .as_deref()
        .and_then(|s| s.split('T').next())
        .unwrap_or("")
        .to_string();

    let title = gh
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Manticore Rust Launcher {tag}"));

    let notes = gh
        .body
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Performance improvements and bug fixes.".to_string());

    let apk_sha256 = parse_sha256_digest(asset.digest.as_deref());

    UpdateCheckOutcome::Available(ReleaseInfo {
        version: clean_ver,
        tag,
        title,
        notes,
        published_date,
        apk_name: asset.name,
        apk_url: asset.browser_download_url,
        apk_size: asset.size,
        apk_sha256,
    })
}

fn is_trusted_update_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        || trimmed.contains('\\')
    {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let path_and_query = &rest[auth_end..];
    let path = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let path_lower = path.to_ascii_lowercase();
    if path.contains("..")
        || path_lower.contains("%2e")
        || path_lower.contains("%2f")
        || path_lower.contains("%5c")
    {
        return false;
    }
    let host = match authority.split_once(':') {
        Some((h, port)) if port == "443" => h.trim_end_matches('.').to_ascii_lowercase(),
        Some(_) => return false,
        None => authority.trim_end_matches('.').to_ascii_lowercase(),
    };
    if host == "github.com" {
        let prefix = format!("/{GITHUB_REPO}/releases/download/");
        return path.starts_with(&prefix);
    }
    host == "objects.githubusercontent.com" || host == "release-assets.githubusercontent.com"
}

pub fn download_apk<F>(
    url: &str,
    cache_dir: &str,
    expected_size: u64,
    expected_sha256: Option<&str>,
    mut on_progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64),
{
    if !is_trusted_update_url(url) {
        return Err("Untrusted update download URL (HTTPS GitHub host required).".to_string());
    }
    if expected_size > MAX_APK_BYTES {
        return Err("Update APK exceeds 120 MB safety limit.".to_string());
    }
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(12))
        .timeout_read(Duration::from_secs(60))
        .build();

    let mut cur_url = url.trim().to_string();
    let mut resp_opt = None;
    for _ in 0..=5 {
        if !is_trusted_update_url(&cur_url) {
            return Err("Untrusted redirect target during update download.".to_string());
        }
        let r = agent
            .get(&cur_url)
            .set("User-Agent", "Manticore-Rust-Launcher-Updater/1.0")
            .call()
            .map_err(|e| format!("Download failed: {e}"))?;
        if matches!(r.status(), 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = r.header("Location") else {
                return Err("Redirect missing Location header.".to_string());
            };
            let loc_trimmed = loc.trim();
            if loc_trimmed.starts_with("https://") {
                cur_url = loc_trimmed.to_string();
            } else {
                return Err("Redirect target must be an absolute HTTPS URL.".to_string());
            }
            continue;
        }
        if !(200..=299).contains(&r.status()) {
            return Err(format!("Download failed with HTTP {}", r.status()));
        }
        resp_opt = Some(r);
        break;
    }
    let resp = resp_opt.ok_or_else(|| "Too many redirects during update download.".to_string())?;

    if let Some(cl) = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
    {
        if cl > MAX_APK_BYTES {
            return Err("Update APK Content-Length exceeds 120 MB safety limit.".to_string());
        }
        if expected_size > 0 && cl != expected_size {
            return Err("Update APK Content-Length mismatch.".to_string());
        }
    }

    let content_len = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(expected_size);

    let mut dir = PathBuf::from(cache_dir);
    let _ = fs::create_dir_all(&dir);
    dir.push("astryx_update.apk.part");
    let part_path = dir;
    let final_path = PathBuf::from(cache_dir).join("astryx_update.apk");

    let mut file = File::create(&part_path)
        .map_err(|e| format!("Could not write APK to cache: {e}"))?;

    let mut reader = resp.into_reader();
    let mut buf = [0u8; 32 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_report: u64 = 0;
    let mut checked_header = false;
    let mut hasher = Sha256::new();

    let stream_res: Result<(), String> = (|| {
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("Network interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            if !checked_header {
                checked_header = true;
                if n < 4 || &buf[0..4] != b"PK\x03\x04" {
                    return Err("Downloaded file is not a valid Android APK.".to_string());
                }
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])
                .map_err(|e| format!("Storage write error: {e}"))?;
            downloaded += n as u64;
            if downloaded > MAX_APK_BYTES {
                return Err("Downloaded APK exceeded 120 MB safety limit.".to_string());
            }
            if downloaded.saturating_sub(last_report) >= 128 * 1024 {
                last_report = downloaded;
                on_progress(downloaded, content_len.max(downloaded));
            }
        }
        file.flush().map_err(|e| format!("Flush error: {e}"))?;
        Ok(())
    })();

    drop(file);
    if let Err(e) = stream_res {
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }

    if downloaded < 100_000 {
        let _ = fs::remove_file(&part_path);
        return Err("Downloaded APK was unexpectedly small.".to_string());
    }
    if expected_size > 0 && downloaded != expected_size {
        let _ = fs::remove_file(&part_path);
        return Err("Downloaded APK size mismatch.".to_string());
    }
    if let Some(exp_hex) = expected_sha256 {
        let got_hex = hasher.finalize_hex();
        if got_hex != exp_hex.to_ascii_lowercase() {
            let _ = fs::remove_file(&part_path);
            return Err("Downloaded APK SHA-256 checksum mismatch.".to_string());
        }
    }

    on_progress(downloaded, content_len.max(downloaded));

    let _ = fs::remove_file(&final_path);
    if let Err(e) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(format!("Could not finalize APK file: {e}"));
    }

    Ok(final_path.to_string_lossy().to_string())
}
