use super::Profile;
use agent_client_protocol_schema::{ProtocolVersion, v1 as acp};
use byok_platform::process_tree::{OwnedTree, ProcessTrees, Root};
use byok_runtime::{Event, Evidence, FailureClass, Launch, OpenError, StillRunning, TurnEnd};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStderr, ChildStdin, ChildStdout},
    sync::mpsc,
    time::timeout,
};
use tokio_util::codec::{FramedRead, LinesCodec};

struct Wire {
    stdin: ChildStdin,
    stdout: FramedRead<ChildStdout, LinesCodec>,
    tree: OwnedTree,
    seq: u64,
}

pub(super) struct Peer {
    wire: Wire,
    session: acp::SessionId,
    instructions: Option<String>,
}

pub(super) fn failed(message: &str) -> TurnEnd {
    TurnEnd::Failed {
        message: message.into(),
        evidence: Evidence::Structured,
        class: FailureClass::Unknown,
    }
}

fn stream_error(_: std::io::Error) -> OpenError {
    OpenError::Failed("Could not connect to the local agent.".into())
}

impl Wire {
    async fn write(&mut self, object: Value) -> Result<(), ()> {
        let mut bytes = serde_json::to_vec(&object).map_err(|_| ())?;
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await.map_err(|_| ())
    }
    async fn send(&mut self, method: &str, params: Value) -> Result<u64, ()> {
        self.seq += 1;
        self.write(json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params}))
            .await?;
        Ok(self.seq)
    }
    async fn next(&mut self) -> Result<Value, ()> {
        let line = self.stdout.next().await.ok_or(())?.map_err(|_| ())?;
        serde_json::from_str(&line).map_err(|_| ())
    }
    async fn reject(&mut self, msg: &Value) -> Result<(), ()> {
        let Some(id) = msg.get("id") else {
            return Ok(());
        };
        self.write(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported client operation"}})).await
    }
    async fn setup(&mut self, method: &str, params: Value) -> Result<Value, ()> {
        let id = self.send(method, params).await?;
        loop {
            let msg = self.next().await?;
            if msg.get("method").is_some() {
                self.reject(&msg).await?;
                continue;
            }
            if msg["id"] != id || msg.get("error").is_some() {
                return Err(());
            }
            return msg.get("result").cloned().ok_or(());
        }
    }
}

impl Peer {
    pub(super) async fn open(
        trees: &Arc<ProcessTrees>,
        profile: &Profile,
        launch: Launch,
    ) -> Result<Self, OpenError> {
        if launch.model.is_some() {
            return Err(OpenError::Unsupported("model".into()));
        }
        if launch.read_only || !launch.without_asking {
            return Err(OpenError::Missing("task consent".into()));
        }
        let program = launch
            .executable
            .ok_or_else(|| OpenError::Missing("executable".into()))?;
        let mut env = launch.env;
        let search = oar::local::SearchPath::new(&Default::default());
        env.insert("PATH".into(), search.child_path());
        for &(key, value) in profile.env {
            env.insert(key.into(), value.into());
        }
        for name in ["NO_PROXY", "no_proxy"] {
            let value = env.entry(name.into()).or_default();
            if !value.is_empty() {
                value.push(",");
            }
            value.push("127.0.0.1,localhost,::1");
        }
        let root = Root {
            program,
            args: profile.args.iter().map(Into::into).collect(),
            cwd: launch.cwd.clone(),
            env,
        };
        let (tree, pipes) = trees
            .spawn(root)
            .map_err(|_| OpenError::Failed("Cannot start the local agent.".into()))?;
        let mut stderr = ChildStderr::from_std(pipes.stderr).map_err(stream_error)?;
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        });
        let mut wire = Wire {
            tree,
            stdin: ChildStdin::from_std(pipes.stdin).map_err(stream_error)?,
            stdout: FramedRead::new(
                ChildStdout::from_std(pipes.stdout).map_err(stream_error)?,
                LinesCodec::new_with_max_length(8 * 1024 * 1024),
            ),
            seq: 0,
        };
        let init = acp::InitializeRequest::new(ProtocolVersion::V1)
            .client_info(acp::Implementation::new("Boki", env!("CARGO_PKG_VERSION")));
        let started = async {
            let init = wire.setup("initialize", json!(init)).await.map_err(|_| {
                OpenError::Failed("The agent did not complete ACP initialization.".into())
            })?;
            if init["protocolVersion"] != 1 {
                return Err(OpenError::Unsupported("ACP version".into()));
            }
            if !launch.mcp_servers.is_empty()
                && !profile.implicit_http
                && init["agentCapabilities"]["mcpCapabilities"]["http"] != true
            {
                return Err(OpenError::Unsupported("HTTP MCP".into()));
            }
            let mut servers = Vec::new();
            for server in launch.mcp_servers {
                // These are the device gateway's ephemeral endpoints. Keep the grant
                // out of URLs persisted by CLIs, command lines and chat history.
                let (base, grant) = server
                    .url
                    .rsplit_once('/')
                    .filter(|(base, g)| base.ends_with("/mcp") && !g.is_empty())
                    .ok_or_else(|| OpenError::Unsupported("device MCP endpoint".into()))?;
                let auth = acp::HttpHeader::new("Authorization", format!("Bearer {grant}"));
                servers.push(acp::McpServer::Http(
                    acp::McpServerHttp::new(server.name, format!("{base}/")).headers(vec![auth]),
                ));
            }
            let req = acp::NewSessionRequest::new(launch.cwd).mcp_servers(servers);
            let reply = wire.setup("session/new", json!(req)).await.map_err(|_| {
                OpenError::Failed(
                    "The agent refused to open a session. Check its login and model.".into(),
                )
            })?;
            let id = reply["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| OpenError::Failed("Missing ACP session ID.".into()))?;
            Ok(acp::SessionId::new(id))
        };
        let session = timeout(Duration::from_secs(60), started)
            .await
            .map_err(|_| OpenError::Failed("The agent timed out while connecting.".into()))??;
        Ok(Self {
            wire,
            session,
            instructions: launch.instructions,
        })
    }

    pub(super) fn id(&self) -> &str {
        &self.session.0
    }

    pub(super) async fn next(&mut self) -> Result<Value, ()> {
        self.wire.next().await
    }

    pub(super) async fn prompt(&mut self, text: String) -> Result<u64, ()> {
        let text = match self.instructions.take() {
            Some(instructions) => format!("{instructions}\n\n---\n\n{text}"),
            None => text,
        };
        let req = acp::PromptRequest::new(
            self.session.clone(),
            vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
        );
        self.wire.send("session/prompt", json!(req)).await
    }

    pub(super) async fn cancel(&mut self) -> Result<(), ()> {
        let params = acp::CancelNotification::new(self.session.clone());
        self.wire
            .write(json!({"jsonrpc":"2.0","method":"session/cancel","params":params}))
            .await
    }

    pub(super) async fn receive(
        &mut self,
        frame: Result<Value, ()>,
        pending: Option<u64>,
        stopping: bool,
        events: &mpsc::Sender<Event>,
    ) -> Result<Option<TurnEnd>, ()> {
        let mut msg = frame?;
        match msg["method"].as_str() {
            Some("session/update") => {
                if pending.is_none() || stopping || msg["params"]["sessionId"] != self.id() {
                    return Ok(None);
                }
                let update = msg["params"]["update"].take();
                if let Some("agent_message_chunk" | "tool_call" | "tool_call_update") =
                    update["sessionUpdate"].as_str()
                {
                    let event: acp::SessionUpdate =
                        serde_json::from_value(update).map_err(|_| ())?;
                    emit(event, events).await?;
                }
            }
            Some("session/request_permission") => {
                let request: acp::RequestPermissionRequest =
                    serde_json::from_value(msg["params"].take()).map_err(|_| ())?;
                // Only owner-enabled local drivers reach this session. Never save a
                // persistent choice. The device independently gates its MCP tools.
                let outcome = request
                    .options
                    .into_iter()
                    .find(|option| {
                        pending.is_some()
                            && !stopping
                            && request.session_id == self.session
                            && option.kind == acp::PermissionOptionKind::AllowOnce
                    })
                    .map_or(acp::RequestPermissionOutcome::Cancelled, |opt| {
                        acp::RequestPermissionOutcome::Selected(
                            acp::SelectedPermissionOutcome::new(opt.option_id),
                        )
                    });
                self.wire.write(json!({"jsonrpc":"2.0","id":msg["id"],"result":acp::RequestPermissionResponse::new(outcome)})).await?;
            }
            Some(_) => self.wire.reject(&msg).await?,
            None => {
                if pending.is_none() || msg["id"].as_u64() != pending {
                    return Err(());
                }
                if msg.get("error").is_some() {
                    return Ok(Some(failed("The local agent rejected the prompt.")));
                }
                let reply: acp::PromptResponse =
                    serde_json::from_value(msg["result"].take()).map_err(|_| ())?;
                return Ok(Some(match reply.stop_reason {
                    acp::StopReason::EndTurn => TurnEnd::Completed,
                    acp::StopReason::Cancelled if stopping => TurnEnd::Interrupted,
                    _ => failed("The local agent stopped before completing the task."),
                }));
            }
        }
        Ok(None)
    }

    pub(super) async fn close(self) -> Result<(), StillRunning> {
        let mut tree = self.wire.tree;
        drop(self.wire.stdin);
        tokio::task::spawn_blocking(move || tree.end(Duration::from_secs(5)))
            .await
            .map_err(|_| StillRunning("Could not wait for the CLI".into()))?
            .map_err(|e| StillRunning(e.to_string()))
    }
}

async fn emit(update: acp::SessionUpdate, events: &mpsc::Sender<Event>) -> Result<(), ()> {
    let (id, status) = match update {
        acp::SessionUpdate::AgentMessageChunk(chunk) => {
            if let acp::ContentBlock::Text(text) = chunk.content {
                events
                    .send(Event::Text { delta: text.text })
                    .await
                    .map_err(|_| ())?;
            }
            return Ok(());
        }
        acp::SessionUpdate::ToolCall(tool) => {
            let id = tool.tool_call_id.to_string();
            events
                .send(Event::ToolStarted {
                    call: id.clone(),
                    name: tool.name.unwrap_or(tool.title),
                    input: None,
                })
                .await
                .map_err(|_| ())?;
            (id, Some(tool.status))
        }
        acp::SessionUpdate::ToolCallUpdate(tool) => {
            (tool.tool_call_id.to_string(), tool.fields.status)
        }
        _ => return Ok(()),
    };
    if let Some(status @ (acp::ToolCallStatus::Completed | acp::ToolCallStatus::Failed)) = status {
        events
            .send(Event::ToolEnded {
                call: id,
                failed: status == acp::ToolCallStatus::Failed,
                output: None,
            })
            .await
            .map_err(|_| ())?;
    }
    Ok(())
}
