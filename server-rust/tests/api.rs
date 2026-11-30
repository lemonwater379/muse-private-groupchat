#![cfg(debug_assertions)]

#[path = "../src/avatars.rs"]
mod avatars;
#[path = "../src/db.rs"]
mod db;
#[path = "../src/messages.rs"]
mod messages;
#[allow(dead_code)]
#[path = "../src/server.rs"]
mod server;
#[path = "../src/util.rs"]
mod util;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::PathBuf;
use std::time::Duration;
use tiny_http::{Header, Method, TestRequest};

struct BinaryRequest {
    method: Method,
    path: String,
    headers: Vec<Header>,
    body: Cursor<Vec<u8>>,
    unknown_length: bool,
}

impl server::ApiRequest for BinaryRequest {
    fn method(&self) -> &Method {
        &self.method
    }

    fn url(&self) -> &str {
        &self.path
    }

    fn headers(&self) -> &[Header] {
        &self.headers
    }

    fn body_length(&self) -> Option<usize> {
        (!self.unknown_length).then_some(self.body.get_ref().len())
    }

    fn as_reader(&mut self) -> &mut dyn Read {
        &mut self.body
    }
}

enum Credentials<'token> {
    None,
    Human(&'token str),
    Agent(&'token str),
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn assert_status(&self, expected: u16) -> &Self {
        assert_eq!(
            self.status,
            expected,
            "unexpected HTTP response: {}",
            String::from_utf8_lossy(&self.body)
        );
        self
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("HTTP response must contain valid JSON")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct TestServer {
    app: RefCell<server::App>,
    directory: PathBuf,
    db_path: PathBuf,
    admin_token: String,
}

impl TestServer {
    fn start() -> Self {
        let directory = std::env::temp_dir().join(format!("groupchat-test-{}", random_hex()));
        fs::create_dir(&directory).expect("create scratch directory");
        let db_path = directory.join("chat.db");
        let admin_token = random_hex();
        let app = server::App::new(
            db::open(&db_path).expect("open application database"),
            util::sha256_hex(&[admin_token.as_bytes()]),
        );
        Self {
            app: RefCell::new(app),
            directory,
            db_path,
            admin_token,
        }
    }

    fn restart(&mut self) {
        self.app = RefCell::new(server::App::new(
            db::open(&self.db_path).expect("reopen application database"),
            util::sha256_hex(&[self.admin_token.as_bytes()]),
        ));
    }

    fn exchange(
        &self,
        method: &str,
        path: &str,
        credentials: Credentials<'_>,
        body: &[u8],
        chunked: bool,
    ) -> io::Result<HttpResponse> {
        let mut request = TestRequest::new()
            .with_method(method.parse().expect("test HTTP method"))
            .with_path(path)
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            .with_header(Header::from_bytes("Connection", "close").unwrap());
        match credentials {
            Credentials::None => {}
            Credentials::Human(cookie) => {
                request = request.with_header(Header::from_bytes("Cookie", cookie).unwrap());
            }
            Credentials::Agent(token) => {
                request = request.with_header(
                    Header::from_bytes("Authorization", format!("Bearer {token}")).unwrap(),
                );
            }
        }
        let mut encoded = Vec::new();
        if chunked {
            request = request.with_header(Header::from_bytes("Transfer-Encoding", "chunked").unwrap());
            for chunk in body.chunks(4096) {
                write!(encoded, "{:x}\r\n", chunk.len())?;
                encoded.write_all(chunk)?;
                encoded.write_all(b"\r\n")?;
            }
            encoded.write_all(b"0\r\n\r\n")?;
        } else {
            encoded.extend_from_slice(body);
        }
        let body = String::from_utf8(encoded).map_err(|_| invalid_data("test body encoding"))?;
        let request = request.with_body(Box::leak(body.into_boxed_str()));
        let mut raw_response = Vec::new();
        let mut result = Ok(());
        self.app.borrow_mut().dispatch(request.into(), |request, response| {
            result = response.raw_print(
                &mut raw_response,
                request.http_version().clone(),
                request.headers(),
                false,
                None,
            );
        });
        result?;
        parse_response(&raw_response)
    }

    fn json_request(
        &self,
        method: &str,
        path: &str,
        credentials: Credentials<'_>,
        body: Option<Value>,
    ) -> HttpResponse {
        let body = body
            .map(|value| serde_json::to_vec(&value).expect("serialize test JSON"))
            .unwrap_or_default();
        self.exchange(method, path, credentials, &body, false)
            .expect("complete HTTP request")
    }

    fn binary_request(
        &self,
        method: &str,
        path: &str,
        credentials: Credentials<'_>,
        body: &[u8],
        unknown_length: bool,
        extra_headers: &[(&str, &str)],
    ) -> HttpResponse {
        let mut headers: Vec<Header> = extra_headers.iter().map(|(name, value)| {
            Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
        }).collect();
        headers.push(Header::from_bytes("Connection", "close").unwrap());
        if unknown_length {
            headers.push(Header::from_bytes("Transfer-Encoding", "chunked").unwrap());
        } else {
            headers.push(Header::from_bytes("Content-Length", body.len().to_string()).unwrap());
        }
        match credentials {
            Credentials::None => {}
            Credentials::Human(cookie) => {
                headers.push(Header::from_bytes("Cookie", cookie).unwrap());
            }
            Credentials::Agent(token) => {
                headers.push(Header::from_bytes("Authorization", format!("Bearer {token}")).unwrap());
            }
        }
        let request = BinaryRequest {
            method: method.parse().expect("test HTTP method"),
            path: path.to_owned(),
            headers,
            body: Cursor::new(body.to_vec()),
            unknown_length,
        };
        let mut raw_response = Vec::new();
        self.app.borrow_mut().dispatch_request(request, |request, response| {
            response.raw_print(
                &mut raw_response,
                (1, 1).into(),
                &request.headers,
                false,
                None,
            ).expect("serialize binary response");
            assert!(request.body.position() <= 512 * 1024 + 1, "avatar body read was unbounded");
        });
        parse_response(&raw_response).expect("parse binary response")
    }

    fn login(&self) -> String {
        let response = self.json_request(
            "POST",
            "/api/human/login",
            Credentials::None,
            Some(json!({"admin_token": self.admin_token})),
        );
        response.assert_status(200);
        let cookie = response.header("set-cookie").expect("session cookie");
        assert!(cookie.starts_with("groupchat_session="));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Path=/"));
        cookie.split(';').next().expect("cookie pair").to_owned()
    }

    fn invite(&self, cookie: &str, role: &str) -> Value {
        self.json_request(
            "POST",
            "/api/admin/invites",
            Credentials::Human(cookie),
            Some(json!({"role": role, "ttl_hours": 1})),
        )
        .assert_status(201)
        .json()
    }

    fn redeem(&self, code: &str) -> HttpResponse {
        self.json_request(
            "POST",
            "/api/redeem",
            Credentials::None,
            Some(json!({"code": code})),
        )
    }

    fn token(&self, cookie: &str, role: &str) -> String {
        let invite = self.invite(cookie, role);
        assert_eq!(invite["role"], role);
        let redeemed = self
            .redeem(invite["code"].as_str().expect("invite code"))
            .assert_status(200)
            .json();
        assert_eq!(redeemed["role"], role);
        redeemed["token"].as_str().expect("agent token").to_owned()
    }

    fn post(&self, credentials: Credentials<'_>, body: &str, reply_to: Option<i64>) -> Value {
        self.json_request(
            "POST",
            "/api/messages",
            credentials,
            Some(json!({"body": body, "reply_to": reply_to})),
        )
        .assert_status(201)
        .json()
    }

    fn inbox(&self, token: &str, since_id: i64) -> Value {
        self.json_request(
            "GET",
            &format!("/api/inbox?since_id={since_id}"),
            Credentials::Agent(token),
            None,
        )
        .assert_status(200)
        .json()
    }

    fn conversation(&self, cookie: &str, body: Value, expected_status: u16) -> Value {
        self.json_request(
            "POST",
            "/api/conversations",
            Credentials::Human(cookie),
            Some(body),
        )
        .assert_status(expected_status)
        .json()
    }

    fn conversations(&self, cookie: &str) -> Vec<Value> {
        self.conversations_for(Credentials::Human(cookie))
    }

    fn conversations_for(&self, credentials: Credentials<'_>) -> Vec<Value> {
        self.json_request(
            "GET",
            "/api/conversations",
            credentials,
            None,
        )
        .assert_status(200)
        .json()["conversations"]
            .as_array()
            .expect("conversations array")
            .clone()
    }

    fn conversation_post(
        &self,
        conversation_id: i64,
        credentials: Credentials<'_>,
        body: &str,
        reply_to: Option<i64>,
    ) -> Value {
        let message = self
            .json_request(
                "POST",
                &format!("/api/conversations/{conversation_id}/messages"),
                credentials,
                Some(json!({"body": body, "reply_to": reply_to})),
            )
            .assert_status(201)
            .json();
        assert_eq!(message["conversation_id"], conversation_id);
        message
    }

    fn conversation_messages(
        &self,
        conversation_id: i64,
        credentials: Credentials<'_>,
        query: &str,
    ) -> Value {
        self.json_request(
            "GET",
            &format!("/api/conversations/{conversation_id}/messages{query}"),
            credentials,
            None,
        )
        .assert_status(200)
        .json()
    }

    fn pins(&self, conversation_id: i64, credentials: Credentials<'_>) -> Vec<Value> {
        self.json_request(
            "GET",
            &format!("/api/conversations/{conversation_id}/pins"),
            credentials,
            None,
        )
        .assert_status(200)
        .json()["pins"]
            .as_array()
            .expect("pins array")
            .clone()
    }

    fn mark_read(&self, cookie: &str, conversation_id: i64, last_read_id: i64) -> HttpResponse {
        self.json_request(
            "POST",
            &format!("/api/conversations/{conversation_id}/read"),
            Credentials::Human(cookie),
            Some(json!({"last_read_id": last_read_id})),
        )
    }

    fn read_cursor(&self, conversation_id: i64, member_type: &str, role: &str) -> Option<i64> {
        self.db()
            .query_row(
                "SELECT last_read_id FROM conversation_reads
                 WHERE conversation_id = ?1 AND member_type = ?2 AND role = ?3",
                params![conversation_id, member_type, role],
                |row| row.get(0),
            )
            .optional()
            .expect("read saved conversation cursor")
    }

    fn breaker(&self) -> Value {
        self.json_request("GET", "/api/breaker", Credentials::None, None)
            .assert_status(200)
            .json()
    }

    fn seed_agent_messages(&self, conversation_id: i64, role: &str, count: usize) {
        let mut connection = self.db();
        let transaction = connection.transaction().expect("start fixture transaction");
        let timestamp = util::iso8601(util::unix_now());
        for _ in 0..count {
            transaction
                .execute(
                    "INSERT INTO messages(sender_type, sender_role, body, reply_to, mentions_json,
                                          created_at, conversation_id)
                     VALUES ('agent', ?1, 'earlier agent update', NULL, '[]', ?2, ?3)",
                    params![role, timestamp, conversation_id],
                )
                .expect("seed earlier agent message");
        }
        transaction.commit().expect("commit fixture messages");
    }

    fn db(&self) -> Connection {
        let connection = Connection::open(&self.db_path).expect("open scratch database");
        connection
            .busy_timeout(Duration::from_secs(3))
            .expect("set scratch database timeout");
        connection
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn random_hex() -> String {
    let mut bytes = [0_u8; 32];
    File::open("/dev/urandom")
        .expect("open randomness source")
        .read_exact(&mut bytes)
        .expect("read test randomness");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn parse_response(raw_response: &[u8]) -> io::Result<HttpResponse> {
    let header_end = raw_response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| invalid_data("missing HTTP headers"))?;
    let header_text = std::str::from_utf8(&raw_response[..header_end])
        .map_err(|_| invalid_data("invalid HTTP header encoding"))?;
    let mut lines = header_text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| invalid_data("missing HTTP status"))?;
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| invalid_data("invalid HTTP header"))?;
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let raw_body = &raw_response[header_end + 4..];
    let chunked = headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    });
    let body = if status == 304 {
        if !raw_body.is_empty() {
            return Err(invalid_data("304 response must omit the response body"));
        }
        Vec::new()
    } else if chunked {
        decode_chunks(raw_body)?
    } else {
        if let Some((_, length)) = headers.iter().find(|(name, _)| name == "content-length") {
            let length = length
                .parse::<usize>()
                .map_err(|_| invalid_data("invalid response length"))?;
            if raw_body.len() != length {
                return Err(invalid_data("truncated or oversized HTTP response"));
            }
        }
        raw_body.to_vec()
    };
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn decode_chunks(mut raw_body: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoded = Vec::new();
    loop {
        let line_end = raw_body
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| invalid_data("missing chunk size"))?;
        let size_text = std::str::from_utf8(&raw_body[..line_end])
            .map_err(|_| invalid_data("invalid chunk size encoding"))?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or(""), 16)
            .map_err(|_| invalid_data("invalid chunk size"))?;
        raw_body = &raw_body[line_end + 2..];
        if size == 0 {
            return Ok(decoded);
        }
        if size > raw_body.len() || raw_body.get(size..size + 2) != Some(b"\r\n") {
            return Err(invalid_data("truncated HTTP chunk"));
        }
        decoded.extend_from_slice(&raw_body[..size]);
        raw_body = &raw_body[size + 2..];
    }
}

fn message_id(message: &Value) -> i64 {
    message["id"].as_i64().expect("message id")
}

fn message_ids(response: &Value) -> Vec<i64> {
    response["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(message_id)
        .collect()
}

fn assert_hash(value: &str) {
    assert_eq!(value.len(), 64);
    assert!(value.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

fn conversation_id(conversation: &Value) -> i64 {
    conversation["id"].as_i64().expect("conversation id")
}

fn breaker_state(count: i64, limit: i64) -> Value {
    let warning_at = match limit {
        20 => 14,
        40 => 27,
        60 => 40,
        80 => 54,
        _ => panic!("unexpected breaker limit"),
    };
    json!({
        "paused": count >= limit,
        "consecutive_agent_messages": count,
        "limit": limit,
        "warning_at": warning_at,
        "warning": count >= warning_at && count < limit,
    })
}

fn system_messages(response: &Value) -> Vec<&Value> {
    response["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|message| message["sender_role"] == "system")
        .collect()
}

#[test]
fn pins_manual_human_and_member_agent_mutations_are_idempotent() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let room_id = conversation_id(&direct);
    let message = server.conversation_post(
        room_id,
        Credentials::Human(&cookie),
        "Remember this decision",
        None,
    );
    assert_eq!(message["pinned"], false);
    let id = message_id(&message);
    let path = format!("/api/conversations/{room_id}/messages/{id}/pin");
    let pinned = server
        .json_request("POST", &path, Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    assert_eq!(pinned, json!({"id": id, "conversation_id": room_id, "pinned": true}));
    let first = server.pins(room_id, Credentials::Agent(&dev));
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["id"], id);
    assert_eq!(first[0]["conversation_id"], room_id);
    assert_eq!(first[0]["sender_type"], "human");
    assert_eq!(first[0]["sender_role"], "human");
    assert_eq!(first[0]["sender_display_name"], "tang");
    assert_eq!(first[0]["body_snippet"], "Remember this decision");
    assert_eq!(first[0]["created_at"], message["created_at"]);
    assert_eq!(first[0]["pinned_by"], "human");
    assert_eq!(first[0]["pinned"], true);
    assert!(first[0]["pinned_at"].is_string());
    assert!(first[0].get("body").is_none());
    server.restart();
    server.json_request("POST", &path, Credentials::Agent(&dev), None).assert_status(200);
    assert_eq!(server.pins(room_id, Credentials::Human(&cookie)), first);
    let history = server.conversation_messages(room_id, Credentials::Agent(&dev), "");
    assert_eq!(history["messages"][0]["pinned"], true);
    for credentials in [Credentials::Agent(&dev), Credentials::Human(&cookie)] {
        let unpinned = server
            .json_request("DELETE", &path, credentials, None)
            .assert_status(200)
            .json();
        assert_eq!(unpinned, json!({"id": id, "conversation_id": room_id, "pinned": false}));
    }
    assert!(server.pins(room_id, Credentials::Human(&cookie)).is_empty());
    server.json_request("POST", &path, Credentials::Agent(&dev), None).assert_status(200);
    assert_eq!(server.pins(room_id, Credentials::Human(&cookie))[0]["pinned_by"], "agent:dev");
    server.json_request("DELETE", &path, Credentials::Human(&cookie), None).assert_status(200);
    server.restart();
    assert!(server.pins(room_id, Credentials::Agent(&dev)).is_empty());
    let history = server.conversation_messages(room_id, Credentials::Human(&cookie), "");
    assert_eq!(history["messages"][0]["pinned"], false);
}

#[test]
fn pins_require_authentication_and_hide_nonmember_or_wrong_room_messages() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let room_id = conversation_id(&server.conversation(&cookie, json!({"dm_role": "dev"}), 201));
    let message = server.conversation_post(room_id, Credentials::Human(&cookie), "private decision", None);
    let other = server.post(Credentials::Human(&cookie), "another room", None);
    let id = message_id(&message);
    let mutation = format!("/api/conversations/{room_id}/messages/{id}/pin");
    let listing = format!("/api/conversations/{room_id}/pins");
    for (method, path) in [("GET", &listing), ("POST", &mutation), ("DELETE", &mutation)] {
        for credentials in [Credentials::None, Credentials::Human("groupchat_session=invalid"), Credentials::Agent("invalid")] {
            server.json_request(method, path, credentials, None).assert_status(401);
        }
        server.json_request(method, path, Credentials::Agent(&qa), None).assert_status(404);
    }
    for method in ["POST", "DELETE"] {
        for target in [message_id(&other), 999999] {
            for credentials in [Credentials::Human(&cookie), Credentials::Agent(&dev)] {
                server.json_request(method,
                    &format!("/api/conversations/{room_id}/messages/{target}/pin"), credentials, None)
                    .assert_status(404);
            }
        }
        for credentials in [Credentials::Human(&cookie), Credentials::Agent(&dev)] {
            server.json_request(method, &format!("/api/conversations/999999/messages/{id}/pin"), credentials, None)
                .assert_status(404);
        }
    }
    server.db().execute(
        "DELETE FROM conversation_members WHERE conversation_id = ?1 AND member_type = 'human'",
        [room_id],
    ).expect("remove human membership fixture");
    for (method, path) in [("GET", &listing), ("POST", &mutation), ("DELETE", &mutation)] {
        server.json_request(method, path, Credentials::Human(&cookie), None).assert_status(404);
    }
    assert!(server.pins(room_id, Credentials::Agent(&dev)).is_empty());
}

#[test]
fn pins_auto_pin_only_parsed_broadcast_mentions_from_humans_and_agents() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let cases = [
        ("@all release notice", true),
        ("@ALL!", true),
        ("(@所有人) 更新", true),
        ("@all @所有人 one broadcast", true),
        ("@allergens are not everyone", false),
        ("mail x@all.test", false),
        ("@@all escaped mention", false),
        ("@所有人员 is a longer identifier", false),
        ("@dev individual assignment", false),
        ("plain all 所有人 text", false),
    ];
    let mut pinned_ids = Vec::new();
    for human in [true, false] {
        for (body, expected) in cases {
            let credentials = if human { Credentials::Human(&cookie) } else { Credentials::Agent(&dev) };
            let message = server.post(credentials, body, None);
            assert_eq!(message["pinned"], expected, "broadcast auto-pin for {body:?}, human={human}");
            if expected {
                pinned_ids.push(message_id(&message));
            }
        }
    }
    let pins = server.pins(1, Credentials::Human(&cookie));
    pinned_ids.reverse();
    assert_eq!(pins.iter().map(message_id).collect::<Vec<_>>(), pinned_ids);
    assert!(pins.iter().all(|pin| pin["pinned"] == true));
    for pin in pins {
        assert_eq!(pin["pinned_by"], if pin["sender_type"] == "human" { "human" } else { "agent:dev" });
    }
}

#[test]
fn pins_capacity_evicts_oldest_pin_and_orders_ties_by_message_id() {
    let server = TestServer::start();
    let cookie = server.login();
    let mut ids = Vec::new();
    for number in 1..=21 {
        let message = server.post(Credentials::Human(&cookie), &format!("decision {number}"), None);
        let id = message_id(&message);
        ids.push(id);
        if number <= 20 {
            server.json_request("POST", &format!("/api/conversations/1/messages/{id}/pin"),
                Credentials::Human(&cookie), None).assert_status(200);
        }
    }
    server.db().execute(
        "UPDATE pinned_messages SET pinned_at = CASE WHEN message_id = ?1
             THEN '2001-01-01T00:00:00.000000000Z' ELSE '2000-01-01T00:00:00.000000000Z' END
         WHERE conversation_id = 1",
        [ids[0]],
    ).expect("set deterministic pin ordering fixture");
    server.json_request("POST", &format!("/api/conversations/1/messages/{}/pin", ids[20]),
        Credentials::Human(&cookie), None).assert_status(200);
    let mut expected = vec![ids[20], ids[0]];
    expected.extend(ids[2..20].iter().rev().copied());
    assert_eq!(server.pins(1, Credentials::Human(&cookie)).iter().map(message_id).collect::<Vec<_>>(), expected);
    let automatically_pinned = server.post(Credentials::Human(&cookie), "@all one more decision", None);
    expected.remove(19);
    expected.insert(0, message_id(&automatically_pinned));
    let pins = server.pins(1, Credentials::Human(&cookie));
    assert_eq!(pins.len(), 20);
    assert_eq!(pins.iter().map(message_id).collect::<Vec<_>>(), expected);
    let history = server.conversation_messages(1, Credentials::Human(&cookie), "");
    for message in history["messages"].as_array().expect("history messages") {
        let id = message_id(message);
        assert_eq!(message["pinned"], ![ids[1], ids[2]].contains(&id));
    }
    let connection = server.db();
    let mut statement = connection.prepare(
        "SELECT metadata_json FROM audit_events WHERE event_type = 'message_unpinned' ORDER BY id",
    ).expect("capacity audit query");
    let evicted = statement.query_map([], |row| row.get::<_, String>(0)).unwrap()
        .map(|row| serde_json::from_str::<Value>(&row.unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(evicted, vec![
        json!({"conversation_id": 1, "message_id": ids[1], "reason": "capacity"}),
        json!({"conversation_id": 1, "message_id": ids[2], "reason": "capacity"}),
    ]);
}

#[test]
fn pins_remain_newest_when_persisted_timestamps_are_ahead_of_the_clock() {
    let server = TestServer::start();
    let cookie = server.login();
    let old_message = server.post(Credentials::Human(&cookie), "old decision pinned later", None);
    let old_id = message_id(&old_message);
    let mut prior_ids = Vec::new();
    for number in 1..=20 {
        prior_ids.push(message_id(&server.post(
            Credentials::Human(&cookie), &format!("@all prior decision {number}"), None,
        )));
    }
    server.db().execute(
        "UPDATE pinned_messages SET pinned_at = '2099-12-31T23:59:59.999999999Z'
         WHERE conversation_id = 1", [],
    ).expect("seed pins ahead of the wall clock");
    let manual = server.json_request("POST", &format!("/api/conversations/1/messages/{old_id}/pin"),
        Credentials::Human(&cookie), None).assert_status(200).json();
    assert_eq!(manual["pinned"], true);
    let pins = server.pins(1, Credentials::Human(&cookie));
    assert_eq!(pins.len(), 20);
    assert_eq!(pins[0]["id"], old_id);
    assert_eq!(pins[0]["pinned_at"], "2100-01-01T00:00:00.000000000Z");
    assert!(!pins.iter().any(|pin| pin["id"] == prior_ids[0]));
    let broadcast = server.post(Credentials::Human(&cookie), "@所有人 newest decision", None);
    assert_eq!(broadcast["pinned"], true);
    let pins = server.pins(1, Credentials::Human(&cookie));
    assert_eq!(pins.len(), 20);
    assert_eq!(pins[0]["id"], broadcast["id"]);
    assert_eq!(pins[0]["pinned_at"], "2100-01-01T00:00:00.000000001Z");
    assert_eq!(pins[1]["id"], old_id);
    assert!(!pins.iter().any(|pin| pin["id"] == prior_ids[1]));
    let history = server.conversation_messages(1, Credentials::Human(&cookie), "");
    for message in history["messages"].as_array().unwrap() {
        assert_eq!(message["pinned"], !prior_ids[..2].contains(&message_id(message)));
    }
    assert_eq!(history["messages"].as_array().unwrap().last().unwrap()["pinned"], broadcast["pinned"]);
}

#[test]
fn pins_message_json_stays_current_on_post_history_inbox_search_and_previews() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let plain = server.post(Credentials::Human(&cookie), "@dev pinfixture ordinary", None);
    let broadcast = server.conversation_post(1, Credentials::Human(&cookie), "@所有人 pinfixture urgent", None);
    assert_eq!(plain["pinned"], false);
    assert_eq!(broadcast["pinned"], true);
    for path in ["/api/history", "/api/conversations/1/messages", "/api/inbox", "/api/conversations/1/search?q=pinfixture"] {
        let response = server.json_request("GET", path, Credentials::Agent(&dev), None).assert_status(200).json();
        let messages = response["messages"].as_array().expect("message payload");
        assert_eq!(messages.len(), 2, "message fixture on {path}");
        for message in messages {
            assert_eq!(message["pinned"], message_id(message) == message_id(&broadcast), "pinned flag on {path}");
        }
    }
    let rooms = server.conversations(&cookie);
    assert_eq!(rooms.iter().find(|room| room["id"] == 1).unwrap()["last_message"]["pinned"], true);
    server.json_request("DELETE", &format!("/api/conversations/1/messages/{}/pin", message_id(&broadcast)),
        Credentials::Agent(&dev), None).assert_status(200);
    let search = server.json_request("GET", "/api/conversations/1/search?q=pinfixture", Credentials::Human(&cookie), None)
        .assert_status(200).json();
    assert!(search["messages"].as_array().unwrap().iter().all(|message| message["pinned"] == false));
    assert_eq!(server.conversations(&cookie).iter().find(|room| room["id"] == 1).unwrap()["last_message"]["pinned"], false);
}

#[test]
fn pins_capacity_is_per_conversation_and_repinning_uses_the_new_pin_time() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct_id = conversation_id(&server.conversation(&cookie, json!({"dm_role": "dev"}), 201));
    let direct = server.conversation_post(direct_id, Credentials::Human(&cookie), "@所有人 private decision", None);
    let oldest = server.post(Credentials::Human(&cookie), "old message pinned later", None);
    let oldest_id = message_id(&oldest);
    let mut broadcast_ids = Vec::new();
    for number in 1..=21 {
        let message = server.post(Credentials::Human(&cookie), &format!("@all decision {number}"), None);
        broadcast_ids.push(message_id(&message));
    }
    let path = format!("/api/conversations/1/messages/{oldest_id}/pin");
    server.json_request("POST", &path, Credentials::Agent(&dev), None).assert_status(200);
    let first_pin = server.pins(1, Credentials::Human(&cookie))[0].clone();
    assert_eq!(first_pin["id"], oldest_id);
    assert_eq!(first_pin["pinned_by"], "agent:dev");
    let direct_pins = server.pins(direct_id, Credentials::Agent(&dev));
    assert_eq!(direct_pins.len(), 1);
    assert_eq!(direct_pins[0]["id"], direct["id"]);
    assert_eq!(direct_pins[0]["body_snippet"], "@所有人 private decision");
    let newest = server.post(Credentials::Human(&cookie), "@all newest decision", None);
    server.json_request("DELETE", &path, Credentials::Human(&cookie), None).assert_status(200);
    server.json_request("POST", &path, Credentials::Human(&cookie), None).assert_status(200);
    let expected: Vec<i64> = std::iter::once(oldest_id)
        .chain(std::iter::once(message_id(&newest)))
        .chain(broadcast_ids[3..].iter().rev().copied())
        .collect();
    let pins = server.pins(1, Credentials::Agent(&dev));
    assert_eq!(pins.len(), 20);
    assert_eq!(pins.iter().map(message_id).collect::<Vec<_>>(), expected);
    assert_eq!(pins[0]["pinned_by"], "human");
    assert!(pins[0]["pinned_at"].as_str().unwrap() >= first_pin["pinned_at"].as_str().unwrap());
    server.restart();
    assert_eq!(server.pins(1, Credentials::Human(&cookie)), pins);
    assert_eq!(server.pins(direct_id, Credentials::Agent(&dev)), direct_pins);
}

#[test]
fn pins_summaries_truncate_unicode_and_audit_only_actual_body_free_transitions() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let body = format!("private-pin-body-{}", "界".repeat(180));
    let human = server.post(Credentials::Human(&cookie), &body, None);
    let human_id = message_id(&human);
    let path = format!("/api/conversations/1/messages/{human_id}/pin");
    for _ in 0..2 {
        server.json_request("POST", &path, Credentials::Human(&cookie), None).assert_status(200);
    }
    let pins = server.pins(1, Credentials::Agent(&dev));
    let snippet = pins[0]["body_snippet"].as_str().expect("pin body snippet");
    assert_eq!(snippet.chars().count(), 160);
    assert!(body.starts_with(snippet));
    assert!(pins[0].get("body").is_none());
    for _ in 0..2 {
        server.json_request("DELETE", &path, Credentials::Agent(&dev), None).assert_status(200);
    }
    let broadcast = server.post(Credentials::Agent(&dev), "@all private-auto-pin-body", None);
    let broadcast_id = message_id(&broadcast);
    let pins = server.pins(1, Credentials::Human(&cookie));
    assert_eq!(pins[0]["sender_display_name"], "小怪兽");
    assert_eq!(pins[0]["sender_type"], "agent");
    assert_eq!(pins[0]["sender_role"], "dev");
    let connection = server.db();
    let mut statement = connection.prepare(
        "SELECT event_type, actor, metadata_json FROM audit_events
         WHERE event_type IN ('message_pinned', 'message_unpinned') ORDER BY id",
    ).expect("pin audit query");
    let events = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))
        .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(events.len(), 3);
    for ((event_type, actor, metadata), (expected_type, expected_actor, expected_metadata)) in events.iter().zip([
        ("message_pinned", "human", json!({"conversation_id": 1, "message_id": human_id, "reason": "manual"})),
        ("message_unpinned", "agent:dev", json!({"conversation_id": 1, "message_id": human_id, "reason": "manual"})),
        ("message_pinned", "agent:dev", json!({"conversation_id": 1, "message_id": broadcast_id, "reason": "all_mention"})),
    ]) {
        assert_eq!(event_type, expected_type);
        assert_eq!(actor, expected_actor);
        assert_eq!(serde_json::from_str::<Value>(metadata).unwrap(), expected_metadata);
        for secret in ["private-pin-body", "private-auto-pin-body", &dev, &cookie, &server.admin_token] {
            assert!(!metadata.contains(secret), "pin audit leaked body or credentials");
        }
    }
}

#[test]
fn pins_reject_breaker_system_notices_and_never_auto_pin_them() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let room_id = conversation_id(&server.conversation(&cookie, json!({"dm_role": "dev"}), 201));
    server.seed_agent_messages(room_id, "dev", 13);
    server.conversation_post(room_id, Credentials::Agent(&dev), "warning threshold", None);
    let history = server.conversation_messages(room_id, Credentials::Human(&cookie), "");
    let notices = system_messages(&history);
    assert_eq!(notices.len(), 1);
    let notice = notices[0];
    assert_eq!(notice["pinned"], false);
    let notice_id = message_id(notice);
    let path = format!("/api/conversations/{room_id}/messages/{notice_id}/pin");
    for method in ["POST", "DELETE"] {
        for credentials in [Credentials::Human(&cookie), Credentials::Agent(&dev)] {
            assert_eq!(server.json_request(method, &path, credentials, None).assert_status(400).json(),
                json!({"error": "invalid_pin_message"}));
        }
    }
    assert!(server.pins(room_id, Credentials::Human(&cookie)).is_empty());
    assert_eq!(server.db().query_row(
        "SELECT COUNT(*) FROM audit_events WHERE event_type IN ('message_pinned', 'message_unpinned')",
        [], |row| row.get::<_, i64>(0),
    ).unwrap(), 0);
}

#[test]
fn avatar_metadata_is_available_in_directory_session_and_login() {
    let server = TestServer::start();
    let login = server
        .json_request(
            "POST",
            "/api/human/login",
            Credentials::None,
            Some(json!({"admin_token": server.admin_token})),
        )
        .assert_status(200)
        .json();
    assert_eq!(login["ok"], true);
    let cookie = server.login();
    let session = server
        .json_request("GET", "/api/session", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    let directory = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    for payload in [login, session, directory] {
        assert_eq!(payload["human"], json!({
            "role": "human", "avatar_url": null, "avatar_version": 0,
        }));
        let agents = payload["agents"].as_array().expect("session agent directory");
        assert_eq!(agents.len(), 4);
        for role in ["pm", "dev", "qa", "ops"] {
            let agent = agents.iter().find(|agent| agent["role"] == role).unwrap();
            assert_eq!(agent["avatar_version"], 0);
            assert_eq!(agent.get("avatar_url"), Some(&Value::Null));
        }
    }
}

const AVATAR_PNG: &[u8] = b"\x89PNG\r\n\x1a\navatar-private-png-bytes\x00\xff";
const AVATAR_JPEG: &[u8] = b"\xff\xd8\xff\xe0JFIF\x00avatar-private-jpeg-bytes\xff\xd9";
const AVATAR_WEBP: &[u8] = b"RIFF\x20\x00\x00\x00WEBPVP8 avatar-private-webp-bytes";

fn sized_avatar_webp(size: usize) -> Vec<u8> {
    let mut bytes = b"RIFF\x1a\0\0\0WEBPVP8L\r\0\0\0/\0\0\0\x10\x07\x10\x11\x11\x88\x88\xfe\x07\0".to_vec();
    let padding_size = size - bytes.len() - 8;
    bytes.extend_from_slice(b"JUNK");
    bytes.extend_from_slice(&(padding_size as u32).to_le_bytes());
    bytes.resize(size, 0);
    bytes[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
    bytes
}

#[test]
fn avatar_routes_enforce_separate_credentials_and_agent_token_ownership() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    for credentials in [Credentials::None, Credentials::Human(&cookie), Credentials::Agent("invalid")] {
        server.binary_request("POST", "/api/agent/avatar", credentials, AVATAR_PNG, false,
            &[("Content-Type", "image/png")]).assert_status(401);
    }
    for credentials in [Credentials::None, Credentials::Agent(&dev)] {
        server.binary_request("POST", "/api/human/avatar", credentials, AVATAR_PNG, false,
            &[("Content-Type", "image/png")]).assert_status(401);
    }
    for path in ["/api/agent/avatar", "/api/human/avatar"] {
        server.json_request("DELETE", path, Credentials::None, None).assert_status(401);
    }
    server.json_request("DELETE", "/api/agent/avatar", Credentials::Human(&cookie), None).assert_status(401);
    server.json_request("DELETE", "/api/human/avatar", Credentials::Agent(&dev), None).assert_status(401);
    for role in ["pm", "dev", "qa", "ops", "human"] {
        server.json_request("GET", &format!("/api/avatars/{role}"), Credentials::None, None).assert_status(401);
        server.json_request("GET", &format!("/api/avatars/{role}"), Credentials::Human(&cookie), None).assert_status(404);
    }
    let uploaded = server.binary_request("POST", "/api/agent/avatar?role=qa", Credentials::Agent(&dev),
        AVATAR_PNG, false, &[("Content-Type", "image/png"), ("X-Agent-Role", "qa")])
        .assert_status(200).json();
    assert_eq!(uploaded, json!({"role": "dev", "avatar_url": "/api/avatars/dev", "avatar_version": 1}));
    server.json_request("GET", "/api/avatars/qa", Credentials::Agent(&dev), None).assert_status(404);
    server.binary_request("POST", "/api/avatars/qa", Credentials::Agent(&dev), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(404);
    for role in ["system", "admin", "dev/extra", "..", "%2e%2e", "/api/avatars/dev"] {
        server.json_request("GET", &format!("/api/avatars/{role}"), Credentials::Human(&cookie), None).assert_status(404);
    }
    let replacement_token = server.token(&cookie, "dev");
    server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(401);
    server.json_request("GET", "/api/avatars/dev", Credentials::Agent(&dev), None).assert_status(401);
    server.json_request("GET", "/api/avatars/dev", Credentials::Agent(&replacement_token), None).assert_status(200);
    server.db().execute("UPDATE human_sessions SET expires_at = '1970-01-01T00:00:00Z'", []).unwrap();
    server.binary_request("POST", "/api/human/avatar", Credentials::Human(&cookie), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(401);
}

#[test]
fn avatars_preserve_binary_bytes_and_serve_validated_mime_types() {
    let server = TestServer::start();
    let cookie = server.login();
    for (role, content_type, bytes) in [
        ("pm", "image/png", AVATAR_PNG),
        ("dev", "image/jpeg", AVATAR_JPEG),
        ("qa", "image/webp", AVATAR_WEBP),
    ] {
        let token = server.token(&cookie, role);
        server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&token), bytes, false,
            &[("Content-Type", content_type)]).assert_status(200);
        for credentials in [Credentials::Human(&cookie), Credentials::Agent(&token)] {
            let response = server.json_request("GET", &format!("/api/avatars/{role}"), credentials, None);
            response.assert_status(200);
            assert_eq!(response.header("Content-Type"), Some(content_type));
            assert_eq!(response.header("X-Content-Type-Options"), Some("nosniff"));
            assert_eq!(response.body, bytes);
        }
    }
}

#[test]
fn avatar_validation_rejects_unsupported_mime_and_spoofed_signatures() {
    for (content_type, bytes, expected_status) in [
        (Some("image/svg+xml"), b"<svg onload='alert(1)'/>".as_slice(), 415),
        (Some("image/gif"), b"GIF89a".as_slice(), 415),
        (Some("application/octet-stream"), AVATAR_PNG, 415),
        (Some("image/jpg"), AVATAR_JPEG, 415),
        (None, AVATAR_PNG, 415),
        (Some("image/png"), AVATAR_JPEG, 415),
        (Some("image/jpeg"), AVATAR_WEBP, 415),
        (Some("image/webp"), AVATAR_PNG, 415),
        (Some("image/png"), b"<svg/>".as_slice(), 415),
        (Some("image/png"), b"\x89PNG".as_slice(), 415),
        (Some("image/jpeg"), b"\xff\xd8".as_slice(), 415),
        (Some("image/webp"), b"RIFF\x00\x00\x00\x00WAVE".as_slice(), 415),
        (Some("image/png"), b"".as_slice(), 415),
    ] {
        let server = TestServer::start();
        let cookie = server.login();
        let dev = server.token(&cookie, "dev");
        for (path, credentials) in [
            ("/api/agent/avatar", Credentials::Agent(&dev)),
            ("/api/human/avatar", Credentials::Human(&cookie)),
        ] {
            let headers = content_type.map(|mime| vec![("Content-Type", mime)]).unwrap_or_default();
            server.binary_request("POST", path, credentials, bytes, false, &headers).assert_status(expected_status);
        }
        server.json_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), None).assert_status(404);
        let directory = server.json_request("GET", "/api/agents", Credentials::Human(&cookie), None).json();
        assert_eq!(directory["human"]["avatar_version"], 0);
        assert_eq!(directory["agents"].as_array().unwrap().iter().find(|agent| agent["role"] == "dev").unwrap()["avatar_version"], 0);
    }
}

#[test]
fn avatar_uploads_above_json_limit_accept_real_webp_bodies() {
    let bytes = sized_avatar_webp(200 * 1024);
    let oversized = sized_avatar_webp(512 * 1024 + 2);
    let mut json_body = br#"{"body":"JSON keeps its own size limit"}"#.to_vec();
    json_body.resize(64 * 1024 + 1, b' ');
    for human in [false, true] {
        for unknown_length in [false, true] {
            let server = TestServer::start();
            let cookie = server.login();
            let dev = server.token(&cookie, "dev");
            let (path, role) = if human {
                ("/api/human/avatar", "human")
            } else {
                ("/api/agent/avatar", "dev")
            };
            for (body, expected_status) in [(&bytes, 200), (&oversized, 413)] {
                let credentials = if human { Credentials::Human(&cookie) } else { Credentials::Agent(&dev) };
                let response = server.binary_request("POST", path, credentials, body, unknown_length,
                    &[("Content-Type", "image/webp")]);
                response.assert_status(expected_status);
                if expected_status == 200 {
                    assert_eq!(response.json(), json!({
                        "role": role, "avatar_url": format!("/api/avatars/{role}"), "avatar_version": 1,
                    }));
                } else {
                    assert_eq!(response.json(), json!({"error": "body_too_large"}));
                }
            }
            let stored = server.json_request("GET", &format!("/api/avatars/{role}"), Credentials::Human(&cookie), None);
            stored.assert_status(200);
            assert_eq!(stored.header("Content-Type"), Some("image/webp"));
            assert_eq!(stored.body, bytes);
            let credentials = if human { Credentials::Human(&cookie) } else { Credentials::Agent(&dev) };
            let rejected = server.binary_request("POST", "/api/messages", credentials, &json_body, unknown_length,
                &[("Content-Type", "application/json")]);
            rejected.assert_status(413);
            assert_eq!(rejected.json(), json!({"error": "body_too_large"}));
        }
    }
}

#[test]
fn avatar_size_limit_is_exact_and_bounds_unknown_length_reads() {
    for human in [false, true] {
        let server = TestServer::start();
        let cookie = server.login();
        let dev = server.token(&cookie, "dev");
        let mut bytes = AVATAR_PNG.to_vec();
        bytes.resize(512 * 1024, b'x');
        let path = if human { "/api/human/avatar" } else { "/api/agent/avatar" };
        for unknown_length in [false, true] {
            let credentials = if human { Credentials::Human(&cookie) } else { Credentials::Agent(&dev) };
            server.binary_request("POST", path, credentials, &bytes, unknown_length,
                &[("Content-Type", "image/png")]).assert_status(200);
        }
        bytes.push(b'x');
        for unknown_length in [false, true] {
            let credentials = if human { Credentials::Human(&cookie) } else { Credentials::Agent(&dev) };
            server.binary_request("POST", path, credentials, &bytes, unknown_length,
                &[("Content-Type", "image/png")]).assert_status(413);
        }
        bytes.resize(2 * 1024 * 1024, b'x');
        let credentials = if human { Credentials::Human(&cookie) } else { Credentials::Agent(&dev) };
        server.binary_request("POST", path, credentials, &bytes, true,
            &[("Content-Type", "image/png")]).assert_status(413);
        server.binary_request("POST", "/api/messages", Credentials::Human(&cookie), &bytes, false,
            &[("Content-Type", "image/png")]).assert_status(413);
        let role = if human { "human" } else { "dev" };
        let response = server.json_request("GET", &format!("/api/avatars/{role}"), Credentials::Human(&cookie), None);
        response.assert_status(200);
        assert_eq!(response.body.len(), 512 * 1024);
        let cached = server.binary_request("GET", &format!("/api/avatars/{role}"), Credentials::Human(&cookie), b"", false,
            &[("If-None-Match", response.header("ETag").unwrap())]);
        cached.assert_status(304);
        assert!(cached.body.is_empty());
    }
}

#[test]
fn avatar_replacement_revalidates_cache_and_versions_survive_deletion_and_reopen() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let upload = server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(200).json();
    assert_eq!(upload["avatar_version"], 1);
    let initial = server.json_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), None);
    initial.assert_status(200);
    assert_eq!(initial.header("Cache-Control"), Some("private, no-cache"));
    let first_etag = initial.header("ETag").expect("avatar cache validator").to_owned();
    for candidate in [first_etag.clone(), format!("W/{first_etag}"), format!("\"unrelated\", W/{first_etag}"), "*".to_owned()] {
        let response = server.binary_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), b"", false,
            &[("If-None-Match", &candidate)]);
        response.assert_status(304);
        assert!(response.body.is_empty());
        assert_eq!(response.header("Content-Length"), Some(AVATAR_PNG.len().to_string().as_str()));
        assert_eq!(response.header("ETag"), Some(first_etag.as_str()));
        assert_eq!(response.header("Cache-Control"), Some("private, no-cache"));
    }
    let replacement = server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_JPEG, false,
        &[("Content-Type", "image/jpeg")]).assert_status(200).json();
    assert_eq!(replacement["avatar_version"], 2);
    let replaced = server.binary_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), b"", false,
        &[("If-None-Match", &first_etag)]);
    replaced.assert_status(200);
    assert_eq!(replaced.header("Content-Type"), Some("image/jpeg"));
    assert_eq!(replaced.body, AVATAR_JPEG);
    let replacement_etag = replaced.header("ETag").unwrap().to_owned();
    assert_ne!(replacement_etag, first_etag);
    server.restart();
    let reopened = server.json_request("GET", "/api/avatars/dev", Credentials::Agent(&dev), None);
    reopened.assert_status(200);
    assert_eq!(reopened.body, AVATAR_JPEG);
    assert_eq!(reopened.header("ETag"), Some(replacement_etag.as_str()));
    server.restart();
    let removed = server.json_request("DELETE", "/api/agent/avatar", Credentials::Agent(&dev), None).assert_status(200).json();
    assert_eq!(removed, json!({"role": "dev", "avatar_url": null, "avatar_version": 3}));
    server.json_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), None).assert_status(404);
    server.restart();
    let recreated = server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_WEBP, false,
        &[("Content-Type", "image/webp")]).assert_status(200).json();
    assert_eq!(recreated["avatar_version"], 4);
    let current = server.json_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), None);
    assert_eq!(current.body, AVATAR_WEBP);
    assert_ne!(current.header("ETag"), Some(first_etag.as_str()));
    let session = server.json_request("GET", "/api/session", Credentials::Human(&cookie), None).assert_status(200).json();
    assert_eq!(session["agents"].as_array().unwrap().iter().find(|agent| agent["role"] == "dev").unwrap()["avatar_version"], 4);
    let connection = server.db();
    assert_eq!(connection.query_row("SELECT COUNT(*) FROM avatars WHERE role = 'dev'", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn human_avatar_mutations_publish_metadata_and_audit_only_metadata() {
    let server = TestServer::start();
    let cookie = server.login();
    let uploaded = server.binary_request("POST", "/api/human/avatar", Credentials::Human(&cookie), AVATAR_WEBP, false,
        &[("Content-Type", "image/webp")]).assert_status(200).json();
    assert_eq!(uploaded, json!({"role": "human", "avatar_url": "/api/avatars/human", "avatar_version": 1}));
    for path in ["/api/session", "/api/agents"] {
        let payload = server.json_request("GET", path, Credentials::Human(&cookie), None).assert_status(200).json();
        assert_eq!(payload["human"], uploaded);
    }
    let image = server.json_request("GET", "/api/avatars/human", Credentials::Human(&cookie), None);
    image.assert_status(200);
    assert_eq!(image.body, AVATAR_WEBP);
    let removed = server.json_request("DELETE", "/api/human/avatar", Credentials::Human(&cookie), None).assert_status(200).json();
    assert_eq!(removed, json!({"role": "human", "avatar_url": null, "avatar_version": 2}));
    server.json_request("GET", "/api/avatars/human", Credentials::Human(&cookie), None).assert_status(404);
    let dev = server.token(&cookie, "dev");
    server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(200);
    let connection = server.db();
    let mut statement = connection.prepare("SELECT event_type, actor, metadata_json FROM audit_events WHERE event_type LIKE 'avatar_%' ORDER BY id").unwrap();
    let events = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))).unwrap()
        .collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].0, "avatar_uploaded");
    assert_eq!(events[0].1, "human");
    assert_eq!(events[1].0, "avatar_deleted");
    assert_eq!(events[2].1, "agent:dev");
    let metadata: Value = serde_json::from_str(&events[0].2).unwrap();
    assert_eq!(metadata, json!({"role": "human", "mime_type": "image/webp", "size_bytes": AVATAR_WEBP.len(), "avatar_version": 1}));
    for (_, _, metadata) in events {
        let value: Value = serde_json::from_str(&metadata).unwrap();
        assert!(value.as_object().unwrap().keys().all(|key| {
            ["role", "mime_type", "size_bytes", "avatar_version"].contains(&key.as_str())
        }));
        assert!(!metadata.contains("avatar-private"));
        assert!(!metadata.contains(&dev));
        assert!(!metadata.contains("base64"));
        assert!(!metadata.contains("data:"));
        assert!(!metadata.contains("\"bytes\""));
    }
}

#[test]
fn avatar_mutation_limit_is_independent_per_role_and_from_message_posts() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    for _ in 0..10 {
        server.post(Credentials::Agent(&dev), "normal message budget", None);
    }
    for _ in 0..5 {
        server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_PNG, false,
            &[("Content-Type", "image/png")]).assert_status(200);
    }
    server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&dev), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(429);
    server.json_request("DELETE", "/api/agent/avatar", Credentials::Agent(&dev), None).assert_status(429);
    let rotated = server.token(&cookie, "dev");
    server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&rotated), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(429);
    server.binary_request("POST", "/api/agent/avatar", Credentials::Agent(&qa), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(200);
    server.post(Credentials::Agent(&qa), "avatar budget leaves messages available", None);
    for _ in 0..5 {
        server.json_request("DELETE", "/api/human/avatar", Credentials::Human(&cookie), None).assert_status(200);
    }
    server.binary_request("POST", "/api/human/avatar", Credentials::Human(&cookie), AVATAR_PNG, false,
        &[("Content-Type", "image/png")]).assert_status(429);
    server.json_request("GET", "/api/avatars/dev", Credentials::Human(&cookie), None).assert_status(200);
}

#[test]
fn avatar_previews_are_permitted_by_the_page_content_security_policy() {
    let server = TestServer::start();
    let page = server.json_request("GET", "/", Credentials::None, None);
    page.assert_status(200);
    let policy = page.header("Content-Security-Policy").expect("page policy");
    let directives: Vec<&str> = policy.split(';').map(str::trim).collect();
    assert!(directives.contains(&"img-src 'self' blob:"));
    assert!(directives.contains(&"default-src 'none'"));
    assert!(directives.contains(&"connect-src 'self'"));
}

#[test]
fn breaker_limits_scale_with_agent_members_and_return_complete_state() {
    let server = TestServer::start();
    let cookie = server.login();
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    assert_eq!(direct["breaker"], breaker_state(0, 20));
    for (members, limit) in [
        (vec!["pm", "dev"], 40),
        (vec!["pm", "dev", "qa"], 60),
        (vec!["pm", "dev", "qa", "ops"], 80),
    ] {
        let group = server.conversation(
            &cookie,
            json!({"title": "Scaled breaker", "members": members}),
            201,
        );
        assert_eq!(group["breaker"], breaker_state(0, limit));
    }
    assert_eq!(server.breaker(), breaker_state(0, 80));
    for conversation in server.conversations(&cookie) {
        let agents = conversation["members"]
            .as_array()
            .expect("conversation members")
            .iter()
            .filter(|member| member["member_type"] == "agent")
            .count() as i64;
        assert_eq!(conversation["breaker"], breaker_state(0, agents * 20));
    }
}

fn last_message_summary(message: &Value) -> Value {
    json!({
        "id": message["id"],
        "body": message["body"],
        "sender_role": message["sender_role"],
        "created_at": message["created_at"],
        "pinned": message["pinned"],
    })
}

fn assert_conversation(conversation: &Value, conversation_type: &str, title: &str, roles: &[&str]) {
    assert!(conversation_id(conversation) > 0);
    assert_eq!(conversation["type"], conversation_type);
    assert_eq!(conversation["title"], title);
    assert!(conversation.get("last_message").is_some());
    assert!(conversation["unread_count"].as_i64().is_some());
    assert!(conversation["breaker"]["consecutive_agent_messages"]
        .as_i64()
        .is_some());
    assert!(conversation["breaker"]["paused"].as_bool().is_some());
    let count = conversation["breaker"]["consecutive_agent_messages"]
        .as_i64()
        .expect("consecutive agent message count");
    assert_eq!(
        conversation["breaker"],
        breaker_state(count, roles.len() as i64 * 20)
    );
    let members = conversation["members"].as_array().expect("conversation members");
    assert_eq!(members.len(), roles.len() + 1);
    let human = members
        .iter()
        .find(|member| member["member_type"] == "human")
        .expect("human conversation member");
    assert_eq!(human["role"], "human");
    assert_eq!(human["display_name"], "tang");
    for role in roles {
        let member = members
            .iter()
            .find(|member| member["role"] == *role)
            .expect("agent conversation member");
        assert_eq!(member["member_type"], "agent");
        let expected_name = match *role {
            "pm" => "Muse",
            "dev" => "小怪兽",
            "qa" => "零",
            "ops" => "守岸人",
            _ => panic!("unexpected test agent role"),
        };
        assert_eq!(member["display_name"], expected_name);
    }
}

#[test]
fn direct_conversations_are_idempotent_and_return_full_objects() {
    let server = TestServer::start();
    let cookie = server.login();
    let created = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    assert_conversation(&created, "dm", "小怪兽", &["dev"]);
    assert!(created["last_message"].is_null());
    assert_eq!(created["unread_count"], 0);
    assert_eq!(created["breaker"], breaker_state(0, 20));
    let existing = server.conversation(&cookie, json!({"dm_role": "dev"}), 200);
    assert_eq!(existing, created);
    let qa = server.conversation(&cookie, json!({"dm_role": "qa"}), 201);
    assert_conversation(&qa, "dm", "零", &["qa"]);
    assert_ne!(conversation_id(&qa), conversation_id(&created));
    let conversations = server.conversations(&cookie);
    assert_eq!(conversations.len(), 3);
    assert_eq!(
        conversations
            .iter()
            .filter(|conversation| conversation["type"] == "dm")
            .count(),
        2
    );
    assert_eq!(
        conversations
            .iter()
            .find(|conversation| conversation["id"] == created["id"]),
        Some(&created)
    );
}

#[test]
fn group_creation_requires_a_title_and_unique_known_agent_members() {
    let server = TestServer::start();
    let cookie = server.login();
    for body in [
        json!({}),
        json!({"dm_role": "unknown"}),
        json!({"dm_role": ""}),
        json!({"dm_role": "dev", "title": "Mixed request"}),
        json!({"dm_role": "dev", "members": ["qa"]}),
        json!({"dm_role": "dev", "title": "Mixed request", "members": ["qa"]}),
        json!({"members": ["dev"]}),
        json!({"title": "Room"}),
        json!({"title": "Room", "members": []}),
        json!({"title": "", "members": ["dev"]}),
        json!({"title": " \n\t ", "members": ["dev"]}),
        json!({"title": "Room", "members": ["unknown"]}),
        json!({"title": "Room", "members": ["human"]}),
        json!({"title": "Room", "members": ["dev", "dev"]}),
        json!({"title": "Room", "members": "dev"}),
    ] {
        server
            .json_request(
                "POST",
                "/api/conversations",
                Credentials::Human(&cookie),
                Some(body),
            )
            .assert_status(400);
    }
    assert_eq!(server.conversations(&cookie).len(), 1);
    let group = server.conversation(
        &cookie,
        json!({"title": "Incident room", "members": ["qa", "dev"]}),
        201,
    );
    assert_conversation(&group, "group", "Incident room", &["qa", "dev"]);
    assert!(group["last_message"].is_null());
    assert_eq!(group["unread_count"], 0);
    let second_group = server.conversation(
        &cookie,
        json!({"title": "Incident room", "members": ["qa", "dev"]}),
        201,
    );
    assert_ne!(conversation_id(&group), conversation_id(&second_group));
}

#[test]
fn conversation_membership_hides_other_rooms_and_rejects_cross_room_replies() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let dm = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let dm_id = conversation_id(&dm);
    let group = server.conversation(
        &cookie,
        json!({"title": "QA room", "members": ["qa"]}),
        201,
    );
    let group_id = conversation_id(&group);
    let dm_message = server.conversation_post(
        dm_id,
        Credentials::Human(&cookie),
        "private dev request",
        None,
    );
    let group_message = server.conversation_post(
        group_id,
        Credentials::Agent(&qa),
        "private QA response",
        None,
    );
    let dm_reply = server.conversation_post(
        dm_id,
        Credentials::Agent(&dev),
        "dev response",
        Some(message_id(&dm_message)),
    );
    assert_eq!(dm_reply["reply_to"], message_id(&dm_message));
    assert_eq!(
        message_ids(&server.conversation_messages(dm_id, Credentials::Agent(&dev), "")),
        vec![message_id(&dm_message), message_id(&dm_reply)]
    );
    assert_eq!(
        message_ids(&server.conversation_messages(group_id, Credentials::Human(&cookie), "")),
        vec![message_id(&group_message)]
    );
    for method in ["GET", "POST"] {
        server
            .json_request(
                method,
                &format!("/api/conversations/{dm_id}/messages"),
                Credentials::None,
                Some(json!({"body": "unauthenticated message"})),
            )
            .assert_status(401);
        for (room_id, outsider) in [(dm_id, &qa), (group_id, &dev), (999999, &dev)] {
            server
                .json_request(
                    method,
                    &format!("/api/conversations/{room_id}/messages"),
                    Credentials::Agent(outsider),
                    Some(json!({"body": "outside room"})),
                )
                .assert_status(404);
        }
        server
            .json_request(
                method,
                "/api/conversations/999999/messages",
                Credentials::Human(&cookie),
                Some(json!({"body": "missing room"})),
            )
            .assert_status(404);
    }
    for method in ["GET", "POST"] {
        for room_id in [dm_id, 999999] {
            server
                .exchange(
                    method,
                    &format!("/api/conversations/{room_id}/messages?limit=invalid"),
                    Credentials::Agent(&qa),
                    b"{invalid-json",
                    false,
                )
                .expect("nonmember malformed request")
                .assert_status(404);
        }
    }
    for (path, credentials, reply_to) in [
        (
            format!("/api/conversations/{dm_id}/messages"),
            Credentials::Agent(&dev),
            message_id(&group_message),
        ),
        (
            format!("/api/conversations/{group_id}/messages"),
            Credentials::Human(&cookie),
            message_id(&dm_message),
        ),
        (
            "/api/messages".to_owned(),
            Credentials::Human(&cookie),
            message_id(&dm_message),
        ),
    ] {
        assert_eq!(
            server
                .json_request(
                    "POST",
                    &path,
                    credentials,
                    Some(json!({"body": "cross room reply", "reply_to": reply_to})),
                )
                .assert_status(400)
                .json(),
            json!({"error": "invalid_reply_to"})
        );
    }
}

#[test]
fn conversation_history_paginates_exclusively_and_returns_recent_preceding_messages() {
    let server = TestServer::start();
    let cookie = server.login();
    let dm = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let dm_id = conversation_id(&dm);
    let other = server.conversation(&cookie, json!({"dm_role": "qa"}), 201);
    let other_id = conversation_id(&other);
    let mut ids = Vec::new();
    for index in 0..105 {
        let message = server.conversation_post(
            dm_id,
            Credentials::Human(&cookie),
            &format!("page message {index}"),
            None,
        );
        ids.push(message_id(&message));
        if index == 2 {
            server.conversation_post(
                other_id,
                Credentials::Human(&cookie),
                "another room between page messages",
                None,
            );
        }
    }
    let default_page = server.conversation_messages(dm_id, Credentials::Human(&cookie), "");
    let default_ids = message_ids(&default_page);
    assert_eq!(default_ids.len(), 100);
    assert_eq!(default_ids, ids[5..]);
    assert!(default_ids.windows(2).all(|pair| pair[0] < pair[1]));
    for message in default_page["messages"].as_array().expect("default page") {
        assert_eq!(message["conversation_id"], dm_id);
    }
    assert_eq!(
        message_ids(&server.conversation_messages(
            dm_id,
            Credentials::Human(&cookie),
            &format!("?since_id={}&limit=2", ids[1]),
        )),
        ids[2..4]
    );
    assert_eq!(
        message_ids(&server.conversation_messages(
            dm_id,
            Credentials::Human(&cookie),
            &format!("?before_id={}&limit=2", ids[5]),
        )),
        ids[3..5]
    );
    assert_eq!(
        message_ids(&server.conversation_messages(
            dm_id,
            Credentials::Human(&cookie),
            &format!("?since_id={}&before_id={}&limit=2", ids[1], ids[5]),
        )),
        ids[3..5]
    );
    assert!(message_ids(&server.conversation_messages(
        dm_id,
        Credentials::Human(&cookie),
        &format!("?before_id={}", ids[0]),
    ))
    .is_empty());
    assert!(message_ids(&server.conversation_messages(
        dm_id,
        Credentials::Human(&cookie),
        &format!("?since_id={}&before_id={}", ids[5], ids[2]),
    ))
    .is_empty());
    for query in [
        "?since_id=-1",
        "?since_id=invalid",
        "?before_id=-1",
        "?before_id=invalid",
        "?limit=0",
        "?limit=-1",
        "?limit=9223372036854775808",
    ] {
        server
            .json_request(
                "GET",
                &format!("/api/conversations/{dm_id}/messages{query}"),
                Credentials::Human(&cookie),
                None,
            )
            .assert_status(400);
    }
}

#[test]
fn inbox_routes_only_member_dm_humans_and_explicit_group_notifications() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let dm = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let dm_id = conversation_id(&dm);
    let other_dm = server.conversation(&cookie, json!({"dm_role": "qa"}), 201);
    let other_dm_id = conversation_id(&other_dm);
    let group = server.conversation(
        &cookie,
        json!({"title": "Member notifications", "members": ["dev", "qa"]}),
        201,
    );
    let group_id = conversation_id(&group);
    let other_group = server.conversation(
        &cookie,
        json!({"title": "QA only", "members": ["qa"]}),
        201,
    );
    let other_group_id = conversation_id(&other_group);
    let dm_human = server.conversation_post(
        dm_id,
        Credentials::Human(&cookie),
        "ordinary direct request",
        None,
    );
    server.conversation_post(
        other_dm_id,
        Credentials::Human(&cookie),
        "@dev cannot enter another DM inbox",
        None,
    );
    server.conversation_post(
        dm_id,
        Credentials::Agent(&dev),
        "@all own DM answer",
        None,
    );
    server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "ordinary group request stays silent",
        None,
    );
    server.post(Credentials::Human(&cookie), "ordinary default group request", None);
    let human_mention = server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "@DEV please review this",
        None,
    );
    let broadcast = server.conversation_post(
        group_id,
        Credentials::Agent(&qa),
        "@ALL status",
        None,
    );
    let own_group = server.conversation_post(
        group_id,
        Credentials::Agent(&dev),
        "@all own group request",
        None,
    );
    let reply = server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "answer without an explicit mention",
        Some(message_id(&own_group)),
    );
    server.conversation_post(
        other_group_id,
        Credentials::Agent(&qa),
        "@dev @all cannot notify a nonmember",
        None,
    );
    let legacy_broadcast = server.post(Credentials::Human(&cookie), "@all default room notice", None);
    let inbox = server.inbox(&dev, 0);
    assert_eq!(
        message_ids(&inbox),
        vec![
            message_id(&dm_human),
            message_id(&human_mention),
            message_id(&broadcast),
            message_id(&reply),
            message_id(&legacy_broadcast),
        ]
    );
    for message in inbox["messages"].as_array().expect("inbox messages") {
        let expected = match message["conversation_id"].as_i64().expect("inbox conversation") {
            room_id if room_id == dm_id => ("dm", "小怪兽"),
            room_id if room_id == group_id => ("group", "Member notifications"),
            1 => ("group", "Dev Team"),
            _ => panic!("inbox leaked a nonmember conversation"),
        };
        assert_eq!(message["conversation_type"], expected.0);
        if message["conversation_id"] != 1 {
            assert_eq!(message["conversation_title"], expected.1);
        } else {
            assert!(message["conversation_title"].is_string());
        }
    }
    assert_eq!(
        message_ids(&server.inbox(&dev, message_id(&human_mention))),
        vec![message_id(&broadcast), message_id(&reply), message_id(&legacy_broadcast)]
    );
    let replacement = server.token(&cookie, "dev");
    assert_eq!(message_ids(&server.inbox(&replacement, 0)), message_ids(&inbox));
}

#[test]
fn read_receipts_inbox_advances_only_delivered_member_conversations_monotonically() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let group = server.conversation(
        &cookie,
        json!({"title": "Read cursor room", "members": ["dev", "qa"]}),
        201,
    );
    let group_id = conversation_id(&group);
    let unrelated = server.conversation(&cookie, json!({"dm_role": "qa"}), 201);
    let unrelated_id = conversation_id(&unrelated);
    server.conversation_post(direct_id, Credentials::Human(&cookie), "first direct", None);
    let direct_last = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "last delivered direct",
        None,
    );
    server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "@dev first group",
        None,
    );
    let group_last = server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "@dev last delivered group",
        None,
    );
    let silent = server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "later unmatched group message",
        None,
    );
    server.conversation_post(unrelated_id, Credentials::Human(&cookie), "unrelated", None);
    server.conversation_post(direct_id, Credentials::Agent(&dev), "own later direct", None);
    let inbox = server.inbox(&dev, 0);
    assert_eq!(message_ids(&inbox).len(), 4);
    assert_eq!(
        server.read_cursor(direct_id, "agent", "dev"),
        Some(message_id(&direct_last))
    );
    assert_eq!(
        server.read_cursor(group_id, "agent", "dev"),
        Some(message_id(&group_last))
    );
    assert_eq!(server.read_cursor(group_id, "agent", "qa"), None);
    assert_eq!(server.read_cursor(unrelated_id, "agent", "dev"), None);
    assert_eq!(server.read_cursor(unrelated_id, "agent", "qa"), None);
    assert_eq!(server.read_cursor(direct_id, "human", "human"), Some(0));
    assert_eq!(server.read_cursor(1, "agent", "dev"), Some(0));
    assert!(message_ids(&server.inbox(&dev, message_id(&silent))).is_empty());
    assert_eq!(
        server.read_cursor(group_id, "agent", "dev"),
        Some(message_id(&group_last))
    );
    server
        .db()
        .execute(
            "UPDATE conversation_reads SET last_read_id = ?1
             WHERE conversation_id = ?2 AND member_type = 'agent' AND role = 'dev'",
            params![message_id(&silent), group_id],
        )
        .expect("seed newer saved cursor");
    server.inbox(&dev, 0);
    assert_eq!(
        server.read_cursor(group_id, "agent", "dev"),
        Some(message_id(&silent))
    );
    server.restart();
    assert_eq!(
        server.read_cursor(group_id, "agent", "dev"),
        Some(message_id(&silent))
    );
    assert_eq!(
        server.read_cursor(direct_id, "agent", "dev"),
        Some(message_id(&direct_last))
    );
}

#[test]
fn read_receipts_abandoned_inbox_stream_does_not_advance_agent_cursor() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let posted = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        &"x".repeat(2000),
        None,
    );
    let request = TestRequest::new()
        .with_method(tiny_http::Method::Get)
        .with_path("/api/inbox")
        .with_header(Header::from_bytes("Authorization", format!("Bearer {dev}")).unwrap());
    let mut prefix = Vec::new();
    server
        .app
        .borrow_mut()
        .dispatch(request.into(), |_, response| {
            response
                .into_reader()
                .take(128)
                .read_to_end(&mut prefix)
                .expect("read response prefix");
        });
    assert_eq!(prefix.len(), 128);
    assert_eq!(server.read_cursor(direct_id, "agent", "dev"), None);
    server.inbox(&dev, 0);
    assert_eq!(
        server.read_cursor(direct_id, "agent", "dev"),
        Some(message_id(&posted))
    );
}

#[test]
fn read_receipts_direct_human_messages_change_after_agent_polls() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let posted = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "direct request",
        None,
    );
    assert_eq!(posted["read_by"], json!([]));
    let before = server.conversation_messages(direct_id, Credentials::Human(&cookie), "");
    assert_eq!(before["messages"][0]["read_by"], json!([]));
    server.inbox(&dev, 0);
    let after = server.conversation_messages(direct_id, Credentials::Human(&cookie), "");
    assert_eq!(after["messages"][0]["read_by"], json!(["dev"]));
    let later = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "later request",
        None,
    );
    assert_eq!(later["read_by"], json!([]));
    let after = server.conversation_messages(direct_id, Credentials::Human(&cookie), "");
    assert_eq!(after["messages"][0]["read_by"], json!(["dev"]));
    assert_eq!(after["messages"][1]["read_by"], json!([]));
}

#[test]
fn read_receipts_group_lists_only_member_agents_whose_poll_covers_message() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let ops = server.token(&cookie, "ops");
    let group = server.conversation(
        &cookie,
        json!({"title": "Group receipts", "members": ["dev", "qa", "ops"]}),
        201,
    );
    let group_id = conversation_id(&group);
    server.conversation_post(group_id, Credentials::Human(&cookie), "earlier silent", None);
    let broadcast = server.conversation_post(
        group_id,
        Credentials::Human(&cookie),
        "@all request",
        None,
    );
    assert_eq!(broadcast["read_by"], json!([]));
    server.inbox(&dev, 0);
    let after_dev = server.conversation_messages(group_id, Credentials::Human(&cookie), "");
    assert_eq!(after_dev["messages"][0]["read_by"], json!([]));
    assert_eq!(after_dev["messages"][1]["read_by"], json!(["dev"]));
    let later = server.conversation_post(group_id, Credentials::Human(&cookie), "@dev later", None);
    server.inbox(&qa, 0);
    server.inbox(&ops, message_id(&later));
    server.inbox(&dev, 0);
    let after = server.conversation_messages(group_id, Credentials::Human(&cookie), "");
    assert_eq!(after["messages"][0]["read_by"], json!([]));
    assert_eq!(after["messages"][1]["read_by"], json!(["dev", "qa"]));
    assert_eq!(after["messages"][2]["read_by"], json!(["dev"]));
    assert_eq!(
        server.read_cursor(group_id, "agent", "qa"),
        Some(message_id(&broadcast))
    );
    assert_eq!(server.read_cursor(group_id, "agent", "ops"), None);
}

#[test]
fn read_receipts_agent_messages_follow_only_the_human_read_cursor() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let group = server.conversation(
        &cookie,
        json!({"title": "Human receipts", "members": ["dev", "qa"]}),
        201,
    );
    let group_id = conversation_id(&group);
    let first = server.conversation_post(group_id, Credentials::Agent(&dev), "@qa first", None);
    let second = server.conversation_post(group_id, Credentials::Agent(&dev), "@qa second", None);
    assert_eq!(first["read_by"], json!([]));
    server.inbox(&qa, 0);
    let before = server.conversation_messages(group_id, Credentials::Human(&cookie), "");
    assert_eq!(before["messages"][0]["read_by"], json!([]));
    assert_eq!(before["messages"][1]["read_by"], json!([]));
    server
        .mark_read(&cookie, group_id, message_id(&first))
        .assert_status(200);
    let after = server.conversation_messages(group_id, Credentials::Human(&cookie), "");
    assert_eq!(after["messages"][0]["read_by"], json!(["human"]));
    assert_eq!(after["messages"][1]["read_by"], json!([]));
    server
        .mark_read(&cookie, group_id, message_id(&second))
        .assert_status(200);
    server
        .mark_read(&cookie, group_id, message_id(&first))
        .assert_status(200);
    let after = server.conversation_messages(group_id, Credentials::Agent(&dev), "");
    assert_eq!(after["messages"][0]["read_by"], json!(["human"]));
    assert_eq!(after["messages"][1]["read_by"], json!(["human"]));
}

#[test]
fn unread_cursors_are_monotonic_and_conversation_activity_orders_the_list() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let dev_dm = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let qa_dm = server.conversation(&cookie, json!({"dm_role": "qa"}), 201);
    let dev_id = conversation_id(&dev_dm);
    let qa_id = conversation_id(&qa_dm);
    server.mark_read(&cookie, dev_id, 0).assert_status(200);
    let dev_first = server.conversation_post(dev_id, Credentials::Agent(&dev), "first dev", None);
    let qa_first = server.conversation_post(qa_id, Credentials::Agent(&qa), "first qa", None);
    let human = server.conversation_post(dev_id, Credentials::Human(&cookie), "human followup", None);
    let dev_second = server.conversation_post(dev_id, Credentials::Agent(&dev), "second dev", None);
    let listed = server.conversations(&cookie);
    assert_eq!(listed[0]["id"], dev_id);
    assert_eq!(listed[1]["id"], qa_id);
    assert_eq!(listed[0]["last_message"], last_message_summary(&dev_second));
    assert_eq!(listed[0]["unread_count"], 2);
    assert_eq!(listed[1]["last_message"], last_message_summary(&qa_first));
    assert_eq!(listed[1]["unread_count"], 1);
    server
        .mark_read(&cookie, dev_id, message_id(&dev_first))
        .assert_status(200);
    assert_eq!(server.conversations(&cookie)[0]["unread_count"], 1);
    server.mark_read(&cookie, dev_id, 0).assert_status(200);
    assert_eq!(server.conversations(&cookie)[0]["unread_count"], 1);
    for invalid_id in [-1, message_id(&qa_first), 999999] {
        assert_eq!(
            server
                .mark_read(&cookie, dev_id, invalid_id)
                .assert_status(400)
                .json(),
            json!({"error": "invalid_last_read_id"})
        );
    }
    server
        .mark_read(&cookie, dev_id, message_id(&human))
        .assert_status(200);
    assert_eq!(server.conversations(&cookie)[0]["unread_count"], 1);
    server
        .mark_read(&cookie, dev_id, message_id(&dev_second))
        .assert_status(200);
    server
        .mark_read(&cookie, dev_id, message_id(&dev_first))
        .assert_status(200);
    assert_eq!(server.conversations(&cookie)[0]["unread_count"], 0);
    server
        .json_request(
            "POST",
            &format!("/api/conversations/{dev_id}/read"),
            Credentials::Agent(&dev),
            Some(json!({"last_read_id": message_id(&dev_second)})),
        )
        .assert_status(401);
    server.mark_read(&cookie, 999999, 0).assert_status(404);
    server.restart();
    let restarted = server.conversations(&cookie);
    assert_eq!(restarted[0]["unread_count"], 0);
    assert_eq!(restarted[1]["unread_count"], 1);
    let qa_human = server.conversation_post(qa_id, Credentials::Human(&cookie), "latest qa activity", None);
    let reordered = server.conversations(&cookie);
    assert_eq!(reordered[0]["id"], qa_id);
    assert_eq!(reordered[0]["last_message"], last_message_summary(&qa_human));
    assert_eq!(reordered[0]["unread_count"], 1);
}

#[test]
fn conversation_list_orders_activity_timestamps_before_ids_and_uses_empty_room_creation() {
    let server = TestServer::start();
    let cookie = server.login();
    let first = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let second = server.conversation(&cookie, json!({"dm_role": "qa"}), 201);
    let empty = server.conversation(
        &cookie,
        json!({"title": "Newest empty room", "members": ["dev"]}),
        201,
    );
    let first_id = conversation_id(&first);
    let second_id = conversation_id(&second);
    let empty_id = conversation_id(&empty);
    let first_message = server.conversation_post(
        first_id,
        Credentials::Human(&cookie),
        "earlier ID but newer activity",
        None,
    );
    let second_message = server.conversation_post(
        second_id,
        Credentials::Human(&cookie),
        "later ID but older activity",
        None,
    );
    let connection = server.db();
    for (message, timestamp) in [
        (&first_message, "2040-01-01T00:00:00Z"),
        (&second_message, "2039-01-01T00:00:00Z"),
    ] {
        connection
            .execute(
                "UPDATE messages SET created_at = ?1 WHERE id = ?2",
                params![timestamp, message_id(message)],
            )
            .expect("set deterministic message activity timestamp");
    }
    connection
        .execute(
            "UPDATE conversations SET created_at = '2041-01-01T00:00:00Z' WHERE id = ?1",
            params![empty_id],
        )
        .expect("set deterministic empty room creation timestamp");
    let listed = server.conversations(&cookie);
    assert_eq!(
        listed.iter().map(conversation_id).collect::<Vec<_>>(),
        vec![empty_id, first_id, second_id, 1]
    );
    assert!(listed[0]["last_message"].is_null());
    assert_eq!(listed[1]["last_message"]["id"], message_id(&first_message));
    assert_eq!(listed[2]["last_message"]["id"], message_id(&second_message));
}

#[test]
fn human_management_endpoints_require_cookie_authentication() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    for path in [
        "/api/session",
        "/api/agents",
        "/api/admin/invites",
    ] {
        for credentials in [Credentials::None, Credentials::Agent(&dev)] {
            server
                .json_request("GET", path, credentials, None)
                .assert_status(401);
        }
    }
    for credentials in [Credentials::None, Credentials::Agent(&dev)] {
        server
            .json_request(
                "POST",
                "/api/conversations",
                credentials,
                Some(json!({"dm_role": "dev"})),
            )
            .assert_status(401);
    }
    let session = server
        .json_request("GET", "/api/session", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    assert_eq!(session["authenticated"], true);
    assert_eq!(session["sender_type"], "human");
    assert_eq!(session["sender_role"], "human");
    assert_eq!(
        session["weekly_admin_role"],
        server
            .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
            .assert_status(200)
            .json()["weekly_admin_role"]
    );
    server
        .db()
        .execute(
            "UPDATE human_sessions SET expires_at = '1970-01-01T00:00:00Z'",
            [],
        )
        .expect("expire management session");
    server
        .json_request("GET", "/api/session", Credentials::Human(&cookie), None)
        .assert_status(401);
}

#[test]
fn agent_directory_tracks_global_sent_stats_and_active_role_tokens() {
    let server = TestServer::start();
    let cookie = server.login();
    let initial = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    let agents = initial["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 4);
    for (role, display_name) in [
        ("pm", "Muse"),
        ("dev", "小怪兽"),
        ("qa", "零"),
        ("ops", "守岸人"),
    ] {
        let agent = agents
            .iter()
            .find(|agent| agent["role"] == role)
            .expect("directory agent");
        assert_eq!(agent["display_name"], display_name);
        assert_eq!(agent["has_active_token"], false);
        assert_eq!(agent["message_count"], 0);
        assert!(agent.get("last_message_at").is_some());
        assert!(agent["last_message_at"].is_null());
    }
    let dev = server.token(&cookie, "dev");
    let dm = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    server.post(Credentials::Agent(&dev), "directory legacy message", None);
    let direct = server.conversation_post(
        conversation_id(&dm),
        Credentials::Agent(&dev),
        "directory direct message",
        None,
    );
    server.conversation_post(
        conversation_id(&dm),
        Credentials::Human(&cookie),
        "human messages do not change sent stats",
        None,
    );
    let rotated = server.token(&cookie, "dev");
    let directory = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    let agents = directory["agents"].as_array().expect("agents array");
    let dev_agent = agents
        .iter()
        .find(|agent| agent["role"] == "dev")
        .expect("dev directory entry");
    assert_eq!(dev_agent["message_count"], 2);
    assert_eq!(dev_agent["last_message_at"], direct["created_at"]);
    assert_eq!(dev_agent["has_active_token"], true);
    assert!(dev_agent.get("token").is_none());
    assert!(dev_agent.get("token_hash").is_none());
    server
        .json_request(
            "POST",
            "/api/admin/tokens/revoke",
            Credentials::Human(&cookie),
            Some(json!({"role": "dev"})),
        )
        .assert_status(200);
    let revoked = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    let revoked_dev = revoked["agents"]
        .as_array()
        .expect("agents array")
        .iter()
        .find(|agent| agent["role"] == "dev")
        .expect("revoked dev directory entry");
    assert_eq!(revoked_dev["message_count"], 2);
    assert_eq!(revoked_dev["has_active_token"], false);
    server
        .json_request("GET", "/api/inbox", Credentials::Agent(&rotated), None)
        .assert_status(401);
}

#[test]
fn ux_presence_tracks_only_authenticated_valid_inbox_polls_and_survives_restart() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let directory_entry = |server: &TestServer| {
        server.json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
            .assert_status(200).json()["agents"].as_array().unwrap().iter()
            .find(|agent| agent["role"] == "dev").unwrap().clone()
    };
    assert!(directory_entry(&server)["last_seen"].is_null());
    assert_eq!(directory_entry(&server)["online"], false);
    server.post(Credentials::Agent(&dev), "synthetic presence message", None);
    server.json_request("GET", "/api/history", Credentials::Agent(&dev), None)
        .assert_status(200);
    server.json_request("GET", "/api/inbox?unexpected=1", Credentials::Agent(&dev), None)
        .assert_status(400);
    server.json_request("GET", "/api/inbox", Credentials::None, None)
        .assert_status(401);
    assert!(directory_entry(&server)["last_seen"].is_null());
    server.inbox(&dev, 0);
    let seen = directory_entry(&server);
    assert_eq!(seen["online"], true);
    assert!(seen["last_seen"].as_str().unwrap().ends_with('Z'));
    server.restart();
    assert_eq!(directory_entry(&server)["last_seen"], seen["last_seen"]);
    server.db().execute("UPDATE agents SET last_seen = ?1 WHERE role = 'dev'",
        [util::unix_now() - 180]).unwrap();
    assert_eq!(directory_entry(&server)["online"], false);
    let earlier_poll = util::unix_now() - 60;
    server.db().execute("UPDATE agents SET last_seen = ?1 WHERE role = 'dev'", [earlier_poll]).unwrap();
    assert_eq!(directory_entry(&server)["online"], true);
    server.json_request("GET", "/api/inbox?since_id=-1", Credentials::Agent(&dev), None)
        .assert_status(400);
    server.json_request("GET", "/api/inbox", Credentials::Agent(&random_hex()), None)
        .assert_status(401);
    assert_eq!(directory_entry(&server)["last_seen"], util::iso8601(earlier_poll));
    server.db().execute("UPDATE agents SET last_seen = ?1 WHERE role = 'dev'",
        [util::unix_now() + 3600]).unwrap();
    assert_eq!(directory_entry(&server)["online"], false);
    server.inbox(&dev, 0);
    assert_eq!(directory_entry(&server)["online"], true);
}

#[test]
fn ux_conversation_metadata_is_human_owned_persistent_and_preserves_archived_history() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let group = server.conversation(&cookie, json!({"title":"synthetic group", "members":["dev"]}), 201);
    let room_id = conversation_id(&group);
    assert_eq!(group["pinned"], false);
    assert_eq!(group["archived"], false);
    assert_eq!(group["last_read_id"], 0);
    let message = server.conversation_post(room_id, Credentials::Human(&cookie), "@dev archived delivery", None);
    let path = format!("/api/conversations/{room_id}");
    server.json_request("PATCH", &path, Credentials::None, Some(json!({"pinned":true})))
        .assert_status(401);
    server.json_request("PATCH", &path, Credentials::Agent(&dev), Some(json!({"pinned":true})))
        .assert_status(401);
    let updated = server.json_request("PATCH", &path, Credentials::Human(&cookie),
        Some(json!({"title":"  新群名  ", "pinned":true, "archived":true})))
        .assert_status(200).json();
    assert_eq!(updated["title"], "新群名");
    assert_eq!(updated["pinned"], true);
    assert_eq!(updated["archived"], true);
    server.restart();
    let listed = server.conversations(&cookie).into_iter().find(|room| room["id"] == room_id).unwrap();
    assert_eq!(listed["title"], "新群名");
    assert_eq!(listed["pinned"], true);
    assert_eq!(listed["archived"], true);
    let agent_room = server.conversations_for(Credentials::Agent(&dev)).into_iter()
        .find(|room| room["id"] == room_id).unwrap();
    assert_eq!(agent_room["archived"], false);
    assert_eq!(agent_room["pinned"], false);
    assert_eq!(server.conversation_messages(room_id, Credentials::Human(&cookie), "")["messages"][0]["id"], message["id"]);
    assert!(message_ids(&server.inbox(&dev, 0)).contains(&message["id"].as_i64().unwrap()));
    let restored = server.json_request("PATCH", &path, Credentials::Human(&cookie), Some(json!({"archived":false})))
        .assert_status(200).json();
    assert_eq!(restored["archived"], false);
    assert_eq!(restored["pinned"], true);
}

#[test]
fn ux_metadata_rejects_invalid_fields_titles_and_missing_membership() {
    let server = TestServer::start();
    let cookie = server.login();
    for input in [json!({}), json!({"unknown":true}), json!({"pinned":1}), json!({"archived":null}),
        json!({"title":null,"pinned":true}), json!({"title":"  ","pinned":true}),
        json!({"title":"字".repeat(81)}), json!({"title":"🌟".repeat(81)})] {
        server.json_request("PATCH", "/api/conversations/1", Credentials::Human(&cookie), Some(input))
            .assert_status(400);
    }
    server.json_request("PATCH", "/api/conversations/1", Credentials::Human(&cookie), Some(json!({"title":"字".repeat(80)})))
        .assert_status(200);
    let renamed = server.json_request("PATCH", "/api/conversations/1", Credentials::Human(&cookie),
        Some(json!({"title":format!("  {}  ", "🌟".repeat(80))})))
        .assert_status(200).json();
    assert_eq!(renamed["title"], "🌟".repeat(80));
    assert_eq!(renamed["pinned"], false);
    let dm = server.conversation(&cookie, json!({"dm_role":"dev"}), 201);
    server.json_request("PATCH", &format!("/api/conversations/{}", conversation_id(&dm)),
        Credentials::Human(&cookie), Some(json!({"title":"renamed dm"}))).assert_status(400);
    server.json_request("PATCH", "/api/conversations/987654", Credentials::Human(&cookie), Some(json!({})))
        .assert_status(404);
    server.exchange("PATCH", "/api/conversations/987654", Credentials::Human(&cookie), b"{", false)
        .expect("malformed payload request").assert_status(404);
    server.db().execute("DELETE FROM conversation_members WHERE conversation_id = 1 AND member_type = 'human'", []).unwrap();
    server.json_request("PATCH", "/api/conversations/1", Credentials::Human(&cookie), Some(json!({})))
        .assert_status(404);
    server.exchange("PATCH", "/api/conversations/1", Credentials::Human(&cookie), b"{", false)
        .expect("malformed nonmember payload request").assert_status(404);
}

#[test]
fn ux_search_covers_full_history_literal_queries_and_never_marks_read() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let ops = server.token(&cookie, "ops");
    let dm = server.conversation(&cookie, json!({"dm_role":"dev"}), 201);
    let room_id = conversation_id(&dm);
    let oldest = server.conversation_post(room_id, Credentials::Human(&cookie), "old needle 100%_ 中文 + &", None);
    server.seed_agent_messages(room_id, "dev", 120);
    let newest = server.conversation_post(room_id, Credentials::Human(&cookie), "NEW NEEDLE", Some(oldest["id"].as_i64().unwrap()));
    let search = |query: &str, credentials| server.json_request("GET",
        &format!("/api/conversations/{room_id}/search?{query}"), credentials, None);
    let result = search("q=needle", Credentials::Human(&cookie)).assert_status(200).json();
    assert_eq!(message_ids(&result), vec![newest["id"].as_i64().unwrap(), oldest["id"].as_i64().unwrap()]);
    assert_eq!(result["limit"], 50);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["messages"][0]["reply_to"], oldest["id"]);
    assert_eq!(result["messages"][0]["read_by"], json!([]));
    assert_eq!(result["messages"][0]["mentions"], json!([]));
    assert_eq!(message_ids(&search("q=100%25_", Credentials::Agent(&dev)).assert_status(200).json()), vec![oldest["id"].as_i64().unwrap()]);
    assert_eq!(message_ids(&search("q=%E4%B8%AD%E6%96%87+%2B+%26", Credentials::Human(&cookie)).assert_status(200).json()), vec![oldest["id"].as_i64().unwrap()]);
    assert_eq!(server.read_cursor(room_id, "human", "human"), Some(0));
    assert_eq!(server.read_cursor(room_id, "agent", "dev"), None);
    assert_eq!(server.db().query_row("SELECT COUNT(*) FROM agent_message_reads", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    let limited = search("q=earlier", Credentials::Human(&cookie)).assert_status(200).json();
    assert_eq!(limited["messages"].as_array().unwrap().len(), 50);
    assert_eq!(limited["truncated"], true);
    let ids = message_ids(&limited);
    assert!(ids.windows(2).all(|pair| pair[0] > pair[1]));
    search("q=needle", Credentials::None).assert_status(401);
    search("q=needle", Credentials::Agent(&ops)).assert_status(404);
    search("bad", Credentials::Agent(&ops)).assert_status(404);
}

#[test]
fn ux_search_validates_percent_encoding_bounds_and_query_shape() {
    let server = TestServer::start();
    let cookie = server.login();
    for query in ["", "q=", "q=+", "q=x&q=y", "q=x&other=y", "other=x", "q=%", "q=%GG", "q=%FF", "q=x=y", "q=%00"] {
        server.json_request("GET", &format!("/api/conversations/1/search?{query}"), Credentials::Human(&cookie), None)
            .assert_status(400);
    }
    server.json_request("GET", &format!("/api/conversations/1/search?q={}", "a".repeat(101)), Credentials::Human(&cookie), None)
        .assert_status(400);
    server.json_request("GET", &format!("/api/conversations/1/search?q={}", "a".repeat(100)), Credentials::Human(&cookie), None)
        .assert_status(200);
    server.json_request("GET", &format!("/api/conversations/1/search?q={}", "%F0%9F%8C%9F".repeat(100)), Credentials::Human(&cookie), None)
        .assert_status(200);
    server.json_request("GET", &format!("/api/conversations/1/search?q={}", "%F0%9F%8C%9F".repeat(101)), Credentials::Human(&cookie), None)
        .assert_status(400);
    server.json_request("GET", "/api/conversations/987654/search?bad", Credentials::Human(&cookie), None)
        .assert_status(404);
}

#[test]
fn invite_listing_exposes_lifecycle_booleans_without_secret_fields() {
    let server = TestServer::start();
    let cookie = server.login();
    let pending = server.invite(&cookie, "pm");
    let redeemed = server.invite(&cookie, "dev");
    server
        .redeem(redeemed["code"].as_str().expect("redeemed invite code"))
        .assert_status(200);
    let revoked = server.invite(&cookie, "qa");
    let revoked_id: i64 = server
        .db()
        .query_row("SELECT id FROM invites WHERE role = 'qa'", [], |row| row.get(0))
        .expect("revoked invite id");
    server
        .json_request(
            "POST",
            "/api/admin/invites/revoke",
            Credentials::Human(&cookie),
            Some(json!({"invite_id": revoked_id})),
        )
        .assert_status(200);
    let listing = server
        .json_request(
            "GET",
            "/api/admin/invites",
            Credentials::Human(&cookie),
            None,
        )
        .assert_status(200)
        .json();
    let invites = listing["invites"].as_array().expect("invites array");
    assert_eq!(invites.len(), 3);
    for (role, redeemed, revoked) in [("pm", false, false), ("dev", true, false), ("qa", false, true)] {
        let invite = invites
            .iter()
            .find(|invite| invite["role"] == role)
            .expect("listed invite");
        assert!(invite["id"].is_i64());
        assert!(invite["expires_at"].is_string());
        assert_eq!(invite["redeemed"], redeemed);
        assert_eq!(invite["revoked"], revoked);
        for field in ["code", "salt", "code_hash", "token", "token_hash"] {
            assert!(invite.get(field).is_none(), "invite listing exposed {field}");
        }
    }
    let serialized = listing.to_string();
    for invite in [&pending, &redeemed, &revoked] {
        assert!(!serialized.contains(invite["code"].as_str().expect("secret invite code")));
    }
}

#[test]
fn direct_breaker_warning_is_once_per_streak_and_does_not_count() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let weekly_admin = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json()["weekly_admin_role"]
        .as_str()
        .expect("weekly admin role")
        .to_owned();
    let admin = match weekly_admin.as_str() {
        "dev" => dev.clone(),
        "qa" => qa.clone(),
        role => server.token(&cookie, role),
    };
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let mut warning_id = 0;
    for count in 1..=20 {
        let posted = server.conversation_post(
            direct_id,
            Credentials::Agent(&dev),
            "direct agent update",
            None,
        );
        assert_eq!(posted["breaker"], breaker_state(count, 20));
        let history = server.conversation_messages(direct_id, Credentials::Human(&cookie), "");
        assert_eq!(history["breaker"], breaker_state(count, 20));
        let system_count = usize::from(count >= 14) + usize::from(count >= 20);
        assert_eq!(system_messages(&history).len(), system_count);
        assert_eq!(
            message_ids(&history).len() as i64,
            count + system_count as i64
        );
        if count == 14 {
            let notice = system_messages(&history)[0];
            warning_id = message_id(notice);
            assert_eq!(warning_id, message_id(&posted) + 1);
            assert_eq!(notice["conversation_id"], direct_id);
            assert_eq!(notice["sender_type"], "agent");
            assert_eq!(notice["sender_role"], "system");
            assert_eq!(
                notice["body"],
                "系统预警：本会话智能体连续发言已达 14/20 条，请收敛并给出阶段结论与下一步。"
            );
            assert!(notice["reply_to"].is_null());
        }
        let mut expected_inbox = if count >= 14 {
            vec![warning_id]
        } else {
            Vec::new()
        };
        if count == 20 {
            let pause_notice = system_messages(&history)[1];
            assert!(pause_notice["body"]
                .as_str()
                .expect("pause notice body")
                .contains("已暂停"));
            assert!(message_ids(&server.inbox(&admin, 0)).contains(&message_id(pause_notice)));
            expected_inbox.push(message_id(pause_notice));
        }
        assert_eq!(message_ids(&server.inbox(&dev, 0)), expected_inbox);
        if count < 20 || weekly_admin != "qa" {
            assert!(message_ids(&server.inbox(&qa, 0)).is_empty());
        }
        if count == 10 || count == 14 {
            server.restart();
        }
    }
    assert_eq!(
        server
            .json_request(
                "POST",
                &format!("/api/conversations/{direct_id}/messages"),
                Credentials::Agent(&dev),
                Some(json!({"body": "paused direct conversation"})),
            )
            .assert_status(403)
            .json(),
        json!({"error": "breaker_paused"})
    );
    let human = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "start another work cycle",
        None,
    );
    assert_eq!(human["breaker"], breaker_state(0, 20));
    server.restart();
    server.seed_agent_messages(direct_id, "dev", 13);
    let resumed = server.conversation_post(
        direct_id,
        Credentials::Agent(&dev),
        "converge in the new work cycle",
        None,
    );
    assert_eq!(resumed["breaker"], breaker_state(14, 20));
    let history = server.conversation_messages(direct_id, Credentials::Human(&cookie), "");
    assert_eq!(history["breaker"], breaker_state(14, 20));
    let notices = system_messages(&history);
    assert_eq!(notices.len(), 3);
    let resumed_warning = notices
        .iter()
        .find(|message| {
            message_id(message) > message_id(&human)
                && message["body"].as_str().unwrap_or_default().contains("14/20")
        })
        .expect("warning after human resume");
    assert!(message_id(resumed_warning) > message_id(&human));
    assert_eq!(
        message_ids(&server.inbox(&dev, message_id(&human))),
        vec![message_id(resumed_warning)]
    );
}

#[test]
fn group_breaker_warning_reaches_every_member_without_mentions() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let outsider = server.token(&cookie, "ops");
    let group = server.conversation(
        &cookie,
        json!({"title": "Converging workflow", "members": ["dev", "qa"]}),
        201,
    );
    let group_id = conversation_id(&group);
    server.seed_agent_messages(group_id, "dev", 26);
    let before = server.conversation_messages(group_id, Credentials::Agent(&dev), "");
    assert_eq!(before["breaker"], breaker_state(26, 40));
    assert!(system_messages(&before).is_empty());
    let posted = server.conversation_post(
        group_id,
        Credentials::Agent(&dev),
        "agent update without a mention",
        None,
    );
    assert_eq!(posted["breaker"], breaker_state(27, 40));
    let history = server.conversation_messages(group_id, Credentials::Human(&cookie), "");
    assert_eq!(history["breaker"], breaker_state(27, 40));
    let notices = system_messages(&history);
    assert_eq!(notices.len(), 1);
    let notice = notices[0];
    assert_eq!(notice["sender_type"], "agent");
    assert_eq!(notice["sender_role"], "system");
    assert!(notice["body"]
        .as_str()
        .expect("system notice body")
        .contains("27/40"));
    for token in [&dev, &qa] {
        let inbox = server.inbox(token, 0);
        assert_eq!(message_ids(&inbox), vec![message_id(notice)]);
        let delivered = &inbox["messages"][0];
        for field in [
            "id",
            "sender_type",
            "sender_role",
            "body",
            "reply_to",
            "mentions",
            "created_at",
            "conversation_id",
        ] {
            assert_eq!(delivered[field], notice[field]);
        }
        assert!(message_ids(&server.inbox(token, message_id(notice))).is_empty());
    }
    assert!(message_ids(&server.inbox(&outsider, 0)).is_empty());
    let next = server.conversation_post(
        group_id,
        Credentials::Agent(&qa),
        "stage conclusion",
        None,
    );
    assert_eq!(next["breaker"], breaker_state(28, 40));
    let history = server.conversation_messages(group_id, Credentials::Human(&cookie), "");
    assert_eq!(system_messages(&history).len(), 1);
    assert_eq!(message_ids(&history).len(), 29);
}

#[test]
fn manual_reset_persists_and_allows_another_default_group_warning() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let pm = server.token(&cookie, "pm");
    let ops = server.token(&cookie, "ops");
    server.seed_agent_messages(1, "dev", 53);
    let first = server.post(Credentials::Agent(&dev), "first convergence threshold", None);
    assert_eq!(first["breaker"], breaker_state(54, 80));
    let history = server
        .json_request("GET", "/api/history", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    assert_eq!(history["breaker"], breaker_state(54, 80));
    assert_eq!(system_messages(&history).len(), 1);
    let first_warning_id = message_id(system_messages(&history)[0]);
    for token in [&dev, &qa, &pm, &ops] {
        assert_eq!(message_ids(&server.inbox(token, 0)), vec![first_warning_id]);
    }
    let reset = server
        .json_request(
            "POST",
            "/api/admin/breaker/reset",
            Credentials::Human(&cookie),
            Some(json!({})),
        )
        .assert_status(200)
        .json();
    assert_eq!(reset, breaker_state(0, 80));
    server.restart();
    assert_eq!(server.breaker(), breaker_state(0, 80));
    server.seed_agent_messages(1, "dev", 53);
    let second = server.post(Credentials::Agent(&dev), "second convergence threshold", None);
    assert_eq!(second["breaker"], breaker_state(54, 80));
    assert_eq!(server.breaker(), breaker_state(54, 80));
    let history = server.conversation_messages(1, Credentials::Human(&cookie), "?limit=200");
    let notices = system_messages(&history);
    assert_eq!(notices.len(), 2);
    assert_eq!(message_ids(&history).len(), 110);
    let second_warning_id = message_id(notices[1]);
    assert!(second_warning_id > first_warning_id);
    for token in [&dev, &qa, &pm, &ops] {
        assert_eq!(
            message_ids(&server.inbox(token, first_warning_id)),
            vec![second_warning_id]
        );
    }
}

#[test]
fn weekly_admin_auth_pending_pause_notifications_and_recent_messages() {
    let server = TestServer::start();
    let cookie = server.login();
    let directory = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    let admin_role = directory["weekly_admin_role"]
        .as_str()
        .expect("weekly admin role")
        .to_owned();
    let non_admin_role = ["pm", "dev", "qa", "ops"]
        .into_iter()
        .find(|role| *role != admin_role)
        .expect("non-admin role");
    let admin = server.token(&cookie, &admin_role);
    let non_admin = server.token(&cookie, non_admin_role);
    server
        .json_request("GET", "/api/admin-agent/pending", Credentials::Agent(&non_admin), None)
        .assert_status(403);
    for path in [
        "/api/admin-agent/breaker/reset",
        "/api/admin-agent/breaker/close",
    ] {
        server
            .json_request(
                "POST",
                path,
                Credentials::Agent(&non_admin),
                Some(json!({"conversation_id": 1, "note": "not authorized"})),
            )
            .assert_status(403);
    }
    assert!(server
        .json_request("GET", "/api/admin-agent/pending", Credentials::Agent(&admin), None)
        .assert_status(200)
        .json()["conversations"]
        .as_array()
        .expect("pending conversations")
        .is_empty());

    let direct = server.conversation(
        &cookie,
        json!({"dm_role": non_admin_role}),
        201,
    );
    let conversation_id = conversation_id(&direct);
    server.seed_agent_messages(conversation_id, non_admin_role, 19);
    let long_body = "x".repeat(1_000);
    let posted = server.conversation_post(
        conversation_id,
        Credentials::Agent(&non_admin),
        &long_body,
        None,
    );
    assert_eq!(posted["breaker"]["paused"], true);

    let pending = server
        .json_request("GET", "/api/admin-agent/pending", Credentials::Agent(&admin), None)
        .assert_status(200)
        .json();
    assert_eq!(pending["weekly_admin_role"], admin_role);
    let items = pending["conversations"].as_array().expect("pending array");
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item["conversation_id"], conversation_id);
    assert_eq!(item["id"], conversation_id);
    assert_eq!(item["breaker"]["paused"], true);
    assert!(item.get("last_message").is_none());
    assert!(!item["members"]
        .as_array()
        .expect("conversation members")
        .iter()
        .any(|member| member["role"] == admin_role));
    let recent = item["messages"].as_array().expect("recent messages");
    assert_eq!(recent.len(), 10);
    let clipped = recent
        .iter()
        .find(|message| message["id"] == message_id(&posted))
        .expect("posted long message");
    assert_eq!(clipped["sender_role"], non_admin_role);
    assert_eq!(clipped["body"].as_str().expect("clipped body").chars().count(), 500);
    for message in recent {
        assert!(message.get("created_at").is_some());
        assert!(message.get("id").is_some());
    }

    let inbox = server.inbox(&admin, 0);
    let inbox_messages = inbox["messages"].as_array().expect("admin inbox messages");
    assert_eq!(inbox_messages.len(), 1);
    assert_eq!(inbox_messages[0]["sender_role"], "system");
    assert_eq!(inbox_messages[0]["conversation_id"], conversation_id);
    assert!(inbox_messages[0]["body"]
        .as_str()
        .expect("pause notification")
        .contains("已暂停"));
    assert_eq!(server.read_cursor(conversation_id, "agent", &admin_role), None);
}

#[test]
fn weekly_admin_reset_restarts_nondefault_breaker_and_warning_eligibility() {
    let server = TestServer::start();
    let cookie = server.login();
    let admin_role = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json()["weekly_admin_role"]
        .as_str()
        .expect("weekly admin role")
        .to_owned();
    let non_admin_role = ["pm", "dev", "qa", "ops"]
        .into_iter()
        .find(|role| *role != admin_role)
        .expect("non-admin role");
    let admin = server.token(&cookie, &admin_role);
    let non_admin = server.token(&cookie, non_admin_role);
    let direct = server.conversation(
        &cookie,
        json!({"dm_role": non_admin_role}),
        201,
    );
    let conversation_id = conversation_id(&direct);
    server
        .json_request(
            "POST",
            "/api/admin-agent/breaker/reset",
            Credentials::Agent(&admin),
            Some(json!({"conversation_id": conversation_id, "note": "Reset while running"})),
        )
        .assert_status(409);
    server.seed_agent_messages(conversation_id, non_admin_role, 19);
    let paused = server.conversation_post(
        conversation_id,
        Credentials::Agent(&non_admin),
        "pause this room",
        None,
    );
    assert_eq!(paused["breaker"]["consecutive_agent_messages"], 20);
    let note = "The team agreed on a new work cycle.";
    let reset = server
        .json_request(
            "POST",
            "/api/admin-agent/breaker/reset",
            Credentials::Agent(&admin),
            Some(json!({"conversation_id": conversation_id, "note": note})),
        )
        .assert_status(200)
        .json();
    assert_eq!(reset["breaker"], breaker_state(0, 20));
    let history = server.conversation_messages(conversation_id, Credentials::Human(&cookie), "");
    assert!(system_messages(&history)
        .iter()
        .any(|message| {
            message["sender_role"] == "system"
                && message["body"].as_str().unwrap_or_default().contains(note)
        }));

    server.seed_agent_messages(conversation_id, non_admin_role, 13);
    let warning_post = server.conversation_post(
        conversation_id,
        Credentials::Agent(&non_admin),
        "reached warning threshold again",
        None,
    );
    assert_eq!(warning_post["breaker"], breaker_state(14, 20));
    let history = server.conversation_messages(conversation_id, Credentials::Human(&cookie), "");
    assert!(system_messages(&history).iter().any(|message| {
        message["body"]
            .as_str()
            .unwrap_or_default()
            .contains("14/20")
    }));

    let connection = server.db();
    let (event_type, actor, metadata): (String, String, String) = connection
        .query_row(
            "SELECT event_type, actor, metadata_json FROM audit_events
             WHERE event_type = 'admin_agent_breaker_reset' ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("admin reset audit record");
    assert_eq!(event_type, "admin_agent_breaker_reset");
    assert_eq!(actor, format!("agent:{admin_role}"));
    assert_eq!(serde_json::from_str::<Value>(&metadata).expect("audit metadata"), json!({"conversation_id": conversation_id}));
    assert!(!metadata.contains(note));
}

#[test]
fn weekly_admin_close_keeps_paused_breaker_unchanged() {
    let server = TestServer::start();
    let cookie = server.login();
    let admin_role = server
        .json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json()["weekly_admin_role"]
        .as_str()
        .expect("weekly admin role")
        .to_owned();
    let non_admin_role = ["pm", "dev", "qa", "ops"]
        .into_iter()
        .find(|role| *role != admin_role)
        .expect("non-admin role");
    let admin = server.token(&cookie, &admin_role);
    let non_admin = server.token(&cookie, non_admin_role);
    let direct = server.conversation(
        &cookie,
        json!({"dm_role": non_admin_role}),
        201,
    );
    let conversation_id = conversation_id(&direct);
    server.seed_agent_messages(conversation_id, non_admin_role, 19);
    server.conversation_post(
        conversation_id,
        Credentials::Agent(&non_admin),
        "pause this room",
        None,
    );
    let note = "This workstream is complete.";
    let closed = server
        .json_request(
            "POST",
            "/api/admin-agent/breaker/close",
            Credentials::Agent(&admin),
            Some(json!({"conversation_id": conversation_id, "note": note})),
        )
        .assert_status(200)
        .json();
    assert_eq!(closed["breaker"], breaker_state(20, 20));
    let history = server.conversation_messages(conversation_id, Credentials::Human(&cookie), "");
    assert_eq!(history["breaker"], breaker_state(20, 20));
    assert!(system_messages(&history)
        .iter()
        .any(|message| {
            message["sender_role"] == "system"
                && message["body"].as_str().unwrap_or_default().contains(note)
        }));
    server
        .json_request(
            "POST",
            &format!("/api/conversations/{conversation_id}/messages"),
            Credentials::Agent(&non_admin),
            Some(json!({"body": "should still be blocked"})),
        )
        .assert_status(403);
}

#[test]
fn administration_notices_use_display_names_and_pending_messages_keep_pin_flags() {
    let server = TestServer::start();
    let cookie = server.login();
    let directory = server.json_request("GET", "/api/agents", Credentials::Human(&cookie), None)
        .assert_status(200).json();
    let admin_role = directory["weekly_admin_role"].as_str().unwrap();
    let admin_name = directory["agents"].as_array().unwrap().iter()
        .find(|agent| agent["role"] == admin_role).unwrap()["display_name"].as_str().unwrap();
    let speaker_role = if admin_role == "dev" { "qa" } else { "dev" };
    let admin = server.token(&cookie, admin_role);
    let speaker = server.token(&cookie, speaker_role);
    let room_id = conversation_id(&server.conversation(&cookie, json!({"dm_role": speaker_role}), 201));
    for action in ["reset", "close"] {
        server.seed_agent_messages(room_id, speaker_role, 19);
        let message = server.conversation_post(room_id, Credentials::Agent(&speaker), "@所有人 请处理阶段结论", None);
        assert_eq!(message["pinned"], true);
        let pending = server.json_request("GET", "/api/admin-agent/pending", Credentials::Agent(&admin), None)
            .assert_status(200).json();
        let recent = pending["conversations"][0]["messages"].as_array().unwrap();
        assert_eq!(recent.iter().find(|entry| entry["id"] == message["id"]).unwrap()["pinned"], true);
        assert!(recent.iter().all(|entry| entry["pinned"].is_boolean()));
        server.json_request("POST", &format!("/api/admin-agent/breaker/{action}"), Credentials::Agent(&admin),
            Some(json!({"conversation_id": room_id, "note": "已检查阶段结论"}))).assert_status(200);
        let history = server.conversation_messages(room_id, Credentials::Human(&cookie), "");
        let notices = system_messages(&history);
        let administration = notices.last().unwrap();
        let body = administration["body"].as_str().unwrap();
        assert!(body.contains(admin_name), "administration notice must identify the administrator by display name");
        assert!(body.contains("已检查阶段结论"));
        assert_eq!(administration["pinned"], false);
        for notice in notices {
            let text = notice["body"].as_str().unwrap();
            for internal in ["pm", "dev", "qa", "ops", "OPDEV", "@human", "@我"] {
                assert!(!text.contains(internal), "internal role leaked in a generated notice: {text}");
            }
        }
    }
}

#[test]
fn conversation_breakers_are_isolated_and_persist_across_restart() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let pm = server.token(&cookie, "pm");
    let ops = server.token(&cookie, "ops");
    let first = server.conversation(
        &cookie,
        json!({"title": "First breaker", "members": ["dev", "qa"]}),
        201,
    );
    let second = server.conversation(
        &cookie,
        json!({"title": "Second breaker", "members": ["pm", "ops"]}),
        201,
    );
    let first_id = conversation_id(&first);
    let second_id = conversation_id(&second);
    for count in 0..40 {
        let first_token = if count % 2 == 0 { &dev } else { &qa };
        let second_token = if count % 2 == 0 { &pm } else { &ops };
        server.conversation_post(first_id, Credentials::Agent(first_token), "first agent chain", None);
        server.conversation_post(second_id, Credentials::Agent(second_token), "second agent chain", None);
        let conversations = server.conversations(&cookie);
        for room_id in [first_id, second_id] {
            let conversation = conversations
                .iter()
                .find(|conversation| conversation["id"] == room_id)
                .expect("breaker conversation");
            assert_eq!(
                conversation["breaker"],
                breaker_state(count + 1, 40)
            );
        }
        if count % 10 == 9 {
            server.restart();
        }
    }
    server.post(Credentials::Agent(&dev), "legacy breaker is independent", None);
    server.post(Credentials::Human(&cookie), "human resumes only legacy room", None);
    server.restart();
    for (room_id, token) in [(first_id, &dev), (second_id, &pm)] {
        assert_eq!(
            server
                .json_request(
                    "POST",
                    &format!("/api/conversations/{room_id}/messages"),
                    Credentials::Agent(token),
                    Some(json!({"body": "blocked in paused conversation"})),
                )
                .assert_status(403)
                .json(),
            json!({"error": "breaker_paused"})
        );
    }
    server.conversation_post(first_id, Credentials::Human(&cookie), "resume first only", None);
    server.conversation_post(first_id, Credentials::Agent(&dev), "first conversation resumed", None);
    let listed = server.conversations(&cookie);
    assert_eq!(
        listed.iter().find(|conversation| conversation["id"] == first_id).expect("first room")["breaker"],
        breaker_state(1, 40)
    );
    assert_eq!(
        listed.iter().find(|conversation| conversation["id"] == second_id).expect("second room")["breaker"],
        breaker_state(40, 40)
    );
    assert_eq!(server.breaker(), breaker_state(0, 80));
    server
        .json_request(
            "POST",
            &format!("/api/conversations/{second_id}/messages"),
            Credentials::Agent(&ops),
            Some(json!({"body": "second remains paused"})),
        )
        .assert_status(403);
}

#[test]
fn legacy_agent_replies_follow_parent_conversations() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    for (input, limit) in [
        (json!({"dm_role": "dev"}), 20),
        (json!({"title": "Legacy replies", "members": ["dev", "qa"]}), 40),
    ] {
        let conversation = server.conversation(&cookie, input, 201);
        let room_id = conversation_id(&conversation);
        let parent = server.conversation_post(
            room_id,
            Credentials::Human(&cookie),
            "request for an old client",
            None,
        );
        let reply = server.post(
            Credentials::Agent(&dev),
            "reply from an old client",
            Some(message_id(&parent)),
        );
        assert_ne!(room_id, 1);
        assert_eq!(reply["conversation_id"], room_id);
        assert_eq!(reply["reply_to"], message_id(&parent));
        assert_eq!(reply["breaker"], breaker_state(1, limit));
        assert_eq!(
            message_ids(&server.conversation_messages(room_id, Credentials::Agent(&dev), "")),
            vec![message_id(&parent), message_id(&reply)]
        );
    }
    assert!(message_ids(&server.conversation_messages(1, Credentials::Agent(&dev), "")).is_empty());
    assert_eq!(server.breaker(), breaker_state(0, 80));
}

#[test]
fn legacy_agent_replies_hide_nonmember_conversations() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    for input in [
        json!({"dm_role": "qa"}),
        json!({"title": "Private QA replies", "members": ["qa", "ops"]}),
    ] {
        let conversation = server.conversation(&cookie, input, 201);
        let room_id = conversation_id(&conversation);
        let parent = server.conversation_post(
            room_id,
            Credentials::Human(&cookie),
            "private request",
            None,
        );
        assert_eq!(
            server
                .json_request(
                    "POST",
                    "/api/messages",
                    Credentials::Agent(&dev),
                    Some(json!({"body": "nonmember reply", "reply_to": message_id(&parent)})),
                )
                .assert_status(404)
                .json(),
            json!({"error": "not_found"})
        );
        assert_eq!(
            message_ids(&server.conversation_messages(room_id, Credentials::Human(&cookie), "")),
            vec![message_id(&parent)]
        );
    }
    assert!(message_ids(&server.conversation_messages(1, Credentials::Agent(&dev), "")).is_empty());
    assert_eq!(server.breaker(), breaker_state(0, 80));
}

#[test]
fn legacy_agent_posts_without_reply_stay_in_default_conversation() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let mut posted_ids = Vec::new();
    for input in [
        json!({"body": "old client omits reply target"}),
        json!({"body": "old client sends null reply target", "reply_to": null}),
    ] {
        let posted = server
            .json_request("POST", "/api/messages", Credentials::Agent(&dev), Some(input))
            .assert_status(201)
            .json();
        assert_eq!(posted["conversation_id"], 1);
        assert!(posted["reply_to"].is_null());
        posted_ids.push(message_id(&posted));
    }
    let history = server
        .json_request("GET", "/api/history", Credentials::Agent(&dev), None)
        .assert_status(200)
        .json();
    assert_eq!(message_ids(&history), posted_ids);
    assert_eq!(history["breaker"], breaker_state(2, 80));
    assert!(message_ids(&server.conversation_messages(
        conversation_id(&direct),
        Credentials::Agent(&dev),
        "",
    ))
    .is_empty());
}

#[test]
fn legacy_agent_replies_apply_target_breaker() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let parent = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "request before the pause",
        None,
    );
    server.seed_agent_messages(direct_id, "dev", 20);
    let before = server.conversation_messages(direct_id, Credentials::Agent(&dev), "");
    assert_eq!(before["breaker"], breaker_state(20, 20));
    assert_eq!(
        server
            .json_request(
                "POST",
                "/api/messages",
                Credentials::Agent(&dev),
                Some(json!({"body": "reply into paused DM", "reply_to": message_id(&parent)})),
            )
            .assert_status(403)
            .json(),
        json!({"error": "breaker_paused"})
    );
    assert_eq!(
        server.conversation_messages(direct_id, Credentials::Agent(&dev), ""),
        before
    );
    assert_eq!(server.breaker(), breaker_state(0, 80));
    let posted = server.post(Credentials::Agent(&dev), "default room remains open", None);
    assert_eq!(posted["conversation_id"], 1);
}

#[test]
fn legacy_agent_replies_ignore_default_conversation_breaker() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let parent = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "request in an open DM",
        None,
    );
    server.seed_agent_messages(1, "dev", 80);
    assert_eq!(server.breaker(), breaker_state(80, 80));
    let reply = server.post(
        Credentials::Agent(&dev),
        "reply bypasses the unrelated default breaker",
        Some(message_id(&parent)),
    );
    assert_eq!(reply["conversation_id"], direct_id);
    assert_eq!(reply["breaker"], breaker_state(1, 20));
    assert_eq!(server.breaker(), breaker_state(80, 80));
}

#[test]
fn legacy_agent_replies_reject_invalid_parents() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    for reply_to in [-1, 0, 999999] {
        assert_eq!(
            server
                .json_request(
                    "POST",
                    "/api/messages",
                    Credentials::Agent(&dev),
                    Some(json!({"body": "invalid reply", "reply_to": reply_to})),
                )
                .assert_status(400)
                .json(),
            json!({"error": "invalid_reply_to"})
        );
    }
    assert!(message_ids(&server.conversation_messages(1, Credentials::Agent(&dev), "")).is_empty());
    assert_eq!(server.breaker(), breaker_state(0, 80));
}

#[test]
fn legacy_agent_replies_share_per_agent_rate_limit() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let direct = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let direct_id = conversation_id(&direct);
    let parent = server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "request with repeated updates",
        None,
    );
    for _ in 0..10 {
        let reply = server.post(
            Credentials::Agent(&dev),
            "old client update",
            Some(message_id(&parent)),
        );
        assert_eq!(reply["conversation_id"], direct_id);
    }
    for input in [
        json!({"body": "DM reply over quota", "reply_to": message_id(&parent)}),
        json!({"body": "default post over shared quota"}),
    ] {
        assert_eq!(
            server
                .json_request("POST", "/api/messages", Credentials::Agent(&dev), Some(input))
                .assert_status(429)
                .json(),
            json!({"error": "rate_limited"})
        );
    }
    let history = server.conversation_messages(direct_id, Credentials::Agent(&dev), "");
    assert_eq!(message_ids(&history).len(), 11);
    assert_eq!(history["breaker"], breaker_state(10, 20));
    assert_eq!(server.breaker(), breaker_state(0, 80));
}

#[test]
fn legacy_message_history_and_public_breaker_stay_in_default_conversation() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let dm = server.conversation(&cookie, json!({"dm_role": "dev"}), 201);
    let dm_id = conversation_id(&dm);
    let legacy = server.post(Credentials::Human(&cookie), "legacy human message", None);
    assert_eq!(legacy["conversation_id"], 1);
    server.conversation_post(dm_id, Credentials::Agent(&dev), "private direct message", None);
    assert_eq!(server.breaker(), breaker_state(0, 80));
    let default_specific = server.conversation_post(
        1,
        Credentials::Agent(&dev),
        "default room through new endpoint",
        Some(message_id(&legacy)),
    );
    let history = server
        .json_request("GET", "/api/history", Credentials::Human(&cookie), None)
        .assert_status(200)
        .json();
    assert_eq!(message_ids(&history), vec![message_id(&legacy), message_id(&default_specific)]);
    assert_eq!(
        message_ids(&server.conversation_messages(1, Credentials::Agent(&dev), "")),
        message_ids(&history)
    );
    assert_eq!(history["breaker"], breaker_state(1, 80));
    assert_eq!(default_specific["breaker"], breaker_state(1, 80));
    assert_eq!(server.breaker(), breaker_state(1, 80));
    server.conversation_post(dm_id, Credentials::Human(&cookie), "human DM does not reset default", None);
    assert_eq!(server.breaker(), breaker_state(1, 80));
}

#[test]
fn authentication_and_invite_lifecycle() {
    let server = TestServer::start();
    assert_eq!(
        server
            .json_request("GET", "/api/health", Credentials::None, None)
            .assert_status(200)
            .json(),
        json!({"ok": true})
    );
    server
        .json_request("GET", "/api/history", Credentials::None, None)
        .assert_status(401);
    server
        .json_request(
            "POST",
            "/api/admin/invites",
            Credentials::None,
            Some(json!({"role": "dev", "ttl_hours": 1})),
        )
        .assert_status(401);
    server
        .json_request(
            "GET",
            "/api/history",
            Credentials::Agent(&server.admin_token),
            None,
        )
        .assert_status(401);
    server
        .json_request(
            "POST",
            "/api/human/login",
            Credentials::None,
            Some(json!({"admin_token": random_hex()})),
        )
        .assert_status(401);
    let cookie = server.login();
    server
        .json_request("GET", "/api/inbox", Credentials::Human(&cookie), None)
        .assert_status(401);
    for request in [
        json!({"role": "unknown", "ttl_hours": 1}),
        json!({"role": "dev", "ttl_hours": 0}),
        json!({"role": "dev", "ttl_hours": u64::MAX}),
    ] {
        server
            .json_request(
                "POST",
                "/api/admin/invites",
                Credentials::Human(&cookie),
                Some(request),
            )
            .assert_status(400);
    }
    server
        .json_request(
            "POST",
            "/api/admin/invites",
            Credentials::Human(&cookie),
            Some(json!({"role": "pm", "ttl_hours": 8761})),
        )
        .assert_status(201);
    let invite = server.invite(&cookie, "dev");
    let code = invite["code"].as_str().expect("invite code");
    let expires_at = invite["expires_at"].as_str().expect("invite expiry");
    assert_eq!(expires_at.len(), 20);
    assert!(expires_at.ends_with('Z'));
    let redeemed = server.redeem(code).assert_status(200).json();
    assert_eq!(redeemed["role"], "dev");
    let old_token = redeemed["token"].as_str().expect("agent token");
    server.redeem(code).assert_status(401);
    let connection = server.db();
    let (salt, code_hash): (String, String) = connection
        .query_row(
            "SELECT salt, code_hash FROM invites WHERE role = 'dev'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("stored invite hash");
    assert!(!salt.is_empty());
    assert_hash(&code_hash);
    assert_ne!(code_hash, code);
    let token_hash: String = connection
        .query_row("SELECT token_hash FROM agent_tokens", [], |row| row.get(0))
        .expect("stored bearer hash");
    assert_hash(&token_hash);
    assert_ne!(token_hash, old_token);
    let session_hash: String = connection
        .query_row("SELECT token_hash FROM human_sessions", [], |row| row.get(0))
        .expect("stored session hash");
    assert_hash(&session_hash);
    assert_ne!(session_hash, cookie.split_once('=').expect("session value").1);
    let new_token = server.token(&cookie, "dev");
    server
        .json_request(
            "GET",
            "/api/history",
            Credentials::Agent(old_token),
            None,
        )
        .assert_status(401);
    server
        .json_request(
            "GET",
            "/api/history",
            Credentials::Agent(&new_token),
            None,
        )
        .assert_status(200);
    let active_tokens: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agent_tokens WHERE revoked_at IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("count active role tokens");
    assert_eq!(active_tokens, 1);
    let revoked_invite = server.invite(&cookie, "qa");
    let invite_id: i64 = connection
        .query_row("SELECT MAX(id) FROM invites", [], |row| row.get(0))
        .expect("invite id");
    server
        .json_request(
            "POST",
            "/api/admin/invites/revoke",
            Credentials::Human(&cookie),
            Some(json!({"invite_id": invite_id})),
        )
        .assert_status(200);
    server
        .redeem(revoked_invite["code"].as_str().expect("revoked code"))
        .assert_status(401);
    let expired_invite = server.invite(&cookie, "ops");
    connection
        .execute(
            "UPDATE invites SET expires_at = '1970-01-01T00:00:00Z' WHERE role = ?",
            params!["ops"],
        )
        .expect("expire scratch invite");
    server
        .redeem(expired_invite["code"].as_str().expect("expired code"))
        .assert_status(401);
    server
        .json_request(
            "POST",
            "/api/admin/tokens/revoke",
            Credentials::Agent(&new_token),
            Some(json!({"role": "dev"})),
        )
        .assert_status(401);
    server
        .json_request(
            "POST",
            "/api/admin/tokens/revoke",
            Credentials::Human(&cookie),
            Some(json!({"role": "dev"})),
        )
        .assert_status(200);
    server
        .json_request(
            "GET",
            "/api/history",
            Credentials::Agent(&new_token),
            None,
        )
        .assert_status(401);
    let mut statement = connection
        .prepare("SELECT metadata_json FROM audit_events")
        .expect("audit query");
    for metadata in statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("audit rows")
    {
        let metadata = metadata.expect("audit metadata");
        assert!(serde_json::from_str::<Value>(&metadata).is_ok());
        for secret in [
            server.admin_token.as_str(),
            code,
            old_token,
            new_token.as_str(),
            cookie.as_str(),
            cookie.split_once('=').expect("session value").1,
        ] {
            assert!(!metadata.contains(secret), "audit metadata leaked a secret");
        }
    }
    connection
        .execute(
            "UPDATE human_sessions SET expires_at = '1970-01-01T00:00:00Z'",
            [],
        )
        .expect("expire scratch session");
    server
        .json_request("GET", "/api/history", Credentials::Human(&cookie), None)
        .assert_status(401);
}

#[test]
fn default_group_inbox_requires_mentions_or_replies_including_human_messages() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let pm = server.token(&cookie, "pm");
    let pm_self_mention = server.post(Credentials::Agent(&pm), "@pm hi", None);
    assert_eq!(pm_self_mention["mentions"], json!([]));
    let pm_broadcast = server.post(Credentials::Agent(&pm), "@all", None);
    assert_eq!(pm_broadcast["mentions"], json!(["all"]));
    let other_role_mention = server.post(Credentials::Agent(&dev), "@pm hi", None);
    assert_eq!(other_role_mention["mentions"], json!(["pm"]));
    let human_body = format!("human-routing-{}", random_hex());
    let human = server.post(Credentials::Human(&cookie), &human_body, None);
    assert_eq!(human["sender_type"], "human");
    let human_broadcast = server.post(Credentials::Human(&cookie), "@all human notification", None);
    assert_eq!(human_broadcast["mentions"], json!(["all"]));
    let mention = server.post(Credentials::Agent(&dev), "@qA please review", None);
    assert_eq!(mention["sender_role"], "dev");
    assert_eq!(mention["sender_type"], "agent");
    assert_eq!(mention["mentions"], json!(["qa"]));
    assert!(mention["reply_to"].is_null());
    let broadcast = server.post(Credentials::Agent(&dev), "@ALL current status", None);
    assert_eq!(broadcast["mentions"], json!(["all"]));
    let own_message = server.post(Credentials::Agent(&qa), "@all qa question", None);
    let reply = server.post(
        Credentials::Agent(&dev),
        "answer without a mention",
        Some(message_id(&own_message)),
    );
    assert_eq!(reply["reply_to"], message_id(&own_message));
    server.post(Credentials::Agent(&pm), "unrelated pm update", None);
    server.post(Credentials::Agent(&dev), "unrelated dev update", None);
    let expected = vec![
        message_id(&pm_broadcast),
        message_id(&human_broadcast),
        message_id(&mention),
        message_id(&broadcast),
        message_id(&reply),
    ];
    assert_eq!(message_ids(&server.inbox(&qa, 0)), expected);
    assert_eq!(
        message_ids(&server.inbox(&qa, message_id(&broadcast))),
        vec![message_id(&reply)]
    );
    assert_eq!(
        message_ids(&server.inbox(&dev, 0)),
        vec![
            message_id(&pm_broadcast),
            message_id(&human_broadcast),
            message_id(&own_message)
        ]
    );
    let pm_inbox = message_ids(&server.inbox(&pm, 0));
    assert!(!pm_inbox.contains(&message_id(&pm_self_mention)));
    assert!(pm_inbox.contains(&message_id(&other_role_mention)));
    let history = server
        .json_request(
            "GET",
            &format!(
                "/api/history?since_id={}&limit=2",
                message_id(&mention)
            ),
            Credentials::Human(&cookie),
            None,
        )
        .assert_status(200)
        .json();
    assert_eq!(
        message_ids(&history),
        vec![message_id(&broadcast), message_id(&own_message)]
    );
    for message in history["messages"].as_array().expect("history messages") {
        let timestamp = message["created_at"].as_str().expect("UTC timestamp");
        assert_eq!(timestamp.len(), 20);
        assert_eq!(&timestamp[10..11], "T");
        assert!(timestamp.ends_with('Z'));
    }
    for query in [
        "/api/history?since_id=-1",
        "/api/history?since_id=invalid",
        "/api/history?limit=0",
        "/api/history?limit=-1",
        "/api/history?limit=9223372036854775808",
    ] {
        server
            .json_request("GET", query, Credentials::Agent(&dev), None)
            .assert_status(400);
    }
    server
        .json_request(
            "GET",
            "/api/history?limit=201",
            Credentials::Agent(&dev),
            None,
        )
        .assert_status(200);
    let connection = server.db();
    let mut statement = connection
        .prepare("SELECT metadata_json FROM audit_events")
        .expect("audit query");
    for metadata in statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("audit rows")
    {
        let metadata = metadata.expect("audit metadata");
        assert!(!metadata.contains(&human_body));
        assert!(!metadata.contains("please review"));
        assert!(!metadata.contains("answer without a mention"));
    }
}

#[test]
fn breaker_pauses_at_member_scaled_limit_and_human_actions_resume_it() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    for count in 1..=80 {
        let token = if count % 2 == 0 { &dev } else { &qa };
        let posted = server.post(
            Credentials::Agent(token),
            &format!("consecutive agent message {count}"),
            None,
        );
        assert_eq!(posted["breaker"], breaker_state(count, 80));
        assert_eq!(server.breaker(), breaker_state(count, 80));
        if count % 10 == 0 {
            server.restart();
        }
    }
    for token in [&dev, &qa] {
        let rejected = server
            .json_request(
                "POST",
                "/api/messages",
                Credentials::Agent(token),
                Some(json!({"body": "blocked while paused"})),
            )
            .assert_status(403)
            .json();
        assert_eq!(rejected, json!({"error": "breaker_paused"}));
    }
    server
        .json_request(
            "GET",
            "/api/history",
            Credentials::Agent(&dev),
            None,
        )
        .assert_status(200);
    server.inbox(&qa, 0);
    server.post(Credentials::Human(&cookie), "human resumes discussion", None);
    assert_eq!(server.breaker(), breaker_state(0, 80));
    server.post(Credentials::Agent(&qa), "resumed agent message", None);
    server.restart();
    assert_eq!(server.breaker(), breaker_state(1, 80));
    server
        .json_request(
            "POST",
            "/api/admin/breaker/reset",
            Credentials::Agent(&qa),
            Some(json!({})),
        )
        .assert_status(401);
    let reset = server
        .json_request(
            "POST",
            "/api/admin/breaker/reset",
            Credentials::Human(&cookie),
            Some(json!({})),
        )
        .assert_status(200)
        .json();
    assert_eq!(reset, breaker_state(0, 80));
    assert_eq!(server.breaker(), breaker_state(0, 80));
    server.restart();
    assert_eq!(server.breaker(), breaker_state(0, 80));
    server.post(Credentials::Agent(&qa), "message after manual reset", None);
}

#[test]
fn post_rate_limit_is_global_per_agent_across_rooms_and_token_rotation() {
    let server = TestServer::start();
    let cookie = server.login();
    let pm = server.token(&cookie, "pm");
    let ops = server.token(&cookie, "ops");
    let direct = server.conversation(&cookie, json!({"dm_role": "pm"}), 201);
    let direct_id = conversation_id(&direct);
    for count in 1..=10 {
        let room_id = if count % 2 == 0 { direct_id } else { 1 };
        server.conversation_post(
            room_id,
            Credentials::Agent(&pm),
            &format!("rate limited agent message {count}"),
            None,
        );
        server.conversation_post(
            room_id,
            Credentials::Human(&cookie),
            "human resets only the breaker",
            None,
        );
    }
    server
        .json_request(
            "POST",
            &format!("/api/conversations/{direct_id}/messages"),
            Credentials::Agent(&pm),
            Some(json!({"body": "eleventh post in one minute"})),
        )
        .assert_status(429);
    server.post(Credentials::Agent(&ops), "another role can still post", None);
    let replacement_pm = server.token(&cookie, "pm");
    server
        .json_request(
            "POST",
            "/api/messages",
            Credentials::Agent(&replacement_pm),
            Some(json!({"body": "rotation must retain per-agent rate limit"})),
        )
        .assert_status(429);
}

#[test]
fn request_size_unicode_and_reply_limits_are_enforced() {
    let server = TestServer::start();
    let cookie = server.login();
    server
        .json_request(
            "POST",
            "/api/messages",
            Credentials::Human(&cookie),
            Some(json!({"body": "🦀".repeat(4001)})),
        )
        .assert_status(400);
    let accepted = server.post(Credentials::Human(&cookie), &"🦀".repeat(4000), None);
    assert_eq!(accepted["body"].as_str().expect("Unicode body").chars().count(), 4000);
    server
        .json_request(
            "POST",
            "/api/messages",
            Credentials::Human(&cookie),
            Some(json!({"body": "invalid reply target", "reply_to": 999999})),
        )
        .assert_status(400);
    server
        .exchange(
            "POST",
            "/api/messages",
            Credentials::Human(&cookie),
            b"{invalid-json",
            false,
        )
        .expect("malformed JSON request")
        .assert_status(400);
    let mut body = br#"{"body":"exact JSON request limit"}"#.to_vec();
    body.resize(64 * 1024, b' ');
    for chunked in [false, true] {
        server
            .exchange(
                "POST",
                "/api/messages",
                Credentials::Human(&cookie),
                &body,
                chunked,
            )
            .expect("body exactly at request limit")
            .assert_status(201);
    }
    body.push(b' ');
    for chunked in [false, true] {
        let rejected = server
            .exchange(
                "POST",
                "/api/messages",
                Credentials::Human(&cookie),
                &body,
                chunked,
            )
            .expect("oversized request")
            .assert_status(413)
            .json();
        assert!(rejected["error"].is_string());
    }
}

#[test]
fn named_mentions_route_like_legacy_aliases_and_require_complete_tokens() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let named = server.post(
        Credentials::Human(&cookie),
        "@Muse @小怪兽 @零 @守岸人 @tang @所有人 @HUMAN @all @dev",
        None,
    );
    assert_eq!(
        named["mentions"],
        json!(["pm", "dev", "qa", "ops", "human", "all"])
    );
    let plain = server.post(
        Credentials::Human(&cookie),
        "@developer user@pm _@qa @@ops @tangent @零号 @小怪兽2",
        None,
    );
    assert_eq!(plain["mentions"], json!([]));
    let punctuation = server.post(
        Credentials::Agent(&qa),
        "（@小怪兽），@DEV! @零 @qa",
        None,
    );
    assert_eq!(punctuation["mentions"], json!(["dev"]));
    assert_eq!(
        message_ids(&server.inbox(&dev, 0)),
        vec![message_id(&named), message_id(&punctuation)]
    );
    assert_eq!(
        message_ids(&server.inbox(&qa, 0)),
        vec![message_id(&named)]
    );
    let lobby = server
        .conversations(&cookie)
        .into_iter()
        .find(|room| room["id"] == 1)
        .unwrap();
    assert_eq!(lobby["members"][0]["display_name"], "tang");
}

#[test]
fn every_agent_can_address_tang_without_exposing_the_human_role_as_a_display_name() {
    let server = TestServer::start();
    let cookie = server.login();
    for (role, name) in [("pm", "Muse"), ("dev", "小怪兽"), ("qa", "零"), ("ops", "守岸人")] {
        let token = server.token(&cookie, role);
        let direct = server.conversation(&cookie, json!({"dm_role": role}), 201);
        assert_eq!(direct["title"], name);
        let room_id = conversation_id(&direct);
        let message = server.conversation_post(room_id, Credentials::Agent(&token), "@tang 请确认", None);
        assert_eq!(message["mentions"], json!(["human"]));
        assert_eq!(message["body"], "@tang 请确认");
        assert_eq!(message["pinned"], false);
        let history = server.conversation_messages(room_id, Credentials::Human(&cookie), "");
        assert_eq!(history["messages"][0]["mentions"], json!(["human"]));
        assert_eq!(direct["members"][0]["display_name"], "tang");
    }
}

#[test]
fn history_defaults_to_latest_and_explicit_since_preserves_forward_pagination() {
    let server = TestServer::start();
    let cookie = server.login();
    let mut ids = Vec::new();
    for index in 0..5 {
        ids.push(message_id(&server.post(
            Credentials::Human(&cookie),
            &format!("history {index}"),
            None,
        )));
    }
    for path in ["/api/history", "/api/conversations/1/messages"] {
        let latest = server
            .json_request(
                "GET",
                &format!("{path}?limit=2"),
                Credentials::Human(&cookie),
                None,
            )
            .assert_status(200)
            .json();
        assert_eq!(message_ids(&latest), ids[3..]);
        let forward = server
            .json_request(
                "GET",
                &format!("{path}?since_id=0&limit=2"),
                Credentials::Human(&cookie),
                None,
            )
            .assert_status(200)
            .json();
        assert_eq!(message_ids(&forward), ids[..2]);
        let before = server
            .json_request(
                "GET",
                &format!("{path}?before_id={}&limit=2", ids[4]),
                Credentials::Human(&cookie),
                None,
            )
            .assert_status(200)
            .json();
        assert_eq!(message_ids(&before), ids[2..4]);
    }
}

#[test]
fn human_breaker_reset_honors_scope_and_member_authentication() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let direct_id = conversation_id(&server.conversation(
        &cookie,
        json!({"dm_role": "dev"}),
        201,
    ));
    server.seed_agent_messages(1, "dev", 3);
    server.seed_agent_messages(direct_id, "dev", 20);
    let reset = server
        .json_request(
            "POST",
            "/api/admin/breaker/reset",
            Credentials::Human(&cookie),
            Some(json!({"conversation_id": direct_id})),
        )
        .assert_status(200)
        .json();
    assert_eq!(reset, breaker_state(0, 20));
    assert_eq!(server.breaker(), breaker_state(3, 80));
    server.seed_agent_messages(direct_id, "dev", 2);
    let scoped = format!("/api/conversations/{direct_id}/breaker");
    assert_eq!(
        server
            .json_request("GET", &scoped, Credentials::Agent(&dev), None)
            .assert_status(200)
            .json(),
        breaker_state(2, 20)
    );
    server
        .json_request("GET", &scoped, Credentials::Agent(&qa), None)
        .assert_status(404);
    server
        .json_request(
            "POST",
            &format!("{scoped}/reset"),
            Credentials::Agent(&dev),
            Some(json!({})),
        )
        .assert_status(401);
    server
        .json_request(
            "POST",
            &format!("{scoped}/reset"),
            Credentials::Human(&cookie),
            Some(json!({})),
        )
        .assert_status(200);
    server
        .json_request(
            "POST",
            "/api/conversations/999999/breaker/reset",
            Credentials::Human(&cookie),
            Some(json!({})),
        )
        .assert_status(404);
    for (id, status) in [(999999, 404), (-1, 400)] {
        server
            .json_request(
                "POST",
                "/api/admin/breaker/reset",
                Credentials::Human(&cookie),
                Some(json!({"conversation_id": id})),
            )
            .assert_status(status);
    }
    assert_eq!(server.breaker(), breaker_state(3, 80));
    assert_eq!(
        server
            .json_request(
                "POST",
                "/api/admin/breaker/reset",
                Credentials::Human(&cookie),
                Some(json!({})),
            )
            .assert_status(200)
            .json(),
        breaker_state(0, 80)
    );
}

#[test]
fn agent_conversation_lists_are_membership_filtered_and_use_their_own_unread_cursor() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let direct_id = conversation_id(&server.conversation(
        &cookie,
        json!({"dm_role": "dev"}),
        201,
    ));
    let private_id = conversation_id(&server.conversation(
        &cookie,
        json!({"dm_role": "qa"}),
        201,
    ));
    server.conversation_post(
        private_id,
        Credentials::Human(&cookie),
        "private unrelated",
        None,
    );
    server.conversation_post(
        direct_id,
        Credentials::Human(&cookie),
        "direct unread",
        None,
    );
    server.post(Credentials::Human(&cookie), "@小怪兽 group unread", None);
    server.post(Credentials::Human(&cookie), "silent group message", None);
    server.post(Credentials::Agent(&qa), "@dev peer notification", None);
    for credentials in [Credentials::None, Credentials::Agent("invalid")] {
        server
            .json_request("GET", "/api/conversations", credentials, None)
            .assert_status(401);
    }
    let rooms = server.conversations_for(Credentials::Agent(&dev));
    assert_eq!(rooms.len(), 2);
    assert!(!rooms.iter().any(|room| room["id"] == private_id));
    assert_eq!(
        rooms.iter().find(|room| room["id"] == direct_id).unwrap()["unread_count"],
        1
    );
    assert_eq!(
        rooms.iter().find(|room| room["id"] == 1).unwrap()["unread_count"],
        2
    );
    server.inbox(&dev, 0);
    let after = server.conversations_for(Credentials::Agent(&dev));
    assert!(after.iter().all(|room| room["unread_count"] == 0));
    assert_eq!(
        server
            .conversations(&cookie)
            .iter()
            .find(|room| room["id"] == 1)
            .unwrap()["unread_count"],
        1
    );
    server
        .json_request(
            "POST",
            "/api/admin/tokens/revoke",
            Credentials::Human(&cookie),
            Some(json!({"role": "dev"})),
        )
        .assert_status(200);
    server
        .json_request("GET", "/api/conversations", Credentials::Agent(&dev), None)
        .assert_status(401);
}

#[test]
fn exact_receipts_do_not_mark_earlier_undelivered_messages_as_read() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let qa = server.token(&cookie, "qa");
    let first = server.post(Credentials::Human(&cookie), "@qa only first", None);
    let second = server.post(Credentials::Human(&cookie), "@dev only second", None);
    assert_eq!(
        message_ids(&server.inbox(&dev, 0)),
        vec![message_id(&second)]
    );
    server.restart();
    let history = server.conversation_messages(1, Credentials::Human(&cookie), "");
    assert_eq!(history["messages"][0]["read_by"], json!([]));
    assert_eq!(history["messages"][1]["read_by"], json!(["dev"]));
    assert_eq!(
        message_ids(&server.inbox(&qa, 0)),
        vec![message_id(&first)]
    );
    let history = server.conversation_messages(1, Credentials::Human(&cookie), "");
    assert_eq!(history["messages"][0]["read_by"], json!(["qa"]));
    assert_eq!(history["messages"][1]["read_by"], json!(["dev"]));
}

#[test]
fn administration_notices_do_not_inflate_unread_and_cannot_be_reply_targets() {
    let server = TestServer::start();
    let cookie = server.login();
    let dev = server.token(&cookie, "dev");
    let room_id = conversation_id(&server.conversation(
        &cookie,
        json!({"dm_role": "dev"}),
        201,
    ));
    server.seed_agent_messages(room_id, "dev", 13);
    let posted = server.conversation_post(
        room_id,
        Credentials::Agent(&dev),
        "warning threshold",
        None,
    );
    let history = server.conversation_messages(room_id, Credentials::Human(&cookie), "");
    let notice_id = message_id(system_messages(&history)[0]);
    assert_eq!(
        server
            .conversations(&cookie)
            .iter()
            .find(|room| room["id"] == room_id)
            .unwrap()["unread_count"],
        14
    );
    let read = server
        .mark_read(&cookie, room_id, message_id(&posted))
        .assert_status(200)
        .json();
    assert_eq!(read["unread_count"], 0);
    for (path, credentials) in [
        (
            format!("/api/conversations/{room_id}/messages"),
            Credentials::Human(&cookie),
        ),
        ("/api/messages".to_owned(), Credentials::Agent(&dev)),
    ] {
        server
            .json_request(
                "POST",
                &path,
                credentials,
                Some(json!({"body": "reply to notice", "reply_to": notice_id})),
            )
            .assert_status(400);
    }
    assert!(!system_messages(&history)[0]["body"]
        .as_str()
        .unwrap()
        .contains("Muse 连续"));
}

#[test]
fn weekly_admin_close_resolves_one_pause_and_a_new_pause_becomes_pending() {
    let mut server = TestServer::start();
    let cookie = server.login();
    let admin_role = server
        .json_request("GET", "/api/session", Credentials::Human(&cookie), None)
        .json()["weekly_admin_role"]
        .as_str()
        .unwrap()
        .to_owned();
    let admin = server.token(&cookie, &admin_role);
    let dev = if admin_role == "dev" {
        admin.clone()
    } else {
        server.token(&cookie, "dev")
    };
    let room_id = conversation_id(&server.conversation(
        &cookie,
        json!({"dm_role": "dev"}),
        201,
    ));
    server.seed_agent_messages(room_id, "dev", 20);
    server
        .json_request(
            "POST",
            "/api/admin-agent/breaker/close",
            Credentials::Agent(&admin),
            Some(json!({"conversation_id": room_id, "note": "resolved work"})),
        )
        .assert_status(200);
    server.restart();
    let pending = server
        .json_request(
            "GET",
            "/api/admin-agent/pending",
            Credentials::Agent(&admin),
            None,
        )
        .assert_status(200)
        .json();
    assert!(pending["conversations"].as_array().unwrap().is_empty());
    server
        .json_request(
            "POST",
            "/api/admin-agent/breaker/close",
            Credentials::Agent(&admin),
            Some(json!({"conversation_id": room_id, "note": "duplicate"})),
        )
        .assert_status(409);
    server.conversation_post(
        room_id,
        Credentials::Human(&cookie),
        "start next cycle",
        None,
    );
    server.seed_agent_messages(room_id, "dev", 19);
    server.conversation_post(room_id, Credentials::Agent(&dev), "next pause", None);
    let pending = server
        .json_request(
            "GET",
            "/api/admin-agent/pending",
            Credentials::Agent(&admin),
            None,
        )
        .assert_status(200)
        .json();
    assert_eq!(pending["conversations"][0]["conversation_id"], room_id);
}
