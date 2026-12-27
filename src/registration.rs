//! The till setup: a client registers itself with its master.
//!
//! The launcher calls the master's `POST /api/clients/register` once and
//! stores the answer: the till's id, the register it invoices under, the
//! store it sells in and the token that authenticates the sync calls.

use crate::http::{self, Response};
use crate::pos::PosConfig;

/// What the master told us about this till.
#[derive(Debug)]
pub struct Registration {
    pub client_id: String,
    pub register_no: u64,
    pub store_id: u64,
    pub store_name: String,
    pub token: String,
}

/// Registers this till with the master and returns what it needs.
pub fn register(
    master_url: &str,
    till_name: &str,
    email: &str,
    password: &str,
    known_client_id: Option<&str>,
) -> Result<Registration, String> {
    let master_url = normalise(master_url)?;

    if till_name.trim().is_empty() {
        return Err("Give the till a name.".into());
    }

    if email.trim().is_empty() || password.is_empty() {
        return Err("The master asks for an account and a password.".into());
    }

    // A master that does not answer is a different problem than a master that
    // refuses the account - say which one it is.
    match http::get_json(&format!("{master_url}/api/sync/health")) {
        Ok(response) if response.status == 200 => {}
        Ok(response) => {
            return Err(format!(
                "The master answered with status {}. Is {} an InfoShop master?",
                response.status, master_url
            ))
        }
        Err(message) => {
            return Err(format!("Cannot reach the master at {master_url}: {message}"))
        }
    }

    let mut fields: Vec<(&str, &str)> = vec![
        ("name", till_name.trim()),
        ("email", email.trim()),
        ("password", password),
    ];

    if let Some(client_id) = known_client_id {
        if !client_id.trim().is_empty() {
            fields.push(("client_id", client_id.trim()));
        }
    }

    let response = http::post_json(
        &format!("{master_url}/api/clients/register"),
        &http::json_object(&fields),
    )?;

    parse(&response)
}

/// Reads the master's answer.
fn parse(response: &Response) -> Result<Registration, String> {
    if response.status != 200 {
        let message = http::json_field(&response.body, "message")
            .filter(|message| !message.trim().is_empty())
            .unwrap_or_else(|| format!("The master refused the registration (status {})", response.status));

        return Err(message);
    }

    let client_id = http::json_field(&response.body, "client_id")
        .filter(|value| !value.trim().is_empty())
        .ok_or("The master did not send a client id.")?;

    let token = http::json_field(&response.body, "token")
        .filter(|value| !value.trim().is_empty())
        .ok_or("The master did not send a token.")?;

    let register_no = http::json_field(&response.body, "register_no")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .ok_or("The master did not send a register number.")?;

    let store_id = http::json_field(&response.body, "store_id")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .ok_or("The master did not send a store.")?;

    let store_name = http::json_field(&response.body, "store_name").unwrap_or_default();

    Ok(Registration {
        client_id,
        register_no,
        store_id,
        store_name,
        token,
    })
}

/// Stores the answer in the till's configuration.
pub fn apply(config: &mut PosConfig, master_url: &str, registration: &Registration, till_name: &str) {
    config.mode = crate::pos::PosMode::Client;
    config.master_url = Some(normalise(master_url).unwrap_or_else(|_| master_url.to_string()));
    config.client_token = Some(registration.token.clone());
    config.client_id = Some(registration.client_id.clone());
    config.register_no = Some(registration.register_no);
    config.store_id = Some(registration.store_id);
    config.till_name = Some(till_name.trim().to_string());
}

/// The address of the master, without a trailing slash.
fn normalise(master_url: &str) -> Result<String, String> {
    let url = master_url.trim();

    if url.is_empty() {
        return Err("Give the address of the master.".into());
    }

    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("The address of the master must start with http:// or https://.".into());
    }

    Ok(url.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    /// A master that answers like the real one.
    fn mock_master(answer: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("cannot bind");
        let port = listener.local_addr().unwrap().port();

        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(_) => break,
                };

                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];

                // Read the request (headers and body).
                loop {
                    let read = match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => read,
                        Err(_) => break,
                    };

                    request.extend_from_slice(&buffer[..read]);

                    let text = String::from_utf8_lossy(&request).to_string();

                    if text.contains("\r\n\r\n") {
                        let length = text
                            .split("\r\n")
                            .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|line| line.split(':').nth(1))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);

                        if request.len() >= text.find("\r\n\r\n").unwrap() + 4 + length {
                            break;
                        }
                    }
                }

                let text = String::from_utf8_lossy(&request).to_string();
                let is_health = text.starts_with("GET /api/sync/health");

                let body = if is_health {
                    "{\"status\":\"ok\"}".to_string()
                } else {
                    answer.to_string()
                };

                // A refusal comes back with a status of its own, the way the
                // master answers it.
                let status = if body.contains("\"success\":false") {
                    "401 Unauthorized"
                } else {
                    "200 OK"
                };

                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );

                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });

        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn a_till_registers_with_its_master() {
        let master = mock_master(
            "{\"success\":true,\"client_id\":\"abc-123\",\"register_no\":7,\"store_id\":2,\"store_name\":\"Main\",\"token\":\"1|secret\"}",
        );

        let registered = register(&master, "Till 1", "admin@example.com", "password", None)
            .expect("the till should register");

        assert_eq!(registered.client_id, "abc-123");
        assert_eq!(registered.register_no, 7);
        assert_eq!(registered.store_id, 2);
        assert_eq!(registered.store_name, "Main");
        assert_eq!(registered.token, "1|secret");
    }

    #[test]
    fn the_masters_message_is_shown_when_it_refuses() {
        let master = mock_master(
            "{\"success\":false,\"message\":\"The provided credentials are incorrect.\"}",
        );

        let error = register(&master, "Till 1", "admin@example.com", "wrong", None)
            .expect_err("the master refuses the till");

        assert_eq!(error, "The provided credentials are incorrect.");
    }

    #[test]
    fn an_address_without_a_scheme_is_refused() {
        let error = register("192.168.1.10", "Till 1", "a@b.c", "x", None)
            .expect_err("the address is wrong");

        assert!(error.contains("http://"));
    }

    /// A live check against a running master.
    ///
    /// ```text
    /// set INFOSHOP_TEST_MASTER_URL=http://127.0.0.1:8080
    /// set INFOSHOP_TEST_MASTER_EMAIL=admin@demo.com
    /// set INFOSHOP_TEST_MASTER_PASSWORD=admin123
    /// cargo test -- --ignored
    /// ```
    #[test]
    #[ignore]
    fn a_till_registers_with_a_live_master() {
        let url = std::env::var("INFOSHOP_TEST_MASTER_URL").expect("INFOSHOP_TEST_MASTER_URL");
        let email = std::env::var("INFOSHOP_TEST_MASTER_EMAIL").unwrap_or_default();
        let password = std::env::var("INFOSHOP_TEST_MASTER_PASSWORD").unwrap_or_default();

        let registered =
            register(&url, "Live Till", &email, &password, None).expect("the till should register");

        assert!(!registered.client_id.is_empty());
        assert!(registered.register_no > 0);
        assert!(registered.store_id > 0);
        assert!(!registered.token.is_empty());
    }

    #[test]
    fn a_till_keeps_its_identity_when_it_registers_again() {        let master = mock_master(
            "{\"success\":true,\"client_id\":\"abc-123\",\"register_no\":7,\"store_id\":2,\"token\":\"1|secret\"}",
        );

        let mut config = PosConfig::default();
        let registered = register(&master, "Till 1", "a@b.c", "x", None).unwrap();

        apply(&mut config, &master, &registered, "Till 1");

        assert_eq!(config.mode, crate::pos::PosMode::Client);
        assert_eq!(config.client_id.as_deref(), Some("abc-123"));
        assert_eq!(config.register_no, Some(7));
        assert_eq!(config.store_id, Some(2));
        assert!(config.is_ready());
    }
}

