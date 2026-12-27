#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use boki_remote::{
    BokiPhones, MethodRefusal, PHONE_REMOTE_METHODS, PhoneRemoteMethod, RemoteBridgeHandler,
    RemoteRpcError, RemoteRpcResult, sanitize_bridge_event, sanitize_call_result,
    validate_phone_call,
};
use byok_remote::{Access, PhoneBridge as _};
use byok_wire::direct_channel::PhoneId;
use serde_json::{Value, json};

#[test]
fn contract_allows_exact_13_methods_and_classifies_mutating_writes() {
    assert_eq!(PHONE_REMOTE_METHODS.len(), 13);
    let mut mutating = Vec::new();
    let mut readonly = Vec::new();

    for &name in PHONE_REMOTE_METHODS {
        let method = PhoneRemoteMethod::parse(name).unwrap();
        assert_eq!(method.as_str(), name);
        if method.requires_commit_fence() {
            mutating.push(name);
        } else {
            readonly.push(name);
        }
    }

    assert_eq!(
        mutating,
        vec![
            "thread.open",
            "thread.send",
            "thread.cancel",
            "thread.decideCard",
            "activity.approve",
            "activity.reject",
            "thread.act",
        ]
    );
    assert_eq!(
        readonly,
        vec![
            "status",
            "board.view",
            "thread.report",
            "thread.markViewed",
            "activity.cards",
            "activity.card",
        ]
    );

    // Excluded and desktop-only methods must return remote_method_forbidden.
    for forbidden in [
        "thread.cancelCard",
        "bot.save",
        "bot.setAutonomy",
        "bot.archive",
        "routine.setLifecycle",
        "group.save",
        "watch.view",
        "watch.setState",
        "keys.submit",
        "settings.get",
        "permissions.setToolDecision",
        "agents.signInStart",
        "shell.startFresh",
        "usage.view",
        "product.call",
    ] {
        let err = PhoneRemoteMethod::parse(forbidden).unwrap_err();
        assert_eq!(err.code(), "remote_method_forbidden", "method={forbidden}");
        assert!(err.setup_hint().is_some(), "method={forbidden}");
    }

    let unknown = PhoneRemoteMethod::parse("evil.exec").unwrap_err();
    assert_eq!(
        unknown,
        MethodRefusal::Unknown {
            method: "evil.exec".to_owned()
        }
    );
    assert_eq!(unknown.code(), "unknown_method");
}

#[test]
fn contract_thread_act_permits_ask_answer_only() {
    // Allowed Ask answer.
    let valid = json!({
        "botId": "b1",
        "itemKey": "q42",
        "action": "answer",
        "actionKey": "ak-1",
        "values": { "answer": "yes" }
    });
    assert_eq!(
        validate_phone_call("thread.act", &valid).unwrap(),
        PhoneRemoteMethod::ThreadAct
    );

    // Widget actions, non-answer actions, AlwaysAllow, keys/persona/autonomy/archive/settings refused.
    for bad in [
        json!({ "itemKey": "w1", "action": "answer" }),
        json!({ "itemKey": "q42", "action": "submit" }),
        json!({ "itemKey": "q", "action": "answer" }),
        json!({ "itemKey": "q42", "action": "AlwaysAllow" }),
        json!({ "itemKey": "q42", "action": "answer", "alwaysAllow": true }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "always_allow": true } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "grant": "AlwaysAllow" } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "apiKey": "sk-123" } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "modelKey": "m1" } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "persona": "evil" } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "autonomy": "auto" } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "archive": true } }),
        json!({ "itemKey": "q42", "action": "answer", "values": { "systemSettings": {} } }),
    ] {
        let err = validate_phone_call("thread.act", &bad).unwrap_err();
        assert_eq!(err.code(), "remote_method_forbidden", "params={bad}");
    }

    // AlwaysAllow must also be refused on activity.approve / thread.decideCard.
    for method in ["activity.approve", "thread.decideCard"] {
        let err = validate_phone_call(method, &json!({ "decision": "AlwaysAllow" })).unwrap_err();
        assert_eq!(err.code(), "remote_method_forbidden");
    }
}

#[test]
fn phone_sanitize_strips_paths_oauth_tokens_and_raw_trees() {
    let report = sanitize_call_result(
        PhoneRemoteMethod::ThreadReport,
        Ok(json!({
            "rev": 5,
            "summary": {
                "blockCount": 1,
                "readyBlockCount": 1,
                "degradedBlockCount": 0,
                "asOf": "2026-12-25"
            },
            "items": [{ "ref": "r1", "rawData": "secret" }],
            "surface": { "root": { "nodes": ["secret-tree"] } },
            "tree": { "secret": true }
        })),
    );
    assert_eq!(report["ok"], true);
    let r = &report["result"];
    assert_eq!(r["rev"], 5);
    assert!(r.get("surface").is_none());
    assert!(r.get("tree").is_none());
    assert!(r["items"][0].get("rawData").is_none());
    assert_eq!(r["items"][0]["ref"], "r1");

    let board = sanitize_call_result(
        PhoneRemoteMethod::BoardView,
        Ok(json!({
            "bots": [],
            "roles": [],
            "models": [],
            "providerLabels": [{ "key": "p", "label": "Model", "secret": "sk-proj-ABCDEFGHIJKLMNOP" }],
            "groups": [],
            "needsYou": 1,
            "busy": false,
            "deviceName": "Dev",
            "thread": {
                "botId": "b1",
                "threadId": "t1",
                "thread": {
                    "id": "t1",
                    "botId": "b1",
                    "origin": "owner",
                    "title": "Check /Users/alice/secrets and /home/bob/key and C:\\Users\\eve\\a.txt and https://accounts.google.com/o/oauth2/v2/auth?client_id=x&redirect_uri=y and Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig1234567890 and sk-ant-api03-1234567890abcdef and api_key=supersecret",
                    "state": "open",
                    "status": "needs_you",
                    "at": 100,
                    "approvals": [],
                    "memoryWarning": { "turnId": "u1", "paths": ["/Users/alice/MEMORY.md"] }
                },
                "items": [
                    {
                        "kind": "reply",
                        "key": "m1",
                        "text": "Docs at https://example.com/docs and verify at https://github.com/login/device?user_code=ABCD-1234",
                        "at": 100,
                        "folded": false,
                        "forwardable": true
                    },
                    {
                        "kind": "widget",
                        "key": "w1",
                        "rev": 1,
                        "component": "chart",
                        "folded": false,
                        "surface": { "raw": true },
                        "actions": { "dangerous": {} }
                    },
                    {
                        "kind": "report",
                        "key": "rp1",
                        "rev": 1,
                        "title": "Q4",
                        "layout": "report",
                        "subjects": [],
                        "envelope": null,
                        "folded": false,
                        "gathering": { "secret": true },
                        "tree": { "raw": true }
                    },
                    { "kind": "page", "key": "p1", "html": "<script/>" }
                ],
                "artifacts": ["w1", "rp1", "p1"],
                "cancellable": [],
                "forwardTargets": []
            }
        })),
    );
    let dumped = board.to_string();
    for forbidden in [
        "/Users/alice",
        "/home/bob",
        "C:\\Users\\eve",
        "accounts.google.com/o/oauth2",
        "github.com/login/device",
        "user_code",
        "eyJhbGciOiJIUzI1NiJ9",
        "sk-ant-api03",
        "supersecret",
        "sk-proj-",
        "MEMORY.md",
        "secret-tree",
        "dangerous",
        "<script/>",
    ] {
        assert!(
            !dumped.contains(forbidden),
            "leaked {forbidden} in {dumped}"
        );
    }
    // Allowed benign values survive.
    assert!(dumped.contains("https://example.com/docs"));
    assert_eq!(board["result"]["providerLabels"][0]["label"], "Model");
    assert_eq!(
        board["result"]["thread"]["thread"]["memoryWarning"]["paths"],
        json!([])
    );

    // Events: `watch.auth` / unknown rejected, `changed` preserved, `draft.error` normalized.
    assert!(sanitize_bridge_event(&json!({ "event": "watch.auth", "url": "https://x" })).is_none());
    assert_eq!(
        sanitize_bridge_event(&json!({ "kind": "changed", "seq": 7, "extra": "drop" })),
        Some(json!({ "kind": "changed", "seq": 7 }))
    );
    let draft = sanitize_bridge_event(&json!({
        "kind": "draft",
        "botId": "b1",
        "threadId": "t1",
        "turnId": "u1",
        "revision": 2,
        "draft": { "text": "See ~/secret.pem", "state": "failed", "error": "boom /Users/alice" }
    }))
    .unwrap();
    assert_eq!(draft["draft"]["error"], "Draft failed");
    assert!(!draft.to_string().contains("secret.pem"));
    assert!(!draft.to_string().contains("/Users/alice"));
}

/// Answers `status` with a field that no phone may see, and fails every other call.
#[derive(Default)]
struct Raw(AtomicUsize);

impl RemoteBridgeHandler for Raw {
    fn call<'a>(
        &'a self,
        _phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        _params: Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if method == PhoneRemoteMethod::Status {
                Ok(json!({ "state": "running", "pid": 4242, "activeWork": 1, "secretField": "x" }))
            } else {
                Err(RemoteRpcError::new("secret_internal_code"))
            }
        })
    }
}

#[tokio::test]
async fn the_sdk_gets_only_listed_calls_and_filtered_answers() {
    let raw = Arc::new(Raw::default());
    let phones = BokiPhones(Arc::clone(&raw) as Arc<dyn RemoteBridgeHandler>);
    let phone: PhoneId = serde_json::from_value(json!("A".repeat(43))).unwrap();

    for (method, params) in [
        ("bot.save", json!({})),
        (
            "thread.act",
            json!({ "threadId": "t", "itemKey": "w1", "action": "answer" }),
        ),
    ] {
        let Err(refused) = phones.admit(&phone, method, params) else {
            panic!("{method} was admitted");
        };
        assert_eq!(refused.0["ok"], false, "{method}");
        assert_eq!(refused.0["code"], "remote_method_forbidden", "{method}");
        assert!(refused.0["setupHint"].is_string(), "{method}");
    }
    assert_eq!(raw.0.load(Ordering::SeqCst), 0);

    let Ok(status) = phones.admit(&phone, "status", json!({})) else {
        panic!("status was refused");
    };
    assert!(matches!(status.access, Access::Read));
    let answer = status.run.await.0;
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["state"], "running");
    assert!(answer["result"].get("secretField").is_none());

    let send = json!({ "threadId": "t", "text": "hi", "requestKey": "k" });
    let Ok(send) = phones.admit(&phone, "thread.send", send) else {
        panic!("thread.send was refused");
    };
    assert!(matches!(send.access, Access::Write));
    let answer = send.run.await.0;
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["message"], "Request failed");
    assert_eq!(answer["code"], "method_failed");

    assert!(
        phones
            .event(&json!({ "event": "watch.auth", "url": "https://x" }))
            .is_none()
    );
    let changed = json!({ "kind": "changed", "seq": 42, "secretField": "x" });
    assert_eq!(
        phones.event(&changed).unwrap().0,
        json!({ "kind": "changed", "seq": 42 })
    );
}
