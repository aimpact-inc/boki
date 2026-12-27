//! Where the desktop window is, and the ways to somewhere else.

use byok_bot_collaboration::rules::Standing;
use nsh_core::element::LinkedSignal;
use nsh_core::prelude::*;

use crate::board::{Agent, Board, BoardAction, ChannelRow, Control, TopicRow};
use crate::store::{BokiState, BokiStore, DesktopTab};
use crate::ui::pane_btn;

/// The form open over the window.
#[derive(Clone, PartialEq, Eq)]
pub enum Editor {
    Bot(Option<Agent>),
    Channel(Option<ChannelRow>),
    /// A new chat with this bot.
    Thread(String),
    /// How much a topic may use.
    Limit(Box<TopicRow>),
}

#[derive(Copy, Clone)]
pub struct Nav {
    pub store: BokiStore,
    pub board: Memo<Board>,
    pub reports: super::reports::Desk,
    /// The channel and the topic shown in the main pane; none: home.
    pub channel: Signal<Option<String>>,
    pub topic: Signal<Option<String>>,
    /// The chats beside the main pane.
    pub inspect: Signal<bool>,
    pub browser: LinkedSignal<bool>,
    pub sidebar: Signal<bool>,
    pub searching: Signal<bool>,
    pub editor: Signal<Option<Editor>>,
    /// The bot being put away.
    pub leaving: Signal<Option<String>>,
    /// What is being written to a channel.
    pub draft: Signal<SharedString>,
    pub post_id: Signal<Option<String>>,
    pub tag: Signal<Option<String>>,
    pub archived: Signal<bool>,
}

impl Nav {
    pub fn open_channel(self, channel: Option<String>, topic: Option<String>) {
        self.channel.set(channel);
        self.topic.set(topic);
        self.draft.set(SharedString::default());
        self.post_id.set(None);
        self.tag.set(None);
        self.store.set_desktop_tab(DesktopTab::Team);
    }

    pub fn open_home(self) {
        self.open_channel(None, None);
    }

    pub fn open_topic(self, id: &str) {
        let channel = self.board.with_untracked(|b| {
            b.topics
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.channel_id.clone())
        });
        if let Some(channel) = channel {
            self.open_channel(Some(channel), Some(id.to_owned()));
        }
    }

    pub fn open_chat(self, id: &str) {
        self.store.select_thread(id);
        self.store.set_desktop_tab(DesktopTab::Chat);
    }

    /// The bot of the chat shown now.
    pub fn active(self) -> Option<Agent> {
        let thread = self.store.read(|s| s.active_thread_id.clone());
        self.board.with(|b| {
            b.agents
                .iter()
                .find(|a| {
                    a.main == thread.as_ref() || b.thread_bots.get(thread.as_ref()) == Some(&a.id)
                })
                .cloned()
        })
    }

    pub fn busy(self) -> bool {
        board_busy(self.store)
    }

    pub fn act(self, action: BoardAction) {
        self.store.board_action(action);
    }

    pub fn manage(self, control: Control) {
        self.act(BoardAction::Manage(control));
    }
}

/// Nothing may be changed on the board now.
pub fn board_busy(store: BokiStore) -> bool {
    store.read(|s| s.board_busy || s.maintenance_lock.blocks_mutations())
}

pub fn new_id(prefix: &str) -> Result<String, &'static str> {
    BokiState::alloc_id(prefix).map(|s| s.to_string())
}

/// The bots that are not put away.
pub fn bots(board: &Board) -> impl Iterator<Item = &Agent> {
    board
        .agents
        .iter()
        .filter(|a| a.standing != Standing::Archived)
}

/// The bots that take work now.
pub fn active_bots(board: &Board) -> impl Iterator<Item = &Agent> {
    board
        .agents
        .iter()
        .filter(|a| a.standing == Standing::Active)
}

pub fn bot_name(board: &Board, id: &str) -> SharedString {
    board
        .agents
        .iter()
        .find(|a| a.id == id)
        .map_or(id, |a| &a.name)
        .to_owned()
        .into()
}

/// Shows or hides the sidebar.
pub fn sidebar_btn(nav: Nav) -> impl IntoElement {
    let shown = nav.sidebar;
    pane_btn(
        "sidebar-toggle",
        "panel-left",
        "nav.sidebar",
        computed(|| false),
        move || shown.set(!shown.get_untracked()),
    )
}
