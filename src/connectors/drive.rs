use super::{Problem, Provider, Result, documents::Preview, required};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use url::Url;

struct Drive<'a> {
    client: &'a Client,
    token: &'a str,
    origin: Url,
    file: &'a Preview,
    name: String,
}

pub(super) async fn upload(
    client: &Client,
    token: &str,
    p: Provider,
    file: &Preview,
    title: &str,
) -> Result<String> {
    let origin = match p {
        Provider::Google => "https://www.googleapis.com",
        Provider::OneDrive => "https://graph.microsoft.com",
        _ => return Err(Problem::Invalid),
    };
    let drive = Drive {
        client,
        token,
        origin: Url::parse(origin).map_err(|_| Problem::Invalid)?,
        file,
        name: format!("{title}.{}", file.ext),
    };
    drive.write(p).await
}

async fn send(req: RequestBuilder) -> Result<Response> {
    req.send().await.map_err(|_| Problem::Save)
}
async fn body(r: Response) -> Result<serde_json::Value> {
    if !r.status().is_success() {
        return Err(Problem::Save);
    }
    r.json().await.map_err(|_| Problem::Save)
}
impl Drive<'_> {
    async fn write(&self, p: Provider) -> Result<String> {
        let mut prior = self.file.remote();
        loop {
            let response = if p == Provider::Google {
                self.google(prior).await?
            } else {
                self.microsoft(prior).await?
            };
            if prior.is_some() && response.is_none() {
                prior = None;
                continue;
            }
            let id = required(&body(response.ok_or(Problem::Save)?).await?, "id")?;
            if prior.is_some_and(|v| v != id) {
                return Err(Problem::Save);
            }
            return Ok(id);
        }
    }
    async fn google(&self, prior: Option<&str>) -> Result<Option<Response>> {
        let mut url = self
            .origin
            .join("/upload/drive/v3/files")
            .map_err(|_| Problem::Invalid)?;
        if let Some(id) = prior {
            url.path_segments_mut()
                .map_err(|_| Problem::Invalid)?
                .push(id);
        }
        url.set_query(Some("uploadType=resumable&fields=id,webViewLink"));
        let request = if prior.is_some() {
            self.client.patch(url)
        } else {
            self.client.post(url)
        };
        let start = send(
            request
                .bearer_auth(self.token)
                .header("X-Upload-Content-Type", self.file.mime())
                .header("X-Upload-Content-Length", self.file.bytes.len())
                .json(&serde_json::json!({"name":self.name})),
        )
        .await?;
        if start.status() == StatusCode::NOT_FOUND && prior.is_some() {
            return Ok(None);
        }
        if !start.status().is_success() {
            return Err(Problem::Save);
        }
        let session = start
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| self.origin.join(s).ok())
            .ok_or(Problem::Invalid)?;
        if session.origin() != self.origin.origin()
            || !session.username().is_empty()
            || session.password().is_some()
        {
            return Err(Problem::Invalid);
        }
        let r = send(
            self.client
                .put(session)
                .bearer_auth(self.token)
                .header("Content-Type", self.file.mime())
                .body(self.file.bytes.clone()),
        )
        .await?;
        Ok(Some(r))
    }
    async fn microsoft(&self, prior: Option<&str>) -> Result<Option<Response>> {
        let mut url = self
            .origin
            .join("/v1.0/me/drive")
            .map_err(|_| Problem::Invalid)?;
        let len = self.file.bytes.len();
        let simple = len <= 4 * 1024 * 1024;
        {
            let mut parts = url.path_segments_mut().map_err(|_| Problem::Invalid)?;
            if let Some(id) = prior {
                parts.push("items").push(id);
            } else {
                parts
                    .push("special")
                    .push("approot:")
                    .push(&format!("{}:", self.name));
            }
            parts.push(if simple {
                "content"
            } else {
                "createUploadSession"
            });
        }
        let request = if simple {
            if prior.is_none() {
                url.query_pairs_mut()
                    .append_pair("@microsoft.graph.conflictBehavior", "rename");
            }
            self.client
                .put(url)
                .header("Content-Type", self.file.mime())
                .body(self.file.bytes.clone())
        } else {
            let behavior = if prior.is_none() { "rename" } else { "replace" };
            self.client
                .post(url)
                .json(&serde_json::json!({"item":{"@microsoft.graph.conflictBehavior":behavior}}))
        };
        let start = send(request.bearer_auth(self.token)).await?;
        if start.status() == StatusCode::NOT_FOUND && prior.is_some() {
            return Ok(None);
        }
        if simple {
            return Ok(Some(start));
        }
        let session = Url::parse(&required(&body(start).await?, "uploadUrl")?)
            .map_err(|_| Problem::Invalid)?;
        if (session.scheme() != "https" && session.origin() != self.origin.origin())
            || !session.username().is_empty()
            || session.password().is_some()
        {
            return Err(Problem::Invalid);
        }
        // The upload URL carries its own authorization. Never forward the Graph token.
        const CHUNK: usize = 32 * 320 * 1024;
        for start in (0..len).step_by(CHUNK) {
            let end = (start + CHUNK).min(len);
            let r = send(
                self.client
                    .put(session.clone())
                    .header("Content-Range", format!("bytes {start}-{}/{len}", end - 1))
                    .body(self.file.bytes.slice(start..end)),
            )
            .await?;
            if end == len && matches!(r.status(), StatusCode::OK | StatusCode::CREATED) {
                return Ok(Some(r));
            }
            if r.status() != StatusCode::ACCEPTED {
                return Err(Problem::Save);
            }
        }
        Err(Problem::Save)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::{
        State,
        documents::{Source, inspect, save},
        fixture::Server,
    };
    use serde_json::json;
    #[tokio::test]
    async fn drive_updates_the_recorded_item_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let account = State::Connected {
            account: "local".into(),
            profile: "fixture".into(),
        };
        let file = root.join("Report.pdf");
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for p in [Provider::OneDrive, Provider::Google] {
            let mut server = Server::start(|base| {
                if p == Provider::OneDrive {
                    vec![
                        (201, json!({"id":"original"})),
                        (200, json!({"uploadUrl":format!("{base}chunks")})),
                        (202, json!({})),
                        (200, json!({"id":"original"})),
                        (403, json!({})),
                    ]
                } else {
                    vec![
                        (200, json!({"location":"/new"})),
                        (200, json!({"id":"original"})),
                        (200, json!({"location":"/patch"})),
                        (200, json!({"id":"original"})),
                        (403, json!({})),
                    ]
                }
            })
            .await;
            for version in 0..3 {
                let mut bytes = b"%PDF-local".to_vec();
                if version == 1 {
                    bytes.resize(11 * 1024 * 1024, 42);
                }
                std::fs::write(&file, &bytes).unwrap();
                let doc = inspect(
                    &root,
                    p,
                    &account,
                    Source {
                        revision: None,
                        identity: "report".into(),
                        text: String::new(),
                        attachment: Some(file.clone()),
                    },
                )
                .unwrap();
                let drive = Drive {
                    client: &http,
                    token: "fixture",
                    origin: server.base.clone(),
                    file: &doc,
                    name: "Report.pdf".into(),
                };
                let written = save(&root, p, &account, "Report", &doc, async || {
                    drive.write(p).await
                })
                .await;
                assert_eq!(written.is_ok(), version != 2);
            }
            if p == Provider::OneDrive {
                let (request, _) =
                    server.expect("PUT", "/v1.0/me/drive/special/approot:/Report.pdf:/content");
                assert!(request.uri.query().unwrap().contains("rename"));
                server.expect("POST", "/v1.0/me/drive/items/original/createUploadSession");
                for expected in [
                    "bytes 0-10485759/11534336",
                    "bytes 10485760-11534335/11534336",
                ] {
                    let (request, _) = server.expect("PUT", "/chunks");
                    assert_eq!(request.headers["content-range"], expected);
                    assert!(!request.headers.contains_key("authorization"));
                }
                server.expect("PUT", "/v1.0/me/drive/items/original/content");
            } else {
                server.expect("POST", "/upload/drive/v3/files");
                server.expect("PUT", "/new");
                server.expect("PATCH", "/upload/drive/v3/files/original");
                assert_eq!(server.expect("PUT", "/patch").1.len(), 11 * 1024 * 1024);
                server.expect("PATCH", "/upload/drive/v3/files/original");
            }
            server.done();
        }
    }
}
