//! One native NSH recognition per composer. A whole hypothesis replaces the previous one.
use std::time::Duration;

use nsh_core::prelude::*;
use nsh_design::toast_error;
use nsh_extra::speech::{self, SpeechError, SpeechEvent, SpeechRecognition};

use crate::store::BokiStore;
use crate::ui::{caption, icon_btn, tr};

struct Session {
    thread: SharedString,
    original: SharedString,
    recognition: SpeechRecognition,
}

#[derive(Clone, Copy)]
pub(crate) struct Voice {
    store: BokiStore,
    /// The thread whose message box it writes in.
    at: Memo<SharedString>,
    /// The one that listens in this window.
    slot: Option<Stored<Option<Voice>>>,
    owner: Owner,
    current: Stored<Option<Session>>,
    generation: Signal<u64>,
    listening: Signal<bool>,
    finishing: Signal<bool>,
    available: Signal<bool>,
    seconds: Signal<u64>,
}

impl Voice {
    pub fn new(store: BokiStore, at: Memo<SharedString>) -> Self {
        let available = signal(false);
        let voice = Self {
            store,
            at,
            slot: use_context(),
            owner: Owner::current(),
            current: stored(None),
            generation: signal(0),
            listening: signal(false),
            finishing: signal(false),
            available,
            seconds: signal(0),
        };
        if nsh_core::element::access().is_none_or(|a| a.allows_speech()) {
            spawn(async move { available.set(speech::available().await) });
        }
        effect(move || {
            let id = at.get();
            if voice
                .current
                .with(|s| s.as_ref().is_some_and(|s| s.thread != id))
            {
                voice.release(false);
            }
        });
        effect(move || {
            if voice.listening.get() {
                on_key("escape", move |_| voice.release(true));
            }
        });
        cleanup(move || {
            voice.current.try_with(Option::take);
        });
        voice
    }
    pub(crate) fn hide(self) {
        if self.owner.is_live() {
            self.release(false)
        }
    }
    pub fn release(self, restore: bool) {
        if let Some(s) = self.current.replace(None) {
            self.generation.update(|v| *v += 1);
            self.listening.set(false);
            self.finishing.set(false);
            s.recognition.abort();
            if restore {
                self.store.update(|state| {
                    state.drafts.insert(s.thread, s.original);
                })
            }
        }
    }
    fn start(self) {
        if self.listening.get_untracked() {
            return;
        }
        if let Some(other) = self.slot.and_then(|slot| slot.replace(Some(self))) {
            other.hide();
        }
        let thread = self.at.get_untracked();
        let original = self
            .store
            .read_untracked(|s| s.drafts.get(&thread).cloned())
            .unwrap_or_default();
        let space = original.chars().next_back().is_some_and(|c| {
            !c.is_whitespace() && !matches!(c,'\u{3000}'..='\u{9fff}'|'\u{ff00}'..='\u{ffef}')
        });
        let lead = format!("{original}{}", if space { " " } else { "" });
        let generation = self.generation.get_untracked();
        self.current.replace(Some(Session {
            thread: thread.clone(),
            original,
            recognition: speech::recognize(Default::default()),
        }));
        self.listening.set(true);
        self.seconds.set(0);
        // The start button unmounts when listening begins. The composer owns recognition.
        self.owner.run(||spawn(async move {
            let mut started = None;
            loop {
                if self.generation.get_untracked() != generation {
                    break;
                }
                let event = std::future::poll_fn(|cx| {
                    if self.generation.get_untracked() != generation {
                        return std::task::Poll::Ready(None);
                    }
                    self.current.with(|s| match s {
                        Some(s) => s.recognition.poll_next(cx),
                        None => std::task::Poll::Ready(None),
                    })
                });
                tokio::select! {
                    value=event=>{
                        if self.generation.get_untracked()!=generation {break}
                        match value{
                            Some(SpeechEvent::Start)=>started=Some(std::time::Instant::now()),
                            Some(SpeechEvent::Result{text,..})=>{
                                if !text.is_empty() && self.at.get_untracked()==thread{
                                    self.store.update(|s|{s.drafts.insert(thread.clone(),format!("{lead}{text}").into());});
                                }
                            },
                            Some(SpeechEvent::End{error})=>{
                                if let Some(e)=error{toast_error(match e{
                                    SpeechError::NotAllowed=>tr("voice.notAllowed"),
                                    SpeechError::NoSpeech=>tr("voice.nothing"),
                                    SpeechError::AudioCapture=>tr("voice.noMic"),
                                    SpeechError::LanguageNotSupported=>tr("voice.noLanguage"),
                                    SpeechError::Network=>tr("voice.offline"),
                                    _=>tr("voice.unavailable"),
                                });}
                                self.release(false);break
                            }
                            Some(_)=>{},
                            None=>{self.release(false);break}
                        }
                    }
                    _=timer(Duration::from_secs(1))=>{}
                }
                if let Some(start) = started {
                    self.seconds.set(start.elapsed().as_secs());
                }
            }
        }));
    }
    pub(super) fn listening(self) -> bool {
        self.listening.get()
    }
    /// The microphone; while it listens, how long, and the ways to stop.
    pub fn controls(self, locked: Memo<bool>) -> impl IntoElement {
        when(
            move || self.available.get(),
            move || {
                dynamic(move || {
                    if !self.listening.get() {
                        return icon_btn(
                            "conv-voice-start",
                            "mic",
                            "voice.start",
                            locked,
                            move || self.start(),
                        )
                        .into_element();
                    }
                    view()
                        .app_class("flex-row items-center gap-1")
                        .child(caption(move || {
                            let seconds = self.seconds.get();
                            SharedString::from(format!("{}:{:02}", seconds / 60, seconds % 60))
                        }))
                        .child(icon_btn(
                            "conv-voice-cancel",
                            "x",
                            "action.cancel",
                            false,
                            move || self.release(true),
                        ))
                        .child(icon_btn(
                            "conv-voice-done",
                            "check",
                            "action.done",
                            self.finishing,
                            move || {
                                self.finishing.set(true);
                                self.current.with(|s| {
                                    if let Some(s) = s {
                                        s.recognition.stop();
                                    }
                                });
                            },
                        ))
                        .into_element()
                })
            },
        )
    }
}
