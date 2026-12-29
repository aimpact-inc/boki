//! The OAR text transport is independent of a Bot. It cannot accept Boki's MCP
//! contracts, so it is never a candidate for an automatic or delegated turn.
use oar::local::{Agent, Login, Pool, PoolOptions, Prompt, SearchPath, Target};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::watch;

use crate::store::AgentState;

pub fn mode(profile: Agent) -> AgentState {
    match profile {
        Agent::Antigravity
        | Agent::Opencode
        | Agent::Cursor
        | Agent::Grok
        | Agent::Dsh
        | Agent::Hermes
        | Agent::Omp => AgentState::TextOnly(profile),
        _ => AgentState::DetectedOnly,
    }
}

fn target(profile: Agent) -> Result<Target, Problem> {
    let search = SearchPath::new(&Default::default());
    let program = search.find(profile).ok_or(Problem::Missing)?;
    let mut target = Target::new(profile, program);
    // Finder does not inherit the shell's PATH. Script launchers still need their interpreter.
    let path = search
        .child_path()
        .into_string()
        .map_err(|_| Problem::Unavailable)?;
    target.env.insert("PATH".into(), Some(path));
    Ok(target)
}

fn pool() -> Pool {
    Pool::new(PoolOptions {
        client_name: "Boki".into(),
        client_version: env!("CARGO_PKG_VERSION").into(),
        idle_ttl: Duration::ZERO,
        ..Default::default()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Missing,
    Login,
    Unknown,
    Stopped,
    NoAnswer,
    Unavailable,
    Timeout,
}

impl From<oar::Error> for Problem {
    fn from(err: oar::Error) -> Self {
        match err {
            oar::Error::Cancelled => Self::Stopped,
            oar::Error::Timeout(_) => Self::Timeout,
            oar::Error::RuntimeFailure {
                credential: Some(_),
                ..
            } => Self::Login,
            _ => Self::Unavailable,
        }
    }
}

pub async fn check(profile: Agent) -> Result<(), Problem> {
    let target = target(profile)?;
    let pool = pool();
    // OAR's Antigravity probe only checks a Keychain hint. Opening its ACP
    // model catalog exercises the same connection as a prompt without sending one.
    let connect = async {
        if profile == Agent::Antigravity {
            pool.models(&target).await?;
            return Ok(());
        }
        match pool.probe(&target).await? {
            Login::Ready => Ok(()),
            Login::NeedsLogin => Err(Problem::Login),
            Login::Unknown => Err(Problem::Unknown),
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(60), connect).await;
    pool.shutdown(Duration::from_secs(5)).await;
    result.map_err(|_| Problem::Timeout)?
}

pub async fn ask(
    profile: Agent,
    input: String,
    cancel: Arc<AtomicBool>,
    stream: watch::Sender<String>,
) -> Result<String, Problem> {
    let target = target(profile)?;
    let pool = pool();
    let prompt = Prompt {
        text: &input,
        instructions: "Reply in plain text or Markdown. You are in a text-only conversation. Do not run tools, commands or change files.",
        ..Default::default()
    };
    let result = pool
        .complete(
            &target,
            prompt,
            cancel.clone(),
            |_| {},
            |delta| {
                stream.send_modify(|body| body.push_str(delta));
            },
        )
        .await;
    pool.shutdown(Duration::from_secs(5)).await;
    if cancel.load(Ordering::Acquire) {
        return Err(Problem::Stopped);
    }
    let answer = result?;
    if answer.trim().is_empty() {
        return Err(Problem::NoAnswer);
    }
    Ok(answer)
}
