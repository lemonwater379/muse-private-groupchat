use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const MAX_AVATAR_BYTES: usize = 512 * 1024;

pub(crate) struct Avatar {
    pub(crate) mime_type: String,
    pub(crate) data: Vec<u8>,
    pub(crate) version: i64,
}

pub(crate) fn validated_mime(content_type: Option<&str>, data: &[u8]) -> Option<&'static str> {
    let content_type = content_type?.split(';').next()?.trim();
    if content_type.eq_ignore_ascii_case("image/png") && data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if content_type.eq_ignore_ascii_case("image/jpeg") && data.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if content_type.eq_ignore_ascii_case("image/webp")
        && data.starts_with(b"RIFF")
        && data.get(8..12) == Some(b"WEBP")
    {
        Some("image/webp")
    } else {
        None
    }
}

pub(crate) fn metadata(connection: &Connection, role: &str) -> rusqlite::Result<Value> {
    let (version, present) = connection
        .query_row(
            "SELECT version, data IS NOT NULL FROM avatars WHERE role = ?1",
            [role],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .unwrap_or((0, false));
    Ok(json!({
        "role": role,
        "avatar_url": present.then(|| format!("/api/avatars/{role}")),
        "avatar_version": version,
    }))
}

pub(crate) fn load(connection: &Connection, role: &str) -> rusqlite::Result<Option<Avatar>> {
    connection
        .query_row(
            "SELECT mime_type, data, version FROM avatars WHERE role = ?1 AND data IS NOT NULL",
            [role],
            |row| Ok(Avatar {
                mime_type: row.get(0)?,
                data: row.get(1)?,
                version: row.get(2)?,
            }),
        )
        .optional()
}

pub(crate) fn write(
    connection: &Connection,
    role: &str,
    mime_type: Option<&str>,
    data: Option<&[u8]>,
    timestamp: &str,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO avatars(role, mime_type, data, version, updated_at)
         VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT(role) DO UPDATE SET mime_type = excluded.mime_type, data = excluded.data,
             version = avatars.version + 1, updated_at = excluded.updated_at
         RETURNING version",
        params![role, mime_type, data, timestamp],
        |row| row.get(0),
    )
}
