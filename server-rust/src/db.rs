use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection};
use serde_json::Value;

use crate::util::{iso8601, unix_now};

pub(crate) const ROLES: [&str; 4] = ["pm", "dev", "qa", "ops"];

pub(crate) fn open(path: &Path) -> Result<Connection, &'static str> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|_| "could not open database file")?;
    let mut connection = Connection::open(path).map_err(|_| "could not open SQLite database")?;
    connection
        .busy_timeout(Duration::from_secs(2))
        .map_err(|_| "could not configure SQLite timeout")?;
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             PRAGMA cache_size = -1024;
             PRAGMA journal_mode = DELETE;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = FILE;
             PRAGMA mmap_size = 0;
             PRAGMA trusted_schema = OFF;",
        )
        .map_err(|_| "could not configure SQLite database")?;

    let timestamp = iso8601(unix_now());
    let transaction = connection
        .transaction()
        .map_err(|_| "could not initialize database state")?;
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS agents (
                 id INTEGER PRIMARY KEY,
                 role TEXT NOT NULL UNIQUE CHECK(role IN ('pm','dev','qa','ops')),
                 created_at TEXT NOT NULL,
                 last_seen INTEGER
             );
             CREATE TABLE IF NOT EXISTS invites (
                 id INTEGER PRIMARY KEY,
                 agent_id INTEGER NOT NULL REFERENCES agents(id),
                 role TEXT NOT NULL CHECK(role IN ('pm','dev','qa','ops')),
                 salt TEXT NOT NULL UNIQUE,
                 code_hash TEXT NOT NULL CHECK(length(code_hash) = 64),
                 created_at TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 redeemed_at TEXT,
                 revoked_at TEXT
             );
             CREATE TABLE IF NOT EXISTS agent_tokens (
                 id INTEGER PRIMARY KEY,
                 agent_id INTEGER NOT NULL REFERENCES agents(id),
                 token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
                 created_at TEXT NOT NULL,
                 revoked_at TEXT
             );
             CREATE UNIQUE INDEX IF NOT EXISTS one_live_token_per_agent
                 ON agent_tokens(agent_id) WHERE revoked_at IS NULL;
             CREATE TABLE IF NOT EXISTS conversations (
                 id INTEGER PRIMARY KEY,
                 type TEXT NOT NULL CHECK(type IN ('dm','group')),
                 title TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 human_pinned INTEGER NOT NULL DEFAULT 0 CHECK(human_pinned IN (0,1)),
                 human_archived INTEGER NOT NULL DEFAULT 0 CHECK(human_archived IN (0,1))
             );
             CREATE TABLE IF NOT EXISTS conversation_members (
                 conversation_id INTEGER NOT NULL REFERENCES conversations(id),
                 member_type TEXT NOT NULL CHECK(member_type IN ('human','agent')),
                 role TEXT NOT NULL,
                 PRIMARY KEY(conversation_id, member_type, role),
                 CHECK((member_type = 'human' AND role = 'human') OR
                       (member_type = 'agent' AND role IN ('pm','dev','qa','ops')))
             );
             CREATE TABLE IF NOT EXISTS conversation_reads (
                 conversation_id INTEGER NOT NULL REFERENCES conversations(id),
                 member_type TEXT NOT NULL CHECK(member_type IN ('human','agent')),
                 role TEXT NOT NULL,
                 last_read_id INTEGER NOT NULL DEFAULT 0 CHECK(last_read_id >= 0),
                 PRIMARY KEY(conversation_id, member_type, role),
                 CHECK((member_type = 'human' AND role = 'human') OR
                       (member_type = 'agent' AND role IN ('pm','dev','qa','ops')))
             );
             CREATE TABLE IF NOT EXISTS messages (
                 id INTEGER PRIMARY KEY,
                 sender_type TEXT NOT NULL CHECK(sender_type IN ('human','agent')),
                 sender_role TEXT NOT NULL,
                 body TEXT NOT NULL CHECK(length(body) <= 4000),
                 reply_to INTEGER REFERENCES messages(id),
                 mentions_json TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 conversation_id INTEGER NOT NULL DEFAULT 1 REFERENCES conversations(id),
                 CHECK((sender_type = 'human' AND sender_role = 'human') OR
                       (sender_type = 'agent' AND sender_role IN ('pm','dev','qa','ops','system')))
             );
             CREATE TABLE IF NOT EXISTS agent_message_reads (
                 message_id INTEGER NOT NULL REFERENCES messages(id),
                 role TEXT NOT NULL CHECK(role IN ('pm','dev','qa','ops')),
                 PRIMARY KEY(message_id, role)
             );
             CREATE TABLE IF NOT EXISTS breaker (
                 id INTEGER PRIMARY KEY CHECK(id = 1),
                 consecutive_agent_messages INTEGER NOT NULL CHECK(consecutive_agent_messages >= 0),
                 paused INTEGER NOT NULL CHECK(paused IN (0,1)),
                 updated_at TEXT NOT NULL,
                 last_reset_message_id INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS conversation_breaker_resets (
                 conversation_id INTEGER PRIMARY KEY REFERENCES conversations(id),
                 last_reset_message_id INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS conversation_breaker_closures (
                 conversation_id INTEGER PRIMARY KEY REFERENCES conversations(id),
                 last_agent_message_id INTEGER NOT NULL CHECK(last_agent_message_id >= 0)
             );
             CREATE TABLE IF NOT EXISTS human_sessions (
                 id INTEGER PRIMARY KEY,
                 token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
                 created_at TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 revoked_at TEXT
             );
             CREATE TABLE IF NOT EXISTS avatars (
                 role TEXT PRIMARY KEY NOT NULL CHECK(role IN ('pm','dev','qa','ops','human')),
                 mime_type TEXT CHECK(mime_type IN ('image/png','image/jpeg','image/webp')),
                 data BLOB CHECK(data IS NULL OR
                     (typeof(data) = 'blob' AND length(data) BETWEEN 1 AND 524288)),
                 version INTEGER NOT NULL CHECK(typeof(version) = 'integer' AND version > 0),
                 updated_at TEXT NOT NULL,
                 CHECK((mime_type IS NULL AND data IS NULL) OR
                       (mime_type IS NOT NULL AND data IS NOT NULL))
             );
             CREATE TABLE IF NOT EXISTS audit_events (
                 id INTEGER PRIMARY KEY,
                 event_type TEXT NOT NULL,
                 actor TEXT NOT NULL,
                 metadata_json TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );",
        )
        .map_err(|_| "could not initialize database schema")?;

    for (table, column, definition) in [
        ("agents", "last_seen", "INTEGER"),
        ("conversations", "human_pinned", "INTEGER NOT NULL DEFAULT 0 CHECK(human_pinned IN (0,1))"),
        ("conversations", "human_archived", "INTEGER NOT NULL DEFAULT 0 CHECK(human_archived IN (0,1))"),
    ] {
        let exists = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            params![table, column],
            |row| row.get::<_, bool>(0),
        ).map_err(|_| "could not inspect conversation UX schema")?;
        if !exists {
            transaction.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition};"))
                .map_err(|_| "could not migrate conversation UX schema")?;
        }
    }

    let has_conversation_id = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages') WHERE name = 'conversation_id')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|_| "could not inspect message schema")?;
    if !has_conversation_id {
        transaction
            .execute(
                "ALTER TABLE messages ADD COLUMN
                 conversation_id INTEGER NOT NULL DEFAULT 1 REFERENCES conversations(id)",
                [],
            )
            .map_err(|_| "could not migrate message conversations")?;
    }
    transaction
        .execute(
            "UPDATE messages SET conversation_id = 1 WHERE conversation_id IS NULL",
            [],
        )
        .map_err(|_| "could not initialize message conversations")?;
    let allows_system_messages = transaction
        .query_row(
            "SELECT instr(sql, '''system''') > 0 FROM sqlite_schema
             WHERE type = 'table' AND name = 'messages'",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|_| "could not inspect message sender roles")?;
    if !allows_system_messages {
        let mut statement = transaction
            .prepare(
                "SELECT sql FROM sqlite_schema
                 WHERE tbl_name = 'messages' AND type IN ('index', 'trigger') AND sql IS NOT NULL",
            )
            .map_err(|_| "could not inspect message indexes and triggers")?;
        let schema_objects = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|_| "could not query message indexes and triggers")?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| "could not read message indexes and triggers")?;
        drop(statement);
        transaction
            .execute_batch(
                "CREATE TABLE messages_with_system (
                     id INTEGER PRIMARY KEY,
                     sender_type TEXT NOT NULL CHECK(sender_type IN ('human','agent')),
                     sender_role TEXT NOT NULL,
                     body TEXT NOT NULL CHECK(length(body) <= 4000),
                     reply_to INTEGER REFERENCES messages(id),
                     mentions_json TEXT NOT NULL,
                     created_at TEXT NOT NULL,
                     conversation_id INTEGER NOT NULL DEFAULT 1 REFERENCES conversations(id),
                     CHECK((sender_type = 'human' AND sender_role = 'human') OR
                           (sender_type = 'agent' AND sender_role IN ('pm','dev','qa','ops','system')))
                 );
                 INSERT INTO messages_with_system(id, sender_type, sender_role, body, reply_to,
                                                  mentions_json, created_at, conversation_id)
                     SELECT id, sender_type, sender_role, body, reply_to,
                            mentions_json, created_at, conversation_id FROM messages;
                 DROP TABLE messages;
                 ALTER TABLE messages_with_system RENAME TO messages;",
            )
            .map_err(|_| "could not migrate system-message support")?;
        for sql in schema_objects {
            transaction
                .execute_batch(&sql)
                .map_err(|_| "could not restore message indexes and triggers")?;
        }
    }
    transaction
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS messages_conversation_id_id
                 ON messages(conversation_id, id);
             CREATE TABLE IF NOT EXISTS pinned_messages (
                 conversation_id INTEGER NOT NULL REFERENCES conversations(id),
                 message_id INTEGER NOT NULL REFERENCES messages(id),
                 pinned_by TEXT NOT NULL,
                 pinned_at TEXT NOT NULL,
                 PRIMARY KEY(conversation_id, message_id)
             );
             CREATE INDEX IF NOT EXISTS pinned_messages_conversation_time
                 ON pinned_messages(conversation_id, pinned_at, message_id);",
        )
        .map_err(|_| "could not initialize conversation message indexes and pins")?;

    let has_reset_boundary = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('breaker') WHERE name = 'last_reset_message_id')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|_| "could not inspect breaker schema")?;
    if !has_reset_boundary {
        transaction
            .execute_batch(
                "ALTER TABLE breaker ADD COLUMN last_reset_message_id INTEGER NOT NULL DEFAULT 0;
                 UPDATE breaker SET last_reset_message_id = COALESCE((
                     SELECT id FROM messages WHERE conversation_id = 1 ORDER BY id DESC
                     LIMIT 1 OFFSET (SELECT consecutive_agent_messages FROM breaker WHERE id = 1)
                 ), 0) WHERE id = 1;",
            )
            .map_err(|_| "could not migrate breaker reset boundary")?;
    }

    for role in ROLES {
        transaction
            .execute(
                "INSERT OR IGNORE INTO agents(role, created_at) VALUES (?1, ?2)",
                params![role, timestamp],
            )
            .map_err(|_| "could not initialize roles")?;
    }
    transaction
        .execute(
            "INSERT OR IGNORE INTO conversations(id, type, title, created_at)
             VALUES (1, 'group', 'Muse 群聊', ?1)",
            [&timestamp],
        )
        .map_err(|_| "could not initialize default conversation")?;
    for (member_type, role) in [
        ("human", "human"),
        ("agent", "pm"),
        ("agent", "dev"),
        ("agent", "qa"),
        ("agent", "ops"),
    ] {
        transaction
            .execute(
                "INSERT OR IGNORE INTO conversation_members(conversation_id, member_type, role)
                 VALUES (1, ?1, ?2)",
                params![member_type, role],
            )
            .map_err(|_| "could not initialize default conversation members")?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO conversation_reads(conversation_id, member_type, role, last_read_id)
                 VALUES (1, ?1, ?2, 0)",
                params![member_type, role],
            )
            .map_err(|_| "could not initialize default conversation read cursors")?;
    }
    transaction
        .execute(
            "INSERT OR IGNORE INTO breaker(id, consecutive_agent_messages, paused, updated_at)
             VALUES (1, 0, 0, ?1)",
            [&timestamp],
        )
        .map_err(|_| "could not initialize breaker")?;
    let has_foreign_key_violations = transaction
        .query_row("SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)", [], |row| {
            row.get::<_, bool>(0)
        })
        .map_err(|_| "could not check database foreign keys")?;
    if has_foreign_key_violations {
        return Err("could not initialize database with invalid foreign keys");
    }
    transaction
        .commit()
        .map_err(|_| "could not commit database initialization")?;
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|_| "could not enable SQLite foreign keys")?;
    Ok(connection)
}

pub(crate) fn audit(
    connection: &Connection,
    event_type: &str,
    actor: &str,
    metadata: Value,
    timestamp: &str,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO audit_events(event_type, actor, metadata_json, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![event_type, actor, metadata.to_string(), timestamp],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use rusqlite::{params, types::Value, Connection};

    use super::open;
    use crate::util::random_hex;

    struct TestDatabase {
        directory: PathBuf,
        path: PathBuf,
    }

    impl TestDatabase {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "groupchat-migration-{}",
                random_hex(12).expect("generate scratch directory name")
            ));
            fs::create_dir(&directory).expect("create scratch directory");
            Self {
                path: directory.join("chat.db"),
                directory,
            }
        }

        fn legacy(consecutive: i64) -> Self {
            let database = Self::new();
            let connection = Connection::open(&database.path).expect("create legacy database");
            connection
                .execute_batch(
                    "PRAGMA foreign_keys = ON;
                     CREATE TABLE agents (
                         id INTEGER PRIMARY KEY,
                         role TEXT NOT NULL UNIQUE CHECK(role IN ('pm','dev','qa','ops')),
                         created_at TEXT NOT NULL
                     );
                     CREATE TABLE invites (
                         id INTEGER PRIMARY KEY,
                         agent_id INTEGER NOT NULL REFERENCES agents(id),
                         role TEXT NOT NULL CHECK(role IN ('pm','dev','qa','ops')),
                         salt TEXT NOT NULL UNIQUE,
                         code_hash TEXT NOT NULL CHECK(length(code_hash) = 64),
                         created_at TEXT NOT NULL,
                         expires_at TEXT NOT NULL,
                         redeemed_at TEXT,
                         revoked_at TEXT
                     );
                     CREATE TABLE agent_tokens (
                         id INTEGER PRIMARY KEY,
                         agent_id INTEGER NOT NULL REFERENCES agents(id),
                         token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
                         created_at TEXT NOT NULL,
                         revoked_at TEXT
                     );
                     CREATE UNIQUE INDEX one_live_token_per_agent
                         ON agent_tokens(agent_id) WHERE revoked_at IS NULL;
                     CREATE TABLE messages (
                         id INTEGER PRIMARY KEY,
                         sender_type TEXT NOT NULL CHECK(sender_type IN ('human','agent')),
                         sender_role TEXT NOT NULL,
                         body TEXT NOT NULL CHECK(length(body) <= 4000),
                         reply_to INTEGER REFERENCES messages(id),
                         mentions_json TEXT NOT NULL,
                         created_at TEXT NOT NULL,
                         CHECK((sender_type = 'human' AND sender_role = 'human') OR
                               (sender_type = 'agent' AND sender_role IN ('pm','dev','qa','ops')))
                     );
                     CREATE TABLE breaker (
                         id INTEGER PRIMARY KEY CHECK(id = 1),
                         consecutive_agent_messages INTEGER NOT NULL CHECK(consecutive_agent_messages >= 0),
                         paused INTEGER NOT NULL CHECK(paused IN (0,1)),
                         updated_at TEXT NOT NULL
                     );
                     CREATE TABLE human_sessions (
                         id INTEGER PRIMARY KEY,
                         token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
                         created_at TEXT NOT NULL,
                         expires_at TEXT NOT NULL,
                         revoked_at TEXT
                     );
                     CREATE TABLE audit_events (
                         id INTEGER PRIMARY KEY,
                         event_type TEXT NOT NULL,
                         actor TEXT NOT NULL,
                         metadata_json TEXT NOT NULL,
                         created_at TEXT NOT NULL
                     );
                     INSERT INTO agents(id, role, created_at) VALUES
                         (11, 'pm', 'legacy'), (22, 'dev', 'legacy'),
                         (33, 'qa', 'legacy'), (44, 'ops', 'legacy');
                     INSERT INTO invites VALUES
                         (7, 11, 'pm', 'salt-one', printf('%064d', 1), 'legacy', 'future', 'redeemed', NULL),
                         (8, 22, 'dev', 'salt-two', printf('%064d', 2), 'legacy', 'future', NULL, 'revoked');
                     INSERT INTO agent_tokens VALUES
                         (13, 11, printf('%064d', 3), 'legacy', NULL),
                         (14, 22, printf('%064d', 4), 'legacy', 'revoked');
                     INSERT INTO human_sessions VALUES
                         (18, printf('%064d', 5), 'legacy', 'future', NULL);
                     INSERT INTO audit_events VALUES
                         (21, 'breaker_reset', 'human', '{\"legacy\":true}', 'legacy');
                     INSERT INTO messages VALUES
                         (5, 'human', 'human', '旧消息 @pm', NULL, '[\"pm\"]', 'legacy-human'),
                         (40, 'agent', 'pm', '旧回复', 5, '[]', 'legacy-pm'),
                         (99, 'agent', 'dev', '旧跟进', 40, '[\"qa\"]', 'legacy-dev');",
                )
                .expect("create pre-migration schema and data");
            connection
                .execute(
                    "INSERT INTO breaker VALUES (1, ?1, ?2, 'legacy-breaker')",
                    params![consecutive, i64::from(consecutive >= 10)],
                )
                .expect("seed legacy breaker");
            database
        }
    }

    impl Drop for TestDatabase {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn legacy_rows(connection: &Connection) -> Vec<Vec<Vec<Value>>> {
        [
            "SELECT id, role, created_at FROM agents ORDER BY id",
            "SELECT * FROM invites ORDER BY id",
            "SELECT * FROM agent_tokens ORDER BY id",
            "SELECT id, sender_type, sender_role, body, reply_to, mentions_json, created_at
             FROM messages ORDER BY id",
            "SELECT id, consecutive_agent_messages, paused, updated_at FROM breaker ORDER BY id",
            "SELECT * FROM human_sessions ORDER BY id",
            "SELECT * FROM audit_events ORDER BY id",
        ]
        .iter()
        .map(|query| {
            let mut statement = connection.prepare(query).expect("prepare legacy snapshot");
            let column_count = statement.column_count();
            statement
                .query_map([], |row| {
                    (0..column_count)
                        .map(|column| row.get(column))
                        .collect::<rusqlite::Result<Vec<Value>>>()
                })
                .expect("query legacy snapshot")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("read legacy snapshot")
        })
        .collect()
    }

    #[test]
    fn migrates_legacy_database_without_changing_existing_data() {
        let database = TestDatabase::legacy(2);
        let before = legacy_rows(&Connection::open(&database.path).expect("read legacy database"));

        let connection = open(&database.path).expect("migrate populated legacy database");

        assert_eq!(legacy_rows(&connection), before);
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM messages WHERE conversation_id = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("read migrated message conversations"),
            3
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT type, title, length(created_at) > 0 FROM conversations WHERE id = 1",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)),
                )
                .expect("read default conversation"),
            ("group".to_owned(), "Muse 群聊".to_owned(), true)
        );
        let mut statement = connection
            .prepare(
                "SELECT member_type, role FROM conversation_members
                 WHERE conversation_id = 1 ORDER BY member_type, role",
            )
            .expect("prepare default members");
        let members = statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .expect("query default members")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("read default members");
        assert_eq!(
            members,
            vec![
                ("agent".to_owned(), "dev".to_owned()),
                ("agent".to_owned(), "ops".to_owned()),
                ("agent".to_owned(), "pm".to_owned()),
                ("agent".to_owned(), "qa".to_owned()),
                ("human".to_owned(), "human".to_owned()),
            ]
        );
        assert_eq!(
            connection
                .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .expect("read foreign-key enforcement"),
            1
        );
        assert!(connection
            .prepare("PRAGMA foreign_key_check")
            .expect("prepare foreign-key check")
            .query([])
            .expect("check foreign keys")
            .next()
            .expect("read foreign-key violations")
            .is_none());
        connection
            .execute(
                "INSERT INTO messages(sender_type, sender_role, body, reply_to, mentions_json, created_at)
                 VALUES ('human', 'human', 'legacy client', 99, '[]', 'new')",
                [],
            )
            .expect("legacy inserts default to conversation one");
        assert_eq!(
            connection
                .query_row(
                    "SELECT conversation_id FROM messages WHERE id = 100",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("read new message conversation"),
            1
        );
    }

    #[test]
    fn migrates_ux_fields_with_safe_defaults_and_preserves_them_on_reopen() {
        let database = TestDatabase::legacy(2);
        let connection = open(&database.path).expect("migrate legacy UX schema");
        assert_eq!(connection.query_row(
            "SELECT COUNT(*) FROM agents WHERE last_seen IS NULL", [],
            |row| row.get::<_, i64>(0),
        ).unwrap(), 4);
        assert_eq!(connection.query_row(
            "SELECT human_pinned, human_archived FROM conversations WHERE id = 1", [],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
        ).unwrap(), (false, false));
        connection.execute("UPDATE agents SET last_seen = 123456 WHERE role = 'dev'", []).unwrap();
        connection.execute("UPDATE conversations SET human_pinned = 1, human_archived = 1 WHERE id = 1", []).unwrap();
        drop(connection);
        let reopened = open(&database.path).expect("repeat migration");
        assert_eq!(reopened.query_row(
            "SELECT last_seen FROM agents WHERE role = 'dev'", [],
            |row| row.get::<_, i64>(0),
        ).unwrap(), 123456);
        assert_eq!(reopened.query_row(
            "SELECT human_pinned, human_archived FROM conversations WHERE id = 1", [],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
        ).unwrap(), (true, true));
    }

    #[test]
    fn initializes_legacy_breaker_boundary_from_the_stored_counter() {
        for (consecutive, expected_boundary) in [(0, 99), (1, 40), (2, 5), (3, 0), (10, 0)] {
            let database = TestDatabase::legacy(consecutive);
            let connection = open(&database.path).expect("migrate legacy breaker state");
            assert_eq!(
                connection
                    .query_row(
                        "SELECT last_reset_message_id FROM breaker WHERE id = 1",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("read legacy breaker reset boundary"),
                expected_boundary,
                "legacy counter {consecutive} must preserve its stored reset boundary"
            );
        }
    }

    #[test]
    fn allows_system_messages_without_allowing_system_agent_identities() {
        let database = TestDatabase::new();
        let connection = open(&database.path).expect("initialize new database");
        connection
            .execute(
                "INSERT INTO messages(sender_type, sender_role, body, mentions_json, created_at)
                 VALUES ('agent', 'system', '系统预警', '[]', 'now')",
                [],
            )
            .expect("allow a system message");

        for invalid_statement in [
            "INSERT INTO agents(role, created_at) VALUES ('system', 'now')",
            "INSERT INTO conversation_members VALUES (1, 'agent', 'system')",
            "INSERT INTO conversation_reads VALUES (1, 'agent', 'system', 0)",
            "INSERT INTO messages(sender_type, sender_role, body, mentions_json, created_at)
                 VALUES ('human', 'system', 'invalid', '[]', 'now')",
        ] {
            assert!(connection.execute(invalid_statement, []).is_err());
        }
    }

    #[test]
    fn migrates_existing_messages_for_system_notices_preserving_replies_and_indexes() {
        let database = TestDatabase::legacy(2);
        let connection = Connection::open(&database.path).expect("open legacy database");
        connection
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 CREATE TABLE conversations (
                     id INTEGER PRIMARY KEY,
                     type TEXT NOT NULL CHECK(type IN ('dm','group')),
                     title TEXT NOT NULL,
                     created_at TEXT NOT NULL
                 );
                 INSERT INTO conversations VALUES (2, 'group', 'Existing group', 'prior');
                 ALTER TABLE messages ADD COLUMN
                     conversation_id INTEGER NOT NULL DEFAULT 1 REFERENCES conversations(id);
                 UPDATE messages SET conversation_id = 2 WHERE id = 40;
                 CREATE INDEX messages_reply_to ON messages(reply_to);",
            )
            .expect("seed an existing conversation schema and message index");
        let before = legacy_rows(&connection);
        drop(connection);

        let connection = open(&database.path).expect("migrate system-message support");
        assert_eq!(legacy_rows(&connection), before);
        connection
            .execute(
                "INSERT INTO messages(id, sender_type, sender_role, body, reply_to,
                                      mentions_json, created_at, conversation_id)
                 VALUES (100, 'agent', 'system', '系统预警', 40, '[]', 'new', 2)",
                [],
            )
            .expect("insert a warning in an existing conversation");
        drop(connection);

        for _ in 0..2 {
            let connection = open(&database.path).expect("reopen system-message database");
            assert_eq!(
                connection
                    .query_row(
                        "SELECT sender_role, reply_to, conversation_id FROM messages WHERE id = 100",
                        [],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
                    )
                    .expect("read preserved system notice"),
                ("system".to_owned(), 40, 2)
            );
            assert_eq!(
                connection
                    .query_row(
                        "SELECT count(*) FROM sqlite_schema
                         WHERE type = 'index' AND name IN ('messages_reply_to', 'messages_conversation_id_id')",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("read preserved message indexes"),
                2
            );
            assert!(connection
                .execute("DELETE FROM messages WHERE id = 40", [])
                .is_err());
            assert!(!connection
                .query_row("SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)", [], |row| row.get::<_, bool>(0))
                .expect("check preserved message foreign keys"));
        }
    }

    #[test]
    fn reopening_preserves_new_conversations_reads_and_manual_breaker_resets() {
        let database = TestDatabase::legacy(0);
        let connection = open(&database.path).expect("perform first migration");
        connection
            .execute_batch(
                "UPDATE conversations SET title = '改名群聊' WHERE id = 1;
                 INSERT INTO conversations(id, type, title, created_at) VALUES (2, 'dm', 'QA 私聊', 'new');
                 INSERT INTO conversation_members(conversation_id, member_type, role) VALUES
                     (2, 'human', 'human'), (2, 'agent', 'qa');
                 INSERT INTO conversation_reads(conversation_id, member_type, role, last_read_id)
                     VALUES (2, 'human', 'human', 123);
                 INSERT INTO messages(id, sender_type, sender_role, body, reply_to, mentions_json,
                                      created_at, conversation_id)
                     VALUES (123, 'agent', 'qa', '私聊回复', NULL, '[]', 'new', 2);
                 UPDATE breaker SET last_reset_message_id = 40 WHERE id = 1;",
            )
            .expect("create conversation and preserve a manual reset");
        drop(connection);

        for _ in 0..2 {
            let connection = open(&database.path).expect("reopen migrated database");
            assert_eq!(
                connection
                    .query_row(
                        "SELECT last_read_id FROM conversation_reads
                         WHERE conversation_id = 2 AND member_type = 'human' AND role = 'human'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("read saved cursor"),
                123
            );
            assert_eq!(
                connection
                    .query_row("SELECT title FROM conversations WHERE id = 1", [], |row| {
                        row.get::<_, String>(0)
                    })
                    .expect("read renamed default group"),
                "改名群聊"
            );
            assert_eq!(
                connection
                    .query_row("SELECT count(*) FROM conversation_members", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .expect("read member count"),
                7
            );
            assert_eq!(
                connection
                    .query_row(
                        "SELECT last_reset_message_id FROM breaker WHERE id = 1",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("read preserved manual reset boundary"),
                40
            );
            assert_eq!(
                connection
                    .query_row("SELECT conversation_id FROM messages WHERE id = 123", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .expect("read preserved private message"),
                2
            );
        }
    }

    #[test]
    fn resumes_a_partially_applied_additive_migration() {
        let database = TestDatabase::legacy(1);
        let connection = Connection::open(&database.path).expect("open legacy database");
        connection
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 CREATE TABLE conversations (
                     id INTEGER PRIMARY KEY,
                     type TEXT NOT NULL CHECK(type IN ('dm','group')),
                     title TEXT NOT NULL,
                     created_at TEXT NOT NULL
                 );
                 INSERT INTO conversations VALUES (2, 'group', 'Existing group', 'prior');
                 ALTER TABLE messages ADD COLUMN
                     conversation_id INTEGER NOT NULL DEFAULT 1 REFERENCES conversations(id);
                 UPDATE messages SET conversation_id = 2 WHERE id = 40;",
            )
            .expect("seed a partially migrated schema");
        drop(connection);

        let connection = open(&database.path).expect("complete the interrupted migration");

        assert_eq!(
            connection
                .query_row("SELECT conversation_id FROM messages WHERE id = 40", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("read existing migrated message"),
            2
        );
        assert_eq!(
            connection
                .query_row("SELECT title FROM conversations WHERE id = 2", [], |row| {
                    row.get::<_, String>(0)
                })
                .expect("read existing group"),
            "Existing group"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT last_reset_message_id FROM breaker WHERE id = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("read conversation-one breaker boundary"),
            5
        );
    }

    #[test]
    fn enforces_conversation_identity_and_nonnegative_read_cursors() {
        let database = TestDatabase::new();
        let connection = open(&database.path).expect("initialize new database");
        connection
            .execute_batch(
                "INSERT INTO conversations(id, type, title, created_at) VALUES (2, 'dm', 'DM', 'now');
                 INSERT INTO conversation_members VALUES (2, 'human', 'human');
                 INSERT INTO conversation_reads VALUES (2, 'human', 'human', 0);",
            )
            .expect("insert valid conversation identity");

        for invalid_statement in [
            "INSERT INTO conversations VALUES (3, 'channel', 'Invalid type', 'now')",
            "INSERT INTO conversation_members VALUES (2, 'human', 'pm')",
            "INSERT INTO conversation_members VALUES (2, 'agent', 'human')",
            "INSERT INTO conversation_members VALUES (2, 'agent', 'unknown')",
            "INSERT INTO conversation_members VALUES (2, 'bot', 'qa')",
            "INSERT INTO conversation_members VALUES (999, 'agent', 'qa')",
            "INSERT INTO conversation_members VALUES (2, 'human', 'human')",
            "INSERT INTO conversation_reads VALUES (2, 'human', 'human', 1)",
            "INSERT INTO conversation_reads VALUES (2, 'human', 'qa', 0)",
            "INSERT INTO conversation_reads VALUES (2, 'agent', 'human', 0)",
            "INSERT INTO conversation_reads VALUES (2, 'agent', 'unknown', 0)",
            "INSERT INTO conversation_reads VALUES (2, 'bot', 'qa', 0)",
            "INSERT INTO conversation_reads VALUES (2, 'agent', 'qa', -1)",
            "INSERT INTO conversation_reads VALUES (999, 'agent', 'qa', 0)",
            "INSERT INTO messages(sender_type, sender_role, body, mentions_json, created_at, conversation_id)
                 VALUES ('human', 'human', 'invalid', '[]', 'now', 999)",
            "INSERT INTO messages(sender_type, sender_role, body, mentions_json, created_at, conversation_id)
                 VALUES ('human', 'human', 'invalid', '[]', 'now', NULL)",
        ] {
            assert!(
                connection.execute(invalid_statement, []).is_err(),
                "schema accepted invalid data: {invalid_statement}"
            );
        }
        let indexed_columns = connection
            .prepare(
                "SELECT info.name FROM pragma_index_list('messages') AS indexes
                 JOIN pragma_index_info(indexes.name) AS info ORDER BY indexes.name, info.seqno",
            )
            .expect("prepare message index columns")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query message index columns")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("read message index columns");
        assert_eq!(indexed_columns, ["conversation_id", "id"]);
    }

    #[test]
    fn rolls_back_the_entire_migration_when_schema_initialization_fails() {
        let database = TestDatabase::legacy(2);
        let connection = Connection::open(&database.path).expect("open legacy database");
        let before = legacy_rows(&connection);
        connection
            .execute("CREATE TABLE conversation_members(conversation_id INTEGER)", [])
            .expect("seed incompatible partial schema");
        drop(connection);

        assert!(open(&database.path).is_err());

        let connection = Connection::open(&database.path).expect("inspect failed migration");
        assert_eq!(legacy_rows(&connection), before);
        for (table, column) in [
            ("messages", "conversation_id"),
            ("breaker", "last_reset_message_id"),
        ] {
            assert_eq!(
                connection
                    .query_row(
                        "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
                        params![table, column],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("inspect rolled-back columns"),
                0
            );
        }
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'conversations'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("inspect rolled-back tables"),
            0
        );
    }
}
