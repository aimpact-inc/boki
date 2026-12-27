//! Only a user-confirmed save may invoke these tools. Bot MCP calls still go through the gateway.
use super::{NOTION, NOTION_URL, Problem, Result, documents::Preview, required};
use byok_device::gateway::{RemoteMcpStore, Tools};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

async fn call(server: &dyn Tools, name: &str, arguments: Value) -> Result<Value> {
    let listed: Vec<Value> =
        serde_json::from_str(&server.listed().tools).map_err(|_| Problem::Invalid)?;
    if !listed.iter().any(|d| d["name"] == name) {
        return Err(Problem::Missing);
    }
    let response = server
        .call(name, &arguments.to_string())
        .await
        .map_err(|_| Problem::Save)?;
    serde_json::from_str(&response).map_err(|_| Problem::Invalid)
}

async fn html(server: &dyn Tools, doc: &Preview) -> Result<String> {
    let ticket = call(
        server,
        "notion-create-file-upload",
        json!({"filename":"report.html","content_type":"text/html"}),
    )
    .await?;
    let url = Url::parse(&required(&ticket, "upload_url")?).map_err(|_| Problem::Invalid)?;
    if !matches!(
        url.origin().ascii_serialization().as_str(),
        "https://mcp.notion.com" | "https://api.notion.com"
    ) || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Problem::Invalid);
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| Problem::Save)?;
    let mut req = client.post(url);
    for (name, value) in ticket["upload_headers"]
        .as_object()
        .ok_or(Problem::Invalid)?
    {
        if !matches!(
            name.to_ascii_lowercase().as_str(),
            "authorization" | "notion-version"
        ) {
            return Err(Problem::Invalid);
        }
        req = req.header(name, value.as_str().ok_or(Problem::Invalid)?);
    }
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| Problem::Storage)?;
    let boundary = uuid::Builder::from_random_bytes(nonce).into_uuid();
    let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"report.html\"\r\nContent-Type: text/html\r\n\r\n").into_bytes();
    body.extend(&doc.bytes);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = req
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|_| Problem::Save)?;
    if !response.status().is_success() {
        return Err(Problem::Save);
    }
    let v: Value = response.json().await.map_err(|_| Problem::Invalid)?;
    if v["status"] != "uploaded" {
        return Err(Problem::Save);
    }
    required(&v, "suggested_markdown")
}

async fn write(server: &dyn Tools, title: &str, doc: &Preview) -> Result<String> {
    let content = match doc.ext.as_str() {
        "md" => std::str::from_utf8(&doc.bytes)
            .map_err(|_| Problem::Invalid)?
            .to_owned(),
        "html" => html(server, doc).await?,
        _ => return Err(Problem::Attachment),
    };
    if let Some(page) = doc.remote() {
        let r=call(server,"notion-update-page",json!({"page_id":page,"command":"replace_content","new_str":content,"allow_async":false})).await?;
        if !r.is_object()
            || r.get("async_task").is_some()
            || r["type"] == "async_task"
            || r.get("error").is_some()
        {
            return Err(Problem::Save);
        }
        return Ok(page.to_owned());
    }
    let result = call(
        server,
        "notion-create-pages",
        json!({"allow_async":false,"pages":[{"properties":{"title":title},"content":content}]}),
    )
    .await?;
    let pages = result["pages"]
        .as_array()
        .filter(|r| r.len() == 1)
        .ok_or(Problem::Invalid)?;
    required(&pages[0], "id")
}
pub(super) async fn upload(store: &RemoteMcpStore, title: &str, doc: &Preview) -> Result<String> {
    let server = store
        .connect(NOTION, Default::default())
        .await
        .map_err(|_| Problem::Auth)?;
    let result = if server.url() == NOTION_URL {
        write(&*server, title, doc).await
    } else {
        Err(Problem::Changed)
    };
    server.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::{
        Action, Provider, State,
        documents::{self, Source},
    };
    use byok_device::gateway::{Definition, Listed};
    struct Local(std::sync::Mutex<Vec<(String, Value)>>);
    #[async_trait::async_trait]
    impl Tools for Local {
        fn listed(&self) -> Listed {
            Listed::new(
                "notion",
                [
                    "notion-create-pages",
                    "notion-update-page",
                    "notion-create-file-upload",
                ]
                .into_iter()
                .map(|name| Definition {
                    name: name.into(),
                    description: "Fixture".into(),
                    input_schema: serde_json::value::RawValue::from_string("{}".into()).unwrap(),
                    only_reads: false,
                    is_harmless: false,
                })
                .collect(),
            )
        }
        async fn call(&self, name: &str, raw: &str) -> std::result::Result<String, String> {
            self.0
                .lock()
                .unwrap()
                .push((name.to_owned(), serde_json::from_str(raw).unwrap()));
            Ok(match name {
                "notion-create-pages" => {
                    json!({"pages":[{"id":"page1","url":"https://example.invalid/page"}]})
                }
                "notion-update-page" => json!({"id":"page1"}),
                "notion-create-file-upload" => {
                    json!({"upload_url":"https://example.invalid/","upload_headers":{}})
                }
                _ => panic!(),
            }
            .to_string())
        }
    }
    #[tokio::test]
    async fn linked_lead_updates_only_the_confirmed_page() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let server = Local(Default::default());
        let state = State::Connected {
            account: "Notion".into(),
            profile: "workspace".into(),
        };
        let p = Provider::Notion;
        let source = |author: &str, n| Source {
            identity: documents::report_id("quarter", author),
            text: format!("Result {n}"),
            revision: Some(n),
            attachment: None,
        };
        let next = |who: &str, n| documents::next_update(&root, p, &state, source(who, n));
        assert!(next("lead", 1).unwrap().is_none());
        let mut first = documents::inspect(&root, p, &state, source("lead", 1)).unwrap();
        let commit = async |doc: &Preview| {
            documents::save(&root, p, &state, "Report", doc, async || {
                write(&server, "Report", doc).await
            })
            .await
        };
        first.follow = true;
        commit(&first).await.unwrap();
        assert!(next("lead", 1).unwrap().is_none());
        assert!(next("reassigned", 2).unwrap().is_none());
        let Some(Action::Save { preview, .. }) = next("lead", 3).unwrap() else {
            panic!("missing sync")
        };
        commit(&preview).await.unwrap();
        assert!(matches!(next("lead", 2), Err(Problem::Older)));
        let mut stop = documents::inspect(&root, p, &state, source("lead", 3)).unwrap();
        stop.follow = false;
        commit(&stop).await.unwrap();
        assert!(next("lead", 4).unwrap().is_none());
        let calls = server.0.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "notion-create-pages");
        assert_eq!(
            calls[1],
            (
                "notion-update-page".into(),
                json!({"page_id":"page1","command":"replace_content","new_str":"Result 3","allow_async":false})
            )
        );
        let file = root.join("report.html");
        std::fs::write(&file, "<h1>Report</h1>").unwrap();
        let doc = documents::inspect(
            &root,
            p,
            &state,
            Source {
                attachment: Some(file),
                ..source("lead", 4)
            },
        )
        .unwrap();
        assert_eq!(write(&server, "Report", &doc).await, Err(Problem::Invalid));
        assert!(doc.revision.is_none());
        assert_eq!(commit(&doc).await, Err(Problem::Invalid));
        assert!(matches!(
            documents::inspect(
                &root,
                p,
                &state,
                Source {
                    attachment: Some(root.join("report.html")),
                    ..source("lead", 4)
                }
            ),
            Err(Problem::Unconfirmed)
        ));
    }
}
