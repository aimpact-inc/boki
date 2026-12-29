//! Desktop-only account flows. Only the current operation can publish a challenge.
pub(crate) mod cli;
mod cloud;
pub(crate) mod documents;
mod drive;
mod notion;
use byok_device::identity::Secrets;
pub(crate) mod outlook;
use crate::bridge::{PersonalHostBridge, SharedSecrets};
use crate::desktop::browser::host::Browsers;
use byok_device::gateway::{
    OAuthAuthorizationRequest, OAuthLoginOptions, OAuthOpener, RemoteAuth, RemoteSecretChange,
    RemoteServerRecord, RemoteSpec,
};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

type Result<T> = std::result::Result<T, Problem>;
type Updates = watch::Sender<State>;
pub(crate) static FEISHU: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub(crate) const NOTION: &str = "notion";
pub(crate) const NOTION_URL: &str = "https://mcp.notion.com/mcp";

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
    pub(crate) fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Google | Self::OneDrive => &["pdf", "html", "csv"],
            Self::Notion => &["html"],
            Self::Feishu | Self::DingTalk => &["pdf", "html"],
            Self::Outlook => &[],
        }
    }
    pub fn documents(self) -> bool {
        matches!(
            self,
            Self::Feishu | Self::DingTalk | Self::Google | Self::OneDrive | Self::Notion
        )
    }
    /// Its account has a name that people know, not an ID.
    pub fn names_account(self) -> bool {
        self.cloud()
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
    Links {
        remove: Option<String>,
        result: tokio::sync::oneshot::Sender<Result<Vec<documents::Watched>>>,
    },
    ReviewReport {
        report: Arc<crate::board::reports::Report>,
        format: documents::Format,
        result: tokio::sync::oneshot::Sender<Result<documents::Preview>>,
    },
    Review {
        source: documents::Source,
        result: tokio::sync::oneshot::Sender<Result<documents::Preview>>,
    },
    Save {
        title: String,
        preview: Box<documents::Preview>,
    },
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
    Older,
    Attachment,
    Print,
    Unconfirmed,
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
    pub fn unchecked(&self) -> bool {
        matches!(self, State::Unchecked)
    }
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
const NOTION_GRANT: &str = "boki.notion.grant.v1";
/// Whether a server is the one that signing in to Notion made. A user may give a server of their
/// own the same name.
pub(crate) fn is_notion(server: &RemoteServerRecord) -> bool {
    server.id == NOTION
        && server.url == NOTION_URL
        && matches!(server.auth, RemoteAuth::OAuth { .. })
}
fn notion_state(host: &PersonalHostBridge, keys: &SharedSecrets) -> Result<State> {
    let Some(r) = host
        .remote_mcp()
        .get_server(NOTION)
        .map_err(|_| Problem::Storage)?
    else {
        return Ok(State::Off);
    };
    if !is_notion(&r) {
        return Err(Problem::Conflict);
    }
    Ok(if r.has_secret {
        // The SDK does not expose a workspace identifier. Keep links inside a
        // single OAuth grant, even when a new grant uses the same service URL.
        let Some(grant) = keys.read(NOTION_GRANT).map_err(|_| Problem::Storage)? else {
            return Ok(State::Expired);
        };
        State::Connected {
            account: "Notion".into(),
            profile: crate::board::sha256_hex(&grant),
        }
    } else {
        State::Expired
    })
}
async fn notion(desktop: &Desktop, op: Action, updates: &Updates, before: &State) -> Result<State> {
    let host = &desktop.host;
    let keys = &desktop.keys;
    let state = notion_state(host, keys)?;
    match op {
        Action::Check => Ok(state),
        Action::Logout => {
            keys.delete(NOTION_GRANT).map_err(|_| Problem::Storage)?;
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
            keys.delete(NOTION_GRANT).map_err(|_| Problem::Storage)?;
            host.remote_mcp()
                .login_oauth(NOTION, options, &NotionOpener(updates.clone()))
                .await
                .map_err(|_| Problem::Auth)?;
            let mut grant = [0u8; 16];
            getrandom::fill(&mut grant).map_err(|_| Problem::Storage)?;
            keys.write(NOTION_GRANT, &grant)
                .map_err(|_| Problem::Storage)?;
            host.announce_tools(Some((NOTION, true)))
                .map_err(|_| Problem::Storage)?;
            notion_state(host, keys)
        }
        Action::Save { title, preview } => {
            if before != &state {
                return Err(Problem::Changed);
            }
            documents::save(
                &desktop.root,
                Provider::Notion,
                &state,
                &title,
                &preview,
                async || notion::upload(host.remote_mcp(), &title, &preview).await,
            )
            .await?;
            Ok(state)
        }
        _ => Err(Problem::Invalid),
    }
}
struct Desktop {
    host: Arc<PersonalHostBridge>,
    keys: SharedSecrets,
    root: PathBuf,
    browsers: Browsers,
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
            return notion(self, action, events, before).await;
        }
        if provider.cloud() {
            return cloud::run(provider, action, before, &self.keys, events, &self.root).await;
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
            Action::Save { title, preview } => {
                let actual = cli.status().await?;
                if &actual != before {
                    return Err(Problem::Changed);
                }
                documents::save(
                    &self.root,
                    provider,
                    &actual,
                    &title,
                    &preview,
                    async || cli.document(&actual, &title, &preview).await,
                )
                .await?;
                Ok(actual)
            }
            Action::Review { .. } | Action::ReviewReport { .. } | Action::Links { .. } => {
                Err(Problem::Invalid)
            }
            Action::Cancel => Err(Problem::Invalid),
        }
    }
}

pub(crate) struct Service {
    reports: watch::Sender<documents::Batch>,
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
    /// Ends the work and lets go of all it holds.
    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
    pub fn observe(&self, board: &crate::board::Board) {
        let latest = documents::Batch {
            leads: documents::reports(board),
            library: board.reports.clone(),
        };
        self.reports.send_if_modified(|old| {
            if *old == latest {
                return false;
            }
            *old = latest;
            true
        });
    }
    pub fn start(
        host: Arc<PersonalHostBridge>,
        keys: SharedSecrets,
        root: PathBuf,
        browsers: Browsers,
    ) -> Self {
        let (tx, mut requests) = mpsc::channel::<(Provider, Action)>(16);
        // Resume only installations that have saved document links. Check never
        // initiates an interactive login or installs an external command.
        if root.join("host/document-links").is_dir() {
            for provider in Provider::all().filter(|p| p.documents()) {
                let _ = tx.try_send((provider, Action::Check));
            }
        }
        let (out, rx) = mpsc::unbounded_channel();
        let (reports, mut changes) = watch::channel(documents::Batch::default());
        let task = tokio::spawn(async move {
            let desktop = Desktop {
                host,
                keys,
                root,
                browsers,
            };
            let mut states = std::collections::BTreeMap::<Provider, State>::new();
            let mut pending = std::collections::VecDeque::new();
            let mut tried = std::collections::BTreeMap::new();
            let mut files = documents::Files::default();
            let mut poll = tokio::time::interval(Duration::from_secs(2));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let mut automatic = false;
                let (provider, action) = tokio::select! {
                    biased;
                    request=requests.recv()=>{let Some(r)=request else{break};r}
                    changed=changes.changed()=>{
                        if changed.is_err(){break}
                        pending.clear();
                        for (p,state) in &states{
                            if p.documents() && matches!(state,State::Connected{..}){
                                pending.extend(changes.borrow_and_update().jobs(*p,state));
                            }
                        }
                        continue;
                    }
                    _=std::future::ready(()),if !pending.is_empty()=>{
                        let (p,source)=pending.pop_front().unwrap();
                        let Some(state@State::Connected{..})=states.get(&p) else{continue};
                        let (identity,revision)=source.identity();
                        let key=(p,identity);
                        if tried.get(&key)==Some(&revision){continue}
                        let result=source.prepare(&desktop.root,p,state,&desktop.browsers).await;
                        // Rendering a PDF can span an edit or a revocation. Drain the new
                        // snapshot before permitting a write with the previous selection.
                        if changes.has_changed().unwrap_or(true){continue}
                        tried.insert(key,revision);
                        match result {
                            Ok(Some(op))=>{automatic=true;(p,op)},
                            Ok(None)|Err(Problem::Older)=>continue,
                            Err(e)=>{let _=out.send((p,State::Failed(e),false));continue;}
                        }
                    }
                    _=poll.tick(),if files.active()=>{
                        let root=desktop.root.clone();
                        let current=states.clone();
                        let Ok((f,job))=tokio::task::spawn_blocking(move||{let job=files.next(&root,&current);(files,job)}).await else{break};
                        files=f;
                        match job{
                            Some((p,Ok(op)))=>{automatic=true;(p,op)}
                            Some((p,Err(e)))=>{let _=out.send((p,State::Failed(e),false));continue}
                            None=>continue,
                        }
                    }
                };
                if matches!(action, Action::Cancel) {
                    continue;
                }
                let before = states.get(&provider).cloned().unwrap_or_default();
                if let Action::Links { remove, result } = action {
                    let links =
                        documents::manage(&desktop.root, provider, &before, remove.as_deref())
                            .and_then(|links| {
                                files.refresh(&desktop.root, provider, &before)?;
                                Ok(links)
                            });
                    let _ = result.send(links);
                    continue;
                }
                if let Action::ReviewReport {
                    report,
                    format,
                    result,
                } = action
                {
                    let prepared = documents::prepare_report(
                        &desktop.root,
                        provider,
                        &before,
                        &report,
                        format,
                        false,
                        &desktop.browsers,
                    )
                    .await
                    .and_then(|opt| opt.ok_or(Problem::Changed));
                    let _ = result.send(prepared);
                    continue;
                }
                if let Action::Review { source, result } = action {
                    let root = desktop.root.clone();
                    let preview = tokio::task::spawn_blocking(move || {
                        documents::inspect(&root, provider, &before, source)
                    })
                    .await
                    .unwrap_or(Err(Problem::Storage));
                    let _ = result.send(preview);
                    continue;
                }
                let refresh = matches!(&action, Action::Check | Action::Login | Action::Logout)
                    || matches!(&action,Action::Save{preview,..} if preview.filename.is_some());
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
                    } else if save || matches!(action, Action::Install) {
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
                            if p==provider&&matches!(command,Action::Cancel){let state=if p==Provider::Notion{notion_state(&desktop.host,&desktop.keys).unwrap_or_else(State::Failed)}else{before.clone()};break (state,false)}
                        }
                    }
                };
                if refresh
                    && (!automatic || saved)
                    && provider.documents()
                    && let Err(e) = files.refresh(&desktop.root, provider, &after)
                {
                    states.insert(provider, State::Failed(e));
                    let _ = out.send((provider, State::Failed(e), false));
                    continue;
                }
                if provider.documents()
                    && matches!(after, State::Connected { .. })
                    && after != before
                {
                    pending.retain(|(p, _)| *p != provider);
                    pending.extend(changes.borrow().jobs(provider, &after));
                }
                if !matches!(after, State::Connected { .. }) && !automatic {
                    pending.retain(|(p, _)| *p != provider);
                }
                if after != before && !matches!(after, State::Failed(_)) {
                    tried.retain(|(p, _), _| *p != provider);
                }
                if !automatic || !matches!(after, State::Failed(_)) {
                    states.insert(provider, after.clone());
                }
                let _ = out.send((provider, after, saved));
            }
        });
        Self {
            tx,
            rx,
            task,
            reports,
        }
    }
}

#[cfg(test)]
mod fixture;
