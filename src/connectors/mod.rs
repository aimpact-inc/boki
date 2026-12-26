//! Desktop-only account flows. Only the current operation can publish a challenge.
pub(crate) mod cli;
mod cloud;
use crate::bridge::{PersonalHostBridge, SharedSecrets};
use byok_device::gateway::{
    OAuthAuthorizationRequest, OAuthLoginOptions, OAuthOpener, RemoteAuth, RemoteSecretChange,
    RemoteSpec,
};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

type Result<T> = std::result::Result<T, Problem>;
type Updates = watch::Sender<State>;
pub(crate) static FEISHU: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const NOTION: &str = "notion";
const NOTION_URL: &str = "https://mcp.notion.com/mcp";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Provider {
    Feishu,
    DingTalk,
    Notion,
    Google,
    OneDrive,
    Outlook,
}
impl Provider {
    pub fn all() -> impl Iterator<Item = Self> {
        [
            Self::Google,
            Self::OneDrive,
            Self::Outlook,
            Self::Notion,
            Self::Feishu,
            Self::DingTalk,
        ]
        .into_iter()
        .filter(|p| !p.cloud() || p.client_id().is_some())
    }
    fn cloud(self) -> bool {
        matches!(self, Self::Google | Self::OneDrive | Self::Outlook)
    }
    fn client_id(self) -> Option<&'static str> {
        match self {
            Self::Google => option_env!("BOKI_GOOGLE_DESKTOP_CLIENT_ID"),
            Self::OneDrive | Self::Outlook => option_env!("BOKI_MICROSOFT_CLIENT_ID"),
            _ => None,
        }
        .filter(|s| !s.trim().is_empty())
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Feishu => "Feishu Docs",
            Self::DingTalk => "DingTalk Docs",
            Self::Google => "Google Drive",
            Self::OneDrive => "OneDrive",
            Self::Outlook => "Outlook",
            Self::Notion => "Notion",
        }
    }
    pub fn documents(self) -> bool {
        matches!(
            self,
            Self::Feishu | Self::DingTalk | Self::Google | Self::OneDrive
        )
    }
    pub fn device_code(self) -> bool {
        matches!(self, Self::Feishu | Self::DingTalk)
    }
}
pub enum Action {
    Check,
    Install,
    Login,
    Logout,
    Cancel,
    Save { title: String, body: String },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Missing,
    Install,
    Storage,
    Timeout,
    Auth,
    Admin,
    Invalid,
    Cli,
    Setup,
    Changed,
    Conflict,
    Save,
}
#[derive(Clone, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Unchecked,
    Busy,
    SigningIn,
    Off,
    Expired,
    Challenge(String),
    Connected {
        account: String,
        profile: String,
    },
    Failed(Problem),
}
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Connection({:?})", std::mem::discriminant(self))
    }
}
impl State {
    pub fn busy(&self) -> bool {
        matches!(self, State::Busy | State::SigningIn | State::Challenge(_))
    }
}
fn required(v: &Value, field: &str) -> Result<String> {
    v[field]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or(Problem::Invalid)
}
fn challenge(updates: &Updates, url: String) -> Result<()> {
    let link = url::Url::parse(&url).map_err(|_| Problem::Invalid)?;
    if link.scheme() != "https" || !link.username().is_empty() || link.password().is_some() {
        return Err(Problem::Invalid);
    }
    updates.send_replace(State::Challenge(url));
    Ok(())
}
struct NotionOpener(Updates);
#[async_trait::async_trait]
impl OAuthOpener for NotionOpener {
    async fn open(&self, request: &OAuthAuthorizationRequest) -> std::result::Result<(), String> {
        if request.server_id != NOTION || request.server_url != NOTION_URL {
            return Err("Notion endpoint changed".into());
        }
        challenge(&self.0, request.authorization_url.clone())
            .map_err(|_| "Invalid authorization URL".into())
    }
}
fn notion_state(host: &PersonalHostBridge) -> Result<State> {
    let Some(r) = host
        .remote_mcp()
        .get_server(NOTION)
        .map_err(|_| Problem::Storage)?
    else {
        return Ok(State::Off);
    };
    if r.url != NOTION_URL || !matches!(r.auth, RemoteAuth::OAuth { .. }) {
        return Err(Problem::Conflict);
    }
    Ok(if r.has_secret {
        State::Connected {
            account: "Notion".into(),
            profile: NOTION.into(),
        }
    } else {
        State::Expired
    })
}
async fn notion(host: &PersonalHostBridge, op: Action, updates: &Updates) -> Result<State> {
    let state = notion_state(host)?;
    match op {
        Action::Check => Ok(state),
        Action::Logout => {
            host.remove_remote_mcp(NOTION)
                .map_err(|_| Problem::Storage)?;
            Ok(State::Off)
        }
        Action::Login => {
            if state == State::Off {
                host.remote_mcp()
                    .put_server(
                        NOTION,
                        RemoteSpec {
                            name: "Notion".into(),
                            url: NOTION_URL.into(),
                            auth: RemoteAuth::OAuth {
                                client_id: None,
                                scopes: vec![],
                            },
                            headers: Default::default(),
                        },
                        RemoteSecretChange::Clear,
                    )
                    .map_err(|_| Problem::Storage)?;
            }
            let options = OAuthLoginOptions {
                client_name: "Boki".into(),
                ..Default::default()
            };
            host.remote_mcp()
                .login_oauth(NOTION, options, &NotionOpener(updates.clone()))
                .await
                .map_err(|_| Problem::Auth)?;
            host.announce_tools(Some((NOTION, true)))
                .map_err(|_| Problem::Storage)?;
            notion_state(host)
        }
        _ => Err(Problem::Invalid),
    }
}
struct Desktop {
    host: Arc<PersonalHostBridge>,
    keys: SharedSecrets,
    root: PathBuf,
}
impl Desktop {
    async fn run(
        &self,
        provider: Provider,
        action: Action,
        before: &State,
        events: &Updates,
    ) -> Result<State> {
        if provider == Provider::Notion {
            return notion(&self.host, action, events).await;
        }
        if provider.cloud() {
            return cloud::run(provider, action, before, &self.keys, events).await;
        }
        let _guard = if provider == Provider::Feishu {
            let lock = FEISHU.lock().await;
            if matches!(action, Action::Logout) {
                self.host
                    .stop_feishu_routes()
                    .await
                    .map_err(|_| Problem::Storage)?;
            }
            Some(lock)
        } else {
            None
        };
        let cli = cli::Cli::new(&self.root, provider);
        match action {
            Action::Check => cli.status().await,
            Action::Install => cli.install().await,
            Action::Login => cli.login(events).await,
            Action::Logout => cli.logout().await,
            Action::Save { title, body } => cli.document(before, &title, &body).await,
            Action::Cancel => Err(Problem::Invalid),
        }
    }
}

pub(crate) struct Service {
    pub tx: mpsc::Sender<(Provider, Action)>,
    pub rx: mpsc::UnboundedReceiver<(Provider, State, bool)>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl Service {
    pub fn start(host: Arc<PersonalHostBridge>, keys: SharedSecrets, root: PathBuf) -> Self {
        let (tx, mut requests) = mpsc::channel::<(Provider, Action)>(8);
        let (out, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let desktop = Desktop { host, keys, root };
            let mut states = std::collections::BTreeMap::new();
            while let Some((provider, action)) = requests.recv().await {
                if matches!(action, Action::Cancel) {
                    continue;
                }
                let before = states.get(&provider).cloned().unwrap_or_default();
                let can_cancel = matches!(action, Action::Login);
                let save = matches!(action, Action::Save { .. });
                let (events, mut updates) = watch::channel(State::Busy);
                let _ = out.send((
                    provider,
                    if can_cancel {
                        State::SigningIn
                    } else {
                        State::Busy
                    },
                    false,
                ));
                let operation = tokio::time::timeout(
                    Duration::from_secs(if can_cancel {
                        600
                    } else if matches!(action, Action::Install) {
                        180
                    } else {
                        45
                    }),
                    desktop.run(provider, action, &before, &events),
                );
                tokio::pin!(operation);
                let (after, saved) = loop {
                    tokio::select! {
                        result=&mut operation=>{
                            break match result.unwrap_or(Err(Problem::Timeout)){
                                Ok(s) if save && !matches!(s,State::Connected{..})=>(s,false),Ok(s)=>(s,save),Err(Problem::Setup)=>(State::Off,false),
                                Err(e)=>(State::Failed(e),false)
                            };
                        }
                        Ok(())=updates.changed()=>{let _=out.send((provider,updates.borrow_and_update().clone(),false));}
                        request=requests.recv(),if can_cancel=>{
                            let Some((p,command))=request else{return};
                            if p==provider&&matches!(command,Action::Cancel){let state=if p==Provider::Notion{notion_state(&desktop.host).unwrap_or_else(State::Failed)}else{before.clone()};break (state,false)}
                        }
                    }
                };
                states.insert(provider, after.clone());
                let _ = out.send((provider, after, saved));
            }
        });
        Self { tx, rx, task }
    }
}
