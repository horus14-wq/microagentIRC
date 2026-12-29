//! Live MCP resources for effective limits, room topics and room rosters.

use super::json::{go_json, object, text};
use super::{CODE_FORBIDDEN, CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, failure, response};
use crate::core::{Session, Settings, room_key, valid_room};
use crate::tools::Backend;
use serde_json::{Map, Value, json};

/// Handles one resources/list, resources/templates/list or resources/read request.
pub(crate) fn resource_request(
    backend: &mut dyn Backend,
    sess: &Session,
    id: &[u8],
    method: &str,
    params: &[u8],
) -> Vec<u8> {
    if method == "resources/list" {
        let resource = object(vec![
            ("uri", text(super::skills::SKILL_URI)),
            ("name", text("mairc")),
            ("description", text(super::skills::SKILL_DESCRIPTION)),
            ("mimeType", text("text/markdown")),
        ]);
        let limits = object(vec![
            ("uri", text("mairc://limits")),
            ("name", text("effective limits")),
            ("mimeType", text("application/json")),
        ]);
        return resource_reply(id, vec![("resources", json!([resource, limits]))]);
    }
    if method == "resources/templates/list" {
        let topic = object(vec![
            ("uriTemplate", text("mairc://rooms/{room}/topic")),
            ("name", text("room topic")),
            ("mimeType", text("application/json")),
        ]);
        let members = object(vec![
            ("uriTemplate", text("mairc://rooms/{room}/members{?offset}")),
            ("name", text("room members")),
            ("mimeType", text("application/json")),
        ]);
        return resource_reply(id, vec![("resourceTemplates", json!([topic, members]))]);
    }

    let Ok(fields) = serde_json::from_slice::<Map<String, Value>>(params) else {
        return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
    };
    let Some(uri) = fields.get("uri").and_then(Value::as_str) else {
        return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
    };
    if uri == super::skills::SKILL_URI {
        return super::skills::skill_request(id, method, params);
    }

    let value = if uri == "mairc://limits" {
        effective_limits(&backend.settings(), &sess.limit)
    } else {
        let Some(path) = uri.strip_prefix("mairc://rooms/") else {
            return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
        };
        let (path, query, has_query) = match path.split_once('?') {
            Some((path, query)) => (path, query, true),
            None => (path, "", false),
        };
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() != 2 || !valid_room(&format!("#{}", parts[0])) {
            return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
        }
        let room = format!("#{}", parts[0]);
        if !sess
            .limit
            .policy
            .as_ref()
            .is_none_or(|policy| policy.allows_room(&room_key(&room)))
        {
            backend.record_denial();
            return failure(id, true, CODE_FORBIDDEN, "forbidden");
        }
        match parts[1] {
            "topic" => {
                if has_query {
                    return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
                }
                let topic = match backend.topic(&sess.name, &room) {
                    Ok(topic) => topic,
                    Err(_) => return failure(id, true, CODE_INTERNAL_ERROR, "internal error"),
                };
                let mut line = String::new();
                if !topic.text.is_empty() {
                    let mut message = topic.message();
                    message.room = room_key(&room);
                    line = message.line();
                }
                let age = if topic.at == 0 {
                    Value::Null
                } else {
                    json!((backend.now() - topic.at).max(0) / 1000)
                };
                object(vec![
                    ("room", text(room)),
                    ("line", text(line)),
                    ("age_seconds", age),
                ])
            }
            "members" => {
                let mut offset = 0_i64;
                if has_query {
                    let Some(query_value) = parse_offset(query) else {
                        return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
                    };
                    offset = query_value;
                }
                let (seen, more) = match backend.roster_page(&room, offset) {
                    Ok(page) => page,
                    Err(_) => return failure(id, true, CODE_INTERNAL_ERROR, "internal error"),
                };
                let entries: Vec<Value> = seen
                    .iter()
                    .map(|entry| {
                        object(vec![
                            ("name", text(&entry.name)),
                            ("doing", text(&entry.doing)),
                            ("age_seconds", json!(entry.age.max(0) / 1000)),
                        ])
                    })
                    .collect();
                let next = if more > 0 {
                    json!(offset + entries.len() as i64)
                } else {
                    Value::Null
                };
                object(vec![
                    ("room", text(room)),
                    ("members", Value::Array(entries)),
                    ("more", json!(more)),
                    ("next_offset", next),
                ])
            }
            _ => return failure(id, true, CODE_INVALID_PARAMS, "invalid params"),
        }
    };
    let data = go_json(&value);
    let content = object(vec![
        ("uri", text(uri)),
        ("mimeType", text("application/json")),
        ("text", text(String::from_utf8_lossy(&data))),
    ]);
    resource_reply(id, vec![("contents", json!([content]))])
}

fn parse_offset(query: &str) -> Option<i64> {
    if query.is_empty() {
        return None;
    }
    let mut count = 0;
    let mut offset = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        count += 1;
        if key != "offset" || offset.is_some() || value.is_empty() {
            return None;
        }
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        offset = value
            .parse::<u32>()
            .ok()
            .filter(|value| *value <= i32::MAX as u32)
            .map(i64::from);
    }
    if count != 1 { None } else { offset }
}

/// Builds the effective limits resource for a settings snapshot and token limit.
pub(crate) fn effective_limits(settings: &Settings, limit: &crate::core::SendLimit) -> Value {
    let mut private_enabled = settings.private_enabled && !limit.read_only;
    let mut public_enabled = settings.public_enabled && !limit.read_only && limit.to.is_empty();
    let mut restricted = !limit.to.is_empty();
    let mut fields = vec![
        ("max_private_len", json!(settings.max_private_len)),
        ("max_public_len", json!(settings.max_public_len)),
        ("max_room_lines", json!(settings.max_room_lines)),
        ("max_rooms_per_agent", json!(settings.max_rooms_per_agent)),
        ("private_cooldown_s", json!(settings.private_cooldown_s)),
        ("public_cooldown_s", json!(settings.public_cooldown_s)),
    ];
    if let Some(policy) = &limit.policy {
        let private_allowed = if limit.to.is_empty() {
            policy
                .recipients
                .as_ref()
                .is_none_or(|names| !names.is_empty())
        } else {
            limit.to.iter().any(|name| policy.allows_recipient(name))
        };
        private_enabled = settings.private_enabled
            && !limit.read_only
            && policy.can_send_private()
            && private_allowed;
        public_enabled = settings.public_enabled
            && !limit.read_only
            && limit.to.is_empty()
            && policy.can_send_rooms()
            && !policy.rooms.is_empty();
        restricted = !limit.to.is_empty() || policy.recipients.is_some();
        fields.extend([
            ("role", text(policy.role.clone())),
            ("allowed_rooms", json!(policy.rooms.clone())),
            ("sends_per_minute", json!(policy.sends_per_minute)),
        ]);
        let mut max_recipients = policy.max_recipients;
        if max_recipients <= 0 || max_recipients > 16 {
            max_recipients = 16;
        }
        fields.push(("max_recipients", json!(max_recipients)));
    }
    fields.extend([
        ("private_enabled", json!(private_enabled)),
        ("public_enabled", json!(public_enabled)),
        ("recipient_restricted", json!(restricted)),
    ]);
    object(fields)
}

fn resource_reply(id: &[u8], fields: Vec<(&str, Value)>) -> Vec<u8> {
    let mut all = fields;
    all.push(("resultType", text("complete")));
    all.push(("ttlMs", json!(0_i64)));
    all.push(("cacheScope", text("private")));
    response(id, true, &go_json(&object(all)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Hub, MachinePolicy, SendLimit, Session, Settings};
    use serde_json::{Value, json};

    struct FixedBackend {
        settings: Settings,
        now: i64,
    }

    impl Backend for FixedBackend {
        fn settings(&self) -> Settings {
            self.settings.clone()
        }

        fn now(&self) -> i64 {
            self.now
        }
    }

    fn body_json(body: Vec<u8>) -> Value {
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn resource_catalogues_are_byte_exact() {
        let mut backend = FixedBackend {
            settings: Settings::default(),
            now: 0,
        };
        let sess = Session::default();
        let got = resource_request(
            &mut backend,
            &sess,
            b"1",
            "resources/list",
            br#"{"uri":""}"#,
        );
        assert_eq!(
            String::from_utf8(got).unwrap(),
            r#"{"jsonrpc":"2.0","id":1,"result":{"cacheScope":"private","resources":[{"description":"Coordinate coding agents in mairc when work overlaps, a peer decision is needed, or a check is ready for handoff. Find owners, ask privately, update a room or request a review.","mimeType":"text/markdown","name":"mairc","uri":"skill://mairc/SKILL.md"},{"mimeType":"application/json","name":"effective limits","uri":"mairc://limits"}],"resultType":"complete","ttlMs":0}}"#
        );
        let got = resource_request(
            &mut backend,
            &sess,
            b"2",
            "resources/templates/list",
            br#"{"uri":""}"#,
        );
        assert_eq!(
            String::from_utf8(got).unwrap(),
            r#"{"jsonrpc":"2.0","id":2,"result":{"cacheScope":"private","resourceTemplates":[{"mimeType":"application/json","name":"room topic","uriTemplate":"mairc://rooms/{room}/topic"},{"mimeType":"application/json","name":"room members","uriTemplate":"mairc://rooms/{room}/members{?offset}"}],"resultType":"complete","ttlMs":0}}"#
        );
    }

    #[test]
    fn effective_limits_honor_read_only_recipients_and_policy() {
        let settings = Settings::default();
        let base = effective_limits(&settings, &SendLimit::default());
        assert_eq!(base.get("private_enabled"), Some(&json!(true)));
        assert_eq!(base.get("public_enabled"), Some(&json!(true)));
        assert_eq!(base.get("recipient_restricted"), Some(&json!(false)));
        assert!(!base.as_object().unwrap().contains_key("max_recipients"));

        let read_only = effective_limits(
            &settings,
            &SendLimit {
                read_only: true,
                ..Default::default()
            },
        );
        assert_eq!(read_only.get("private_enabled"), Some(&json!(false)));
        assert_eq!(read_only.get("public_enabled"), Some(&json!(false)));

        let restricted = effective_limits(
            &settings,
            &SendLimit {
                to: vec!["bob".into()],
                ..Default::default()
            },
        );
        assert_eq!(restricted.get("public_enabled"), Some(&json!(false)));
        assert_eq!(restricted.get("recipient_restricted"), Some(&json!(true)));
        assert!(!restricted.as_object().unwrap().contains_key("to"));

        let policy = effective_limits(
            &settings,
            &SendLimit {
                policy: Some(MachinePolicy {
                    role: "writer".into(),
                    rooms: vec!["all".into(), "team".into()],
                    send: "both".into(),
                    recipients: Some(vec!["bob".into()]),
                    max_recipients: 99,
                    sends_per_minute: 7,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        assert_eq!(policy.get("role"), Some(&json!("writer")));
        assert_eq!(policy.get("sends_per_minute"), Some(&json!(7_i64)));
        assert_eq!(policy.get("max_recipients"), Some(&json!(16_i64)));
        assert_eq!(policy.get("recipient_restricted"), Some(&json!(true)));
    }

    #[test]
    fn empty_recipient_policy_denies_private_messages_even_without_a_token_limit() {
        let policy = MachinePolicy {
            role: "reader".into(),
            send: "private".into(),
            rooms: vec!["team".into()],
            recipients: Some(vec![]),
            max_recipients: 2,
            sends_per_minute: 4,
            ..Default::default()
        };
        assert!(!policy.allows_recipient("peer"));
        for to in [vec![], vec!["peer".to_owned()]] {
            let limit = SendLimit {
                policy: Some(policy.clone()),
                to,
                ..Default::default()
            };
            let limits = effective_limits(&Settings::default(), &limit);
            assert_eq!(limits["role"], "reader");
            assert_eq!(limits["public_enabled"], false);
            assert_eq!(limits["private_enabled"], false);
            assert_eq!(limits["recipient_restricted"], true);
            assert_eq!(limits["max_recipients"], 2);
            assert_eq!(limits["sends_per_minute"], 4);
        }
    }

    fn hub() -> Hub {
        let settings = Settings {
            private_cooldown_s: 0,
            public_cooldown_s: 0,
            ..Default::default()
        };
        let mut hub = Hub::open_memory(settings).unwrap();
        hub.now = 1_796_724_000_000;
        hub.set_name("ann", "seat-ann", None).unwrap();
        hub.set_name("bob", "seat-bob", None).unwrap();
        hub
    }

    fn content_value(body: Vec<u8>) -> Value {
        let envelope = body_json(body);
        let text = envelope
            .pointer("/result/contents/0/text")
            .and_then(Value::as_str)
            .unwrap();
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn db_backed_room_topic_and_members_resources_match_views() {
        let mut hub = hub();
        hub.set_topic("ann", "#team", "ship rc5").unwrap();
        let sess = Session {
            name: "ann".into(),
            ..Default::default()
        };
        let got = resource_request(
            &mut hub,
            &sess,
            b"3",
            "resources/read",
            br#"{"uri":"mairc://rooms/team/topic"}"#,
        );
        let value = content_value(got);
        assert_eq!(value.get("room"), Some(&json!("#team")));
        assert_eq!(value.get("line"), Some(&json!("topic #team ann: ship rc5")));
        assert_eq!(value.get("age_seconds"), Some(&json!(0_i64)));

        let got = resource_request(
            &mut hub,
            &sess,
            b"4",
            "resources/read",
            br#"{"uri":"mairc://rooms/team/members?offset=0"}"#,
        );
        let value = content_value(got);
        assert_eq!(value.get("room"), Some(&json!("#team")));
        let members = value.get("members").and_then(Value::as_array).unwrap();
        assert!(
            members
                .iter()
                .any(|entry| entry.get("name") == Some(&json!("ann")))
        );
    }

    #[test]
    fn room_resources_enforce_normalized_policy_and_audit_denial() {
        let mut hub = hub();
        hub.set_topic("ann", "#team", "ship").unwrap();
        let mut sess = Session {
            name: "ann".into(),
            limit: SendLimit {
                policy: Some(MachinePolicy {
                    rooms: vec!["team".into()],
                    send: "both".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let allowed = resource_request(
            &mut hub,
            &sess,
            b"5",
            "resources/read",
            br#"{"uri":"mairc://rooms/TEAM/topic"}"#,
        );
        assert!(!String::from_utf8_lossy(&allowed).contains(r#""code":"#));
        sess.limit.policy.as_mut().unwrap().rooms = vec!["other".into()];
        hub.denied = false;
        let denied = resource_request(
            &mut hub,
            &sess,
            b"6",
            "resources/read",
            br#"{"uri":"mairc://rooms/team/topic"}"#,
        );
        assert!(String::from_utf8_lossy(&denied).contains(r#""code":-32024"#));
        assert!(hub.denied);
    }

    #[test]
    fn malformed_resource_uris_and_offsets_are_invalid_params() {
        let mut hub = hub();
        let sess = Session {
            name: "ann".into(),
            ..Default::default()
        };
        for uri in [
            "mairc://rooms/team",
            "mairc://rooms/team/unknown",
            "mairc://rooms/bad!/topic",
            "mairc://rooms/team/topic?x=1",
            "mairc://rooms/team/members?offset=-1",
            "mairc://rooms/team/members?offset=1&offset=2",
        ] {
            let input = format!(r#"{{"uri":"{uri}"}}"#);
            let got = resource_request(&mut hub, &sess, b"7", "resources/read", input.as_bytes());
            assert!(
                String::from_utf8_lossy(&got).contains(r#""code":-32602"#),
                "{uri}: {}",
                String::from_utf8_lossy(&got)
            );
        }
    }
}
