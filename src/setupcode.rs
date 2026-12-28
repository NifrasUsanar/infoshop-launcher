//! The setup code a master hands to a counter.
//!
//! One line that carries everything a counter needs to join its master:
//!
//! ```text
//! infoshop://setup?m=<master_url>&c=<client_id>&t=<token>&r=<register_no>&s=<store_id>&n=<label>
//! ```
//!
//! The code carries no administrator credentials of the master - only the
//! counter's own token. The master builds it on its Counters page
//! (`App\Services\Pos\SetupCode`) with the same keys.
//!
//! The launcher has no `url` crate on purpose, so the code is read and written
//! by hand.

use std::fmt::Write as _;

/// The start of every setup code.
pub const PREFIX: &str = "infoshop://setup";

/// Everything a counter needs to reach its master.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCode {
    /// The address of the master, without a trailing slash.
    pub master_url: String,
    /// The id this counter is known by at its master.
    pub client_id: String,
    /// The token that proves this counter to its master.
    pub token: String,
    /// The invoice series this counter invoices under.
    pub register_no: Option<u64>,
    /// The store this counter sells in.
    pub store_id: Option<u64>,
    /// The name this counter carries at its master.
    pub counter_name: Option<String>,
}

/// Reads the setup code the shop owner pasted.
///
/// Accepts the full `infoshop://setup?...` code as well as a bare query
/// (`?m=...&c=...` or `m=...&c=...`). The values may be percent-encoded or
/// plain.
pub fn parse(text: &str) -> Result<SetupCode, String> {
    let text = text.trim();

    if text.is_empty() {
        return Err("Paste the setup code the master gave you.".to_string());
    }

    let lower = text.to_ascii_lowercase();

    let rest = if lower.starts_with(PREFIX) {
        let rest = &text[PREFIX.len()..];
        let rest = rest.strip_prefix('?').unwrap_or(rest);

        if rest.is_empty() {
            return Err(
                "The setup code has no fields. It should look like \
                 infoshop://setup?m=...&c=...&t=..."
                    .to_string(),
            );
        }

        rest
    } else if let Some(rest) = text.strip_prefix('?') {
        rest
    } else if !text.contains('=') {
        return Err("This does not look like a setup code. It should start with infoshop://setup?.".to_string());
    } else {
        text
    };

    let mut master_url = None;
    let mut client_id = None;
    let mut token = None;
    let mut register_no = None;
    let mut store_id = None;
    let mut counter_name = None;

    for pair in rest.split('&') {
        let pair = pair.trim();

        if pair.is_empty() {
            continue;
        }

        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };

        let value = decode(value)?;

        match key.trim() {
            "m" => master_url = non_empty(&value),
            "c" => client_id = non_empty(&value),
            "t" => token = non_empty(&value),
            "r" => register_no = parse_number("invoice series", "r", &value)?,
            "s" => store_id = parse_number("store", "s", &value)?,
            "n" => counter_name = non_empty(&value),
            _ => {}
        }
    }

    let master_url = master_url.ok_or("The setup code has no master address (m=...).")?;
    let master_url = crate::pos::normalise_master_url(&master_url)?;

    let client_id = client_id.ok_or("The setup code has no counter id (c=...).")?;
    let token = token.ok_or("The setup code has no token (t=...).")?;

    Ok(SetupCode {
        master_url,
        client_id,
        token,
        register_no,
        store_id,
        counter_name,
    })
}

/// Builds the line a master hands to its counters.
#[allow(dead_code)]
pub fn format(code: &SetupCode) -> String {
    let mut out = format!(
        "{PREFIX}?m={}&c={}&t={}",
        encode(&code.master_url),
        encode(&code.client_id),
        encode(&code.token)
    );

    if let Some(register_no) = code.register_no {
        let _ = write!(out, "&r={register_no}");
    }

    if let Some(store_id) = code.store_id {
        let _ = write!(out, "&s={store_id}");
    }

    if let Some(name) = code.counter_name.as_deref().filter(|name| !name.trim().is_empty()) {
        let _ = write!(out, "&n={}", encode(name));
    }

    out
}

/// Percent-encodes a value, leaving the unreserved characters alone.
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());

    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }

    out
}

/// Percent-decodes a value; `+` is a space, as in a query string.
fn decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("The setup code has a broken escape (%) in it.".to_string());
                }

                let high = hex(bytes[index + 1])
                    .ok_or_else(|| "The setup code has a broken escape (%) in it.".to_string())?;
                let low = hex(bytes[index + 2])
                    .ok_or_else(|| "The setup code has a broken escape (%) in it.".to_string())?;

                out.push(high * 16 + low);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }

    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();

    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_number(what: &str, key: &str, value: &str) -> Result<Option<u64>, String> {
    let value = value.trim();

    if value.is_empty() {
        return Ok(None);
    }

    value
        .parse::<u64>()
        .map(Some)
        .map_err(|_| format!("The setup code has a bad {what} ({key}={value})."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SetupCode {
        SetupCode {
            master_url: "http://192.168.1.10:8080".to_string(),
            client_id: "abc-123".to_string(),
            token: "1|secret+value".to_string(),
            register_no: Some(2),
            store_id: Some(1),
            counter_name: Some("Counter 1".to_string()),
        }
    }

    #[test]
    fn a_setup_code_survives_a_round_trip() {
        let code = sample();
        let text = format(&code);

        assert!(text.starts_with("infoshop://setup?"));
        assert!(text.contains("t=1%7Csecret%2Bvalue"), "the token is encoded: {text}");
        assert_eq!(parse(&text).expect("the code should parse"), code);
    }

    #[test]
    fn a_plain_code_with_an_encoded_token_is_read() {
        let code = parse(
            "infoshop://setup?m=http://192.168.1.10:8080&c=abc-123&t=1%7Csecret&r=2&s=1&n=Counter+1",
        )
        .expect("the code should parse");

        assert_eq!(code.master_url, "http://192.168.1.10:8080");
        assert_eq!(code.client_id, "abc-123");
        assert_eq!(code.token, "1|secret");
        assert_eq!(code.register_no, Some(2));
        assert_eq!(code.store_id, Some(1));
        assert_eq!(code.counter_name.as_deref(), Some("Counter 1"));
    }

    #[test]
    fn a_bare_query_is_accepted() {
        let code = parse("m=https%3A%2F%2Fshop.example.com&c=abc&t=1%7Csecret")
            .expect("a bare query should parse");

        assert_eq!(code.master_url, "https://shop.example.com");
        assert_eq!(code.client_id, "abc");
        assert_eq!(code.token, "1|secret");
        assert_eq!(code.register_no, None);
        assert_eq!(code.counter_name, None);
    }

    #[test]
    fn a_trailing_slash_on_the_master_is_dropped() {
        let code = parse("infoshop://setup?m=http://192.168.1.10:8080/&c=abc&t=secret")
            .expect("the code should parse");

        assert_eq!(code.master_url, "http://192.168.1.10:8080");
    }

    #[test]
    fn a_code_without_a_token_says_so() {
        let error = parse("infoshop://setup?m=http://192.168.1.10:8080&c=abc")
            .expect_err("a code without a token is refused");

        assert!(error.contains("token"), "the error says: {error}");
    }

    #[test]
    fn garbage_is_refused_in_a_sentence() {
        let error = parse("hello there").expect_err("garbage is refused");

        assert!(error.contains("infoshop://setup?"));
    }

    #[test]
    fn an_empty_paste_says_what_to_do() {
        let error = parse("   ").expect_err("an empty code is refused");

        assert!(error.contains("Paste the setup code"));
    }

    #[test]
    fn a_bad_number_is_refused() {
        let error = parse("infoshop://setup?m=http://192.168.1.10:8080&c=abc&t=secret&r=two")
            .expect_err("a bad invoice series is refused");

        assert!(error.contains("invoice series"), "the error says: {error}");
    }

    #[test]
    fn a_broken_escape_is_refused() {
        let error = parse("infoshop://setup?m=http://192.168.1.10:8080&c=abc&t=1%7")
            .expect_err("a broken escape is refused");

        assert!(error.contains("escape"), "the error says: {error}");
    }
}
