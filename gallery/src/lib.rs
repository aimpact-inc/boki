//! Boki's screens with made-up data and no computer behind them.
//!
//! `nsh run gallery` from the repository root. F2 shows the next scene (Shift+F2 the one before),
//! F3 turns light to dark and back, F4 goes through the languages, F6 through what can be the matter
//! with `hc` (Settings → General, and the last scene) and with GitHub (the Code scene). Drag the window
//! narrow for the phone. The board of the Code scene has a task in every state.

use std::collections::HashMap;

mod board;
#[cfg(target_os = "macos")]
mod delivery;
#[cfg(target_os = "macos")]
mod pull;
#[cfg(target_os = "macos")]
mod tasks;
mod usage;

#[cfg(target_os = "macos")]
use boki_app::code::install::{HcState, HcStore, Step, Trouble};
#[cfg(target_os = "macos")]
use boki_app::code::{CodeState, CodeStore, Link};
use boki_app::connectors::{Problem, Provider, State};
use boki_app::quota::{Quota, QuotaState};
use boki_app::shell::shell;
use boki_app::store::{
    AccountLoginUiState, AccountRecord, AgentModel, AgentState, ApprovalChoice, ApprovalTier,
    BokiState, BokiStore, DesktopTab, HostStopped, LiveStep, LocalAgent, Lookup,
    MaintenanceLockState, McpAllowlistEntry, McpLook, McpOwner, McpProblem, McpServerRecord,
    McpState, McpTool, MemoryView, MessageAuthor, MessageItem, MessageKey, MobileConnectionState,
    MobileScreen, NeedsYouReason, PairedPhone, PairingInfo, PendingApproval, PluginRecord,
    Progress, ProviderAccess, ProviderKeyState, ProviderPreset, ProviderRecord, ProviderRoute,
    RelayUiState, SkillRecord, StartHelp, ThreadKind, ThreadStatus, ThreadSummary, TodoItem,
    TurnId,
};
use boki_app::tasks::DependencyError;
use boki_app::ui::{ensure_boki_theme, window_title_bar};
use nsh_core::desktop::WindowAttributes;
use nsh_core::element::desktop::window as app_window;
use nsh_core::geometry::{Points, Size};
use nsh_core::i18n::set_locale;
use nsh_core::platform::{Appearance, Locale};
use nsh_core::prelude::*;

#[native_module("boki/gallery")]
fn native(registry: &mut Registry) {
    registry.register::<Gallery>();
}

const LOCALES: [&str; 3] = ["en", "zh-Hans", "zh-Hant"];

/// The scenes, in the order F2 shows them.
const SCENES: [fn(&mut BokiState); 27] = [
    |_| {},
    |s| s.side_thread_id = Some("trip".into()),
    |s| s.side_thread_id = Some("invoice".into()),
    |s| s.side_thread_id = Some("new".into()),
    // Files beside the draft, and a bot that remembers: its profile opens from the ⋯ menu.
    |s| {
        s.active_thread_id = "research".into();
        s.drafts
            .insert("research".into(), "Compare these with last month.".into());
        s.attached.insert(
            "research".into(),
            vec!["/desk/sales-may.csv".into(), "/desk/价格表.pdf".into()],
        );
        let note = |path: &str, words: &str| (path.to_owned(), words.to_owned());
        s.memory_view = Some(MemoryView {
            bot: "bot-research".into(),
            query: String::new(),
            result: Some(Ok(vec![
                note(
                    "MEMORY.md",
                    "## How Mira works\n\n- Short answers, figures first.\n- Reports go out on Mondays.\n- Prices are in euros, without tax.",
                ),
                note(
                    "notes/lisbon-partner.md",
                    "Signed in March. The first order came through Berlin.",
                ),
                note("notes/客户/周报格式.md", "先写结论，再写数字。"),
            ])),
        });
    },
    |s| {
        let mut first = BokiState::default();
        first.tray_ready = true;
        first.active_thread_id = "main".into();
        first.threads = vec![thread("main", "Main", "", ThreadStatus::Idle)];
        first.board = board::first();
        *s = first;
    },
    |s| s.desktop_tab = DesktopTab::General,
    |s| s.desktop_tab = DesktopTab::Accounts,
    |s| {
        s.desktop_tab = DesktopTab::Accounts;
        s.accounts = usage::states();
    },
    |s| {
        s.desktop_tab = DesktopTab::Accounts;
        s.account_login = AccountLoginUiState::Running {
            runtime: "claude".into(),
            account_id: None,
            url: Some("https://claude.ai/oauth/authorize?code=true".into()),
            user_code: Some("WXYZ-1234".into()),
            needs_code: true,
            code_submitted: false,
        };
    },
    |s| s.desktop_tab = DesktopTab::Providers,
    |s| s.desktop_tab = DesktopTab::Abilities,
    |s| s.desktop_tab = DesktopTab::Skills,
    |s| s.desktop_tab = DesktopTab::Plugins,
    |s| s.desktop_tab = DesktopTab::Mcp,
    |s| s.desktop_tab = DesktopTab::Connections,
    |s| s.desktop_tab = DesktopTab::Messaging,
    |s| s.desktop_tab = DesktopTab::Remote,
    |s| s.desktop_tab = DesktopTab::Automation,
    |s| s.desktop_tab = DesktopTab::Updates,
    |s| {
        s.desktop_tab = DesktopTab::Updates;
        s.maintenance_lock = MaintenanceLockState::ReadyForHandover {
            version: "0.2.0".into(),
        };
    },
    |s| {
        s.maintenance_lock = MaintenanceLockState::Failed {
            message: "The update didn’t go through. You still have the version you had, with everything in it.".into(),
        };
    },
    |s| {
        *s = stopped(
            "This copy of Boki needs your OK to use its key in the keychain. When your Mac asks, choose Always Allow. Your bots and chats are safe.",
            StartHelp::AllowKeys,
        )
    },
    |s| {
        *s = stopped(
            "An update stopped halfway and some of Boki’s files are missing. Install Boki again. Your bots and chats are still here.",
            StartHelp::Quit,
        )
    },
    |s| *s = BokiState::new_mobile_unpaired(),
    #[cfg(target_os = "macos")]
    |s| s.desktop_tab = DesktopTab::Code,
    #[cfg(not(target_os = "macos"))]
    |_| {},
    // The same page without a connection, see `coding`.
    #[cfg(target_os = "macos")]
    |s| s.desktop_tab = DesktopTab::Code,
    #[cfg(not(target_os = "macos"))]
    |_| {},
];

#[component]
pub fn Gallery() -> impl IntoElement {
    ensure_boki_theme();
    let scene = signal(0usize);
    let dark = signal(false);
    let locale = signal(0usize);
    #[cfg(target_os = "macos")]
    let hc = signal(0usize);
    #[cfg(target_os = "macos")]
    on_key("f6", move |_| {
        hc.set((hc.get_untracked() + 1) % hc_states().len())
    });
    let step = move |by: usize| scene.set((scene.get_untracked() + by) % SCENES.len());
    on_key("f2", move |_| step(1));
    on_key("shift+f2", move |_| step(SCENES.len() - 1));
    on_key("f3", move |_| {
        dark.set(!dark.get_untracked());
        set_color_scheme(if dark.get_untracked() {
            Appearance::Dark
        } else {
            Appearance::Light
        });
    });
    on_key("f4", move |_| {
        locale.set((locale.get_untracked() + 1) % LOCALES.len());
        set_locale(Locale::parse(LOCALES[locale.get_untracked()]));
    });
    let mut attributes = WindowAttributes::default();
    attributes.title_bar = Some(window_title_bar());
    app_window()
        .id("main")
        .attributes(attributes)
        .title("Boki Gallery")
        .default_size(Size::new(Points(1200.0), Points(780.0)))
        .content(move || {
            view().flex_1().child(dynamic(move || {
                let at = scene.get();
                #[cfg(target_os = "macos")]
                let (state_of_hc, link, lacks) = hc_states().swap_remove(hc.get());
                untracked(move || {
                    let mut state = full();
                    SCENES[at](&mut state);
                    let store = BokiStore::new_with_state(state);
                    store.progress.set(progress());
                    provide_context(store);
                    #[cfg(target_os = "macos")]
                    {
                        store.attach_backend(std::rc::Rc::new(tasks::Tasks));
                        let last = at + 1 == SCENES.len();
                        provide_context(
                            coding(if last && link == Link::Ready {
                                Link::Down
                            } else {
                                link
                            })
                            .lacking(lacks),
                        );
                        provide_context(HcStore::new(state_of_hc));
                    }
                    shell().into_element()
                })
            }))
        })
}

fn stopped(why: &'static str, help: StartHelp) -> BokiState {
    BokiState {
        host_stopped: Some(HostStopped {
            why: why.into(),
            help,
            trying: false,
        }),
        ..BokiState::default()
    }
}

fn thread(id: &str, title: &str, subtitle: &str, status: ThreadStatus) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned().into(),
        title: title.to_owned().into(),
        subtitle: subtitle.to_owned().into(),
        kind: if ["main", "research", "writer"].contains(&id) {
            ThreadKind::Main
        } else {
            ThreadKind::Task
        },
        status,
        needs_you_reason: (status == ThreadStatus::NeedsYou)
            .then_some(NeedsYouReason::ToolApproval),
        review_seq: 1,
        unread: status == ThreadStatus::ReadyForReview,
        active_turn_id: matches!(status, ThreadStatus::Working | ThreadStatus::NeedsYou)
            .then(|| TurnId::new(format!("turn-{id}"))),
        runtime_label: "claude".into(),
        tool_gate_supported: true,
    }
}

fn messages(thread: &str, said: &[(MessageAuthor, &str)]) -> Vec<MessageItem> {
    said.iter()
        .enumerate()
        .map(|(at, (author, text))| MessageItem {
            key: MessageKey::new(format!("{thread}-{at}")),
            thread_id: thread.to_owned().into(),
            request_key: None,
            turn_id: None,
            author: *author,
            text: (*text).to_owned().into(),
            delivery_note: None,
            entry_animated: true,
            coalesced: false,
        })
        .collect()
}

fn account(id: &str, name: &str, detail: &str, quota: QuotaState) -> AccountRecord {
    let runtime = detail.split(" · ").next().unwrap_or_default().to_owned();
    AccountRecord {
        id: id.to_owned().into(),
        runtime: runtime.into(),
        display_name: name.to_owned().into(),
        active: id != "side",
        paused: false,
        verification_required: quota.last.as_ref().is_some_and(Quota::needs_sign_in),
        look_again: false,
        is_default: id == "default",
        host_state: detail.to_owned().into(),
        supports_login: true,
        supports_quota_probe: true,
        quota,
    }
}

fn progress() -> Progress {
    let turn = TurnId::new("turn-main");
    Progress {
        live_steps: vec![LiveStep {
            seq: 1,
            turn_id: turn.clone(),
            summary: "Reading “Budget 2026”".into(),
            detail: None,
        }],
        todos_by_turn: HashMap::from([(
            turn,
            (0..4)
                .map(|at| TodoItem {
                    id: format!("todo-{at}").into(),
                    label: "Step".into(),
                    done: at < 2,
                })
                .collect(),
        )]),
    }
}

fn full() -> BokiState {
    use MessageAuthor::{Assistant, Owner, System};
    let choice = |id: &str, approve, desktop_only| ApprovalChoice {
        id: id.to_owned().into(),
        label: id.to_owned().into(),
        approve,
        desktop_only,
    };
    let skill = |name: &str, about: &str| SkillRecord {
        id: name.to_owned().into(),
        name: name.to_owned().into(),
        description: about.to_owned().into(),
        files: 3,
        digest: "0f3a".into(),
        enabled: true,
        scope: SharedString::default(),
    };
    let server = |id: &str, owner| McpServerRecord {
        id: id.to_owned().into(),
        name: id.to_owned().into(),
        url: format!("https://{id}.example/mcp").into(),
        owner,
        auth_summary: "bearer".into(),
        has_secret: true,
        enabled: true,
        always_allow_desktop_only: false,
        transport_note: SharedString::default(),
    };
    let tool = |name: &str, about: &str| McpTool {
        name: name.to_owned().into(),
        about: about.to_owned().into(),
    };
    let mut state = BokiState {
        tray_ready: true,
        board: board::full(),
        active_thread_id: "main".into(),
        threads: vec![
            thread("main", "Main", "", ThreadStatus::Working),
            thread("research", "Main", "", ThreadStatus::Idle),
            thread("writer", "Main", "", ThreadStatus::Idle),
            thread("trip", "Book the Lisbon trip", "", ThreadStatus::NeedsYou),
            thread(
                "invoice",
                "Chase the March invoices",
                "Three reminders are drafted.",
                ThreadStatus::ReadyForReview,
            ),
            thread(
                "notes",
                "周会纪要整理成行动项",
                "已经发到群里了。",
                ThreadStatus::Idle,
            ),
            thread(
                "report",
                "Quarterly report",
                "This account’s limit is used up until 18:00.",
                ThreadStatus::Failed,
            ),
            thread("new", "New idea", "", ThreadStatus::Idle),
        ],
        messages: [
            messages(
                "main",
                &[
                    (Owner, "What’s on my plate this week?"),
                    (
                        Assistant,
                        "Two things need you before Wednesday:\n\n1. The Lisbon hotel wants a decision on dates.\n2. Mira is waiting for your notes on the budget.\n\nEverything else can wait until Friday. Shall I block an hour tomorrow morning for the budget?",
                    ),
                    (Owner, "Yes, 9 to 10. And draft the notes for Mira."),
                ],
            ),
            messages(
                "trip",
                &[
                    (Owner, "Find a hotel near Alfama, 12 to 15 May, under €180."),
                    (
                        Assistant,
                        "Casa do Miradouro has a room at €164 a night with free cancellation. I can hold it for you.",
                    ),
                    (Owner, "Hold it."),
                ],
            ),
            messages(
                "invoice",
                &[
                    (Owner, "Who still owes us for March?"),
                    (System, "Allowed: Read “Invoices 2026”"),
                    (
                        Assistant,
                        "Three customers. I drafted a short reminder for each; the oldest is 21 days late.",
                    ),
                ],
            ),
        ]
        .concat()
        .into(),
        pending_approvals: HashMap::from([(
            "trip".into(),
            PendingApproval {
                approval_id: "approval-1".into(),
                attempt_id: "attempt-1".into(),
                turn_id: TurnId::new("turn-trip"),
                tier: ApprovalTier::ToolGate,
                reason: NeedsYouReason::ToolApproval,
                actor: "Boki".into(),
                target: "Hold a room at Casa do Miradouro, 12–15 May, €492".into(),
                impact: SharedString::default(),
                tool_name: None,
                choices: vec![
                    choice("approve-once", true, false),
                    choice("reject", false, false),
                    choice("always-allow", true, true),
                ],
                allow_always_on_desktop: true,
            },
        )]),
        supported_account_runtimes: vec!["claude".into(), "codex".into()],
        accounts: vec![
            account(
                "default",
                "",
                "claude · system default profile",
                usage::told(),
            ),
            account(
                "work",
                "Work",
                "claude · mira@example.com",
                QuotaState::default(),
            ),
            account(
                "side",
                "Side project",
                "codex · hello@example.com",
                usage::signed_out(),
            ),
        ],
        providers: [
            ("work", "claude-sonnet-4-5", "https://api.anthropic.com", ProviderKeyState::Stored),
            ("home-server", "qwen3-32b", "https://llm.home.example/v1", ProviderKeyState::NotNeeded),
            ("backup", "gpt-4.1", "https://api.openai.com/v1", ProviderKeyState::Missing),
        ]
        .map(|(name, model, url, key_state)| ProviderRecord {
            profile_hash: format!("gallery-{name}").into(),
            id: name.into(),
            name: name.into(),
            protocol: "openai-chat".into(),
            base_url: url.into(),
            model: model.into(),
            key_state,
            enabled: true,
            answer_limit: None,
        })
        .to_vec(),
        provider_presets: Lookup::Ready(
            [
                ("Northwind AI", None, ProviderAccess::Api),
                ("Example Cloud Model Studio", None, ProviderAccess::Api),
                ("示例开放平台", None, ProviderAccess::Api),
                ("Northwind Coding Plan", Some("coding"), ProviderAccess::Api),
                ("Relay on this Mac", None, ProviderAccess::Gateway),
                ("Shelf", None, ProviderAccess::Local),
            ]
            .map(|(name, plan, access)| ProviderPreset {
                vendor: "example".into(),
                plan: plan.map(Into::into),
                name: name.into(),
                access,
                routes: vec![ProviderRoute {
                    protocol: "openai-chat",
                    base_url: "https://models.example/v1".into(),
                }],
            })
            .to_vec(),
        ),
        agents: [
            ("claude", "2.1.358 (Claude Code)", AgentState::Ready, false),
            ("codex", "codex-cli 0.180.0", AgentState::SignedOut, false),
            ("opencode", "2.6.7", AgentState::Ready, true),
        ]
        .map(|(id, version, state, never_asks)| LocalAgent {
            id: id.into(),
            version: Some(version.into()),
            state,
            subscribed: state == AgentState::Ready && !never_asks,
            never_asks,
            can_only_read: !never_asks,
            effort: !never_asks,
            allowed: false,
            can_resume: true,
            models: match id {
                "claude" => ["Opus 5.6", "Fable 5.2", "Sonnet 5.6", "Haiku 5.5"].as_slice(),
                _ => &[],
            }
            .iter()
            .map(|name| AgentModel {
                id: name.to_lowercase().replace(' ', "-"),
                name: (*name).into(),
                efforts: ["low", "medium", "high", "xhigh", "max"]
                    .map(Into::into)
                    .to_vec(),
                default_effort: None,
                is_default: *name == "Opus 5.6",
            })
            .collect(),
        })
        .to_vec(),
        skills: vec![
            skill("daily-summary", "Sums up the day’s messages and what is left to do"),
            skill("meeting-notes", "Turns a transcript into decisions and next steps"),
            skill("周报", "把一周的进展整理成一页"),
        ],
        plugins: vec![PluginRecord {
            id: "calendar".into(),
            name: "calendar".into(),
            enabled: true,
            version: "1.2.0".into(),
            skill_count: 2,
            mcp_count: 1,
            diagnostics: Vec::new(),
        }],
        mcp_servers: vec![
            server("docs", McpOwner::User),
            server("issues", McpOwner::User),
            server("agenda", McpOwner::Plugin("calendar".into())),
            server("notion", McpOwner::App),
        ],
        mcp_looks: [
            (
                "docs",
                McpState::Ready(vec![
                    tool("search_docs", "Finds pages by their words, newest first."),
                    tool(
                        "read_page",
                        "Reads one page with its comments. Long pages come in parts; pass the cursor of the last answer to get the next one, and ask for the outline first when only a section matters.",
                    ),
                    tool("更新页面", "把一段文字写进页面"),
                    tool("list_spaces", ""),
                ]),
            ),
            ("issues", McpState::Failed(McpProblem::SignIn)),
            ("agenda", McpState::Failed(McpProblem::Unreachable)),
            ("notion", McpState::Checking),
        ]
        .into_iter()
        .zip(0..)
        .map(|((id, state), ticket)| {
            let url = server(id, McpOwner::User).url;
            (id.into(), McpLook { url, ticket, state })
        })
        .collect(),
        connections: [
            (
                Provider::Notion,
                State::Connected {
                    account: "Notion".into(),
                    profile: "1".into(),
                },
            ),
            (Provider::Feishu, State::Expired),
            (Provider::DingTalk, State::Failed(Problem::Missing)),
        ]
        .into(),
        mcp_allowlist: vec![McpAllowlistEntry {
            server_url: "https://docs.example/mcp".into(),
            tool_name: "search_docs".into(),
        }],
        host_port_count: 1,
        relay_url: "https://relay.example".into(),
        relay_enabled: true,
        relay_state: RelayUiState::Connected {
            room_url: "https://relay.example/r/1".into(),
        },
        pairing: PairingInfo {
            listener_enabled: true,
            bind_addr: "127.0.0.1:49152".into(),
            tunnel_url: SharedString::default(),
            pairing_uri: Some(
                format!("byok-remote://v1/pair?example={}", "gallery".repeat(24)).into(),
            ),
            qr_expires_in_secs: 600,
            rate_limited_count: 0,
        },
        paired_phones: ["Mira’s iPhone", "Pixel 9"]
            .map(|name| PairedPhone {
                phone_id: name.into(),
                device_name: name.into(),
                paired_at: SharedString::default(),
                last_seen: SharedString::default(),
                revoked: name == "Pixel 9",
            })
            .to_vec(),
        mobile_connection: MobileConnectionState::Ready,
        mobile_route_label: Some("Relay".into()),
        has_saved_mobile_pairing: true,
        mobile_screen: MobileScreen::Chat,
        ..BokiState::default()
    };
    for t in &state.threads {
        if let Some(info) = state.board.thread_info.get_mut(t.id.as_ref()) {
            info.title = t.title.to_string();
        }
    }
    state
}

/// `hc` as it can be, in the order F6 shows it.
#[cfg(target_os = "macos")]
fn hc_states() -> Vec<(HcState, Link, Option<DependencyError>)> {
    let none = |step| HcState {
        step,
        copy: true,
        ..HcState::default()
    };
    let some = |step, version: &str| HcState {
        version: Some(version.into()),
        ..none(step)
    };
    let mut states: Vec<_> = [
        (some(Step::Installed, "0.1.23"), Link::Down),
        (none(Step::Missing), Link::Down),
        (
            HcState {
                step: Step::Missing,
                ..HcState::default()
            },
            Link::Down,
        ),
        (none(Step::Unknown), Link::Down),
        (
            HcState {
                step: Step::Unknown,
                ..HcState::default()
            },
            Link::Down,
        ),
        (
            HcState {
                broken: Some("/Users/may/.local/bin/herdr-core".into()),
                ..none(Step::Broken)
            },
            Link::Down,
        ),
        (none(Step::Elsewhere), Link::Down),
        (none(Step::Looking), Link::Connecting),
        (none(Step::Installing), Link::Down),
        (some(Step::Starting, "0.1.23"), Link::Down),
        (some(Step::Installed, "0.1.23"), Link::Connecting),
        (some(Step::Installed, "0.0.9"), Link::Outdated),
        (
            HcState {
                managed: true,
                ..some(Step::Installed, "0.0.9")
            },
            Link::Outdated,
        ),
        (none(Step::Failed(Trouble::Damaged)), Link::Down),
        (none(Step::Failed(Trouble::NotInstalled)), Link::Down),
        (
            some(Step::Failed(Trouble::NotStarted), "0.1.23"),
            Link::Down,
        ),
    ]
    .into_iter()
    .map(|(state, link)| (state, link, None))
    .collect();
    // What works, and then the same without GitHub.
    let works = |lacks| (some(Step::Installed, "0.1.23"), Link::Ready, lacks);
    states.insert(0, works(None));
    states.insert(1, works(Some(DependencyError::GhOffline)));
    states
}

/// Coding agents in every state, in more projects than the filter has room for, two of them of one
/// name, and in a worktree; or, with `BOKI_HC_SOCKET`, the ones that run there, to try a terminal
/// without a Host. With another `link` than a ready one there is none of them.
#[cfg(target_os = "macos")]
fn coding(link: Link) -> CodeStore {
    if link != Link::Ready {
        return CodeStore::new(CodeState {
            link,
            ..CodeState::default()
        });
    }
    if let Some(socket) = boki_app::code::socket() {
        return CodeStore::follow(socket);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_millis() as u64;
    let copy = worktree();
    let terminals: Vec<_> = [
        (
            "/work/shop/web",
            "claude-code",
            "working",
            "Fix the checkout form",
        ),
        (
            "/work/shop/web",
            "codex",
            "blocked",
            "Move the tests to the new runner",
        ),
        ("/work/shop/web", "claude-code", "done", "价格表的单位"),
        ("/work/blog/web", "pi", "idle", ""),
        (
            "/work/notes",
            "antigravity",
            "error",
            "Import the old notes",
        ),
        ("/work/notes", "codex", "thinking", "A state from tomorrow"),
        (
            copy.as_str(),
            "claude-code",
            "working",
            "Write the importer",
        ),
        (copy.as_str(), "codex", "done", "Review the importer"),
        (
            "/work/atlas",
            "claude-code",
            "working",
            "Draw the map in tiles",
        ),
        ("/work/atlas", "codex", "idle", "Name the layers"),
        (
            "/work/weather",
            "claude-code",
            "blocked",
            "把预报换成新的接口",
        ),
        (
            "/work/weather",
            "codex",
            "working",
            "Cache the forecasts by region and by hour",
        ),
        (
            "/work/translations-and-glossary",
            "pi",
            "working",
            "Sort the glossary",
        ),
        (
            "/work/website",
            "claude-code",
            "done",
            "Write the release notes",
        ),
    ]
    .into_iter()
    .zip(1_u64..)
    .map(|((folder, app, state, title), n)| {
        serde_json::from_value(serde_json::json!({
            "address": format!("t{n}"), "state": "live", "cwd": folder, "created_ms": n,
            "title": title, "status": {"app": app, "state": state},
            "status_ms": now - n * 7 * 60_000,
        }))
        .expect("a terminal")
    })
    .collect();
    CodeStore::new(CodeState::ready(&terminals))
}

/// A linked worktree, as far as the list looks at one.
#[cfg(target_os = "macos")]
fn worktree() -> String {
    use std::fs;
    let root = std::env::temp_dir().join("boki-gallery");
    let (own, copy) = (
        root.join("ledger/.git/worktrees/ledger-importer"),
        root.join("ledger-importer"),
    );
    fs::create_dir_all(&own).expect("a repository");
    fs::create_dir_all(&copy).expect("a worktree");
    fs::write(own.join("commondir"), "../..").expect("its repository");
    fs::write(copy.join(".git"), format!("gitdir: {}", own.display())).expect("its link");
    copy.to_string_lossy().into_owned()
}
