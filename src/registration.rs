//! The counter setup: a client registers itself with its master.
//!
//! The launcher calls the master's `POST /api/clients/register` once and
//! stores the answer: the counter's id, the register it invoices under, the
//! store it sells in and the token that authenticates the sync calls.

use crate::http::{self, Response};
use crate::pos::PosConfig;
use serde::Serialize;

/// Does the counter ask for a counter that already exists, or for a new one?
#[derive(Debug, Clone, Copy)]
pub enum Claim<'a> {
    /// Keep this counter - it may already exist on the master, with its
    /// invoice series.
    Keep(&'a str),
    /// Let the master allocate a fresh counter with its own invoice series.
    New,
}

/// What the master told us about this counter.
#[derive(Debug)]
pub struct Registration {
    pub client_id: String,
    pub register_no: u64,
    pub store_id: u64,
    pub store_name: String,
    pub token: String,
}

/// A counter of the shop, as the master told us about it.
#[derive(Debug, Clone, Serialize)]
pub struct MasterCounter {
    /// The id of the counter - the counter claims it and keeps its invoice numbers.
    pub client_id: String,
    /// The name the shop gave the counter.
    pub label: String,
    /// The invoice counter the counter invoices under.
    pub register_no: u64,
    /// Whether the counter is on the books.
    pub status: String,
    /// Does the counter have a token of its own?
    pub has_token: bool,
}

/// The counters of the shop, so one of them can be picked.
///
/// The launcher asks the master before it registers: the shop owner then
/// puts the counter on a counter that already exists - which keeps its invoice
/// numbers - or lets the master allocate a new one.
pub fn list_counters(master_url: &str, email: &str, password: &str) -> Result<Vec<MasterCounter>, String> {
    let master_url = normalise(master_url)?;

    if email.trim().is_empty() || password.is_empty() {
        return Err("The master asks for an account and a password.".into());
    }

    let fields = vec![("email", email.trim()), ("password", password)];

    let response = http::post_json(
        &format!("{master_url}/api/clients/tills"),
        &http::json_object(&fields),
    )?;

    if response.status != 200 {
        let message = http::json_field(&response.body, "message")
            .filter(|message| !message.trim().is_empty())
            .unwrap_or_else(|| {
                format!("The master refused the request (status {})", response.status)
            });

        return Err(message);
    }

    parse_counters(&response.body)
}

/// Reads the counters out of the master's answer.
pub fn parse_counters(body: &str) -> Result<Vec<MasterCounter>, String> {
    let mut counters = Vec::new();

    for object in http::json_array(body, "tills") {
        let client_id = http::json_field_in(&object, "client_id")
            .filter(|value| !value.trim().is_empty())
            .ok_or("The master sent a counter without an id.")?;

        let label = http::json_field_in(&object, "label").unwrap_or_default();

        let register_no = http::json_field_in(&object, "register_no")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);

        let status = http::json_field_in(&object, "status").unwrap_or_default();

        let has_token = http::json_field_in(&object, "has_token")
            .map(|value| value.trim() == "true")
            .unwrap_or(false);

        counters.push(MasterCounter {
            client_id,
            label,
            register_no,
            status,
            has_token,
        });
    }

    Ok(counters)
}

/// Registers this counter with the master and returns what it needs.
pub fn register(
    master_url: &str,
    counter_name: &str,
    email: &str,
    password: &str,
    claim: Claim<'_>,
) -> Result<Registration, String> {
    let master_url = normalise(master_url)?;

    if counter_name.trim().is_empty() {
        return Err("Give the counter a name.".into());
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
        ("name", counter_name.trim()),
        ("email", email.trim()),
        ("password", password),
    ];

    // Only a counter that claims an existing one sends its id. A new counter
    // leaves the field out, so the master allocates a fresh register.
    if let Claim::Keep(client_id) = claim {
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

/// Stores the answer in the counter's configuration.
pub fn apply(config: &mut PosConfig, master_url: &str, registration: &Registration, counter_name: &str) {
    config.mode = crate::pos::PosMode::Client;
    config.mode_chosen = true;
    config.master_url = Some(normalise(master_url).unwrap_or_else(|_| master_url.to_string()));
    config.client_token = Some(registration.token.clone());
    config.client_id = Some(registration.client_id.clone());
    config.register_no = Some(registration.register_no);
    config.store_id = Some(registration.store_id);
    config.counter_name = Some(counter_name.trim().to_string());
}

/// The address of the master, without a trailing slash.
fn normalise(master_url: &str) -> Result<String, String> {
    crate::pos::normalise_master_url(master_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    /// A master that answers like the real one.
    fn mock_master(answer: &'static str) -> String {
        mock_master_capturing(answer).0
    }

    /// A master that answers like the real one and keeps the requests it got.
    fn mock_master_capturing(answer: &'static str) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("cannot bind");
        let port = listener.local_addr().unwrap().port();
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&requests);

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

                if !is_health {
                    if let Ok(mut guard) = sink.lock() {
                        guard.push(text.clone());
                    }
                }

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

        (format!("http://127.0.0.1:{port}"), requests)
    }

    #[test]
    fn a_new_counter_sends_no_client_id() {
        let (master, requests) = mock_master_capturing(
            "{\"success\":true,\"client_id\":\"new-1\",\"register_no\":9,\"store_id\":2,\"store_name\":\"Main\",\"token\":\"1|fresh\"}",
        );

        register(&master, "Counter 9", "a@b.c", "x", Claim::New).unwrap();

        let sent = requests.lock().unwrap().join("\n");
        assert!(sent.contains("\"name\":\"Counter 9\""), "the request is: {sent}");
        assert!(!sent.contains("client_id"), "the request is: {sent}");
    }

    #[test]
    fn keeping_a_counter_sends_its_client_id() {
        let (master, requests) = mock_master_capturing(
            "{\"success\":true,\"client_id\":\"abc-123\",\"register_no\":7,\"store_id\":2,\"store_name\":\"Main\",\"token\":\"1|secret\"}",
        );

        register(&master, "Counter 1", "a@b.c", "x", Claim::Keep("abc-123")).unwrap();

        let sent = requests.lock().unwrap().join("\n");
        assert!(sent.contains("\"client_id\":\"abc-123\""), "the request is: {sent}");
    }

    #[test]
    fn a_counter_registers_with_its_master() {
        let master = mock_master(
            "{\"success\":true,\"client_id\":\"abc-123\",\"register_no\":7,\"store_id\":2,\"store_name\":\"Main\",\"token\":\"1|secret\"}",
        );

        let registered = register(&master, "Counter 1", "admin@example.com", "password", Claim::New)
            .expect("the counter should register");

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

        let error = register(&master, "Counter 1", "admin@example.com", "wrong", Claim::New)
            .expect_err("the master refuses the counter");

        assert_eq!(error, "The provided credentials are incorrect.");
    }

    #[test]
    fn an_address_without_a_scheme_is_refused() {
        let error = register("192.168.1.10", "Counter 1", "a@b.c", "x", Claim::New)
            .expect_err("the address is wrong");

        assert!(error.contains("http://"));
    }

    #[test]
    fn the_counters_of_the_master_are_read() {
        let master = mock_master(
            "{\"success\":true,\"store_id\":1,\"store_name\":\"Main\",\"tills\":[{\"client_id\":\"abc-123\",\"label\":\"Counter 1\",\"register_no\":2,\"status\":\"active\",\"has_token\":true},{\"client_id\":\"def-456\",\"label\":\"Counter 2\",\"register_no\":3,\"status\":\"revoked\",\"has_token\":false}]}",
        );

        let counters = list_counters(&master, "admin@example.com", "password")
            .expect("the counters of the master should come");

        assert_eq!(counters.len(), 2);

        assert_eq!(counters[0].client_id, "abc-123");
        assert_eq!(counters[0].label, "Counter 1");
        assert_eq!(counters[0].register_no, 2);
        assert_eq!(counters[0].status, "active");
        assert!(counters[0].has_token);

        assert_eq!(counters[1].client_id, "def-456");
        assert_eq!(counters[1].label, "Counter 2");
        assert_eq!(counters[1].register_no, 3);
        assert!(!counters[1].has_token);
    }

    #[test]
    fn a_shop_without_counters_gives_an_empty_list() {
        let master = mock_master(
            "{\"success\":true,\"store_id\":1,\"store_name\":\"Main\",\"tills\":[]}",
        );

        let counters = list_counters(&master, "admin@example.com", "password")
            .expect("the master should answer");

        assert!(counters.is_empty());
    }

    #[test]
    fn the_masters_message_is_shown_when_it_refuses_the_list() {
        let master = mock_master(
            "{\"success\":false,\"message\":\"The provided credentials are incorrect.\"}",
        );

        let error = list_counters(&master, "admin@example.com", "wrong")
            .expect_err("the master refuses");

        assert_eq!(error, "The provided credentials are incorrect.");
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
    fn a_counter_registers_with_a_live_master() {
        let url = std::env::var("INFOSHOP_TEST_MASTER_URL").expect("INFOSHOP_TEST_MASTER_URL");
        let email = std::env::var("INFOSHOP_TEST_MASTER_EMAIL").unwrap_or_default();
        let password = std::env::var("INFOSHOP_TEST_MASTER_PASSWORD").unwrap_or_default();

        let registered =
            register(&url, "Live Counter", &email, &password, Claim::New).expect("the counter should register");

        assert!(!registered.client_id.is_empty());
        assert!(registered.register_no > 0);
        assert!(registered.store_id > 0);
        assert!(!registered.token.is_empty());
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
    fn a_counter_claims_an_existing_counter_of_a_live_master() {
        let url = std::env::var("INFOSHOP_TEST_MASTER_URL").expect("INFOSHOP_TEST_MASTER_URL");
        let email = std::env::var("INFOSHOP_TEST_MASTER_EMAIL").unwrap_or_default();
        let password = std::env::var("INFOSHOP_TEST_MASTER_PASSWORD").unwrap_or_default();

        let counters = list_counters(&url, &email, &password).expect("the counters should come");

        let counter = counters
            .iter()
            .find(|counter| counter.label == "Counter 1")
            .expect("the master has a counter called Counter 1");

        // A counter that claims Counter 1 lands on the register Counter 1 had.
        let claimed = register(&url, "Counter 1", &email, &password, Claim::Keep(&counter.client_id))
            .expect("the counter should claim Counter 1");

        assert_eq!(claimed.client_id, counter.client_id);
        assert_eq!(claimed.register_no, counter.register_no);

        // A counter that asks for a new one gets a register of its own.
        let fresh =
            register(&url, "Counter 2", &email, &password, Claim::New).expect("the counter should register");

        assert_ne!(fresh.register_no, counter.register_no);
        assert_ne!(fresh.client_id, counter.client_id);
    }

    #[test]
    fn a_counter_keeps_its_identity_when_it_registers_again() {        let master = mock_master(
            "{\"success\":true,\"client_id\":\"abc-123\",\"register_no\":7,\"store_id\":2,\"token\":\"1|secret\"}",
        );

        let mut config = PosConfig::default();
        let registered = register(&master, "Counter 1", "a@b.c", "x", Claim::New).unwrap();

        apply(&mut config, &master, &registered, "Counter 1");

        assert!(config.mode_chosen);
        assert_eq!(config.mode, crate::pos::PosMode::Client);
        assert_eq!(config.client_id.as_deref(), Some("abc-123"));
        assert_eq!(config.register_no, Some(7));
        assert_eq!(config.store_id, Some(2));
        assert!(config.is_ready());
    }
}

