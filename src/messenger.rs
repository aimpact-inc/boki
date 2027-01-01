//! One listener per platform. Only the desktop receives the pairing and admission controls.
use crate::bridge::{DEFAULT_BOT_ID, PersonalHostBridge, SharedSecrets, TURN_CONTEXT_BYTES};
use async_trait::async_trait;
use byok_bot_collaboration::{
    messaging::{Content, Found, Heard, Outgoing, Platform, Sent, To},
    rules::Coalesce,
};
use byok_channels::{
    Account, Channels, Desk, Inbox, Seat,
    chat::{App, Chat, Event},
};
use byok_device::identity::Secrets;
use byok_kernel::TenantId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};
use zeroize::Zeroizing;

pub(crate) struct Words;
impl byok_channels::Words for Words {
    fn content(&self, content: &Content) -> String {
        match content {
            Content::Answer { text } => crate::board::split_reply(text).0.to_string(),
            Content::Question { text, .. } => format!("{text}\nOpen Boki to answer."),
            Content::Card { summary, .. } => format!("{summary}\nReview this request in Boki."),
            Content::NeedsYou { title, .. } => format!("{title} — Open Boki to review."),
        }
    }
    fn refused(&self, _: &byok_channels::Refusal) -> String {
        "Check the connection and recipient in Boki before retrying.".into()
    }
}

pub(crate) struct Router(
    pub Arc<Channels>,
    pub Arc<dyn Platform>,
    pub TenantId,
    pub watch::Receiver<States>,
);
#[async_trait]
impl Platform for Router {
    async fn send(&self, message: Outgoing<'_>) -> Sent {
        match message.to {
            To::Reply { token, .. } => {
                let allowed = message.tenant == &self.2
                    && self.3.borrow().get(message.platform).is_some_and(|s| {
                        s.owner.is_some()
                            && s.account.is_some()
                            && (s.direct.as_ref() == Some(&token.0)
                                || s.rooms.contains_key(&token.0))
                    });
                if !allowed {
                    return Sent::Refused {
                        code: "not_connected".into(),
                        words: "Reconnect the original chat before replying.".into(),
                        again: None,
                    };
                }
                self.0.send(message).await
            }
            To::Push { .. } => self.1.send(message).await,
        }
    }
    async fn find(&self, tenant: &TenantId, platform: &str, delivery: &str) -> Found {
        self.1.find(tenant, platform, delivery).await
    }
}

const GROUP: &str = "chat-room-";
pub(crate) fn is_room(bot: &str) -> bool {
    bot.starts_with(GROUP)
}

/// The authenticated /switch menu lists Main first and never offers a group Bot.
pub(crate) fn roster(agents: &[crate::board::Agent]) -> Vec<(String, String)> {
    let mut bots: Vec<_> = agents
        .iter()
        .filter(|a| {
            a.standing == byok_bot_collaboration::rules::Standing::Active && !is_room(&a.id)
        })
        .map(|a| (a.id.clone(), a.name.clone()))
        .collect();
    bots.sort_by(|a, b| {
        (a.0 != DEFAULT_BOT_ID, &a.1, &a.0).cmp(&(b.0 != DEFAULT_BOT_ID, &b.1, &b.0))
    });
    bots
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct State {
    pub bot: String,
    pub guide: Value,
    pub progress: Value,
    pub setup: Value,
    pub claim: Option<String>,
    pub owner: Option<String>,
    pub account: Option<String>,
    pub status: String,
    pub saved: bool,
    direct: Option<String>,
    pub rooms: BTreeMap<String, String>,
    pub pending: BTreeMap<String, String>,
    pub last: Option<String>,
    pub answer: Option<String>,
}
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Messenger([private])")
    }
}
pub type States = BTreeMap<&'static str, State>;

pub enum Command {
    Guide,
    Connect,
    Start(Option<BTreeMap<String, String>>),
    Setup(Option<String>),
    Code(String),
    Post(String),
    Room(String, bool),
    Retry,
    #[cfg(target_os = "macos")]
    Authorize,
    Cancel,
    Disconnect,
}

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    bot: String,
    // Local starts with the initial Bot ID as its transport address. A switch changes only
    // the destination thread. Reopen the same transport even after later switches.
    local_origin: Option<String>,
    grant: Value,
    direct: Option<String>,
    rooms: BTreeMap<String, String>,
}

type Update = watch::Sender<States>;
struct Query {
    tenant: TenantId,
    from: Account,
    group: bool,
    reply: tokio::sync::oneshot::Sender<Lookup>,
}
struct Mapper {
    queries: mpsc::Sender<Query>,
    app: App,
    bridge: Weak<PersonalHostBridge>,
    state: Update,
}
type Lookup = Result<Option<Seat>, Box<dyn std::error::Error + Send + Sync>>;
impl Mapper {
    fn update(&self, change: impl FnOnce(&mut State)) {
        self.state
            .send_modify(|all| change(all.entry(self.app.platform()).or_default()));
    }
    async fn lookup(&self, tenant: &TenantId, from: &Account, group: bool) -> Lookup {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if self
            .queries
            .send(Query {
                tenant: tenant.clone(),
                from: from.clone(),
                group,
                reply,
            })
            .await
            .is_err()
        {
            return Ok(None);
        }
        rx.await.unwrap_or(Ok(None))
    }
}
#[async_trait]
impl Desk for Mapper {
    async fn seat(&self, t: &TenantId, a: &Account) -> Lookup {
        self.lookup(t, a, false).await
    }
    async fn group_seat(&self, t: &TenantId, a: &Account) -> Lookup {
        self.lookup(t, a, true).await
    }
    fn heard(
        &self,
        _: &TenantId,
        _: &Account,
        result: Result<&Heard, &byok_bot_collaboration::messaging::Error>,
    ) {
        if let Some(host) = self.bridge.upgrade() {
            self.update(|s| {
                s.last = Some(match result {
                    Ok(Heard::Turn(turn)) => turn.to_string(),
                    _ => "not_received".into(),
                })
            });
            host.messenger_heard();
        }
    }
}

struct Listener {
    queries: mpsc::Receiver<Query>,
    desk: Arc<Mapper>,
    keys: SharedSecrets,
    slot: String,
    folder: PathBuf,
    chat: Option<Chat>,
    begin_qr: bool,
    saved: Option<Saved>,
}
type ResultOf<T> = Result<T, &'static str>;
pub(crate) const VAULT: &str = "key_store";
pub(crate) const LOCKED: &str = "key_store_locked";
impl State {
    pub(crate) fn needs_vault(&self) -> bool {
        matches!(self.status.as_str(), VAULT | LOCKED)
    }
}
fn vault_error(error: byok_platform::key_store::KeyStoreError) -> &'static str {
    match error {
        byok_platform::key_store::KeyStoreError::NeedsUser => LOCKED,
        _ => VAULT,
    }
}
const CLOSED: &str = "disconnected";
impl Listener {
    async fn assign(&mut self, tenant: &TenantId, from: &Account, group: bool) -> Lookup {
        let Some(host) = self.desk.bridge.upgrade() else {
            return Ok(None);
        };
        if tenant != host.tenant_id() || from.platform != self.desk.app.platform() {
            return Ok(None);
        }
        let bound = self
            .desk
            .state
            .borrow()
            .get(from.platform)
            .cloned()
            .unwrap_or_default();
        if bound.owner.as_deref() != Some(&from.user) || bound.account.as_deref() != Some(&from.bot)
        {
            return Ok(None);
        }
        let id = if group {
            let Some(id) = bound.rooms.get(&from.address) else {
                if let Some(room) = from.room_id() {
                    self.desk.update(|s| {
                        s.pending.insert(from.address.clone(), room);
                    });
                }
                return Ok(None);
            };
            if !is_room(id) {
                return Ok(None);
            }
            id
        } else {
            if is_room(&bound.bot) {
                return Ok(None);
            }
            if bound.direct.as_ref() != Some(&from.address) {
                if bound.direct.is_some() {
                    return Ok(None);
                }
                let Some(mut saved) = self.saved.clone() else {
                    return Ok(None);
                };
                saved.direct = Some(from.address.clone());
                if self.persist(saved).is_err() {
                    self.desk.update(|s| s.status = VAULT.into());
                    return Ok(None);
                }
            }
            &bound.bot
        };
        match host.messenger_seat(id).await {
            Ok(seat) => Ok(Some(seat)),
            Err(
                crate::board::ChannelError::NotFound | crate::board::ChannelError::InvalidParams(_),
            ) => Ok(None),
            Err(e) => Err(Box::new(e)),
        }
    }
    fn persist(&mut self, saved: Saved) -> ResultOf<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(&saved).map_err(|_| VAULT)?);
        self.keys.write(&self.slot, &bytes).map_err(|_| VAULT)?;
        self.desk.update(|s| {
            if s.bot != saved.bot {
                s.last = None;
                s.answer = None;
                s.bot.clone_from(&saved.bot);
            }
            s.saved = true;
            s.rooms = saved.rooms.clone();
            s.direct = saved.direct.clone();
        });
        self.saved = Some(saved);
        Ok(())
    }
    async fn close(&mut self) -> ResultOf<()> {
        self.desk.update(|s| {
            s.owner = None;
            s.account = None;
            s.progress = Value::Null;
            s.claim = None;
            s.pending.clear();
        });
        if let Some(chat) = self.chat.take() {
            chat.close().await.map_err(|_| CLOSED)?;
        }
        Ok(())
    }
    async fn open(&mut self, bot: String) -> ResultOf<()> {
        let host = self.desk.bridge.upgrade().ok_or(CLOSED)?;
        if is_room(&bot) || host.messenger_seat(&bot).await.is_err() {
            return Err("bot_unavailable");
        }
        let inbox = Inbox {
            messaging: host.messaging(),
            turns: host.turns().clone(),
            coalesce: Coalesce::new(
                Coalesce::WINDOW_MS,
                Coalesce::MAX_MESSAGES,
                Coalesce::MAX_BYTES,
                TURN_CONTEXT_BYTES,
            )
            .map_err(|_| "invalid_limit")?,
            desk: self.desk.clone(),
            environment: host.app().environment.clone(),
        };
        let node = self
            .folder
            .join(format!("node{}", std::env::consts::EXE_SUFFIX));
        let main = self.folder.join("main.mjs");
        self.desk.update(|s| {
            s.bot = bot;
            s.status = "connecting".into();
            s.guide = Value::Null;
        });
        self.chat = Some(
            host.channels
                .open(&node, &main, self.desk.app, host.tenant_id().clone(), inbox)
                .map_err(|_| "bridge_unavailable")?,
        );
        Ok(())
    }
    fn removal(&self) -> PathBuf {
        PathBuf::from(format!("messenger-{}.disconnect", self.desk.app.platform()))
    }
    fn forget(&mut self) -> ResultOf<()> {
        let host = self.desk.bridge.upgrade().ok_or(CLOSED)?;
        let dir =
            byok_platform::directory::Directory::open(host.storage_root()).map_err(|_| VAULT)?;
        let marker = self.removal();
        // A locked key store must not silently revive a revoked connection on restart.
        match dir.open_file(&marker) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                dir.replace_file(&marker, b"disconnect", None)
                    .map_err(|_| VAULT)?;
                dir.sync().map_err(|_| VAULT)?;
            }
            Err(_) => return Err(VAULT),
        }
        self.keys.delete(&self.slot).map_err(vault_error)?;
        dir.remove_file(&marker).map_err(|_| VAULT)?;
        self.saved = None;
        self.desk.update(|s| *s = State::default());
        Ok(())
    }
    async fn restore(&mut self) -> ResultOf<()> {
        let host = self.desk.bridge.upgrade().ok_or(CLOSED)?;
        if host
            .storage_root()
            .join(self.removal())
            .try_exists()
            .map_err(|_| VAULT)?
        {
            return self.forget();
        }
        let Some(bytes) = self.keys.read(&self.slot).map_err(vault_error)? else {
            self.saved = None;
            self.desk.update(|s| *s = State::default());
            return Ok(());
        };
        let saved: Saved = serde_json::from_slice(&Zeroizing::new(bytes)).map_err(|_| VAULT)?;
        let bot = saved.bot.clone();
        self.desk.update(|s| {
            s.saved = true;
            s.rooms = saved.rooms.clone();
            s.direct = saved.direct.clone();
        });
        self.saved = Some(saved);
        self.open(bot).await
    }
    fn state(&self) -> State {
        self.desk
            .state
            .borrow()
            .get(self.desk.app.platform())
            .cloned()
            .unwrap_or_default()
    }
    async fn room(&mut self, address: String, enable: bool) -> ResultOf<()> {
        let state = self.state();
        let mut rooms = state.rooms;
        if enable {
            if state.owner.is_none()
                || !state.pending.contains_key(&address)
                || rooms.contains_key(&address)
            {
                return Err("room_changed");
            }
            let host = self.desk.bridge.upgrade().ok_or(CLOSED)?;
            let mut random = [0; 12];
            getrandom::fill(&mut random).map_err(|_| "room_unavailable")?;
            let mark = crate::board::sha256_hex(&random);
            let id = format!("{GROUP}{}", &mark[..24]);
            host.board_action(crate::board::BoardAction::Bot {
                id: id.clone(),
                name: format!("{} · {}", self.desk.app.platform(), &mark[..8]),
                instructions: String::new(),
                edit: false,
            })
            .await
            .map_err(|_| "room_unavailable")?;
            rooms.insert(address.clone(), id);
        } else {
            rooms.remove(&address);
        }
        let current = self.saved.as_ref().ok_or(VAULT)?;
        self.persist(Saved {
            rooms,
            ..current.clone()
        })?;
        self.desk.update(|s| {
            s.pending.remove(&address);
        });
        Ok(())
    }

    async fn command(&mut self, cmd: Command) -> ResultOf<()> {
        match cmd {
            // A save may have crossed a Cancel from a still-visible onboarding screen.
            // Neither a stale Cancel nor an unread vault grants permission to delete.
            Command::Cancel => {
                if self.saved.is_none() && !self.state().needs_vault() {
                    self.close().await?;
                    self.desk.update(|s| *s = State::default());
                }
                Ok(())
            }
            #[cfg(target_os = "macos")]
            Command::Authorize => {
                if self.state().status == LOCKED && self.keys.file().is_none() {
                    crate::startup_keys::request_access(&self.slot).map_err(vault_error)?;
                    self.close().await?;
                    self.restore().await?;
                }
                Ok(())
            }
            Command::Disconnect if self.saved.is_some() && !self.state().needs_vault() => {
                let closed = self.close().await;
                self.forget()?;
                closed
            }
            Command::Retry => {
                self.close().await?;
                self.restore().await
            }
            _ if self.state().needs_vault() => Ok(()),
            Command::Guide | Command::Connect if self.saved.is_none() => {
                if self.chat.is_some() {
                    if !matches!(cmd, Command::Guide) || !self.begin_qr {
                        return Ok(());
                    }
                    // Choosing credentials cancels the outstanding scan before a new guide starts.
                    self.close().await?;
                }
                self.begin_qr = matches!(cmd, Command::Connect);
                self.open(DEFAULT_BOT_ID.into()).await
            }
            Command::Room(addr, enable) => self.room(addr, enable).await,
            Command::Start(fields) => {
                let state = self.state();
                if state.status != "guide" {
                    return Err("invalid_state");
                }
                if self.desk.app == App::Local {
                    self.persist(Saved {
                        bot: state.bot.clone(),
                        local_origin: None,
                        grant: Value::Null,
                        direct: None,
                        rooms: BTreeMap::new(),
                    })?;
                }
                self.desk.update(|s| s.status = "connecting".into());
                self.chat
                    .as_ref()
                    .ok_or(CLOSED)?
                    .start(&state.bot, fields)
                    .await
                    .map_err(|_| CLOSED)
            }
            Command::Setup(action) => self
                .chat
                .as_ref()
                .ok_or(CLOSED)?
                .setup(action.as_deref())
                .await
                .map_err(|_| CLOSED),
            Command::Code(code) => self
                .chat
                .as_ref()
                .ok_or(CLOSED)?
                .code(&code)
                .await
                .map_err(|_| CLOSED),
            Command::Post(text) if self.desk.app == App::Local => self
                .chat
                .as_ref()
                .ok_or(CLOSED)?
                .post(&text)
                .await
                .map_err(|_| CLOSED),
            _ => Err("invalid_state"),
        }
    }
    async fn event(&mut self, evt: Event) -> ResultOf<()> {
        match evt {
            Event::Guide(guide) => {
                let scan = self.begin_qr && guide["method"]["kind"] == "qr";
                self.desk.update(|s| s.guide = guide);
                if let Some(saved) = &self.saved {
                    let chat = self.chat.as_ref().ok_or(CLOSED)?;
                    if self.desk.app == App::Local {
                        chat.start(saved.local_origin.as_deref().unwrap_or(&saved.bot), None)
                            .await
                    } else {
                        chat.resume(saved.grant.clone()).await
                    }
                    .map_err(|_| VAULT)?;
                } else {
                    self.desk.update(|s| s.status = "guide".into());
                    if scan {
                        self.command(Command::Start(None)).await?;
                    }
                }
            }
            Event::Save(grant) => {
                let state = self.state();
                self.persist(Saved {
                    bot: state.bot,
                    local_origin: None,
                    grant,
                    direct: state.direct,
                    rooms: state.rooms,
                })?;
            }
            Event::Progress(data) => self.desk.update(|s| s.progress = data),
            Event::Setup(data) => self.desk.update(|s| s.setup = data),
            Event::Owner(id) => self.desk.update(|s| {
                s.owner = Some(id);
                s.claim = None;
                s.status = "connected".into();
            }),
            Event::Claim(data) => self.desk.update(|s| {
                s.claim = data["code"].as_str().map(str::to_owned);
                s.status = "claim".into();
            }),
            Event::Ready(data) => self.desk.update(|s| {
                s.progress = Value::Null;
                s.account = data["bot"]["id"].as_str().map(str::to_owned);
            }),
            Event::Answer(data) => self
                .desk
                .update(|s| s.answer = data["text"].as_str().map(str::to_owned)),
            Event::State(data) => self.desk.update(|s| {
                if let Some(kind) = data["kind"].as_str() {
                    s.status = kind.to_owned();
                }
            }),
            Event::Failed(code) => {
                self.close().await.ok();
                self.desk.update(|s| s.status = code);
            }
            Event::Switch(request) => {
                let Some(host) = self.desk.bridge.upgrade() else {
                    return Ok(());
                };
                let Some(mut saved) = self.saved.clone() else {
                    return Ok(());
                };
                let state = self.state();
                if state.owner.is_none() || state.account.is_none() {
                    return Ok(());
                }
                let Ok(bots) = host.messenger_bots().await else {
                    return Ok(());
                };
                // The SDK labels slot one as Main. Never promote another Bot when Main is inactive.
                if bots.first().is_none_or(|(bot, _)| bot != DEFAULT_BOT_ID) {
                    return Ok(());
                }
                if let Some(id) = request.target()
                    && id != saved.bot
                    && bots.iter().any(|(bot, _)| bot == id)
                    && host.messenger_seat(id).await.is_ok()
                {
                    if self.desk.app == App::Local && saved.local_origin.is_none() {
                        saved.local_origin = Some(saved.bot.clone());
                    }
                    saved.bot = id.to_owned();
                    if self.persist(saved).is_err() {
                        self.desk.update(|s| s.status = VAULT.into());
                    }
                }
                request.respond(&self.state().bot, bots);
            }
            Event::Membership(_) => {}
        }
        Ok(())
    }
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        if let Err(code) = self.restore().await {
            self.desk.update(|s| s.status = code.into());
        }
        loop {
            let result = tokio::select! {
                biased;
                cmd=rx.recv()=>match cmd{Some(cmd)=>self.command(cmd).await,None=>break},
                evt=async{self.chat.as_mut().expect("open chat").next().await},if self.chat.is_some()=>match evt{
                    Some(evt)=>self.event(evt).await,None=>Err(CLOSED)
                },
                Some(query)=self.queries.recv()=>{
                    if !query.reply.is_closed(){
                        let answer=self.assign(&query.tenant,&query.from,query.group).await;
                        let _=query.reply.send(answer);
                    }
                    Ok(())
                },
            };
            if let Err(code) = result {
                let _ = self.close().await;
                self.desk.update(|s| s.status = code.into());
            }
        }
        let _ = self.close().await;
    }
}

pub struct Service {
    commands: BTreeMap<&'static str, mpsc::Sender<Command>>,
    tasks: JoinSet<()>,
    pub state: watch::Receiver<States>,
}
impl Service {
    pub fn start(host: &Arc<PersonalHostBridge>, keys: SharedSecrets, folder: &Path) -> Self {
        let view = host.chats.clone();
        let state = view.subscribe();
        let mut commands = BTreeMap::new();
        let mut tasks = JoinSet::new();
        for app in App::ALL.into_iter().filter(|app| app.supported()) {
            let (tx, rx) = mpsc::channel(8);
            commands.insert(app.platform(), tx);
            let (queries, requests) = mpsc::channel(1);
            let listener = Listener {
                queries: requests,
                desk: Arc::new(Mapper {
                    app,
                    queries,
                    bridge: Arc::downgrade(host),
                    state: view.clone(),
                }),
                keys: keys.clone(),
                slot: format!("boki.chat.{}.{}", host.tenant_id().as_str(), app.platform()),
                folder: folder.to_owned(),
                chat: None,
                begin_qr: false,
                saved: None,
            };
            tasks.spawn(listener.run(rx));
        }
        Self {
            commands,
            tasks,
            state,
        }
    }
    pub fn send(&self, app: App, cmd: Command) -> bool {
        self.commands
            .get(app.platform())
            .is_some_and(|tx| tx.try_send(cmd).is_ok())
    }
    pub async fn stop(mut self) {
        self.commands.clear();
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while self.tasks.join_next().await.is_some() {}
        })
        .await;
    }
}
pub(crate) fn bundled() -> PathBuf {
    let Ok(exe) = std::env::current_exe() else {
        return PathBuf::new();
    };
    if cfg!(target_os = "macos") {
        exe.parent()
            .and_then(Path::parent)
            .expect("macOS bundle")
            .join("Resources/messenger")
    } else {
        exe.with_file_name("messenger")
    }
}
