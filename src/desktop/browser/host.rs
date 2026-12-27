//! One private Chrome profile, one target and a loopback-only viewer per open pane.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
#[cfg(not(target_os = "linux"))]
use std::process::Stdio;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Chrome = WebSocketStream<MaybeTlsStream<TcpStream>>;
const HTML: &str = include_str!("viewer.html");
pub enum Action {
    Open(String),
    Reload,
    History(i32),
}
pub struct Viewer {
    pub origin: String,
    pub url: String,
    pub tx: mpsc::Sender<Action>,
    pub location: mpsc::UnboundedReceiver<String>,
}

fn chrome() -> Result<tokio::process::Command> {
    #[cfg(target_os = "macos")]
    let paths = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ];
    #[cfg(target_os = "windows")]
    let paths = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let paths = [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/snap/bin/chromium",
        "/opt/google/chrome/chrome",
        "/usr/bin/microsoft-edge-stable",
        "/usr/bin/chromium-browser",
    ];
    let path = paths
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .ok_or("Chrome, Chromium or Edge is required.")?;
    Ok(tokio::process::Command::new(path))
}

async fn request(ws: &mut Chrome, id: u64, method: &str, params: Value) -> Result<Value> {
    ws.send(Message::text(
        json!({"id":id,"method":method,"params":params}).to_string(),
    ))
    .await?;
    while let Some(msg) = ws.next().await {
        let msg = msg?;
        if !msg.is_text() {
            continue;
        }
        let v: Value = serde_json::from_str(msg.to_text()?)?;
        if v["id"] == id {
            if v.get("error").is_some() {
                return Err("Browser refused to open an isolated tab.".into());
            }
            return Ok(v["result"].clone());
        }
    }
    Err("Browser closed.".into())
}

use std::sync::Arc;
use tokio::sync::{OnceCell, oneshot};
struct Process {
    endpoint: String,
    _lifetime: oneshot::Sender<()>,
}
#[derive(Clone, Default)]
pub struct Browser(Arc<OnceCell<Process>>);
#[derive(Clone)]
pub struct Tab {
    browser: Browser,
    target: Arc<OnceCell<Target>>,
}
struct Target {
    id: String,
    _lifetime: oneshot::Sender<()>,
}
impl Browser {
    pub fn tab(&self) -> Tab {
        Tab {
            browser: self.clone(),
            target: Arc::default(),
        }
    }
}
async fn endpoint(dir: &std::path::Path) -> Result<String> {
    let file = dir.join("DevToolsActivePort");
    let content = loop {
        if let Ok(text) = std::fs::read_to_string(&file)
            && text.lines().count() >= 2
        {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    };
    let mut lines = content.lines();
    let port = lines.next().ok_or("No Chrome port")?.parse::<u16>()?;
    let path = lines
        .next()
        .filter(|s| s.starts_with("/devtools/browser/"))
        .ok_or("No browser target")?;
    Ok(format!("ws://127.0.0.1:{port}{path}"))
}
// The Linux Host is a subreaper. Chromium forks helpers that outlive the
// browser, so waiting on the immediate child alone leaves adopted zombies.
#[cfg(target_os = "linux")]
struct BrowserTree(byok_platform::process_tree::OwnedTree);

#[cfg(target_os = "linux")]
impl BrowserTree {
    fn start(cmd: &tokio::process::Command, dir: &std::path::Path) -> Result<Self> {
        use byok_platform::process_tree::{ProcessTrees, Root};
        let records = dir.join("processes");
        std::fs::create_dir(&records)?;
        let trees = ProcessTrees::open(&records)?;
        let cmd = cmd.as_std();
        let root = Root {
            program: cmd.get_program().into(),
            args: cmd.get_args().map(Into::into).collect(),
            env: [
                "PATH",
                "HOME",
                "LANG",
                "LC_ALL",
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "XDG_RUNTIME_DIR",
                "XDG_DATA_DIRS",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "DBUS_SESSION_BUS_ADDRESS",
                "FONTCONFIG_PATH",
                "TMPDIR",
            ]
            .into_iter()
            .filter_map(|k| std::env::var_os(k).map(|v| (k.into(), v)))
            .collect(),
            cwd: dir.to_owned(),
        };
        let (tree, mut output) = trees.spawn_without_input(root)?;
        tokio::task::spawn_blocking(move || {
            while !output.has_ended() && output.read(Duration::from_secs(1), |_, _| {}).is_ok() {}
        });
        Ok(Self(tree))
    }
    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        loop {
            if let Some(exit) = self.0.try_wait()? {
                return Ok(exit);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    async fn kill(mut self) -> Result<()> {
        tokio::task::spawn_blocking(move || self.0.end(Duration::from_secs(3))).await??;
        Ok(())
    }
}

async fn launch() -> Result<Process> {
    let dir = tempfile::tempdir()?;
    let mut command = chrome()?;
    command
        .args([
            "--headless",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-sync",
            "--disable-extensions",
            "--disable-component-update",
        ])
        .arg(format!("--user-data-dir={}", dir.path().display()))
        .arg("about:blank");
    #[cfg(target_os = "linux")]
    let mut child = BrowserTree::start(&command, dir.path())?;
    #[cfg(not(target_os = "linux"))]
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let endpoint = tokio::select! {
        status=child.wait()=>return Err(format!("Browser exited during startup ({})",status?).into()),
        result=timeout(Duration::from_secs(10),endpoint(dir.path()))=>result.map_err(|_|"Browser did not publish its private endpoint in 10 seconds")??,
    };
    let (mut ws, _) = connect_async(&endpoint).await?;
    request(
        &mut ws,
        1,
        "Browser.setDownloadBehavior",
        json!({"behavior":"deny"}),
    )
    .await?;
    let (keep, closed) = oneshot::channel();
    tokio::spawn(async move {
        tokio::select! {_=closed=>{},_=child.wait()=>{}}
        let _ = child.kill().await;
        drop(dir);
    });
    Ok(Process {
        endpoint,
        _lifetime: keep,
    })
}
impl Tab {
    async fn attach(&self) -> Result<(Chrome, String)> {
        let process = self.browser.0.get_or_try_init(launch).await?;
        let target = self
            .target
            .get_or_try_init(|| async {
                let (mut ws, _) = connect_async(&process.endpoint).await?;
                let target = request(
                    &mut ws,
                    2,
                    "Target.createTarget",
                    json!({"url":"about:blank"}),
                )
                .await?;
                let id = target["targetId"]
                    .as_str()
                    .ok_or("Missing target")?
                    .to_owned();
                let closing = id.clone();
                let (keep, closed) = oneshot::channel();
                tokio::spawn(async move {
                    let _ = closed.await;
                    let _ = timeout(
                        Duration::from_secs(2),
                        request(
                            &mut ws,
                            4,
                            "Target.closeTarget",
                            json!({"targetId":closing}),
                        ),
                    )
                    .await;
                });
                Result::Ok(Target {
                    id,
                    _lifetime: keep,
                })
            })
            .await?;
        let (mut ws, _) = connect_async(&process.endpoint).await?;
        let attached = request(
            &mut ws,
            3,
            "Target.attachToTarget",
            json!({"targetId":target.id,"flatten":true}),
        )
        .await?;
        Ok((
            ws,
            attached["sessionId"]
                .as_str()
                .ok_or("No browser session")?
                .to_owned(),
        ))
    }

    pub async fn open(self) -> Result<Viewer> {
        let (ws, session) = timeout(Duration::from_secs(15), self.attach())
            .await
            .map_err(|_| "Could not attach the private tab")??;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?.to_string();
        let origin = format!("http://{addr}");
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| "Cannot start a private viewer.")?;
        let token = crate::board::sha256_hex(&random);
        let url = format!("{origin}/view?{token}");
        let (tx, mut rx) = mpsc::channel(16);
        let (send, location) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let run = async {
                let socket =
                    timeout(Duration::from_secs(20), accept(&listener, &addr, &token)).await??;
                drop(listener);
                stream(ws, session, socket, &mut rx, &send).await
            };
            tokio::select! {_=send.closed()=>{},result=run=>if result.is_err(){log::warn!("Browser viewer disconnected")}}
            drop(self);
        });
        Ok(Viewer {
            origin,
            url,
            tx,
            location,
        })
    }
}
async fn accept(
    listener: &TcpListener,
    addr: &str,
    token: &str,
) -> Result<WebSocketStream<TcpStream>> {
    loop {
        let (mut s, _) = listener.accept().await?;
        // A TCP segment need not contain the whole request prefix. Leave the bytes for
        // tungstenite to validate the Upgrade and the complete request headers.
        let mut start = [0; 8];
        let prefix = async {
            loop {
                match s.peek(&mut start).await? {
                    0 => return std::io::Result::Ok(false),
                    8 => return Ok(true),
                    _ => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        };
        if !matches!(timeout(Duration::from_secs(2), prefix).await, Ok(Ok(true))) {
            continue;
        }
        if &start == b"GET /ws?" {
            let mut config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
            config.max_message_size = Some(128 * 1024);
            config.max_frame_size = Some(128 * 1024);
            let handshake = tokio_tungstenite::accept_hdr_async_with_config(
                s,
                |req: &http::Request<()>, resp| {
                    if req.headers().get("host").is_some_and(|h| h == addr)
                        && req
                            .headers()
                            .get("origin")
                            .is_some_and(|h| h == format!("http://{addr}").as_str())
                        && bool::from(
                            req.uri()
                                .to_string()
                                .as_bytes()
                                .ct_eq(format!("/ws?{token}").as_bytes()),
                        )
                    {
                        Ok(resp)
                    } else {
                        Err(http::Response::builder().status(403).body(None).unwrap())
                    }
                },
                Some(config),
            );
            if let Ok(Ok(socket)) = timeout(Duration::from_secs(2), handshake).await {
                return Ok(socket);
            }
        } else {
            let mut buf = Vec::new();
            let read = async {
                while buf.len() < 8192 && !buf.ends_with(b"\r\n\r\n") {
                    buf.push(s.read_u8().await?)
                }
                std::io::Result::Ok(())
            };
            if !matches!(timeout(Duration::from_secs(2), read).await, Ok(Ok(()))) {
                continue;
            }
            let Ok(headers) = std::str::from_utf8(&buf) else {
                continue;
            };
            let mut lines = headers.lines();
            if !bool::from(
                lines
                    .next()
                    .unwrap_or_default()
                    .as_bytes()
                    .ct_eq(format!("GET /view?{token} HTTP/1.1").as_bytes()),
            ) || !lines.any(|l| l.eq_ignore_ascii_case(&format!("Host: {addr}")))
            {
                continue;
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src data: ws://{addr}; frame-ancestors 'none'; base-uri 'none'\r\n\r\n{HTML}",
                HTML.len()
            );
            s.write_all(reply.as_bytes()).await?;
        }
    }
}

async fn stream(
    mut ws: Chrome,
    session: String,
    mut page: WebSocketStream<TcpStream>,
    rx: &mut mpsc::Receiver<Action>,
    location: &mpsc::UnboundedSender<String>,
) -> Result<()> {
    let mut seq = 4u64;
    let mut history = None;
    let mut frame = None;
    // A final repaint (for example mouse-up) may arrive before the viewer has painted
    // the previous frame. Retain the newest such frame until the viewer acknowledges.
    let mut queued: Option<(i64, Message)> = None;
    let mut casting = false;
    macro_rules! cmd {
        ($method:expr,$params:expr)=>{{
            seq+=1;
            let m=json!({"id":seq,"sessionId":session,"method":$method,"params":$params});
            ws.send(Message::text(m.to_string())).await?;
        }}
    }
    cmd!("Page.enable", json!({}));
    cmd!("Page.bringToFront", json!({}));
    cmd!("Page.getFrameTree", json!({}));
    let initial = seq;
    loop {
        tokio::select! {
            action=rx.recv()=>match action {
                Some(Action::Open(url))=>cmd!("Page.navigate",json!({"url":url})),
                Some(Action::Reload)=>cmd!("Page.reload",json!({})),
                Some(Action::History(delta))=>{
                    cmd!("Page.getNavigationHistory",json!({}));
                    history=Some((seq,delta));
                }
                None=>return Ok(())
            },
            message=ws.next()=>{
                let Some(message)=message else{break};
                let message=message?;
                if !message.is_text(){continue}
                let v:Value=serde_json::from_str(message.to_text()?)?;
                if v["sessionId"]!=session{continue}
                if v["id"]==initial && let Some(url)=v["result"]["frameTree"]["frame"]["url"].as_str(){
                    location.send(url.to_owned())?;
                }
                let p=&v["params"];
                if let Some((id,delta))=history && v["id"]==id{
                    history=None;
                    let h=&v["result"];
                    if let Some(pos)=h["currentIndex"].as_i64().and_then(|i|usize::try_from(i+i64::from(delta)).ok())
                        && let Some(entry)=h["entries"][pos]["id"].as_i64(){
                        cmd!("Page.navigateToHistoryEntry",json!({"entryId":entry}));
                    }
                }
                match v["method"].as_str(){
                    Some("Page.frameNavigated") if p["frame"]["parentId"].is_null()=>{
                        if let Some(url)=p["frame"]["url"].as_str(){location.send(url.to_owned())?;}
                    }
                    Some("Page.screencastFrame")=>{
                        let id=p["sessionId"].as_i64().ok_or("Frame has no session ID")?;
                        let message=Message::text(json!({"type":"frame","data":p["data"],"metadata":p["metadata"]}).to_string());
                        if frame.is_some(){
                            if let Some((old,_))=queued.replace((id,message)){
                                cmd!("Page.screencastFrameAck",json!({"sessionId":old}));
                            }
                        }else{
                            frame=Some(id);
                            page.send(message).await?;
                        }
                    }
                    _=>{}
                }
            },
            message=page.next()=>{
                let Some(message)=message else{break};
                let message=message?;
                if message.is_close(){break}
                if !message.is_text(){continue}
                let mut v:Value=serde_json::from_str(message.to_text()?)?;
                match v["type"].as_str(){
                    Some("watch")=>{
                        let w=v["width"].as_u64().unwrap_or(1).clamp(1,2560);
                        let h=v["height"].as_u64().unwrap_or(1).clamp(1,1600);
                        cmd!("Emulation.setDeviceMetricsOverride",json!({"width":w,"height":h,"deviceScaleFactor":1,"mobile":false}));
                        if !casting{
                            cmd!("Page.startScreencast",json!({"format":"jpeg","quality":82}));
                            casting=true;
                        }
                    }
                    Some("ack")=>if let Some(id)=frame.take(){
                        cmd!("Page.screencastFrameAck",json!({"sessionId":id}));
                        if let Some((next,message))=queued.take(){
                            frame=Some(next);
                            page.send(message).await?;
                        }
                    },
                    Some("insert")=>cmd!("Input.insertText",json!({"text":v["text"]})),
                    Some("key"|"mouse")=>{
                        let method=if v["type"]=="key"{"Input.dispatchKeyEvent"}else{"Input.dispatchMouseEvent"};
                        v["type"]=v["eventType"].take();
                        if let Some(obj)=v.as_object_mut(){obj.remove("eventType");}
                        cmd!(method,v);
                    }
                    Some("copy"|"drop")=>page.send(Message::text(json!({"type":"error","message":"File and clipboard export are unavailable in this private tab."}).to_string())).await?,
                    _=>{}
                }
            }
        }
    }
    Ok(())
}

// The report renderer uses a separate private target. No user profile,
// network navigation, external subresources or persistent preview URL.
pub(crate) async fn print_report(html: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let tab = Browser::default().tab();
    timeout(Duration::from_secs(30), async {
        let (mut socket, session) = tab.attach().await?;
        async fn command(
            socket: &mut Chrome,
            session: &str,
            id: u64,
            method: &str,
            params: Value,
        ) -> Result<Value> {
            socket
                .send(Message::text(
                    json!({"id":id,"sessionId":session,"method":method,"params":params})
                        .to_string(),
                ))
                .await?;
            while let Some(frame) = socket.next().await {
                let frame = frame?;
                if !frame.is_text() {
                    continue;
                }
                let message: Value = serde_json::from_str(frame.to_text()?)?;
                if message["id"] == id {
                    return message
                        .get("result")
                        .cloned()
                        .ok_or_else(|| "Report rendering failed".into());
                }
            }
            Err("Report renderer closed".into())
        }
        command(
            &mut socket,
            &session,
            30,
            "Emulation.setScriptExecutionDisabled",
            json!({"value":true}),
        )
        .await?;
        let tree = command(&mut socket, &session, 31, "Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or("Missing report frame")?;
        command(
            &mut socket,
            &session,
            32,
            "Page.setDocumentContent",
            json!({"frameId":frame,"html":html}),
        )
        .await?;
        let pdf = command(
            &mut socket,
            &session,
            33,
            "Page.printToPDF",
            json!({"preferCSSPageSize":true,"printBackground":true}),
        )
        .await?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(pdf["data"].as_str().ok_or("No PDF returned")?)?;
        if !data.starts_with(b"%PDF-") {
            return Err("Invalid report PDF".into());
        }
        Result::Ok(data)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    #[tokio::test]
    #[ignore = "Requires a local Chrome, Chromium or Edge installation"]
    async fn private_tab_renders_and_closes() -> Result<()> {
        let browser = Browser::default();
        let first = browser.tab();
        let second = browser.tab();
        let (mut first_ws, first_session) = first.attach().await?;
        let marker = json!({"id":20,"sessionId":first_session,"method":"Page.navigate","params":{"url":"about:blank#one"}});
        first_ws.send(Message::text(marker.to_string())).await?;
        while let Some(m) = first_ws.next().await {
            let reply: Value = serde_json::from_str(m?.to_text()?)?;
            if reply["id"] == 20 {
                assert!(reply["error"].is_null());
                break;
            }
        }
        drop(first_ws);
        let _ = second.attach().await?;
        let (mut resumed, session) = first.attach().await?;
        let history =
            json!({"id":21,"sessionId":session,"method":"Page.getNavigationHistory","params":{}});
        resumed.send(Message::text(history.to_string())).await?;
        let response = resumed.next().await.ok_or("No history")??;
        let v: Value = serde_json::from_str(response.to_text()?)?;
        let h = &v["result"];
        assert_eq!(
            h["entries"][h["currentIndex"].as_u64().unwrap() as usize]["url"],
            "about:blank#one"
        );
        drop(resumed);
        assert_ne!(
            first.target.get().unwrap().id,
            second.target.get().unwrap().id
        );
        let page = first.clone().open().await?;
        let mut url = url::Url::parse(&page.url)?;
        let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).await?;
        stream
            .write_all(
                format!(
                    "GET {} HTTP/1.1\r\nHost: {}\r\n\r\n",
                    &url[url::Position::BeforePath..],
                    &url[url::Position::BeforeHost..url::Position::AfterPort]
                )
                .as_bytes(),
            )
            .await?;
        let mut html = String::new();
        stream.read_to_string(&mut html).await?;
        assert!(html.ends_with(HTML));
        url.set_scheme("ws").unwrap();
        url.set_path("/ws");
        let mut request = url.as_str().into_client_request()?;
        request.headers_mut().insert("Origin", page.origin.parse()?);
        let (mut ws, _) = connect_async(request).await?;
        ws.send(Message::text(
            json!({"type":"watch","width":640,"height":480}).to_string(),
        ))
        .await?;
        let frame = timeout(Duration::from_secs(8), ws.next())
            .await
            .map_err(|_| "No browser frame within 8 seconds")?
            .ok_or("Viewer closed")??;
        let data: Value = serde_json::from_str(frame.to_text()?)?;
        assert_eq!(data["type"], "frame");
        assert!(data["data"].as_str().unwrap().len() > 64);
        let tx = page.tx.clone();
        drop(page);
        timeout(Duration::from_secs(5), tx.closed())
            .await
            .map_err(|_| "Viewer did not release the tab")?;
        let draft = crate::board::reports::Draft {
            title: "季度回顾".into(),
            markdown: "First **revision**".into(),
            ..Default::default()
        };
        let pdf = print_report(&draft.html()).await?;
        assert!(pdf.starts_with(b"%PDF-") && pdf.windows(5).any(|w| w == b"%%EOF"));
        Ok(())
    }
}
