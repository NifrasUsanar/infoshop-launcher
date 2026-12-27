//! A very small HTTP client, used by the till setup to talk to the master.
//!
//! The launcher talks to the master exactly once - to register this till - so
//! it does not need a full HTTP stack. The calls go through WinHTTP, the
//! Windows HTTP stack, which keeps the launcher free of extra dependencies
//! and supports HTTPS through the system's own certificate store.

use std::ffi::c_void;

use crate::util;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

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

/// Reads a url with headers of its own - the token and the id of the till.
pub fn get_json_with_headers(url: &str, headers: &[(&str, &str)]) -> Result<Response, String> {
    request("GET", url, None, headers)
}

fn request(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> Result<Response, String> {
    let target = Url::parse(url)?;

    unsafe {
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

        result
    }
}

unsafe fn perform(
    session: *mut c_void,
    method: &str,
    target: &Url,
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<Response, String> {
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
    let body = read_body(request);

    WinHttpCloseHandle(request);
    WinHttpCloseHandle(connection);

    Ok(Response { status, body })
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
    let needle = format!("\"{key}\"");
    let start = body.find(&needle)? + needle.len();
    let rest = body[start..].trim_start();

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
