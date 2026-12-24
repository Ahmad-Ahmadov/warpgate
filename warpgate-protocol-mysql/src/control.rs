//! Query control on a MySQL connection that database policies cover: the settings held on
//! the target, and what a field list asks about.

use bytes::Bytes;
use warpgate_core::control_policy::DatabaseControls;
use warpgate_database_protocols::io::Decode;
use warpgate_database_protocols::mysql::protocol::response::ErrPacket;
use warpgate_database_protocols::mysql::protocol::text::Query;

use crate::client::MySqlClient;
use crate::error::MySqlError;

/// Error code of a refused statement: `ER_TABLEACCESS_DENIED_ERROR`.
pub const REFUSED: u16 = 1142;

/// What decides how the server reads a query, set so that it reads it the way it was
/// checked, and what keeps a read-only connection from writing.
fn settings(read_only: bool) -> Vec<&'static str> {
    let mut settings = vec![
        "SET NAMES utf8mb4",
        // Without ANSI_QUOTES and NO_BACKSLASH_ESCAPES, which change where text ends.
        "SET SESSION sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION'",
    ];
    if read_only {
        settings.push("SET SESSION TRANSACTION READ ONLY");
    }
    settings
}

/// Applies the settings on the target, at the start of a connection and after a reset. A
/// connection that cannot be held to them must not go on.
pub async fn pin_session(
    client: &mut MySqlClient,
    controls: &DatabaseControls,
) -> Result<(), MySqlError> {
    if !controls.is_enforced() {
        return Ok(());
    }
    for statement in settings(controls.read_only()) {
        client.stream.reset_sequence_id();
        client.stream.push(&Query(statement.into()), ())?;
        client.stream.flush().await?;
        let Some(response) = client.stream.recv().await? else {
            return Err(MySqlError::Eof);
        };
        if response.first() != Some(&0x00) {
            let error = ErrPacket::decode_with(response, client.capabilities)?;
            return Err(MySqlError::ProtocolError(format!(
                "the target did not accept `{statement}`: {}",
                error.error_message
            )));
        }
    }
    Ok(())
}

/// A `COM_FIELD_LIST` packet as the query that asks the same, or nothing if the table name
/// cannot be read.
pub fn field_list_query(payload: &Bytes) -> Option<String> {
    let name = payload.get(1..)?.split(|&byte| byte == 0).next()?;
    let name = std::str::from_utf8(name).ok()?;
    if name.is_empty() {
        return None;
    }
    Some(format!("SHOW COLUMNS FROM `{}`", name.replace('`', "``")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_list_asks_about_one_table() {
        let query = |payload: &'static [u8]| field_list_query(&Bytes::from_static(payload));
        assert_eq!(
            query(b"\x04users\0%"),
            Some("SHOW COLUMNS FROM `users`".into())
        );
        assert_eq!(
            query(b"\x04a`; drop table t\0"),
            Some("SHOW COLUMNS FROM `a``; drop table t`".into())
        );
        assert_eq!(query(b"\x04\0"), None);
        assert_eq!(query(b"\x04\xff\0"), None);
    }

    #[test]
    fn read_only_connections_are_set_read_only() {
        assert!(!settings(false).iter().any(|s| s.contains("READ ONLY")));
        assert!(settings(true).iter().any(|s| s.contains("READ ONLY")));
    }
}
