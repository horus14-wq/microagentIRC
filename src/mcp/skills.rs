//! Embedded mairc skill discovery and resource responses.

use super::json::{go_json, object, text};
use super::{CODE_INVALID_PARAMS, failure, response};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub(crate) const SKILL_URI: &str = "skill://mairc/SKILL.md";
pub(crate) const SKILL_DESCRIPTION: &str = "Coordinate coding agents in mairc when work overlaps, a peer decision is needed, or a check is ready for handoff. Find owners, ask privately, update a room or request a review.";
const SKILL_CONTENT: &str = include_str!("../../skills/mairc/SKILL.md");

/// Serves the embedded skill manifest or content for one modern request.
pub(crate) fn skill_request(id: &[u8], method: &str, params: &[u8]) -> Vec<u8> {
    let digest = Sha256::digest(SKILL_CONTENT.as_bytes());
    let digest = format!("sha256:{}", hex::encode(digest));
    let resource = object(vec![
        ("uri", text(SKILL_URI)),
        ("name", text("mairc")),
        ("description", text(SKILL_DESCRIPTION)),
        ("mimeType", text("text/markdown")),
    ]);
    let frontmatter = object(vec![
        ("name", text("mairc")),
        ("description", text(SKILL_DESCRIPTION)),
    ]);
    let manifest_resource = object(vec![
        ("uri", text(SKILL_URI)),
        ("digest", text(digest)),
        ("size", json!(SKILL_CONTENT.len() as i64)),
    ]);
    let skill = object(vec![
        ("uri", text(SKILL_URI)),
        ("frontmatter", frontmatter),
        ("resources", json!([manifest_resource])),
    ]);
    let mut result = object(vec![
        ("resultType", text("complete")),
        ("ttlMs", json!(3_600_000_i64)),
        ("cacheScope", text("private")),
    ]);
    match method {
        "skills/list" => insert(&mut result, "skills", json!([skill])),
        "resources/list" => insert(&mut result, "resources", json!([resource])),
        "skills/get" | "resources/read" => {
            let uri = read_uri(params);
            if uri.as_deref() != Some(SKILL_URI) {
                return failure(id, true, CODE_INVALID_PARAMS, "invalid params");
            }
            if method == "skills/get" {
                insert(&mut result, "skill", skill);
            } else {
                let content = object(vec![
                    ("uri", text(SKILL_URI)),
                    ("mimeType", text("text/markdown")),
                    ("text", text(SKILL_CONTENT)),
                ]);
                insert(&mut result, "contents", json!([content]));
            }
        }
        _ => {}
    }
    response(id, true, &go_json(&result))
}

fn insert(object: &mut Value, key: &str, value: Value) {
    if let Value::Object(map) = object {
        map.insert(key.into(), value);
    }
}

fn read_uri(params: &[u8]) -> Option<String> {
    let fields = serde_json::from_slice::<Map<String, Value>>(params).ok()?;
    fields.get("uri")?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Session;
    use crate::mcp::Server;
    use crate::tools::Backend;
    use sha2::{Digest, Sha256};

    struct FakeBackend;
    impl Backend for FakeBackend {}
    impl crate::mcp::reviews::ReviewBackend for FakeBackend {}

    const EVENT_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;

    fn call(method: &str, fields: &str) -> Value {
        let server = Server::new("mairc", "0.1.0", Vec::new());
        let mut backend = FakeBackend;
        let mut sess = Session::default();
        let input = if fields.is_empty() {
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{EVENT_META}}}}}"#)
        } else {
            format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{fields},{EVENT_META}}}}}"#
            )
        };
        let reply = server.handle(&mut backend, &mut sess, input.as_bytes());
        assert!(reply.modern);
        assert_eq!(reply.status, 200);
        serde_json::from_slice(&reply.body).unwrap()
    }

    #[test]
    fn bundled_skill_manifest_get_and_resource_are_embedded() {
        assert!(SKILL_CONTENT.starts_with(&format!(
            "---\nname: mairc\ndescription: \"{SKILL_DESCRIPTION}\"\n---\n"
        )));
        let digest = format!(
            "sha256:{}",
            hex::encode(Sha256::digest(SKILL_CONTENT.as_bytes()))
        );
        let list = call("skills/list", "");
        let entry = list.pointer("/result/skills/0").unwrap().clone();
        let resource = entry.pointer("/resources/0").unwrap();
        assert_eq!(resource.get("uri"), Some(&json!(SKILL_URI)));
        assert_eq!(resource.get("digest"), Some(&json!(digest)));
        assert_eq!(
            resource.get("size"),
            Some(&json!(SKILL_CONTENT.len() as i64))
        );

        let get = call("skills/get", &format!(r#""uri":"{SKILL_URI}""#));
        assert_eq!(get.pointer("/result/skill"), Some(&entry));
        assert_eq!(get.pointer("/result/resultType"), Some(&json!("complete")));
        assert_eq!(get.pointer("/result/cacheScope"), Some(&json!("private")));

        let read = call("resources/read", &format!(r#""uri":"{SKILL_URI}""#));
        assert_eq!(
            read.pointer("/result/contents/0/text"),
            Some(&json!(SKILL_CONTENT))
        );
        let resources = call("resources/list", "");
        assert_eq!(
            resources
                .pointer("/result/resources")
                .and_then(Value::as_array)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn foreign_or_empty_skill_uris_are_invalid_params() {
        for method in ["skills/get", "resources/read"] {
            for uri in [
                "",
                "skill://other/SKILL.md",
                "file:///etc/passwd",
                &format!("{SKILL_URI}/../secret"),
            ] {
                let fields = format!(r#""uri":{}"#, serde_json::to_string(uri).unwrap());
                let got = call(method, &fields);
                assert_eq!(
                    got.pointer("/error/code"),
                    Some(&json!(CODE_INVALID_PARAMS)),
                    "{method} {uri}: {got}"
                );
            }
        }
    }

    #[test]
    fn resource_templates_fallback_is_empty_and_cacheable() {
        let got = call("resources/templates/list", "");
        assert_eq!(
            got.get("result").and_then(Value::as_str),
            None,
            "result must be an object: {got}"
        );
        assert_eq!(got.pointer("/result/resourceTemplates"), Some(&json!([])));
        assert_eq!(got.pointer("/result/ttlMs"), Some(&json!(3_600_000_i64)));
        assert_eq!(got.pointer("/result/cacheScope"), Some(&json!("private")));
    }
}
