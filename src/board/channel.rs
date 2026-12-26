//! Owner-only, outbound final answers. The SDK owns routes and durable delivery attempts.
use async_trait::async_trait;
use byok_bot_collaboration::channel::{Channel, Content, Found, Outgoing, Sent, To};
use byok_kernel::TenantId;

use std::process::Stdio;
use tokio::{io::AsyncWriteExt, process::Command};

use super::GroupError;
use crate::bridge::SharedSecrets;
use byok_bot_collaboration::{
    BotId, PersonId,
    channel::{Allowed, Channels},
};
use byok_device::identity::Secrets;
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub(crate) struct Platforms(pub SharedSecrets);

pub(super) fn valid_recipient(id: &str) -> bool {
    id.strip_prefix("ou_").is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

fn refused(words: &str) -> Sent {
    Sent::Refused {
        code: "unavailable".into(),
        words: words.into(),
        again: None,
    }
}

fn uncertain() -> Sent {
    Sent::Unknown {
        why: "Check the destination before sending again.".into(),
    }
}

fn receipt(ok: bool, bytes: &[u8]) -> Sent {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return uncertain();
    };
    if ok
        && v["ok"] == true
        && let Some(id) = v["data"]["message_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
    {
        return Sent::Taken { message: id.into() };
    }
    if !ok {
        let code = &v["error"]["code"];
        match code
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| code.to_string())
            .as_str()
        {
            "429" | "99991400" | "11232" | "rate_limited" => {
                return Sent::Refused {
                    code: "rate_limited".into(),
                    words: "Feishu rate limited this delivery.".into(),
                    again: Some(60_000),
                };
            }
            "auth_required" | "invalid_argument" | "forbidden" | "not_configured"
            | "permission_denied" | "unauthorized" => {
                return refused("Check lark-cli bot access and the recipient.");
            }
            _ => {}
        }
    }
    uncertain()
}

#[async_trait]
impl Channel for Platforms {
    async fn send(&self, message: Outgoing<'_>) -> Sent {
        let (To::Push { target }, Content::Answer { text }) = (message.to, message.content) else {
            return refused("Only final answers can be delivered.");
        };
        if message.channel != "feishu" {
            return robot_send(&self.0, message.channel, target, text, message.delivery).await;
        }
        if !valid_recipient(target) {
            return refused("Invalid Feishu Open ID.");
        }
        let digest = super::sha256_hex(message.delivery.as_bytes());
        let mut cmd = Command::new("lark-cli");
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        let Ok(mut child) = cmd
            .args([
                "im",
                "+messages-send",
                "--as",
                "bot",
                "--user-id",
                target,
                "--idempotency-key",
                &format!("byok_{}", &digest[..40]),
                "--text",
                "-",
            ])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return refused("Install and configure lark-cli first.");
        };
        let Some(mut stdin) = child.stdin.take() else {
            return uncertain();
        };
        if stdin.write_all(text.as_bytes()).await.is_err() {
            return uncertain();
        }
        drop(stdin);
        match child.wait_with_output().await {
            Ok(out) => receipt(
                out.status.success(),
                if out.stdout.is_empty() {
                    &out.stderr
                } else {
                    &out.stdout
                },
            ),
            Err(_) => uncertain(),
        }
    }
    async fn find(&self, _: &TenantId, _: &str, _: &str) -> Found {
        Found::Unknown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    DingTalk,
    WeCom,
}
impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Self::DingTalk => "DingTalk",
            Self::WeCom => "WeCom",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Robot {
    pub service: Service,
    pub account: String,
    pub recipient: String,
    pub secret: Zeroizing<String>,
}
impl std::fmt::Debug for Robot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Robot([redacted])")
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Target {
    service: Service,
    account: String,
    recipient: String,
    nonce: [u8; 16],
}
fn slot(target: &str) -> String {
    format!("boki.push.{}", super::sha256_hex(target.as_bytes()))
}
fn problem(msg: &str) -> GroupError {
    GroupError::InvalidParams(msg.into())
}
impl Robot {
    pub(crate) async fn connect(
        &self,
        keys: &SharedSecrets,
        routes: &Channels,
        tenant: &TenantId,
        owner: &PersonId,
        bot: &BotId,
    ) -> Result<(), GroupError> {
        if self.secret.trim().is_empty()
            || [&self.account, &self.recipient]
                .iter()
                .any(|s| s.is_empty() || s.len() > 160 || s.chars().any(char::is_control))
        {
            return Err(problem("Enter the robot credentials and a recipient."));
        }
        if routes.allowed(tenant, bot).await?.is_some() {
            return Err(problem("Disconnect the existing route first."));
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| problem("Cannot create a connection."))?;
        let target = serde_json::to_string(&Target {
            service: self.service,
            account: self.account.clone(),
            recipient: self.recipient.clone(),
            nonce,
        })
        .map_err(|_| problem("Invalid recipient."))?;
        let name = slot(&target);
        keys.write(&name, self.secret.as_bytes())
            .map_err(|_| problem("Cannot save the robot secret to the system key store."))?;
        if routes
            .allow(tenant, owner, bot, self.service.name().into(), target)
            .await
            .is_err()
        {
            keys.delete(&name).map_err(|_| {
                problem("Route failed. The system key store could not remove the unused secret.")
            })?;
            return Err(problem("Cannot enable this route."));
        }
        Ok(())
    }
}

pub(crate) fn forget(keys: &SharedSecrets, route: &Allowed) -> Result<(), GroupError> {
    if matches!(route.channel.as_str(), "WeCom" | "DingTalk") {
        keys.delete(&slot(&route.target))
            .map_err(|_| problem("Forwarding stopped. Key store cleanup failed."))?;
    }
    Ok(())
}
pub(crate) fn label(route: &Allowed) -> String {
    if route.channel == "feishu" {
        return format!("Feishu · {}", route.target);
    }
    serde_json::from_str::<Target>(&route.target)
        .map(|t| format!("{} · {}", t.service.name(), t.recipient))
        .unwrap_or_else(|_| "Invalid route".into())
}
async fn robot_send(
    keys: &SharedSecrets,
    channel: &str,
    target: &str,
    text: &str,
    delivery: &str,
) -> Sent {
    let Ok(t) = serde_json::from_str::<Target>(target) else {
        return refused("Invalid route.");
    };
    if t.service.name() != channel {
        return refused("Route mismatch.");
    }
    let Ok(Some(secret)) = keys.read(&slot(target)) else {
        return refused("Check access to the robot credential.");
    };
    let secret = Zeroizing::new(secret);
    let Ok(key) = std::str::from_utf8(&secret) else {
        return refused("Invalid robot credential.");
    };
    match t.service {
        Service::DingTalk => ding(&t, key, text).await,
        Service::WeCom => wecom(&t, key, text, delivery).await,
    }
}

async fn ding(t: &Target, key: &str, text: &str) -> Sent {
    let Ok(client) = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return refused("HTTPS unavailable.");
    };
    let Ok(auth) = client
        .post("https://api.dingtalk.com/v1.0/oauth2/accessToken")
        .json(&json!({"appKey":t.account,"appSecret":key}))
        .send()
        .await
    else {
        return refused("DingTalk is unavailable.");
    };
    if !auth.status().is_success() {
        return refused("Check the registered DingTalk robot and administrator approval.");
    }
    let Ok(v) = auth.json::<Value>().await else {
        return refused("Invalid DingTalk response.");
    };
    let Some(token) = v["accessToken"].as_str().filter(|s| !s.is_empty()) else {
        return refused("Missing DingTalk authorization.");
    };
    let Ok(response)=client.post("https://api.dingtalk.com/v1.0/robot/oToMessages/batchSend")
        .header("x-acs-dingtalk-access-token",token)
        .json(&json!({"robotCode":t.account,"userIds":[t.recipient],"msgKey":"sampleText","msgParam":json!({"content":text}).to_string()}))
        .send().await else{return uncertain()};
    if response.status().is_client_error() {
        return refused("Check the DingTalk recipient, rate limit and permissions.");
    }
    if !response.status().is_success() {
        return uncertain();
    }
    let Ok(v) = response.json::<Value>().await else {
        return uncertain();
    };
    if ["flowControlledStaffIdList", "invalidStaffIdList"]
        .iter()
        .any(|k| {
            v[k].as_array()
                .is_some_and(|a| a.iter().any(|s| s == &t.recipient))
        })
    {
        return refused("DingTalk did not deliver to this staff ID.");
    }
    match v["processQueryKey"].as_str().filter(|s| !s.is_empty()) {
        Some(id) => Sent::Taken { message: id.into() },
        None => uncertain(),
    }
}

async fn wecom(t: &Target, key: &str, text: &str, delivery: &str) -> Sent {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let Ok((mut ws, _)) = connect_async("wss://openws.work.weixin.qq.com").await else {
        return refused("WeCom is unavailable.");
    };
    for (cmd, body) in [
        ("aibot_subscribe", json!({"bot_id":t.account,"secret":key})),
        (
            "aibot_send_msg",
            json!({"chatid":t.recipient,"chat_type":1,"msgtype":"markdown","markdown":{"content":text}}),
        ),
    ] {
        let id = format!("{cmd}_{delivery}");
        let frame = json!({"cmd":cmd,"headers":{"req_id":id},"body":body});
        if ws.send(Message::text(frame.to_string())).await.is_err() {
            return uncertain();
        }
        loop {
            let Some(Ok(message)) = ws.next().await else {
                return uncertain();
            };
            if !message.is_text() {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(&message.into_data()) else {
                return uncertain();
            };
            if v["headers"]["req_id"] != id {
                continue;
            }
            if v["errcode"] != 0 {
                return if v["errcode"].is_number() {
                    refused("Check WeCom robot access and recipient.")
                } else {
                    uncertain()
                };
            }
            if cmd == "aibot_send_msg" {
                return Sent::Taken { message: id };
            }
            break;
        }
    }
    uncertain()
}
