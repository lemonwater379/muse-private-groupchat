use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::avatars::{self, MAX_AVATAR_BYTES};
use crate::db::{audit, ROLES};
use crate::messages::{from_row, parse_mentions, Message, MessageStream};
use crate::util::{constant_time_eq, iso8601, iso_week_number, random_hex, sha256_hex, unix_now};

const MAX_JSON_BYTES: usize = 64 * 1024;
const SESSION_SECONDS: u64 = 24 * 60 * 60;
const POST_WINDOW: Duration = Duration::from_secs(60);
const SESSION_COOKIE: &str = "groupchat_session";
const MESSAGE_PINNED: &str = "EXISTS(SELECT 1 FROM pinned_messages AS pin
    WHERE pin.conversation_id = message.conversation_id AND pin.message_id = message.id)";
const MESSAGE_READ_BY: &str = "(SELECT json_group_array(reader.role) FROM (
    SELECT member.role FROM conversation_members AS member
    LEFT JOIN conversation_reads AS cursor
      ON member.conversation_id = cursor.conversation_id
        AND member.member_type = cursor.member_type AND member.role = cursor.role
    WHERE member.conversation_id = message.conversation_id
      AND ((message.sender_type = 'human' AND member.member_type = 'agent'
          AND EXISTS(SELECT 1 FROM agent_message_reads AS receipt
              WHERE receipt.message_id = message.id AND receipt.role = member.role))
        OR (message.sender_type = 'agent' AND member.member_type = 'human'
            AND cursor.last_read_id >= message.id))
    ORDER BY member.role
) AS reader)";
const INBOX_MATCH: &str = "NOT (message.sender_type = 'agent' AND message.sender_role = ?2)
    AND (
        (EXISTS (SELECT 1 FROM conversation_members AS member
             WHERE member.conversation_id = conversation.id
               AND member.member_type = 'agent' AND member.role = ?2)
         AND ((message.sender_type = 'agent' AND message.sender_role = 'system')
              OR (conversation.type = 'dm' AND message.sender_type = 'human')
              OR (conversation.type = 'group' AND (
                  instr(message.mentions_json, ?3) > 0
                  OR instr(message.mentions_json, '\"all\"') > 0
                  OR EXISTS (SELECT 1 FROM messages AS parent
                      WHERE parent.id = message.reply_to
                        AND parent.conversation_id = message.conversation_id
                        AND parent.sender_type = 'agent' AND parent.sender_role = ?2)))))
        OR (message.sender_type = 'agent' AND message.sender_role = 'system'
            AND instr(message.mentions_json, ?3) > 0)
    )";

pub(crate) trait ApiRequest {
    fn method(&self) -> &Method;
    fn url(&self) -> &str;
    fn headers(&self) -> &[Header];
    fn body_length(&self) -> Option<usize>;
    fn as_reader(&mut self) -> &mut dyn Read;
}

impl ApiRequest for Request {
    fn method(&self) -> &Method {
        Request::method(self)
    }

    fn url(&self) -> &str {
        Request::url(self)
    }

    fn headers(&self) -> &[Header] {
        Request::headers(self)
    }

    fn body_length(&self) -> Option<usize> {
        Request::body_length(self)
    }

    fn as_reader(&mut self) -> &mut dyn Read {
        Request::as_reader(self)
    }
}

type ApiResult<T> = Result<T, ApiError>;

struct ApiError {
    status: u16,
    code: &'static str,
}

impl ApiError {
    fn new(status: u16, code: &'static str) -> Self {
        Self { status, code }
    }

    fn unauthorized() -> Self {
        Self::new(401, "unauthorized")
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(_: rusqlite::Error) -> Self {
        Self::new(500, "internal_error")
    }
}

impl From<std::io::Error> for ApiError {
    fn from(_: std::io::Error) -> Self {
        Self::new(500, "internal_error")
    }
}

enum Actor {
    Human,
    Agent { id: i64, role: String },
}

impl Actor {
    fn role(&self) -> &str {
        match self {
            Self::Human => "human",
            Self::Agent { role, .. } => role,
        }
    }

    fn sender_type(&self) -> &str {
        match self {
            Self::Human => "human",
            Self::Agent { .. } => "agent",
        }
    }

    fn audit_actor(&self) -> String {
        match self {
            Self::Human => "human".to_owned(),
            Self::Agent { role, .. } => format!("agent:{role}"),
        }
    }
}

enum Reply {
    Json {
        status: u16,
        value: Value,
        cookie: Option<String>,
    },
    Html,
    Avatar {
        status: u16,
        mime_type: String,
        data: Vec<u8>,
        content_length: usize,
        etag: String,
    },
    Messages {
        conversation_id: Option<i64>,
        since_id: i64,
        before_id: Option<i64>,
        limit: i64,
        latest: bool,
        inbox_role: Option<String>,
    },
}

impl Reply {
    fn json(status: u16, value: Value) -> Self {
        Self::Json {
            status,
            value,
            cookie: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginInput {
    admin_token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedeemInput {
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteInput {
    role: String,
    ttl_hours: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeInviteInput {
    invite_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleInput {
    role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageInput {
    body: String,
    reply_to: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ConversationInput {
    Dm(DmInput),
    Group(GroupInput),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DmInput {
    dm_role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupInput {
    title: String,
    members: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    last_read_id: i64,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetBreakerInput {
    conversation_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdminAgentActionInput {
    conversation_id: i64,
    note: String,
}

struct MessageQuery {
    since_id: i64,
    before_id: Option<i64>,
    limit: i64,
    latest: bool,
}

#[derive(Serialize)]
struct Breaker {
    paused: bool,
    consecutive_agent_messages: i64,
    limit: i64,
    warning_at: i64,
    warning: bool,
}

impl Breaker {
    fn new(consecutive_agent_messages: i64, limit: i64) -> Self {
        let paused = consecutive_agent_messages >= limit;
        let warning_at = (limit * 2 + 2) / 3;
        Self {
            paused,
            consecutive_agent_messages,
            limit,
            warning_at,
            warning: consecutive_agent_messages >= warning_at && !paused,
        }
    }
}

pub(crate) struct App {
    connection: Connection,
    admin_hash: String,
    posts: HashMap<i64, VecDeque<Instant>>,
    avatar_mutations: HashMap<String, VecDeque<Instant>>,
}

impl App {
    pub(crate) fn new(connection: Connection, admin_hash: String) -> Self {
        Self {
            connection,
            admin_hash,
            posts: HashMap::with_capacity(4),
            avatar_mutations: HashMap::with_capacity(5),
        }
    }

    pub(crate) fn serve(mut self, server: Server) {
        for request in server.incoming_requests() {
            self.dispatch(request, |request, response| {
                let _ = request.respond(response);
            });
        }
    }

    pub(crate) fn dispatch<Send>(&mut self, request: Request, send: Send)
    where
        Send: for<'body> FnOnce(Request, Response<Box<dyn Read + 'body>>),
    {
        self.dispatch_request(request, send);
    }

    pub(crate) fn dispatch_request<Incoming, Send>(&mut self, mut request: Incoming, send: Send)
    where
        Incoming: ApiRequest,
        Send: for<'body> FnOnce(Incoming, Response<Box<dyn Read + 'body>>),
    {
        let reply = match self.handle(&mut request) {
            Ok(reply) => reply,
            Err(error) => {
                if error.status == 500 {
                    eprintln!("could not process group chat request");
                }
                Reply::json(error.status, json!({"error": error.code}))
            }
        };
        self.respond(reply, |response| send(request, response));
    }

    fn handle(&mut self, request: &mut impl ApiRequest) -> ApiResult<Reply> {
        let url = request.url().to_owned();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        let body_limit = if request.method() == &Method::Post
            && matches!(path, "/api/agent/avatar" | "/api/human/avatar")
        {
            MAX_AVATAR_BYTES
        } else {
            MAX_JSON_BYTES
        };
        if request
            .body_length()
            .is_some_and(|length| length > body_limit)
        {
            return Err(ApiError::new(413, "body_too_large"));
        }
        match (request.method(), path) {
            (&Method::Get, "/") => Ok(Reply::Html),
            (&Method::Get, "/api/health") => Ok(Reply::json(200, json!({"ok": true}))),
            (&Method::Post, "/api/human/login") => {
                let input = read_json(request)?;
                self.login(input)
            }
            (&Method::Post, "/api/redeem") => {
                let input = read_json(request)?;
                self.redeem(input)
            }
            (&Method::Get, "/api/session") => {
                self.authenticate_human(request)?;
                Ok(Reply::json(200, self.session_payload()?))
            }
            (&Method::Get, "/api/agents") => {
                self.authenticate_human(request)?;
                self.list_agents()
            }
            (&Method::Post, "/api/agent/avatar") => {
                let actor = self.authenticate_agent(request)?;
                self.upload_avatar(request, actor)
            }
            (&Method::Post, "/api/human/avatar") => {
                let actor = self.authenticate_human(request)?;
                self.upload_avatar(request, actor)
            }
            (&Method::Delete, "/api/agent/avatar") => {
                let actor = self.authenticate_agent(request)?;
                self.delete_avatar(actor)
            }
            (&Method::Delete, "/api/human/avatar") => {
                let actor = self.authenticate_human(request)?;
                self.delete_avatar(actor)
            }
            (&Method::Get, path) if path.starts_with("/api/avatars/") => {
                self.authenticate(request)?;
                let role = path.strip_prefix("/api/avatars/").unwrap_or("");
                if role != "human" && !ROLES.contains(&role) {
                    return Err(ApiError::new(404, "not_found"));
                }
                self.get_avatar(request, role)
            }
            (&Method::Get, "/api/conversations") => {
                let actor = self.authenticate(request)?;
                self.list_conversations(actor)
            }
            (&Method::Post, "/api/conversations") => {
                self.authenticate_human(request)?;
                let input = read_json(request)?;
                self.create_conversation(input)
            }
            (&Method::Get, "/api/inbox") => {
                let actor = self.authenticate_agent(request)?;
                let (since_id, _) = parse_query(query, false)?;
                self.connection.execute(
                    "UPDATE agents SET last_seen = ?1 WHERE role = ?2",
                    params![unix_now(), actor.role()],
                )?;
                Ok(Reply::Messages {
                    conversation_id: None,
                    since_id,
                    before_id: None,
                    limit: -1,
                    latest: false,
                    inbox_role: Some(actor.role().to_owned()),
                })
            }
            (&Method::Get, "/api/admin-agent/pending") => {
                let actor = self.authenticate_agent(request)?;
                self.require_weekly_admin(&actor)?;
                self.pending_admin_conversations()
            }
            (&Method::Get, "/api/history") => {
                let actor = self.authenticate(request)?;
                self.require_member(1, &actor)?;
                let query = parse_message_query(query, true, true)?;
                Ok(Reply::Messages {
                    conversation_id: Some(1),
                    since_id: query.since_id,
                    before_id: query.before_id,
                    limit: query.limit,
                    latest: query.latest,
                    inbox_role: None,
                })
            }
            (&Method::Post, "/api/messages") => {
                let actor = self.authenticate(request)?;
                if matches!(actor, Actor::Human) {
                    self.require_member(1, &actor)?;
                    let input = read_json(request)?;
                    return self.post_message(1, actor, input);
                }
                let input: MessageInput = read_json(request)?;
                let conversation_id = match input.reply_to {
                    Some(reply_to) => self
                        .connection
                        .query_row(
                            "SELECT conversation_id FROM messages WHERE id = ?1",
                            [reply_to],
                            |row| row.get(0),
                        )
                        .optional()?
                        .ok_or_else(|| ApiError::new(400, "invalid_reply_to"))?,
                    None => 1,
                };
                self.require_member(conversation_id, &actor)?;
                self.post_message(conversation_id, actor, input)
            }
            (&Method::Get, "/api/admin/invites") => {
                self.authenticate_human(request)?;
                self.list_invites()
            }
            (&Method::Post, "/api/admin/invites") => {
                self.authenticate_human(request)?;
                let input = read_json(request)?;
                self.create_invite(input)
            }
            (&Method::Post, "/api/admin/invites/revoke") => {
                self.authenticate_human(request)?;
                let input = read_json(request)?;
                self.revoke_invite(input)
            }
            (&Method::Post, "/api/admin/tokens/revoke") => {
                self.authenticate_human(request)?;
                let input = read_json(request)?;
                self.revoke_token(input)
            }
            (&Method::Post, "/api/admin/breaker/reset") => {
                let actor = self.authenticate_human(request)?;
                let input: ResetBreakerInput = if request.body_length() == Some(0) {
                    ResetBreakerInput::default()
                } else {
                    read_json(request)?
                };
                let conversation_id = input.conversation_id.unwrap_or(1);
                if conversation_id <= 0 {
                    return Err(ApiError::new(400, "invalid_conversation_id"));
                }
                self.require_member(conversation_id, &actor)?;
                self.reset_breaker(conversation_id)
            }
            (&Method::Post, "/api/admin-agent/breaker/reset") => {
                let actor = self.authenticate_agent(request)?;
                self.require_weekly_admin(&actor)?;
                let input = read_json(request)?;
                self.admin_agent_breaker_action(input, actor, "reset")
            }
            (&Method::Post, "/api/admin-agent/breaker/close") => {
                let actor = self.authenticate_agent(request)?;
                self.require_weekly_admin(&actor)?;
                let input = read_json(request)?;
                self.admin_agent_breaker_action(input, actor, "close")
            }
            (&Method::Get, "/api/breaker") => {
                Ok(Reply::json(200, json!(read_breaker(&self.connection, 1)?)))
            }
            _ => self.handle_conversation(request, path, query),
        }
    }

    fn consume_avatar_budget(&mut self, role: &str) -> ApiResult<()> {
        let now = Instant::now();
        let recent = self.avatar_mutations.entry(role.to_owned()).or_default();
        while recent.front().is_some_and(|instant| now.duration_since(*instant) >= POST_WINDOW) {
            recent.pop_front();
        }
        if recent.len() >= 5 {
            return Err(ApiError::new(429, "rate_limited"));
        }
        recent.push_back(now);
        Ok(())
    }

    fn upload_avatar(&mut self, request: &mut impl ApiRequest, actor: Actor) -> ApiResult<Reply> {
        self.consume_avatar_budget(actor.role())?;
        let mut bytes = Vec::new();
        request.as_reader().take((MAX_AVATAR_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| ApiError::new(400, "invalid_body"))?;
        if bytes.len() > MAX_AVATAR_BYTES {
            return Err(ApiError::new(413, "body_too_large"));
        }
        let mime_type = avatars::validated_mime(header(request, "Content-Type"), &bytes)
            .ok_or_else(|| ApiError::new(415, "unsupported_image_type"))?;
        let timestamp = iso8601(unix_now());
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = avatars::write(&transaction, actor.role(), Some(mime_type), Some(&bytes), &timestamp)?;
        audit(&transaction, "avatar_uploaded", &actor.audit_actor(), json!({
            "role": actor.role(), "mime_type": mime_type, "size_bytes": bytes.len(), "avatar_version": version,
        }), &timestamp)?;
        transaction.commit()?;
        Ok(Reply::json(200, json!({
            "role": actor.role(),
            "avatar_url": format!("/api/avatars/{}", actor.role()),
            "avatar_version": version,
        })))
    }

    fn delete_avatar(&mut self, actor: Actor) -> ApiResult<Reply> {
        self.consume_avatar_budget(actor.role())?;
        let timestamp = iso8601(unix_now());
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = avatars::write(&transaction, actor.role(), None, None, &timestamp)?;
        audit(&transaction, "avatar_deleted", &actor.audit_actor(), json!({
            "role": actor.role(), "avatar_version": version,
        }), &timestamp)?;
        transaction.commit()?;
        Ok(Reply::json(200, json!({
            "role": actor.role(), "avatar_url": null, "avatar_version": version,
        })))
    }

    fn get_avatar(&self, request: &impl ApiRequest, role: &str) -> ApiResult<Reply> {
        let avatar = avatars::load(&self.connection, role)?
            .ok_or_else(|| ApiError::new(404, "not_found"))?;
        let etag = format!("\"avatar-{role}-v{}\"", avatar.version);
        let unchanged = request.headers().iter()
            .filter(|candidate| candidate.field.equiv("If-None-Match"))
            .any(|candidate| candidate.value.as_str().split(',').any(|tag| {
                let tag = tag.trim();
                tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag
            }));
        Ok(Reply::Avatar {
            status: if unchanged { 304 } else { 200 },
            mime_type: avatar.mime_type,
            content_length: avatar.data.len(),
            data: if unchanged { Vec::new() } else { avatar.data },
            etag,
        })
    }

    fn handle_conversation(
        &mut self,
        request: &mut impl ApiRequest,
        path: &str,
        query: &str,
    ) -> ApiResult<Reply> {
        let (id, resource) = path
            .strip_prefix("/api/conversations/")
            .map(|path| path.split_once('/').unwrap_or((path, "")))
            .ok_or_else(|| ApiError::new(404, "not_found"))?;
        let conversation_id = id
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| ApiError::new(404, "not_found"))?;
        match (request.method(), resource) {
            (&Method::Patch, "") => {
                let actor = self.authenticate_human(request)?;
                self.require_member(conversation_id, &actor)?;
                let input = read_json(request)?;
                self.update_conversation(conversation_id, input)
            }
            (&Method::Get, "search") => {
                let actor = self.authenticate(request)?;
                self.require_member(conversation_id, &actor)?;
                let query = parse_search_query(query)?;
                self.search_messages(conversation_id, &query)
            }
            (&Method::Get, "messages") => {
                let actor = self.authenticate(request)?;
                self.require_member(conversation_id, &actor)?;
                let query = parse_message_query(query, true, true)?;
                Ok(Reply::Messages {
                    conversation_id: Some(conversation_id),
                    since_id: query.since_id,
                    before_id: query.before_id,
                    limit: query.limit,
                    latest: query.latest,
                    inbox_role: None,
                })
            }
            (&Method::Post, "messages") => {
                let actor = self.authenticate(request)?;
                self.require_member(conversation_id, &actor)?;
                let input = read_json(request)?;
                self.post_message(conversation_id, actor, input)
            }
            (&Method::Get, "pins") => {
                let actor = self.authenticate(request)?;
                self.require_member(conversation_id, &actor)?;
                self.list_pins(conversation_id)
            }
            (&Method::Post | &Method::Delete, resource) if resource.starts_with("messages/") => {
                let message_id = resource
                    .strip_prefix("messages/")
                    .and_then(|resource| resource.strip_suffix("/pin"))
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or_else(|| ApiError::new(404, "not_found"))?;
                let actor = self.authenticate(request)?;
                self.require_member(conversation_id, &actor)?;
                self.set_message_pin(
                    conversation_id,
                    message_id,
                    actor,
                    request.method() == &Method::Post,
                )
            }
            (&Method::Post, "read") => {
                let actor = self.authenticate_human(request)?;
                self.require_member(conversation_id, &actor)?;
                let input = read_json(request)?;
                self.mark_read(conversation_id, input)
            }
            (&Method::Get, "breaker") => {
                let actor = self.authenticate(request)?;
                self.require_member(conversation_id, &actor)?;
                Ok(Reply::json(
                    200,
                    json!(read_breaker(&self.connection, conversation_id)?),
                ))
            }
            (&Method::Post, "breaker/reset") => {
                let actor = self.authenticate_human(request)?;
                self.require_member(conversation_id, &actor)?;
                let input: ResetBreakerInput = if request.body_length() == Some(0) {
                    ResetBreakerInput::default()
                } else {
                    read_json(request)?
                };
                if input
                    .conversation_id
                    .is_some_and(|id| id != conversation_id)
                {
                    return Err(ApiError::new(400, "invalid_conversation_id"));
                }
                self.reset_breaker(conversation_id)
            }
            _ => Err(ApiError::new(404, "not_found")),
        }
    }

    fn require_member(&self, conversation_id: i64, actor: &Actor) -> ApiResult<()> {
        let member: bool = self.connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM conversation_members JOIN conversations
                     ON conversations.id = conversation_members.conversation_id
                 WHERE conversation_id = ?1 AND member_type = ?2 AND role = ?3
             )",
            params![conversation_id, actor.sender_type(), actor.role()],
            |row| row.get(0),
        )?;
        if member {
            Ok(())
        } else {
            Err(ApiError::new(404, "not_found"))
        }
    }

    fn list_pins(&self, conversation_id: i64) -> ApiResult<Reply> {
        let mut statement = self.connection.prepare(
            "SELECT message.id, message.sender_type, message.sender_role, message.body,
                    message.created_at, pin.pinned_at, pin.pinned_by
             FROM pinned_messages AS pin JOIN messages AS message
               ON message.id = pin.message_id AND message.conversation_id = pin.conversation_id
             WHERE pin.conversation_id = ?1 AND message.sender_role != 'system'
             ORDER BY pin.pinned_at DESC, pin.message_id DESC LIMIT 20",
        )?;
        let pins = statement
            .query_map([conversation_id], |row| {
                let role: String = row.get(2)?;
                let body: String = row.get(3)?;
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "conversation_id": conversation_id,
                    "sender_type": row.get::<_, String>(1)?,
                    "sender_role": role,
                    "sender_display_name": display_name(&role),
                    "body_snippet": body.chars().take(160).collect::<String>(),
                    "created_at": row.get::<_, String>(4)?,
                    "pinned_at": row.get::<_, String>(5)?,
                    "pinned_by": row.get::<_, String>(6)?,
                    "pinned": true,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Reply::json(200, json!({"pins": pins})))
    }

    fn set_message_pin(
        &mut self,
        conversation_id: i64,
        message_id: i64,
        actor: Actor,
        pinned: bool,
    ) -> ApiResult<Reply> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let role: String = transaction
            .query_row(
                "SELECT sender_role FROM messages WHERE conversation_id = ?1 AND id = ?2",
                params![conversation_id, message_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| ApiError::new(404, "not_found"))?;
        if role == "system" {
            return Err(ApiError::new(400, "invalid_pin_message"));
        }
        let timestamp = pin_timestamp(&transaction, conversation_id)?;
        update_message_pin(
            &transaction,
            conversation_id,
            message_id,
            &actor,
            pinned,
            "manual",
            &timestamp,
        )?;
        let pinned: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM pinned_messages
             WHERE conversation_id = ?1 AND message_id = ?2)",
            params![conversation_id, message_id],
            |row| row.get(0),
        )?;
        transaction.commit()?;
        Ok(Reply::json(
            200,
            json!({"id": message_id, "conversation_id": conversation_id, "pinned": pinned}),
        ))
    }

    fn require_weekly_admin(&self, actor: &Actor) -> ApiResult<()> {
        if actor.role() == weekly_admin_role() {
            Ok(())
        } else {
            Err(ApiError::new(403, "not_weekly_admin"))
        }
    }

    fn authenticate(&self, request: &impl ApiRequest) -> ApiResult<Actor> {
        if header(request, "Authorization").is_some() {
            self.authenticate_agent(request)
        } else {
            self.authenticate_human(request)
        }
    }

    fn authenticate_agent(&self, request: &impl ApiRequest) -> ApiResult<Actor> {
        let authorization = header(request, "Authorization").ok_or_else(ApiError::unauthorized)?;
        let (scheme, token) = authorization
            .split_once(' ')
            .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("Bearer") && valid_secret(token))
            .ok_or_else(ApiError::unauthorized)?;
        let _ = scheme;
        let token_hash = sha256_hex(&[token.as_bytes()]);
        let mut statement = self.connection.prepare(
            "SELECT agents.id, agents.role, agent_tokens.token_hash
             FROM agent_tokens JOIN agents ON agents.id = agent_tokens.agent_id
             WHERE agent_tokens.revoked_at IS NULL",
        )?;
        let mut rows = statement.query([])?;
        let mut matched = None;
        while let Some(row) = rows.next()? {
            let stored_hash: String = row.get(2)?;
            if constant_time_eq(stored_hash.as_bytes(), token_hash.as_bytes()) {
                matched = Some(Actor::Agent {
                    id: row.get(0)?,
                    role: row.get(1)?,
                });
            }
        }
        matched.ok_or_else(ApiError::unauthorized)
    }

    fn authenticate_human(&self, request: &impl ApiRequest) -> ApiResult<Actor> {
        let token = request
            .headers()
            .iter()
            .filter(|candidate| candidate.field.equiv("Cookie"))
            .flat_map(|candidate| candidate.value.as_str().split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find_map(|(name, value)| (name == SESSION_COOKIE).then_some(value))
            .filter(|value| valid_secret(value))
            .ok_or_else(ApiError::unauthorized)?;
        let token_hash = sha256_hex(&[token.as_bytes()]);
        let stored_hash: Option<String> = self
            .connection
            .query_row(
                "SELECT token_hash FROM human_sessions
                 WHERE token_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2",
                params![token_hash, iso8601(unix_now())],
                |row| row.get(0),
            )
            .optional()?;
        if stored_hash.is_some_and(|stored| {
            constant_time_eq(stored.as_bytes(), token_hash.as_bytes())
        }) {
            Ok(Actor::Human)
        } else {
            Err(ApiError::unauthorized())
        }
    }

    fn login(&mut self, input: LoginInput) -> ApiResult<Reply> {
        let candidate_hash = sha256_hex(&[input.admin_token.as_bytes()]);
        if !constant_time_eq(candidate_hash.as_bytes(), self.admin_hash.as_bytes()) {
            return Err(ApiError::unauthorized());
        }
        let token = random_hex(32)?;
        let token_hash = sha256_hex(&[token.as_bytes()]);
        let now = unix_now();
        let timestamp = iso8601(now);
        let expires_at = iso8601(now + SESSION_SECONDS);
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO human_sessions(token_hash, created_at, expires_at) VALUES (?1, ?2, ?3)",
            params![token_hash, timestamp, expires_at],
        )?;
        audit(&transaction, "human_login", "human", json!({}), &timestamp)?;
        transaction.commit()?;
        let mut value = self.session_payload()?;
        value["ok"] = json!(true);
        Ok(Reply::Json {
            status: 200,
            value,
            cookie: Some(format!(
                "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_SECONDS}"
            )),
        })
    }

    fn list_agents(&self) -> ApiResult<Reply> {
        Ok(Reply::json(200, self.agent_directory()?))
    }

    fn session_payload(&self) -> ApiResult<Value> {
        let mut value = self.agent_directory()?;
        value["authenticated"] = json!(true);
        value["sender_type"] = json!("human");
        value["sender_role"] = json!("human");
        Ok(value)
    }

    fn agent_directory(&self) -> ApiResult<Value> {
        let mut agents = Vec::with_capacity(ROLES.len());
        for role in ROLES {
            let avatar = avatars::metadata(&self.connection, role)?;
            let (has_active_token, last_message_at, message_count): (bool, Option<String>, i64) =
                self.connection.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM agent_tokens JOIN agents ON agents.id = agent_tokens.agent_id
                         WHERE agents.role = ?1 AND agent_tokens.revoked_at IS NULL
                     ), MAX(created_at), COUNT(*)
                     FROM messages WHERE sender_type = 'agent' AND sender_role = ?1",
                    [role],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            agents.push(json!({
                "role": role,
                "avatar_url": avatar["avatar_url"],
                "avatar_version": avatar["avatar_version"],
                "display_name": display_name(role),
                "has_active_token": has_active_token,
                "last_message_at": last_message_at,
                "message_count": message_count,
                "last_seen": self.connection.query_row(
                    "SELECT last_seen FROM agents WHERE role = ?1", [role],
                    |row| row.get::<_, Option<u64>>(0),
                )?.map(iso8601),
                "online": self.connection.query_row(
                    "SELECT COALESCE(last_seen > ?1 AND last_seen <= ?2, 0) FROM agents WHERE role = ?3",
                    params![unix_now().saturating_sub(180), unix_now(), role],
                    |row| row.get::<_, bool>(0),
                )?,
            }));
        }
        Ok(json!({
            "agents": agents,
            "human": avatars::metadata(&self.connection, "human")?,
            "weekly_admin_role": weekly_admin_role(),
        }))
    }

    fn pending_admin_conversations(&self) -> ApiResult<Reply> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM conversations ORDER BY id")?;
        let ids = statement
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut conversations = Vec::new();
        for conversation_id in ids {
            let breaker = read_breaker(&self.connection, conversation_id)?;
            if !breaker.paused || breaker_closed(&self.connection, conversation_id)? {
                continue;
            }
            let metadata = self.conversation(conversation_id, &Actor::Human)?;
            let mut messages_statement = self.connection.prepare(&format!(
                "SELECT message.id, message.sender_role, message.body, message.created_at,
                        {MESSAGE_PINNED} FROM (
                     SELECT id, sender_role, body, created_at, conversation_id FROM messages
                     WHERE conversation_id = ?1 ORDER BY id DESC LIMIT 10
                 ) AS message ORDER BY message.id ASC"
            ))?;
            let messages = messages_statement
                .query_map([conversation_id], |row| {
                    let body: String = row.get(2)?;
                    Ok(json!({
                        "id": row.get::<_, i64>(0)?,
                        "sender_role": row.get::<_, String>(1)?,
                        "body": body.chars().take(500).collect::<String>(),
                        "created_at": row.get::<_, String>(3)?,
                        "pinned": row.get::<_, bool>(4)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            conversations.push(json!({
                "id": conversation_id,
                "conversation_id": conversation_id,
                "type": metadata["type"],
                "title": metadata["title"],
                "members": metadata["members"],
                "breaker": breaker,
                "messages": messages,
            }));
        }
        Ok(Reply::json(200, json!({
            "weekly_admin_role": weekly_admin_role(),
            "conversations": conversations,
        })))
    }

    fn admin_agent_breaker_action(
        &mut self,
        input: AdminAgentActionInput,
        actor: Actor,
        action: &str,
    ) -> ApiResult<Reply> {
        if input.conversation_id <= 0 {
            return Err(ApiError::new(404, "not_found"));
        }
        if input.note.trim().is_empty() || input.note.chars().count() > 3_900 {
            return Err(ApiError::new(400, "invalid_note"));
        }
        let timestamp = iso8601(unix_now());
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
            [input.conversation_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(ApiError::new(404, "not_found"));
        }
        if !read_breaker(&transaction, input.conversation_id)?.paused {
            return Err(ApiError::new(409, "conversation_not_paused"));
        }
        if action == "close" && breaker_closed(&transaction, input.conversation_id)? {
            return Err(ApiError::new(409, "conversation_already_closed"));
        }
        if action == "reset" {
            transaction.execute(
                "INSERT INTO conversation_breaker_resets(conversation_id, last_reset_message_id)
                 VALUES (?1, COALESCE((SELECT MAX(id) FROM messages WHERE conversation_id = ?1), 0))
                 ON CONFLICT(conversation_id) DO UPDATE
                 SET last_reset_message_id = excluded.last_reset_message_id",
                [input.conversation_id],
            )?;
            if input.conversation_id == 1 {
                transaction.execute(
                    "UPDATE breaker SET consecutive_agent_messages = 0, paused = 0, updated_at = ?1,
                        last_reset_message_id = (SELECT COALESCE(MAX(id), 0) FROM messages
                            WHERE conversation_id = 1)
                     WHERE id = 1",
                    [&timestamp],
                )?;
            }
        } else {
            transaction.execute(
                "INSERT INTO conversation_breaker_closures(conversation_id, last_agent_message_id)
                 VALUES (?1, (SELECT COALESCE(MAX(id), 0) FROM messages
                     WHERE conversation_id = ?1 AND sender_type = 'agent' AND sender_role != 'system'))
                 ON CONFLICT(conversation_id) DO UPDATE
                 SET last_agent_message_id = excluded.last_agent_message_id",
                [input.conversation_id],
            )?;
        }
        let administrator = display_name(actor.role());
        let action_note = if action == "reset" {
            format!("管理代理 {administrator} 重置断路器：{}", input.note.trim())
        } else {
            format!("管理代理 {administrator} 判定关闭：{}", input.note.trim())
        };
        transaction.execute(
            "INSERT INTO messages(sender_type, sender_role, body, reply_to, mentions_json,
                                  created_at, conversation_id)
             VALUES ('agent', 'system', ?1, NULL, '[]', ?2, ?3)",
            params![action_note, timestamp, input.conversation_id],
        )?;
        audit(
            &transaction,
            if action == "reset" {
                "admin_agent_breaker_reset"
            } else {
                "admin_agent_breaker_closed"
            },
            &actor.audit_actor(),
            json!({"conversation_id": input.conversation_id}),
            &timestamp,
        )?;
        transaction.commit()?;
        Ok(Reply::json(200, json!({
            "ok": true,
            "action": action,
            "conversation_id": input.conversation_id,
            "breaker": read_breaker(&self.connection, input.conversation_id)?,
        })))
    }

    fn list_invites(&self) -> ApiResult<Reply> {
        let mut statement = self.connection.prepare(
            "SELECT id, role, created_at, expires_at, redeemed_at IS NOT NULL, revoked_at IS NOT NULL
             FROM invites ORDER BY id DESC",
        )?;
        let invites: Vec<Value> = statement
            .query_map([], |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "role": row.get::<_, String>(1)?,
                    "created_at": row.get::<_, String>(2)?,
                    "expires_at": row.get::<_, String>(3)?,
                    "redeemed": row.get::<_, bool>(4)?,
                    "revoked": row.get::<_, bool>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Reply::json(200, json!({"invites": invites})))
    }

    fn list_conversations(&self, actor: Actor) -> ApiResult<Reply> {
        let mut statement = self.connection.prepare(
            "SELECT conversation.id FROM conversations AS conversation
             JOIN conversation_members AS member ON member.conversation_id = conversation.id
             WHERE member.member_type = ?1 AND member.role = ?2
             ORDER BY COALESCE((
                 SELECT created_at FROM messages WHERE conversation_id = conversation.id
                 ORDER BY id DESC LIMIT 1
             ), conversation.created_at) DESC,
             COALESCE((SELECT MAX(id) FROM messages WHERE conversation_id = conversation.id), 0) DESC,
             conversation.id DESC",
        )?;
        let ids = statement
            .query_map(params![actor.sender_type(), actor.role()], |row| {
                row.get::<_, i64>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let conversations = ids
            .into_iter()
            .map(|id| self.conversation(id, &actor))
            .collect::<ApiResult<Vec<_>>>()?;
        Ok(Reply::json(200, json!({"conversations": conversations})))
    }

    fn conversation(&self, conversation_id: i64, actor: &Actor) -> ApiResult<Value> {
        let (kind, title, created_at, human_pinned, human_archived): (String, String, String, bool, bool) = self
            .connection
            .query_row(
                "SELECT type, title, created_at, human_pinned, human_archived FROM conversations WHERE id = ?1",
                [conversation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?
            .ok_or_else(|| ApiError::new(404, "not_found"))?;
        let mut statement = self.connection.prepare(
            "SELECT member_type, role FROM conversation_members WHERE conversation_id = ?1
             ORDER BY CASE role WHEN 'human' THEN 0 WHEN 'pm' THEN 1 WHEN 'dev' THEN 2
                 WHEN 'qa' THEN 3 WHEN 'ops' THEN 4 END",
        )?;
        let members: Vec<Value> = statement
            .query_map([conversation_id], |row| {
                let role: String = row.get(1)?;
                Ok(json!({
                    "member_type": row.get::<_, String>(0)?,
                    "display_name": display_name(&role),
                    "role": role,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let last_message: Option<Value> = self
            .connection
            .query_row(
                &format!(
                    "SELECT message.id, message.body, message.sender_role, message.created_at,
                            {MESSAGE_PINNED} FROM messages AS message
                     WHERE message.conversation_id = ?1 ORDER BY message.id DESC LIMIT 1"
                ),
                [conversation_id],
                |row| {
                    Ok(json!({
                        "id": row.get::<_, i64>(0)?,
                        "body": row.get::<_, String>(1)?,
                        "sender_role": row.get::<_, String>(2)?,
                        "created_at": row.get::<_, String>(3)?,
                        "pinned": row.get::<_, bool>(4)?,
                    }))
                },
            )
            .optional()?;
        let unread_count = unread_count(&self.connection, conversation_id, actor)?;
        Ok(json!({
            "id": conversation_id,
            "type": kind,
            "title": title,
            "created_at": created_at,
            "members": members,
            "last_message": last_message,
            "unread_count": unread_count,
            "last_read_id": self.connection.query_row(
                "SELECT COALESCE((SELECT last_read_id FROM conversation_reads
                 WHERE conversation_id = ?1 AND member_type = ?2 AND role = ?3), 0)",
                params![conversation_id, actor.sender_type(), actor.role()],
                |row| row.get::<_, i64>(0),
            )?,
            "pinned": matches!(actor, Actor::Human) && human_pinned,
            "archived": matches!(actor, Actor::Human) && human_archived,
            "breaker": read_breaker(&self.connection, conversation_id)?,
        }))
    }

    fn update_conversation(&mut self, conversation_id: i64, input: Value) -> ApiResult<Reply> {
        let fields = input.as_object().filter(|fields| !fields.is_empty())
            .ok_or_else(|| ApiError::new(400, "invalid_conversation_update"))?;
        if fields.keys().any(|key| !["title", "pinned", "archived"].contains(&key.as_str())) {
            return Err(ApiError::new(400, "invalid_conversation_update"));
        }
        let title = fields.get("title").map(|value| {
            value.as_str().map(str::trim)
                .filter(|title| !title.is_empty() && title.chars().count() <= 80)
                .ok_or_else(|| ApiError::new(400, "invalid_title"))
        }).transpose()?;
        let pinned = fields.get("pinned").map(|value| value.as_bool()
            .ok_or_else(|| ApiError::new(400, "invalid_conversation_update"))).transpose()?;
        let archived = fields.get("archived").map(|value| value.as_bool()
            .ok_or_else(|| ApiError::new(400, "invalid_conversation_update"))).transpose()?;
        if title.is_some() {
            let group: bool = self.connection.query_row(
                "SELECT type = 'group' FROM conversations WHERE id = ?1", [conversation_id],
                |row| row.get(0),
            )?;
            if !group {
                return Err(ApiError::new(400, "invalid_title"));
            }
        }
        self.connection.execute(
            "UPDATE conversations SET title = COALESCE(?2, title),
             human_pinned = COALESCE(?3, human_pinned), human_archived = COALESCE(?4, human_archived)
             WHERE id = ?1",
            params![conversation_id, title, pinned, archived],
        )?;
        Ok(Reply::json(200, self.conversation(conversation_id, &Actor::Human)?))
    }

    fn search_messages(&self, conversation_id: i64, query: &str) -> ApiResult<Reply> {
        let sql = format!(
            "SELECT message.id, message.sender_type, message.sender_role, message.body,
             message.reply_to, message.mentions_json, message.created_at, message.conversation_id,
             {MESSAGE_READ_BY}, {MESSAGE_PINNED} FROM messages AS message
             WHERE message.conversation_id = ?1 AND instr(lower(message.body), lower(?2)) > 0
             ORDER BY message.id DESC LIMIT 51"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let mut messages = statement.query_map(params![conversation_id, query], from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let truncated = messages.len() > 50;
        messages.truncate(50);
        Ok(Reply::json(200, json!({"messages": messages, "limit": 50, "truncated": truncated})))
    }

    fn create_conversation(&mut self, input: ConversationInput) -> ApiResult<Reply> {
        let (kind, title, roles) = match input {
            ConversationInput::Dm(input) => {
                if !ROLES.contains(&input.dm_role.as_str()) {
                    return Err(ApiError::new(400, "invalid_role"));
                }
                (
                    "dm",
                    display_name(&input.dm_role).to_owned(),
                    vec![input.dm_role],
                )
            }
            ConversationInput::Group(input) => {
                if input.title.trim().is_empty() {
                    return Err(ApiError::new(400, "invalid_title"));
                }
                if input.members.is_empty()
                    || input.members.iter().enumerate().any(|(index, role)| {
                        !ROLES.contains(&role.as_str()) || input.members[..index].contains(role)
                    })
                {
                    return Err(ApiError::new(400, "invalid_members"));
                }
                ("group", input.title.trim().to_owned(), input.members)
            }
        };
        let timestamp = iso8601(unix_now());
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<i64> = if kind == "dm" {
            transaction
                .query_row(
                    "SELECT conversation.id FROM conversations AS conversation
                     JOIN conversation_members AS agent ON agent.conversation_id = conversation.id
                     WHERE conversation.type = 'dm' AND agent.member_type = 'agent' AND agent.role = ?1
                     AND EXISTS(SELECT 1 FROM conversation_members AS human
                         WHERE human.conversation_id = conversation.id
                           AND human.member_type = 'human' AND human.role = 'human')
                     AND (SELECT COUNT(*) FROM conversation_members
                         WHERE conversation_id = conversation.id) = 2
                     ORDER BY conversation.id LIMIT 1",
                    [&roles[0]],
                    |row| row.get(0),
                )
                .optional()?
        } else {
            None
        };
        let (conversation_id, status) = if let Some(id) = existing {
            (id, 200)
        } else {
            transaction.execute(
                "INSERT INTO conversations(type, title, created_at) VALUES (?1, ?2, ?3)",
                params![kind, title, timestamp],
            )?;
            let id = transaction.last_insert_rowid();
            transaction.execute(
                "INSERT INTO conversation_members(conversation_id, member_type, role)
                 VALUES (?1, 'human', 'human')",
                [id],
            )?;
            for role in &roles {
                transaction.execute(
                    "INSERT INTO conversation_members(conversation_id, member_type, role)
                     VALUES (?1, 'agent', ?2)",
                    params![id, role],
                )?;
            }
            transaction.execute(
                "INSERT INTO conversation_reads(conversation_id, member_type, role, last_read_id)
                 VALUES (?1, 'human', 'human', 0)",
                [id],
            )?;
            audit(
                &transaction,
                "conversation_created",
                "human",
                json!({"conversation_id": id, "type": kind, "members": roles}),
                &timestamp,
            )?;
            (id, 201)
        };
        transaction.commit()?;
        Ok(Reply::json(
            status,
            self.conversation(conversation_id, &Actor::Human)?,
        ))
    }

    fn mark_read(&mut self, conversation_id: i64, input: ReadInput) -> ApiResult<Reply> {
        if input.last_read_id < 0 {
            return Err(ApiError::new(400, "invalid_last_read_id"));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if input.last_read_id != 0 {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND conversation_id = ?2)",
                params![input.last_read_id, conversation_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(ApiError::new(400, "invalid_last_read_id"));
            }
        }
        transaction.execute(
            "INSERT INTO conversation_reads(conversation_id, member_type, role, last_read_id)
             VALUES (?1, 'human', 'human', ?2)
             ON CONFLICT(conversation_id, member_type, role)
             DO UPDATE SET last_read_id = MAX(last_read_id, excluded.last_read_id)",
            params![conversation_id, input.last_read_id],
        )?;
        let last_read_id: i64 = transaction.query_row(
            "SELECT last_read_id FROM conversation_reads
             WHERE conversation_id = ?1 AND member_type = 'human' AND role = 'human'",
            [conversation_id],
            |row| row.get(0),
        )?;
        transaction.commit()?;
        let unread_count = unread_count(&self.connection, conversation_id, &Actor::Human)?;
        Ok(Reply::json(
            200,
            json!({"ok": true, "last_read_id": last_read_id, "unread_count": unread_count}),
        ))
    }

    fn create_invite(&mut self, input: InviteInput) -> ApiResult<Reply> {
        if !ROLES.contains(&input.role.as_str()) {
            return Err(ApiError::new(400, "invalid_role"));
        }
        if input.ttl_hours == 0 {
            return Err(ApiError::new(400, "invalid_ttl"));
        }
        let now = unix_now();
        let expiry = input
            .ttl_hours
            .checked_mul(3600)
            .and_then(|seconds| now.checked_add(seconds))
            .filter(|seconds| *seconds <= 253_402_300_799)
            .ok_or_else(|| ApiError::new(400, "invalid_ttl"))?;
        let salt = random_hex(16)?;
        let code = format!("{salt}.{}", random_hex(32)?);
        let code_hash = sha256_hex(&[salt.as_bytes(), code.as_bytes()]);
        let timestamp = iso8601(now);
        let expires_at = iso8601(expiry);
        let transaction = self.connection.transaction()?;
        let agent_id: i64 = transaction.query_row(
            "SELECT id FROM agents WHERE role = ?1",
            [&input.role],
            |row| row.get(0),
        )?;
        transaction.execute(
            "INSERT INTO invites(agent_id, role, salt, code_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![agent_id, input.role, salt, code_hash, timestamp, expires_at],
        )?;
        let invite_id = transaction.last_insert_rowid();
        audit(
            &transaction,
            "invite_created",
            "human",
            json!({"invite_id": invite_id, "role": input.role, "expires_at": expires_at}),
            &timestamp,
        )?;
        transaction.commit()?;
        Ok(Reply::json(
            201,
            json!({
                "id": invite_id,
                "code": code,
                "role": input.role,
                "created_at": timestamp,
                "expires_at": expires_at,
            }),
        ))
    }

    fn redeem(&mut self, input: RedeemInput) -> ApiResult<Reply> {
        let (salt, secret) = input
            .code
            .split_once('.')
            .filter(|(salt, secret)| {
                salt.len() == 32
                    && salt.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && valid_secret(secret)
            })
            .ok_or_else(ApiError::unauthorized)?;
        let _ = secret;
        let now = iso8601(unix_now());
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let invite: Option<(i64, i64, String, String)> = transaction
            .query_row(
                "SELECT invites.id, invites.agent_id, invites.role, invites.code_hash
                 FROM invites JOIN agents ON agents.id = invites.agent_id
                 WHERE invites.salt = ?1 AND invites.redeemed_at IS NULL
                   AND invites.revoked_at IS NULL AND invites.expires_at > ?2
                   AND agents.role = invites.role",
                params![salt, now],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let (invite_id, agent_id, role, stored_hash) =
            invite.ok_or_else(ApiError::unauthorized)?;
        let code_hash = sha256_hex(&[salt.as_bytes(), input.code.as_bytes()]);
        if !constant_time_eq(stored_hash.as_bytes(), code_hash.as_bytes()) {
            return Err(ApiError::unauthorized());
        }
        let token = random_hex(32)?;
        let token_hash = sha256_hex(&[token.as_bytes()]);
        transaction.execute(
            "UPDATE agent_tokens SET revoked_at = ?1 WHERE agent_id = ?2 AND revoked_at IS NULL",
            params![now, agent_id],
        )?;
        transaction.execute(
            "INSERT INTO agent_tokens(agent_id, token_hash, created_at) VALUES (?1, ?2, ?3)",
            params![agent_id, token_hash, now],
        )?;
        transaction.execute(
            "UPDATE invites SET redeemed_at = ?1 WHERE id = ?2",
            params![now, invite_id],
        )?;
        audit(
            &transaction,
            "invite_redeemed",
            &format!("agent:{role}"),
            json!({"invite_id": invite_id, "role": role}),
            &now,
        )?;
        transaction.commit()?;
        Ok(Reply::json(200, json!({"token": token, "role": role})))
    }

    fn revoke_invite(&mut self, input: RevokeInviteInput) -> ApiResult<Reply> {
        if input.invite_id <= 0 {
            return Err(ApiError::new(400, "invalid_invite_id"));
        }
        let now = iso8601(unix_now());
        let transaction = self.connection.transaction()?;
        let changed = transaction.execute(
            "UPDATE invites SET revoked_at = COALESCE(revoked_at, ?1) WHERE id = ?2",
            params![now, input.invite_id],
        )?;
        if changed == 0 {
            return Err(ApiError::new(404, "not_found"));
        }
        audit(
            &transaction,
            "invite_revoked",
            "human",
            json!({"invite_id": input.invite_id}),
            &now,
        )?;
        transaction.commit()?;
        Ok(Reply::json(200, json!({"ok": true})))
    }

    fn revoke_token(&mut self, input: RoleInput) -> ApiResult<Reply> {
        if !ROLES.contains(&input.role.as_str()) {
            return Err(ApiError::new(400, "invalid_role"));
        }
        let now = iso8601(unix_now());
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "UPDATE agent_tokens SET revoked_at = ?1
             WHERE agent_id = (SELECT id FROM agents WHERE role = ?2) AND revoked_at IS NULL",
            params![now, input.role],
        )?;
        audit(
            &transaction,
            "agent_token_revoked",
            "human",
            json!({"role": input.role}),
            &now,
        )?;
        transaction.commit()?;
        Ok(Reply::json(200, json!({"ok": true})))
    }

    fn post_message(
        &mut self,
        conversation_id: i64,
        actor: Actor,
        input: MessageInput,
    ) -> ApiResult<Reply> {
        if input.body.trim().is_empty() {
            return Err(ApiError::new(400, "empty_body"));
        }
        if input.body.chars().count() > 4000 {
            return Err(ApiError::new(400, "message_too_long"));
        }
        if input.reply_to.is_some_and(|message_id| message_id <= 0) {
            return Err(ApiError::new(400, "invalid_reply_to"));
        }
        let mut mentions = parse_mentions(&input.body);
        if let Actor::Agent { role, .. } = &actor {
            mentions.retain(|mention| mention != role);
        }
        let mentions_json = serde_json::to_string(&mentions)
            .map_err(|_| ApiError::new(500, "internal_error"))?;
        let timestamp = iso8601(unix_now());
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_breaker = read_breaker(&transaction, conversation_id)?;
        if let Actor::Agent { id, .. } = &actor {
            if current_breaker.paused {
                return Err(ApiError::new(403, "breaker_paused"));
            }
            let post_instant = Instant::now();
            let recent = self.posts.entry(*id).or_default();
            if !rate_limit_allows(recent, post_instant) {
                return Err(ApiError::new(429, "rate_limited"));
            }
        }
        if let Some(reply_to) = input.reply_to {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND conversation_id = ?2
                     AND sender_role != 'system')",
                params![reply_to, conversation_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(ApiError::new(400, "invalid_reply_to"));
            }
        }
        transaction.execute(
            "INSERT INTO messages(sender_type, sender_role, body, reply_to, mentions_json, created_at,
                                  conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                actor.sender_type(),
                actor.role(),
                input.body,
                input.reply_to,
                mentions_json,
                timestamp,
                conversation_id,
            ],
        )?;
        let message_id = transaction.last_insert_rowid();
        let pinned = mentions.iter().any(|mention| mention == "all");
        if pinned {
            update_message_pin(
                &transaction,
                conversation_id,
                message_id,
                &actor,
                true,
                "all_mention",
                &pin_timestamp(&transaction, conversation_id)?,
            )?;
        }
        let consecutive = match &actor {
            Actor::Human => 0,
            Actor::Agent { .. } => current_breaker.consecutive_agent_messages + 1,
        };
        let breaker = Breaker::new(consecutive, current_breaker.limit);
        if consecutive == breaker.warning_at {
            transaction.execute(
                "INSERT INTO messages(sender_type, sender_role, body, reply_to, mentions_json,
                                      created_at, conversation_id)
                 VALUES ('agent', 'system', ?1, NULL, '[]', ?2, ?3)",
                params![
                    format!(
                        "系统预警：本会话智能体连续发言已达 {consecutive}/{} 条，请收敛并给出阶段结论与下一步。",
                        breaker.limit
                    ),
                    timestamp,
                    conversation_id,
                ],
            )?;
        }
        if conversation_id == 1 {
            transaction.execute(
                "UPDATE breaker SET consecutive_agent_messages = ?1, paused = ?2, updated_at = ?3
                 WHERE id = 1",
                params![consecutive, breaker.paused, timestamp],
            )?;
        }
        audit(
            &transaction,
            "message_created",
            &actor.audit_actor(),
            json!({"message_id": message_id, "conversation_id": conversation_id, "reply_to": input.reply_to}),
            &timestamp,
        )?;
        if breaker.paused {
            let admin_role = weekly_admin_role();
            transaction.execute(
                "INSERT INTO messages(sender_type, sender_role, body, reply_to, mentions_json,
                                      created_at, conversation_id)
                 VALUES ('agent', 'system', ?1, NULL, ?2, ?3, ?4)",
                params![
                    "系统通知：本会话已暂停，等待本周管理代理处理。",
                    json!([admin_role]).to_string(),
                    timestamp,
                    conversation_id,
                ],
            )?;
            audit(
                &transaction,
                "breaker_paused",
                &actor.audit_actor(),
                json!({
                    "action": "pause",
                    "role": actor.role(),
                    "conversation_id": conversation_id,
                }),
                &timestamp,
            )?;
        }
        transaction.commit()?;
        if let Actor::Agent { id, .. } = &actor {
            self.posts.entry(*id).or_default().push_back(Instant::now());
        }
        let message = Message {
            id: message_id,
            conversation_id,
            sender_type: actor.sender_type().to_owned(),
            sender_role: actor.role().to_owned(),
            body: input.body,
            reply_to: input.reply_to,
            mentions,
            created_at: timestamp,
            read_by: Vec::new(),
            pinned,
            conversation_type: None,
            conversation_title: None,
        };
        let mut value = json!(message);
        value["breaker"] = json!(breaker);
        Ok(Reply::json(201, value))
    }

    fn reset_breaker(&mut self, conversation_id: i64) -> ApiResult<Reply> {
        let now = iso8601(unix_now());
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO conversation_breaker_resets(conversation_id, last_reset_message_id)
             VALUES (?1, (SELECT COALESCE(MAX(id), 0) FROM messages WHERE conversation_id = ?1))
             ON CONFLICT(conversation_id) DO UPDATE
             SET last_reset_message_id = excluded.last_reset_message_id",
            [conversation_id],
        )?;
        if conversation_id == 1 {
            transaction.execute(
                "UPDATE breaker SET consecutive_agent_messages = 0, paused = 0, updated_at = ?1,
                    last_reset_message_id = (SELECT COALESCE(MAX(id), 0) FROM messages WHERE conversation_id = 1)
                 WHERE id = 1",
                [&now],
            )?;
        }
        audit(
            &transaction,
            "breaker_reset",
            "human",
            json!({"conversation_id": conversation_id}),
            &now,
        )?;
        transaction.commit()?;
        Ok(Reply::json(
            200,
            json!(read_breaker(&self.connection, conversation_id)?),
        ))
    }

    fn respond<Send>(&self, reply: Reply, send: Send)
    where
        Send: for<'body> FnOnce(Response<Box<dyn Read + 'body>>),
    {
        match reply {
            Reply::Avatar { status, mime_type, data, content_length, etag } => {
                let mut response = Response::new(
                    StatusCode(status),
                    vec![
                        make_header("Content-Type", &mime_type),
                        make_header("ETag", &etag),
                        make_header("Cache-Control", "private, no-cache"),
                        make_header("Vary", "Cookie, Authorization"),
                    ],
                    Box::new(std::io::Cursor::new(data)) as Box<dyn Read>,
                    Some(content_length),
                    None,
                );
                add_security_headers(&mut response);
                send(response);
            }
            Reply::Json {
                status,
                value,
                cookie,
            } => {
                let body = value.to_string().into_bytes();
                let length = body.len();
                let mut response = Response::new(
                    StatusCode(status),
                    Vec::new(),
                    Box::new(std::io::Cursor::new(body)) as Box<dyn Read>,
                    Some(length),
                    None,
                )
                .with_header(make_header("Content-Type", "application/json; charset=utf-8"));
                if let Some(cookie) = cookie {
                    response.add_header(make_header("Set-Cookie", &cookie));
                }
                add_headers(&mut response);
                send(response);
            }
            Reply::Html => match random_hex(16) {
                Ok(nonce) => {
                    let html = include_str!("index.html").replace("__CSP_NONCE__", &nonce);
                    let length = html.len();
                    let mut response = Response::new(
                        StatusCode(200),
                        vec![make_header("Content-Type", "text/html; charset=utf-8")],
                        Box::new(std::io::Cursor::new(html.into_bytes())) as Box<dyn Read>,
                        Some(length),
                        None,
                    );
                    response.add_header(make_header(
                        "Content-Security-Policy",
                        &format!(
                            "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'; img-src 'self' blob:; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
                        ),
                    ));
                    add_headers(&mut response);
                    send(response);
                }
                Err(_) => self.respond_error(send),
            },
            Reply::Messages {
                conversation_id,
                since_id,
                before_id,
                limit,
                latest,
                inbox_role,
            } => {
                let read_by = MESSAGE_READ_BY;
                let pinned = MESSAGE_PINNED;
                let sql = if inbox_role.is_some() {
                    format!(
                        "SELECT message.id, message.sender_type, message.sender_role, message.body,
                            message.reply_to, message.mentions_json, message.created_at,
                            message.conversation_id, {read_by}, {pinned},
                            conversation.type, conversation.title
                     FROM messages AS message
                     JOIN conversations AS conversation ON conversation.id = message.conversation_id
                     WHERE message.id > ?1 AND {INBOX_MATCH} ORDER BY message.id ASC"
                    )
                } else {
                    format!(
                        "SELECT * FROM (
                         SELECT message.id, message.sender_type, message.sender_role, message.body,
                                message.reply_to, message.mentions_json, message.created_at,
                                message.conversation_id, {read_by}, {pinned}
                         FROM messages AS message
                         WHERE message.conversation_id = ?4 AND message.id > ?1
                           AND (?2 IS NULL OR message.id < ?2)
                         ORDER BY CASE WHEN ?5 THEN message.id END DESC, message.id ASC
                         LIMIT ?3
                     ) ORDER BY id ASC"
                    )
                };
                let statement = self.connection.prepare(&sql);
                let Ok(mut statement) = statement else {
                    self.respond_error(send);
                    return;
                };
                let mention = inbox_role.as_ref().map(|role| format!("\"{role}\""));
                let breaker = match conversation_id
                    .map(|id| read_breaker(&self.connection, id))
                    .transpose()
                {
                    Ok(breaker) => breaker.map(|breaker| json!(breaker)),
                    Err(_) => {
                        self.respond_error(send);
                        return;
                    }
                };
                let rows = if inbox_role.is_some() {
                    statement.query(params![since_id, inbox_role, mention])
                } else {
                    statement.query(params![since_id, before_id, limit, conversation_id, latest])
                };
                match rows {
                    Ok(rows) => {
                        let mut response = Response::new(
                            StatusCode(200),
                            vec![make_header("Content-Type", "application/json; charset=utf-8")],
                            Box::new(MessageStream::new(
                                rows,
                                breaker,
                                &self.connection,
                                inbox_role,
                            )) as Box<dyn Read>,
                            None,
                            None,
                        );
                        add_headers(&mut response);
                        send(response);
                    }
                    Err(_) => self.respond_error(send),
                }
            }
        }
    }

    fn respond_error<Send>(&self, send: Send)
    where
        Send: for<'body> FnOnce(Response<Box<dyn Read + 'body>>),
    {
        self.respond(Reply::json(500, json!({"error": "internal_error"})), send);
    }
}

fn header<'request>(request: &'request impl ApiRequest, name: &'static str) -> Option<&'request str> {
    request
        .headers()
        .iter()
        .find(|candidate| candidate.field.equiv(name))
        .map(|candidate| candidate.value.as_str())
}

fn valid_secret(secret: &str) -> bool {
    secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn rate_limit_allows(recent: &mut VecDeque<Instant>, now: Instant) -> bool {
    while recent
        .front()
        .is_some_and(|instant| now.duration_since(*instant) >= POST_WINDOW)
    {
        recent.pop_front();
    }
    recent.len() < 10
}

fn read_json<T: DeserializeOwned>(request: &mut impl ApiRequest) -> ApiResult<T> {
    let mut bytes = Vec::new();
    request
        .as_reader()
        .take((MAX_JSON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ApiError::new(400, "invalid_body"))?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err(ApiError::new(413, "body_too_large"));
    }
    let content_type = header(request, "Content-Type")
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError::new(400, "invalid_content_type"));
    }
    serde_json::from_slice(&bytes).map_err(|_| ApiError::new(400, "invalid_json"))
}

fn pin_timestamp(connection: &Connection, conversation_id: i64) -> ApiResult<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let latest = connection.query_row(
        "SELECT CAST(strftime('%s', substr(pinned_at, 1, 19) || 'Z') AS INTEGER),
                CAST(substr(pinned_at, 21, 9) AS INTEGER)
         FROM pinned_messages WHERE conversation_id = ?1
         ORDER BY pinned_at DESC, message_id DESC LIMIT 1",
        [conversation_id],
        |row| Ok(Duration::new(row.get(0)?, row.get(1)?)),
    ).optional()?;
    let elapsed = latest.map_or(now, |latest| now.max(latest + Duration::from_nanos(1)));
    let timestamp = iso8601(elapsed.as_secs());
    Ok(format!(
        "{}.{:09}Z",
        timestamp.trim_end_matches('Z'),
        elapsed.subsec_nanos()
    ))
}

fn update_message_pin(
    connection: &Connection,
    conversation_id: i64,
    message_id: i64,
    actor: &Actor,
    pinned: bool,
    reason: &str,
    timestamp: &str,
) -> ApiResult<()> {
    let audit_actor = actor.audit_actor();
    let changed = if pinned {
        connection.execute(
            "INSERT INTO pinned_messages(conversation_id, message_id, pinned_by, pinned_at)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(conversation_id, message_id) DO NOTHING",
            params![conversation_id, message_id, audit_actor, timestamp],
        )?
    } else {
        connection.execute(
            "DELETE FROM pinned_messages WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, message_id],
        )?
    };
    if changed == 0 {
        return Ok(());
    }
    audit(
        connection,
        if pinned {
            "message_pinned"
        } else {
            "message_unpinned"
        },
        &audit_actor,
        json!({
            "conversation_id": conversation_id,
            "message_id": message_id,
            "reason": reason,
        }),
        timestamp,
    )?;
    if pinned {
        let mut statement = connection.prepare(
            "SELECT message_id FROM pinned_messages WHERE conversation_id = ?1
             ORDER BY pinned_at DESC, message_id DESC LIMIT -1 OFFSET 20",
        )?;
        let expired = statement
            .query_map([conversation_id], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for expired_message_id in expired {
            update_message_pin(
                connection,
                conversation_id,
                expired_message_id,
                actor,
                false,
                "capacity",
                timestamp,
            )?;
        }
    }
    Ok(())
}

fn read_breaker(connection: &Connection, conversation_id: i64) -> ApiResult<Breaker> {
    let (consecutive_agent_messages, limit): (i64, i64) = connection.query_row(
        "SELECT COUNT(*), 20 * (SELECT COUNT(*) FROM conversation_members
             WHERE conversation_id = ?1 AND member_type = 'agent')
         FROM messages WHERE conversation_id = ?1 AND sender_type = 'agent' AND sender_role != 'system'
         AND id > MAX(
             COALESCE((SELECT MAX(id) FROM messages
                 WHERE conversation_id = ?1 AND sender_type = 'human'), 0),
             COALESCE((SELECT last_reset_message_id FROM breaker WHERE id = 1 AND ?1 = 1), 0),
             COALESCE((SELECT last_reset_message_id FROM conversation_breaker_resets
                 WHERE conversation_id = ?1), 0)
         )",
        [conversation_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(Breaker::new(consecutive_agent_messages, limit))
}

fn breaker_closed(connection: &Connection, conversation_id: i64) -> ApiResult<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_breaker_closures
         WHERE conversation_id = ?1 AND last_agent_message_id = (
             SELECT COALESCE(MAX(id), 0) FROM messages
             WHERE conversation_id = ?1 AND sender_type = 'agent' AND sender_role != 'system'
         ))",
        [conversation_id],
        |row| row.get(0),
    )?)
}

fn unread_count(connection: &Connection, conversation_id: i64, actor: &Actor) -> ApiResult<i64> {
    let last_read_id: i64 = connection.query_row(
        "SELECT COALESCE((SELECT last_read_id FROM conversation_reads
         WHERE conversation_id = ?1 AND member_type = ?2 AND role = ?3), 0)",
        params![conversation_id, actor.sender_type(), actor.role()],
        |row| row.get(0),
    )?;
    match actor {
        Actor::Human => Ok(connection.query_row(
            "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND sender_type = 'agent'
             AND sender_role != 'system' AND id > ?2",
            params![conversation_id, last_read_id],
            |row| row.get(0),
        )?),
        Actor::Agent { role, .. } => Ok(connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM messages AS message
                 JOIN conversations AS conversation ON conversation.id = message.conversation_id
                 WHERE message.id > ?1 AND message.sender_role != 'system'
                   AND message.conversation_id = ?4 AND {INBOX_MATCH}"
            ),
            params![last_read_id, role, format!("\"{role}\""), conversation_id],
            |row| row.get(0),
        )?),
    }
}

fn weekly_admin_role() -> &'static str {
    weekly_admin_role_at(unix_now())
}

fn weekly_admin_role_at(unix_seconds: u64) -> &'static str {
    ROLES[(iso_week_number(unix_seconds) % ROLES.len() as u32) as usize]
}

fn parse_query(query: &str, allow_limit: bool) -> ApiResult<(i64, i64)> {
    let query = parse_message_query(query, false, allow_limit)?;
    Ok((query.since_id, query.limit))
}

fn parse_search_query(query: &str) -> ApiResult<String> {
    let encoded = query.strip_prefix("q=")
        .filter(|encoded| !encoded.is_empty() && encoded.len() <= 1200
            && !encoded.contains(['&', '=']))
        .ok_or_else(|| ApiError::new(400, "invalid_query"))?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut offset = 0;
    while offset < bytes.len() {
        match bytes[offset] {
            b'+' => decoded.push(b' '),
            b'%' => {
                let encoded_byte = bytes.get(offset + 1..offset + 3)
                    .and_then(|hex| std::str::from_utf8(hex).ok())
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                    .ok_or_else(|| ApiError::new(400, "invalid_query"))?;
                decoded.push(encoded_byte);
                offset += 2;
            }
            byte => decoded.push(byte),
        }
        offset += 1;
    }
    let decoded = String::from_utf8(decoded).map_err(|_| ApiError::new(400, "invalid_query"))?;
    if decoded.trim().is_empty() || decoded.chars().count() > 100 || decoded.chars().any(char::is_control) {
        return Err(ApiError::new(400, "invalid_query"));
    }
    Ok(decoded)
}

fn parse_message_query(
    query: &str,
    allow_before: bool,
    allow_limit: bool,
) -> ApiResult<MessageQuery> {
    let mut since_id = None;
    let mut before_id = None;
    let mut limit = None;
    if !query.is_empty() {
        for field in query.split('&') {
            let (key, value) = field
                .split_once('=')
                .ok_or_else(|| ApiError::new(400, "invalid_query"))?;
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(ApiError::new(400, "invalid_query"));
            }
            let number = value
                .parse::<i64>()
                .map_err(|_| ApiError::new(400, "invalid_query"))?;
            match key {
                "since_id" if since_id.is_none() => since_id = Some(number),
                "before_id" if allow_before && before_id.is_none() && number > 0 => {
                    before_id = Some(number);
                }
                "limit" if allow_limit && limit.is_none() && number > 0 => {
                    limit = Some(number);
                }
                _ => return Err(ApiError::new(400, "invalid_query")),
            }
        }
    }
    Ok(MessageQuery {
        since_id: since_id.unwrap_or(0),
        before_id,
        limit: limit.unwrap_or(100),
        latest: before_id.is_some() || since_id.is_none(),
    })
}

fn display_name(role: &str) -> &str {
    match role {
        "pm" => "Muse",
        "dev" => "小怪兽",
        "qa" => "零",
        "ops" => "守岸人",
        "human" => "tang",
        "system" => "系统通知",
        _ => "未知成员",
    }
}

fn make_header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid static response header")
}

fn add_headers<Reader: Read>(response: &mut Response<Reader>) {
    response.add_header(make_header("Cache-Control", "no-store"));
    add_security_headers(response);
}

fn add_security_headers<Reader: Read>(response: &mut Response<Reader>) {
    response.add_header(make_header("X-Content-Type-Options", "nosniff"));
    response.add_header(make_header("X-Frame-Options", "DENY"));
    response.add_header(make_header("Referrer-Policy", "no-referrer"));
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use super::{parse_query, rate_limit_allows, weekly_admin_role_at};

    #[test]
    fn rate_window_expires_individual_posts_at_sixty_seconds() {
        let start = Instant::now();
        let mut recent: VecDeque<Instant> = (0..10)
            .map(|offset| start + Duration::from_secs(offset))
            .collect();
        assert!(!rate_limit_allows(&mut recent, start + Duration::from_secs(59)));
        assert_eq!(recent.len(), 10);
        assert!(rate_limit_allows(&mut recent, start + Duration::from_secs(60)));
        assert_eq!(recent.len(), 9);
        recent.push_back(start + Duration::from_secs(60));
        assert!(!rate_limit_allows(&mut recent, start + Duration::from_secs(60)));
        assert!(rate_limit_allows(&mut recent, start + Duration::from_secs(61)));
        assert!(rate_limit_allows(&mut recent, start + Duration::from_secs(120)));
        assert!(recent.is_empty());
    }

    #[test]
    fn query_bounds_and_duplicates_are_validated() {
        assert_eq!(parse_query("", true).ok(), Some((0, 100)));
        assert_eq!(
            parse_query("since_id=12&limit=200", true).ok(),
            Some((12, 200))
        );
        for query in [
            "since_id=-1",
            "since_id=1&since_id=2",
            "limit=0",
            "limit=-1",
            "limit=9223372036854775808",
            "limit=1&limit=2",
            "since_id=9223372036854775808",
            "unexpected=1",
        ] {
            assert!(parse_query(query, true).is_err(), "{query}");
        }
        assert!(parse_query("limit=1", false).is_err());
    }

    #[test]
    fn weekly_admin_role_rotates_by_iso_week_number_modulo_four() {
        let cases = [
            (1_609_372_800, "dev"),
            (1_609_718_400, "dev"),
            (1_610_323_200, "qa"),
            (1_610_928_000, "ops"),
            (1_611_532_800, "pm"),
        ];
        for (unix_seconds, expected) in cases {
            assert_eq!(weekly_admin_role_at(unix_seconds), expected);
        }
    }
}
