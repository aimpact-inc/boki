//! A chat model on this computer that does what it is told.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// A chat model that calls what the last message of the owner lists after `[[calls]]`, and then
/// answers with everything that the tools said.
#[derive(Clone, Default)]
pub struct Model(Arc<Mutex<Vec<Value>>>);

pub fn text(content: &Value) -> String {
    match content.as_array() {
        Some(parts) => parts.iter().map(|part| text(&part["text"])).collect(),
        None => content.as_str().unwrap_or_default().to_owned(),
    }
}

impl Model {
    /// The base URL. It ends with the test.
    pub async fn serve(&self) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let model = self.clone();
        let answer = move |body: String| std::future::ready(model.answer(&body));
        let app = axum::Router::new().fallback(answer);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    fn answer(&self, body: &str) -> axum::http::Response<String> {
        let body: Value = serde_json::from_str(body).unwrap();
        let messages = body["messages"].as_array().unwrap();
        let last = messages.iter().rposition(|it| it["role"] == "user");
        let turn = &messages[last.unwrap()..];
        let asked = text(&turn[0]["content"]);
        let calls: Vec<(String, Value)> = asked
            .rsplit_once("[[calls]] ")
            .and_then(|(_, rest)| serde_json::from_str(rest.lines().next()?).ok())
            .unwrap_or_default();
        let said = turn.iter().filter(|it| it["role"] == "tool");
        let said: Vec<_> = said.map(|it| text(&it["content"])).collect();
        let submit = body["tools"].as_array().into_iter().flatten();
        let mut submit = submit.filter_map(|tool| tool["function"]["name"].as_str());
        let submit = submit.find(|name| name.ends_with("submit_result"));
        let next = calls.get(said.len()).cloned();
        let next = next.or_else(|| {
            let is_first = said.len() == calls.len();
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
        let chunk = |delta: Value, finish: Option<&str>| {
            let choice = json!({"index": 0, "delta": delta, "finish_reason": finish});
            let chunk = json!({"id": "chat", "object": "chat.completion.chunk", "created": 0,
                "model": "test", "choices": [choice]});
            format!("data: {chunk}\n\n")
        };
        let body = chunk(delta, None) + &chunk(json!({}), Some(finish)) + "data: [DONE]\n\n";
        let answer = axum::http::Response::builder().header("content-type", "text/event-stream");
        answer.body(body).unwrap()
    }

    pub fn requests(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}
