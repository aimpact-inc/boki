//! What the owner is told of: a system notification where a bot needs them or has finished while
//! they are elsewhere, and what counts as read once they look at the chat.

use std::collections::HashMap;

use byok_bot_collaboration::rules::{OutboxItem, Subject};
use nsh_core::element::desktop::current_window;
use nsh_core::element::{
    close_notification, next_notification_press, request_notification_permission, show_notification,
};
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;

use super::home::entry_words;
use super::nav::{Beside, Nav};
use crate::store::{BokiStore, DesktopTab};
use crate::ui::tr;

/// The entry that the notification of each conversation tells of.
type Told = Stored<HashMap<String, Subject>>;

#[derive(Clone, Copy)]
struct Notices {
    told: Told,
    /// Whether the owner has the window in front.
    here: Memo<bool>,
    /// The conversation of the notification they pressed, until it opens.
    pressed: Signal<Option<String>>,
    /// Counts what came while they had the window in front.
    came: Signal<u64>,
}

/// Runs in the content of the main window, which stays there while the window is hidden. A
/// notification has the id of its conversation, so that a press finds it in a later run too.
pub fn install(store: BokiStore) {
    let window = current_window();
    let told: Told = stored(HashMap::new());
    let pressed = signal(None);
    let came = signal(0);
    let here = {
        let window = window.clone();
        computed(move || window.state().is_some_and(|w| w.visible && w.focused))
    };
    provide_context(Notices {
        told,
        here,
        pressed,
        came,
    });

    // An effect ends what it started when it runs again; a notification may still wait then for
    // the owner to allow it.
    let owner = Owner::current();
    let changed = computed(move || store.read(|s| !s.inbox_changes.is_empty()));
    effect(move || {
        if !changed.get() {
            return;
        }
        untracked(|| {
            let mut changes = Vec::new();
            store.update(|s| changes = std::mem::take(&mut s.inbox_changes));
            for item in changes {
                let thread = item.thread.to_string();
                if !item.state.is_open() {
                    if told.with(|t| t.get(&thread) == Some(&item.subject)) {
                        told.with(|t| t.remove(&thread));
                        close_notification(thread);
                    }
                } else if here.get() {
                    came.update(|n| *n += 1);
                } else {
                    told.with(|t| t.insert(thread, item.subject.clone()));
                    owner.run(|| spawn(tell(store, told, item)));
                }
            }
        });
    });

    spawn(async move {
        loop {
            pressed.set(Some(next_notification_press().await.id));
            window.focus();
        }
    });
}

/// Opens what the owner pressed. A chat they look at is read, and its notification goes.
pub(super) fn follow(nav: Nav) {
    let Some(Notices {
        told,
        here,
        pressed,
        came,
    }) = use_context::<Notices>()
    else {
        return;
    };
    let store = nav.store;
    // A press can start Boki, before its conversations are there.
    let ready = computed(move || store.read(|s| s.tray_ready));
    effect(move || {
        if ready.get()
            && let Some(thread) = pressed.get()
        {
            untracked(|| {
                nav.open_chat(&thread);
                pressed.set(None);
            });
        }
    });

    let shown = computed(move || {
        if !here.get() || !ready.get() {
            return Vec::new();
        }
        let main = store
            .read(|s| (s.desktop_tab == DesktopTab::Chat).then(|| s.active_thread_id.to_string()));
        let side = (nav.panel_shown() && nav.beside() == Some(Beside::Chat))
            .then(|| nav.side_chat())
            .flatten()
            .map(|id| id.to_string());
        main.into_iter().chain(side).collect()
    });
    let updating = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    effect(move || {
        came.get();
        let shown = shown.get();
        if !shown.is_empty() && !updating.get() {
            untracked(|| store.read_chats(shown));
        }
    });
    effect(move || {
        for thread in shown.get() {
            told.with(|t| t.remove(&thread));
            close_notification(thread);
        }
    });
}

async fn tell(store: BokiStore, told: Told, item: OutboxItem) {
    if request_notification_permission().await != NotificationPermission::Granted {
        return;
    }
    let thread = item.thread.to_string();
    // It can be settled, seen or followed by another while the owner is asked for the permission.
    if told.with(|t| t.get(&thread) != Some(&item.subject)) {
        return;
    }
    let (title, kind) = store.read(|s| entry_words(s, &item));
    show_notification(Notification::new(
        thread,
        title.to_string(),
        tr(kind).to_string(),
    ))
    .await;
}
