//! Personal iLink account. The desktop actor owns the only login/poll loop. Neither
//! credentials nor incoming messages enter the board, the remote client or its history.
use crate::bridge::SharedSecrets;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use byok_device::identity::Secrets;
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

const SLOT: &str = "boki.wechat.ilink.v1";
const SERVER: &str = "https://ilinkai.weixin.qq.com/ilink/bot";
#[derive(Clone, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Off,
    Locked,
    Removing,
    Starting,
    Challenge(String),
    Scanned,
    WaitingHello,
    Connected,
    Expired,
    Sending,
    Sent,
    Problem(&'static str),
}
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wechat({:?})", std::mem::discriminant(self))
    }
}
pub enum Command {
    Connect,
    Retry,
    #[cfg(target_os = "macos")]
    Authorize,
    Cancel,
    Disconnect,
    Send(String),
}
#[derive(Serialize, Deserialize)]
struct Session {
    bot_token: String,
    ilink_bot_id: String,
    ilink_user_id: String,
    cursor: String,
    context: Option<String>,
}
impl Session {
    fn state(&self) -> State {
        if self.context.is_some() {
            State::Connected
        } else {
            State::WaitingHello
        }
    }
    fn save(&self, keys: &SharedSecrets) -> Result<(), State> {
        let bytes = Zeroizing::new(serde_json::to_vec(self).map_err(|_| STORE_ERROR)?);
        keys.write(SLOT, &bytes).map_err(|_| STORE_ERROR)
    }
}
const STORE_ERROR: State = State::Problem("Check system key store access and try again.");
const NETWORK: State = State::Problem("WeChat is unavailable. Check your connection and retry.");
const INVALID: State = State::Problem("WeChat returned an invalid response.");
struct Ilink {
    client: Client,
    base: String,
}
impl Ilink {
    fn new() -> Result<Self, State> {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(40))
            .build()
            .map(|client| Self {
                client,
                base: SERVER.into(),
            })
            .map_err(|_| NETWORK)
    }
    fn post(&self, method: &str, s: &Session, body: Value) -> Result<RequestBuilder, State> {
        let mut bytes = [0; 4];
        getrandom::fill(&mut bytes).map_err(|_| INVALID)?;
        Ok(self
            .client
            .post(format!("{}/{method}", self.base))
            .header("AuthorizationType", "ilink_bot_token")
            .bearer_auth(&s.bot_token)
            .header(
                "X-WECHAT-UIN",
                STANDARD.encode(u32::from_be_bytes(bytes).to_string()),
            )
            .json(&body))
    }
    async fn response(req: RequestBuilder, empty_ok: bool) -> Result<Value, State> {
        let response = req.send().await.map_err(|_| NETWORK)?;
        if matches!(response.status().as_u16(), 401 | 403) {
            return Err(State::Expired);
        }
        if !response.status().is_success() {
            return Err(NETWORK);
        }
        let bytes = response.bytes().await.map_err(|_| NETWORK)?;
        if empty_ok && bytes.is_empty() {
            return Ok(json!({}));
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        if !v.is_object() {
            return Err(INVALID);
        }
        for field in ["errcode", "ret"] {
            if let Some(code) = v.get(field) {
                match code.as_i64() {
                    Some(0) => {}
                    Some(-14) => return Err(State::Expired),
                    _ => return Err(INVALID),
                }
            }
        }
        Ok(v)
    }
    async fn login(&self, view: &watch::Sender<State>) -> Result<Session, State> {
        for _ in 0..2 {
            view.send_replace(State::Starting);
            let v = Self::response(
                self.client
                    .get(format!("{}/get_bot_qrcode", self.base))
                    .query(&[("bot_type", "3")]),
                false,
            )
            .await?;
            let code = required(&v, "qrcode")?;
            let qr = required(&v, "qrcode_img_content")?;
            if qr.len() > 666 {
                return Err(INVALID);
            }
            view.send_replace(State::Challenge(qr));
            loop {
                let result = Self::response(
                    self.client
                        .get(format!("{}/get_qrcode_status", self.base))
                        .query(&[("qrcode", &code)])
                        .header("iLink-App-ClientVersion", "1"),
                    false,
                )
                .await?;
                match result["status"].as_str() {
                    Some("wait") => {}
                    Some("scaned") => {
                        view.send_replace(State::Scanned);
                    }
                    Some("expired") => break,
                    Some("confirmed") => {
                        return Ok(Session {
                            bot_token: required(&result, "bot_token")?,
                            ilink_bot_id: required(&result, "ilink_bot_id")?,
                            ilink_user_id: required(&result, "ilink_user_id")?,
                            cursor: String::new(),
                            context: None,
                        });
                    }
                    _ => return Err(INVALID),
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        Err(State::Expired)
    }
    async fn poll(&self, s: &Session) -> Result<Value, State> {
        Self::response(
            self.post(
                "getupdates",
                s,
                json!({"get_updates_buf":s.cursor,"base_info":{"channel_version":"1.0.3"}}),
            )?,
            false,
        )
        .await
    }
    async fn send(&self, s: &Session, text: &str) -> Result<(), State> {
        let context = s.context.as_ref().ok_or(State::WaitingHello)?;
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| INVALID)?;
        let id = uuid::Builder::from_random_bytes(bytes).into_uuid();
        Self::response(self.post("sendmessage",s,json!({"msg":{"from_user_id":"","to_user_id":s.ilink_user_id,
          "client_id":format!("boki-{id}"),"message_type":2,"message_state":2,"context_token":context,
          "item_list":[{"type":1,"text_item":{"text":text}}]},"base_info":{"channel_version":"1.0.3"}}))?,true).await?;
        Ok(())
    }
}
fn required(v: &Value, key: &str) -> Result<String, State> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(INVALID)
}
use byok_platform::directory::Directory;
use std::path::{Path, PathBuf};
const REMOVAL: &str = "wechat.disconnect";
fn remove(keys: &SharedSecrets, root: &Path) -> Result<(), State> {
    let directory = Directory::open(root).map_err(|_| STORE_ERROR)?;
    let marker = Path::new(REMOVAL);
    match directory.open_file(marker) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            directory
                .replace_file(marker, b"disconnect", None)
                .map_err(|_| STORE_ERROR)?;
        }
        Err(_) => return Err(STORE_ERROR),
    }
    keys.delete(SLOT).map_err(|_| State::Removing)?;
    directory.remove_file(marker).map_err(|_| State::Removing)
}
fn reopen(keys: &SharedSecrets, root: &Path) -> Result<Option<Session>, State> {
    if root.join(REMOVAL).try_exists().map_err(|_| STORE_ERROR)? {
        remove(keys, root)?;
        return Ok(None);
    }
    restore(keys)
}
fn restore(keys: &SharedSecrets) -> Result<Option<Session>, State> {
    let Some(bytes) = keys.read(SLOT).map_err(|e| match e {
        byok_platform::key_store::KeyStoreError::NeedsUser => State::Locked,
        _ => STORE_ERROR,
    })?
    else {
        return Ok(None);
    };
    let s: Session = serde_json::from_slice(&Zeroizing::new(bytes)).map_err(|_| STORE_ERROR)?;
    if s.bot_token.is_empty() || s.ilink_user_id.is_empty() || s.ilink_bot_id.is_empty() {
        return Err(STORE_ERROR);
    }
    Ok(Some(s))
}
pub(crate) struct Service {
    pub tx: mpsc::Sender<Command>,
    pub state: watch::Receiver<State>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Service {
    /// Ends the work and lets go of all it holds.
    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
    pub fn start(keys: SharedSecrets, root: PathBuf) -> Self {
        Self::run(keys, root, Ilink::new())
    }
    fn run(keys: SharedSecrets, root: PathBuf, client: Result<Ilink, State>) -> Self {
        let (tx, mut rx) = mpsc::channel(4);
        let (view, state) = watch::channel(State::Off);
        let task = tokio::spawn(async move {
            let client = match client {
                Ok(c) => c,
                Err(e) => {
                    view.send_replace(e);
                    return;
                }
            };
            let mut session = match reopen(&keys, &root) {
                Ok(Some(s)) => {
                    view.send_replace(s.state());
                    Some(s)
                }
                Ok(None) => None,
                Err(e) => {
                    view.send_replace(e);
                    None
                }
            };
            let mut signing = false;
            let mut delay = Duration::ZERO;
            loop {
                tokio::select! {
                    biased;
                    cmd=rx.recv()=>match cmd{
                        None=>break,
                        #[cfg(target_os="macos")]
                        Some(Command::Authorize) if matches!(*view.borrow(),State::Locked|State::Removing)=>{
                            if crate::startup_keys::request_access(SLOT).is_ok(){
                                match reopen(&keys,&root){
                                    Ok(Some(s))=>{view.send_replace(s.state());session=Some(s);delay=Duration::ZERO;}
                                    Ok(None)=>{view.send_replace(State::Off);}
                                    Err(e)=>{view.send_replace(e);}
                                }
                            }
                        }
                        Some(Command::Retry)=>{
                            match reopen(&keys,&root){
                                Ok(Some(s))=>{view.send_replace(s.state());session=Some(s);delay=Duration::ZERO;}
                                Ok(None)=>{view.send_replace(State::Off);},
                                Err(e)=>{view.send_replace(e);}
                            }
                        }
                        Some(Command::Connect) if session.is_none()&&!signing&&matches!(*view.borrow(),State::Off|State::Expired)=>signing=true,
                        Some(Command::Cancel) if signing=>{signing=false;view.send_replace(State::Off);},
                        Some(Command::Disconnect)=>{
                            signing=false;
                            session=None;
                            view.send_replace(match remove(&keys,&root){Ok(())=>State::Off,Err(e)=>e});
                        },
                        Some(Command::Send(text)) if !text.trim().is_empty()=>{
                            if let Some(s)=&session{
                                view.send_replace(State::Sending);
                                let result=client.send(s,&text).await;
                                if result==Err(State::Expired){session=None;}
                                view.send_replace(match result{Ok(())=>State::Sent,Err(State::Expired)=>State::Expired,Err(_)=>State::Problem("Delivery unconfirmed. Check WeChat before retrying.")});
                            }
                        }
                        _=>{}
                    },
                    result=client.login(&view),if signing=>{
                        signing=false;
                        match result.and_then(|s|{s.save(&keys)?;Ok(s)}){
                            Ok(s)=>{session=Some(s);delay=Duration::ZERO;view.send_replace(State::WaitingHello);},
                            Err(e)=>{view.send_replace(e);}
                        }
                    }
                    result=async{tokio::time::sleep(delay).await;client.poll(session.as_ref().unwrap()).await},if session.is_some()=>{
                        match result{
                            Ok(v)=>{
                                delay=Duration::from_millis(750);
                                let s=session.as_mut().unwrap();
                                let owner=v["msgs"].as_array().and_then(|msgs|msgs.iter().rev()
                                  .filter(|m|m["from_user_id"]==s.ilink_user_id)
                                  .find_map(|m|m["context_token"].as_str().filter(|c|!c.is_empty())));
                                let cursor=v["get_updates_buf"].as_str();
                                if owner.is_some_and(|c|s.context.as_deref()!=Some(c))||cursor.is_some_and(|c|s.cursor!=c){
                                    if let Some(c)=owner{s.context=Some(c.to_owned())}
                                    if let Some(c)=cursor{s.cursor=c.to_owned()}
                                    if let Err(e)=s.save(&keys){view.send_replace(e);session=None;continue}
                                    view.send_replace(s.state());
                                }
                            }
                            Err(State::Expired)=>{view.send_replace(State::Expired);session=None;}
                            Err(_)=>{delay=(delay*2).clamp(Duration::from_secs(5),Duration::from_secs(60));}
                        }
                    }
                }
            }
        });
        Self { tx, state, task }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn expect(service: &mut Service, state: State) {
        tokio::time::timeout(
            Duration::from_secs(8),
            service.state.wait_for(|s| s == &state),
        )
        .await
        .unwrap()
        .unwrap();
    }
    #[tokio::test]
    async fn isolated_qr_login_owner_context_and_disconnect() {
        let local = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", local.local_addr().unwrap());
        let keys = SharedSecrets::new(Arc::new(crate::bridge::MemorySecrets::default()));
        let client = || {
            Ok(Ilink {
                base: base.clone(),
                client: Client::builder().no_proxy().build().unwrap(),
            })
        };
        let actor = tokio::spawn(async move {
            let mut starts = 0;
            let mut scans = 0;
            loop {
                let (mut stream, _) = local.accept().await.unwrap();
                let mut header = vec![];
                while !header.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(b) => header.push(b),
                        Err(_) => break,
                    }
                }
                if header.is_empty() {
                    continue;
                }
                let request = String::from_utf8(header).unwrap().to_ascii_lowercase();
                let len = request
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map(|v| v.parse().unwrap())
                    .unwrap_or(0);
                let mut body = vec![0; len];
                if stream.read_exact(&mut body).await.is_err() {
                    continue;
                }
                let response = if request.starts_with("get /get_bot_qrcode?bot_type=3 ") {
                    starts += 1;
                    json!({"qrcode":format!("code{starts}"),"qrcode_img_content":format!("https://example.invalid/{starts}")})
                } else if request.starts_with("get /get_qrcode_status?") {
                    if starts == 1 {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        json!({"status":"wait"})
                    } else if starts == 2 {
                        json!({"status":"expired"})
                    } else {
                        scans += 1;
                        if scans == 1 {
                            json!({"status":"scaned"})
                        } else {
                            json!({"status":"confirmed","ilink_bot_id":"fixture","ilink_user_id":"owner","bot_token":"local"})
                        }
                    }
                } else {
                    assert!(request.contains("authorization: bearer local"));
                    if request.starts_with("post /sendmessage ") {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["msg"]["to_user_id"], "owner");
                        assert_eq!(v["msg"]["context_token"], "correct");
                        assert_eq!(v["msg"]["item_list"][0]["text_item"]["text"], "hello");
                        json!({"ret":0})
                    } else {
                        assert!(request.starts_with("post /getupdates "));
                        json!({"get_updates_buf":"cursor","msgs":[{"from_user_id":"owner","context_token":"correct"},{"from_user_id":"someone","context_token":"wrong"}]})
                    }
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.to_string().len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                if request.starts_with("post /sendmessage ") {
                    return;
                }
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let mut service = Service::run(keys.clone(), temp.path().canonicalize().unwrap(), client());
        service.tx.send(Command::Connect).await.unwrap();
        expect(
            &mut service,
            State::Challenge("https://example.invalid/1".into()),
        )
        .await;
        service.tx.send(Command::Cancel).await.unwrap();
        expect(&mut service, State::Off).await;
        assert!(restore(&keys).unwrap().is_none());
        service.tx.send(Command::Connect).await.unwrap();
        expect(&mut service, State::Scanned).await;
        expect(&mut service, State::Connected).await;
        drop(service);
        let mut service = Service::run(keys.clone(), temp.path().canonicalize().unwrap(), client());
        expect(&mut service, State::Connected).await;
        service
            .tx
            .send(Command::Send("hello".into()))
            .await
            .unwrap();
        expect(&mut service, State::Sent).await;
        actor.await.unwrap();
        service.tx.send(Command::Disconnect).await.unwrap();
        expect(&mut service, State::Off).await;
        assert!(restore(&keys).unwrap().is_none());
    }

    #[tokio::test]
    async fn interrupted_disconnect_never_resumes_polling() {
        use byok_platform::key_store::KeyStoreError;
        use std::sync::atomic::{AtomicBool, Ordering};
        #[derive(Default)]
        struct Restricted {
            data: crate::bridge::MemorySecrets,
            locked: AtomicBool,
        }
        impl Secrets for Restricted {
            fn read(&self, n: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
                self.data.read(n)
            }
            fn write(&self, n: &str, data: &[u8]) -> Result<(), KeyStoreError> {
                self.data.write(n, data)
            }
            fn delete(&self, n: &str) -> Result<(), KeyStoreError> {
                if self.locked.load(Ordering::SeqCst) {
                    return Err(KeyStoreError::NeedsUser);
                }
                self.data.delete(n)
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let inner = Arc::new(Restricted::default());
        let keys = SharedSecrets::new(inner.clone());
        Session {
            bot_token: "fixture".into(),
            ilink_bot_id: "local".into(),
            ilink_user_id: "owner".into(),
            cursor: String::new(),
            context: Some("context".into()),
        }
        .save(&keys)
        .unwrap();
        inner.locked.store(true, Ordering::SeqCst);
        assert_eq!(remove(&keys, &root), Err(State::Removing));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Ilink {
            client: Client::builder().no_proxy().build().unwrap(),
            base: format!("http://{}", listener.local_addr().unwrap()),
        };
        let mut service = Service::run(keys.clone(), root.clone(), Ok(client));
        expect(&mut service, State::Removing).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(120), listener.accept())
                .await
                .is_err()
        );
        inner.locked.store(false, Ordering::SeqCst);
        service.tx.send(Command::Retry).await.unwrap();
        expect(&mut service, State::Off).await;
        assert!(reopen(&keys, &root).unwrap().is_none());
    }
}
