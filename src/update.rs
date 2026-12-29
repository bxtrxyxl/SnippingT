//! GitHub release discovery for in-app updates (works from any PC, no tokens needed).
#![allow(dead_code)]

use std::cmp::Ordering;
use std::fs;
use std::path::PathBuf;

use crate::http::{download_file, encode_path_segment, http_get, parse_url, resolve_redirect, Downloaded};

pub const DEFAULT_REPO: &str = "bxtrxyxl/SnippingT";
const COMPILE_TIME_REPO: Option<&str> = option_env!("SNIPPINGT_GITHUB_REPO");
const MAX_JSON_BYTES: usize = 1024 * 1024;
const MAX_SHA_BYTES: usize = 4096;
pub const UPDATE_TEMP_SUBDIR: &str = "SnippingT-Update";
pub const SETUP_ASSET_NAME: &str = "SnippingT-Setup.exe";

/// GitHub repository slug `owner/name`: runtime env override -> build-time env -> default.
pub fn github_repo() -> String {
    if let Ok(v) = std::env::var("SNIPPINGT_GITHUB_REPO") {
        let v = v.trim().trim_matches('/').to_string();
        if is_valid_repo_slug(&v) {
            return v;
        }
    }
    COMPILE_TIME_REPO
        .map(|s| s.trim().trim_matches('/'))
        .filter(|s| is_valid_repo_slug(s))
        .unwrap_or(DEFAULT_REPO)
        .to_string()
}

fn is_valid_repo_slug(s: &str) -> bool {
    let mut parts = s.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.len() <= 100
            && !p.contains("..")
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    ok(owner) && ok(name)
}

// ---------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

pub fn parse_version(s: &str) -> Option<Version> {
    let s = s.trim();
    let s = s
        .strip_prefix('v')
        .or_else(|| s.strip_prefix('V'))
        .unwrap_or(s);
    let s = s.split('+').next().unwrap_or(s);
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
        Some(_) => return None,
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut nums = [0u64; 3];
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums[i] = p.parse().ok()?;
    }
    Some(Version { major: nums[0], minor: nums[1], patch: nums[2], pre })
}

pub fn version_cmp(a: &Version, b: &Version) -> Ordering {
    (a.major, a.minor, a.patch)
        .cmp(&(b.major, b.minor, b.patch))
        .then_with(|| match (&a.pre, &b.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => x.cmp(y),
        })
}

/// True when `latest` is a valid version strictly newer than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => version_cmp(&l, &c) == Ordering::Greater,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Release metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub tag: String,
    pub version: String,
    pub html_url: String,
    pub notes: String,
    pub assets: Vec<Asset>,
}

fn valid_sha256_hex(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_sha256_digest(s: &str) -> Option<String> {
    let hex = s.strip_prefix("sha256:")?;
    valid_sha256_hex(hex)
}

/// Parse `"<64 hex>  SnippingT-Setup.exe"` (sha256sum-style sidecar file).
pub fn parse_sha256_file(text: &str) -> Option<String> {
    let first = text.split_whitespace().next()?;
    valid_sha256_hex(first)
}

pub fn parse_release_json(body: &str) -> Result<Release, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("некорректный ответ GitHub: {e}"))?;
    if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
        return Err(format!("GitHub: {msg}"));
    }
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if tag.is_empty() {
        return Err("в ответе GitHub нет tag_name".into());
    }
    let html_url = v
        .get("html_url")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();
    let notes = v.get("body").and_then(|t| t.as_str()).unwrap_or("").to_string();
    let mut assets = Vec::new();
    if let Some(arr) = v.get("assets").and_then(|a| a.as_array()) {
        for a in arr {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let url = a
                .get("browser_download_url")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() || url.is_empty() {
                continue;
            }
            let size = a.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
            let sha256 = a.get("digest").and_then(|x| x.as_str()).and_then(parse_sha256_digest);
            assets.push(Asset { name, url, size, sha256 });
        }
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    Ok(Release { tag, version, html_url, notes, assets })
}

pub fn pick_setup_asset(assets: &[Asset]) -> Option<&Asset> {
    assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(SETUP_ASSET_NAME))
        .or_else(|| {
            assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.starts_with("snippingt-setup") && n.ends_with(".exe")
            })
        })
}

pub fn pick_sha_asset<'a>(assets: &'a [Asset], setup_name: &str) -> Option<&'a Asset> {
    let wanted = format!("{setup_name}.sha256");
    assets.iter().find(|a| a.name.eq_ignore_ascii_case(&wanted))
}

fn tag_from_release_location(loc: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = loc.find(marker)?;
    let rest = &loc[idx + marker.len()..];
    let tag = rest.split(['?', '#']).next().unwrap_or(rest).trim_end_matches('/');
    if tag.is_empty() || tag.contains('/') {
        None
    } else {
        Some(tag.to_string())
    }
}

/// Latest published GitHub release. Uses the REST API; if it is rate-limited or unavailable,
/// falls back to the redirect of `github.com/<repo>/releases/latest`.
pub fn fetch_latest_release(repo: &str) -> Result<Release, String> {
    let repo = repo.trim_matches('/');
    if !is_valid_repo_slug(repo) {
        return Err(format!("некорректный репозиторий: {repo}"));
    }
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let api_headers = [
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let api_err: String;
    match http_get(&api_url, &api_headers, MAX_JSON_BYTES, true) {
        Ok(r) if r.status == 200 => match parse_release_json(&String::from_utf8_lossy(&r.body)) {
            Ok(rel) => return Ok(rel),
            Err(e) => api_err = e,
        },
        Ok(r) if r.status == 404 => api_err = "релизы на GitHub ещё не опубликованы".into(),
        Ok(r) if r.status == 403 || r.status == 429 => {
            api_err = "исчерпан лимит запросов GitHub API".into()
        }
        Ok(r) => api_err = format!("GitHub API вернул код {}", r.status),
        Err(e) => api_err = e,
    }

    let latest_url = format!("https://github.com/{repo}/releases/latest");
    match http_get(&latest_url, &[], 0, false) {
        Ok(r) if matches!(r.status, 301 | 302 | 303 | 307 | 308) => {
            let loc = r.location.unwrap_or_default();
            let Some(tag) = tag_from_release_location(&loc) else {
                return Err(format!("{api_err}; не удалось определить тег последнего релиза"));
            };
            let base = parse_url(&latest_url)?;
            let html_url = resolve_redirect(&base, &loc)?;
            let tag_enc = encode_path_segment(&tag);
            let setup_url =
                format!("https://github.com/{repo}/releases/download/{tag_enc}/{SETUP_ASSET_NAME}");
            let sha_url = format!("{setup_url}.sha256");
            let assets = vec![
                Asset {
                    name: SETUP_ASSET_NAME.into(),
                    url: setup_url,
                    size: 0,
                    sha256: None,
                },
                Asset {
                    name: format!("{SETUP_ASSET_NAME}.sha256"),
                    url: sha_url,
                    size: 0,
                    sha256: None,
                },
            ];
            Ok(Release {
                version: tag.trim_start_matches(['v', 'V']).to_string(),
                tag,
                html_url,
                notes: String::new(),
                assets,
            })
        }
        Ok(r) if r.status == 404 => Err(format!("{api_err}; на GitHub нет опубликованных релизов")),
        Ok(r) => Err(format!("{api_err}; веб-страница релизов вернула код {}", r.status)),
        Err(e) => Err(format!("{api_err}; {e}")),
    }
}

// ---------------------------------------------------------------------------
// Update info / download
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub repo: String,
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub html_url: String,
    pub notes: String,
    pub setup_asset: Option<Asset>,
    pub sha_asset: Option<Asset>,
}

pub fn check_for_update(current_version: &str) -> Result<UpdateInfo, String> {
    let repo = github_repo();
    let release = fetch_latest_release(&repo)?;
    if parse_version(&release.version).is_none() {
        return Err(format!("не удалось разобрать версию релиза «{}»", release.version));
    }
    let setup_asset = pick_setup_asset(&release.assets).cloned();
    let sha_asset = setup_asset
        .as_ref()
        .and_then(|a| pick_sha_asset(&release.assets, &a.name))
        .cloned();
    let update_available = is_newer(&release.version, current_version);
    Ok(UpdateInfo {
        repo,
        current_version: current_version.to_string(),
        latest_version: release.version,
        update_available,
        html_url: release.html_url,
        notes: release.notes,
        setup_asset,
        sha_asset,
    })
}

pub fn update_temp_dir() -> PathBuf {
    std::env::temp_dir().join(UPDATE_TEMP_SUBDIR)
}

/// Best-effort removal of previously downloaded setup files (e.g. left over from an update
/// that has already been installed). Files still locked by a running installer are skipped.
pub fn cleanup_update_temp() {
    let dir = update_temp_dir();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let _ = fs::remove_file(&path);
            }
        }
    }
    let _ = fs::remove_dir(&dir);
}

/// Download the newest release's setup into `%TEMP%\SnippingT-Update` and verify SHA-256
/// (from the GitHub asset digest, or from the `.sha256` sidecar asset next to it).
pub fn download_and_verify_update(
    info: &UpdateInfo,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Downloaded, String> {
    let asset = info
        .setup_asset
        .as_ref()
        .ok_or_else(|| "в последнем релизе нет файла SnippingT-Setup.exe".to_string())?;
    if !asset.url.starts_with("https://") {
        return Err("ссылка на обновление должна использовать HTTPS".into());
    }
    let mut sha = asset.sha256.clone();
    if sha.is_none() {
        if let Some(sidecar) = &info.sha_asset {
            if sidecar.url.starts_with("https://") {
                if let Ok(r) = http_get(&sidecar.url, &[], MAX_SHA_BYTES, true) {
                    if r.status == 200 {
                        sha = parse_sha256_file(&String::from_utf8_lossy(&r.body));
                    }
                }
            }
        }
    }
    let dir = update_temp_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("не удалось создать папку обновления: {e}"))?;
    let safe_ver: String = info
        .latest_version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dest = dir.join(format!("SnippingT-Setup-{safe_ver}.exe"));
    let expected_size = if asset.size > 0 { Some(asset.size) } else { None };
    download_file(&asset.url, &dest, expected_size, sha.as_deref(), progress)
}

/// Open an https URL in the default browser (for the release page link).
pub fn open_url(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    let _ = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert!(is_newer("0.3.0", "0.2.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("0.3.1", "0.3.0"));
        assert!(is_newer("1.0", "0.99.99"));
        assert!(is_newer("0.3.0", "0.3.0-rc.1"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("v0.2.9", "0.3.0"));
        assert!(!is_newer("0.3.0-rc.1", "0.3.0"));
        assert!(!is_newer("not-a-version", "0.3.0"));
        assert!(!is_newer("0.4.0", "garbage"));
        assert_eq!(parse_version("v0.3.0+build5"), Some(Version { major: 0, minor: 3, patch: 0, pre: None }));
        assert_eq!(parse_version("0.3"), Some(Version { major: 0, minor: 3, patch: 0, pre: None }));
        assert!(parse_version("0.3.x").is_none());
        assert!(parse_version("").is_none());
    }

    #[test]
    fn parses_github_release_json_and_picks_assets() {
        let json = r#"{
            "tag_name": "v0.4.0",
            "html_url": "https://github.com/bxtrxyxl/SnippingT/releases/tag/v0.4.0",
            "body": "Notes here",
            "assets": [
                {"name": "SnippingT-Uninstall.exe", "browser_download_url": "https://github.com/bxtrxyxl/SnippingT/releases/download/v0.4.0/SnippingT-Uninstall.exe", "size": 300000},
                {"name": "SnippingT-Setup.exe", "browser_download_url": "https://github.com/bxtrxyxl/SnippingT/releases/download/v0.4.0/SnippingT-Setup.exe", "size": 25000000, "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"},
                {"name": "SnippingT-Setup.exe.sha256", "browser_download_url": "https://github.com/bxtrxyxl/SnippingT/releases/download/v0.4.0/SnippingT-Setup.exe.sha256", "size": 90}
            ]
        }"#;
        let rel = parse_release_json(json).unwrap();
        assert_eq!(rel.tag, "v0.4.0");
        assert_eq!(rel.version, "0.4.0");
        assert_eq!(rel.notes, "Notes here");
        assert_eq!(rel.assets.len(), 3);
        let setup = pick_setup_asset(&rel.assets).unwrap();
        assert_eq!(setup.name, "SnippingT-Setup.exe");
        assert_eq!(setup.size, 25_000_000);
        assert_eq!(
            setup.sha256.as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        let sha_asset = pick_sha_asset(&rel.assets, &setup.name).unwrap();
        assert_eq!(sha_asset.name, "SnippingT-Setup.exe.sha256");
        // Malformed digest is ignored rather than trusted.
        let bad = r#"{"tag_name":"v1.0.0","assets":[{"name":"SnippingT-Setup.exe","browser_download_url":"https://x/y","digest":"sha256:zzzz"}]}"#;
        let rel_bad = parse_release_json(bad).unwrap();
        assert_eq!(rel_bad.assets[0].sha256, None);
        // API error payloads surface a readable message.
        assert!(parse_release_json(r#"{"message":"Not Found"}"#).is_err());
        assert!(parse_release_json("{}").is_err());
    }

    #[test]
    fn parses_sha256_sidecar_and_fallback_location() {
        let hex = "ABCDEF0123456789abcdef0123456789ABCDEF0123456789abcdef0123456789";
        assert_eq!(parse_sha256_file(&format!("{hex} *SnippingT-Setup.exe\n")), Some(hex.to_ascii_lowercase()));
        assert_eq!(parse_sha256_file("garbage"), None);
        assert_eq!(parse_sha256_file(""), None);
        assert_eq!(
            tag_from_release_location("https://github.com/bxtrxyxl/SnippingT/releases/tag/v0.4.0"),
            Some("v0.4.0".into())
        );
        assert_eq!(tag_from_release_location("https://example.com/x"), None);
        assert!(is_valid_repo_slug("bxtrxyxl/SnippingT"));
        assert!(!is_valid_repo_slug("a/b/c"));
        assert!(!is_valid_repo_slug("../evil"));
        assert!(!is_valid_repo_slug("owner/"));
    }

    /// Manual live check against GitHub (ignored by default):
    /// `cargo test --bin SnippingT-Setup live_github -- --ignored --nocapture`
    /// With `SNIPPINGT_LIVE_DOWNLOAD=1` it also downloads and verifies the release setup.
    #[test]
    #[ignore]
    fn live_github_check_and_optional_download() {
        let info = check_for_update("0.0.1").expect("live GitHub release check failed");
        println!(
            "repo={} latest={} tag_html={} asset={:?} sha={:?}",
            info.repo,
            info.latest_version,
            info.html_url,
            info.setup_asset.as_ref().map(|a| (&a.name, a.size, &a.sha256)),
            info.sha_asset.as_ref().map(|a| &a.name)
        );
        assert!(info.update_available, "0.0.1 must be older than any published release");
        assert!(info.setup_asset.is_some(), "release has no setup asset");
        let same = check_for_update(&info.latest_version).unwrap();
        assert!(!same.update_available, "current version must not be newer than itself");
        if std::env::var("SNIPPINGT_LIVE_DOWNLOAD").as_deref() == Ok("1") {
            let dl = download_and_verify_update(&info, &mut |_, _| {}).expect("download failed");
            println!("downloaded {} bytes sha256={} path={}", dl.size, dl.sha256, dl.path.display());
            assert!(dl.size > 1_000_000);
            let _ = std::fs::remove_file(&dl.path);
            let _ = std::fs::remove_dir(update_temp_dir());
        }
    }
}
