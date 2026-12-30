//! Where the desktop window is, and the ways to somewhere else.

use byok_bot_collaboration::rules::Standing;
use nsh_core::element::LinkedSignal;
use nsh_core::prelude::*;

use crate::board::{Agent, Board, BoardAction, ChannelRow, Control, TopicRow};
use crate::store::{BokiState, BokiStore, DesktopTab};
use crate::ui::pane_btn;

/// The least width, in points, for the sidebar, a page and the panel side by side.
const THREE_PANES: f32 = 976.0;

/// The form open over the window.
#[derive(Clone, PartialEq, Eq)]
pub enum Editor {
    /// A new bot. One that is there is changed in its profile.
    Bot,
    Channel(Option<ChannelRow>),
    /// A new chat with this bot.
    Thread(String),
    /// How much a topic may use.
    Limit(Box<TopicRow>),
}

/// The parts of a bot's profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProfileTab {
    #[default]
    Persona,
    Tools,
    Memory,
}

impl ProfileTab {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Persona => "persona",
            Self::Tools => "tools",
            Self::Memory => "memory",
        }
    }

    pub fn named(id: &str) -> Self {
        [Self::Tools, Self::Memory]
            .into_iter()
            .find(|tab| tab.id() == id)
            .unwrap_or_default()
    }
}

/// What stands beside the main pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    Reports,
    Browser,
    Profile,
    /// The other chats of the bot at hand.
    Chats,
    /// One chat, with a message box of its own.
    Chat,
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
    /// The profile of the bot at hand, open at one of its parts.
    pub profile: LinkedSignal<Option<ProfileTab>>,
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
    /// Only where `hc` is on this computer.
    #[cfg(target_os = "macos")]
    pub code: Option<crate::code::CodeStore>,
    #[cfg(target_os = "macos")]
    pub tasks: super::tasks::Desk,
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

    /// Opens a chat: a bot's main one in the main pane, any other on the right of it.
    pub fn open_chat(self, id: &str) {
        if crate::managed::owns(id) {
            return;
        }
        let main = self
            .store
            .read_untracked(|s| s.main_of(id).map(str::to_owned))
            .filter(|main| main != id);
        self.store.select_thread(main.as_deref().unwrap_or(id));
        self.store.set_desktop_tab(DesktopTab::Chat);
        if main.is_some() {
            self.close_panel();
            self.store
                .update(|s| s.side_thread_id = Some(id.to_owned().into()));
            self.inspect.set(true);
        }
    }

    /// The chat on the right: beside a topic, the main one of the bot at hand; beside a bot's main
    /// chat, the one opened last if it is that bot's.
    pub fn side_chat(self) -> Option<SharedString> {
        let in_topic = self.topic.with(Option::is_some);
        self.store.read(|s| {
            if s.desktop_tab == DesktopTab::Team {
                return in_topic.then(|| s.active_thread_id.clone());
            }
            let side = s.side_thread_id.as_ref()?;
            (*side != s.active_thread_id && s.main_of(side) == Some(&s.active_thread_id))
                .then(|| side.clone())
        })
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

    pub fn beside(self) -> Option<Beside> {
        if self.reports.visible() {
            Some(Beside::Reports)
        } else if self.browser.get() {
            Some(Beside::Browser)
        } else if self.profile.get().is_some() {
            Some(Beside::Profile)
        } else if !self.inspect.get() {
            None
        } else if self.side_chat().is_some() {
            Some(Beside::Chat)
        } else {
            Some(Beside::Chats)
        }
    }

    /// Over what stands on the right, which is there again once the profile closes.
    pub fn open_profile(self, tab: ProfileTab) {
        self.reports.hide();
        self.browser.set(false);
        self.profile.set(Some(tab));
    }

    /// Something shows on the right; settings have nothing there.
    pub fn panel_shown(self) -> bool {
        self.store
            .read(|s| matches!(s.desktop_tab, DesktopTab::Chat | DesktopTab::Team))
            && self.beside().is_some()
    }

    /// In a narrow window the sidebar gives its place to the panel.
    pub fn sidebar_shown(self) -> bool {
        self.sidebar.get() && !(self.panel_shown() && window().width.0 < THREE_PANES)
    }

    pub fn toggle_sidebar(self) {
        if untracked(|| self.sidebar_shown()) {
            self.sidebar.set(false);
            return;
        }
        self.sidebar.set(true);
        if !untracked(|| self.sidebar_shown()) {
            self.close_panel();
        }
    }

    fn close_panel(self) {
        self.reports.hide();
        self.browser.set(false);
        self.profile.set(None);
        self.inspect.set(false);
    }

    /// Shows the chats of the bot at hand on the right, or puts away what is there.
    fn toggle_panel(self) {
        if untracked(|| self.panel_shown()) {
            self.close_panel();
            return;
        }
        if let Some(chat) = untracked(|| self.chat_beside()) {
            self.store.select_thread(&chat);
        }
        self.inspect.set(true);
    }

    /// The chat to change to before the panel opens: beside a topic, one that works on it.
    fn chat_beside(self) -> Option<String> {
        let now = self.store.read(|s| s.active_thread_id.clone());
        let topic = self
            .store
            .read(|s| s.desktop_tab == DesktopTab::Team)
            .then(|| self.topic.get())
            .flatten();
        let bot = self.active();
        self.board.with(|b| {
            let topic = topic.and_then(|id| b.topics.iter().find(|t| t.id == id));
            match topic {
                Some(t) => {
                    let on_it = b.agents.iter().any(|a| {
                        a.main == now.as_ref()
                            && t.workers.iter().any(|w| w.bot_id.as_str() == a.id)
                    });
                    if on_it {
                        return None;
                    }
                    let lead = t.lead_bot_id.as_str();
                    b.agents.iter().find(|a| a.id == lead)
                }
                None if bot.is_some() => None,
                None => active_bots(b).next(),
            }
            .map(|a| a.main.clone())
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
    pane_btn(
        "sidebar-toggle",
        "panel-left",
        "nav.sidebar",
        computed(|| false),
        move || nav.toggle_sidebar(),
    )
}

/// Shows or hides the panel on the right, whatever it holds. Last in every bar.
pub fn panel_btn(nav: Nav) -> impl IntoElement {
    let any_bot = computed(move || nav.board.with(|b| bots(b).next().is_some()));
    when(
        move || any_bot.get(),
        move || {
            pane_btn(
                "inspector-toggle",
                "panel-right",
                "nav.panel",
                computed(move || nav.panel_shown()),
                move || nav.toggle_panel(),
            )
        },
    )
}
