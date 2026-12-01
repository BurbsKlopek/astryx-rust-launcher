use serde::Deserialize;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

pub const GITHUB_REPO: &str = "BurbsKlopek/astryx-rust-launcher";
const RELEASES_API_URL: &str =
    "https://api.github.com/repos/BurbsKlopek/astryx-rust-launcher/releases/latest";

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
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    parse_semver(latest) > parse_semver(current)
}

pub fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

pub fn check_for_update(current_version: &str) -> UpdateCheckOutcome {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12))
        .build();

    let resp = match agent
        .get(RELEASES_API_URL)
        .set("User-Agent", &format!("Astryx-Rust-Launcher/{current_version}"))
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

    let apk = gh
        .assets
        .unwrap_or_default()
        .into_iter()
        .find(|a| {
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
        .unwrap_or_else(|| format!("Astryx Rust Launcher {tag}"));

    let notes = gh
        .body
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Performance improvements and bug fixes.".to_string());

    UpdateCheckOutcome::Available(ReleaseInfo {
        version: clean_ver,
        tag,
        title,
        notes,
        published_date,
        apk_name: asset.name,
        apk_url: asset.browser_download_url,
        apk_size: asset.size,
    })
}

const MAX_APK_BYTES: u64 = 120 * 1024 * 1024;

fn is_trusted_update_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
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
    let path = &rest[auth_end..];
    let host = match authority.split_once(':') {
        Some((h, port)) if port == "443" => h.to_ascii_lowercase(),
        Some(_) => return false,
        None => authority.to_ascii_lowercase(),
    };
    if host == "github.com" {
        let prefix = format!("/{GITHUB_REPO}/");
        return path.starts_with(&prefix);
    }
    host == "objects.githubusercontent.com" || host == "release-assets.githubusercontent.com"
}

pub fn download_apk<F>(
    url: &str,
    cache_dir: &str,
    expected_size: u64,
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
            .set("User-Agent", "Astryx-Rust-Launcher-Updater/1.0")
            .call()
            .map_err(|e| format!("Download failed: {e}"))?;
        if matches!(r.status(), 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = r.header("Location") else {
                return Err("Redirect missing Location header.".to_string());
            };
            cur_url = loc.trim().to_string();
            continue;
        }
        resp_opt = Some(r);
        break;
    }
    let resp = resp_opt.ok_or_else(|| "Too many redirects during update download.".to_string())?;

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
                let _ = fs::remove_file(&part_path);
                return Err("Downloaded file is not a valid Android APK.".to_string());
            }
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Storage write error: {e}"))?;
        downloaded += n as u64;
        if downloaded > MAX_APK_BYTES {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("Downloaded APK exceeded 120 MB safety limit.".to_string());
        }
        if downloaded.saturating_sub(last_report) >= 128 * 1024 {
            last_report = downloaded;
            on_progress(downloaded, content_len.max(downloaded));
        }
    }

    file.flush().map_err(|e| format!("Flush error: {e}"))?;
    drop(file);

    if downloaded < 100_000 {
        let _ = fs::remove_file(&part_path);
        return Err("Downloaded APK was unexpectedly small.".to_string());
    }
    if expected_size > 0 && downloaded != expected_size {
        let _ = fs::remove_file(&part_path);
        return Err("Downloaded APK size mismatch.".to_string());
    }

    on_progress(downloaded, content_len.max(downloaded));

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path)
        .map_err(|e| format!("Could not finalize APK file: {e}"))?;

    Ok(final_path.to_string_lossy().to_string())
}
