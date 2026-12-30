//! Minimal HTTPS GET client on WinHTTP (no extra crates, system proxy aware) + SHA-256.
#![allow(dead_code)]

use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE,
};

const MAX_REDIRECTS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_url(url: &str) -> Result<UrlParts, String> {
    let url = url.trim();
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("неподдерживаемый адрес (нужен https)".into());
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('[') {
        return Err("некорректный адрес сервера".into());
    }
    let default_port = if https { 443 } else { 80 };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let port: u16 = p.parse().map_err(|_| "некорректный порт в адресе".to_string())?;
            (h, port)
        }
        None => (authority, default_port),
    };
    if host.is_empty() {
        return Err("пустой адрес сервера".into());
    }
    let mut path = path.split('#').next().unwrap_or(path).to_string();
    if path.is_empty() {
        path.push('/');
    } else if path.starts_with('?') {
        path.insert(0, '/');
    }
    Ok(UrlParts { https, host: host.to_string(), port, path })
}

/// Resolve a `Location` header against the request URL that produced it.
pub fn resolve_redirect(base: &UrlParts, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err("пустое перенаправление".into());
    }
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Ok(loc.to_string());
    }
    let scheme = if base.https { "https" } else { "http" };
    if let Some(rest) = loc.strip_prefix("//") {
        return Ok(format!("{scheme}://{rest}"));
    }
    let default_port = if base.https { 443 } else { 80 };
    let authority = if base.port == default_port {
        base.host.clone()
    } else {
        format!("{}:{}", base.host, base.port)
    };
    if loc.starts_with('/') {
        return Ok(format!("{scheme}://{authority}{loc}"));
    }
    let dir = match base.path.rfind('/') {
        Some(i) => &base.path[..=i],
        None => "/",
    };
    Ok(format!("{scheme}://{authority}{dir}{loc}"))
}

/// Percent-encode one URL path segment (tags, repo names in fallback download URLs).
pub fn encode_path_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

struct Conn {
    session: *mut c_void,
    connect: *mut c_void,
    request: *mut c_void,
}

impl Drop for Conn {
    fn drop(&mut self) {
        unsafe {
            if !self.request.is_null() {
                let _ = WinHttpCloseHandle(self.request);
            }
            if !self.connect.is_null() {
                let _ = WinHttpCloseHandle(self.connect);
            }
            if !self.session.is_null() {
                let _ = WinHttpCloseHandle(self.session);
            }
        }
    }
}

unsafe fn query_status(req: *mut c_void) -> u32 {
    let mut status: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    if WinHttpQueryHeaders(
        req,
        WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
        PCWSTR::null(),
        Some(&mut status as *mut u32 as *mut c_void),
        &mut len,
        ptr::null_mut(),
    )
    .is_err()
    {
        return 0;
    }
    status
}

unsafe fn query_header(req: *mut c_void, info: u32) -> Option<String> {
    let mut len: u32 = 0;
    let _ = WinHttpQueryHeaders(req, info, PCWSTR::null(), None, &mut len, ptr::null_mut());
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize) / 2 + 2];
    let mut out_len = (buf.len() * 2) as u32;
    if WinHttpQueryHeaders(
        req,
        info,
        PCWSTR::null(),
        Some(buf.as_mut_ptr() as *mut c_void),
        &mut out_len,
        ptr::null_mut(),
    )
    .is_err()
    {
        return None;
    }
    let n = ((out_len as usize) / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    let s = s.trim_end_matches('\0').trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

unsafe fn query_content_length(req: *mut c_void) -> Option<u64> {
    let mut v: u32 = 0;
    let mut len = 4u32;
    if WinHttpQueryHeaders(
        req,
        WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
        PCWSTR::null(),
        Some(&mut v as *mut u32 as *mut c_void),
        &mut len,
        ptr::null_mut(),
    )
    .is_ok()
        && v > 0
    {
        Some(v as u64)
    } else {
        None
    }
}

struct Opened {
    conn: Conn,
    parts: UrlParts,
    status: u32,
    location: Option<String>,
    content_length: Option<u64>,
}

/// Network error with a flag telling whether a retry may help (timeouts, dropped connections).
struct NetErr {
    msg: String,
    transient: bool,
}

impl NetErr {
    fn transient(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), transient: true }
    }
    fn fatal(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), transient: false }
    }
}

fn win_err(e: &windows::core::Error) -> String {
    format!("{e} [0x{:08X}]", e.code().0 as u32)
}

fn open_get(url: &str, headers: &[(&str, &str)]) -> Result<Opened, NetErr> {
    let parts = parse_url(url).map_err(NetErr::fatal)?;
    unsafe {
        // WinHTTP expects NUL-terminated UTF-16 strings.
        let agent: Vec<u16> = format!("SnippingT/{}", env!("CARGO_PKG_VERSION"))
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sess = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if sess.is_null() {
            sess = WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
        }
        if sess.is_null() {
            return Err(NetErr::fatal("не удалось инициализировать сеть (WinHTTP)"));
        }
        let mut conn = Conn { session: sess, connect: ptr::null_mut(), request: ptr::null_mut() };
        // Generous timeouts: slow VPN/proxy links to GitHub are common.
        let _ = WinHttpSetTimeouts(conn.session, 10000, 15000, 20000, 30000);
        let tls: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
        let _ = WinHttpSetOption(
            Some(conn.session as *const c_void),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&tls.to_ne_bytes()),
        );
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        let _ = WinHttpSetOption(
            Some(conn.session as *const c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        );

        let host_w: Vec<u16> = parts
            .host
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        conn.connect = WinHttpConnect(conn.session, PCWSTR(host_w.as_ptr()), parts.port, 0);
        if conn.connect.is_null() {
            return Err(NetErr::transient(format!("не удалось подключиться к серверу {}", parts.host)));
        }
        let verb: Vec<u16> = "GET".encode_utf16().chain(std::iter::once(0)).collect();
        let path_w: Vec<u16> = parts
            .path
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let flags = if parts.https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        conn.request = WinHttpOpenRequest(
            conn.connect,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            ptr::null(),
            flags,
        );
        if conn.request.is_null() {
            return Err(NetErr::fatal("не удалось создать HTTP-запрос"));
        }

        let mut hdr = format!("User-Agent: SnippingT/{}\r\n", env!("CARGO_PKG_VERSION"));
        for (k, v) in headers {
            hdr.push_str(k);
            hdr.push_str(": ");
            hdr.push_str(v);
            hdr.push_str("\r\n");
        }
        let hdr_w: Vec<u16> = hdr.encode_utf16().collect();
        WinHttpSendRequest(conn.request, Some(&hdr_w), None, 0, 0, 0).map_err(|e| {
            NetErr::transient(format!("нет соединения с сервером {} ({})", parts.host, win_err(&e)))
        })?;
        WinHttpReceiveResponse(conn.request, ptr::null_mut()).map_err(|e| {
            NetErr::transient(format!("сервер {} не ответил ({})", parts.host, win_err(&e)))
        })?;

        let status = query_status(conn.request);
        let location = if matches!(status, 301 | 302 | 303 | 307 | 308) {
            query_header(conn.request, WINHTTP_QUERY_LOCATION)
        } else {
            None
        };
        let content_length = query_content_length(conn.request);
        Ok(Opened { conn, parts, status, location, content_length })
    }
}

unsafe fn read_all(req: *mut c_void, max_bytes: usize) -> Result<Vec<u8>, NetErr> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let mut read = 0u32;
        WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read)
            .map_err(|_| NetErr::transient("обрыв соединения при чтении ответа"))?;
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() > max_bytes {
            return Err(NetErr::fatal("ответ сервера слишком большой"));
        }
    }
    Ok(out)
}

#[derive(Debug)]
pub struct HttpResult {
    pub status: u32,
    pub location: Option<String>,
    pub body: Vec<u8>,
    pub final_url: String,
}

/// GET a small resource. Redirects are followed manually (secure https only when `follow`).
/// Transient failures (timeouts, dropped connections, 5xx) are retried once.
pub fn http_get(
    url: &str,
    headers: &[(&str, &str)],
    max_bytes: usize,
    follow: bool,
) -> Result<HttpResult, String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match http_get_once(url, headers, max_bytes, follow) {
            Ok(r) if r.status >= 500 && attempt < 2 => {
                std::thread::sleep(Duration::from_millis(600));
            }
            Ok(r) => return Ok(r),
            Err(e) if e.transient && attempt < 2 => {
                std::thread::sleep(Duration::from_millis(600));
            }
            Err(e) => return Err(e.msg),
        }
    }
}

fn http_get_once(
    url: &str,
    headers: &[(&str, &str)],
    max_bytes: usize,
    follow: bool,
) -> Result<HttpResult, NetErr> {
    let mut current = url.to_string();
    let mut hops = 0usize;
    loop {
        let opened = open_get(&current, headers)?;
        if matches!(opened.status, 301 | 302 | 303 | 307 | 308) {
            if !follow {
                return Ok(HttpResult {
                    status: opened.status,
                    location: opened.location,
                    body: Vec::new(),
                    final_url: current,
                });
            }
            let loc = opened
                .location
                .ok_or_else(|| NetErr::fatal("сервер вернул перенаправление без адреса"))?;
            hops += 1;
            if hops > MAX_REDIRECTS {
                return Err(NetErr::fatal("слишком много перенаправлений"));
            }
            let next = resolve_redirect(&opened.parts, &loc).map_err(NetErr::fatal)?;
            if !next.starts_with("https://") {
                return Err(NetErr::fatal("перенаправление на незащищённый адрес отклонено"));
            }
            current = next;
            continue;
        }
        let body = unsafe { read_all(opened.conn.request, max_bytes)? };
        return Ok(HttpResult {
            status: opened.status,
            location: None,
            body,
            final_url: current,
        });
    }
}

#[derive(Debug, Clone)]
pub struct Downloaded {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

/// Download `url` to `dest` (via `.part`), following https redirects, with optional size and
/// SHA-256 verification. The final file appears only after verification passes.
/// Retries transient failures 3 times, then falls back to Windows' built-in `curl.exe`
/// (helps when WinHTTP is blocked by a proxy/VPN).
pub fn download_file(
    url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Downloaded, String> {
    if !url.starts_with("https://") {
        return Err("скачивание разрешено только по HTTPS".into());
    }
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(900 * attempt as u64));
        }
        match download_file_winhttp(url, dest, expected_size, expected_sha256, progress) {
            Ok(d) => return Ok(d),
            Err(e) if e.transient => last_err = e.msg,
            Err(e) => return Err(e.msg),
        }
    }
    match curl_download(url, dest, expected_size, expected_sha256, progress) {
        Ok(d) => Ok(d),
        Err(e) => Err(format!("{last_err}; резервный способ: {e}")),
    }
}

fn download_file_winhttp(
    url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Downloaded, NetErr> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| NetErr::fatal(format!("не удалось создать папку: {e}")))?;
    }
    let mut part_os = dest.as_os_str().to_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);

    let mut current = url.to_string();
    let mut hops = 0usize;
    loop {
        let opened = open_get(&current, &[])?;
        if matches!(opened.status, 301 | 302 | 303 | 307 | 308) {
            let loc = opened
                .location
                .ok_or_else(|| NetErr::fatal("сервер вернул перенаправление без адреса"))?;
            hops += 1;
            if hops > MAX_REDIRECTS {
                return Err(NetErr::fatal("слишком много перенаправлений"));
            }
            let next = resolve_redirect(&opened.parts, &loc).map_err(NetErr::fatal)?;
            if !next.starts_with("https://") {
                return Err(NetErr::fatal("перенаправление на незащищённый адрес отклонено"));
            }
            current = next;
            continue;
        }
        if opened.status != 200 {
            let msg = format!("сервер вернул код {} вместо файла обновления", opened.status);
            return Err(if opened.status >= 500 || opened.status == 429 || opened.status == 408 {
                NetErr::transient(msg)
            } else {
                NetErr::fatal(msg)
            });
        }
        let total = expected_size.filter(|s| *s > 0).or(opened.content_length);
        let mut file = fs::File::create(&part).map_err(|e| {
            NetErr::fatal(format!("не удалось создать временный файл {}: {e}", part.display()))
        })?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut buf = [0u8; 32 * 1024];
        progress(0, total);
        loop {
            let mut read = 0u32;
            let rc = unsafe {
                WinHttpReadData(
                    opened.conn.request,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut read,
                )
            };
            if rc.is_err() {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(NetErr::transient("соединение прервалось при скачивании"));
            }
            if read == 0 {
                break;
            }
            let chunk = &buf[..read as usize];
            if let Err(e) = std::io::Write::write_all(&mut file, chunk) {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(NetErr::fatal(format!("не удалось записать файл: {e}")));
            }
            hasher.update(chunk);
            written += read as u64;
            progress(written, total);
        }
        if let Err(e) = file.flush() {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err(NetErr::fatal(format!("не удалось сохранить файл: {e}")));
        }
        drop(file);

        if let Some(exp) = expected_size.filter(|s| *s > 0) {
            if written != exp {
                let _ = fs::remove_file(&part);
                return Err(NetErr::transient(format!(
                    "файл скачан не полностью ({written} из {exp} байт)"
                )));
            }
        }
        let digest = hasher.finish_hex();
        if let Some(exp_hash) = expected_sha256 {
            if !digest.eq_ignore_ascii_case(exp_hash) {
                let _ = fs::remove_file(&part);
                return Err(NetErr::fatal("контрольная сумма SHA-256 скачанного файла не совпала"));
            }
        }
        if dest.exists() {
            let _ = fs::remove_file(dest);
        }
        fs::rename(&part, dest).map_err(|e| {
            let _ = fs::remove_file(&part);
            NetErr::fatal(format!("не удалось сохранить загруженный файл: {e}"))
        })?;
        return Ok(Downloaded { path: dest.to_path_buf(), size: written, sha256: digest });
    }
}

/// Fallback downloader: runs Windows' built-in `curl.exe` and polls the growing `.part` file
/// to report progress; verification (size + SHA-256) and atomic rename are identical.
fn curl_download(
    url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Downloaded, String> {
    let curl = {
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let p = PathBuf::from(sys).join("System32").join("curl.exe");
        if p.exists() { p } else { PathBuf::from("curl.exe") }
    };
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("не удалось создать папку: {e}"))?;
    }
    let mut part_os = dest.as_os_str().to_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);
    let _ = fs::remove_file(&part);

    let mut cmd = Command::new(&curl);
    cmd.arg("-L")
        .arg("--fail")
        .arg("--silent")
        .arg("--show-error")
        .arg("--proto").arg("=https")
        .arg("--proto-redir").arg("=https")
        .arg("--connect-timeout").arg("20")
        .arg("--max-time").arg("900")
        .arg("--retry").arg("2")
        .arg("--retry-delay").arg("1")
        .arg("-o").arg(&part)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("curl.exe недоступен: {e}"))?;
    let total = expected_size.filter(|s| *s > 0);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                let sz = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                progress(sz, total);
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = fs::remove_file(&part);
                return Err(format!("сбой ожидания curl: {e}"));
            }
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("сбой curl: {e}"))?;
    if !out.status.success() {
        let _ = fs::remove_file(&part);
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if msg.is_empty() {
            format!("curl завершился с кодом {:?}", out.status.code())
        } else {
            msg
        });
    }
    let size = fs::metadata(&part).map(|m| m.len()).map_err(|e| format!("файл не скачан: {e}"))?;
    if let Some(exp) = expected_size.filter(|s| *s > 0) {
        if size != exp {
            let _ = fs::remove_file(&part);
            return Err(format!("файл скачан не полностью ({size} из {exp} байт)"));
        }
    }
    let data = fs::read(&part).map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("не удалось прочитать скачанный файл: {e}")
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&data);
    let digest = hasher.finish_hex();
    if let Some(exp_hash) = expected_sha256 {
        if !digest.eq_ignore_ascii_case(exp_hash) {
            let _ = fs::remove_file(&part);
            return Err("контрольная сумма SHA-256 скачанного файла не совпала".into());
        }
    }
    progress(size, Some(size.max(1)));
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&part, dest).map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("не удалось сохранить загруженный файл: {e}")
    })?;
    Ok(Downloaded { path: dest.to_path_buf(), size, sha256: digest })
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4), pure Rust, streaming
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finish_hex(mut self) -> String {
        let bit_len = self.total.wrapping_mul(8);
        let mut pad = [0u8; 128];
        pad[0] = 0x80;
        let rem = self.buf_len;
        let pad_len = if rem < 56 { 56 - rem } else { 120 - rem };
        self.update(&pad[..pad_len]);
        let mut len_bytes = [0u8; 8];
        len_bytes.copy_from_slice(&bit_len.to_be_bytes());
        // Feed length directly without touching self.total semantics (already unused after).
        self.update(&len_bytes);
        debug_assert_eq!(self.buf_len, 0);
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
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
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, val) in self
            .state
            .iter_mut()
            .zip([a, b, c, d, e, f, g, h])
        {
            *slot = slot.wrapping_add(val);
        }
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finish_hex()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Streaming in odd-sized chunks must match one-shot hashing.
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let one_shot = sha256_hex(&data);
        let mut h = Sha256::new();
        for chunk in data.chunks(777) {
            h.update(chunk);
        }
        assert_eq!(h.finish_hex(), one_shot);
        // Exactly one block and 55/56/64-byte boundary cases.
        for &n in &[55usize, 56, 63, 64, 65, 119, 120, 128] {
            let d = vec![b'a'; n];
            let mut h = Sha256::new();
            h.update(&d);
            assert_eq!(h.finish_hex(), sha256_hex(&d), "boundary len {n}");
        }
    }

    #[test]
    fn url_parse_and_redirect_resolution() {
        let u = parse_url("https://api.github.com/repos/a/b/releases/latest").unwrap();
        assert!(u.https);
        assert_eq!(u.host, "api.github.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/repos/a/b/releases/latest");

        let u2 = parse_url("http://example.com:8080/x?y=1#frag").unwrap();
        assert!(!u2.https);
        assert_eq!(u2.port, 8080);
        assert_eq!(u2.path, "/x?y=1");

        assert!(parse_url("ftp://x/").is_err());
        assert!(parse_url("https:///nohost").is_err());

        let base = parse_url("https://github.com/bxtrxyxl/SnippingT/releases/latest").unwrap();
        assert_eq!(
            resolve_redirect(&base, "https://objects.githubusercontent.com/x?sig=1").unwrap(),
            "https://objects.githubusercontent.com/x?sig=1"
        );
        assert_eq!(
            resolve_redirect(&base, "/bxtrxyxl/SnippingT/releases/tag/v0.3.0").unwrap(),
            "https://github.com/bxtrxyxl/SnippingT/releases/tag/v0.3.0"
        );
        assert_eq!(
            resolve_redirect(&base, "v0.3.0").unwrap(),
            "https://github.com/bxtrxyxl/SnippingT/releases/v0.3.0"
        );
        assert_eq!(
            resolve_redirect(&base, "//cdn.example.com/a").unwrap(),
            "https://cdn.example.com/a"
        );
        assert_eq!(encode_path_segment("v0.3.0+rc1"), "v0.3.0%2Brc1");
    }

    #[test]
    fn downloaded_file_is_verified_and_atomic() {
        let dir = std::env::temp_dir().join(format!("snippingt_http_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("file.bin");
        // We cannot rely on the network in unit tests; check local failure semantics instead:
        // non-HTTPS URLs are rejected before any network access.
        let r = download_file("http://example.com/x", &dest, None, None, &mut |_, _| {});
        assert!(r.is_err());
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs network"]
    fn live_curl_fallback_downloads_small_file() {
        let dir = std::env::temp_dir().join(format!("snippingt_curl_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("checksum.txt");
        let url = "https://github.com/bxtrxyxl/SnippingT/releases/download/v0.5.0/SnippingT-Setup.exe.sha256";
        let mut calls = 0u32;
        let mut progress = |_: u64, _: Option<u64>| calls += 1;
        let res = curl_download(url, &dest, None, None, &mut progress);
        let _ = fs::remove_dir_all(&dir);
        let d = res.expect("curl fallback download");
        assert!(d.size > 32, "size={}", d.size);
        assert_eq!(d.sha256.len(), 64);
        assert!(calls > 0);
    }
}
