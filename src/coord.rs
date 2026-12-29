//! Private job notices and peer reviews: storage, daemon boundary and CLI.
//!
//! Ports `internal/store/{notices,reviews}.go`, `internal/daemon/{notices,reviews}.go` and
//! `cmd/mairc/{notices,reviews}.go` for mairc-k83.6. The HTTP layer, session lifetime, token
//! auth and notice long-poll waits stay in `crate::daemon`; the MCP tasks adapter calls
//! [`Hub::review_task`]. Times are Unix milliseconds; `ttl` fields are seconds where Go says so.

mod cli;
mod daemon;
mod store;
mod types;

pub use cli::notices_check;
pub use daemon::{
    NoticeInput, inbox_owner, notice_digest, notice_key, notice_origin, parse_review, review_owner,
};
pub use store::{Allow, migrate, prune};
pub use types::{CoordError, NoticeCommand, Review, ReviewCommand, ReviewPage};

/// `coord::run`: dispatch `notify`, `inbox` and `review` (command included in `args`).
/// Returns the process exit code; stdout/stderr go to the real streams.
pub async fn run(args: &[String]) -> i32 {
    cli::run(args).await
}

#[cfg(test)]
mod tests {
    use super::cli::{notice_args, review_args, stdin_key};
    use super::types::{CoordError, JobNotice, NoticePage, Review, ReviewPage};
    use super::*;
    use crate::core::{Hub, MachinePolicy, SendLimit};
    use rusqlite::Connection;
    use serde_json::{Map, Value};

    const SCHEMA: &str = include_str!("../internal/store/sql/schema.sql");

    fn hub() -> Hub {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        db.execute_batch(SCHEMA).unwrap();
        migrate(&db).unwrap();
        Hub::new(db, Default::default())
    }

    fn agent(hub: &mut Hub, name: &str, seat: &str) {
        hub.db
            .execute(
                "INSERT INTO agent(name,seat,last_seen_ms) VALUES(?,?,0)",
                rusqlite::params![name, seat],
            )
            .unwrap();
    }

    fn notice_cmd(action: &str) -> NoticeCommand {
        NoticeCommand {
            action: action.into(),
            now: 1_000_000,
            ..Default::default()
        }
    }

    fn review_cmd(action: &str, owner: &str) -> ReviewCommand {
        ReviewCommand {
            action: action.into(),
            owner: owner.into(),
            issuer: format!("issuer:{owner}"),
            now: 1_000_000,
            ..Default::default()
        }
    }

    fn allow_all(_: &str, _: &str) -> bool {
        true
    }

    // ---- notices ----

    #[test]
    fn notice_register_report_poll_hook_ack_revoke() {
        let mut h = hub();
        agent(&mut h, "owl", "seat-owl");
        let grant = notice_digest("grant-secret");
        let owner = notice_digest("inbox-proof");
        let issuer = "issuer:owl".to_owned();

        // register binds grant+issuer+name+seat with a deadline
        let mut c = notice_cmd("register");
        c.owner = owner.clone();
        c.issuer = issuer.clone();
        c.name = "Owl".into(); // NOCASE match on agent.name
        c.seat = "seat-owl".into();
        c.job = "job-1".into();
        c.grant = grant.clone();
        c.deadline = 2_000_000;
        c.origin = "origin-digest".into();
        let p = h.apply_notice(&c).unwrap();
        assert_eq!(p.deadline_ms, 2_000_000);

        // register without a live agent seat fails
        let mut bad = c.clone();
        bad.job = "job-2".into();
        bad.seat = "seat-gone".into();
        assert_eq!(h.apply_notice(&bad).unwrap_err(), CoordError::NoRoute);

        // identical re-register is idempotent and returns the existing deadline
        let p = h.apply_notice(&c).unwrap();
        assert_eq!(p.deadline_ms, 2_000_000);
        // same owner+job with different grant conflicts
        let mut conflict = c.clone();
        conflict.grant = notice_digest("other");
        assert_eq!(h.apply_notice(&conflict).unwrap_err(), CoordError::Conflict);

        // producer reports through the grant digest + issuer
        let mut r = notice_cmd("report");
        r.grant = grant.clone();
        r.issuer = issuer.clone();
        r.update = "u1".into();
        r.state = "progress".into();
        r.summary = "half".into();
        let p = h.apply_notice(&r).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].state, "progress");
        assert_eq!(p.cursor, p.items[0].id);

        // conflicting report on the same update key
        let mut bad_report = r.clone();
        bad_report.summary = "different".into();
        assert_eq!(
            h.apply_notice(&bad_report).unwrap_err(),
            CoordError::Conflict
        );
        // new update key after a terminal state conflicts
        let mut term = r.clone();
        term.update = "u2".into();
        term.state = "completed".into();
        h.apply_notice(&term).unwrap();
        let mut late = term.clone();
        late.update = "u3".into();
        assert_eq!(h.apply_notice(&late).unwrap_err(), CoordError::Conflict);

        // consumer polls: newest update per route only
        let mut poll = notice_cmd("poll");
        poll.owner = owner.clone();
        poll.issuer = issuer.clone();
        let p = h.apply_notice(&poll).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].update, "u2"); // u1 hidden behind u2
        assert_eq!(p.cursor, p.items[0].id);

        // hook marks the update offered; a second hook sees nothing new
        let mut hook = notice_cmd("hook");
        hook.owner = owner.clone();
        hook.issuer = issuer.clone();
        let p = h.apply_notice(&hook).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].state, "completed");
        let p = h.apply_notice(&hook).unwrap();
        assert!(p.items.is_empty());

        // ack requires the cursor of a real update
        let mut ack = notice_cmd("ack");
        ack.owner = owner.clone();
        ack.issuer = issuer.clone();
        ack.cursor = p_cursor(&h, &grant);
        h.apply_notice(&ack).unwrap();

        // status from the producer sees the latest update
        let mut st = notice_cmd("status");
        st.grant = grant.clone();
        st.issuer = issuer.clone();
        let p = h.apply_notice(&st).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].state, "completed");
        assert!(p.offered);
        assert!(p.acknowledged);

        // revoke removes the route; further reports get no route
        let mut rev = notice_cmd("revoke");
        rev.owner = owner.clone();
        rev.issuer = issuer.clone();
        rev.job = "job-1".into();
        h.apply_notice(&rev).unwrap();
        assert_eq!(h.apply_notice(&r).unwrap_err(), CoordError::NoRoute);
    }

    fn p_cursor(h: &Hub, grant: &str) -> i64 {
        h.db.query_row(
            "SELECT max(id) FROM notice_update WHERE route=?",
            rusqlite::params![grant],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn notice_expired_report_is_no_route() {
        let mut h = hub();
        agent(&mut h, "owl", "seat-owl");
        let grant = notice_digest("g");
        let issuer = "i".to_owned();
        let mut c = notice_cmd("register");
        c.owner = "o".into();
        c.issuer = issuer.clone();
        c.name = "owl".into();
        c.seat = "seat-owl".into();
        c.job = "j".into();
        c.grant = grant.clone();
        c.deadline = 2_000_000;
        h.apply_notice(&c).unwrap();
        let mut r = notice_cmd("report");
        r.now = 2_000_001; // past deadline
        r.grant = grant;
        r.issuer = issuer;
        r.update = "u".into();
        r.state = "progress".into();
        r.summary = "s".into();
        assert_eq!(h.apply_notice(&r).unwrap_err(), CoordError::NoRoute);
    }

    // ---- reviews ----

    #[test]
    fn review_bind_invite_respond_inbox() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        agent(&mut h, "owl", "seat-owl");
        let fox = "owner-fox".to_owned();
        let owl = "owner-owl".to_owned();

        // bind requires a live agent seat
        let mut b = review_cmd("bind", &fox);
        b.name = "Fox".into();
        b.seat = "seat-fox".into();
        h.apply_review(&b, Allow::Denied).unwrap();
        let mut b2 = review_cmd("bind", &owl);
        b2.name = "owl".into();
        b2.seat = "seat-owl".into();
        h.apply_review(&b2, Allow::Denied).unwrap();

        // bound checks the registration passively
        let bound = review_cmd("bound", &fox);
        h.apply_review(&bound, Allow::Denied).unwrap();

        // request: fox invites owl
        let mut req = review_cmd("request", &fox);
        req.to = "Owl".into(); // NOCASE recipient match
        req.text = "please review".into();
        req.op = "op-1".into();
        req.ttl = 3600;
        let page = h.apply_review(&req, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items.len(), 1);
        let review = &page.items[0];
        assert_eq!(review.state, "pending");
        assert_eq!(review.revision, 1);
        assert_eq!(review.from, "fox");
        assert_eq!(review.to, "owl");
        assert_eq!(review.deadline_ms, 1_000_000 + 3_600_000);
        let id = review.id.clone();
        assert_eq!(id.len(), 32);

        // identical retry replays the stored response without spending budget again
        let replay = h.apply_review(&req, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(replay.items[0].id, id);
        // same op, different payload conflicts
        let mut conflict = req.clone();
        conflict.text = "different".into();
        assert_eq!(
            h.apply_review(&conflict, Allow::Custom(&allow_all))
                .unwrap_err(),
            CoordError::Conflict
        );

        // owl's inbox shows the pending review
        let inbox = review_cmd("inbox", &owl);
        let page = h.apply_review(&inbox, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, id);

        // owl accepts with revision 1
        let mut resp = review_cmd("respond", &owl);
        resp.id = id.clone();
        resp.revision = 1;
        resp.state = "accepted".into();
        resp.op = "op-2".into();
        let page = h.apply_review(&resp, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "accepted");
        assert_eq!(page.items[0].revision, 2);

        // stale revision conflicts
        let mut stale = resp.clone();
        stale.op = "op-3".into();
        assert_eq!(
            h.apply_review(&stale, Allow::Custom(&allow_all))
                .unwrap_err(),
            CoordError::Conflict
        );

        // requester cannot respond; only the reviewer may
        let mut wrong = resp.clone();
        wrong.op = "op-4".into();
        wrong.revision = 2;
        wrong.owner = fox.clone();
        wrong.issuer = "issuer:owner-fox".into();
        assert_eq!(
            h.apply_review(&wrong, Allow::Custom(&allow_all))
                .unwrap_err(),
            CoordError::ReviewDenied
        );

        // progress then completed by the reviewer
        let mut prog = resp.clone();
        prog.op = "op-5".into();
        prog.state = "progress".into();
        prog.text = "working".into();
        prog.revision = 2;
        let page = h.apply_review(&prog, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "accepted");
        assert_eq!(page.items[0].reply, "working");
        let mut done = prog.clone();
        done.op = "op-6".into();
        done.state = "completed".into();
        done.text = "lgtm".into();
        done.revision = page.items[0].revision;
        let page = h.apply_review(&done, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "completed");

        // status is visible to both parties after completion
        let mut st = review_cmd("status", &fox);
        st.id = id.clone();
        let page = h.apply_review(&st, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "completed");
        assert_eq!(page.items[0].reply, "lgtm");

        // task_cancel on a terminal review returns it unchanged
        let mut tc = review_cmd("task_cancel", &fox);
        tc.id = id.clone();
        let page = h.apply_review(&tc, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "completed");
    }

    #[test]
    fn review_task_cancel_active_and_expiry_projection() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        agent(&mut h, "owl", "seat-owl");
        let mut b1 = review_cmd("bind", "fox-owner");
        b1.name = "fox".into();
        b1.seat = "seat-fox".into();
        h.apply_review(&b1, Allow::Denied).unwrap();
        let mut b2 = review_cmd("bind", "owl-owner");
        b2.name = "owl".into();
        b2.seat = "seat-owl".into();
        h.apply_review(&b2, Allow::Denied).unwrap();
        let mut req = review_cmd("request", "fox-owner");
        req.to = "owl".into();
        req.text = "review?".into();
        req.op = "o1".into();
        req.ttl = 60;
        let page = h.apply_review(&req, Allow::Custom(&allow_all)).unwrap();
        let id = page.items[0].id.clone();

        // task_cancel by the requester cancels an active review
        let mut tc = review_cmd("task_cancel", "fox-owner");
        tc.id = id.clone();
        let page = h.apply_review(&tc, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "cancelled");
        // idempotent: second cancel returns the same terminal state
        let page = h.apply_review(&tc, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "cancelled");

        // a fresh request past its deadline projects expired without persisting
        let mut req2 = review_cmd("request", "fox-owner");
        req2.to = "owl".into();
        req2.text = "again".into();
        req2.op = "o2".into();
        req2.ttl = 1;
        let page = h.apply_review(&req2, Allow::Custom(&allow_all)).unwrap();
        let id2 = page.items[0].id.clone();
        let h2_now = 1_000_000 + 2000; // past the 1s deadline
        let mut st = review_cmd("task_status", "fox-owner");
        st.id = id2.clone();
        st.now = h2_now;
        let page = h.apply_review(&st, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "expired");
        // the stored row still says pending until a mutation lands
        let state: String =
            h.db.query_row(
                "SELECT state FROM review_request WHERE id=?",
                rusqlite::params![id2],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "pending");
    }

    #[test]
    fn review_revoke_binding_denies_everything() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        let mut b = review_cmd("bind", "fox-owner");
        b.name = "fox".into();
        b.seat = "seat-fox".into();
        h.apply_review(&b, Allow::Denied).unwrap();
        // deleting the agent cascades the binding away
        h.db.execute("DELETE FROM agent WHERE name='fox'", [])
            .unwrap();
        let bound = review_cmd("bound", "fox-owner");
        assert_eq!(
            h.apply_review(&bound, Allow::Denied).unwrap_err(),
            CoordError::NoRoute
        );
    }

    #[test]
    fn review_self_invite_and_denied_allow() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        let mut b = review_cmd("bind", "same-owner");
        b.name = "fox".into();
        b.seat = "seat-fox".into();
        h.apply_review(&b, Allow::Denied).unwrap();
        // self-invite is denied before allow is consulted
        let mut req = review_cmd("request", "same-owner");
        req.to = "fox".into();
        req.text = "hi".into();
        req.op = "o".into();
        req.ttl = 60;
        assert_eq!(
            h.apply_review(&req, Allow::Custom(&allow_all)).unwrap_err(),
            CoordError::ReviewDenied
        );
        // a nil Allow denies inbox even with a live binding
        let inbox = review_cmd("inbox", "same-owner");
        assert_eq!(
            h.apply_review(&inbox, Allow::Denied).unwrap_err(),
            CoordError::ReviewDenied
        );
    }

    // ---- request decoding ----

    #[test]
    fn notice_input_validation() {
        assert!(NoticeInput::parse(br#"{"action":"poll","cursor":3}"#).is_some());
        assert!(NoticeInput::parse(br#"{"action":"hook"}"#).is_some());
        assert!(NoticeInput::parse(br#"{"action":"check"}"#).is_some());
        assert!(
            NoticeInput::parse(
                br#"{"action":"report","state":"progress","update":"u1","summary":"s"}"#
            )
            .is_some()
        );
        // unknown fields, trailing data, wrong types and forbidden fields all reject
        for bad in [
            &br#"{"action":"poll","bogus":1}"#[..],
            &br#"{"action":"poll"} {"x":1}"#[..],
            &br#"{"action":"poll","cursor":"3"}"#[..],
            &br#"{"action":"poll","wait_ms":3001}"#[..],
            &br#"{"action":"revoke","job":"j","cursor":1}"#[..],
            &br#"{"action":"report","state":"bogus","update":"u","summary":"s"}"#[..],
            &br#"{"action":"register","job":"j","grant":"bad","ttl":60}"#[..],
            &br#"{"action":"hook","cursor":1}"#[..],
            &br#"not json"#[..],
        ] {
            assert!(
                NoticeInput::parse(bad).is_none(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        // nulls behave like Go: they leave zero values, then validity decides
        assert!(NoticeInput::parse(br#"{"action":"poll","cursor":null}"#).is_some());
    }

    #[test]
    fn review_input_decoding() {
        assert!(parse_review(br#"{"action":"inbox"}"#).is_some());
        assert!(parse_review(br#"{"action":"bind"}"#).is_some());
        assert!(
            parse_review(br#"{"action":"request","to":"owl","text":"hi","op":"o1","ttl":60}"#)
                .is_some()
        );
        let id = "a".repeat(32);
        assert!(parse_review(format!(r#"{{"action":"status","id":"{id}"}}"#).as_bytes()).is_some());
        for bad in [
            &br#"{"action":"inbox","id":"x"}"#[..],
            &br#"{"action":"status","id":"xyz"}"#[..],
            &br#"{"action":"status","id":null}"#[..],
            &br#"{"action":"request","to":"owl","text":"hi","op":"o","ttl":"x"}"#[..],
            &br#"{"action":"request","to":"owl","text":"hi","op":"o","ttl":0}"#[..],
            &br#"{"action":"respond","id":"x","state":"accepted"}"#[..],
            &br#"{"action":"bogus"}"#[..],
        ] {
            assert!(
                parse_review(bad).is_none(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn cli_arg_tables() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // notify report
        let (m, ok) = notice_args_pub(&args(&[
            "notify",
            "--status",
            "completed",
            "--update",
            "u1",
            "done",
        ]));
        assert!(ok);
        assert_eq!(m["action"], "report");
        assert_eq!(m["summary"], "done");
        // --check requires exactly one flag and no positionals
        assert!(notice_args_pub(&args(&["notify", "--check"])).1);
        assert!(!notice_args_pub(&args(&["notify", "--check", "--status", "x"])).1);
        assert!(!notice_args_pub(&args(&["notify", "--check=false"])).1);
        // inbox variants
        assert!(notice_args_pub(&args(&["inbox"])).1);
        assert_eq!(notice_args_pub(&args(&["inbox"])).0["action"], "poll");
        assert_eq!(
            notice_args_pub(&args(&["inbox", "--cursor", "4"])).0["cursor"],
            4
        );
        assert_eq!(
            notice_args_pub(&args(&["inbox", "--hook"])).0["action"],
            "hook"
        );
        assert!(!notice_args_pub(&args(&["inbox", "--hook=false"])).1);
        assert!(!notice_args_pub(&args(&["inbox", "--cursor", "-1"])).1);
        assert!(!notice_args_pub(&args(&["inbox", "extra"])).1);
        assert!(!notice_args_pub(&args(&["inbox", "--cursor", "1", "--ack", "2"])).1);
        // flags stop at the first positional
        assert!(!notice_args_pub(&args(&["inbox", "x", "--hook"])).1);
        // review
        let id = "b".repeat(32);
        let rargs = args(&["review", "status", "--id", &id]);
        // review_args expects args[0] = subcommand
        assert!(review_args_pub(&rargs[1..]).is_some());
        let req = args(&[
            "request",
            "--to",
            "owl",
            "--op",
            "o1",
            "--ttl",
            "60",
            "please review",
        ]);
        let m = review_args_pub(&req).unwrap();
        assert_eq!(m["ttl"], 60);
        assert_eq!(m["text"], "please review");
        // default ttl is 3600
        let req2 = args(&["request", "--to", "owl", "--op", "o1", "text"]);
        assert_eq!(review_args_pub(&req2).unwrap()["ttl"], 3600);
        // disallowed flag for the action
        assert!(review_args_pub(&args(&["inbox", "--id", &id])).is_none());
        // flags after positional are not parsed (Go flag stops)
        assert!(review_args_pub(&args(&["request", "text", "--to", "owl"])).is_none());
        // respond with optional text
        let resp = args(&[
            "respond",
            "--id",
            &id,
            "--revision",
            "2",
            "--state",
            "completed",
            "--op",
            "o2",
            "lgtm",
        ]);
        let m = review_args_pub(&resp).unwrap();
        assert_eq!(m["text"], "lgtm");
        let resp2 = args(&[
            "respond",
            "--id",
            &id,
            "--revision",
            "2",
            "--state",
            "completed",
            "--op",
            "o2",
        ]);
        assert!(review_args_pub(&resp2).unwrap().get("text").is_none());
    }

    #[test]
    fn stdin_key_rules() {
        let key = "a".repeat(64);
        assert_eq!(stdin_key(key.as_bytes(), false).unwrap(), key);
        assert_eq!(
            stdin_key(format!("{key}\n").as_bytes(), false).unwrap(),
            key
        );
        // uppercase hex passes the notice CLI check (the daemon rejects it later)
        let upper = "A".repeat(64);
        assert!(stdin_key(upper.as_bytes(), false).is_some());
        // review keys must be lowercase
        assert!(stdin_key(upper.as_bytes(), true).is_none());
        assert!(stdin_key(key.as_bytes(), true).is_some());
        // 67+ raw bytes fail before trimming
        let long = format!("{}x", " ".repeat(66));
        assert!(stdin_key(long.as_bytes(), false).is_none());
        assert!(stdin_key(b"short", false).is_none());
    }

    #[test]
    fn go_json_escaping_and_page_shape() {
        // Go escapes HTML characters and U+2028/29 in strings.
        assert_eq!(
            super::types::go_quote("a<b>&\u{2028}"),
            "\"a\\u003cb\\u003e\\u0026\\u2028\""
        );
        assert_eq!(super::types::go_quote("x\ny\t"), "\"x\\ny\\t\"");
        assert_eq!(super::types::go_quote("\u{8}\u{c}"), "\"\\u0008\\u000c\"");

        let page = NoticePage {
            version: 1,
            items: vec![JobNotice {
                id: 7,
                job: "j".into(),
                update: "u".into(),
                state: "completed".into(),
                summary: "s".into(),
                at_ms: 9,
            }],
            cursor: 7,
            ..Default::default()
        };
        assert_eq!(
            page.to_go_json(),
            r#"{"notices":1,"items":[{"id":7,"job":"j","update":"u","state":"completed","summary":"s","at_ms":9}],"cursor":7}"#
        );
        let rp = ReviewPage {
            items: vec![Review {
                id: "i".into(),
                state: "pending".into(),
                revision: 1,
                ..Default::default()
            }],
        };
        assert_eq!(
            rp.to_go_json(),
            r#"{"items":[{"id":"i","from":"","to":"","text":"","state":"pending","reply":"","revision":1,"created_ms":0,"updated_ms":0,"deadline_ms":0}]}"#
        );
    }

    #[test]
    fn migrate_is_idempotent() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        migrate(&db).unwrap();
        migrate(&db).unwrap(); // second open changes nothing
        // origin column exists for pre-upgrade databases too
        assert!(super::store::has_column(&db, "notice_route", "origin").unwrap());
    }

    #[test]
    fn prune_removes_expired_coordination_rows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        migrate(&db).unwrap();
        db.execute(
            "INSERT INTO agent(name,seat,last_seen_ms) VALUES('owl','s',0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO notice_route(grant_hash,owner_hash,issuer,name,job,deadline,retain_until,ttl_ms) VALUES('g','o','i','owl','j',1,10,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO send_receipt(scope,destination,client_id,fingerprint,message_id,accepted_ms) VALUES('s','d','k','f',1,-10000000)",
            [],
        )
        .unwrap();
        let mut db = db;
        prune(&mut db, 100).unwrap();
        let n: i64 = db
            .query_row("SELECT count(*) FROM notice_route", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let n: i64 = db
            .query_row("SELECT count(*) FROM send_receipt", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn notice_resume_rename_follows_origin() {
        let mut h = hub();
        agent(&mut h, "owl", "seat-owl");
        agent(&mut h, "fox", "seat-fox");
        let grant = notice_digest("g");
        let issuer = "i".to_owned();
        let owner = "o".to_owned();

        let mut c = notice_cmd("register");
        c.owner = owner.clone();
        c.issuer = issuer.clone();
        c.name = "owl".into();
        c.seat = "seat-owl".into();
        c.job = "j".into();
        c.grant = grant.clone();
        c.deadline = 2_000_000;
        c.origin = "origin-a".into();
        h.apply_notice(&c).unwrap();

        // resume without an origin cannot reattach
        let mut no_origin = notice_cmd("resume");
        no_origin.owner = owner.clone();
        no_origin.issuer = issuer.clone();
        no_origin.name = "owl".into();
        no_origin.seat = "seat-owl".into();
        assert_eq!(h.apply_notice(&no_origin).unwrap_err(), CoordError::NoRoute);

        // resume rebinds the route to the reconnected session's origin digest
        let mut r = notice_cmd("resume");
        r.owner = owner.clone();
        r.issuer = issuer.clone();
        r.name = "owl".into();
        r.seat = "seat-owl".into();
        r.origin = "origin-b".into();
        let p = h.apply_notice(&r).unwrap();
        assert_eq!(p.deadline_ms, 2_000_000);

        // rename moves the route only for the live origin
        let mut rn = notice_cmd("rename");
        rn.origin = "origin-b".into();
        rn.name = "fox".into();
        h.apply_notice(&rn).unwrap();
        let name: String =
            h.db.query_row(
                "SELECT name FROM notice_route WHERE grant_hash=?",
                rusqlite::params![grant],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "fox");
        // a stale origin is a silent no-op, matching Go's unchecked UPDATE
        let mut stale = notice_cmd("rename");
        stale.origin = "origin-a".into();
        stale.name = "owl".into();
        h.apply_notice(&stale).unwrap();
        let name: String =
            h.db.query_row(
                "SELECT name FROM notice_route WHERE grant_hash=?",
                rusqlite::params![grant],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "fox");
    }

    #[test]
    fn review_terminal_transitions_and_progress_quota() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        agent(&mut h, "owl", "seat-owl");
        for (owner, name, seat) in [
            ("fox-owner", "fox", "seat-fox"),
            ("owl-owner", "owl", "seat-owl"),
        ] {
            let mut b = review_cmd("bind", owner);
            b.name = name.into();
            b.seat = seat.into();
            h.apply_review(&b, Allow::Denied).unwrap();
        }
        let invite = |h: &mut Hub, op: &str| {
            let mut req = review_cmd("request", "fox-owner");
            req.to = "owl".into();
            req.text = "review?".into();
            req.op = op.into();
            req.ttl = 3600;
            h.apply_review(&req, Allow::Custom(&allow_all))
                .unwrap()
                .items
                .remove(0)
                .id
        };
        let respond = |h: &mut Hub, owner: &str, id: &str, revision: i64, state: &str, op: &str| {
            let mut r = review_cmd("respond", owner);
            r.id = id.into();
            r.revision = revision;
            r.state = state.into();
            r.op = op.into();
            h.apply_review(&r, Allow::Custom(&allow_all))
        };

        // pending -> declined is terminal
        let id = invite(&mut h, "t1");
        let page = respond(&mut h, "owl-owner", &id, 1, "declined", "t2").unwrap();
        assert_eq!(page.items[0].state, "declined");
        assert_eq!(
            respond(&mut h, "owl-owner", &id, 2, "accepted", "t3").unwrap_err(),
            CoordError::Conflict
        );

        // pending -> accepted -> failed
        let id = invite(&mut h, "t4");
        respond(&mut h, "owl-owner", &id, 1, "accepted", "t5").unwrap();
        let page = respond(&mut h, "owl-owner", &id, 2, "failed", "t6").unwrap();
        assert_eq!(page.items[0].state, "failed");

        // progress keeps accepted and bumps revision until the cap refuses
        let id = invite(&mut h, "t7");
        respond(&mut h, "owl-owner", &id, 1, "accepted", "t8").unwrap();
        let mut revision = 2;
        let mut quota = false;
        for n in 0..25 {
            match respond(
                &mut h,
                "owl-owner",
                &id,
                revision,
                "progress",
                &format!("p{n}"),
            ) {
                Ok(page) => revision = page.items[0].revision,
                Err(CoordError::Quota) => {
                    quota = true;
                    break;
                }
                Err(e) => panic!("unexpected review error: {e}"),
            }
        }
        assert!(quota);
    }

    fn writer_policy() -> MachinePolicy {
        MachinePolicy {
            role: "writer".into(),
            rooms: vec![],
            send: "private".into(),
            recipients: None,
            max_recipients: 0,
            sends_per_minute: 0,
            notices: false,
            reviews: true,
        }
    }

    fn live_limit() -> SendLimit {
        SendLimit {
            policy: Some(writer_policy()),
            read_only: false,
            to: vec![],
        }
    }

    #[test]
    fn review_live_policy_and_quota_bounds() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        agent(&mut h, "owl", "seat-owl");
        for (owner, name, seat) in [
            ("fox-owner", "fox", "seat-fox"),
            ("owl-owner", "owl", "seat-owl"),
        ] {
            let mut b = review_cmd("bind", owner);
            b.name = name.into();
            b.seat = seat.into();
            h.apply_review(&b, Allow::Denied).unwrap();
        }
        // Live issuer entries: mutating them simulates a policy reload.
        h.issuers.insert("issuer:fox-owner".into(), live_limit());
        h.issuers.insert("issuer:owl-owner".into(), live_limit());
        let request = |h: &mut Hub, op: &str| {
            let mut req = review_cmd("request", "fox-owner");
            req.to = "owl".into();
            req.text = "review?".into();
            req.op = op.into();
            req.ttl = 3600;
            h.apply_review(&req, Allow::Policy)
        };
        request(&mut h, "p0").unwrap();

        // Every live-policy denial surfaces as ReviewDenied, and restoring
        // the entry restores access without touching stored reviews.
        let fox = "issuer:fox-owner";
        let owl = "issuer:owl-owner";
        let mutators: [fn(&mut SendLimit); 5] = [
            |l| l.policy.as_mut().unwrap().reviews = false,
            |l| l.read_only = true,
            |l| l.to = vec!["someone-else".into()],
            |l| l.policy.as_mut().unwrap().send = "rooms".into(),
            |l| l.policy.as_mut().unwrap().recipients = Some(vec!["other".into()]),
        ];
        for mutate in mutators {
            let saved = h.issuers[fox].clone();
            mutate(h.issuers.get_mut(fox).unwrap());
            assert_eq!(
                request(&mut h, "deny").unwrap_err(),
                CoordError::ReviewDenied
            );
            h.issuers.insert(fox.into(), saved);
        }
        // Peer-side policy binds too: the reviewer may refuse the requester.
        let saved = h.issuers[owl].clone();
        h.issuers.get_mut(owl).unwrap().read_only = true;
        assert_eq!(
            request(&mut h, "deny-peer").unwrap_err(),
            CoordError::ReviewDenied
        );
        h.issuers.insert(owl.into(), saved);
        request(&mut h, "p1").unwrap();

        // Active-review quota: 100 pending invitations then refusal.
        for n in 2..100 {
            request(&mut h, &format!("q{n}")).unwrap();
        }
        assert_eq!(request(&mut h, "q100").unwrap_err(), CoordError::Quota);

        // Retained-review quota: filler rows at the cap refuse new requests.
        let mut h2 = hub();
        agent(&mut h2, "fox", "seat-fox");
        agent(&mut h2, "owl", "seat-owl");
        for (owner, name, seat) in [
            ("fox-owner", "fox", "seat-fox"),
            ("owl-owner", "owl", "seat-owl"),
        ] {
            let mut b = review_cmd("bind", owner);
            b.name = name.into();
            b.seat = seat.into();
            h2.apply_review(&b, Allow::Denied).unwrap();
        }
        h2.issuers.insert("issuer:fox-owner".into(), live_limit());
        h2.issuers.insert("issuer:owl-owner".into(), live_limit());
        h2.db
            .execute_batch(
                "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt WHERE x<4096)
                 INSERT INTO review_request(id,requester,reviewer,text,reply,state,revision,created_ms,updated_ms,deadline_ms,retain_until)
                 SELECT 'f'||x,NULL,NULL,'','','completed',1,0,0,0,9999999999999 FROM cnt",
            )
            .unwrap();
        let mut req = review_cmd("request", "fox-owner");
        req.to = "owl".into();
        req.text = "review?".into();
        req.op = "full".into();
        req.ttl = 3600;
        assert_eq!(
            h2.apply_review(&req, Allow::Policy).unwrap_err(),
            CoordError::Quota
        );
    }

    #[test]
    fn notice_update_quota_terminal_conflict_and_expiry() {
        let mut h = hub();
        h.now = 1_000_000;
        agent(&mut h, "owl", "seat-owl");
        let grant = notice_digest("g");
        let issuer = "i".to_owned();
        let owner = "o".to_owned();
        let mut c = notice_cmd("register");
        c.owner = owner.clone();
        c.issuer = issuer.clone();
        c.name = "owl".into();
        c.seat = "seat-owl".into();
        c.job = "j".into();
        c.grant = grant.clone();
        c.deadline = 1_000_000 + 60_000;
        h.apply_notice(&c).unwrap();

        let report = |h: &mut Hub, update: &str, state: &str, summary: &str| {
            let mut r = notice_cmd("report");
            r.grant = grant.clone();
            r.issuer = issuer.clone();
            r.update = update.into();
            r.state = state.into();
            r.summary = summary.into();
            r.now = h.now;
            h.apply_notice(&r)
        };
        // Twenty progress updates are accepted; the twenty-first hits quota.
        for i in 0..20 {
            report(&mut h, &format!("p{i}"), "progress", "w").unwrap();
        }
        assert_eq!(
            report(&mut h, "p20", "progress", "w").unwrap_err(),
            CoordError::Quota
        );
        // The terminal report still lands, and a competing terminal conflicts
        // (the sequential form of Go's terminal race).
        report(&mut h, "done", "completed", "ok").unwrap();
        assert_eq!(
            report(&mut h, "lost", "failed", "ok").unwrap_err(),
            CoordError::Conflict
        );

        // Past the route deadline reports are refused but the inbox keeps
        // the terminal result until pruning.
        h.now += 60_001;
        assert_eq!(
            report(&mut h, "late", "completed", "ok").unwrap_err(),
            CoordError::NoRoute
        );
        let mut poll = notice_cmd("poll");
        poll.owner = owner.clone();
        poll.issuer = issuer.clone();
        poll.now = h.now;
        let p = h.apply_notice(&poll).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].state, "completed");

        h.now += 24 * 3_600_000;
        prune(&mut h.db, h.now).unwrap();
        assert!(matches!(h.notice_issuer(&grant), Err(CoordError::NoRoute)));
        let mut poll = notice_cmd("poll");
        poll.owner = owner.clone();
        poll.issuer = issuer.clone();
        poll.cursor = p.cursor;
        poll.now = h.now;
        let p = h.apply_notice(&poll).unwrap();
        assert!(p.items.is_empty());
        assert!(p.gap);
    }

    /// A `Hub` on a file-backed database, like a real daemon store: two of
    /// these can race on the same path.
    fn file_hub(path: &std::path::Path) -> Hub {
        let db = Connection::open(path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        db.execute_batch(SCHEMA).unwrap();
        migrate(&db).unwrap();
        db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
        Hub::new(db, Default::default())
    }

    fn register_route(h: &mut Hub) {
        agent(h, "owl", "seat-owl");
        let grant = notice_digest("g");
        let mut c = notice_cmd("register");
        c.owner = "o".into();
        c.issuer = "i".into();
        c.name = "owl".into();
        c.seat = "seat-owl".into();
        c.job = "j".into();
        c.grant = grant;
        c.deadline = 1_060_000;
        h.apply_notice(&c).unwrap();
    }

    fn report_cmd(update: &str, state: &str) -> NoticeCommand {
        let mut r = notice_cmd("report");
        r.grant = notice_digest("g");
        r.issuer = "i".into();
        r.update = update.into();
        r.state = state.into();
        r.summary = "s".into();
        r.now = 1_000_000;
        r
    }

    #[test]
    fn notice_terminal_reports_race_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coord.db");
        let mut h1 = file_hub(&path);
        h1.now = 1_000_000;
        register_route(&mut h1);
        let mut h2 = file_hub(&path);
        h2.now = 1_000_000;

        let barrier = std::sync::Barrier::new(2);
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let done = |r: Result<NoticePage, CoordError>| r.map(|_| ()).map_err(|e| e.to_string());
        std::thread::scope(|s| {
            let (tx1, tx2, b) = (tx.clone(), tx.clone(), &barrier);
            s.spawn(move || {
                b.wait();
                tx1.send(done(h1.apply_notice(&report_cmd("done", "completed"))))
                    .unwrap();
            });
            s.spawn(move || {
                b.wait();
                tx2.send(done(h2.apply_notice(&report_cmd("lost", "failed"))))
                    .unwrap();
            });
        });
        drop(tx);
        let results: Vec<_> = rx.iter().collect();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "exactly one terminal report may commit: {results:?}"
        );

        // Whatever order the race resolved in, the inbox holds one terminal.
        let mut h3 = file_hub(&path);
        h3.now = 1_000_000;
        let mut poll = notice_cmd("poll");
        poll.owner = "o".into();
        poll.issuer = "i".into();
        poll.now = 1_000_000;
        let p = h3.apply_notice(&poll).unwrap();
        assert_eq!(p.items.len(), 1);
        assert!(matches!(p.items[0].state.as_str(), "completed" | "failed"));
    }

    #[test]
    fn review_respond_and_cancel_race_consistently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coord.db");
        let mut h1 = file_hub(&path);
        h1.now = 1_000_000;
        agent(&mut h1, "fox", "seat-fox");
        agent(&mut h1, "owl", "seat-owl");
        for (owner, name, seat) in [
            ("fox-owner", "fox", "seat-fox"),
            ("owl-owner", "owl", "seat-owl"),
        ] {
            let mut b = review_cmd("bind", owner);
            b.name = name.into();
            b.seat = seat.into();
            h1.apply_review(&b, Allow::Denied).unwrap();
        }
        let mut req = review_cmd("request", "fox-owner");
        req.to = "owl".into();
        req.text = "review?".into();
        req.op = "race".into();
        req.ttl = 3600;
        let page = h1.apply_review(&req, Allow::Custom(&allow_all)).unwrap();
        let id = page.items[0].id.clone();
        let mut respond = review_cmd("respond", "owl-owner");
        respond.id = id.clone();
        respond.revision = 1;
        respond.state = "accepted".into();
        respond.op = "accept".into();
        let accepted = h1
            .apply_review(&respond, Allow::Custom(&allow_all))
            .unwrap();
        respond.revision = accepted.items[0].revision;
        respond.state = "completed".into();
        respond.op = "done".into();
        let mut cancel = review_cmd("task_cancel", "fox-owner");
        cancel.id = id.clone();

        let mut h2 = file_hub(&path);
        let mut h3 = file_hub(&path);
        let barrier = std::sync::Barrier::new(3);
        let race = |hub: &mut Hub, cmd: &ReviewCommand| {
            barrier.wait();
            hub.apply_review(cmd, Allow::Custom(&allow_all))
        };
        let (done, stopped, replay) = std::thread::scope(|s| {
            let done = s.spawn(|| race(&mut h1, &respond));
            let stopped = s.spawn(|| race(&mut h2, &cancel));
            let replay = s.spawn(|| race(&mut h3, &cancel));
            (
                done.join().unwrap(),
                stopped.join().unwrap(),
                replay.join().unwrap(),
            )
        });

        let mut status = review_cmd("task_status", "fox-owner");
        status.id = id;
        let mut reopened = file_hub(&path);
        assert_eq!(
            reopened.apply_review(&status, Allow::Denied),
            Err(CoordError::ReviewDenied)
        );
        let current = reopened
            .apply_review(&status, Allow::Custom(&allow_all))
            .unwrap();
        assert_eq!(current.items.len(), 1);
        assert_eq!(stopped.unwrap(), current);
        assert_eq!(replay.unwrap(), current);
        assert_eq!(current.items[0].revision, respond.revision + 1);
        match current.items[0].state.as_str() {
            "completed" => assert_eq!(done.unwrap(), current),
            "cancelled" => assert_eq!(done.unwrap_err(), CoordError::Conflict),
            state => panic!("review stayed active after the race: {state}"),
        }
    }

    #[test]
    fn failed_commit_rolls_back_and_leaves_the_connection_usable() {
        let mut h = hub();
        agent(&mut h, "fox", "seat-fox");
        // A deferred constraint fails only after the binding has been written.
        h.db.execute_batch(
            "CREATE TABLE fail_commit (name TEXT REFERENCES agent(name) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER fail_binding AFTER INSERT ON review_binding BEGIN
                 INSERT INTO fail_commit VALUES ('missing');
             END;",
        ).unwrap();
        let mut bind = review_cmd("bind", "fox-owner");
        bind.name = "fox".into();
        bind.seat = "seat-fox".into();
        assert!(matches!(
            h.apply_review(&bind, Allow::Denied),
            Err(CoordError::Db(_))
        ));
        assert!(h.db.is_autocommit());
        assert_eq!(
            h.db.query_row("SELECT count(*) FROM review_binding", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        h.db.execute_batch("DROP TRIGGER fail_binding").unwrap();
        h.apply_review(&bind, Allow::Denied).unwrap();
        h.apply_review(&review_cmd("bound", "fox-owner"), Allow::Denied)
            .unwrap();
    }

    #[test]
    fn review_budget_denial_is_atomic_under_race() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coord.db");
        let mut h1 = file_hub(&path);
        h1.now = 1_000_000;
        agent(&mut h1, "fox", "seat-fox");
        agent(&mut h1, "owl", "seat-owl");
        for (owner, name, seat) in [
            ("fox-owner", "fox", "seat-fox"),
            ("owl-owner", "owl", "seat-owl"),
        ] {
            let mut b = review_cmd("bind", owner);
            b.name = name.into();
            b.seat = seat.into();
            h1.apply_review(&b, Allow::Denied).unwrap();
        }
        let mut h2 = file_hub(&path);
        h2.now = 1_000_000;
        // The send-budget gate is set by the caller before the store call;
        // two racing invitations must both be refused without side effects.
        h1.budget_exhausted = true;
        h2.budget_exhausted = true;
        let mut a = review_cmd("request", "fox-owner");
        a.to = "owl".into();
        a.text = "one".into();
        a.op = "ba".into();
        a.ttl = 3600;
        let mut b = review_cmd("request", "fox-owner");
        b.to = "owl".into();
        b.text = "two".into();
        b.op = "bb".into();
        b.ttl = 3600;

        let barrier = std::sync::Barrier::new(2);
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let done = |r: Result<ReviewPage, CoordError>| r.map(|_| ()).map_err(|e| e.to_string());
        std::thread::scope(|s| {
            let (tx1, tx2, br) = (tx.clone(), tx.clone(), &barrier);
            s.spawn(move || {
                br.wait();
                tx1.send(done(h1.apply_review(&a, Allow::Custom(&allow_all))))
                    .unwrap();
            });
            s.spawn(move || {
                br.wait();
                tx2.send(done(h2.apply_review(&b, Allow::Custom(&allow_all))))
                    .unwrap();
            });
        });
        drop(tx);
        let results: Vec<_> = rx.iter().collect();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.is_err()));

        // Neither denied invitation left a review or a journal row behind.
        let h3 = file_hub(&path);
        let n: i64 = h3
            .db
            .query_row("SELECT count(*) FROM review_request", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let n: i64 = h3
            .db
            .query_row("SELECT count(*) FROM review_operation", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn review_state_survives_db_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coord.db");
        let id;
        {
            let mut h = file_hub(&path);
            h.now = 1_000_000;
            agent(&mut h, "fox", "seat-fox");
            agent(&mut h, "owl", "seat-owl");
            for (owner, name, seat) in [
                ("fox-owner", "fox", "seat-fox"),
                ("owl-owner", "owl", "seat-owl"),
            ] {
                let mut b = review_cmd("bind", owner);
                b.name = name.into();
                b.seat = seat.into();
                h.apply_review(&b, Allow::Denied).unwrap();
            }
            let mut req = review_cmd("request", "fox-owner");
            req.to = "owl".into();
            req.text = "review?".into();
            req.op = "reopen".into();
            req.ttl = 3600;
            id = h
                .apply_review(&req, Allow::Custom(&allow_all))
                .unwrap()
                .items[0]
                .id
                .clone();
        }
        let mut h = file_hub(&path);
        h.now = 1_000_000 + 1;
        let mut st = review_cmd("task_status", "fox-owner");
        st.id = id.clone();
        st.now = h.now;
        let page = h.apply_review(&st, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items[0].state, "pending");
        let mut inbox = review_cmd("inbox", "owl-owner");
        inbox.now = h.now;
        let page = h.apply_review(&inbox, Allow::Custom(&allow_all)).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, id);
    }

    #[test]
    fn notice_routes_survive_db_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coord.db");
        {
            let mut h = file_hub(&path);
            h.now = 1_000_000;
            register_route(&mut h);
            h.apply_notice(&report_cmd("done", "completed")).unwrap();
        }
        // Reopen like store.Open + migrate: routes and terminal updates persist.
        let mut h = file_hub(&path);
        h.now = 1_000_000 + 1;
        let mut poll = notice_cmd("poll");
        poll.owner = "o".into();
        poll.issuer = "i".into();
        poll.now = h.now;
        let p = h.apply_notice(&poll).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].state, "completed");
        let mut ack = notice_cmd("ack");
        ack.owner = "o".into();
        ack.issuer = "i".into();
        ack.cursor = p.cursor;
        ack.now = h.now;
        h.apply_notice(&ack).unwrap();
        let mut status = notice_cmd("status");
        status.grant = notice_digest("g");
        status.issuer = "i".into();
        status.now = h.now;
        let p = h.apply_notice(&status).unwrap();
        assert!(p.acknowledged);
    }

    // Thin wrappers so tests can call the private arg parsers.
    fn notice_args_pub(args: &[String]) -> (Map<String, Value>, bool) {
        notice_args(args).map(|m| (m, true)).unwrap_or_default()
    }
    fn review_args_pub(args: &[String]) -> Option<Map<String, Value>> {
        review_args(args)
    }
}
