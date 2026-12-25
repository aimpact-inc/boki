//! Strict allowlist outbound projection and redaction for all RPC replies and pushed events sent
//! to paired phones.
//!
//! Provenance (TypeScript `byok-sdk`):
//! - `examples/desktop-bot-app/src/host/connect/phone-sanitize.ts:1-1426`
//!   (`PHONE_RESULT_PROJECTORS`, `sanitizePhoneCallResult`, `sanitizePhoneBridgeEvent`).
//! - `examples/desktop-bot-app/src/host/conversation/card-sanitize.ts:1-61`
//!   (`containsLocalFilesystemPath`, `redactLocalFilesystemPaths`, `sanitizeCardDisplayText`).
//!
//! Invariant protected: no host absolute filesystem path (`/Users/...`, `/home/...`, `C:\...`,
//! `\\server\share`, `~/...`, `file://...`), OAuth / device-code verification URL, Bearer / API /
//! JWT / secret token, or unauthorized raw report / widget tree ever leaves the Host toward a phone.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::contract::PhoneRemoteMethod;

const EXTENSION_CARD_MAX_TITLE: usize = 120;
const EXTENSION_CARD_MAX_TARGET: usize = 160;
const EXTENSION_CARD_MAX_FIELDS: usize = 8;
const EXTENSION_CARD_MAX_FIELD_LABEL: usize = 48;
const EXTENSION_CARD_MAX_FIELD_VALUE: usize = 200;
const EXTENSION_CARD_MAX_RESULT_SUMMARY: usize = 240;

const LOCAL_PATH_PLACEHOLDER: &str = "<local-path>";
const REDACTED_PLACEHOLDER: &str = "[redacted]";

struct Patterns {
    file_uri: Regex,
    win_drive: Regex,
    unc_path: Regex,
    home_path: Regex,
    posix_abs: Regex,
    posix_root: Regex,
    auth_scheme: Regex,
    jwt: Regex,
    api_prefixes: Regex,
    secret_kv: Regex,
    url_generic: Regex,
    control: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    #[allow(clippy::expect_used)]
    PATTERNS.get_or_init(|| Patterns {
        file_uri: Regex::new(r"(?i-u:file://)[^\s\x22'`<>]+").expect("valid file_uri regex"),
        win_drive: Regex::new(r#"(^|[\s"'(=:,])[A-Za-z]:[\\/][^\s"'`<>]*"#)
            .expect("valid win_drive regex"),
        unc_path: Regex::new(r#"(^|[\s"'(=:,])\\\\[^\s\\"'`<>]+\\[^\s"'`<>]*"#)
            .expect("valid unc_path regex"),
        home_path: Regex::new(r#"(^|[\s"'(=:,])~/[^\s"'`<>]*"#).expect("valid home_path regex"),
        posix_abs: Regex::new(
            r#"(^|[\s"'(=:,])/(?:[A-Za-z0-9._~-]+/)+[A-Za-z0-9._~-]*"#,
        )
        .expect("valid posix_abs regex"),
        posix_root: Regex::new(
            r#"(^|[\s"'(=:,])/(?:Users|home|tmp|var|etc|private|opt|root|Volumes|mnt)(?:/[^\s"'`<>]*)?"#,
        )
        .expect("valid posix_root regex"),
        auth_scheme: Regex::new(r"\b(?i-u:Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{8,}")
            .expect("valid auth_scheme regex"),
        jwt: Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")
            .expect("valid jwt regex"),
        api_prefixes: Regex::new(
            r"\b(?:sk-(?:ant-|proj-)?[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9_]{16,}|github_pat_[A-Za-z0-9_]{20,}|AIza[0-9A-Za-z_-]{20,}|(?:AKIA|ASIA)[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{10,}|glpat-[A-Za-z0-9_-]{16,}|hf_[A-Za-z0-9]{16,}|byok_[A-Za-z0-9_-]{16,})\b",
        )
        .expect("valid api_prefixes regex"),
        secret_kv: Regex::new(
            r#"\b(?i-u:api_?key|access_?token|refresh_?token|id_?token|client_?secret|password|secret|authorization)(\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;&"']+)"#,
        )
        .expect("valid secret_kv regex"),
        url_generic: Regex::new(r#"(?i-u:https?)://[^\s"'`<>)]+"#).expect("valid url_generic regex"),
        control: Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]").expect("valid control regex"),
    })
}

/// Detects host absolute filesystem paths or `file://` URIs (`card-sanitize.ts:26-33`).
pub fn contains_local_filesystem_path(text: &str) -> bool {
    let p = patterns();
    p.file_uri.is_match(text)
        || p.win_drive.is_match(text)
        || p.unc_path.is_match(text)
        || p.home_path.is_match(text)
        || p.posix_abs.is_match(text)
        || p.posix_root.is_match(text)
}

fn is_sensitive_url(url_str: &str) -> bool {
    let lower = url_str.to_ascii_lowercase();
    const SENSITIVE_MARKERS: &[&str] = &[
        "/oauth",
        "oauth2",
        "device_code",
        "user_code",
        "verification_uri",
        "verification_url",
        "/authorize",
        "/login/device",
        "accounts.google.com/o/",
        "login.microsoftonline.com",
        "code_challenge",
        "client_secret",
        "redirect_uri",
        "access_token=",
        "refresh_token=",
        "id_token=",
        "api_key=",
        "apikey=",
        "x-amz-signature=",
        "sig=",
        "signature=",
        "token=",
        "secret=",
        "device?user_code",
        "activate?user_code",
    ];
    if SENSITIVE_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if let Ok(parsed) = url::Url::parse(url_str)
        && let Some(query) = parsed.query()
    {
        for pair in query.split('&') {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            if matches!(
                key.as_str(),
                "code"
                    | "token"
                    | "access_token"
                    | "refresh_token"
                    | "id_token"
                    | "api_key"
                    | "apikey"
                    | "secret"
                    | "client_secret"
                    | "user_code"
                    | "device_code"
                    | "sig"
                    | "signature"
                    | "x-amz-signature"
            ) {
                return true;
            }
        }
    }
    false
}

fn has_auth_material(text: &str) -> bool {
    let p = patterns();
    if p.auth_scheme.is_match(text)
        || p.jwt.is_match(text)
        || p.api_prefixes.is_match(text)
        || p.secret_kv.is_match(text)
    {
        return true;
    }
    p.url_generic
        .find_iter(text)
        .any(|m| is_sensitive_url(m.as_str()))
}

/// Scrubs host absolute filesystem paths, OAuth / device-code verification URLs, and Bearer / API /
/// JWT / key-value secret tokens from outbound display strings.
pub fn redact_sensitive_text(raw: &str) -> String {
    let p = patterns();
    let mut out = p.control.replace_all(raw, " ").into_owned();

    // Redact sensitive URLs BEFORE POSIX path matching so URL paths are classified accurately.
    out = p
        .url_generic
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let matched = caps.get(0).map_or("", |m| m.as_str());
            if is_sensitive_url(matched) {
                REDACTED_PLACEHOLDER.to_owned()
            } else {
                matched.to_owned()
            }
        })
        .into_owned();

    out = p
        .auth_scheme
        .replace_all(&out, REDACTED_PLACEHOLDER)
        .into_owned();
    out = p.jwt.replace_all(&out, REDACTED_PLACEHOLDER).into_owned();
    out = p
        .api_prefixes
        .replace_all(&out, REDACTED_PLACEHOLDER)
        .into_owned();
    out = p
        .secret_kv
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let key_prefix = caps
                .get(0)
                .map_or("", |m| m.as_str())
                .split_once(caps.get(1).map_or("=", |m| m.as_str()))
                .map_or("", |(k, _)| k);
            let sep = caps.get(1).map_or("=", |m| m.as_str());
            format!("{key_prefix}{sep}{REDACTED_PLACEHOLDER}")
        })
        .into_owned();

    out = p
        .file_uri
        .replace_all(&out, LOCAL_PATH_PLACEHOLDER)
        .into_owned();
    out = p
        .win_drive
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            format!(
                "{}{LOCAL_PATH_PLACEHOLDER}",
                caps.get(1).map_or("", |m| m.as_str())
            )
        })
        .into_owned();
    out = p
        .unc_path
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            format!(
                "{}{LOCAL_PATH_PLACEHOLDER}",
                caps.get(1).map_or("", |m| m.as_str())
            )
        })
        .into_owned();
    out = p
        .home_path
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            format!(
                "{}{LOCAL_PATH_PLACEHOLDER}",
                caps.get(1).map_or("", |m| m.as_str())
            )
        })
        .into_owned();
    out = p
        .posix_abs
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            format!(
                "{}{LOCAL_PATH_PLACEHOLDER}",
                caps.get(1).map_or("", |m| m.as_str())
            )
        })
        .into_owned();
    out = p
        .posix_root
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            format!(
                "{}{LOCAL_PATH_PLACEHOLDER}",
                caps.get(1).map_or("", |m| m.as_str())
            )
        })
        .into_owned();

    out
}

fn sanitize_card_display_text(raw: Option<&Value>, max_len: usize) -> Option<String> {
    let text = raw?.as_str()?;
    if patterns().control.is_match(text) {
        return None;
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() || collapsed.chars().count() > max_len {
        return None;
    }
    if contains_local_filesystem_path(&collapsed) || has_auth_material(&collapsed) {
        return None;
    }
    Some(collapsed)
}

fn clean_str(raw: Option<&Value>) -> Option<String> {
    raw.and_then(Value::as_str).map(redact_sensitive_text)
}

fn finite_num(raw: Option<&Value>) -> Option<Value> {
    let n = raw?.as_number()?;
    n.as_f64()
        .is_some_and(f64::is_finite)
        .then(|| Value::Number(n.clone()))
}

fn error_label(code: &str) -> &'static str {
    match code {
        "bridge_version_mismatch" => "Bridge version mismatch",
        "hello_required" => "Handshake required",
        "unknown_method" => "Unknown method",
        "invalid_message" => "Invalid message",
        "host_exited" => "Host stopped",
        "invalid_params" => "Invalid request parameters",
        "google_expired" => "Google connection expired",
        "drive_not_connected" => "Google Drive is not connected",
        "drive_failed" => "Google Drive request failed",
        "microsoft_expired" => "Microsoft connection expired",
        "onedrive_not_connected" => "OneDrive is not connected",
        "onedrive_failed" => "OneDrive request failed",
        "wechat_not_connected" => "WeChat is not connected",
        "wechat_waiting_hello" => "Send one message to the WeChat bot first",
        "dingtalk_robot_not_connected" => "DingTalk robot is not connected",
        "dingtalk_robot_waiting_hello" => "Send one message to the DingTalk robot first",
        "wecom_robot_not_connected" => "WeCom robot is not connected",
        "wecom_robot_waiting_hello" => "Send one message to the WeCom robot first",
        "wecom_robot_used_elsewhere" => "WeCom robot is connected on another device",
        _ => "Request failed",
    }
}

/// Projects an RPC call outcome into the closed phone wire envelope (`phone-sanitize.ts:1388-1425`).
pub fn sanitize_call_result(
    method: PhoneRemoteMethod,
    result: Result<Value, (&str, Option<&str>)>,
) -> Value {
    match result {
        Err((code, setup_hint)) => {
            if code == "remote_method_forbidden" {
                json!({
                    "ok": false,
                    "code": "remote_method_forbidden",
                    "message": "Use the desktop app for this action.",
                    "setupHint": setup_hint.unwrap_or("desktop"),
                })
            } else {
                let normalized_code = match code {
                    "bridge_version_mismatch"
                    | "hello_required"
                    | "unknown_method"
                    | "invalid_message"
                    | "host_exited"
                    | "invalid_params"
                    | "google_expired"
                    | "drive_not_connected"
                    | "drive_failed"
                    | "microsoft_expired"
                    | "onedrive_not_connected"
                    | "onedrive_failed"
                    | "wechat_not_connected"
                    | "wechat_waiting_hello"
                    | "dingtalk_robot_not_connected"
                    | "dingtalk_robot_waiting_hello"
                    | "wecom_robot_not_connected"
                    | "wecom_robot_waiting_hello"
                    | "wecom_robot_used_elsewhere" => code,
                    _ => "method_failed",
                };
                json!({
                    "ok": false,
                    "code": normalized_code,
                    "message": error_label(normalized_code),
                })
            }
        }
        Ok(raw) => match sanitize_method_result(method, &raw) {
            Some(projected) => json!({ "ok": true, "result": projected }),
            None => json!({
                "ok": false,
                "code": "method_failed",
                "message": "Request failed",
            }),
        },
    }
}

/// Projects a raw Host method result through the strict per-method allowlist
/// (`phone-sanitize.ts:1336-1350`). Returns `None` if the shape is invalid (fail closed).
pub fn sanitize_method_result(method: PhoneRemoteMethod, raw: &Value) -> Option<Value> {
    match method {
        PhoneRemoteMethod::Status => project_host_state(raw),
        PhoneRemoteMethod::BoardView => project_board_view(raw),
        PhoneRemoteMethod::ThreadReport => project_report_read(raw),
        PhoneRemoteMethod::ThreadMarkViewed
        | PhoneRemoteMethod::ThreadDecideCard
        | PhoneRemoteMethod::ActivityApprove
        | PhoneRemoteMethod::ActivityReject => raw.is_null().then_some(Value::Null),
        PhoneRemoteMethod::ActivityCards => project_activity_cards(raw),
        PhoneRemoteMethod::ActivityCard => project_activity_card(raw),
        PhoneRemoteMethod::ThreadOpen => {
            let thread_id = raw.as_object()?.get("threadId")?.as_str()?;
            Some(json!({ "threadId": thread_id }))
        }
        PhoneRemoteMethod::ThreadSend => {
            let turn_id = raw.as_object()?.get("turnId")?.as_str()?;
            Some(json!({ "turnId": turn_id }))
        }
        PhoneRemoteMethod::ThreadCancel => project_thread_cancel(raw),
        PhoneRemoteMethod::ThreadAct => {
            if raw.is_null() {
                return Some(Value::Null);
            }
            let turn_id = raw.as_object()?.get("turnId")?.as_str()?;
            Some(json!({ "turnId": turn_id }))
        }
    }
}

/// Closed sanitizer for pushed `RemoteBridgeEvent`s (`phone-sanitize.ts:1357-1381`).
///
/// Accepts strictly `state`, `changed`, and `draft` events; drops unlisted fields and any event
/// containing `"event"` (such as `watch.auth` login challenges).
pub fn sanitize_bridge_event(event: &Value) -> Option<Value> {
    let obj = event.as_object()?;
    if obj.contains_key("event") {
        return None;
    }
    match obj.get("kind")?.as_str()? {
        "state" => {
            let state = project_host_state(obj.get("state")?)?;
            Some(json!({ "kind": "state", "state": state }))
        }
        "changed" => {
            let seq = finite_num(obj.get("seq"))?;
            Some(json!({ "kind": "changed", "seq": seq }))
        }
        "draft" => {
            let bot_id = obj.get("botId")?.as_str()?;
            let thread_id = obj.get("threadId")?.as_str()?;
            let turn_id = obj.get("turnId")?.as_str()?;
            let revision = finite_num(obj.get("revision"))?;
            let draft = project_draft(obj.get("draft")?)?;
            Some(json!({
                "kind": "draft",
                "botId": bot_id,
                "threadId": thread_id,
                "turnId": turn_id,
                "revision": revision,
                "draft": draft,
            }))
        }
        _ => None,
    }
}

fn project_host_state(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let pid = finite_num(obj.get("pid"))?;
    match obj.get("state")?.as_str()? {
        "starting" => Some(json!({ "state": "starting", "pid": pid })),
        "running" => {
            let active_work = finite_num(obj.get("activeWork"))?;
            Some(json!({ "state": "running", "pid": pid, "activeWork": active_work }))
        }
        "stopped" => {
            let store_refused = obj.get("storeRefused")?.as_bool()?;
            let store_not_bound = obj.get("storeNotBound").and_then(Value::as_bool) == Some(true);
            let reason = if store_not_bound {
                "store_not_bound"
            } else if store_refused {
                "store_refused"
            } else {
                "host_stopped"
            };
            let mut out = Map::new();
            out.insert("state".to_owned(), json!("stopped"));
            out.insert("pid".to_owned(), json!(pid));
            out.insert("reason".to_owned(), json!(reason));
            out.insert("storeRefused".to_owned(), json!(store_refused));
            if store_not_bound {
                out.insert("storeNotBound".to_owned(), json!(true));
            }
            Some(Value::Object(out))
        }
        _ => None,
    }
}

fn project_draft(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let text = redact_sensitive_text(obj.get("text")?.as_str()?);
    let state = obj.get("state")?.as_str()?;
    if !matches!(state, "open" | "overflow" | "gap" | "failed") {
        return None;
    }
    let mut out = Map::new();
    out.insert("text".to_owned(), json!(text));
    out.insert("state".to_owned(), json!(state));
    if obj.get("error").and_then(Value::as_str).is_some() {
        out.insert("error".to_owned(), json!("Draft failed"));
    }
    Some(Value::Object(out))
}

fn project_thread_cancel(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let turn_id = obj.get("turnId")?.as_str()?;
    let result = obj.get("result")?.as_str()?;
    if !matches!(result, "cancelled" | "cancel_pending" | "already_settled") {
        return None;
    }
    let mut out = Map::new();
    out.insert("turnId".to_owned(), json!(turn_id));
    out.insert("result".to_owned(), json!(result));
    if let Some(conclusion) = obj.get("conclusion").and_then(Value::as_str) {
        out.insert(
            "conclusion".to_owned(),
            json!(redact_sensitive_text(conclusion)),
        );
    }
    Some(Value::Object(out))
}

/// Drops `surface` and any raw report trees (`phone-sanitize.ts:189-201`).
fn project_report_read(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let rev = finite_num(obj.get("rev"))?;
    let summary = obj.get("summary")?.as_object()?;
    let block_count = finite_num(summary.get("blockCount"))?;
    let ready = finite_num(summary.get("readyBlockCount"))?;
    let degraded = finite_num(summary.get("degradedBlockCount"))?;
    let as_of = match summary.get("asOf")? {
        Value::String(s) => Value::String(redact_sensitive_text(s)),
        Value::Null => Value::Null,
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => return None,
    };
    let mut items = Vec::new();
    for entry in obj.get("items")?.as_array()? {
        let r = entry.as_object()?.get("ref")?.as_str()?;
        items.push(json!({ "ref": r }));
    }
    Some(json!({
        "rev": rev,
        "summary": {
            "blockCount": block_count,
            "readyBlockCount": ready,
            "degradedBlockCount": degraded,
            "asOf": as_of,
        },
        "items": items,
    }))
}

fn project_activity_cards(raw: &Value) -> Option<Value> {
    let arr = raw.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(project_activity_card(item)?);
    }
    Some(Value::Array(out))
}

fn project_activity_card(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let task_id = obj.get("taskId")?.as_str()?;
    let summary = obj.get("summary")?.as_object()?;
    let tools = finite_num(summary.get("tools"))?;
    let failures = finite_num(summary.get("failures"))?;
    let pending = finite_num(summary.get("pendingApprovals"))?;
    let timeline = match obj.get("timeline") {
        Some(Value::Null) | None => Value::Null,
        Some(v) => project_timeline_snapshot(v).unwrap_or(Value::Null),
    };
    let approvals = match obj.get("approvals") {
        Some(Value::Null) | None => Value::Null,
        Some(v) => project_approval_snapshot(v).unwrap_or(Value::Null),
    };
    let mut sum_out = Map::new();
    sum_out.insert("tools".to_owned(), json!(tools));
    if let Some(active) = clean_str(summary.get("activeTool")) {
        sum_out.insert("activeTool".to_owned(), json!(active));
    }
    sum_out.insert("failures".to_owned(), json!(failures));
    sum_out.insert("pendingApprovals".to_owned(), json!(pending));

    let mut out = Map::new();
    out.insert("taskId".to_owned(), json!(task_id));
    if let Some(v) = obj.get("botId").and_then(Value::as_str) {
        out.insert("botId".to_owned(), json!(v));
    }
    if let Some(v) = obj.get("turnId").and_then(Value::as_str) {
        out.insert("turnId".to_owned(), json!(v));
    }
    if let Some(v) = finite_num(obj.get("turnOrdinal")) {
        out.insert("turnOrdinal".to_owned(), json!(v));
    }
    if let Some(v) = finite_num(obj.get("startedAt")) {
        out.insert("startedAt".to_owned(), json!(v));
    }
    if let Some(v) = finite_num(obj.get("endedAt")) {
        out.insert("endedAt".to_owned(), json!(v));
    }
    out.insert("timeline".to_owned(), timeline);
    out.insert("approvals".to_owned(), approvals);
    out.insert("summary".to_owned(), Value::Object(sum_out));
    Some(Value::Object(out))
}

fn project_event_key(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("sourceEnvelopeId")?.as_str()?;
    let idx = finite_num(obj.get("eventIndex"))?;
    Some(json!({ "sourceEnvelopeId": id, "eventIndex": idx }))
}

fn project_order_key(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let task_id = obj.get("taskId")?.as_str()?;
    let rev = finite_num(obj.get("revision"))?;
    let offset = finite_num(obj.get("offset"))?;
    Some(json!({ "taskId": task_id, "revision": rev, "offset": offset }))
}

fn project_timeline_snapshot(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let task_id = obj.get("taskId")?.as_str()?;
    let dropped = finite_num(obj.get("dropped"))?;
    let mut items = Vec::new();
    for item in obj.get("items")?.as_array()? {
        if let Some(projected) = project_timeline_item(item) {
            items.push(projected);
        }
    }
    let mut gaps = Vec::new();
    for gap in obj.get("gaps")?.as_array()? {
        if let Some(g) = gap.as_object()
            && let Some(kind) = g.get("kind").and_then(Value::as_str)
            && matches!(kind, "batch" | "event")
            && let Some(missing) = finite_num(g.get("missing"))
            && let Some(after) = g.get("after").and_then(project_order_key)
            && let Some(before) = g.get("before").and_then(project_order_key)
        {
            gaps.push(json!({
                "kind": kind,
                "after": after,
                "before": before,
                "missing": missing,
            }));
        }
    }
    let mut out = Map::new();
    out.insert("taskId".to_owned(), json!(task_id));
    out.insert("items".to_owned(), Value::Array(items));
    out.insert("gaps".to_owned(), Value::Array(gaps));
    out.insert("dropped".to_owned(), json!(dropped));
    if let Some(v) = finite_num(obj.get("capacity")) {
        out.insert("capacity".to_owned(), json!(v));
    }
    if let Some(v) = obj.get("expiresAt").and_then(Value::as_str) {
        out.insert("expiresAt".to_owned(), json!(v));
    }
    Some(Value::Object(out))
}

fn project_timeline_item(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let order_key = project_order_key(obj.get("orderKey")?)?;
    let mut event_keys = Vec::new();
    for ek in obj.get("eventKeys")?.as_array()? {
        if let Some(p) = project_event_key(ek) {
            event_keys.push(p);
        }
    }
    let mut out = Map::new();
    out.insert("orderKey".to_owned(), order_key);
    out.insert("eventKeys".to_owned(), Value::Array(event_keys));
    match obj.get("kind")?.as_str()? {
        "text-activity" => {
            let mut frags = Vec::new();
            for f in obj.get("fragments")?.as_array()? {
                if let Some(fo) = f.as_object()
                    && let Some(text) = fo.get("text").and_then(Value::as_str)
                    && let Some(ek) = fo.get("eventKey").and_then(project_event_key)
                {
                    frags.push(json!({ "eventKey": ek, "text": redact_sensitive_text(text) }));
                }
            }
            out.insert("kind".to_owned(), json!("text-activity"));
            out.insert("fragments".to_owned(), Value::Array(frags));
        }
        "tool" => {
            // Drop raw `input` and `output` payloads (`phone-sanitize.ts:276-288`).
            let tool = clean_str(obj.get("tool"))?;
            let state = obj.get("state")?.as_str()?;
            if !matches!(
                state,
                "input-available"
                    | "output-available"
                    | "output-error"
                    | "output-unknown"
                    | "unpaired-use"
                    | "unpaired-result"
            ) {
                return None;
            }
            out.insert("kind".to_owned(), json!("tool"));
            out.insert("tool".to_owned(), json!(tool));
            out.insert("state".to_owned(), json!(state));
            if let Some(id) = obj.get("toolCallId").and_then(Value::as_str) {
                out.insert("toolCallId".to_owned(), json!(id));
            }
        }
        "artifact" => {
            let name = clean_str(obj.get("name"))?;
            let ct = obj.get("contentType")?.as_str()?;
            out.insert("kind".to_owned(), json!("artifact"));
            out.insert("name".to_owned(), json!(name));
            out.insert("contentType".to_owned(), json!(ct));
        }
        "usage" => {
            out.insert("kind".to_owned(), json!("usage"));
            for field in [
                "inputTokens",
                "cachedInputTokens",
                "outputTokens",
                "reasoningTokens",
                "totalTokens",
            ] {
                if let Some(v) = finite_num(obj.get(field)) {
                    out.insert(field.to_owned(), json!(v));
                }
            }
        }
        "error" => {
            out.insert("kind".to_owned(), json!("error"));
            out.insert("message".to_owned(), json!("Task error"));
        }
        "boundary" => {
            out.insert("kind".to_owned(), json!("boundary"));
        }
        "unknown" => {
            let event_type = clean_str(obj.get("eventType"))?;
            let cls = obj.get("classification")?.as_str()?;
            if !matches!(cls, "unknown-event" | "unsupported-known-event") {
                return None;
            }
            out.insert("kind".to_owned(), json!("unknown"));
            out.insert("eventType".to_owned(), json!(event_type));
            out.insert("classification".to_owned(), json!(cls));
        }
        _ => return None,
    }
    Some(Value::Object(out))
}

fn project_approval_snapshot(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let task_id = obj.get("taskId")?.as_str()?;
    let dropped = finite_num(obj.get("dropped"))?;
    let mut items = Vec::new();
    for item in obj.get("items")?.as_array()? {
        if let Some(ao) = item.as_object()
            && ao.get("kind").and_then(Value::as_str) == Some("approval")
            && let Some(lifecycle) = ao.get("lifecycle").and_then(Value::as_str)
            && matches!(lifecycle, "approval-requested" | "approval-responded")
            && let Some(status) = ao.get("status").and_then(Value::as_str)
            && matches!(status, "pending" | "approved" | "rejected")
            && let Some(correlation) = ao.get("correlation").and_then(Value::as_str)
            && matches!(
                correlation,
                "paired" | "unpaired-request" | "unpaired-resolution"
            )
            && let Some(first_rev) = finite_num(ao.get("firstRevision"))
        {
            let mut out = Map::new();
            out.insert("kind".to_owned(), json!("approval"));
            if let Some(id) = ao.get("approvalId").and_then(Value::as_str) {
                out.insert("approvalId".to_owned(), json!(id));
            }
            out.insert("lifecycle".to_owned(), json!(lifecycle));
            out.insert("status".to_owned(), json!(status));
            out.insert("correlation".to_owned(), json!(correlation));
            out.insert("firstRevision".to_owned(), json!(first_rev));
            if let Some(s) = clean_str(ao.get("summary")) {
                out.insert("summary".to_owned(), json!(s));
            }
            if let Some(d) = ao.get("decision").and_then(Value::as_str)
                && matches!(d, "approve" | "reject")
            {
                out.insert("decision".to_owned(), json!(d));
            }
            if let Some(r) = ao.get("resolvedBy").and_then(Value::as_str)
                && matches!(r, "local" | "host")
            {
                out.insert("resolvedBy".to_owned(), json!(r));
            }
            if let Some(t) = ao.get("resolvedAt").and_then(Value::as_str) {
                out.insert("resolvedAt".to_owned(), json!(t));
            }
            items.push(Value::Object(out));
        }
    }
    Some(json!({
        "taskId": task_id,
        "items": items,
        "dropped": dropped,
    }))
}

fn project_provider_labels(raw: Option<&Value>) -> Value {
    let mut out = Vec::new();
    if let Some(arr) = raw.and_then(Value::as_array) {
        for entry in arr {
            if let Some(obj) = entry.as_object()
                && let Some(key) = obj.get("key").and_then(Value::as_str)
                && let Some(label) = obj.get("label").and_then(Value::as_str)
            {
                out.push(json!({ "key": key, "label": redact_sensitive_text(label) }));
            }
        }
    }
    Value::Array(out)
}

fn project_board_view(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let needs_you = finite_num(obj.get("needsYou"))?;
    let busy = obj.get("busy")?.as_bool()?;
    let device_name = redact_sensitive_text(obj.get("deviceName")?.as_str()?);
    let bots_arr = obj.get("bots")?.as_array()?;
    let roles_arr = obj.get("roles")?.as_array()?;
    let models_arr = obj.get("models")?.as_array()?;
    let groups_arr = obj.get("groups")?.as_array()?;

    let mut bots = Vec::new();
    for b in bots_arr {
        if let Some(pb) = project_bot_view(b) {
            bots.push(pb);
        }
    }
    let mut roles = Vec::new();
    for r in roles_arr {
        if let Some(id) = r
            .as_object()
            .and_then(|o| o.get("id"))
            .and_then(Value::as_str)
        {
            roles.push(json!({ "id": id }));
        }
    }
    let mut models = Vec::new();
    for m in models_arr {
        if let Some(pm) = project_model_choice(m) {
            models.push(pm);
        }
    }
    let mut groups = Vec::new();
    for g in groups_arr {
        if let Some(pg) = project_thread_group(g) {
            groups.push(pg);
        }
    }

    let mut out = Map::new();
    out.insert("bots".to_owned(), Value::Array(bots));
    out.insert("roles".to_owned(), Value::Array(roles));
    out.insert("models".to_owned(), Value::Array(models));
    out.insert(
        "providerLabels".to_owned(),
        project_provider_labels(obj.get("providerLabels")),
    );
    out.insert("groups".to_owned(), Value::Array(groups));
    out.insert("needsYou".to_owned(), json!(needs_you));
    out.insert("topicNeedsYou".to_owned(), json!([]));
    if let Some(bot_raw) = obj.get("bot") {
        let bo = bot_raw.as_object()?;
        let bot_id = bo.get("botId")?.as_str()?;
        let mut bot_groups = Vec::new();
        for g in bo.get("groups")?.as_array()? {
            if let Some(pg) = project_thread_group(g) {
                bot_groups.push(pg);
            }
        }
        out.insert(
            "bot".to_owned(),
            json!({
                "botId": bot_id,
                "groups": bot_groups,
                "threadProviders": project_provider_labels(bo.get("threadProviders")),
            }),
        );
    }
    if let Some(thread_raw) = obj.get("thread") {
        let thread = project_thread_view(thread_raw)?;
        out.insert("thread".to_owned(), thread);
    }
    out.insert("busy".to_owned(), json!(busy));
    out.insert("deviceName".to_owned(), json!(device_name));
    Some(Value::Object(out))
}

fn project_bot_view(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let name = redact_sensitive_text(obj.get("name")?.as_str()?);
    let role = redact_sensitive_text(obj.get("role")?.as_str()?);
    let persona = redact_sensitive_text(obj.get("persona")?.as_str()?);
    let model = obj.get("model")?.as_str()?;
    let archived = obj.get("archived")?.as_bool()?;
    let state = obj.get("state")?.as_str()?;
    if !matches!(
        state,
        "archived" | "runtime_unavailable" | "profile_updating" | "waiting" | "working" | "idle"
    ) {
        return None;
    }
    let pending = finite_num(obj.get("pendingApprovals"))?;
    let main_thread_id = obj.get("mainThreadId")?.as_str()?;
    Some(json!({
        "id": id,
        "name": name,
        "role": role,
        "persona": persona,
        "model": model,
        "archived": archived,
        "state": state,
        "pendingApprovals": pending,
        "mainThreadId": main_thread_id,
    }))
}

fn project_model_choice(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let label = redact_sensitive_text(obj.get("label")?.as_str()?);
    let runtime = obj.get("runtime")?.as_str()?;
    let mcp = obj.get("mcpToolsets")?.as_bool()?;
    let skills = obj.get("skills")?.as_bool()?;
    let resources = obj.get("resources")?.as_bool()?;
    let key_profile = obj.get("keyProfile")?.as_bool()?;
    Some(json!({
        "id": id,
        "label": label,
        "runtime": runtime,
        "mcpToolsets": mcp,
        "skills": skills,
        "resources": resources,
        "keyProfile": key_profile,
    }))
}

fn project_thread_group(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let status = obj.get("status")?.as_str()?;
    if !matches!(
        status,
        "needs_you" | "working" | "ready_for_review" | "waiting" | "idle" | "resolved"
    ) {
        return None;
    }
    let total = finite_num(obj.get("total"))?;
    let mut threads = Vec::new();
    for t in obj.get("threads")?.as_array()? {
        if let Some(pt) = project_thread_summary(t) {
            threads.push(pt);
        }
    }
    Some(json!({ "status": status, "threads": threads, "total": total }))
}

fn project_thread_summary(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let bot_id = obj.get("botId")?.as_str()?;
    let origin = obj.get("origin")?.as_str()?;
    if !matches!(origin, "main" | "owner" | "bot" | "routine" | "watch") {
        return None;
    }
    let title = match obj.get("title")? {
        Value::String(s) => Value::String(redact_sensitive_text(s)),
        Value::Null => Value::Null,
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => return None,
    };
    let state = obj.get("state")?.as_str()?;
    if !matches!(state, "open" | "closed") {
        return None;
    }
    let status = obj.get("status")?.as_str()?;
    if !matches!(
        status,
        "needs_you" | "working" | "ready_for_review" | "waiting" | "idle" | "resolved"
    ) {
        return None;
    }
    let at = finite_num(obj.get("at"))?;
    let mut out = Map::new();
    out.insert("id".to_owned(), json!(id));
    out.insert("botId".to_owned(), json!(bot_id));
    out.insert("origin".to_owned(), json!(origin));
    out.insert("title".to_owned(), title);
    out.insert("state".to_owned(), json!(state));
    out.insert("status".to_owned(), json!(status));
    out.insert("at".to_owned(), json!(at));
    if let Some(note) = clean_str(obj.get("note")) {
        out.insert("note".to_owned(), json!(note));
    }
    if let Some(rev_seq) = finite_num(obj.get("reviewSeq")) {
        out.insert("reviewSeq".to_owned(), json!(rev_seq));
    }
    if let Some(mw) = obj.get("memoryWarning").and_then(Value::as_object)
        && let Some(turn_id) = mw.get("turnId").and_then(Value::as_str)
    {
        // Always strip local memory paths (`phone-sanitize.ts:610`).
        out.insert(
            "memoryWarning".to_owned(),
            json!({ "turnId": turn_id, "paths": [] }),
        );
    }
    let mut approvals = Vec::new();
    if let Some(arr) = obj.get("approvals").and_then(Value::as_array) {
        for a in arr {
            if let Some(ao) = a.as_object()
                && let Some(task_id) = ao.get("taskId").and_then(Value::as_str)
                && let Some(approval_id) = ao.get("approvalId").and_then(Value::as_str)
                && let Some(undo) = ao.get("undoability").and_then(Value::as_str)
                && matches!(undo, "undoable" | "not-undoable" | "unknown")
            {
                let mut aout = Map::new();
                aout.insert("taskId".to_owned(), json!(task_id));
                aout.insert("approvalId".to_owned(), json!(approval_id));
                aout.insert("undoability".to_owned(), json!(undo));
                if let Some(s) = clean_str(ao.get("summary")) {
                    aout.insert("summary".to_owned(), json!(s));
                }
                approvals.push(Value::Object(aout));
            }
        }
    }
    out.insert("approvals".to_owned(), Value::Array(approvals));
    if let Some(progress) = obj.get("progress").and_then(Value::as_object)
        && let Some(done) = finite_num(progress.get("done"))
        && let Some(total) = finite_num(progress.get("total"))
    {
        out.insert(
            "progress".to_owned(),
            json!({ "done": done, "total": total }),
        );
    }
    if obj.get("unread").and_then(Value::as_bool) == Some(true) {
        out.insert("unread".to_owned(), json!(true));
    }
    Some(Value::Object(out))
}

fn project_thread_view(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let bot_id = obj.get("botId")?.as_str()?;
    let thread_id = obj.get("threadId")?.as_str()?;
    let thread = project_thread_summary(obj.get("thread")?)?;
    let mut items = Vec::new();
    let mut visible_artifacts = std::collections::HashSet::new();
    for item in obj.get("items")?.as_array()? {
        if let Some(projected) = project_conversation_item(item) {
            if let Some(kind) = projected.get("kind").and_then(Value::as_str)
                && matches!(kind, "widget" | "report")
                && let Some(key) = projected.get("key").and_then(Value::as_str)
            {
                visible_artifacts.insert(key.to_owned());
            }
            items.push(projected);
        }
    }
    let mut artifacts = Vec::new();
    for a in obj.get("artifacts")?.as_array()? {
        if let Some(key) = a.as_str()
            && visible_artifacts.contains(key)
        {
            artifacts.push(json!(key));
        }
    }
    let mut cancellable = Vec::new();
    for c in obj.get("cancellable")?.as_array()? {
        if let Some(id) = c.as_str() {
            cancellable.push(json!(id));
        }
    }
    let mut forward_targets = Vec::new();
    for ft in obj.get("forwardTargets")?.as_array()? {
        if let Some(fo) = ft.as_object()
            && let Some(fb) = fo.get("botId").and_then(Value::as_str)
            && let Some(ft_id) = fo.get("threadId").and_then(Value::as_str)
        {
            let title = match fo.get("title") {
                Some(Value::String(s)) => Value::String(redact_sensitive_text(s)),
                Some(Value::Null) => Value::Null,
                _ => continue,
            };
            forward_targets.push(json!({ "botId": fb, "threadId": ft_id, "title": title }));
        }
    }
    Some(json!({
        "botId": bot_id,
        "threadId": thread_id,
        "thread": thread,
        "items": items,
        "artifacts": artifacts,
        "cancellable": cancellable,
        "forwardTargets": forward_targets,
    }))
}

fn project_conversation_item(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let key = obj.get("key")?.as_str()?;
    match obj.get("kind")?.as_str()? {
        "input" => Some(json!({
            "kind": "input",
            "key": key,
            "text": redact_sensitive_text(obj.get("text")?.as_str()?),
            "at": finite_num(obj.get("at"))?,
            "folded": obj.get("folded")?.as_bool()?,
            "forwardable": obj.get("forwardable")?.as_bool()?,
            "reactions": obj
                .get("reactions")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(redact_sensitive_text)
                .collect::<Vec<_>>(),
        })),
        "reply" => Some(json!({
            "kind": "reply",
            "key": key,
            "text": redact_sensitive_text(obj.get("text")?.as_str()?),
            "at": finite_num(obj.get("at"))?,
            "folded": obj.get("folded")?.as_bool()?,
            "forwardable": obj.get("forwardable")?.as_bool()?,
        })),
        "working" => {
            // Drops `gathered` raw blobs (`phone-sanitize.ts:1113-1131`).
            let mut out = Map::new();
            out.insert("kind".to_owned(), json!("working"));
            out.insert("key".to_owned(), json!(key));
            out.insert("turnId".to_owned(), json!(obj.get("turnId")?.as_str()?));
            if let Some(d) = obj.get("draft").and_then(project_draft) {
                out.insert("draft".to_owned(), d);
            }
            if let Some(t) = obj.get("taskId").and_then(Value::as_str) {
                out.insert("taskId".to_owned(), json!(t));
            }
            if let Some(s) = finite_num(obj.get("startedAt")) {
                out.insert("startedAt".to_owned(), json!(s));
            }
            Some(Value::Object(out))
        }
        "question" => {
            let id = obj.get("id")?.as_str()?;
            let q = obj.get("question")?.as_object()?;
            let question_text = redact_sensitive_text(q.get("question")?.as_str()?);
            let answer_kind = q.get("answerKind")?.as_str()?;
            let mut qout = Map::new();
            qout.insert("question".to_owned(), json!(question_text));
            qout.insert("answerKind".to_owned(), json!(answer_kind));
            if answer_kind == "single_choice"
                && let Some(opts) = q.get("options").and_then(Value::as_array)
            {
                let mut clean_opts = Vec::new();
                for opt in opts {
                    if let Some(oo) = opt.as_object()
                        && let Some(oid) = oo.get("id").and_then(Value::as_str)
                        && let Some(olabel) = clean_str(oo.get("label"))
                    {
                        let mut co = Map::new();
                        co.insert("id".to_owned(), json!(oid));
                        co.insert("label".to_owned(), json!(olabel));
                        if let Some(c) = clean_str(oo.get("consequence")) {
                            co.insert("consequence".to_owned(), json!(c));
                        }
                        clean_opts.push(Value::Object(co));
                    }
                }
                qout.insert("options".to_owned(), Value::Array(clean_opts));
                if let Some(rec) = q.get("recommended").and_then(Value::as_str) {
                    qout.insert("recommended".to_owned(), json!(rec));
                }
                if let Some(u) = q.get("undoable").and_then(Value::as_bool) {
                    qout.insert("undoable".to_owned(), json!(u));
                }
            }
            let mut out = Map::new();
            out.insert("kind".to_owned(), json!("question"));
            out.insert("key".to_owned(), json!(key));
            out.insert("id".to_owned(), json!(id));
            out.insert("question".to_owned(), Value::Object(qout));
            if let Some(ans) = clean_str(obj.get("answer")) {
                out.insert("answer".to_owned(), json!(ans));
            }
            if let Some(closed) = obj.get("closed").and_then(Value::as_bool)
                && closed
            {
                out.insert("closed".to_owned(), json!(true));
            }
            Some(Value::Object(out))
        }
        "widget" => {
            // Drop `surface` and `actions` table (`phone-sanitize.ts:1168-1182`).
            if !key.starts_with('w') {
                return None;
            }
            let mut out = Map::new();
            out.insert("kind".to_owned(), json!("widget"));
            out.insert("key".to_owned(), json!(key));
            out.insert("rev".to_owned(), json!(finite_num(obj.get("rev"))?));
            out.insert(
                "component".to_owned(),
                json!(obj.get("component")?.as_str()?),
            );
            out.insert("folded".to_owned(), json!(obj.get("folded")?.as_bool()?));
            if let Some(arr) = obj.get("acceptedActions").and_then(Value::as_array) {
                let actions: Vec<Value> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| json!(s))
                    .collect();
                out.insert("acceptedActions".to_owned(), Value::Array(actions));
            }
            Some(Value::Object(out))
        }
        "report" => {
            // Drop `gathering`, `surface`, `tree`, `blocks`, and raw report data (`phone-sanitize.ts:1192-1208`).
            let layout = obj.get("layout")?.as_str()?;
            if !matches!(layout, "report" | "dashboard") {
                return None;
            }
            let subjects: Vec<Value> = obj
                .get("subjects")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(|s| json!(redact_sensitive_text(s)))
                .collect();
            let envelope = match obj.get("envelope") {
                Some(Value::Object(e)) => {
                    if e.get("presentation").and_then(Value::as_str) == Some("report")
                        && let Some(item_id) = e.get("itemId").and_then(Value::as_str)
                        && let Some(rev) = finite_num(e.get("rev"))
                        && let Some(digest) = e.get("digest").and_then(Value::as_str)
                        && let Some(bc) = finite_num(e.get("blockCount"))
                        && let Some(rc) = finite_num(e.get("readyBlockCount"))
                        && let Some(dc) = finite_num(e.get("degradedBlockCount"))
                    {
                        let as_of = match e.get("asOf") {
                            Some(Value::String(s)) => Value::String(redact_sensitive_text(s)),
                            _ => Value::Null,
                        };
                        json!({
                            "itemId": item_id,
                            "presentation": "report",
                            "rev": rev,
                            "digest": digest,
                            "blockCount": bc,
                            "readyBlockCount": rc,
                            "degradedBlockCount": dc,
                            "asOf": as_of,
                        })
                    } else {
                        Value::Null
                    }
                }
                _ => Value::Null,
            };
            Some(json!({
                "kind": "report",
                "key": key,
                "rev": finite_num(obj.get("rev"))?,
                "title": redact_sensitive_text(obj.get("title")?.as_str()?),
                "layout": layout,
                "subjects": subjects,
                "envelope": envelope,
                "folded": obj.get("folded")?.as_bool()?,
            }))
        }
        "card" => {
            let id = obj.get("id")?.as_str()?;
            let phase = obj.get("phase")?.as_str()?;
            if !matches!(
                phase,
                "pending"
                    | "rejected"
                    | "expired"
                    | "starting"
                    | "running"
                    | "succeeded"
                    | "failed"
                    | "cancelled"
                    | "unknown"
            ) {
                return None;
            }
            let undo = obj.get("undoability")?.as_str()?;
            if !matches!(undo, "undoable" | "not-undoable" | "unknown") {
                return None;
            }
            let summary = sanitize_card_display_text(obj.get("summary"), 240).unwrap_or_default();
            let subject = project_card_subject(obj.get("subject")?)?;
            let mut out = Map::new();
            out.insert("kind".to_owned(), json!("card"));
            out.insert("key".to_owned(), json!(key));
            out.insert("id".to_owned(), json!(id));
            out.insert("folded".to_owned(), json!(obj.get("folded")?.as_bool()?));
            out.insert("subject".to_owned(), subject);
            out.insert("undoability".to_owned(), json!(undo));
            out.insert("summary".to_owned(), json!(summary));
            out.insert("phase".to_owned(), json!(phase));
            out.insert(
                "expiresAt".to_owned(),
                json!(finite_num(obj.get("expiresAt"))?),
            );
            if obj.get("error").and_then(Value::as_str).is_some() {
                out.insert("error".to_owned(), json!("Card action failed"));
            }
            Some(Value::Object(out))
        }
        // Explicitly drop `page`, `brief`, `update`, and unknown item kinds (`mobile-protocol.ts:20-23`).
        _ => None,
    }
}

fn project_card_subject(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    match obj.get("kind")?.as_str()? {
        "extension" => {
            let ext_id = obj.get("extensionId")?.as_str()?;
            let action = obj.get("action")?.as_str()?;
            let title = sanitize_card_display_text(obj.get("title"), EXTENSION_CARD_MAX_TITLE)?;
            let target = sanitize_card_display_text(obj.get("target"), EXTENSION_CARD_MAX_TARGET)?;
            let risk = obj.get("risk")?.as_str()?;
            if !matches!(risk, "low" | "medium" | "high") {
                return None;
            }
            let mut fields = Vec::new();
            if let Some(arr) = obj.get("fields").and_then(Value::as_array) {
                for entry in arr {
                    if fields.len() >= EXTENSION_CARD_MAX_FIELDS {
                        break;
                    }
                    if let Some(fo) = entry.as_object()
                        && let Some(label) = sanitize_card_display_text(
                            fo.get("label"),
                            EXTENSION_CARD_MAX_FIELD_LABEL,
                        )
                        && let Some(value) = sanitize_card_display_text(
                            fo.get("value"),
                            EXTENSION_CARD_MAX_FIELD_VALUE,
                        )
                    {
                        fields.push(json!({ "label": label, "value": value }));
                    }
                }
            }
            let mut out = Map::new();
            out.insert("kind".to_owned(), json!("extension"));
            out.insert("extensionId".to_owned(), json!(ext_id));
            out.insert("action".to_owned(), json!(action));
            out.insert("title".to_owned(), json!(title));
            out.insert("target".to_owned(), json!(target));
            out.insert("fields".to_owned(), Value::Array(fields));
            out.insert("risk".to_owned(), json!(risk));
            if let Some(rs) = sanitize_card_display_text(
                obj.get("resultSummary"),
                EXTENSION_CARD_MAX_RESULT_SUMMARY,
            ) {
                out.insert("resultSummary".to_owned(), json!(rs));
            }
            Some(Value::Object(out))
        }
        "secret" => Some(json!({
            "kind": "secret",
            "name": sanitize_card_display_text(obj.get("name"), 128)?,
        })),
        "unknown" => Some(json!({
            "kind": "unknown",
            "action": sanitize_card_display_text(obj.get("action"), 128)?,
        })),
        "rule_proposal" => Some(json!({
            "kind": "rule_proposal",
            "botId": obj.get("botId")?.as_str()?,
            "action": sanitize_card_display_text(obj.get("action"), 128)?,
            "reason": sanitize_card_display_text(obj.get("reason"), 240)?,
        })),
        "remote_setup" => {
            let op = obj.get("operation")?.as_str()?;
            if !matches!(op, "enable" | "continue" | "probe" | "disable") {
                return None;
            }
            Some(json!({ "kind": "remote_setup", "operation": op }))
        }
        _ => None,
    }
}
