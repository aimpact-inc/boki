//! The desktop conversation.

use nsh_core::prelude::*;

use crate::conversation::{ChatIds, Conversation};
use crate::store::{BokiStore, MaintenanceLockState};
use crate::ui::{ComposerIds, hairline, notice, say, tr};

const IDS: ChatIds = ChatIds {
    messages: "desktop-message-list",
    approval: "desktop-approval-bar",
    approve_once: "desktop-approve-once",
    reject: "desktop-approve-reject",
    always_allow: "desktop-approve-always-allow",
    choice: "desktop-approve-choice",
    progress: "desktop-todo-progress",
    runtime: "desktop-runtime-chip",
    composer: ComposerIds {
        input: "desktop-composer-input",
        send: "desktop-send-btn",
        stop: "desktop-cancel-turn-btn",
    },
};

pub fn chat_view(store: BokiStore) -> impl IntoElement {
    let locked = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    let chat = Conversation::new(store, IDS, false, locked);
    // Before there is a thread, a reason why there is none.
    let trouble = computed(move || {
        store.read(|s| {
            s.threads
                .is_empty()
                .then(|| s.last_notice.clone())
                .flatten()
        })
    });
    view()
        .test_id("desktop-chat-view")
        .flex_1()
        .child(
            view()
                .app_class("min-h-16 flex-row items-center px-6 py-1")
                .child(chat.header()),
        )
        .child(hairline())
        .child(chat.messages())
        .child(
            view()
                .app_class("w-full max-w-3xl self-center gap-3 px-6 pb-5")
                .child(when(
                    move || trouble.with(Option::is_some),
                    move || {
                        notice(
                            "desktop-start-trouble",
                            "triangle-alert",
                            true,
                            move || trouble.with(|t| t.as_deref().map(say).unwrap_or_default()),
                            view(),
                        )
                    },
                ))
                .child(when(
                    move || {
                        store
                            .read(|s| !matches!(s.maintenance_lock, MaintenanceLockState::Unlocked))
                    },
                    move || {
                        notice(
                            "desktop-maintenance-banner",
                            "download",
                            false,
                            move || {
                                tr(if locked.get() {
                                    "chat.locked"
                                } else {
                                    "about.failed"
                                })
                            },
                            view(),
                        )
                    },
                ))
                .child(view().child(chat.attention()).child(chat.composer())),
        )
}
