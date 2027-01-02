//! A very small HTTP client, used by the counter setup to talk to the master.
//!
//! The launcher talks to the master exactly once - to register this counter - so
//! it does not need a full HTTP stack. The calls go through WinHTTP, the
//! Windows HTTP stack, which keeps the launcher free of extra dependencies
//! and supports HTTPS through the system's own certificate store.

use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::util;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, SECURITY_FLAG_IGNORE_CERT_CN_INVALID,
    SECURITY_FLAG_IGNORE_CERT_DATE_INVALID, SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE,
    SECURITY_FLAG_IGNORE_UNKNOWN_CA, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE,
};

/// Should an HTTPS master with a certificate this machine does not trust (a
/// self-signed one) still be accepted?
///
/// Off by default: a certificate is what tells this counter it is talking to
/// its own master. It is turned on only when the shop owner chooses it, and
/// then the same choice is written into the `.env` so the application's sync
/// client accepts the certificate too.
static TLS_INSECURE: AtomicBool = AtomicBool::new(false);

/// Sets whether untrusted certificates are accepted.
pub fn set_insecure_tls(insecure: bool) {
    TLS_INSECURE.store(insecure, Ordering::SeqCst);
}

/// Are untrusted certificates accepted?
pub fn insecure_tls() -> bool {
    TLS_INSECURE.load(Ordering::SeqCst)
}

/// The answer of a request.
pub struct Response {
    pub status: u16,
    pub body: String,
}

/// Sends a JSON body and reads the answer.
pub fn post_json(url: &str, body: &str) -> Result<Response, String> {
    request("POST", url, Some(body), &[])
}

/// Reads a url without changing anything.
pub fn get_json(url: &str) -> Result<Response, String> {
    request("GET", url, None, &[])
}

/// Reads a url with headers of its own - the token and the id of the counter.
pub fn get_json_with_headers(url: &str, headers: &[(&str, &str)]) -> Result<Response, String> {
    request("GET", url, None, headers)
}

struct RawResponse {
    status: u16,
    body: String,
    location: Option<String>,
}

fn request(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> Result<Response, String> {
    let mut target = Url::parse(url)?;

    // GitHub release downloads redirect to a signed storage URL. WinHTTP's
    // default redirect policy varies with the installed Windows version, so
    // redirects are followed explicitly here.
    for _ in 0..6 {
        let raw = unsafe {
            let session = WinHttpOpen(
                util::wide("InfoShop POS").as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );

            if session.is_null() {
                return Err("cannot open an HTTP session".into());
            }

            // Give up rather than hang the setup window on an unreachable master.
            WinHttpSetTimeouts(session, 10_000, 10_000, 20_000, 20_000);

            let result = perform(session, method, &target, body, headers);

            WinHttpCloseHandle(session);

            result?
        };

        if matches!(raw.status, 301 | 302 | 303 | 307 | 308) && method.eq_ignore_ascii_case("GET") {
            if let Some(location) = raw.location {
                target = target.resolve(&location)?;
                continue;
            }
        }

        return Ok(Response {
            status: raw.status,
            body: raw.body,
        });
    }

    Err(format!("too many redirects while calling {url}"))
}

unsafe fn perform(
    session: *mut c_void,
    method: &str,
    target: &Url,
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<RawResponse, String> {
    let connection = WinHttpConnect(session, util::wide(&target.host).as_ptr(), target.port, 0);

    if connection.is_null() {
        return Err(format!("cannot reach {}", target.host));
    }

    let mut flags = 0;
    if target.secure {
        flags |= WINHTTP_FLAG_SECURE;
    }

    let request = WinHttpOpenRequest(
        connection,
        util::wide(method).as_ptr(),
        util::wide(&target.path).as_ptr(),
        std::ptr::null(),
        std::ptr::null(),
        std::ptr::null(),
        flags,
    );

    if request.is_null() {
        WinHttpCloseHandle(connection);
        return Err(format!("cannot open a request to {}", target.host));
    }

    // A self-signed master: only when the shop owner asked for it, and only
    // for this request, does the certificate check get lifted.
    if target.secure && insecure_tls() {
        let ignore: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
            | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
            | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
            | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;

        WinHttpSetOption(
            request,
            WINHTTP_OPTION_SECURITY_FLAGS,
            &ignore as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    let headers = util::wide(&header_string(extra_headers));
    let payload = body.map(|body| body.as_bytes()).unwrap_or(&[]);

    let sent = WinHttpSendRequest(
        request,
        headers.as_ptr(),
        // -1: the header string is null-terminated.
        u32::MAX,
        payload.as_ptr() as *const c_void,
        payload.len() as u32,
        payload.len() as u32,
        0,
    );

    if sent == 0 {
        let error = windows_sys::Win32::Foundation::GetLastError();
        WinHttpCloseHandle(request);
        WinHttpCloseHandle(connection);
        return Err(format!("cannot send the request to {} (error {error})", target.host));
    }

    if WinHttpReceiveResponse(request, std::ptr::null_mut()) == 0 {
        let error = windows_sys::Win32::Foundation::GetLastError();
        WinHttpCloseHandle(request);
        WinHttpCloseHandle(connection);
        return Err(format!("no answer from {} (error {error})", target.host));
    }

    let status = query_status(request);
    let location = if matches!(status, 301 | 302 | 303 | 307 | 308) {
        query_location(request)
    } else {
        None
    };
    let body = if location.is_some() {
        String::new()
    } else {
        read_body(request)
    };

    WinHttpCloseHandle(request);
    WinHttpCloseHandle(connection);

    Ok(RawResponse {
        status,
        body,
        location,
    })
}

/// Downloads a binary file (a release package) to `destination`.
///
/// The size is capped while streaming so a redirect or a wrong URL cannot
/// fill the disk. Returns the number of bytes written.
pub fn download_file(url: &str, destination: &Path, max_bytes: u64) -> Result<u64, String> {
    let mut target = Url::parse(url)?;

    for _ in 0..6 {
        let raw = unsafe {
            let session = WinHttpOpen(
                util::wide("InfoShop POS").as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );

            if session.is_null() {
                return Err("cannot open an HTTP session".into());
            }

            // Release packages can be tens of megabytes; allow a slow link.
            WinHttpSetTimeouts(session, 15_000, 15_000, 30_000, 120_000);

            let result = download_once(session, &target, destination, max_bytes);

            WinHttpCloseHandle(session);

            result?
        };

        if matches!(raw.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(location) = raw.location {
                target = target.resolve(&location)?;
                continue;
            }
        }

        if raw.status != 200 {
            return Err(format!("GitHub answered with status {} while downloading", raw.status));
        }

        return Ok(raw.bytes);
    }

    Err(format!("too many redirects while downloading {url}"))
}

struct DownloadResponse {
    status: u16,
    location: Option<String>,
    bytes: u64,
}

unsafe fn download_once(
    session: *mut c_void,
    target: &Url,
    destination: &Path,
    max_bytes: u64,
) -> Result<DownloadResponse, String> {
    let connection = WinHttpConnect(session, util::wide(&target.host).as_ptr(), target.port, 0);

    if connection.is_null() {
        return Err(format!("cannot reach {}", target.host));
    }

    let mut flags = 0;
    if target.secure {
        flags |= WINHTTP_FLAG_SECURE;
    }

    let request = WinHttpOpenRequest(
        connection,
        util::wide("GET").as_ptr(),
        util::wide(&target.path).as_ptr(),
        std::ptr::null(),
        std::ptr::null(),
        std::ptr::null(),
        flags,
    );

    if request.is_null() {
        WinHttpCloseHandle(connection);
        return Err(format!("cannot open a request to {}", target.host));
    }

    let result = (|| -> Result<DownloadResponse, String> {
        let headers = util::wide(
            "Accept: application/octet-stream\r\nUser-Agent: InfoShop POS\r\n\r\n",
        );

        if WinHttpSendRequest(
            request,
            headers.as_ptr(),
            u32::MAX,
            std::ptr::null(),
            0,
            0,
            0,
        ) == 0
        {
            let error = windows_sys::Win32::Foundation::GetLastError();
            return Err(format!("cannot send the download request (error {error})"));
        }

        if WinHttpReceiveResponse(request, std::ptr::null_mut()) == 0 {
            let error = windows_sys::Win32::Foundation::GetLastError();
            return Err(format!("no answer while downloading (error {error})"));
        }

        let status = query_status(request);

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok(DownloadResponse {
                status,
                location: query_location(request),
                bytes: 0,
            });
        }

        if status != 200 {
            return Ok(DownloadResponse {
                status,
                location: None,
                bytes: 0,
            });
        }

        let mut file = File::create(destination)
            .map_err(|e| format!("cannot create {}: {e}", destination.display()))?;

        let mut buffer = vec![0u8; 64 * 1024];
        let mut total: u64 = 0;

        loop {
            let mut available: u32 = 0;

            if WinHttpQueryDataAvailable(request, &mut available) == 0 || available == 0 {
                break;
            }

            let mut read: u32 = 0;
            let want = available.min(buffer.len() as u32);

            if WinHttpReadData(
                request,
                buffer.as_mut_ptr() as *mut c_void,
                want,
                &mut read,
            ) == 0
                || read == 0
            {
                break;
            }

            total += read as u64;
            if total > max_bytes {
                return Err("the download is larger than the allowed limit".into());
            }

            file.write_all(&buffer[..read as usize])
                .map_err(|e| format!("cannot write {}: {e}", destination.display()))?;
        }

        file.flush()
            .map_err(|e| format!("cannot write {}: {e}", destination.display()))?;

        Ok(DownloadResponse {
            status,
            location: None,
            bytes: total,
        })
    })();

    WinHttpCloseHandle(request);
    WinHttpCloseHandle(connection);

    result
}

/// The Location header of a redirect.
unsafe fn query_location(request: *mut c_void) -> Option<String> {
    let mut buffer = [0u16; 2048];
    let mut size = (buffer.len() * 2) as u32;

    let ok = WinHttpQueryHeaders(
        request,
        WINHTTP_QUERY_LOCATION,
        std::ptr::null(),
        buffer.as_mut_ptr() as *mut c_void,
        &mut size,
        std::ptr::null_mut(),
    );

    if ok == 0 || size == 0 {
        return None;
    }

    let len = ((size as usize) / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    let text = text.trim_matches('\0').trim();

    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// The HTTP status code of the answer.
unsafe fn query_status(request: *mut c_void) -> u16 {
    let mut status: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;

    let ok = WinHttpQueryHeaders(
        request,
        WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
        std::ptr::null(),
        &mut status as *mut u32 as *mut c_void,
        &mut size,
        std::ptr::null_mut(),
    );

    if ok == 0 {
        0
    } else {
        status as u16
    }
}

/// The body of the answer.
unsafe fn read_body(request: *mut c_void) -> String {
    let mut out: Vec<u8> = Vec::new();
    let mut buffer = vec![0u8; 8192];

    loop {
        let mut available: u32 = 0;

        if WinHttpQueryDataAvailable(request, &mut available) == 0 || available == 0 {
            break;
        }

        let mut read: u32 = 0;
        let want = available.min(buffer.len() as u32);

        if WinHttpReadData(
            request,
            buffer.as_mut_ptr() as *mut c_void,
            want,
            &mut read,
        ) == 0
            || read == 0
        {
            break;
        }

        out.extend_from_slice(&buffer[..read as usize]);
    }

    String::from_utf8_lossy(&out).to_string()
}

/// The headers of a request, with the ones of the caller added.
fn header_string(extra: &[(&str, &str)]) -> String {
    let mut out = String::from("Content-Type: application/json\r\nAccept: application/json\r\n");

    for (name, value) in extra {
        out.push_str(&format!("{name}: {value}\r\n"));
    }

    out.push_str("\r\n");
    out
}

/// The parts of a url the launcher needs.
struct Url {
    host: String,
    port: u16,
    path: String,
    secure: bool,
}

impl Url {
    /// Resolves a redirect target against this URL.
    fn resolve(&self, location: &str) -> Result<Url, String> {
        let location = location.trim();

        if location.starts_with("http://") || location.starts_with("https://") {
            return Url::parse(location);
        }

        if let Some(rest) = location.strip_prefix("//") {
            let scheme = if self.secure { "https:" } else { "http:" };
            return Url::parse(&format!("{scheme}//{rest}"));
        }

        if location.starts_with('/') {
            return Ok(Url {
                host: self.host.clone(),
                port: self.port,
                path: location.to_string(),
                secure: self.secure,
            });
        }

        let base = match self.path.rfind('/') {
            Some(index) => &self.path[..=index],
            None => "/",
        };

        Ok(Url {
            host: self.host.clone(),
            port: self.port,
            path: format!("{base}{location}"),
            secure: self.secure,
        })
    }

    fn parse(url: &str) -> Result<Url, String> {
        let url = url.trim();

        let (scheme, rest) = match url.split_once("://") {
            Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
            None => return Err(format!("{url} is not a full address (http:// or https://)")),
        };

        let secure = match scheme.as_str() {
            "http" => false,
            "https" => true,
            other => return Err(format!("{other} is not a supported address")),
        };

        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };

        // Strip the credentials, if the url carries any.
        let authority = match authority.rsplit_once('@') {
            Some((_, host)) => host,
            None => authority,
        };

        if authority.is_empty() {
            return Err(format!("{url} has no host"));
        }

        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => (
                host.to_string(),
                port.parse::<u16>().map_err(|_| format!("{url} has a bad port"))?,
            ),
            _ => (
                authority.to_string(),
                if secure { 443 } else { 80 },
            ),
        };

        Ok(Url {
            host,
            port,
            path: path.to_string(),
            secure,
        })
    }
}

/// Builds a JSON object with string values.
pub fn json_object(fields: &[(&str, &str)]) -> String {
    let mut out = String::from("{");

    for (index, (key, value)) in fields.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }

        out.push_str(&format!("\"{}\":\"{}\"", key, escape(value)));
    }

    out.push('}');
    out
}

/// Escapes a string for a JSON document.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());

    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }

    out
}

/// Reads a field out of a JSON answer.
///
/// The launcher only reads the answers of its own master, so a small reader
/// is enough - and it keeps the launcher free of a JSON library.
pub fn json_field(body: &str, key: &str) -> Option<String> {
    json_field_in(body, key)
}

/// Reads a field out of a piece of a JSON answer.
///
/// The same reader, but looking only inside the piece it is given - so a
/// field of one object of an array is not confused with the same field of
/// another object.
pub fn json_field_in(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = text.find(&needle)? + needle.len();
    let rest = text[start..].trim_start();

    let rest = rest.strip_prefix(':')?.trim_start();

    if let Some(quoted) = rest.strip_prefix('"') {
        let mut value = String::new();
        let mut escaped = false;

        for character in quoted.chars() {
            if escaped {
                value.push(character);
                escaped = false;
                continue;
            }

            match character {
                '\\' => escaped = true,
                '"' => return Some(value),
                c => value.push(c),
            }
        }

        return Some(value);
    }

    let end = rest
        .find(|c: char| c == ',' || c == '}' || c.is_whitespace())
        .unwrap_or(rest.len());

    Some(rest[..end].to_string())
}

/// The objects of an array, as they stand in the answer.
///
/// Each object is returned as the text it occupies, so the fields of one
/// object can be read with `json_field_in` without the fields of its
/// neighbours getting in the way.
pub fn json_array(body: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let start = match body.find(&needle) {
        Some(index) => index + needle.len(),
        None => return Vec::new(),
    };

    let rest = body[start..].trim_start();
    let rest = match rest.strip_prefix(':') {
        Some(rest) => rest.trim_start(),
        None => return Vec::new(),
    };

    if !rest.starts_with('[') {
        return Vec::new();
    }

    let mut objects = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    let mut in_string = false;
    let mut escaped = false;

    for character in rest.chars() {
        if in_string {
            current.push(character);

            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }

            continue;
        }

        match character {
            '"' => {
                in_string = true;
                current.push(character);
            }
            '{' => {
                depth += 1;
                current.push(character);
            }
            '}' => {
                depth -= 1;
                current.push(character);

                if depth == 0 {
                    objects.push(current.trim().to_string());
                    current.clear();
                }
            }
            ']' if depth == 0 => break,
            _ => {
                if depth > 0 {
                    current.push(character);
                }
            }
        }
    }

    objects
}
