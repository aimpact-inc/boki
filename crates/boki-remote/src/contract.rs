//! Closed 13-method phone remote RPC contract and `thread.act` Ask-only guard.
//!
//! Provenance (TypeScript `byok-sdk`):
//! - `examples/desktop-bot-app/src/host/connect/remote-bridge.ts:10-33`:
//!   single-source `REMOTE_BRIDGE_METHODS` and `PHONE_REMOTE_METHODS` 13-method subset.
//! - `examples/desktop-bot-app/src/host/connect/remote-bridge.ts:35-146`:
//!   `LOCAL_SETUP_HINTS` and `PHONE_EXCLUDED_SETUP_HINTS` mapping denied methods to desktop hints.
//! - `examples/desktop-bot-app/src/host/connect/remote-bridge.ts:331-342`:
//!   `checkPhoneThreadAct` restricting `thread.act` from phones to Ask answers only.
//! - `examples/desktop-bot-app/src/host/connect/phone-contract.ts:1-31` and
//!   `examples/desktop-bot-app/src/host/connect/mobile-protocol.ts:1-66`.
//!
//! Invariant protected: a lost or compromised phone can only read status/board/reports/cards,
//! send/cancel turns, approve/reject single-shot tool permissions or confirmation cards, and
//! answer Asks. It can never trigger `AlwaysAllow`, widget actions, model/key/account edits,
//! persona/autonomy/archive edits, or system settings.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Shared HTTP/WebSocket paths for the loopback mobile remote listener and phone client.
pub const MOBILE_REMOTE_PAIR_PATH: &str = "/remote/v1/pair";
pub const MOBILE_REMOTE_WS_PATH: &str = "/remote/v1/ws";

/// Verbatim 13-method allowlist matching `PHONE_REMOTE_METHODS` in `remote-bridge.ts:25-33`.
pub const PHONE_REMOTE_METHODS: &[&str; 13] = &[
    "status",
    "board.view",
    "thread.report",
    "thread.markViewed",
    "activity.cards",
    "activity.card",
    "thread.open",
    "thread.send",
    "thread.cancel",
    "thread.decideCard",
    "activity.approve",
    "activity.reject",
    "thread.act",
];

/// Closed enum of every RPC method a paired phone is allowed to invoke.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PhoneRemoteMethod {
    #[serde(rename = "status")]
    Status,
    #[serde(rename = "board.view")]
    BoardView,
    #[serde(rename = "thread.report")]
    ThreadReport,
    #[serde(rename = "thread.markViewed")]
    ThreadMarkViewed,
    #[serde(rename = "activity.cards")]
    ActivityCards,
    #[serde(rename = "activity.card")]
    ActivityCard,
    #[serde(rename = "thread.open")]
    ThreadOpen,
    #[serde(rename = "thread.send")]
    ThreadSend,
    #[serde(rename = "thread.cancel")]
    ThreadCancel,
    #[serde(rename = "thread.decideCard")]
    ThreadDecideCard,
    #[serde(rename = "activity.approve")]
    ActivityApprove,
    #[serde(rename = "activity.reject")]
    ActivityReject,
    #[serde(rename = "thread.act")]
    ThreadAct,
}

impl PhoneRemoteMethod {
    /// Wire method name matching `remote-bridge.ts:25-33`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::BoardView => "board.view",
            Self::ThreadReport => "thread.report",
            Self::ThreadMarkViewed => "thread.markViewed",
            Self::ActivityCards => "activity.cards",
            Self::ActivityCard => "activity.card",
            Self::ThreadOpen => "thread.open",
            Self::ThreadSend => "thread.send",
            Self::ThreadCancel => "thread.cancel",
            Self::ThreadDecideCard => "thread.decideCard",
            Self::ActivityApprove => "activity.approve",
            Self::ActivityReject => "activity.reject",
            Self::ThreadAct => "thread.act",
        }
    }

    /// Parses a wire method name against the closed 13-method allowlist.
    ///
    /// Returns [`MethodRefusal::Forbidden`] for known desktop-only or phone-excluded methods and
    /// [`MethodRefusal::Unknown`] for unrecognized names (`remote-bridge.ts:349-368`).
    pub fn parse(method: &str) -> Result<Self, MethodRefusal> {
        match method {
            "status" => Ok(Self::Status),
            "board.view" => Ok(Self::BoardView),
            "thread.report" => Ok(Self::ThreadReport),
            "thread.markViewed" => Ok(Self::ThreadMarkViewed),
            "activity.cards" => Ok(Self::ActivityCards),
            "activity.card" => Ok(Self::ActivityCard),
            "thread.open" => Ok(Self::ThreadOpen),
            "thread.send" => Ok(Self::ThreadSend),
            "thread.cancel" => Ok(Self::ThreadCancel),
            "thread.decideCard" => Ok(Self::ThreadDecideCard),
            "activity.approve" => Ok(Self::ActivityApprove),
            "activity.reject" => Ok(Self::ActivityReject),
            "thread.act" => Ok(Self::ThreadAct),
            other => {
                if let Some(hint) =
                    phone_excluded_setup_hint(other).or_else(|| local_desktop_setup_hint(other))
                {
                    Err(MethodRefusal::Forbidden {
                        setup_hint: hint,
                        message: "Use the desktop app for this action.",
                    })
                } else {
                    Err(MethodRefusal::Unknown {
                        method: other.to_owned(),
                    })
                }
            }
        }
    }

    /// Returns `true` for the 7 mutating writes that must run inside the `PhoneCommitCoordinator`
    /// linearization critical section against desktop revocation.
    pub const fn requires_commit_fence(self) -> bool {
        match self {
            Self::ThreadOpen
            | Self::ThreadSend
            | Self::ThreadCancel
            | Self::ThreadDecideCard
            | Self::ActivityApprove
            | Self::ActivityReject
            | Self::ThreadAct => true,
            Self::Status
            | Self::BoardView
            | Self::ThreadReport
            | Self::ThreadMarkViewed
            | Self::ActivityCards
            | Self::ActivityCard => false,
        }
    }
}

/// Refusal returned when a phone call violates `PHONE_REMOTE_METHODS` or per-method constraints.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MethodRefusal {
    #[error("{message}")]
    Forbidden {
        setup_hint: &'static str,
        message: &'static str,
    },
    #[error("Unknown method {method}")]
    Unknown { method: String },
    #[error("{message}")]
    InvalidParams { message: &'static str },
}

impl MethodRefusal {
    /// Wire error code matching `remote-bridge.ts:154-157`.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Forbidden { .. } => "remote_method_forbidden",
            Self::Unknown { .. } => "unknown_method",
            Self::InvalidParams { .. } => "invalid_params",
        }
    }

    /// Desktop navigation hint when `code() == "remote_method_forbidden"`.
    pub const fn setup_hint(&self) -> Option<&'static str> {
        match self {
            Self::Forbidden { setup_hint, .. } => Some(setup_hint),
            Self::Unknown { .. } | Self::InvalidParams { .. } => None,
        }
    }
}

/// Validates both method allowlist membership and phone-specific payload constraints.
///
/// Enforces:
/// - Closed 13-method subset (`remote-bridge.ts:25-33`).
/// - `thread.act` strictly answers an `Ask` (`itemKey` begins with `'q'` followed by safe key
///   chars and `action == "answer"`; `remote-bridge.ts:331-342`).
/// - Hardening against `AlwaysAllow` grants and key/account/persona/autonomy/archive/system
///   settings mutation keys inside `thread.act`, `thread.decideCard`, `activity.approve`, and
///   `activity.reject` structured control fields.
pub fn validate_phone_call(
    method: &str,
    params: &Value,
) -> Result<PhoneRemoteMethod, MethodRefusal> {
    let parsed = PhoneRemoteMethod::parse(method)?;
    match parsed {
        PhoneRemoteMethod::ThreadAct => check_phone_thread_act(params)?,
        PhoneRemoteMethod::ThreadDecideCard
        | PhoneRemoteMethod::ActivityApprove
        | PhoneRemoteMethod::ActivityReject => check_no_always_allow_or_privilege_keys(params)?,
        PhoneRemoteMethod::Status
        | PhoneRemoteMethod::BoardView
        | PhoneRemoteMethod::ThreadReport
        | PhoneRemoteMethod::ThreadMarkViewed
        | PhoneRemoteMethod::ActivityCards
        | PhoneRemoteMethod::ActivityCard
        | PhoneRemoteMethod::ThreadOpen
        | PhoneRemoteMethod::ThreadSend
        | PhoneRemoteMethod::ThreadCancel => {}
    }
    Ok(parsed)
}

/// `remote-bridge.ts:331-342` plus hardening against `AlwaysAllow` and settings edits.
fn check_phone_thread_act(params: &Value) -> Result<(), MethodRefusal> {
    const INVALID_MSG: &str = "thread.act needs botId, itemKey, action, actionKey and values";
    let Some(obj) = params.as_object() else {
        return Err(MethodRefusal::InvalidParams {
            message: INVALID_MSG,
        });
    };
    let Some(item_key) = obj.get("itemKey").and_then(Value::as_str) else {
        return Err(MethodRefusal::InvalidParams {
            message: INVALID_MSG,
        });
    };
    let is_valid_question_key = item_key.starts_with('q')
        && item_key.len() > 1
        && item_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !is_valid_question_key {
        return Err(MethodRefusal::Forbidden {
            setup_hint: "desktop",
            message: "Use the desktop app for this action.",
        });
    }
    let Some(action) = obj.get("action").and_then(Value::as_str) else {
        return Err(MethodRefusal::Forbidden {
            setup_hint: "desktop",
            message: "Use the desktop app for this action.",
        });
    };
    if action != "answer" {
        return Err(MethodRefusal::Forbidden {
            setup_hint: "desktop",
            message: "Use the desktop app for this action.",
        });
    }
    check_no_always_allow_or_privilege_keys(params)
}

/// Blocks `AlwaysAllow` permission escalation and structured key/account/persona/autonomy/archive/
/// system-settings mutation fields on phone approval and Ask payloads.
fn check_no_always_allow_or_privilege_keys(params: &Value) -> Result<(), MethodRefusal> {
    let Some(obj) = params.as_object() else {
        return Ok(());
    };

    for field in [
        "action",
        "decision",
        "scope",
        "permission",
        "grant",
        "mode",
        "rule",
    ] {
        if let Some(val) = obj.get(field).and_then(Value::as_str)
            && is_always_allow_token(val)
        {
            return Err(MethodRefusal::Forbidden {
                setup_hint: "settings.permissions",
                message: "Use the desktop app for this action.",
            });
        }
    }

    for (key, value) in obj {
        if let Some(hint) = forbidden_control_key_hint(key) {
            return Err(MethodRefusal::Forbidden {
                setup_hint: hint,
                message: "Use the desktop app for this action.",
            });
        }
        if key == "values"
            && let Some(values_obj) = value.as_object()
        {
            for (vkey, vval) in values_obj {
                if let Some(hint) = forbidden_control_key_hint(vkey) {
                    return Err(MethodRefusal::Forbidden {
                        setup_hint: hint,
                        message: "Use the desktop app for this action.",
                    });
                }
                if (vkey == "scope"
                    || vkey == "decision"
                    || vkey == "grant"
                    || vkey == "permission")
                    && let Some(s) = vval.as_str()
                    && is_always_allow_token(s)
                {
                    return Err(MethodRefusal::Forbidden {
                        setup_hint: "settings.permissions",
                        message: "Use the desktop app for this action.",
                    });
                }
            }
        }
    }
    Ok(())
}

fn is_always_allow_token(raw: &str) -> bool {
    let normalized: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    normalized == "alwaysallow"
        || normalized == "allowalways"
        || normalized == "alwaysapprove"
        || normalized == "grantrule"
}

fn forbidden_control_key_hint(key: &str) -> Option<&'static str> {
    match key {
        "alwaysAllow" | "always_allow" | "AlwaysAllow" | "grantRule" | "ruleProposal"
        | "persistRule" | "rememberDecision" => Some("settings.permissions"),
        "apiKey" | "api_key" | "modelKey" | "model_key" | "providerKey" | "provider_key"
        | "accountId" | "account" | "accounts" | "credentials" => Some("settings.accounts"),
        "persona" | "autonomy" | "archived" | "archive" | "systemSettings" | "system_settings"
        | "settings" => Some("desktop"),
        _ => None,
    }
}

/// `PHONE_EXCLUDED_SETUP_HINTS` verbatim from `remote-bridge.ts:108-144`.
fn phone_excluded_setup_hint(method: &str) -> Option<&'static str> {
    match method {
        "bot.save"
        | "bot.archive"
        | "bot.library"
        | "bot.autonomy"
        | "bot.setAutonomy"
        | "thread.clear"
        | "thread.rename"
        | "thread.close"
        | "thread.reopen"
        | "thread.review"
        | "thread.forward"
        | "thread.cancelCard"
        | "thread.retryReportBlock"
        | "routine.list"
        | "routine.setLifecycle"
        | "group.list"
        | "group.view"
        | "group.save"
        | "group.archive"
        | "group.topic"
        | "group.post"
        | "group.pinTopic"
        | "group.archiveTopic"
        | "topic.setBudget"
        | "group.similar"
        | "product.call" => Some("desktop"),
        "bot.memory" => Some("bot.memory"),
        "bot.connectors" | "watch.view" | "watch.setState" => Some("settings.connectors"),
        "usage.view" => Some("settings.usage"),
        _ => None,
    }
}

/// `LOCAL_SETUP_HINTS` verbatim from `remote-bridge.ts:36-106`.
fn local_desktop_setup_hint(method: &str) -> Option<&'static str> {
    match method {
        "hello"
        | "shutdown"
        | "bot.pageFile"
        | "shell.state"
        | "shell.pickFile"
        | "shell.pickFolder"
        | "shell.saveFile"
        | "shell.print"
        | "shell.openPage"
        | "shell.savePage"
        | "shell.openVoiceSettings"
        | "browser.view"
        | "browser.open"
        | "browser.navigate"
        | "browser.close"
        | "browser.setControl"
        | "browser.importSources"
        | "browser.importSites"
        | "browser.import"
        | "browser.dismissImport"
        | "browser.clearData"
        | "thread.shareOffer"
        | "thread.share"
        | "thread.prepare" => Some("desktop"),
        "keys.submit"
        | "keys.list"
        | "keys.sources"
        | "keys.magpie"
        | "keys.profilesChanged"
        | "agents.view"
        | "agents.signInStart"
        | "agents.signInCancel"
        | "agents.signInSubmitCode"
        | "agents.rename"
        | "agents.setPaused"
        | "agents.remove"
        | "settings.providers"
        | "settings.setProviders"
        | "settings.clearProviderExhaustion" => Some("settings.accounts"),
        "bot.resources"
        | "bot.linkFolder"
        | "bot.addFile"
        | "bot.removeResource"
        | "bot.setFolderAccess" => Some("bot.resources"),
        "bot.memoryFile" | "shell.openMemory" => Some("bot.memory"),
        "bot.setConnector"
        | "feishu.view"
        | "feishu.connect"
        | "feishu.cancel"
        | "feishu.disconnect"
        | "feishu.save"
        | "feishu.saved"
        | "feishu.sendToSelf"
        | "dingtalk.view"
        | "dingtalk.connect"
        | "dingtalk.cancel"
        | "dingtalk.disconnect"
        | "dingtalk.save"
        | "dingtalk.saved"
        | "notion.view"
        | "notion.connect"
        | "notion.cancel"
        | "notion.disconnect"
        | "notion.save"
        | "notion.saved"
        | "wechat.view"
        | "wechat.connect"
        | "wechat.cancel"
        | "wechat.disconnect"
        | "wechat.sendToSelf"
        | "dingtalkRobot.view"
        | "dingtalkRobot.connect"
        | "dingtalkRobot.probe"
        | "dingtalkRobot.cancel"
        | "dingtalkRobot.disconnect"
        | "dingtalkRobot.sendToSelf"
        | "wecomRobot.view"
        | "wecomRobot.connect"
        | "wecomRobot.probe"
        | "wecomRobot.cancel"
        | "wecomRobot.disconnect"
        | "wecomRobot.sendToSelf"
        | "imPush.view"
        | "imPush.enable"
        | "imPush.revoke"
        | "imPush.resend"
        | "connect.view"
        | "connect.accountStart"
        | "connect.accountCancel"
        | "connect.accountRefresh"
        | "connect.accountUnpair"
        | "connect.mcpSetEnabled"
        | "connect.mcpCreateKey"
        | "connect.mcpRevokeKey"
        | "connect.mcpTest"
        | "connect.mcpCallLog"
        | "connect.mobileView"
        | "connect.mobileSetEnabled"
        | "connect.mobileStartPairing"
        | "connect.mobileCancelPairing"
        | "connect.mobileRevokePhone"
        | "connect.mobileSetupView"
        | "connect.mobileSetupRefresh"
        | "connect.mobileSetupSetEnabled"
        | "connect.mobileSetupSelectProvider"
        | "connect.mobileSetupContinue"
        | "connect.mobileSetupCancelSignIn"
        | "connect.mobileSetupProbe"
        | "connect.mobileSetupStartPairing"
        | "google.view"
        | "google.connect"
        | "google.cancel"
        | "google.disconnect"
        | "drive.view"
        | "drive.save"
        | "drive.saved"
        | "drive.pending"
        | "microsoft.view"
        | "microsoft.connect"
        | "microsoft.cancel"
        | "microsoft.disconnect"
        | "onedrive.view"
        | "onedrive.save"
        | "onedrive.saved"
        | "onedrive.pending"
        | "watch.refresh"
        | "watch.login"
        | "watch.cancelLogin"
        | "watch.logout"
        | "watch.connect"
        | "watch.putSecret"
        | "watch.deleteSecret"
        | "watch.rotateInboxKey"
        | "watch.upgradeTemplate"
        | "watch.restoreWatches"
        | "watch.disconnect" => Some("settings.connectors"),
        "effects.settings"
        | "effects.setEnabled"
        | "effects.retryInstall"
        | "effects.closeSession"
        | "effects.shot"
        | "shell.computerAccess"
        | "shell.requestComputerAccess" => Some("settings.effects"),
        "extension.dryRun"
        | "routine.dryRun"
        | "routine.grants"
        | "routine.setGrant"
        | "permissions.view"
        | "permissions.setToolDecision"
        | "rules.list"
        | "rules.add"
        | "rules.remove" => Some("settings.permissions"),
        "settings.device" | "settings.exportDiagnostics" => Some("settings.device"),
        "settings.get"
        | "settings.setDreaming"
        | "settings.setNextPrompt"
        | "settings.loginItem"
        | "settings.setLoginItem" => Some("settings"),
        "settings.toolsets"
        | "settings.removeToolset"
        | "settings.reloadToolsets"
        | "settings.skills"
        | "settings.addSkillFolder"
        | "settings.locateSkill"
        | "settings.removeSkill"
        | "settings.reloadSkills"
        | "tools.scan"
        | "tools.import"
        | "tools.prepareAddress"
        | "tools.connect"
        | "tools.cancelConnect"
        | "tools.catalog"
        | "tools.add"
        | "tools.install"
        | "tools.installCancel"
        | "tools.installed"
        | "tools.uninstall"
        | "plugins.list"
        | "plugins.addFolder"
        | "plugins.setEnabled"
        | "plugins.remove"
        | "plugins.prepareServer" => Some("settings.tools"),
        "shell.restore" | "shell.startFresh" => Some("settings.recovery"),
        "usage.refresh" => Some("settings.usage"),
        _ => None,
    }
}
