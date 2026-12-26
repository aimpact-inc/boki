//! One native NSH recognition per composer. A whole hypothesis replaces the previous one.
use crate::{store::BokiStore, ui::action_button};
use nsh_core::prelude::*;
use nsh_design::{ButtonSize, ButtonVariant, toast_error};
use nsh_extra::speech::{self, SpeechError, SpeechEvent, SpeechRecognition};
use std::time::Duration;

struct Session {
    thread: SharedString,
    original: SharedString,
    recognition: SpeechRecognition,
}

#[derive(Clone, Copy)]
pub(crate) struct Voice {
    store: BokiStore,
    owner: Owner,
    current: Stored<Option<Session>>,
    generation: Signal<u64>,
    listening: Signal<bool>,
    finishing: Signal<bool>,
    available: Signal<bool>,
    seconds: Signal<u64>,
}

impl Voice {
    pub fn new(store: BokiStore) -> Self {
        let available = signal(false);
        let voice = Self {
            store,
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
        if let Some(slot) = use_context::<Stored<Option<Voice>>>() {
            slot.replace(Some(voice));
        }
        let thread = computed(move || store.read(|s| s.active_thread_id.clone()));
        effect(move || {
            let id = thread.get();
            if voice
                .current
                .with(|s| s.as_ref().is_some_and(|s| s.thread != id))
            {
                voice.release(false);
            }
        });
        on_key("escape", move |_| voice.release(true));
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
        let (thread, original) = self.store.read_untracked(|s| {
            (
                s.active_thread_id.clone(),
                s.drafts
                    .get(&s.active_thread_id)
                    .cloned()
                    .unwrap_or_default(),
            )
        });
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
                                if !text.is_empty() && self.store.read_untracked(|s|s.active_thread_id==thread){
                                    self.store.update(|s|{s.drafts.insert(thread.clone(),format!("{lead}{text}").into());});
                                }
                            },
                            Some(SpeechEvent::End{error})=>{
                                if let Some(e)=error{toast_error(match e{
                                    SpeechError::NotAllowed=>crate::ui::locale::l("Check microphone and speech recognition permissions."),
                                    SpeechError::NoSpeech=>crate::ui::locale::l("No speech detected."),
                                    SpeechError::AudioCapture=>crate::ui::locale::l("Microphone unavailable."),
                                    SpeechError::LanguageNotSupported=>crate::ui::locale::l("Dictation language unavailable."),
                                    SpeechError::Network=>crate::ui::locale::l("Speech recognition could not reach the network."),
                                    _=>crate::ui::locale::l("Speech recognition unavailable."),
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
    pub fn controls(self, locked: Memo<bool>) -> impl IntoElement {
        when(
            move || self.available.get(),
            move || {
                dynamic(move || {
                    if self.listening.get() {
                        view()
                            .flex_row()
                            .gap_2()
                            .child(action_button(
                                "conv-voice-cancel",
                                crate::ui::locale::l("Cancel"),
                                ButtonVariant::Ghost,
                                ButtonSize::Sm,
                                None,
                                false,
                                move || self.release(true),
                            ))
                            .child(action_button(
                                "conv-voice-done",
                                move || {
                                    SharedString::from(crate::ui::locale::local_format!(
                                        "Done · {}s",
                                        "完成 · {} 秒",
                                        "完成 · {} 秒",
                                        self.seconds.get()
                                    ))
                                },
                                ButtonVariant::Outline,
                                ButtonSize::Sm,
                                None,
                                self.finishing,
                                move || {
                                    self.finishing.set(true);
                                    self.current.with(|s| {
                                        if let Some(s) = s {
                                            s.recognition.stop()
                                        }
                                    });
                                },
                            ))
                            .into_element()
                    } else {
                        action_button(
                            "conv-voice-start",
                            crate::ui::locale::l("Dictate"),
                            ButtonVariant::Ghost,
                            ButtonSize::Sm,
                            None,
                            locked,
                            move || self.start(),
                        )
                        .into_element()
                    }
                })
            },
        )
    }
}
