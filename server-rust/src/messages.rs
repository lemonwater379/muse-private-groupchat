use std::collections::HashMap;
use std::io::{self, Cursor, Read};

use rusqlite::{params, types::Type, Connection, Row, Rows};
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub(crate) struct Message {
    pub(crate) id: i64,
    pub(crate) conversation_id: i64,
    pub(crate) sender_type: String,
    pub(crate) sender_role: String,
    pub(crate) body: String,
    pub(crate) reply_to: Option<i64>,
    pub(crate) mentions: Vec<String>,
    pub(crate) created_at: String,
    pub(crate) read_by: Vec<String>,
    pub(crate) pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) conversation_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) conversation_title: Option<String>,
}

pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    let mentions_json: String = row.get(5)?;
    let mentions = serde_json::from_str(&mentions_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(5, Type::Text, Box::new(error))
    })?;
    let read_by_json: String = row.get(8)?;
    let read_by = serde_json::from_str(&read_by_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(8, Type::Text, Box::new(error))
    })?;
    Ok(Message {
        id: row.get(0)?,
        conversation_id: row.get(7)?,
        sender_type: row.get(1)?,
        sender_role: row.get(2)?,
        body: row.get(3)?,
        reply_to: row.get(4)?,
        mentions,
        created_at: row.get(6)?,
        read_by,
        pinned: row.get(9)?,
        conversation_type: if row.as_ref().column_count() > 10 {
            row.get(10)?
        } else {
            None
        },
        conversation_title: if row.as_ref().column_count() > 11 {
            row.get(11)?
        } else {
            None
        },
    })
}

pub(crate) fn parse_mentions(body: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    for (offset, character) in body.char_indices() {
        if character != '@'
            || body[..offset]
                .chars()
                .next_back()
                .is_some_and(|previous| mention_character(previous) || previous == '@')
        {
            continue;
        }
        let remainder = &body[offset + 1..];
        for (alias, role) in [
            ("Muse", "pm"),
            ("小怪兽", "dev"),
            ("零", "qa"),
            ("守岸人", "ops"),
            ("tang", "human"),
            ("所有人", "all"),
            ("pm", "pm"),
            ("dev", "dev"),
            ("qa", "qa"),
            ("ops", "ops"),
            ("human", "human"),
            ("all", "all"),
        ] {
            if remainder
                .get(..alias.len())
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(alias))
                && !remainder[alias.len()..]
                    .chars()
                    .next()
                    .is_some_and(mention_character)
            {
                if !mentions.iter().any(|mention| mention == role) {
                    mentions.push(role.to_owned());
                }
                break;
            }
        }
    }
    mentions
}

fn mention_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

pub(crate) struct MessageStream<'statement> {
    rows: Rows<'statement>,
    connection: &'statement Connection,
    inbox_role: Option<String>,
    delivered: HashMap<i64, i64>,
    human_deliveries: Vec<(i64, i64)>,
    buffer: Cursor<Vec<u8>>,
    breaker: Option<Value>,
    first_message: bool,
    finished: bool,
}

impl<'statement> MessageStream<'statement> {
    pub(crate) fn new(
        rows: Rows<'statement>,
        breaker: Option<Value>,
        connection: &'statement Connection,
        inbox_role: Option<String>,
    ) -> Self {
        Self {
            rows,
            connection,
            inbox_role,
            delivered: HashMap::new(),
            human_deliveries: Vec::new(),
            buffer: Cursor::new(b"{\"messages\":[".to_vec()),
            breaker,
            first_message: true,
            finished: false,
        }
    }

    fn advance_read_cursors(&self) -> io::Result<()> {
        let Some(role) = &self.inbox_role else {
            return Ok(());
        };
        if self.delivered.is_empty() {
            return Ok(());
        }
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(|_| io::Error::other("could not begin inbox read update"))?;
        for (conversation_id, last_read_id) in &self.delivered {
            transaction
                .execute(
                    "INSERT INTO conversation_reads(conversation_id, member_type, role, last_read_id)
                     SELECT conversation_id, member_type, role, ?3 FROM conversation_members
                     WHERE conversation_id = ?1 AND member_type = 'agent' AND role = ?2
                     ON CONFLICT(conversation_id, member_type, role)
                     DO UPDATE SET last_read_id = MAX(last_read_id, excluded.last_read_id)",
                    params![conversation_id, role, last_read_id],
                )
                .map_err(|_| io::Error::other("could not save inbox read cursor"))?;
        }
        for (message_id, conversation_id) in &self.human_deliveries {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO agent_message_reads(message_id, role)
                     SELECT ?1, role FROM conversation_members
                     WHERE conversation_id = ?2 AND member_type = 'agent' AND role = ?3",
                    params![message_id, conversation_id, role],
                )
                .map_err(|_| io::Error::other("could not save message read receipt"))?;
        }
        transaction
            .commit()
            .map_err(|_| io::Error::other("could not commit inbox read update"))
    }
}

impl Read for MessageStream<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.buffer.read(output)?;
            if count != 0 || self.finished {
                return Ok(count);
            }
            let next_row = self
                .rows
                .next()
                .map_err(|_| io::Error::other("could not read message stream"))?;
            let Some(row) = next_row else {
                self.advance_read_cursors()?;
                let mut encoded = b"]".to_vec();
                if let Some(breaker) = &self.breaker {
                    encoded.extend_from_slice(b",\"breaker\":");
                    serde_json::to_writer(&mut encoded, breaker)
                        .map_err(|_| io::Error::other("could not encode breaker state"))?;
                }
                encoded.push(b'}');
                self.buffer = Cursor::new(encoded);
                self.finished = true;
                continue;
            };
            let message = from_row(row)
                .map_err(|_| io::Error::other("could not decode message stream"))?;
            let mut encoded = Vec::new();
            if !self.first_message {
                encoded.push(b',');
            }
            serde_json::to_writer(&mut encoded, &message)
                .map_err(|_| io::Error::other("could not encode message stream"))?;
            if self.inbox_role.is_some() {
                self.delivered
                    .entry(message.conversation_id)
                    .and_modify(|last_read_id| *last_read_id = (*last_read_id).max(message.id))
                    .or_insert(message.id);
                if message.sender_type == "human" {
                    self.human_deliveries
                        .push((message.id, message.conversation_id));
                }
            }
            self.first_message = false;
            self.buffer = Cursor::new(encoded);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_mentions;

    #[test]
    fn mentions_follow_case_insensitive_contract_pattern_and_are_unique() {
        assert_eq!(
            parse_mentions("@QA @dev @qa, @ALL @pm @ops @nobody @"),
            vec!["qa", "dev", "all", "pm", "ops"]
        );
        assert!(parse_mentions("@developer user@pm @@qa").is_empty());
        assert!(parse_mentions("plain text and Unicode é without mentions").is_empty());
    }
}
