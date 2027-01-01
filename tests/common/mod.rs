//! Shared deterministic `byok_runtime::Runtime` fixture for integration tests.

#[cfg(target_os = "macos")]
pub mod code;
pub mod host;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod model;
#[cfg(target_os = "macos")]
pub mod shop;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use byok_device::runtimes::Candidate;
use byok_kernel::Executor;
use byok_runtime::{
    AccountConfig, AccountStatus, AccountUsage, Control, ControlError, Descriptor, DiscoveredModel,
    Event, Found, Launch, OpenError, Runtime, Session, SessionRef, StillRunning, ToolCall,
    ToolGate, ToolText, TurnEnd, UserInput, Verdict,
};
use byok_wire::v9::offer::ExecutionTarget;
use byok_wire::v9::{MessageType, Payload};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

/// Deterministic in-process runtime supporting real `ToolGate` authorization and interruptible
/// turns without spawning an external CLI agent.
///
/// Prompt directives:
/// - `[[gate]]`: invokes `tool_gate.authorize` on a synthetic `write` call and emits
///   `"Gated turn completed."` when allowed or the denial reason when rejected.
/// - `[[hold]]`: emits `"Holding turn..."` and waits until interrupted.
/// - `[[delegate]]`: use the Host result tool to open work with the selected executor.
/// - `[[who]]`: names this runtime and the agents that its prompt offers for tasks.
/// - `[[model]]`: names this runtime and the model that it was started with.
/// - `[[effort]]`: names how long this runtime was told to think.
/// - anything else: emits `"Scripted reply."` and completes.
#[derive(Debug)]
pub struct GatedRuntime {
    descriptor: Descriptor,
    /// Whether somebody is signed in, when it can say so.
    status: Option<Arc<AtomicBool>>,
}

impl GatedRuntime {
    pub fn new(harness_id: &str) -> Self {
        Self {
            descriptor: Descriptor {
                id: Executor::new(harness_id).expect("valid harness id"),
                steer: false,
                resume: true,
                mcp_servers: true,
                tool_gate: true,
                provider_key: false,
                effort: false,
                instructions: true,
                file_scope: true,
                read_only: true,
                provider: false,
                usage_per_request: false,
                subscription: false,
                images: false,
                skills: true,
                search: false,
                search_capability: None,
                accounts: None,
                prepare_input: false,
                only_without_asking: false,
            },
            status: None,
        }
    }
}

/// An agent that a person has installed: it brings its own model and has no tool gate.
#[allow(dead_code)]
pub fn installed_agent(harness_id: &str, signed_in: bool, never_asks: bool) -> Candidate {
    agent_with_sign_in(harness_id, Arc::new(signed_in.into()), never_asks)
}

/// One that asks and that nobody can hold to reading.
#[allow(dead_code)]
pub fn task_agent(harness_id: &str) -> Candidate {
    let mut runtime = GatedRuntime::new(harness_id);
    runtime.descriptor.tool_gate = false;
    runtime.descriptor.file_scope = false;
    runtime.descriptor.read_only = false;
    runtime.status = Some(Arc::new(true.into()));
    Candidate {
        runtime: Arc::new(runtime),
        executable: None,
    }
}

#[allow(dead_code)]
pub fn agent_with_sign_in(
    harness_id: &str,
    signed_in: Arc<AtomicBool>,
    never_asks: bool,
) -> Candidate {
    let mut runtime = GatedRuntime::new(harness_id);
    runtime.descriptor.tool_gate = false;
    runtime.descriptor.file_scope = false;
    runtime.descriptor.read_only = !never_asks;
    runtime.descriptor.only_without_asking = never_asks;
    if !never_asks {
        runtime.descriptor.subscription = true;
        runtime.descriptor.effort = true;
        runtime.descriptor.accounts = Some(AccountConfig {
            config_dir_env: "GATED_HOME".into(),
            keychain_service_prefix: None,
            login_args: vec!["login".into()],
            login_origins: Vec::new(),
            usage_probe: true,
        });
        runtime.status = Some(signed_in);
    }
    Candidate {
        runtime: Arc::new(runtime),
        executable: None,
    }
}

#[allow(dead_code)]
pub fn gated_candidate(harness_id: &str) -> Candidate {
    Candidate {
        runtime: Arc::new(GatedRuntime::new(harness_id)),
        executable: None,
    }
}

/// It runs the models that the owner adds.
#[allow(dead_code)]
pub fn keyed_candidate(harness_id: &str) -> Candidate {
    let mut runtime = GatedRuntime::new(harness_id);
    runtime.descriptor.provider = true;
    runtime.descriptor.provider_key = true;
    Candidate {
        runtime: Arc::new(runtime),
        executable: None,
    }
}

#[allow(dead_code)]
pub fn device_default_target(harness_id: &str) -> ExecutionTarget {
    let raw = json!({
        "instruction": "target-template",
        "agentRef": { "agentId": "boki", "profileRevision": "1" },
        "session": { "mode": "fresh" },
        "target": {
            "lane": "harness",
            "harnessId": harness_id,
            "selection": { "mode": "device-default" },
        },
        "egressPolicy": {
            "policyRevision": "default-v1",
            "activity": {
                "delivery": "latest-value",
                "maxCoalesceMs": 250,
                "maxEventBytes": 262_144,
            },
            "reliable": {
                "maxPendingEventsPerAgent": 256,
                "maxPendingBytesPerAgent": 4_194_304,
                "maxPendingBytesPerTenant": 16_777_216,
            },
            "transfers": {
                "workspace": "disabled",
                "transcript": "disabled",
                "artifact": "disabled",
            },
        },
    });
    let Payload::TaskOffer(offer) = Payload::decode(MessageType::TaskOffer, &raw.to_string())
        .expect("valid TaskOffer template")
    else {
        unreachable!("TaskOffer decode always yields Payload::TaskOffer");
    };
    offer.terms().target.clone()
}

#[derive(Debug)]
enum TurnState {
    Idle(mpsc::Sender<Event>),
    Running(Option<oneshot::Sender<()>>),
    Closed,
}

#[derive(Debug)]
struct GatedControlState {
    servers: Vec<byok_runtime::McpServer>,
    turn: Mutex<TurnState>,
    tool_gate: Option<Arc<dyn ToolGate>>,
    id: String,
    model: Option<String>,
    effort: Option<String>,
}

impl GatedControlState {
    fn turn(&self) -> std::sync::MutexGuard<'_, TurnState> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run_prompt(&self, text: String, events: &mpsc::Sender<Event>) -> Option<()> {
        if text.contains("[[gate]]") {
            let call = ToolCall {
                name: "write".to_owned(),
                arguments: json!({ "path": "diagnostic.txt" }).to_string(),
            };
            events
                .send(Event::ToolStarted {
                    call: "call-gate-1".to_owned(),
                    name: call.name.clone(),
                    input: Some(ToolText::Whole(call.arguments.clone())),
                })
                .await
                .ok()?;
            let verdict = match &self.tool_gate {
                Some(gate) => gate.authorize(&call).await,
                None => Verdict::Allow,
            };
            events
                .send(Event::ToolEnded {
                    call: "call-gate-1".to_owned(),
                    failed: verdict != Verdict::Allow,
                    output: Some(ToolText::Whole("ok".to_owned())),
                })
                .await
                .ok()?;
            let reply = match verdict {
                Verdict::Allow => "Gated turn completed.".to_owned(),
                Verdict::Deny { reason } => reason,
            };
            events.send(Event::Text { delta: reply }).await.ok()?;
            return Some(());
        }
        if text.contains("[[hold]]") {
            events
                .send(Event::Text {
                    delta: "Holding turn...".to_owned(),
                })
                .await
                .ok()?;
            std::future::pending::<()>().await;
        }
        let host_state = || -> Option<serde_json::Value> {
            let state = text
                .split_once("# State of the Host now (data)\n")?
                .1
                .lines()
                .next()?;
            serde_json::from_str(state).ok()
        };
        let delta = if text.trim_end().ends_with("[[delegate]]") {
            let state = host_state()?;
            let [model] = state["models"].as_array()?.as_slice() else {
                return None;
            };
            let server = self.servers.iter().find(|s| s.name == "byokagentresult")?;
            let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"submit_result","arguments":{"open_thread":[{
                    "localId":"totals","title":"Totals","provider":model["id"],
                    "request":"[[totals]]","reason":"Use the selected task executor"
                }]}
            }});
            let reply: serde_json::Value = reqwest::Client::builder()
                .no_proxy()
                .build()
                .ok()?
                .post(&server.url)
                .header("MCP-Protocol-Version", "2025-06-18")
                .header("Accept", "application/json, text/event-stream")
                .json(&request)
                .send()
                .await
                .ok()?
                .json()
                .await
                .ok()?;
            assert!(reply.get("result").is_some() && reply["result"]["isError"] != true);
            format!("Delegated to {}", model["id"])
        } else if text.contains("# News of your threads (data)") && text.contains("fixture-totals")
        {
            let state = host_state()?;
            let summaries = state["threads"]
                .as_array()?
                .iter()
                .filter_map(|thread| thread["last"].as_str());
            summaries.collect::<Vec<_>>().join("\n")
        } else if text.contains("[[who]]") {
            let sees = |id: &&str| text.contains(&format!("agent:{id}"));
            let agents = ["claude", "codex", "grok", "opencode"];
            let sees: Vec<_> = agents.into_iter().filter(sees).collect();
            format!("{} sees {}", self.id, sees.join(" "))
        } else if text.contains("[[effort]]") {
            let effort = self.effort.as_deref().unwrap_or("its own");
            format!("{} thinks: {effort}", self.id)
        } else if text.contains("[[model]]") {
            let model = self.model.as_deref().unwrap_or("its own model");
            format!("{} on {model}", self.id)
        } else {
            "Scripted reply.".to_owned()
        };
        events.send(Event::Text { delta }).await.ok()?;
        Some(())
    }
}

#[async_trait]
impl Runtime for GatedRuntime {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    async fn probe(&self, launch: Launch) -> Result<Found, OpenError> {
        Ok(Found {
            executable: launch.executable.unwrap_or_else(|| "/gated-runtime".into()),
            version: Some("1.0.0-test".to_owned()),
        })
    }

    async fn account_status(&self, _launch: Launch) -> Result<AccountStatus, OpenError> {
        Ok(
            match self.status.as_ref().map(|is| is.load(Ordering::SeqCst)) {
                Some(true) => AccountStatus::SignedIn {
                    subscription: self.descriptor.subscription,
                    identity: None,
                },
                Some(false) => AccountStatus::SignedOut { reason: None },
                None => AccountStatus::Unknown { reason: None },
            },
        )
    }

    async fn account_usage(&self, _launch: Launch) -> Result<AccountUsage, OpenError> {
        Ok(AccountUsage::ReauthRequired {
            reason: Some("expired".into()),
        })
    }

    async fn models(&self, _launch: Launch) -> Result<Vec<DiscoveredModel>, OpenError> {
        if self.status.is_none() {
            return Err(OpenError::Unsupported("models".into()));
        }
        let models = json!([
            {"id": "large", "name": "Large", "effortLevels": ["low", "ultra"], "isDefault": true},
            {"id": "vendor/small:1"},
        ]);
        Ok(serde_json::from_value(models).expect("models"))
    }

    async fn start(&self, launch: Launch) -> Result<Session, OpenError> {
        if self.descriptor.subscription && (!launch.subscription || launch.provider_key.is_some()) {
            return Err(OpenError::Missing("subscription".into()));
        }
        let (tx, events) = mpsc::channel(32);
        let state = Arc::new(GatedControlState {
            turn: Mutex::new(TurnState::Idle(tx)),
            servers: launch.mcp_servers,
            tool_gate: launch.tool_gate,
            id: self.descriptor.id.as_str().to_owned(),
            model: launch.model,
            effort: launch.effort,
        });
        Ok(Session {
            control: Arc::new(GatedControl(state)),
            events,
        })
    }
}

#[derive(Debug)]
struct GatedControl(Arc<GatedControlState>);

#[async_trait]
impl Control for GatedControl {
    fn session_ref(&self) -> SessionRef {
        SessionRef("gated-session".to_owned())
    }

    async fn prompt(&self, input: UserInput) -> Result<(), ControlError> {
        let (stop, stopped) = oneshot::channel();
        let events = {
            let mut turn = self.0.turn();
            match std::mem::replace(&mut *turn, TurnState::Running(Some(stop))) {
                TurnState::Idle(events) => events,
                TurnState::Running(prev) => {
                    *turn = TurnState::Running(prev);
                    return Err(ControlError::Busy);
                }
                TurnState::Closed => {
                    *turn = TurnState::Closed;
                    return Err(ControlError::Closed);
                }
            }
        };
        let state = Arc::clone(&self.0);
        tokio::spawn(async move {
            let end = tokio::select! {
                _ = stopped => TurnEnd::Interrupted,
                _ = state.run_prompt(input.text, &events) => TurnEnd::Completed,
            };
            if let Ok(permit) = events.reserve().await {
                let mut turn = state.turn();
                if matches!(*turn, TurnState::Running(_)) {
                    *turn = TurnState::Idle(events.clone());
                }
                permit.send(Event::TurnEnded(end));
            }
        });
        Ok(())
    }

    async fn steer(&self, _input: UserInput) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    async fn interrupt(&self) -> Result<(), ControlError> {
        match &mut *self.0.turn() {
            TurnState::Closed => Err(ControlError::Closed),
            TurnState::Idle(_) => Err(ControlError::NotRunning),
            TurnState::Running(stop) => {
                *stop = None;
                Ok(())
            }
        }
    }

    async fn close(&self) -> Result<(), StillRunning> {
        *self.0.turn() = TurnState::Closed;
        Ok(())
    }
}
