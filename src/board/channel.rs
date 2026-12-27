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

pub(crate) struct Platforms(pub SharedSecrets, pub std::path::PathBuf);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FeishuRoute {
    pub app_id: String,
    pub owner: String,
    pub recipient: String,
}
impl FeishuRoute {
    pub(super) fn encode(&self) -> Result<String, GroupError> {
        if !valid_recipient(&self.recipient)
            || !valid_recipient(&self.owner)
            || self.app_id.is_empty()
        {
            return Err(problem("Check the connected Feishu account and recipient."));
        }
        serde_json::to_string(self).map_err(|_| problem("Invalid Feishu route."))
    }
    pub(crate) async fn verified_command(
        &self,
        cli: &crate::connectors::cli::Cli,
    ) -> Option<Command> {
        let Ok(crate::connectors::State::Connected { account, profile }) = cli.status().await
        else {
            return None;
        };
        if profile != self.app_id || account != self.owner || !valid_recipient(&self.recipient) {
            return None;
        }
        cli.command().ok()
    }
}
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
        let (text, _) = crate::board::split_reply(text);
        if message.channel != "feishu" {
            return robot_send(&self.0, message.channel, target, text, message.delivery).await;
        }
        let Ok(route) = serde_json::from_str::<FeishuRoute>(target) else {
            return refused("Reconnect Feishu and authorize the recipient again.");
        };
        let _guard = crate::connectors::FEISHU.lock().await;
        let service =
            crate::connectors::cli::Cli::new(&self.1, crate::connectors::Provider::Feishu);
        let Some(cli) = route.verified_command(&service).await else {
            return refused("The Feishu identity changed. Review the forwarding route.");
        };
        feishu(cli, &route.recipient, text, message.delivery).await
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
// Persist the public slot fingerprint before either side of a non-atomic route/key change.
// Only a route that is still active may keep its credential after a restart.
#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    bot: BotId,
    digest: String,
}
const AREA: &str = "boki.channel.cleanup";
const ROW: &str = "route";
impl super::GroupsStore {
    async fn pending_route(&self) -> Result<Option<super::Versioned<Option<Pending>>>, GroupError> {
        super::load_json(&*self.store, &self.tenant, AREA, ROW).await
    }
    async fn mark(&self, version: Option<u64>, value: Option<Pending>) -> Result<(), GroupError> {
        let change = super::json_change(AREA, ROW.into(), version, &value, vec![])?;
        super::write_rows(&*self.store, &self.tenant, vec![], vec![change]).await?;
        Ok(())
    }
    pub(crate) async fn remember_route(&self, bot: &BotId, target: &str) -> Result<(), GroupError> {
        let old = self.pending_route().await?;
        if old.as_ref().is_some_and(|r| r.value.is_some()) {
            return Err(problem(
                "Unlock the system key store before changing this route.",
            ));
        }
        self.mark(
            old.map(|r| r.revision),
            Some(Pending {
                bot: bot.clone(),
                digest: super::sha256_hex(target.as_bytes()),
            }),
        )
        .await
    }
    pub(crate) async fn reconcile_route(
        &self,
        keys: &SharedSecrets,
        routes: &Channels,
    ) -> Result<(), GroupError> {
        let Some(row) = self.pending_route().await? else {
            return Ok(());
        };
        let Some(pending) = row.value else {
            return Ok(());
        };
        let active = routes.allowed(&self.tenant, &pending.bot).await?;
        if !active.is_some_and(|r| super::sha256_hex(r.target.as_bytes()) == pending.digest) {
            let name = format!("boki.push.{}", pending.digest);
            keys.delete(&name).map_err(|_|problem("Unlock the system key store to finish removing the old robot credential, then retry."))?;
        }
        self.mark(Some(row.revision), None).await
    }
}
impl Robot {
    pub(crate) async fn connect(
        &self,
        keys: &SharedSecrets,
        routes: &Channels,
        board: &super::GroupsStore,
        owner: &PersonId,
        bot: &BotId,
    ) -> Result<(), GroupError> {
        let tenant = &board.tenant;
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
        board.remember_route(bot, &target).await?;
        let result = match keys.write(&name, self.secret.as_bytes()) {
            Ok(()) => routes
                .allow(tenant, owner, bot, self.service.name().into(), target)
                .await
                .map_err(|_| problem("Cannot enable this route.")),
            Err(_) => Err(problem(
                "Cannot save the robot secret to the system key store.",
            )),
        };
        board.reconcile_route(keys, routes).await?;
        result
    }
}

pub(crate) fn label(route: &Allowed) -> String {
    if route.channel == "feishu" {
        return match serde_json::from_str::<FeishuRoute>(&route.target) {
            Ok(bound) => format!("{} · {}", crate::ui::locale::l("Feishu"), bound.recipient),
            Err(_) => crate::ui::locale::l("Needs re-auth").into(),
        };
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
    ding_request(client, "https://api.dingtalk.com", t, key, text).await
}
async fn ding_request(
    client: reqwest::Client,
    base: &str,
    t: &Target,
    key: &str,
    text: &str,
) -> Sent {
    let Ok(auth) = client
        .post(format!("{base}/v1.0/oauth2/accessToken"))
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
    let Ok(response)=client.post(format!("{base}/v1.0/robot/oToMessages/batchSend"))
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
    let Ok((ws, _)) = tokio_tungstenite::connect_async("wss://openws.work.weixin.qq.com").await
    else {
        return refused("WeCom is unavailable.");
    };
    wecom_session(ws, t, key, text, delivery).await
}
async fn wecom_session<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut ws: tokio_tungstenite::WebSocketStream<T>,
    t: &Target,
    key: &str,
    text: &str,
    delivery: &str,
) -> Sent {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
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

async fn feishu(mut cmd: Command, target: &str, text: &str, delivery: &str) -> Sent {
    let digest = super::sha256_hex(delivery.as_bytes());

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

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::AsyncReadExt;
    use tokio_tungstenite::tungstenite::Message;

    #[tokio::test]
    async fn isolated_platform_receipts() {
        #[cfg(unix)]
        {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c",r#"test "$(cat)" = "result" && test "$1" = "im" && test "$6" = "ou_local" && printf '%s' '{"ok":true,"data":{"message_id":"received"}}'"#,"fixture"]);
            assert_eq!(
                feishu(cmd, "ou_local", "result", "test").await,
                Sent::Taken {
                    message: "received".into()
                }
            );
        }
        assert!(matches!(
            receipt(true, br#"{"ok":true}"#),
            Sent::Unknown { .. }
        ));
        assert!(matches!(
            receipt(false, br#"{"error":{"code":429}}"#),
            Sent::Refused { again: Some(_), .. }
        ));
        let mut t = Target {
            service: Service::DingTalk,
            recipient: "local".into(),
            account: "robot".into(),
            nonce: [0; 16],
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mock = tokio::spawn(async move {
            for (path, reply) in [
                ("/v1.0/oauth2/accessToken", json!({"accessToken":"local"})),
                (
                    "/v1.0/robot/oToMessages/batchSend",
                    json!({"processQueryKey":"received"}),
                ),
            ] {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut header = vec![];
                while !header.ends_with(b"\r\n\r\n") {
                    header.push(s.read_u8().await.unwrap());
                }
                let h = String::from_utf8(header).unwrap().to_ascii_lowercase();
                assert!(h.starts_with(&format!("post {} ", path.to_ascii_lowercase())));
                let len = h
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; len];
                s.read_exact(&mut body).await.unwrap();
                let payload: Value = serde_json::from_slice(&body).unwrap();
                if path.ends_with("batchSend") {
                    assert!(h.contains("x-acs-dingtalk-access-token: local"));
                    assert_eq!(payload["userIds"], json!(["local"]));
                    assert_eq!(payload["msgParam"], json!({"content":"result"}).to_string());
                }
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.to_string().len()
                );
                s.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            ding_request(client, &base, &t, "fixture", "result").await,
            Sent::Taken {
                message: "received".into()
            }
        );
        mock.await.unwrap();
        t.service = Service::WeCom;
        let (left, right) = tokio::io::duplex(8192);
        let server = tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(left).await.unwrap();
            for cmd in ["aibot_subscribe", "aibot_send_msg"] {
                let m = ws.next().await.unwrap().unwrap();
                let v: Value = serde_json::from_slice(&m.into_data()).unwrap();
                assert_eq!(v["cmd"], cmd);
                if cmd == "aibot_send_msg" {
                    assert_eq!(v["body"]["chatid"], "local");
                    assert_eq!(v["body"]["markdown"]["content"], "result");
                }
                ws.send(Message::text(
                    json!({"headers":v["headers"],"errcode":0}).to_string(),
                ))
                .await
                .unwrap();
            }
        });
        let (ws, _) = tokio_tungstenite::client_async("ws://localhost/", right)
            .await
            .unwrap();
        assert!(matches!(
            wecom_session(ws, &t, "fixture", "result", "delivery").await,
            Sent::Taken { .. }
        ));
        server.await.unwrap();
    }
}
