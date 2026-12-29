//! Boki Corgi 4-state task indicator implementing `brand/boki/manifest.json` and
//! `brand/boki/README.md` strictly:
//!
//! - `idle`: `product/idle/loop.webp` (4.0s, 80 frames loop, static frame `000`).
//! - `working`: `product/working/loop.webp` (0.8s, 16 frames loop, static frame `000`; NEVER
//!   during `waiting`/queued).
//! - `needs-you`: `product/needs-you/frames/{000..021}.png` (1.1s single-shot, holds
//!   `static.png` / frame `021` and stops timer; only for `question`, `card`, or `tool_approval`).
//! - `ready-for-review`: `product/ready-for-review/frames/{000..031}.png` (1.6s single-shot,
//!   holds `static.png` / frame `031` and stops timer; non-main threads only, deduped by
//!   `(thread_id, review_seq)`, NEVER auto-marks read/accepted/closed).
//! - `20 fps` (`50 ms` per frame), monotonic clock `floor(elapsed_ms / 50)`, skipping expired
//!   frames, stopping timer on task switch / unmount / once-hold completion, and never restarting
//!   on session refresh.
//! - When `reduce_motion()` is `true`, always shows `static.png` with zero frame timer.
//! - Decorative image is hidden from screen readers; readable status text carries semantics.

use std::collections::HashSet;
use std::time::Duration;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use nsh_core::time::{Instant, now};

use crate::store::{NeedsYouReason, ThreadKind, ThreadStatus};
use crate::ui::nav::{peer_face, still_face};
use crate::ui::{status_glyph, thread_look, tr};

include!(concat!(env!("OUT_DIR"), "/corgi_assets.rs"));

/// Playback rate from `brand/boki/manifest.json`.
pub const CORGI_FPS: u32 = 20;
/// Frame duration in milliseconds (`1000 / 20 = 50ms`) from `brand/boki/manifest.json`.
pub const CORGI_FRAME_MS: u64 = 50;
/// Recommended logical display size (48-64 pt per `brand/boki/README.md`).
pub const CORGI_DISPLAY_PT: f32 = 56.0;
/// Its size over a conversation, where it has to fit in a [`crate::ui::bar`].
const CORGI_BAR_PT: f32 = 48.0;

/// Playback mode for a Corgi state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorgiPlaybackMode {
    /// Loops `loop.webp` continuously while active and motion is enabled.
    Loop,
    /// Plays PNG frame sequence once, then holds `static.png` (`poster_frame`) and stops timer.
    OnceHold,
}

/// The four Boki Corgi product-level task indicator states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorgiState {
    Idle,
    Working,
    NeedsYou,
    ReadyForReview,
}

impl CorgiState {
    /// Total frame count from `brand/boki/manifest.json`.
    pub const fn frame_count(self) -> u32 {
        match self {
            Self::Idle => 80,
            Self::Working => 16,
            Self::NeedsYou => 22,
            Self::ReadyForReview => 32,
        }
    }

    /// Total duration in milliseconds from `brand/boki/manifest.json`.
    pub const fn duration_ms(self) -> u64 {
        match self {
            Self::Idle => 4000,
            Self::Working => 800,
            Self::NeedsYou => 1100,
            Self::ReadyForReview => 1600,
        }
    }

    /// Playback mode (`Loop` vs `OnceHold`).
    pub const fn mode(self) -> CorgiPlaybackMode {
        match self {
            Self::Idle | Self::Working => CorgiPlaybackMode::Loop,
            Self::NeedsYou | Self::ReadyForReview => CorgiPlaybackMode::OnceHold,
        }
    }

    /// Static fallback frame index from `brand/boki/manifest.json`.
    pub const fn poster_frame(self) -> u32 {
        match self {
            Self::Idle | Self::Working => 0,
            Self::NeedsYou => 21,
            Self::ReadyForReview => 31,
        }
    }

    /// Canonical state slug matching `brand/boki/manifest.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::NeedsYou => "needs-you",
            Self::ReadyForReview => "ready-for-review",
        }
    }

    /// Static fallback PNG relative path from repo root.
    pub const fn static_asset(self) -> &'static str {
        match self {
            Self::Idle => "brand/boki/product/idle/static.png",
            Self::Working => "brand/boki/product/working/static.png",
            Self::NeedsYou => "brand/boki/product/needs-you/static.png",
            Self::ReadyForReview => "brand/boki/product/ready-for-review/static.png",
        }
    }

    /// Animated loop WebP path for looping states.
    pub const fn loop_asset(self) -> Option<&'static str> {
        match self {
            Self::Idle => Some("brand/boki/product/idle/loop.webp"),
            Self::Working => Some("brand/boki/product/working/loop.webp"),
            Self::NeedsYou | Self::ReadyForReview => None,
        }
    }

    /// Resolves the asset path for a specific frame index.
    pub fn frame_asset(self, frame_index: u32) -> String {
        let clamped = frame_index.min(self.frame_count() - 1);
        match self {
            Self::Idle => "brand/boki/product/idle/loop.webp".to_owned(),
            Self::Working => "brand/boki/product/working/loop.webp".to_owned(),
            Self::NeedsYou => format!("brand/boki/product/needs-you/frames/{clamped:03}.png"),
            Self::ReadyForReview => {
                format!("brand/boki/product/ready-for-review/frames/{clamped:03}.png")
            }
        }
    }
}

/// Deduplication registry for `ready-for-review` animations keyed by `(thread_id, review_seq)`.
///
/// Ensures re-renders and session refreshes never replay the same review completion animation and
/// that finishing playback never mutates read/accepted/closed status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDedup {
    played: HashSet<(String, u64)>,
}

impl ReviewDedup {
    /// Returns `true` if `(thread_id, review_seq)` has not yet triggered its one-shot animation,
    /// recording it immediately when `record` is `true`.
    pub fn should_play(&mut self, thread_id: &str, review_seq: u64, record: bool) -> bool {
        let key = (thread_id.to_owned(), review_seq);
        if self.played.contains(&key) {
            return false;
        }
        if record {
            self.played.insert(key);
        }
        true
    }

    /// Checks whether `(thread_id, review_seq)` has already played without mutating state.
    pub fn has_played(&self, thread_id: &str, review_seq: u64) -> bool {
        self.played.contains(&(thread_id.to_owned(), review_seq))
    }
}

/// Thread inputs controlling whether and which Corgi animation state should display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorgiInput {
    pub thread_id: SharedString,
    pub kind: ThreadKind,
    pub status: ThreadStatus,
    pub needs_you_reason: Option<NeedsYouReason>,
    pub review_seq: u64,
}

/// Determines the Corgi product indicator state for the open thread.
///
/// Rules enforced here (`brand/boki/README.md`):
/// - `waiting` (queued/delegated) NEVER triggers `working`.
/// - `needs-you` ONLY triggers for `Question`, `Card`, or `ToolApproval`.
/// - `ready-for-review` ONLY triggers on non-main threads (`ThreadKind::Task`), never `resolved`.
/// - `offline`, `failed`, `blocked` return `None` so existing status alerts carry the message.
pub fn resolve_corgi_state(input: &CorgiInput) -> Option<CorgiState> {
    match input.status {
        ThreadStatus::Idle => Some(CorgiState::Idle),
        ThreadStatus::Working => Some(CorgiState::Working),
        ThreadStatus::NeedsYou => match input.needs_you_reason {
            Some(
                NeedsYouReason::Question | NeedsYouReason::Card | NeedsYouReason::ToolApproval,
            ) => Some(CorgiState::NeedsYou),
            None => None,
        },
        ThreadStatus::ReadyForReview => match input.kind {
            ThreadKind::Task => Some(CorgiState::ReadyForReview),
            ThreadKind::Main => None,
        },
        ThreadStatus::Waiting
        | ThreadStatus::Resolved
        | ThreadStatus::Failed
        | ThreadStatus::Blocked
        | ThreadStatus::Offline => None,
    }
}

/// Key uniquely identifying one playback session. Session refreshes that keep this key identical
/// do NOT restart the animation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlaybackKey {
    pub thread_id: SharedString,
    pub state: CorgiState,
    pub review_seq: u64,
}

impl PlaybackKey {
    pub fn from_input(input: &CorgiInput, state: CorgiState) -> Self {
        let review_seq = if state == CorgiState::ReadyForReview {
            input.review_seq
        } else {
            0
        };
        Self {
            thread_id: input.thread_id.clone(),
            state,
            review_seq,
        }
    }
}

/// Pure monotonic frame advancement state for a single Corgi playback instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorgiFrameState {
    pub key: PlaybackKey,
    pub frame: u32,
    pub asset_path: String,
    pub holding_static: bool,
    pub timer_active: bool,
}

impl CorgiFrameState {
    /// Computes the exact state for `elapsed_ms` on a monotonic clock (`floor(elapsed_ms / 50)`).
    ///
    /// Expired frames are skipped automatically because the frame index is computed straight from
    /// total monotonic elapsed time instead of incrementing a counter by `+1`.
    pub fn at_elapsed(
        key: PlaybackKey,
        elapsed_ms: u64,
        reduce_motion: bool,
        already_completed_review: bool,
    ) -> Self {
        let state = key.state;
        if reduce_motion {
            return Self {
                key,
                frame: state.poster_frame(),
                asset_path: state.static_asset().to_owned(),
                holding_static: true,
                timer_active: false,
            };
        }
        if state == CorgiState::ReadyForReview && already_completed_review {
            return Self {
                key,
                frame: state.poster_frame(),
                asset_path: state.static_asset().to_owned(),
                holding_static: true,
                timer_active: false,
            };
        }

        let raw_step = elapsed_ms / CORGI_FRAME_MS;
        let total = u64::from(state.frame_count());
        match state.mode() {
            CorgiPlaybackMode::Loop => {
                let frame = (raw_step % total) as u32;
                Self {
                    key,
                    frame,
                    asset_path: state.frame_asset(frame),
                    holding_static: false,
                    timer_active: true,
                }
            }
            CorgiPlaybackMode::OnceHold => {
                if raw_step >= total {
                    Self {
                        key,
                        frame: state.poster_frame(),
                        asset_path: state.static_asset().to_owned(),
                        holding_static: true,
                        timer_active: false,
                    }
                } else {
                    let frame = raw_step as u32;
                    Self {
                        key,
                        frame,
                        asset_path: state.frame_asset(frame),
                        holding_static: false,
                        timer_active: true,
                    }
                }
            }
        }
    }
}

/// Parses a canonical thread status slug back into [`ThreadStatus`].
pub fn parse_thread_status(slug: &str) -> ThreadStatus {
    match slug {
        "idle" => ThreadStatus::Idle,
        "waiting" => ThreadStatus::Waiting,
        "working" => ThreadStatus::Working,
        "needs_you" => ThreadStatus::NeedsYou,
        "ready_for_review" => ThreadStatus::ReadyForReview,
        "resolved" => ThreadStatus::Resolved,
        "failed" => ThreadStatus::Failed,
        "blocked" => ThreadStatus::Blocked,
        _ => ThreadStatus::Offline,
    }
}

/// Parses an optional `needs_you` reason slug.
pub fn parse_needs_you_reason(slug: Option<&str>) -> Option<NeedsYouReason> {
    match slug {
        Some("question") => Some(NeedsYouReason::Question),
        Some("card") => Some(NeedsYouReason::Card),
        Some("tool_approval") => Some(NeedsYouReason::ToolApproval),
        _ => None,
    }
}

/// Canonical slug for [`ThreadStatus`] passed across component props.
pub const fn thread_status_slug(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "idle",
        ThreadStatus::Waiting => "waiting",
        ThreadStatus::Working => "working",
        ThreadStatus::NeedsYou => "needs_you",
        ThreadStatus::ReadyForReview => "ready_for_review",
        ThreadStatus::Resolved => "resolved",
        ThreadStatus::Failed => "failed",
        ThreadStatus::Blocked => "blocked",
        ThreadStatus::Offline => "offline",
    }
}

/// Canonical slug for [`NeedsYouReason`] passed across component props.
pub const fn needs_you_reason_slug(reason: NeedsYouReason) -> &'static str {
    match reason {
        NeedsYouReason::Question => "question",
        NeedsYouReason::Card => "card",
        NeedsYouReason::ToolApproval => "tool_approval",
    }
}

/// Props for [`CorgiIndicator`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct CorgiIndicatorProps {
    pub thread_id: Prop<SharedString>,
    /// The bot the thread belongs to. Boki's stickers stand for the default bot only.
    #[prop(default)]
    pub bot: Prop<SharedString>,
    #[prop(default)]
    pub is_main: Prop<bool>,
    #[prop(default)]
    pub status: Prop<SharedString>,
    pub needs_you_reason: Prop<Option<SharedString>>,
    #[prop(default)]
    pub review_seq: Prop<u64>,
    #[prop(default)]
    pub status_text: Prop<SharedString>,
    /// An idle chat can show the larger greeting in the message area instead.
    #[prop(default)]
    pub greeting: Prop<bool>,
}

/// Selects the active frame for [`CorgiIndicator`], ignoring ticks from superseded effect
/// generations so switching `A -> B -> A` mid-animation never resurrects `A`'s stale frame.
pub fn select_display_frame(
    current_gen: u64,
    ticked: Option<&(u64, CorgiFrameState)>,
    key: PlaybackKey,
    reduce_motion: bool,
    already_played: bool,
) -> CorgiFrameState {
    if !reduce_motion
        && let Some((tick_gen, tick)) = ticked
        && *tick_gen == current_gen
        && tick.key == key
    {
        return tick.clone();
    }
    CorgiFrameState::at_elapsed(key, 0, reduce_motion, already_played)
}

/// Product-level Boki Corgi task indicator displaying the mascot animation (or static fallback)
/// paired with readable, accessible status text.
#[component]
pub fn CorgiIndicator(props: CorgiIndicatorProps) -> impl IntoElement {
    let dedup = stored(ReviewDedup::default());
    let started_at = stored(None::<Instant>);
    let generation = stored(0u64);
    // Written solely inside the interval callback — never inside `effect`. Tagged with the effect
    // generation so switching `A -> B -> A` mid-animation never resurrects `A`'s stale frame.
    let ticked_frame = signal(None::<(u64, CorgiFrameState)>);

    let peer = peer_face(computed(move || props.bot.get()));

    let playback_key = computed(move || {
        if peer.with(Option::is_some) {
            return None;
        }
        let current = CorgiInput {
            thread_id: props.thread_id.get(),
            kind: if props.is_main.get() {
                ThreadKind::Main
            } else {
                ThreadKind::Task
            },
            status: parse_thread_status(&props.status.get()),
            needs_you_reason: props
                .needs_you_reason
                .with(|r| parse_needs_you_reason(r.as_deref())),
            review_seq: props.review_seq.get(),
        };
        resolve_corgi_state(&current).map(|state| PlaybackKey::from_input(&current, state))
    });

    let view_state = computed(move || {
        let next_key = playback_key.get()?;
        let reduce = reduce_motion();
        let already_played = if next_key.state == CorgiState::ReadyForReview {
            dedup.with(|d| d.has_played(&next_key.thread_id, next_key.review_seq))
        } else {
            false
        };
        let current_gen = generation.with(|g| *g);
        Some(ticked_frame.with(|tick| {
            select_display_frame(current_gen, tick.as_ref(), next_key, reduce, already_played)
        }))
    });

    // `effect` only reruns when `playback_key` (with `PartialEq`) or `reduce_motion` changes, so
    // session refreshes never restart playback. The `set_interval` handle is owned by this effect
    // run and automatically cancelled on task switch, reduce-motion toggle, or unmount.
    effect(move || {
        let run_gen = generation.with(|g| {
            *g = g.wrapping_add(1);
            *g
        });
        let Some(next_key) = playback_key.get() else {
            started_at.replace(None);
            return;
        };
        if reduce_motion() {
            started_at.replace(None);
            return;
        }
        let already_played = if next_key.state == CorgiState::ReadyForReview {
            dedup.with(|d| !d.should_play(&next_key.thread_id, next_key.review_seq, true))
        } else {
            false
        };
        started_at.replace(Some(now()));
        let initial = CorgiFrameState::at_elapsed(next_key.clone(), 0, false, already_played);
        if initial.timer_active && next_key.state.mode() == CorgiPlaybackMode::OnceHold {
            let tick_key = next_key;
            let timer_slot = std::rc::Rc::new(std::cell::RefCell::new(None::<Spawned<()>>));
            let timer_slot_cb = std::rc::Rc::clone(&timer_slot);
            let handle = set_interval(Duration::from_millis(CORGI_FRAME_MS), move || {
                if generation.try_with(|g| *g) != Some(run_gen) {
                    return;
                }
                let Some(start) = started_at.try_with(|s| *s).flatten() else {
                    return;
                };
                let elapsed_ms = now().duration_since(start).as_millis() as u64;
                let frame_state = CorgiFrameState::at_elapsed(
                    tick_key.clone(),
                    elapsed_ms,
                    reduce_motion(),
                    false,
                );
                let done = !frame_state.timer_active;
                let _ = ticked_frame.try_set(Some((run_gen, frame_state)));
                if done && let Some(h) = timer_slot_cb.borrow_mut().take() {
                    h.cancel();
                }
            });
            *timer_slot.borrow_mut() = Some(handle);
        }
    });

    let look = move || thread_look(parse_thread_status(&props.status.get()));

    view()
        .test_id("boki-corgi-header")
        .min_w(px(0.0))
        .flex_1()
        .flex_row()
        .items_center()
        .gap_3()
        .child(dynamic(move || {
            peer.get().filter(|_| !props.greeting.get()).map(|family| {
                still_face(family, CORGI_BAR_PT).test_id(&format!("bot-header-face-{family}"))
            })
        }))
        .child(when(
            move || view_state.with(Option::is_some) && !props.greeting.get(),
            move || {
                view()
                    .w(px(CORGI_BAR_PT))
                    .h(px(CORGI_BAR_PT))
                    .items_center()
                    .justify_center()
                    .accessible(false)
                    .accessibility_elements_hidden(true)
                    .child(
                        image(move || {
                            let path = view_state.with(|s| {
                                s.as_ref()
                                    .map(|f| f.asset_path.clone())
                                    .unwrap_or_else(|| CorgiState::Idle.static_asset().to_owned())
                            });
                            corgi_image_asset(&path)
                                .map(ImageSrc::from)
                                .unwrap_or_else(|| {
                                    ImageSrc::from(SharedString::from(format!(
                                        "asset:/@boki-app/{path}"
                                    )))
                                })
                        })
                        .test_id("boki-corgi-image")
                        .w(px(CORGI_BAR_PT))
                        .h(px(CORGI_BAR_PT))
                        .accessible(false)
                        .accessibility_elements_hidden(true),
                    )
            },
        ))
        .child(
            view()
                .app_class("min-w-0 flex-1 gap-0.5")
                .child(
                    text(props.status_text)
                        .test_id("boki-corgi-status-text")
                        .role(AccessibilityRole::Header)
                        .accessibility_level(1)
                        .app_class("text-base font-semibold text-foreground line-clamp-1"),
                )
                .child(
                    view()
                        .app_class("flex-row items-center gap-1.5")
                        .child(status_glyph(look))
                        .child(
                            text(move || look().word())
                                .test_id("boki-corgi-state")
                                .app_class("text-xs text-muted-foreground"),
                        ),
                ),
        )
}

/// Boki sitting still, `side` points wide, for a page with no task to follow. Screen readers pass
/// over it.
pub fn corgi_portrait(side: f32) -> impl IntoElement {
    let portrait = CorgiState::Idle.static_asset();
    image(corgi_image_asset(portrait).map_or_else(
        || ImageSrc::from(SharedString::from(format!("asset:/@boki-app/{portrait}"))),
        ImageSrc::from,
    ))
    .w(px(side))
    .h(px(side))
    .accessible(false)
    .accessibility_elements_hidden(true)
}

/// Decorative scenes have no thread status or approval semantics.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scene {
    Wiggle,
    Love,
    Welcome,
    Thinking,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    Search,
    Nap,
}

impl Scene {
    pub(crate) fn sticker(self, side: f32) -> impl IntoElement {
        let (name, id) = match self {
            Self::Wiggle => ("wiggle", "boki-scene-wiggle"),
            Self::Love => ("love", "boki-scene-love"),
            Self::Welcome => ("welcome", "boki-scene-welcome"),
            Self::Thinking => ("thinking", "boki-scene-thinking"),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            Self::Search => ("search", "boki-scene-search"),
            Self::Nap => ("nap", "boki-scene-nap"),
        };
        image(move || {
            let ext = if reduce_motion() { "png" } else { "webp" };
            let path = format!("brand/boki/product/scenes/{name}.{ext}");
            corgi_image_asset(&path).expect("missing bundled Boki scene")
        })
        .test_id(id)
        .w(px(side))
        .h(px(side))
        .accessible(false)
        .accessibility_elements_hidden(true)
    }
}

/// Petting Boki only changes this button. Leaving the greeting cancels the response.
pub(crate) fn pet_boki(side: f32) -> impl IntoElement {
    let loved = signal(false);
    effect(move || {
        if loved.get() {
            set_timeout(Duration::from_secs(2), move || loved.set(false));
        }
    });
    nsh_base::button()
        .test_id("boki-pet")
        .accessibility_label(move || tr("chat.petBoki"))
        .app_class(format!(
            "self-center rounded-2xl focus-visible:outline-2 focus-visible:outline-ring {}",
            crate::ui::motion::PRESS
        ))
        .on_press(move || loved.set(true))
        .child(dynamic(move || {
            let scene = if loved.get() {
                Scene::Love
            } else {
                Scene::Wiggle
            };
            scene.sticker(side).into_element()
        }))
}
