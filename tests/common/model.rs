//! A chat model on this computer that does what it is told.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

/// What a turn asks the Host for, as [`Model`] gets it in a list of calls.
pub const SUBMIT: &str = "submit_result";

/// In the last message of the owner: the service has no more, for as many seconds as follow. It
/// says nothing of the time without them.
pub const LIMIT: &str = "[[limit]] ";

/// A chat model that calls what the last message of the owner lists after `[[calls]]`, and then
/// answers with everything that the tools said. Whoever asks without any tool gets what the test has
/// for it, and waits until there is something.
#[derive(Clone, Default)]
pub struct Model(Arc<Mutex<Vec<Value>>>, Arc<Mutex<VecDeque<Said>>>);

enum Said {
    /// With what the service says about how much it read.
    Words(String, Option<Value>),
    Status(u16),
}

pub fn text(content: &Value) -> String {
    match content.as_array() {
        Some(parts) => parts.iter().map(|part| text(&part["text"])).collect(),
        None => content.as_str().unwrap_or_default().to_owned(),
    }
}

impl Model {
    /// The base URL. It ends with the test.
    pub async fn serve(&self) -> String {
        self.serve_reporting(Some("test")).await
    }

    pub async fn serve_reporting(&self, served: Option<&'static str>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let model = self.clone();
        let answer = move |body: String| {
            let model = model.clone();
            async move { model.answer(&body, served).await }
        };
        let app = axum::Router::new().fallback(answer);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// For the next one who asks without a tool.
    pub fn say(&self, words: impl Into<String>) {
        let said = Said::Words(words.into(), None);
        self.1.lock().unwrap().push_back(said);
    }

    /// It says too that it read so many tokens, all of them from its cache.
    pub fn say_after(&self, tokens: usize, words: impl Into<String>) {
        self.say_with(tokens, tokens, words);
    }

    /// Some services leave the cached tokens out of the others.
    pub fn say_with(&self, tokens: usize, cached: usize, words: impl Into<String>) {
        let usage = json!({"prompt_tokens": tokens, "completion_tokens": 9,
            "total_tokens": tokens + 9, "prompt_tokens_details": {"cached_tokens": cached}});
        let said = Said::Words(words.into(), Some(usage));
        self.1.lock().unwrap().push_back(said);
    }

    /// It answers with this HTTP status instead.
    pub fn fail(&self, status: u16) {
        self.1.lock().unwrap().push_back(Said::Status(status));
    }

    async fn answer(&self, body: &str, served: Option<&str>) -> axum::http::Response<String> {
        let body: Value = serde_json::from_str(body).unwrap();
        if !has_tools(&body) {
            self.0.lock().unwrap().push(body);
            loop {
                let said = self.1.lock().unwrap().pop_front();
                match said {
                    Some(Said::Words(words, usage)) => {
                        let delta = json!({"role": "assistant", "content": words});
                        return stream(delta, "stop", usage, served);
                    }
                    Some(Said::Status(status)) => {
                        let answer = axum::http::Response::builder().status(status);
                        return answer.body("no".to_owned()).unwrap();
                    }
                    None => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        }
        let messages = body["messages"].as_array().unwrap();
        let last = messages.iter().rposition(|it| it["role"] == "user");
        let turn = &messages[last.unwrap()..];
        let asked = text(&turn[0]["content"]);
        let limit = asked.rsplit_once(LIMIT);
        if let Some(after) = limit.and_then(|(_, rest)| rest.lines().next()) {
            self.0.lock().unwrap().push(body);
            let refusal = json!({"type": "error",
                "error": {"type": "GoUsageLimitError", "message": "used up"},
                "metadata": {"workspace": "wrk_test", "limitName": "5 hour"}});
            let answer = axum::http::Response::builder().status(429);
            let answer = answer.header("content-type", "application/json");
            let answer = match after {
                "" => answer,
                seconds => answer.header("retry-after", seconds),
            };
            return answer.body(refusal.to_string()).unwrap();
        }
        let calls: Vec<(String, Value)> = asked
            .rsplit_once("[[calls]] ")
            .and_then(|(_, rest)| serde_json::from_str(rest.lines().next()?).ok())
            .unwrap_or_default();
        let said = turn.iter().filter(|it| it["role"] == "tool");
        let said: Vec<_> = said.map(|it| text(&it["content"])).collect();
        let submit = body["tools"].as_array().into_iter().flatten();
        let mut submit = submit.filter_map(|tool| tool["function"]["name"].as_str());
        let submit = submit.find(|name| name.ends_with(SUBMIT));
        let does_submit = calls.iter().any(|(name, _)| name == SUBMIT);
        let next = calls.get(said.len()).cloned().map(|(name, arguments)| {
            // Its full name also has that of its server.
            let full = submit.filter(|_| name == SUBMIT).map(str::to_owned);
            (full.unwrap_or(name), arguments)
        });
        let next = next.or_else(|| {
            let is_first = said.len() == calls.len() && !does_submit;
            submit
                .filter(|_| is_first)
                .map(|name| (name.to_owned(), json!({})))
        });
        let (delta, finish) = match next {
            Some((name, arguments)) => {
                let function = json!({"name": name, "arguments": arguments.to_string()});
                let id = format!("call-{}", messages.len());
                let call = json!({"index": 0, "id": id, "type": "function", "function": function});
                (
                    json!({"role": "assistant", "tool_calls": [call]}),
                    "tool_calls",
                )
            }
            None => {
                let content = json!(said[..calls.len().min(said.len())]).to_string();
                (json!({"role": "assistant", "content": content}), "stop")
            }
        };
        self.0.lock().unwrap().push(body);
        stream(delta, finish, None, served)
    }

    pub fn requests(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }

    /// Those without a tool.
    pub fn questions(&self) -> Vec<Value> {
        let mut all = self.requests();
        all.retain(|body| !has_tools(body));
        all
    }
}

fn has_tools(body: &Value) -> bool {
    body["tools"].as_array().is_some_and(|it| !it.is_empty())
}

fn stream(
    delta: Value,
    finish: &str,
    usage: Option<Value>,
    served: Option<&str>,
) -> axum::http::Response<String> {
    let chunk = |delta: Value, finish: Option<&str>| {
        let choice = json!({"index": 0, "delta": delta, "finish_reason": finish});
        let mut chunk = json!({"id": "chat", "object": "chat.completion.chunk", "created": 0,
            "choices": [choice]});
        if let Some(model) = served {
            chunk["model"] = json!(model);
        }
        format!("data: {chunk}\n\n")
    };
    let usage = usage.map(|usage| {
        let mut chunk = json!({"id": "chat", "object": "chat.completion.chunk", "created": 0,
            "choices": [], "usage": usage});
        if let Some(model) = served {
            chunk["model"] = json!(model);
        }
        format!("data: {chunk}\n\n")
    });
    let body = chunk(delta, None)
        + &chunk(json!({}), Some(finish))
        + &usage.unwrap_or_default()
        + "data: [DONE]\n\n";
    let answer = axum::http::Response::builder().header("content-type", "text/event-stream");
    answer.body(body).unwrap()
}
