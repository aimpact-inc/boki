use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request},
    response::{IntoResponse, Response},
};
use http::{StatusCode, request::Parts};
use serde_json::Value;
use tokio::sync::mpsc;

pub(super) struct Server {
    pub base: url::Url,
    requests: mpsc::UnboundedReceiver<(Parts, Bytes)>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl Server {
    pub async fn start(responses: impl FnOnce(&str) -> Vec<(u16, Value)>) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let (tx, requests) = mpsc::unbounded_channel();
        let queue = std::sync::Arc::new(std::sync::Mutex::new(responses(&base).into_iter()));
        let app = Router::new()
            .fallback(move |request: Request| {
                let queue = queue.clone();
                let tx = tx.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    tx.send((
                        parts,
                        axum::body::to_bytes(body, 20 * 1024 * 1024).await.unwrap(),
                    ))
                    .unwrap();
                    let (code, body) = queue
                        .lock()
                        .unwrap()
                        .next()
                        .expect("unexpected remote call");
                    let mut r: Response =
                        (StatusCode::from_u16(code).unwrap(), body.to_string()).into_response();
                    if let Some(location) = body["location"].as_str() {
                        r.headers_mut()
                            .insert("location", location.parse().unwrap());
                    }
                    r
                }
            })
            .layer(DefaultBodyLimit::disable());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base: base.parse().unwrap(),
            requests,
            task,
        }
    }
    pub fn expect(&mut self, method: &str, path: &str) -> (Parts, Bytes) {
        let (r, b) = self.requests.try_recv().unwrap();
        assert_eq!(r.method, method);
        assert_eq!(r.uri.path(), path);
        (r, b)
    }
    pub fn done(&self) {
        assert!(self.requests.is_empty())
    }
}
