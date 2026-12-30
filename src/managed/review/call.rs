//! One question to a model, and nothing else: no tool, no checkout, no memory, no earlier session.
//!
//! It is not a turn of a bot. A turn that fails is news for the inbox and the phone, may be started
//! a second time, and leaves what it read in the conversation.

use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use byok_runtime::{
    Event, FailureClass, Launch, PrepareInput, PreparedLaunch, Runtime, TurnEnd, open_unless,
};
use tokio::sync::mpsc::Receiver;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::input::Input;

const WITHIN: Duration = Duration::from_secs(15 * 60);
const END_WITHIN: Duration = Duration::from_secs(20);
/// Of an answer. It goes to whoever changes the version next, as far as it blocks.
const ANSWER_MAX: usize = 32 * 1024;
/// Of all that is sent, whatever the model has room for.
const INPUT_MAX: usize = 512 * 1024;

/// The model that the user chose for tasks.
#[derive(Clone)]
pub(crate) struct Model {
    /// Pi, see [`crate::bridge::PersonalHostBridge::code_model`].
    pub runtime: Arc<dyn Runtime>,
    /// Its folders are of no use any more.
    pub launch: Launch,
    /// Where the worker notes its processes.
    pub records: PathBuf,
}

pub(super) struct Reply {
    /// Only an answer that came to its end.
    pub answer: Option<String>,
    /// Why there is none, or what is not certain about it.
    pub limits: Vec<String>,
    /// The runtime accounted for a full textual diff supplied by the Host.
    pub full_input: bool,
    pub model: Option<String>,
}

impl Reply {
    pub fn none(why: &str) -> Self {
        Self {
            answer: None,
            limits: vec![why.to_owned()],
            full_input: false,
            model: None,
        }
    }
}

impl Model {
    /// Hardly any text has less than two bytes for a token, and a quarter is left for the answer.
    /// Some services silently drop what is too much.
    pub(super) fn has_room_for(&self, input: &Input) -> bool {
        let provider = self.launch.provider.as_ref();
        let tokens = provider.map_or(0, |provider| provider.context_tokens / 4 * 3);
        input.len() <= INPUT_MAX && input.len() as u64 / 2 <= tokens
    }

    /// `folder` is made here, and is gone afterwards: the runtime keeps in it what it was asked.
    pub(super) async fn ask(
        &self,
        input: &Input,
        folder: &Path,
        mut stop: watch::Receiver<bool>,
    ) -> Reply {
        let mut reply = self.ask_in(input, folder, &mut stop).await;
        if remove(folder).is_err() {
            reply.limits.push(
                "Boki could not remove what the model’s program kept of the question.".to_owned(),
            );
        }
        reply
    }

    async fn ask_in(
        &self,
        input: &Input,
        folder: &Path,
        stop: &mut watch::Receiver<bool>,
    ) -> Reply {
        let failed = || Reply::none("The model could not be started.");
        let until = Instant::now() + WITHIN;
        let place = |name: &str| {
            let place = folder.join(name);
            let mut builder = std::fs::DirBuilder::new();
            let made = builder.recursive(true).mode(0o700).create(&place);
            made.map(|()| place)
        };
        let (Ok(cwd), Ok(scratch), Ok(state)) = (place("home"), place("scratch"), place("state"))
        else {
            return failed();
        };
        let session_id = uuid::Uuid::new_v4().to_string();
        let Some(provider) = self.launch.provider.clone() else {
            return failed();
        };
        let prepare = self.runtime.prepare(PrepareInput {
            reasoning: None,
            effort: self.launch.effort.clone(),
            cwd: cwd.clone(),
            scratch: scratch.clone(),
            records: self.records.clone(),
            env: self.launch.env.clone(),
            executable: self.launch.executable.clone(),
            instructions: Some(input.instructions.clone()),
            provider,
            mcp_servers: vec![],
            images: false,
            session_id: session_id.clone(),
            history: vec![],
            prompt: input.prompt.clone(),
            hide_built_in_tools: true,
        });
        let prepared = match tokio::select! {
            prepared = timeout_at(until, prepare) => prepared,
            _ = stop.wait_for(|stop| *stop) => return stopped(),
        } {
            Ok(Ok(prepared)) => prepared,
            _ => return failed(),
        };
        if !prepared.tool_names.is_empty() {
            return Reply::none(
                "The model’s program would have given it tools, so it was not asked.",
            );
        }
        // The runtime sends nothing but the request with this digest, so what was looked at above
        // is what goes out.
        let launch = Launch {
            cwd,
            scratch,
            state,
            instructions: Some(input.instructions.clone()),
            resume: None,
            mcp_servers: vec![],
            tool_gate: None,
            file_scope: None,
            read_only: false,
            without_asking: false,
            images: false,
            skills: vec![],
            search: None,
            search_keys: Default::default(),
            prepared: Some(PreparedLaunch {
                reasoning: None,
                session_id,
                history: vec![],
                expected_request_body_sha256: prepared.body_sha256,
                hide_built_in_tools: true,
            }),
            ..self.launch.clone()
        };
        let opened = open_unless(&*self.runtime, launch, stop.clone());
        let mut session = match timeout_at(until, opened).await {
            Ok(Ok(session)) => session,
            _ if *stop.borrow() => return stopped(),
            _ => return failed(),
        };
        let control = session.control.clone();
        let receive = async {
            if control.prompt(input.prompt.clone().into()).await.is_err() {
                return failed();
            }
            self.read(&mut session.events, input).await
        };
        let mut reply = tokio::select! {
            biased;
            _ = stop.wait_for(|stop| *stop) => stopped(),
            () = tokio::time::sleep_until(until) => Reply::none("The model took too long."),
            reply = receive => reply,
        };
        // It has nothing to finish. Closing ends its processes, and with them a request on its way.
        let closed = async {
            while control.close().await.is_err() {
                sleep(Duration::from_millis(200)).await;
            }
        };
        if timeout(END_WITHIN, closed).await.is_err() {
            reply
                .limits
                .push("The model’s program may still run.".to_owned());
        }
        reply
    }

    async fn read(&self, events: &mut Receiver<Event>, input: &Input) -> Reply {
        let (mut answer, mut used) = (String::new(), None);
        let mut model = None;
        loop {
            let event = events.recv().await;
            if model.is_some() && !matches!(event, Some(Event::TurnEnded(_))) {
                return Reply::none("The runtime did not return a unique final model identity.");
            }
            match event {
                Some(Event::Text { delta }) => {
                    answer.push_str(&delta);
                    if answer.len() > ANSWER_MAX {
                        return Reply::none("The answer was longer than Boki takes.");
                    }
                }
                Some(Event::ToolStarted { .. } | Event::ToolEnded { .. }) => {
                    return Reply::none("The model used a tool, which it must not have.");
                }
                Some(Event::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    ..
                }) => {
                    // What came from the cache is in `input_tokens`, but some services count it apart.
                    // Zero is no count.
                    let cached = cache_read_tokens.unwrap_or(0);
                    used = input_tokens
                        .map(|input| {
                            if cached > input {
                                input.saturating_add(cached)
                            } else {
                                input
                            }
                        })
                        .filter(|input| *input > 0)
                        .map(|input| (input, output_tokens.unwrap_or(0)));
                }
                Some(Event::RateLimits(_)) => {}
                Some(Event::ResponseModel(actual)) => {
                    model = Some(actual.as_str().to_owned());
                }
                Some(Event::TurnEnded(TurnEnd::Completed)) => break,
                Some(Event::TurnEnded(TurnEnd::Failed { class, .. })) => {
                    return Reply::none(reason(&class));
                }
                Some(Event::TurnEnded(TurnEnd::Interrupted)) | None => {
                    return Reply::none("The model’s program ended before it was done.");
                }
            }
        }
        let provider = self.launch.provider.as_ref();
        let tokens_min = input.tokens_min();
        let (limits, full_input) = match used {
            None => (
                vec!["The service didn’t say how much of the text the model read.".to_owned()],
                false,
            ),
            Some((input, _)) if input < tokens_min => {
                return Reply::none("The model read only a part of the text.");
            }
            Some((input, output))
                if provider.is_some_and(|it| input.saturating_add(output) >= it.context_tokens) =>
            {
                return Reply::none("There was more to read than the model has room for.");
            }
            Some(_) => (vec![], input.full_diff),
        };
        Reply {
            answer: Some(answer),
            limits,
            full_input,
            model,
        }
    }
}

fn stopped() -> Reply {
    Reply::none("It was stopped before it was done.")
}

/// Never the words of the service: they can repeat what was sent.
fn reason(class: &FailureClass) -> &'static str {
    match class {
        FailureClass::Auth => "The model’s service refused the key.",
        FailureClass::Quota { .. } | FailureClass::RateLimited | FailureClass::Billing => {
            "The account has no more room at the moment."
        }
        FailureClass::InputTooLarge => "There was more to read than the model has room for.",
        FailureClass::LimitReached => "The answer was longer than the model may write.",
        FailureClass::Provider | FailureClass::Overloaded | FailureClass::ModelUnavailable => {
            "The model’s service gave no answer."
        }
        // The program refuses to send some questions itself, and a broken connection has two ends.
        _ => "The model’s program or its service gave no answer.",
    }
}

pub(super) fn remove(folder: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
