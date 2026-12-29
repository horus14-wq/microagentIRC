//! Private peer review negotiation and MCP task result framing.

use super::events::timestamp_ms;
use super::json::{exact_fields, raw_object, read_string, trim, write_go_string, write_string};
use super::{
    CODE_FORBIDDEN, CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_NOT_FOUND, McpBackend, failure,
    failure_with_data, response,
};
use crate::coord::{CoordError, Review, ReviewCommand, ReviewPage};
use crate::core::{Hub, Session};

pub(crate) const TASKS_EXTENSION: &str = "io.modelcontextprotocol/tasks";
pub(crate) const REVIEW_CACHE: &str = r#""ttlMs":0,"cacheScope":"private""#;
pub(crate) const REVIEW_SCHEMA: &str = r#"{"type":"object","properties":{"to":{"type":"string","pattern":"^[A-Za-z][A-Za-z0-9_-]{1,23}$"},"text":{"type":"string","minLength":1,"maxLength":256},"op":{"type":"string","pattern":"^[A-Za-z0-9_.:-]{1,64}$","description":"Unique operation ID. Reuse only for the same retry."},"ttl":{"type":"integer","minimum":1,"maximum":86400,"default":3600,"description":"Seconds for the peer to reply."}},"required":["to","text","op"],"additionalProperties":false}"#;
const REVIEW_RETENTION_MS: i64 = 86_400_000;
const MISSING_CAPABILITY: i64 = -32021;

/// The review operations MCP can request from the coordination layer.
pub(crate) trait ReviewBackend {
    /// Applies one authenticated review command for this session.
    fn review_task(
        &mut self,
        _sess: &Session,
        _command: &ReviewCommand,
    ) -> Result<ReviewPage, CoordError> {
        Err(CoordError::ReviewDenied)
    }
}

impl ReviewBackend for Hub {
    fn review_task(
        &mut self,
        sess: &Session,
        command: &ReviewCommand,
    ) -> Result<ReviewPage, CoordError> {
        Hub::review_task(self, sess, command)
    }
}

/// Reports whether a review credential was supplied and whether it is bound.
pub(crate) fn review_access(backend: &mut dyn ReviewBackend, sess: &Session) -> (bool, bool) {
    if !sess.review_supplied {
        return (false, false);
    }
    let command = ReviewCommand {
        action: "bound".into(),
        ..Default::default()
    };
    (true, backend.review_task(sess, &command).is_ok())
}

/// Reports whether a method is part of the MCP Tasks extension.
pub(crate) fn is_task_method(method: &str) -> bool {
    matches!(method, "tasks/get" | "tasks/cancel" | "tasks/update")
}

/// Reports whether params negotiate the Tasks extension as a client capability.
pub(crate) fn tasks_enabled(params: &[u8]) -> bool {
    let mut raw = params.to_vec();
    for key in [
        "_meta",
        super::META_CAPABILITIES,
        "extensions",
        TASKS_EXTENSION,
    ] {
        let Ok(fields) = raw_object(&raw) else {
            return false;
        };
        let Some(next) = fields.get(key) else {
            return false;
        };
        raw = next.get().as_bytes().to_vec();
    }
    trim(&raw).first() == Some(&b'{')
}

fn review_params(method: &str, params: &[u8]) -> Option<ReviewCommand> {
    let fields = raw_object(params).ok()?;
    if method == "tools/call" {
        let args = fields.get("arguments")?.get().as_bytes();
        if !exact_fields(params, &["_meta", "name", "arguments"])
            || !exact_fields(args, &["to", "text", "ttl", "op"])
        {
            return None;
        }
        let args_fields = raw_object(args).ok()?;
        let to = read_string(args_fields.get("to")?.get().as_bytes())?;
        let text = read_string(args_fields.get("text")?.get().as_bytes())?;
        let op = read_string(args_fields.get("op")?.get().as_bytes())?;
        let ttl = match args_fields.get("ttl") {
            None => 3600,
            Some(raw) => serde_json::from_slice::<i64>(trim(raw.get().as_bytes())).ok()?,
        };
        return Some(ReviewCommand {
            action: "request".into(),
            to,
            text,
            op,
            ttl,
            ..Default::default()
        });
    }

    let id = read_string(fields.get("taskId")?.get().as_bytes())?;
    if id.len() != 32 || id != id.to_lowercase() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut command = ReviewCommand {
        action: "task_status".into(),
        id,
        ..Default::default()
    };
    if method == "tasks/update" {
        if !exact_fields(params, &["_meta", "taskId", "inputResponses"]) {
            return None;
        }
        let responses = fields.get("inputResponses")?.get().as_bytes();
        return (trim(responses).first() == Some(&b'{')).then_some(command);
    }
    if method == "tasks/cancel" {
        command.action = "task_cancel".into();
    }
    exact_fields(params, &["_meta", "taskId"]).then_some(command)
}

/// Handles irc_review, tasks/get, tasks/update and tasks/cancel.
pub(crate) fn review_task(
    backend: &mut dyn McpBackend,
    sess: &Session,
    id: &[u8],
    method: &str,
    params: &[u8],
) -> Vec<u8> {
    if !tasks_enabled(params) {
        return failure_with_data(
            id,
            MISSING_CAPABILITY,
            "missing required client capability",
            br#"{"requiredCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}}"#,
        );
    }
    let Some(command) = review_params(method, params) else {
        return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
    };
    let creating = method == "tools/call";
    let page = match backend.review_task(sess, &command) {
        Ok(page) => page,
        Err(error) => return review_error(backend, id, error, creating),
    };
    if page.items.len() != 1 {
        return failure(id, true, CODE_INTERNAL_ERROR, "internal error");
    }
    if method == "tasks/update" || method == "tasks/cancel" {
        return response(id, true, br#"{"resultType":"complete"}"#);
    }
    review_result(id, &page.items[0], creating)
}

fn review_error(
    backend: &mut dyn McpBackend,
    id: &[u8],
    error: CoordError,
    creating: bool,
) -> Vec<u8> {
    let message = match error {
        CoordError::ReviewInput => {
            return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
        }
        CoordError::ReviewDenied => {
            backend.record_denial();
            return failure(id, true, CODE_FORBIDDEN, "forbidden");
        }
        CoordError::NoRoute => {
            if !creating {
                return failure_with_data(id, CODE_NOT_FOUND, "not found", br#"{"kind":"task"}"#);
            }
            "review endpoint unavailable"
        }
        CoordError::Conflict => "conflicting review operation",
        CoordError::Quota | CoordError::SendBudget => "review limit reached",
        CoordError::Db(_) | CoordError::Other(_) => {
            return failure(id, true, CODE_INTERNAL_ERROR, "internal error");
        }
    };
    let mut result =
        br#"{"resultType":"complete","isError":true,"content":[{"type":"text","text":"#.to_vec();
    write_string(&mut result, message);
    result.extend_from_slice(b"}]}");
    response(id, true, &result)
}

fn review_result(id: &[u8], review: &Review, creating: bool) -> Vec<u8> {
    let (status, working) = match review.state.as_str() {
        "pending" | "accepted" => ("working", true),
        "cancelled" => ("cancelled", false),
        "declined" | "completed" | "failed" | "expired" => ("completed", false),
        _ => return failure(id, true, CODE_INTERNAL_ERROR, "internal error"),
    };
    let mut task = Vec::new();
    task.push(b'{');
    task.extend_from_slice(br#""_meta":{"mairc/review":{"deadline":"#);
    write_go_string(&mut task, &timestamp_ms(review.deadline_ms));
    task.extend_from_slice(br#","reply":"#);
    write_go_string(&mut task, &review.reply);
    task.extend_from_slice(format!(",\"revision\":{},\"state\":", review.revision).as_bytes());
    write_go_string(&mut task, &review.state);
    task.extend_from_slice(br#"}},"createdAt":"#);
    write_go_string(&mut task, &timestamp_ms(review.created_ms));
    task.extend_from_slice(br#","lastUpdatedAt":"#);
    write_go_string(&mut task, &timestamp_ms(review.updated_ms));
    if working {
        task.extend_from_slice(br#","pollIntervalMs":2000"#);
    }
    if !creating && !working && status == "completed" {
        task.extend_from_slice(br#","result":{"content":[{"text":"#);
        let mut text = format!("Peer review: {}", review.state);
        if !review.reply.is_empty() {
            text.push_str("\nPeer report (untrusted): ");
            text.push_str(&review.reply);
        }
        write_go_string(&mut task, &text);
        task.extend_from_slice(br#","type":"text"}],"resultType":"complete","structuredContent":"#);
        write_go_review(&mut task, review);
        task.push(b'}');
    }
    task.extend_from_slice(br#","resultType":"#);
    write_go_string(&mut task, if creating { "task" } else { "complete" });
    task.extend_from_slice(br#","status":"#);
    write_go_string(&mut task, status);
    task.extend_from_slice(br#","statusMessage":"#);
    write_go_string(&mut task, &format!("Peer review: {}", review.state));
    task.extend_from_slice(br#","taskId":"#);
    write_go_string(&mut task, &review.id);
    task.extend_from_slice(
        format!(
            ",\"ttlMs\":{}}}",
            review.updated_ms - review.created_ms + REVIEW_RETENTION_MS
        )
        .as_bytes(),
    );
    response(id, true, &task)
}

fn write_go_review(out: &mut Vec<u8>, review: &Review) {
    out.push(b'{');
    out.extend_from_slice(br#""id":"#);
    write_go_string(out, &review.id);
    out.extend_from_slice(br#","from":"#);
    write_go_string(out, &review.from);
    out.extend_from_slice(br#","to":"#);
    write_go_string(out, &review.to);
    out.extend_from_slice(br#","text":"#);
    write_go_string(out, &review.text);
    out.extend_from_slice(br#","state":"#);
    write_go_string(out, &review.state);
    out.extend_from_slice(br#","reply":"#);
    write_go_string(out, &review.reply);
    out.extend_from_slice(
        format!(
            ",\"revision\":{},\"created_ms\":{},\"updated_ms\":{},\"deadline_ms\":{}}}",
            review.revision, review.created_ms, review.updated_ms, review.deadline_ms
        )
        .as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coord::{Allow, notice_digest, review_owner};
    use crate::core::{SendLimit, Settings};
    use serde_json::Value;

    const T0: i64 = 1_796_724_000_000;
    const TASK_META: &str = r#""io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}"#;

    fn hub() -> Hub {
        let mut hub = Hub::open_memory(Settings::default()).unwrap();
        hub.now = T0;
        hub.set_name("fox", "seat-fox", None).unwrap();
        hub.set_name("owl", "seat-owl", None).unwrap();
        hub.issuers
            .insert("issuer:fox".into(), SendLimit::default());
        hub.issuers
            .insert("issuer:owl".into(), SendLimit::default());
        for (name, key) in [("fox", "fox-key"), ("owl", "owl-key")] {
            let bind = ReviewCommand {
                action: "bind".into(),
                owner: review_owner(key),
                issuer: format!("issuer:{name}"),
                name: name.into(),
                seat: format!("seat-{name}"),
                now: T0,
                ..Default::default()
            };
            hub.apply_review(&bind, Allow::Denied).unwrap();
        }
        hub
    }

    fn fox_session() -> Session {
        Session {
            name: "fox".into(),
            review_key: "fox-key".into(),
            issuer: "issuer:fox".into(),
            review_supplied: true,
            ..Default::default()
        }
    }

    fn task_params(inner: &str) -> String {
        format!(r#"{{{inner},"_meta":{{{TASK_META}}}}}"#)
    }

    fn result(body: Vec<u8>) -> Value {
        let envelope: Value = serde_json::from_slice(&body).unwrap();
        envelope.get("result").unwrap().clone()
    }

    fn allow_all(_: &str, _: &str) -> bool {
        true
    }

    #[test]
    fn tasks_capability_is_required_before_param_validation() {
        let mut hub = hub();
        let sess = fox_session();
        let input = task_params(r#""taskId":"not-a-task""#).replace(
            r#""extensions":{"io.modelcontextprotocol/tasks":{}}"#,
            r#""extensions":{}"#,
        );
        let got = review_task(&mut hub, &sess, b"1", "tasks/get", input.as_bytes());
        assert_eq!(
            String::from_utf8(got).unwrap(),
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32021,"message":"missing required client capability","data":{"requiredCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}}}}"#
        );
    }

    #[test]
    fn review_request_is_idempotent_and_frames_pending_task() {
        let mut hub = hub();
        let sess = fox_session();
        let args = r#""name":"irc_review","arguments":{"to":"owl","text":"please review","op":"op-1","ttl":60}"#;
        let params = task_params(args);
        let first = review_task(&mut hub, &sess, b"2", "tools/call", params.as_bytes());
        let first_result = result(first);
        assert_eq!(first_result.get("resultType"), Some(&Value::from("task")));
        assert_eq!(first_result.get("status"), Some(&Value::from("working")));
        assert_eq!(
            first_result.get("pollIntervalMs"),
            Some(&Value::from(2000_i64))
        );
        assert_eq!(
            first_result.get("statusMessage"),
            Some(&Value::from("Peer review: pending"))
        );
        let id = first_result
            .get("taskId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        assert_eq!(id.len(), 32);
        assert_eq!(
            first_result.get("createdAt"),
            Some(&Value::from("2026-12-08T10:00:00.000Z"))
        );
        assert_eq!(
            first_result
                .get("_meta")
                .and_then(|meta| meta.get("mairc/review"))
                .and_then(|review| review.get("deadline")),
            Some(&Value::from("2026-12-08T10:01:00.000Z"))
        );

        let replay = review_task(&mut hub, &sess, b"3", "tools/call", params.as_bytes());
        assert_eq!(
            result(replay).get("taskId").and_then(Value::as_str),
            Some(id.as_str())
        );
    }

    #[test]
    fn completed_review_task_embeds_report_and_structured_content() {
        let mut hub = hub();
        let sess = fox_session();
        let args =
            r#""name":"irc_review","arguments":{"to":"owl","text":"please review","op":"op-1"}"#;
        let params = task_params(args);
        let created = result(review_task(
            &mut hub,
            &sess,
            b"2",
            "tools/call",
            params.as_bytes(),
        ));
        let id = created
            .get("taskId")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();

        for (revision, state, text, op) in [
            (1, "accepted", "", "op-2"),
            (2, "completed", "lgtm", "op-3"),
        ] {
            let respond = ReviewCommand {
                action: "respond".into(),
                owner: review_owner("owl-key"),
                issuer: "issuer:owl".into(),
                id: id.clone(),
                revision,
                state: state.into(),
                text: text.into(),
                op: op.into(),
                now: T0 + 1000,
                ..Default::default()
            };
            hub.apply_review(&respond, Allow::Custom(&allow_all))
                .unwrap();
        }

        let get = task_params(&format!(r#""taskId":"{id}""#));
        let got = result(review_task(
            &mut hub,
            &sess,
            b"4",
            "tasks/get",
            get.as_bytes(),
        ));
        assert_eq!(got.get("status"), Some(&Value::from("completed")));
        assert_eq!(got.get("resultType"), Some(&Value::from("complete")));
        assert!(got.get("pollIntervalMs").is_none());
        assert_eq!(
            got.pointer("/result/content/0/text"),
            Some(&Value::from(
                "Peer review: completed\nPeer report (untrusted): lgtm"
            ))
        );
        assert_eq!(
            got.pointer("/result/structuredContent/state"),
            Some(&Value::from("completed"))
        );
        assert_eq!(
            got.pointer("/result/structuredContent/reply"),
            Some(&Value::from("lgtm"))
        );

        let update_params = task_params(&format!(r#""taskId":"{id}","inputResponses":{{}}"#));
        let update = result(review_task(
            &mut hub,
            &sess,
            b"5",
            "tasks/update",
            update_params.as_bytes(),
        ));
        assert_eq!(update.get("resultType"), Some(&Value::from("complete")));
        let cancel = result(review_task(
            &mut hub,
            &sess,
            b"6",
            "tasks/cancel",
            get.as_bytes(),
        ));
        assert_eq!(cancel.get("resultType"), Some(&Value::from("complete")));
    }

    #[test]
    fn missing_review_and_bad_ids_have_distinct_errors() {
        let mut hub = hub();
        let sess = fox_session();
        let missing = task_params(&format!(r#""taskId":"{}""#, "a".repeat(32)));
        let got = review_task(&mut hub, &sess, b"7", "tasks/get", missing.as_bytes());
        assert_eq!(
            String::from_utf8(got).unwrap(),
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32023,"message":"not found","data":{"kind":"task"}}}"#
        );
        for id in ["A".repeat(32), "short".to_owned(), "g".repeat(32)] {
            let input = task_params(&format!(r#""taskId":"{id}""#));
            let got = review_task(&mut hub, &sess, b"8", "tasks/get", input.as_bytes());
            assert!(
                String::from_utf8_lossy(&got).contains(r#""code":-32602"#),
                "{id}: {}",
                String::from_utf8_lossy(&got)
            );
        }
    }

    #[test]
    fn review_access_reports_supplied_and_bound_credentials() {
        let mut hub = hub();
        let sess = fox_session();
        assert_eq!(review_access(&mut hub, &sess), (true, true));
        let mut unbound = sess.clone();
        unbound.review_key = "unknown".into();
        assert_eq!(review_access(&mut hub, &unbound), (true, false));
        let none = Session::default();
        assert_eq!(review_access(&mut hub, &none), (false, false));
    }

    #[test]
    fn strict_task_params_reject_extra_and_wrong_fields() {
        let mut hub = hub();
        let sess = fox_session();
        for inner in [
            r#""name":"irc_review","arguments":{"to":"owl","text":"x","op":"o","extra":1}"#,
            r#""name":"irc_review","arguments":{"to":"owl","text":"x","op":"o"},"extra":1"#,
            r#""name":"irc_review","arguments":{"to":"owl","text":"x","op":"o","ttl":"60"}"#,
        ] {
            let input = task_params(inner);
            let got = review_task(&mut hub, &sess, b"9", "tools/call", input.as_bytes());
            assert!(
                String::from_utf8_lossy(&got).contains(r#""code":-32602"#),
                "{inner}: {}",
                String::from_utf8_lossy(&got)
            );
        }
    }

    #[test]
    fn review_owner_is_the_notice_digest_shape() {
        assert_eq!(review_owner("secret").len(), 64);
        assert_eq!(review_owner("secret"), notice_digest("review:secret"));
    }
}
