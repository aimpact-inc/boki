//! Code mode: the coding agents that already run in `hc`, the user's own terminals.
//!
//! Nothing here is Boki's: it keeps no copy, writes no record of it, and never passes it on to a
//! phone. See `docs/adr/0005-code-mode-boundary.md`.

use herdr_client as hc;
pub mod install;
mod place;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use nsh_core::prelude::*;
use tokio::sync::{Notify, watch};

use crate::store::{BokiStore, DesktopTab, ThreadStatus};
use crate::tasks::{CoreSocket, DependencyError};
use hc::{Event, Fault, Foreground, Status, Terminal};
use place::Place;

/// Changes that come together are read together.
const SETTLE: Duration = Duration::from_millis(150);
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    #[default]
    Connecting,
    Ready,
    Down,
    Outdated,
}

/// What a session is to the user. Every count and every list of Code mode goes by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// It cannot go on without the user.
    NeedsYou,
    /// It stopped before it was done.
    Failed,
    /// It has a result that the user has not looked at.
    Result,
    Working,
    /// In a state that Boki does not know, so it may need the user.
    Unknown,
    /// Quiet, or looked at.
    Other,
}

impl Class {
    /// Of a state as [`CodeStore::status`] tells it.
    pub(crate) fn of(status: Option<ThreadStatus>) -> Self {
        match status {
            Some(ThreadStatus::NeedsYou) => Self::NeedsYou,
            Some(ThreadStatus::Failed) => Self::Failed,
            Some(ThreadStatus::ReadyForReview) => Self::Result,
            Some(ThreadStatus::Working) => Self::Working,
            Some(_) => Self::Other,
            None => Self::Unknown,
        }
    }

    /// Whether it counts as waiting for the user. A result can be looked at any time, and what is
    /// not known is no more than a guess, so they do not.
    pub const fn waits(self) -> bool {
        matches!(self, Self::NeedsYou | Self::Failed)
    }
}

/// Which terminal a session is in. `hc` can give the address of an ended one to another.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Id {
    pub address: String,
    pub(crate) created: u64,
}

/// One coding agent at work in a terminal on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: Id,
    pub agent: String,
    /// What it says it is about; empty while it says nothing.
    pub title: String,
    pub place: Place,
    /// None: a word that Boki does not know.
    pub status: Option<ThreadStatus>,
    /// When the status last changed.
    pub since: u64,
}

impl Session {
    /// None for what is not an agent of this computer.
    fn of(terminal: &Terminal) -> Option<Self> {
        // `machine/t7` runs on another one.
        if terminal.state != "live" || terminal.address.contains('/') {
            return None;
        }
        let status = terminal.status.as_ref()?;
        let app = status.app.as_deref().filter(|app| !app.is_empty())?;
        Some(Self {
            id: Id {
                address: terminal.address.clone(),
                created: terminal.created_ms,
            },
            agent: agent_name(app),
            // Agents put a spinner in front.
            title: terminal
                .title
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim_end()
                .to_owned(),
            place: Place::of(
                terminal
                    .foreground
                    .as_ref()
                    .map_or(&terminal.cwd, |f| &f.cwd),
            ),
            status: match status.state.as_str() {
                "idle" => Some(ThreadStatus::Idle),
                "working" => Some(ThreadStatus::Working),
                "blocked" => Some(ThreadStatus::NeedsYou),
                "done" => Some(ThreadStatus::ReadyForReview),
                "error" => Some(ThreadStatus::Failed),
                _ => None,
            },
            since: terminal.status_ms.unwrap_or_default(),
        })
    }

    fn waits(&self) -> bool {
        Class::of(self.status).waits()
    }

    pub fn name(&self) -> &str {
        if self.title.is_empty() {
            &self.agent
        } else {
            &self.title
        }
    }
}

fn agent_name(app: &str) -> String {
    match app {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "pi" => "Pi",
        other => other,
    }
    .to_owned()
}

/// One row of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The linked worktree that all of `sessions` share; None for a row of one session.
    pub copy: Option<String>,
    pub sessions: Vec<Session>,
}

impl Row {
    pub fn key(&self) -> String {
        self.copy
            .as_ref()
            .unwrap_or(&self.sessions[0].id.address)
            .clone()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeState {
    pub link: Link,
    /// By project, and in a project the oldest first.
    pub sessions: Vec<Session>,
    /// The id of the core that told them.
    pub core: String,
}

impl CodeState {
    pub fn ready(terminals: &[Terminal]) -> Self {
        let mut sessions: Vec<_> = terminals.iter().filter_map(Session::of).collect();
        sessions.sort_by(|a, b| {
            (&a.place.project, a.id.created, &a.id.address).cmp(&(
                &b.place.project,
                b.id.created,
                &b.id.address,
            ))
        });
        Self {
            link: Link::Ready,
            sessions,
            core: String::new(),
        }
    }

    pub fn session(&self, id: &Id) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == *id)
    }

    /// Every project that has a session.
    pub fn projects(&self) -> Vec<String> {
        let mut paths: Vec<_> = self
            .sessions
            .iter()
            .map(|s| s.place.project.clone())
            .collect();
        paths.dedup();
        paths
    }

    /// Whether something in `project` waits for the user.
    pub fn waits_in(&self, project: &str) -> bool {
        self.sessions
            .iter()
            .any(|s| s.waits() && s.place.project == project)
    }

    /// The sessions in `project` that do not wait for the user. Those that share a linked worktree work on the same
    /// thing, so they share a row.
    pub fn rows(&self, project: &str) -> Vec<Row> {
        let mut rows: Vec<Row> = Vec::new();
        for session in &self.sessions {
            if session.waits() || session.place.project != project {
                continue;
            }
            let copy = session.place.copy.clone();
            match rows
                .iter_mut()
                .find(|row| copy.is_some() && row.copy == copy)
            {
                Some(row) => row.sessions.push(session.clone()),
                None => rows.push(Row {
                    copy,
                    sessions: vec![session.clone()],
                }),
            }
        }
        for row in &mut rows {
            if row.sessions.len() == 1 {
                row.copy = None;
            }
        }
        rows
    }

    /// The shortest name of `project` that no other project here has.
    pub fn project_name(&self, project: &str) -> String {
        let others: Vec<_> = self
            .sessions
            .iter()
            .map(|s| s.place.project.as_str())
            .filter(|other| *other != project)
            .collect();
        let depth = project.split('/').count();
        let parts = (1..depth)
            .find(|n| {
                others
                    .iter()
                    .all(|other| last(other, *n) != last(project, *n))
            })
            .unwrap_or(depth);
        last(project, parts)
    }
}

/// The last `parts` of a path.
pub fn last(path: &str, parts: usize) -> String {
    let all: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
    match all.get(all.len().saturating_sub(parts)..) {
        Some(end) if !end.is_empty() => end.join("/"),
        _ => path.to_owned(),
    }
}

/// Where the `hc` of a test listens.
///
/// Without a data directory Boki is a headless test, which must not find the user's own terminals: it
/// sees some only when told where they are. `HC_SOCKET` does not tell it, because `hc` sets that one
/// in every terminal it starts, also in one that runs the tests.
pub fn socket() -> Option<PathBuf> {
    let socket = PathBuf::from(std::env::var_os("BOKI_HC_SOCKET").filter(|v| !v.is_empty())?);
    socket.parent()?.is_dir().then_some(socket)
}

/// Keeps `state` at what runs in the `hc` behind `socket`, until nobody looks.
async fn follow(socket: PathBuf, state: watch::Sender<CodeState>, again: Arc<Notify>) {
    let mut wait = FIRST_WAIT;
    loop {
        let fault = tokio::select! {
            () = state.closed() => return,
            fault = read(&socket, &state, &mut wait) => fault,
        };
        state.send_replace(CodeState {
            link: if fault == Fault::Outdated {
                Link::Outdated
            } else {
                Link::Down
            },
            ..CodeState::default()
        });
        tokio::select! {
            () = state.closed() => return,
            () = again.notified() => wait = FIRST_WAIT,
            () = tokio::time::sleep(wait) => wait = (wait * 2).min(LONGEST_WAIT),
        }
    }
}

async fn read(socket: &Path, state: &watch::Sender<CodeState>, wait: &mut Duration) -> Fault {
    let publish = |terminals: &[Terminal], core: &str| {
        let next = CodeState {
            core: core.to_owned(),
            ..CodeState::ready(terminals)
        };
        state.send_if_modified(|now| {
            let new = *now != next;
            *now = next;
            new
        });
    };
    loop {
        let (mut terminals, mut events) = match hc::subscribe(socket).await {
            Ok(subscribed) => subscribed,
            Err(fault) => return fault,
        };
        *wait = FIRST_WAIT;
        publish(&terminals, events.core_id());
        loop {
            let event = match events.next().await {
                Ok(event) => event,
                Err(fault) => return fault,
            };
            match apply(&mut terminals, event) {
                Some(true) => publish(&terminals, events.core_id()),
                Some(false) => {}
                // A new subscription starts from a whole snapshot.
                None => break,
            }
        }
        tokio::time::sleep(SETTLE).await;
    }
}

/// Whether the event changed something; none when only a snapshot can tell what is there now.
fn apply(terminals: &mut [Terminal], event: Event) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Said {
        status: Option<Status>,
        status_ms: Option<u64>,
    }
    #[derive(serde::Deserialize)]
    struct Titled {
        title: String,
    }
    match event.kind.as_str() {
        // `turn` repeats the state that `status` told.
        "turn" | "size" | "doc" | "keep" => return Some(false),
        _ => {}
    }
    let terminal = terminals.iter_mut().find(|t| t.address == event.terminal)?;
    match event.kind.as_str() {
        "status" => {
            let said: Said = serde_json::from_value(event.data).ok()?;
            terminal.status = said.status;
            terminal.status_ms = said.status_ms;
        }
        "title" => {
            let Titled { title } = serde_json::from_value(event.data).ok()?;
            terminal.title = title;
        }
        "foreground" => {
            terminal.foreground = serde_json::from_value::<Option<Foreground>>(event.data).ok()?;
        }
        _ => return None,
    }
    Some(true)
}

/// The way to one core. A session is only good at the socket that its list came from, so neither is
/// ever changed.
struct Wire {
    socket: PathBuf,
    state: watch::Receiver<CodeState>,
    again: Arc<Notify>,
}

/// Code mode as the window shows it. Only in memory.
#[derive(Clone, Copy)]
pub struct CodeStore {
    state: Signal<CodeState>,
    /// The session in the main pane; the Inbox while there is none.
    selected: Signal<Option<Id>>,
    /// The session that was opened last, until the Inbox shows again.
    opened: Stored<Option<Id>>,
    /// How far the Inbox was scrolled.
    pub scrolled: Stored<Point<Points>>,
    /// The project that the lists are narrowed to.
    project: Signal<Option<String>>,
    /// The worktrees whose sessions are shown one by one.
    pub open: Signal<Vec<String>>,
    /// The projects of which the sidebar shows the name alone.
    pub folded: Signal<Vec<String>>,
    /// The Inbox shows what is in progress one by one.
    pub progress: Signal<bool>,
    /// The results the user has looked at: when each came.
    seen: Signal<HashMap<Id, u64>>,
    /// Where Boki's own side was left.
    left: Signal<DesktopTab>,
    /// Code mode was shown last, so settings go back to it.
    last: Signal<bool>,
    wire: Stored<Option<Rc<Wire>>>,
    access: Signal<AccessCapture>,
    retry_access: Stored<Option<Arc<Notify>>>,
}

/// Last successful Host verification remains useful when a later check fails.
type AccessCapture = (Option<DependencyError>, Option<u64>, u64);

impl CodeStore {
    /// One that stays as it is.
    pub fn new(state: CodeState) -> Self {
        Self {
            state: signal(state),
            selected: signal(None),
            opened: stored(None),
            scrolled: stored(Point::default()),
            project: signal(None),
            open: signal(Vec::new()),
            folded: signal(Vec::new()),
            progress: signal(false),
            seen: signal(HashMap::new()),
            left: signal(DesktopTab::Chat),
            last: signal(false),
            wire: stored(None),
            access: signal((None, None, 0)),
            retry_access: stored(None),
        }
    }

    /// One that follows the `hc` behind `socket` for as long as the owner lives.
    pub fn follow_with_access(
        socket: impl Into<CoreSocket>,
        mut access: watch::Receiver<Option<DependencyError>>,
    ) -> Self {
        let store = Self::observe(socket.into());
        store.access.set((*access.borrow_and_update(), None, 0));
        spawn(async move {
            while access.changed().await.is_ok() {
                store.access.set((*access.borrow_and_update(), None, 0));
            }
        });
        store
    }

    /// The same with what the Host lacks, for a page without a Host.
    pub fn lacking(self, what: Option<DependencyError>) -> Self {
        self.access.set((what, None, 0));
        self
    }

    /// What the Host lacks for tasks; none once hc and GitHub are both ready.
    pub fn lacks(self) -> Option<DependencyError> {
        self.access.with(|(reason, ..)| *reason)
    }

    pub(crate) fn last_confirmed(self) -> Option<u64> {
        self.access.with(|(_, checked, _)| *checked)
    }

    pub(crate) fn identity(self) -> u64 {
        self.access.with(|access| access.2)
    }

    /// Standalone viewer used by the isolated gallery.
    pub fn follow(socket: PathBuf) -> Self {
        let (feed, code) = AccessFeed::open(socket.into());
        let deps = crate::tasks::Dependencies::new(Some(feed.socket()), "gh".into());
        spawn(async move {
            let _monitor = background(async move {
                let _watch = feed.monitor(deps);
                std::future::pending::<()>().await;
            });
            std::future::pending::<()>().await;
        });
        code
    }

    /// One that connects once the socket is settled, and stays with it.
    fn observe(mut socket: CoreSocket) -> Self {
        let store = Self::new(CodeState::default());
        spawn(async move {
            let Some(socket) = socket.settled().await else {
                return;
            };
            let (tell, mut state) = watch::channel(CodeState::default());
            let again = Arc::new(Notify::new());
            store.wire.replace(Some(Rc::new(Wire {
                socket: socket.clone(),
                state: state.clone(),
                again: again.clone(),
            })));
            // The task ends once every receiver is gone.
            let _task = background(follow(socket, tell, again));
            while state.changed().await.is_ok() {
                let next = state.borrow_and_update().clone();
                let came = next.link == Link::Ready
                    && store.state.with_untracked(|s| s.link != Link::Ready);
                store.state.set(next);
                // The Host may have looked while nothing answered.
                if came {
                    store.check_access();
                }
            }
        });
        store
    }

    pub fn read<R>(self, f: impl FnOnce(&CodeState) -> R) -> R {
        self.state.with(f)
    }

    /// The session in the main pane.
    pub fn selected(self) -> Option<Id> {
        self.selected.get()
    }

    pub fn is_selected(self, session: &Session) -> bool {
        self.selected.with(|at| at.as_ref() == Some(&session.id))
    }

    /// The user chose `session`: the only way to a terminal.
    pub fn choose(self, id: Id) {
        self.opened.replace(Some(id.clone()));
        self.selected.set(Some(id));
    }

    pub fn to_inbox(self) {
        self.selected.set(None);
    }

    /// The project that the lists are narrowed to.
    pub fn project(self) -> Option<String> {
        self.project.get()
    }

    /// Narrows the lists to `project`. That is not a way back, so the Inbox starts at its top.
    pub fn narrow(self, project: Option<String>) {
        self.scrolled.replace(Point::default());
        self.opened.replace(None);
        self.project.set(project);
    }

    /// Shows the Inbox of `project`.
    pub fn to_project(self, project: String) {
        self.narrow(Some(project));
        self.to_inbox();
    }

    /// The session that the user comes back from, told once.
    pub fn back_from(self) -> Option<Id> {
        self.opened.replace(None)
    }

    /// The state of a session, quiet once its result was looked at.
    pub fn status(self, session: &Session) -> Option<ThreadStatus> {
        let looked = session.status == Some(ThreadStatus::ReadyForReview)
            && self
                .seen
                .with(|seen| seen.get(&session.id) == Some(&session.since));
        if looked {
            Some(ThreadStatus::Idle)
        } else {
            session.status
        }
    }

    /// What sessions that share a row are doing: the one that needs the user most tells.
    pub fn status_of_all(self, sessions: &[Session]) -> Option<ThreadStatus> {
        sessions
            .iter()
            .map(|s| self.status(s))
            .min_by_key(|status| match Class::of(*status) {
                Class::NeedsYou => 0,
                Class::Failed => 1,
                Class::Working => 2,
                Class::Result => 3,
                Class::Unknown => 4,
                Class::Other => 5,
            })
            .flatten()
    }

    /// Whether the lists show what is in the project of `session`.
    fn shows(self, session: &Session) -> bool {
        self.project
            .with(|only| only.as_ref().is_none_or(|p| *p == session.place.project))
    }

    /// The sessions of `class` in the project at hand, the longest wait first.
    pub fn of_class(self, class: Class) -> Vec<Session> {
        let mut all: Vec<_> = self.read(|s| {
            s.sessions
                .iter()
                .filter(|s| Class::of(self.status(s)) == class && self.shows(s))
                .cloned()
                .collect()
        });
        all.sort_by_key(|s: &Session| s.since);
        all
    }

    /// The projects whose other sessions the sidebar lists. A folded one keeps its name there when
    /// all of its sessions wait, or it could not say that they do.
    pub fn groups(self) -> Vec<String> {
        let mut projects = self.read(CodeState::projects);
        projects.retain(|p| {
            self.project
                .with(|only| only.as_ref().is_none_or(|o| o == p))
                && (self.folded.with(|f| f.contains(p)) || self.read(|s| !s.rows(p).is_empty()))
        });
        projects
    }

    /// How many sessions wait for the user, in every project. None: nobody can tell now, which is
    /// not the same as zero.
    pub fn waiting(self) -> Option<usize> {
        self.read(|s| {
            (s.link == Link::Ready).then(|| s.sessions.iter().filter(|s| s.waits()).count())
        })
    }

    /// How many of [`Self::waiting`] are not in the project at hand.
    pub fn waiting_elsewhere(self) -> usize {
        self.read(|s| {
            s.sessions
                .iter()
                .filter(|s| s.waits() && !self.shows(s))
                .count()
        })
    }

    /// Whether this view is still backed by the same live subscription and selection.
    pub(crate) fn still_viewing(self, id: &Id, core: &str) -> bool {
        self.viewed_status_ms(id, core).is_some()
    }

    fn viewed_status_ms(self, id: &Id, core: &str) -> Option<u64> {
        if self.selected.get_untracked().as_ref() != Some(id) {
            return None;
        }
        let wire = self.wire.get()?;
        let state = wire.state.borrow();
        if state.link != Link::Ready || state.core != core {
            return None;
        }
        state.session(id).map(|listed| listed.since)
    }

    /// The shown version comes from the attach snapshot. The subscription may learn it later.
    pub(crate) fn saw_result(self, id: &Id, core: &str, version: u64) {
        if self
            .viewed_status_ms(id, core)
            .is_some_and(|listed| listed <= version)
            && !self
                .seen
                .with_untracked(|seen| seen.get(id).is_some_and(|seen| *seen >= version))
        {
            self.seen.update(|seen| {
                seen.insert(id.clone(), version);
            });
        }
    }

    /// Remembers which side of Boki `tab` is on.
    pub fn visit(self, tab: DesktopTab) {
        if tab == DesktopTab::Code {
            self.last.set(true);
        } else if !tab.in_settings() {
            self.last.set(false);
            self.left.set(tab);
        }
    }

    /// Goes to the other side, to where it was left.
    pub fn switch(self, store: BokiStore, code: bool) {
        store.set_desktop_tab(if code {
            DesktopTab::Code
        } else {
            self.left.get_untracked()
        });
    }

    pub fn was_last(self) -> bool {
        self.last.get_untracked()
    }

    fn check_access(self) {
        self.retry_access.with(|retry| {
            if let Some(retry) = retry {
                retry.notify_one();
            }
        });
    }

    pub fn try_again(self) {
        self.check_access();
        if let Some(wire) = self.wire.get()
            && self.state.with_untracked(|s| s.link != Link::Ready)
        {
            self.state.update(|s| s.link = Link::Connecting);
            wire.again.notify_one();
        }
    }

    /// The socket and the core that lists the session, and a wait for it to be there; none once Code
    /// mode has ended.
    pub(crate) async fn running(self, id: &Id) -> Option<(PathBuf, String)> {
        let wire = self.wire.get()?;
        let mut state = wire.state.clone();
        let listed = state.wait_for(|s| s.session(id).is_some()).await.ok()?;
        Some((wire.socket.clone(), listed.core.clone()))
    }
}

/// A single Host readiness feed for the whole window, including keyboard entry.
#[derive(Clone)]
pub(crate) struct AccessFeed {
    tx: watch::Sender<AccessCapture>,
    retry: Arc<Notify>,
    socket: CoreSocket,
}

pub(crate) struct Monitor(tokio::task::JoinHandle<()>, watch::Sender<AccessCapture>);

impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.abort();
        self.1
            .send_modify(|(reason, ..)| *reason = Some(DependencyError::Checking));
    }
}

impl AccessFeed {
    pub(crate) fn open(socket: CoreSocket) -> (Self, CodeStore) {
        let (tx, mut rx) = watch::channel((Some(DependencyError::Checking), None, 0));
        let code = CodeStore::observe(socket.clone());
        code.access.set(*rx.borrow_and_update());
        spawn(async move {
            while rx.changed().await.is_ok() {
                code.access.set(*rx.borrow_and_update());
            }
        });
        let retry = Arc::new(Notify::new());
        code.retry_access.replace(Some(retry.clone()));
        (Self { tx, retry, socket }, code)
    }

    /// The Host gets the same one as the list.
    pub(crate) fn socket(&self) -> CoreSocket {
        self.socket.clone()
    }

    pub(crate) fn monitor(self, dependencies: crate::tasks::Dependencies) -> Monitor {
        use crate::tasks::CodeAccess;
        let mut state = dependencies.subscribe();
        let reset = self.tx.clone();
        let mut socket = self.socket;
        let handle = tokio::spawn(async move {
            // Until then nobody can tell, and `Checking` stands.
            if socket.settled().await.is_none() {
                return;
            }
            let mut refresh = tokio::time::interval(Duration::from_secs(45));
            refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _=self.tx.closed()=>break,
                    _=refresh.tick()=>{dependencies.refresh().await;}
                    _=self.retry.notified()=>{dependencies.refresh().await;}
                    result=state.changed()=>if result.is_err(){break},
                }
                let (reason, checked, identity) = match &*state.borrow_and_update() {
                    CodeAccess::Checking => (Some(DependencyError::Checking), None, 0),
                    CodeAccess::Unavailable(error) => (Some(*error), None, 0),
                    CodeAccess::Ready(ready) => (None, Some(ready.checked_at), ready.identity),
                };
                self.tx.send_if_modified(|old| {
                    let next = (reason, checked.or(old.1), identity);
                    if *old == next {
                        false
                    } else {
                        *old = next;
                        true
                    }
                });
            }
        });
        Monitor(handle, reset)
    }
}
