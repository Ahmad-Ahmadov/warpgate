//! Query control on a PostgreSQL connection: what is done to the messages of a connection
//! that database policies cover.
//!
//! A refused query is not dropped, which would leave the client and server out of step. Its
//! text is replaced with a marker the server cannot parse, and the syntax error that comes
//! back is turned into the policy's message. The server then does the ordering, skips the
//! rest of the batch and aborts the transaction, as for any error.

use std::collections::{BTreeMap, VecDeque};

use pgwire::messages::{PgWireBackendMessage, PgWireFrontendMessage};
use warpgate_common::UserSessionId;
use warpgate_core::control_policy::{ControlRefusal, DatabaseControls};

/// The startup parameters a restricted connection may pass on. `options` sets any setting and
/// `replication` speaks another protocol.
const PARAMETERS: &[&str] = &[
    "user",
    "database",
    "application_name",
    "client_encoding",
    "datestyle",
    "timezone",
    "intervalstyle",
    "extra_float_digits",
];

/// Refusals whose error has not come back. A batch that already failed gets none, so the
/// oldest are forgotten.
const MAX_PENDING: usize = 100;

/// Keeps to the parameters that cannot change how queries are read, and pins those that
/// decide it.
pub fn restrict_parameters(parameters: &mut BTreeMap<String, String>, controls: &DatabaseControls) {
    if !controls.is_enforced() {
        return;
    }
    parameters.retain(|name, _| {
        PARAMETERS
            .iter()
            .any(|allowed| name.eq_ignore_ascii_case(allowed))
    });
    parameters.insert("client_encoding".into(), "UTF8".into());
    parameters.insert("standard_conforming_strings".into(), "on".into());
    if controls.read_only() {
        parameters.insert("default_transaction_read_only".into(), "on".into());
    }
}

/// Whether the server reports that it no longer reads queries the way they are checked.
/// Something changed a pinned setting, and the connection cannot go on.
pub fn loses_pinned_setting(message: &PgWireBackendMessage) -> bool {
    let PgWireBackendMessage::ParameterStatus(status) = message else {
        return false;
    };
    match status.name.as_str() {
        "standard_conforming_strings" => status.value != "on",
        "client_encoding" => !["UTF8", "UNICODE"]
            .iter()
            .any(|name| status.value.eq_ignore_ascii_case(name)),
        _ => false,
    }
}

#[derive(Default)]
pub struct Refusals {
    /// The marker sent in place of a query, and what to say about it.
    pending: VecDeque<(String, String)>,
}

impl Refusals {
    fn marker(&mut self, refusal: ControlRefusal) -> String {
        let marker = format!("warpgate_refused_{:016x}", rand::random::<u64>());
        if self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((marker.clone(), refusal.0));
        marker
    }

    /// Decides a query on its way to the server.
    pub fn filter(
        &mut self,
        message: &mut PgWireFrontendMessage,
        controls: &DatabaseControls,
        session: UserSessionId,
    ) {
        match message {
            PgWireFrontendMessage::Query(query) => {
                if let Err(refusal) = controls.admit_sql(session.0, &query.query) {
                    query.query = self.marker(refusal);
                }
            }
            PgWireFrontendMessage::Parse(parse) => {
                if let Err(refusal) = controls.admit_sql(session.0, &parse.query) {
                    parse.query = self.marker(refusal);
                    parse.type_oids.clear();
                }
            }
            _ => {}
        }
    }

    /// Turns the error about a marker into the refusal it stands for.
    pub fn rewrite(&mut self, message: &mut PgWireBackendMessage) {
        let PgWireBackendMessage::ErrorResponse(error) = message else {
            return;
        };
        let found = self.pending.iter().position(|(marker, _)| {
            error
                .fields
                .iter()
                .any(|(_, value)| value.contains(marker.as_str()))
        });
        let Some((_, reason)) = found.and_then(|at| self.pending.remove(at)) else {
            return;
        };
        // insufficient_privilege, without the position and source of the syntax error.
        error.fields = vec![
            (b'S', "ERROR".into()),
            (b'V', "ERROR".into()),
            (b'C', "42501".into()),
            (b'M', reason),
        ];
    }
}

#[cfg(test)]
mod tests {
    use pgwire::error::ErrorInfo;
    use pgwire::messages::response::ErrorResponse;
    use pgwire::messages::startup::ParameterStatus;

    use super::*;

    fn error(message: &str) -> PgWireBackendMessage {
        PgWireBackendMessage::ErrorResponse(ErrorResponse::from(ErrorInfo::new(
            "ERROR".into(),
            "42601".into(),
            message.into(),
        )))
    }

    #[test]
    fn a_changed_pinned_setting_is_noticed() {
        let status = |name: &str, value: &str| {
            PgWireBackendMessage::ParameterStatus(ParameterStatus::new(name.into(), value.into()))
        };
        assert!(loses_pinned_setting(&status(
            "standard_conforming_strings",
            "off"
        )));
        assert!(loses_pinned_setting(&status("client_encoding", "SJIS")));
        assert!(!loses_pinned_setting(&status("client_encoding", "UTF8")));
        assert!(!loses_pinned_setting(&status("TimeZone", "UTC")));
    }

    #[test]
    fn only_the_error_about_a_marker_is_rewritten() {
        let mut refusals = Refusals::default();
        let marker = refusals.marker(ControlRefusal("not allowed".into()));

        let mut other = error("division by zero");
        let before = format!("{other:?}");
        refusals.rewrite(&mut other);
        assert_eq!(format!("{other:?}"), before);

        let mut ours = error(&format!("syntax error at or near \"{marker}\""));
        refusals.rewrite(&mut ours);
        let text = format!("{ours:?}");
        assert!(
            text.contains("not allowed") && text.contains("42501"),
            "{text}"
        );
        assert!(!text.contains(&marker), "{text}");
    }
}
