// This file is compiled only in a disposable NSH runner with a separate bundle ID.
#[component]
pub fn App() -> impl IntoElement {
    use crate::store::*;
    use std::time::{Duration, Instant};
    ensure_boki_theme();
    let mut state = BokiState {
        active_thread_id: "t0".into(),
        tray_ready: true,
        ..Default::default()
    };
    state.threads = (0..2_000)
        .map(|i| ThreadSummary {
            id: format!("t{i}").into(),
            title: format!("Session {i}").into(),
            subtitle: "Preview".into(),
            kind: if i == 0 {
                ThreadKind::Main
            } else {
                ThreadKind::Task
            },
            status: if i == 0 {
                ThreadStatus::Working
            } else {
                ThreadStatus::Idle
            },
            needs_you_reason: None,
            review_seq: 0,
            unread: false,
            active_turn_id: (i == 0).then(|| TurnId::new("active")),
            runtime_label: "Pi".into(),
            tool_gate_supported: true,
        })
        .collect();
    state.messages = (0..50_000)
        .map(|i| MessageItem {
            key: MessageKey::new(format!("msg{i}")),
            thread_id: if i < 10_000 {
                "t0".into()
            } else {
                format!("t{}", 1 + i % 1999).into()
            },
            request_key: None,
            turn_id: Some(TurnId::new(format!("turn{i}"))),
            author: MessageAuthor::Assistant,
            text: format!(
                "Message {i} / long-history layout and streaming. {}",
                "Data ".repeat(32)
            )
            .into(),
            delivery_note: None,
            entry_animated: true,
            coalesced: false,
        })
        .collect();
    let store = BokiStore::new_with_state(state);
    let mut progress = Progress::default();
    progress.todos_by_turn.insert(
        TurnId::new("active"),
        vec![TodoItem {
            id: "one".into(),
            label: "Streaming".into(),
            done: false,
        }],
    );
    store.progress.set(progress);
    provide_context(store);
    app_window().id("main").title("Boki history measurement").default_size(Size::new(Points(1280.),Points(820.))).content(move||{
        let list_ref=element_ref();
        provide_context(list_ref.clone());
        let start=Instant::now();
        let live=set_interval(Duration::from_millis(33),move||{
            store.progress.update(|p|{
                let seq=p.live_steps.last().map_or(1,|step|step.seq+1);
                p.live_steps=vec![LiveStep{seq,turn_id:TurnId::new("active"),summary:format!("Streaming {seq}").into(),detail:None}];
            });
        });
        spawn(async move{
            timer(Duration::from_secs(2)).await;
            let mut frames=0u64;
            while start.elapsed().as_secs()<16{
                next_frame().await;
                let phase=(frames%240) as f32;
                list_ref.scroll_to_offset(Points((120.-(120.-phase).abs())*94.),false);
                frames+=1;
            }
            live.cancel();
            let ticks=store.progress.with_untracked(|p|p.live_steps.last().map_or(0,|v|v.seq));
            if let Some(dir)=data_dir(){
                std::fs::write(dir.join("measurement.json"),serde_json::json!({
                    "threads":store.read_untracked(|s|s.threads.len()),"messages":store.read_untracked(|s|s.messages.len()),
                    "elapsed_ms":start.elapsed().as_millis(),"scroll_requests":frames,"ticks":ticks
                }).to_string()).unwrap();
            }
            nsh_core::element::desktop::quit();
        });
        view().flex_1().child(desktop::desktop_shell())
    })
}
