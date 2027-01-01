//! Private send authorization and owner-only status lookup on the selected local hub.

use super::{outbox, pairs, status};
use crate::{
    core::{Hub, Session},
    names, tools,
};

fn bound(hub: &Hub, session: &Session) -> Result<bool, String> {
    if session.name.is_empty() {
        return Ok(false);
    }
    let (agent, present) = hub.db_agent(&session.name)?;
    Ok(present && !agent.seat.is_empty() && (session.acting || session.seat == agent.seat))
}

/// Check a single qualified destination and enqueue only after all local permissions pass.
pub(crate) fn queue(
    hub: &mut Hub,
    session: &Session,
    target: &str,
    text: &str,
) -> Result<String, String> {
    let sender = &session.name;
    if !bound(hub, session)? {
        return Err(tools::ERR_NO_NAME.into());
    }
    if !hub.federation_enabled {
        return Err("federation disabled".into());
    }
    let (recipient, alias) = target.split_once('@').ok_or("bad recipients")?;
    if !names::valid(recipient) || !pairs::valid_label(alias, 24) {
        return Err("bad recipients".into());
    }
    if !hub.settings.private_enabled {
        return Err("pm off".into());
    }
    if let Some(error) = tools::policy_limited(hub.policy.as_ref(), &[target.into()], false) {
        hub.denied = true;
        return Err(error);
    }
    if !outbox::valid_text(text) {
        return Err("invalid federation message text".into());
    }
    let length = text.chars().count();
    let limit = hub.settings.max_private_len;
    if length as i64 > limit {
        return Err(format!("too long {length}/{limit}"));
    }
    let pair = pairs::resolve(&hub.db, alias)?.ok_or("unknown hub")?;
    let charged = hub.charged;
    hub.charge()?;
    let result = outbox::enqueue_with_settings(
        &mut hub.db,
        hub.now,
        &pair.hub_id,
        sender,
        recipient,
        text,
        &hub.settings,
    );
    if result.is_err() {
        hub.charged = charged;
    }
    result
}

/// Return only outcomes belonging to the still-authorized owner of the sending seat.
pub(crate) fn lookup(hub: &mut Hub, session: &Session, id: &str) -> Result<String, String> {
    let sender = &session.name;
    if sender.is_empty() {
        return Err(tools::ERR_NO_NAME.into());
    }
    if !hub.federation_enabled || !pairs::valid_id(id) || !bound(hub, session)? {
        return Err("unknown message".into());
    }
    if let Some(agent) = session.agent_id() {
        super::protected::maintain(&hub.db, hub.now)?;
        if let Some(state) = super::protected::status(&hub.db, agent, id)? {
            return Ok(state);
        }
    }
    outbox::expire(&mut hub.db, hub.now)?;
    status::get(&hub.db, hub.now, sender, id)?
        .map(|state| state.as_str().to_owned())
        .ok_or_else(|| "unknown message".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::{MachinePolicy, Settings},
        federation::pairs::tests::{add_agent, approval, fixture},
        mcp::{Reply, Server},
    };
    use serde_json::{Value, json};

    fn context() -> (Hub, Session, Server) {
        let mut db = fixture();
        add_agent(&db, "Alice");
        add_agent(&db, "Bob");
        pairs::approve(&mut db, &approval(1)).unwrap();
        let mut hub = Hub::new(db, Settings::default());
        hub.federation_enabled = true;
        hub.now = 1_800_000_000_000;
        let session = Session {
            name: "Alice".into(),
            seat: "seat-Alice".into(),
            ..Default::default()
        };
        (hub, session, Server::federated())
    }

    fn call_reply(
        server: &Server,
        hub: &mut Hub,
        s: &mut Session,
        name: &str,
        args: Value,
        modern: bool,
    ) -> Reply {
        let mut request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}});
        if modern {
            request["params"]["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
        }
        server.handle(hub, s, request.to_string().as_bytes())
    }

    fn call(
        server: &Server,
        hub: &mut Hub,
        s: &mut Session,
        name: &str,
        args: Value,
        modern: bool,
    ) -> Value {
        let reply = call_reply(server, hub, s, name, args, modern);
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert!(body["result"].is_object(), "{body}");
        body["result"].clone()
    }

    fn count(hub: &Hub) -> i64 {
        hub.db
            .query_row("SELECT count(*) FROM federation_outbox", [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[test]
    fn catalogue_legacy_modern_and_status_owner_are_independent() {
        let v: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/tool-send.json"
        ))
        .unwrap();
        let statuses: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/tool-status.json"
        ))
        .unwrap();
        for modern in [false, true] {
            let (mut hub, mut s, server) = context();
            let ordinary: Value =
                serde_json::from_slice(Server::production().tool_list_bytes()).unwrap();
            let enabled: Value = serde_json::from_slice(server.tool_list_bytes()).unwrap();
            assert_eq!(ordinary["tools"].as_array().unwrap().len(), 4);
            assert_eq!(enabled["tools"][4]["name"], "irc_dm_status");
            let sent = call(
                &server,
                &mut hub,
                &mut s,
                "irc_send",
                json!({"to":v["to"],"text":"hello"}),
                modern,
            );
            let text = sent["content"][0]["text"].as_str().unwrap();
            let id = text.strip_prefix("queued ").unwrap();
            assert!(pairs::valid_id(id));
            assert!(hub.charged);
            assert_eq!(count(&hub), 1);
            for name in ["Alice", "Bob"] {
                let mut who = Session {
                    name: name.into(),
                    seat: format!("seat-{name}"),
                    ..Default::default()
                };
                let result = call(
                    &server,
                    &mut hub,
                    &mut who,
                    "irc_dm_status",
                    json!({"id":id}),
                    modern,
                );
                if name == "Alice" {
                    assert_eq!(result["content"][0]["text"], statuses["states"][0]);
                    for output in [&result, &sent] {
                        if modern {
                            let mut expected = v["modern"].clone();
                            expected["federationMessageId"] = id.into();
                            assert_eq!(output["structuredContent"], expected);
                        } else {
                            assert!(output.get("structuredContent").is_none());
                        }
                    }
                } else {
                    assert_eq!(result["content"][0]["text"], statuses["missing"]);
                    assert_eq!(result["isError"], true);
                }
            }
            s.seat = "other".into();
            assert_eq!(lookup(&mut hub, &s, id).unwrap_err(), "unknown message");
        }
    }

    #[test]
    fn terminal_dm_status_matches_frozen_bytes_in_both_dialects() {
        use outbox::Settlement;

        let vector: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/tool-status.json"
        ))
        .unwrap();
        let cases = [
            (true, Some(Settlement::Accepted)),
            (true, Some(Settlement::DefinitivelyRejected)),
            (false, None),
            (true, None),
        ];
        let states = vector["states"].as_array().unwrap();
        assert_eq!(states.len(), cases.len() + 1);
        for ((attempted, result), state) in cases.into_iter().zip(&states[1..]) {
            let state = state.as_str().unwrap();
            let (mut hub, mut session, server) = context();
            let pair = pairs::resolve(&hub.db, "Hub1").unwrap().unwrap();
            let id = queue(&mut hub, &session, "Bob@Hub1", "hello").unwrap();
            let now = hub.now;
            if attempted {
                assert!(
                    outbox::mark_attempt(&mut hub.db, &id, pair.generation, now, now + 1000)
                        .unwrap()
                        .is_some()
                );
            }
            if let Some(result) = result {
                assert!(outbox::settle(&mut hub.db, &id, pair.generation, now, result).unwrap());
            } else {
                hub.now += outbox::HORIZON_MS;
            }

            for modern in [false, true] {
                let reply = call_reply(
                    &server,
                    &mut hub,
                    &mut session,
                    "irc_dm_status",
                    json!({"id":id}),
                    modern,
                );
                let expected = if modern {
                    format!(
                        r#"{{"jsonrpc":"2.0","id":7,"result":{{"resultType":"complete","content":[{{"type":"text","text":"{state}"}}],"structuredContent":{{"federationMessageId":"{id}","outcome":"{state}"}}}}}}"#
                    )
                } else {
                    format!(
                        r#"{{"jsonrpc":"2.0","id":7,"result":{{"content":[{{"type":"text","text":"{state}"}}]}}}}"#
                    )
                };
                assert_eq!(reply.status, 200);
                assert_eq!(reply.modern, modern);
                assert_eq!(
                    reply.body.as_slice(),
                    expected.as_bytes(),
                    "{state}, modern={modern}"
                );
            }
        }
    }

    #[test]
    fn malformed_mixed_and_denied_destinations_never_charge_or_enqueue() {
        let v: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/tool-send.json"
        ))
        .unwrap();
        for modern in [false, true] {
            for to in v["malformed"].as_array().unwrap() {
                let (mut hub, mut s, server) = context();
                let result = call(
                    &server,
                    &mut hub,
                    &mut s,
                    "irc_send",
                    json!({"to":to,"text":"hi"}),
                    modern,
                );
                assert_eq!(result["content"][0]["text"], v["invalid"], "{to}");
                assert_eq!(count(&hub), 0);
                assert!(!hub.charged);
            }
            for (case, expected) in [
                ("unbound", "no name: call irc_name"),
                ("off", "pm off"),
                ("disabled", "federation disabled"),
                ("role", "pm off"),
                ("token", "not allowed: Bob@HuB1"),
                ("role_name", "not allowed: Bob@HuB1"),
                ("policy", "read only"),
                ("budget", "send budget exhausted"),
                ("unknown", "unknown hub"),
                ("topic", "bad recipients"),
                ("control", "invalid federation message text"),
            ] {
                let (mut hub, mut s, server) = context();
                let mut args = json!({"to":v["to"],"text":"hi"});
                match case {
                    "unbound" => s.name.clear(),
                    "off" => hub.settings.private_enabled = false,
                    "disabled" => hub.federation_enabled = false,
                    "role" => s.limit.policy = Some(MachinePolicy::default()),
                    "role_name" => {
                        s.limit.policy = Some(MachinePolicy {
                            send: "both".into(),
                            recipients: Some(vec!["Bob".into()]),
                            ..Default::default()
                        })
                    }
                    "token" => s.limit.to = vec!["Bob".into()],
                    "policy" => s.limit.read_only = true,
                    "budget" => hub.budget_exhausted = true,
                    "unknown" => args["to"] = "Bob@absent".into(),
                    "topic" => args["topic"] = true.into(),
                    "control" => args["text"] = "pm hello\nforged line".into(),
                    _ => unreachable!(),
                }
                let result = call(&server, &mut hub, &mut s, "irc_send", args, modern);
                assert_eq!(result["content"][0]["text"], expected, "{case}");
                assert_eq!(count(&hub), 0);
                assert!(!hub.charged);
            }
        }
    }

    #[test]
    fn failed_transaction_and_cooldown_do_not_spend_budget() {
        let (mut hub, s, _) = context();
        hub.db.execute_batch("CREATE TRIGGER fail_queue BEFORE INSERT ON federation_outbox BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
        assert!(queue(&mut hub, &s, "Bob@Hub1", "body").is_err());
        assert!(!hub.charged);
        assert_eq!(count(&hub), 0);
        hub.db.execute_batch("DROP TRIGGER fail_queue").unwrap();
        queue(&mut hub, &s, "Bob@Hub1", "body").unwrap();
        hub.charged = false;
        assert_eq!(
            queue(&mut hub, &s, "BOB@HUB1", "body").unwrap_err(),
            "cooldown 10s: bob@Hub1"
        );
        assert!(!hub.charged);
        pairs::approve(&mut hub.db, &approval(2)).unwrap();
        assert!(queue(&mut hub, &s, "bob@Hub2", "body").is_ok());
        assert_eq!(count(&hub), 2);
    }
}
