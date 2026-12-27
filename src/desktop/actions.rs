//! Owner controls corresponding to BotSettingsPane, BotMemoryPanel, DreamingForm and DevicePanel.
use super::team::{Nav, new_id};
use crate::{
    board::{BoardAction, Control, ThreadOp},
    store::{BokiStore, DesktopTab, ProviderKeyState},
    ui::*,
};
use byok_bot_collaboration::{
    dream::Nightly,
    rules::{Choice, Edit, Lifecycle, Mode, Standing},
};
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, button, dialog, dialog_body, dialog_footer, dialog_header,
    dialog_title, dropdown_menu, dropdown_menu_item, icon, toast_error,
};
type Field = Signal<SharedString>;
fn send(store: BokiStore, op: Control) {
    store.board_action(BoardAction::Manage(op))
}
fn field(
    id: &'static str,
    label: &'static str,
    placeholder: &'static str,
    value: Field,
) -> impl IntoElement {
    field_group_input(
        id,
        label,
        placeholder,
        None,
        true,
        move || Some(value.get()),
        false,
        move |v: &SharedString| value.set(v.clone()),
    )
}
fn manage(
    store: BokiStore,
    id: &'static str,
    label: &'static str,
    action: Control,
) -> impl IntoElement {
    action_button(
        id,
        label,
        ButtonVariant::Outline,
        ButtonSize::Sm,
        None,
        move || store.read(|s| s.board_busy || s.maintenance_lock.blocks_mutations()),
        move || send(store, action.clone()),
    )
}

pub fn device(store: BokiStore) -> impl IntoElement {
    view().test_id("device-panel").gap_4().child(section_heading(crate::ui::locale::l("Device"),1))
    .child(body_text(format!("{} · {}",std::env::consts::OS,std::env::consts::ARCH)))
    .child(dynamic(move||store.read(|s|{
        let mut panel=view().gap_2().child(body_text(if s.tray_ready{crate::ui::locale::l("Personal Host running")}else{crate::ui::locale::l("Personal Host unavailable")}))
          .child(caption_text(crate::ui::locale::local_format!("{} bots · {} threads · {} pending approvals","{} 个机器人 · {} 个会话 · {} 项待审批","{} 個機器人 · {} 個會話 · {} 項待審批",s.board.agents.len(),s.threads.len(),s.pending_approvals.len())))
          .child(body_text(crate::ui::locale::local_format!("Mobile Remote · {} listeners","手机远程 · {} 个监听端口","手機遠程 · {} 個監聽端口",s.host_port_count)))
          .child(caption_text(crate::ui::locale::l("This count covers remote pairing and LAN connections. Tools can open a separate temporary local gateway.")))
          .child(section_heading(crate::ui::locale::l("Models and tools"),2))
          .child(body_text(crate::ui::locale::local_format!("{} providers · {} skills · {} plugins · {} MCP servers","{} 个模型服务 · {} 项技能 · {} 个插件 · {} 个 MCP 服务","{} 個模型服務 · {} 項技能 · {} 個外掛 · {} 個 MCP 服務",s.providers.len(),s.skills.len(),s.plugins.len(),s.mcp_servers.len())));
        for (tab,name) in [(DesktopTab::Providers,crate::ui::locale::l("Manage providers")),(DesktopTab::Accounts,crate::ui::locale::l("Manage accounts")),(DesktopTab::Remote,crate::ui::locale::l("Mobile Remote"))]{
            panel=panel.child(action_button("device-navigate",name,ButtonVariant::Outline,ButtonSize::Sm,Some(tab.icon()),false,move||store.set_desktop_tab(tab)));
        }
        let report=serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
            "running":s.tray_ready,"threads":s.threads.len(),"agents":s.board.agents.len(),"providers":s.providers.len(),
            "plugins":s.plugins.len(),"skills":s.skills.len(),"mcp":s.mcp_servers.len(),"pending_approvals":s.pending_approvals.len()});
        panel=panel.child(view().flex_row().gap_2()
         .child(nsh_design::copy_button().test_id("device-copy-report").value(report.to_string()))
         .child(caption_text(crate::ui::locale::l("Copy diagnostics · version, system and counts only"))))
         .child(section_heading(crate::ui::locale::l("Standing rules"),2));
        if s.board.automation.rules.is_empty(){panel=panel.child(caption_text(crate::ui::locale::l("No standing rules.")))}
        for rule in &s.board.automation.rules{
            panel=panel.child(view().flex_row().gap_2().items_center().child(body_text(format!("{:?} · {} · {:?}",rule.scope(),rule.action(),rule.target())))
               .child(manage(store,"rule-revoke",crate::ui::locale::l("Revoke"),Control::Revoke(rule.clone()))))
        }
        panel
    })))
}

fn clock(time: Field, zone: Field) -> Result<Nightly, String> {
    let v = time.get_untracked();
    let (h, m) = v
        .trim()
        .split_once(':')
        .ok_or(crate::ui::locale::l("Enter the time as HH:MM"))?;
    Nightly::new(
        h.parse()
            .map_err(|_| crate::ui::locale::l("Invalid hour"))?,
        m.parse()
            .map_err(|_| crate::ui::locale::l("Invalid minute"))?,
        zone.get_untracked().trim().to_owned(),
    )
    .map_err(|e| e.to_string())
}

pub fn automation(store: BokiStore) -> impl IntoElement {
    let zone = signal(SharedString::from("UTC"));
    let time = signal(SharedString::from("09:00"));
    let prompt = signal(SharedString::default());
    let pending = signal(None::<String>);
    let (agent, menu) = bot_picker("schedule-bot", store, move || pending.set(None));

    let schedule_data = computed(move || store.read(|s| s.board.automation.clone()));
    effect(move || {
        let submitted = pending.get();
        if let Some(id) = submitted
            && store.read(|s| {
                s.board
                    .automation
                    .routines
                    .iter()
                    .any(|r| r.id.as_str() == id)
            })
        {
            untracked(move || {
                pending.set(None);
                prompt.set(SharedString::default())
            })
        }
    });
    let busy = computed(move || {
        store.read(|s| s.board_busy || s.maintenance_lock.blocks_mutations())
            || agent.get().is_none()
    });
    view()
        .test_id("automation-panel")
        .gap_3()
        .child(section_heading(crate::ui::locale::l("Routines"), 1))
        .child(menu)
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(view().flex_1().child(field(
                    "schedule-time",
                    crate::ui::locale::l("Daily at"),
                    "09:00",
                    time,
                )))
                .child(view().flex_1().child(field(
                    "schedule-zone",
                    crate::ui::locale::l("Time zone"),
                    "Asia/Hong_Kong",
                    zone,
                ))),
        )
        .child(field_group_textarea(
            "schedule-prompt",
            crate::ui::locale::l("Task"),
            crate::ui::locale::l("What should this bot do each day?"),
            move || Some(prompt.get()),
            busy,
            move |s: &SharedString| {
                pending.set(None);
                prompt.set(s.clone())
            },
        ))
        .child(view().flex_row().child(action_button(
            "schedule-create",
            crate::ui::locale::l("Schedule task"),
            ButtonVariant::Default,
            ButtonSize::Sm,
            Some("calendar-clock"),
            move || busy.get() || prompt.with(|v| v.trim().is_empty()),
            move || {
                let Some(a) = agent.get_untracked() else {
                    return;
                };
                let schedule = match clock(time, zone) {
                    Ok(v) => v,
                    Err(e) => {
                        toast_error(e);
                        return;
                    }
                };
                let id = match pending
                    .get_untracked()
                    .map(Ok)
                    .unwrap_or_else(|| new_id("routine"))
                {
                    Ok(v) => v,
                    Err(e) => {
                        toast_error(e);
                        return;
                    }
                };
                pending.set(Some(id.clone()));
                send(
                    store,
                    Control::Schedule {
                        bot: a.id,
                        id,
                        prompt: prompt.get_untracked().to_string(),
                        hour: schedule.hour(),
                        minute: schedule.minute(),
                        zone: schedule.tz().to_string(),
                    },
                )
            },
        )))
        .child(dynamic(move || {
            let mut rows = view().gap_3();
            let Some(a) = agent.get() else { return rows };
            let automation = schedule_data.get();
            for r in automation
                .routines
                .iter()
                .filter(|r| r.bot.as_str() == a.id && r.lifecycle != Lifecycle::Ended)
            {
                let paused = r.lifecycle == Lifecycle::Paused;
                let edit = |edit| Control::Routine {
                    id: r.id.to_string(),
                    edit,
                };
                let id = r.id.to_string();
                let fields = r.schedule.fields();
                rows = rows.child(
                    view()
                        .gap_1()
                        .child(body_text(r.prompt.as_str().to_owned()))
                        .child(caption_text(
                            r.next
                                .map(|n| {
                                    crate::ui::locale::local_format!(
                                        "Next · {} · {}",
                                        "下次执行 · {} · {}",
                                        "下次執行 · {} · {}",
                                        r.schedule.local(n),
                                        fields.tz
                                    )
                                })
                                .unwrap_or_else(|| crate::ui::locale::l("Paused").into()),
                        ))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(action_button(
                                    "routine-open",
                                    crate::ui::locale::l("Open thread"),
                                    ButtonVariant::Ghost,
                                    ButtonSize::Sm,
                                    None,
                                    false,
                                    move || {
                                        store.select_thread(&id);
                                        store.set_desktop_tab(DesktopTab::Chat)
                                    },
                                ))
                                .child(manage(
                                    store,
                                    "routine-pause",
                                    if paused {
                                        crate::ui::locale::l("Resume")
                                    } else {
                                        crate::ui::locale::l("Pause")
                                    },
                                    edit(if paused { Edit::Resume } else { Edit::Pause }),
                                ))
                                .child(manage(
                                    store,
                                    "routine-end",
                                    crate::ui::locale::l("End task"),
                                    edit(Edit::End),
                                )),
                        ),
                );
            }
            rows
        }))
        .child(dreaming(store, agent, schedule_data, busy, time, zone))
}

pub(super) fn dream_settings(store: BokiStore) -> impl IntoElement {
    let time = signal(SharedString::from("22:00"));
    let zone = signal(SharedString::from("UTC"));
    let (agent, menu) = bot_picker("dream-bot", store, || {});
    let data = computed(move || store.read(|s| s.board.automation.clone()));
    let busy = computed(move || {
        agent.get().is_none()
            || store.read(|s| s.board_busy || s.maintenance_lock.blocks_mutations())
    });
    view()
        .gap_2()
        .child(menu)
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(view().flex_1().child(field(
                    "dream-time",
                    crate::ui::locale::l("Daily at"),
                    "22:00",
                    time,
                )))
                .child(view().flex_1().child(field(
                    "dream-zone",
                    crate::ui::locale::l("Time zone"),
                    "UTC",
                    zone,
                ))),
        )
        .child(dreaming(store, agent, data, busy, time, zone))
}
fn dreaming(
    store: BokiStore,
    agent: Memo<Option<crate::board::Agent>>,
    schedule_data: Memo<crate::board::Automation>,
    busy: Memo<bool>,
    time: Field,
    zone: Field,
) -> impl IntoElement {
    let value = computed(move || {
        let selected = agent.get()?;
        schedule_data.with(|data| {
            data.dreams
                .iter()
                .find(|(id, _)| id.as_str() == selected.id)
                .filter(|(_, d)| d.is_enabled())
                .and_then(|(_, d)| d.schedule().cloned())
        })
    });
    let save = move |enabled: bool| {
        let Some(a) = agent.get_untracked() else {
            return;
        };
        let night = if enabled {
            match clock(time, zone) {
                Ok(v) => Some(v),
                Err(e) => {
                    toast_error(e);
                    return;
                }
            }
        } else {
            None
        };
        send(store, Control::Dream { bot: a.id, night })
    };
    view()
        .test_id("settings-dreaming-form")
        .gap_2()
        .child(section_heading(crate::ui::locale::l("Dreaming"), 2))
        .child(
            view()
                .flex_row()
                .gap_3()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .flex_1()
                        .child(body_text(crate::ui::locale::l(
                            "Consolidate memory overnight",
                        )))
                        .child(caption_text(crate::ui::locale::l(
                            "Uses the selected bot’s model at the time and in the time zone above.",
                        ))),
                )
                .child(labelled_switch(
                    "settings-dreaming-switch",
                    crate::ui::locale::l("Consolidate memory overnight"),
                    move || value.with(Option::is_some),
                    busy,
                    move |next| save(*next),
                )),
        )
        .child(body_text(move || {
            SharedString::from(value.with(|v| {
                v.as_ref().map_or_else(
                    || crate::ui::locale::l("Off").to_owned(),
                    |n| {
                        crate::ui::locale::local_format!(
                            "Enabled · {:02}:{:02} {}",
                            "已开启 · {:02}:{:02} {}",
                            "已開啓 · {:02}:{:02} {}",
                            n.hour(),
                            n.minute(),
                            n.tz()
                        )
                    },
                )
            }))
        }))
        .child(when(
            move || value.with(Option::is_some),
            move || {
                action_button(
                    "reschedule-dream",
                    crate::ui::locale::l("Apply new time"),
                    ButtonVariant::Outline,
                    ButtonSize::Sm,
                    None,
                    busy,
                    move || save(true),
                )
            },
        ))
}

pub fn conversation(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let memory = signal(None::<String>);
    let query = signal(SharedString::default());
    let rename = signal(None::<String>);
    let title = signal(SharedString::default());
    let clear = signal(None::<String>);
    view().flex_row().gap_1().items_center()
     .child(dynamic(move||{
        let Some(agent)=nav.active()else{return view()};
        let id=agent.id;
        let board=nav.board.get();
        let tid=store.read(|s|s.active_thread_id.to_string());
        let model=board.automation.models.get(&id);
        let mut models=dropdown_menu().trigger(button().test_id("bot-model").size(ButtonSize::Sm).variant(ButtonVariant::Ghost)
            .child(model.cloned().unwrap_or_else(||crate::ui::locale::l("Default model").into())).child(icon().name("chevron-down").size(13.)));
        let auto=id.clone();
        models=models.child(dropdown_menu_item().label(crate::ui::locale::l("Device default")).on_select(move|_:&()|send(store,Control::Model{bot:auto.clone(),provider:None})));
        for p in store.read(|s|s.providers.clone()){
            let bot=id.clone();
            models=models.child(dropdown_menu_item().label(format!("{} · {}",p.name,p.model))
                .disabled(p.key_state==ProviderKeyState::Missing)
                .on_select(move|_:&()|send(store,Control::Model{bot:bot.clone(),provider:Some(p.name.to_string())})));
        }
        let assigned=board.automation.lead_models.get(&id);
        let mut leads=nsh_design::dropdown_menu_sub().label(crate::ui::locale::l("Topic Lead model")).trigger_test_id("lead-model");
        let bot=id.clone();
        leads=leads.child(dropdown_menu_item().test_id("lead-default")
            .label(crate::ui::locale::l("Use bot model"))
            .on_select(move|_:&()|send(store,Control::LeadModel{bot:bot.clone(),choice:None})));
        for p in store.read(|s|s.providers.clone()){
            for low_effort in [false,true]{
                let choice=crate::board::LeadModel{provider:p.name.to_string(),low_effort};
                let mark=if assigned==Some(&choice){"✓ "}else{""};
                let effort=crate::ui::locale::l(if low_effort{"Low reasoning effort"}else{"Provider default"});
                let bot=id.clone();
                leads=leads.child(dropdown_menu_item().label(format!("{mark}{} · {}",p.name,p.model)).description(effort)
                    .disabled(p.key_state==ProviderKeyState::Missing)
                    .on_select(move|_:&()|send(store,Control::LeadModel{bot:bot.clone(),choice:Some(choice.clone())})));
            }
        }
        models=models.child(leads);
        for chief in [false,true]{
            if chief && !board.chiefs.iter().any(|a|a.bot_id.as_ref().is_some_and(|bot|bot.as_str()==id)){continue}
            let selected=if chief{&board.automation.chief_models}else{&board.automation.specialist_models}.get(&id);
            let select=move|bot,provider|if chief{Control::ChiefModel{bot,provider}}else{Control::SpecialistModel{bot,provider}};
            let bot=id.clone();
            models=models.child(dropdown_menu_item().test_id(if chief{"brief-default"}else{"specialist-default"})
                .label(crate::ui::locale::l(if chief{"BBS briefing · Use bot model"}else{"Specialist calls · Use bot model"}))
                .on_select(move|_:&()|send(store,select(bot.clone(),None))));
            for p in store.read(|s|s.providers.clone()){
                let bot=id.clone();let label=if chief{crate::ui::locale::local_format!("BBS briefing · {}","黑板汇报 · {}","黑板彙報 · {}",p.name)}else{crate::ui::locale::local_format!("Specialist calls · {}","专家任务 · {}","專家任務 · {}",p.name)};
                let mark=if selected.is_some_and(|id|id==p.name.as_ref()){"✓ "}else{""};
                models=models.child(dropdown_menu_item().label(format!("{mark}{label}")).disabled(p.key_state==ProviderKeyState::Missing)
                    .on_select(move|_:&()|send(store,select(bot.clone(),Some(p.name.to_string())))));
            }
        }
        models=models.child(dropdown_menu_item().label(crate::ui::locale::l("Manage providers…")).on_select(move|_:&()|store.set_desktop_tab(DesktopTab::Providers)));
        let read=id.clone();
        let mode=id;
        let observe=agent.mode==Mode::Observe;
        let mut tools=dropdown_menu().trigger(button().test_id("thread-menu").size(ButtonSize::IconSm).variant(ButtonVariant::Ghost).accessibility_label(crate::ui::locale::l("Thread and memory")).child(icon().name("sliders-horizontal").size(16.)))
            .child(dropdown_menu_item().label(crate::ui::locale::l("Memory…")).test_id("bot-memory").on_select(move|_:&()|{
                query.set(SharedString::default());memory.set(Some(read.clone()));store.read_memory(read.clone(),String::new())
            }))
            .child(dropdown_menu_item().label(crate::ui::locale::l("Routines and dreaming")).on_select(move|_:&()|store.set_desktop_tab(DesktopTab::Automation)))
            .child(dropdown_menu_item().label(if observe{crate::ui::locale::l("Allow autonomous work")}else{crate::ui::locale::l("Observe only")}).on_select(move|_:&()|send(store,Control::Mode{bot:mode.clone(),mode:if observe{Mode::Auto}else{Mode::Observe}})));
        if let Some(state)=board.thread_info.get(&tid){
            let thread=tid.clone();
            let label=store.read(|s|s.threads.iter().find(|t|t.id.as_ref()==tid).map(|t|t.title.clone()).unwrap_or_default());
            if tid!=agent.main{
                tools=tools.child(dropdown_menu_item().label(crate::ui::locale::l("Rename…")).on_select(move|_:&()|{rename.set(Some(thread.clone()));title.set(label.clone())}));
                let target=tid.clone();let open=state.open;
                tools=tools.child(dropdown_menu_item().label(if open{crate::ui::locale::l("Close thread")}else{crate::ui::locale::l("Reopen thread")}).on_select(move|_:&()|send(store,Control::Thread{thread:target.clone(),op:if open{ThreadOp::Close}else{ThreadOp::Reopen}})));
            }
            if let Some(v)=state.last.clone(){
                let thread=tid.clone();
                tools=tools.child(dropdown_menu_item().label(crate::ui::locale::l("Mark result read")).on_select(move|_:&()|send(store,Control::Thread{thread:thread.clone(),op:ThreadOp::Read(v.clone())})));
            }
            if let Some(v)=&state.review{
                for (label,choice) in [(crate::ui::locale::l("Review later"),Choice::Later),(crate::ui::locale::l("Park result"),Choice::Park),(crate::ui::locale::l("Resume review"),Choice::Resume),(crate::ui::locale::l("Finish review"),Choice::Close)]{
                    let thread=tid.clone();let result=v.clone();
                    tools=tools.child(dropdown_menu_item().label(label).on_select(move|_:&()|send(store,Control::Thread{thread:thread.clone(),op:ThreadOp::Review(result.clone(),choice)})));
                }
            }
            if tid==agent.main{tools=tools.child(dropdown_menu_item().label(crate::ui::locale::l("Clear context…")).on_select(move|_:&()|clear.set(Some(tid.clone()))));}
        }
        view().flex_row().items_center().child(models).child(tools)
     }))
     .child(when(move||memory.get().is_some(),move||{
        dialog().open(true).dialog_test_id("bot-memory-panel").on_open_change(move|v:&bool|if !*v{memory.set(None)})
         .child(dialog_header().child(dialog_title().child(crate::ui::locale::l("Bot memory"))))
         .child(dialog_body().child(view().gap_3()
            .child(field("memory-query",crate::ui::locale::l("Search notes"),crate::ui::locale::l("Words or a phrase"),query))
            .child(action_button("memory-search",crate::ui::locale::l("Search"),ButtonVariant::Outline,ButtonSize::Sm,Some("search"),false,move||if let Some(bot)=memory.get_untracked(){store.read_memory(bot,query.get_untracked().to_string())}))
            .child(scroll().max_h(px(310.)).child(dynamic(move||{
                let result=store.read(|s|s.memory_view.clone()).filter(|v|Some(&v.bot)==memory.get().as_ref()).and_then(|v|v.result);
                let mut contents=view().gap_2();
                match result{
                    None=>contents.child(caption_text(crate::ui::locale::l("Reading…"))),
                    Some(Err(e))=>contents.child(body_text(e)),
                    Some(Ok(v)) if v.is_empty()=>contents.child(caption_text(crate::ui::locale::l("No matching memory."))),
                    Some(Ok(v))=>{for (path,text) in v{contents=contents.child(caption_text(path)).child(body_text(text))}contents}
                }
            })))))
         .child(dialog_footer().child(action_button("memory-close",crate::ui::locale::l("Done"),ButtonVariant::Default,ButtonSize::Sm,None,false,move||memory.set(None))))
     }))
     .child(when(move||rename.get().is_some()||clear.get().is_some(),move||{
        let resetting=clear.get_untracked().is_some();
        let dismiss=move||{clear.set(None);rename.set(None)};
        dialog().open(true).on_open_change(move|v:&bool|if !*v{dismiss()})
            .child(dialog_header().child(dialog_title().child(if resetting{crate::ui::locale::l("Clear context?")}else{crate::ui::locale::l("Rename thread")})))
            .child(dialog_body().child(if resetting{body_text(crate::ui::locale::l("The next turn starts a fresh context. Existing messages remain in history.")).into_element()}else{field("rename-title",crate::ui::locale::l("Title"),crate::ui::locale::l("Thread title"),title).into_element()}))
            .child(dialog_footer().child(action_button("cancel-change",crate::ui::locale::l("Cancel"),ButtonVariant::Ghost,ButtonSize::Sm,None,false,dismiss))
               .child(action_button("apply-change",if resetting{crate::ui::locale::l("Clear context")}else{crate::ui::locale::l("Rename")},ButtonVariant::Default,ButtonSize::Sm,None,move||nav.busy(),move||{
                   if let Some(thread)=rename.get_untracked(){send(store,Control::Thread{thread,op:ThreadOp::Rename(title.get_untracked().to_string())})}
                   else if let Some(thread)=clear.get_untracked(){send(store,Control::Thread{thread,op:ThreadOp::Clear})}
                   dismiss();
               })))
     }))
}

pub fn onboarding(store: BokiStore) -> impl IntoElement {
    let dismissed = signal(false);
    when(
        move || {
            !dismissed.get()
                && store.read(|s| {
                    s.tray_ready && !s.providers.iter().any(|p| p.enabled) && s.messages.is_empty()
                })
        },
        move || {
            view().test_id("onboarding").app_class("self-center w-full max-w-3xl px-5 py-3 gap-2")
          .child(section_heading(crate::ui::locale::l("Connect a model"),2))
          .child(caption_text(crate::ui::locale::l("Start with a local endpoint or a provider you already use. You can organize bots and groups before connecting.")))
          .child(view().flex_row().flex_wrap().items_center().gap_2()
              .child(action_button("onboarding-model",crate::ui::locale::l("Set up a model"),ButtonVariant::Default,ButtonSize::Sm,Some("cpu"),false,move||store.set_desktop_tab(DesktopTab::Providers)))
              .child(action_button("onboarding-accounts",crate::ui::locale::l("Accounts"),ButtonVariant::Outline,ButtonSize::Sm,None,false,move||store.set_desktop_tab(DesktopTab::Accounts)))
              .child(action_button("onboarding-later",crate::ui::locale::l("Later"),ButtonVariant::Ghost,ButtonSize::Sm,None,false,move||dismissed.set(true))))
        },
    )
}

pub fn tool_menu(store: BokiStore, id: SharedString, url: SharedString) -> impl IntoElement {
    let choices = computed(move || {
        store.read(|s| (s.board.agents.clone(), s.board.automation.tools.clone()))
    });
    dynamic(move || {
        let (agents, tools) = choices.get();
        let id = id.clone();
        let url = url.clone();
        let mut menu = dropdown_menu().trigger(
            button()
                .test_id("mcp-bots")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .child(crate::ui::locale::l("Use with bots"))
                .child(icon().name("chevron-down").size(14.)),
        );
        for agent in agents
            .into_iter()
            .filter(|a| a.standing != Standing::Archived)
        {
            let key = id.clone();
            let endpoint = url.clone();
            let bot = agent.id;
            let enabled = tools
                .get(&bot)
                .and_then(|m| m.get(key.as_ref()))
                .is_some_and(|v| v == endpoint.as_ref());
            let label = if enabled {
                crate::ui::locale::local_format!("Disconnect {}", "断开 {}", "斷開 {}", agent.name)
            } else {
                crate::ui::locale::local_format!("Connect {}", "连接 {}", "連線 {}", agent.name)
            };
            menu = menu.child(dropdown_menu_item().label(label).on_select(move |_: &()| {
                send(
                    store,
                    Control::Tool {
                        bot: bot.clone(),
                        id: key.to_string(),
                        url: endpoint.to_string(),
                        attach: !enabled,
                    },
                )
            }));
        }
        view().gap_1().child(menu).child(caption_text(
        crate::ui::locale::l("Only selected bots can request this server. Its existing tool permissions still apply."),
    ))
    })
}

pub fn disconnected_tools(store: BokiStore) -> impl IntoElement {
    dynamic(move || {
        store.read(|s| {
            let mut rows = view().gap_2();
            for a in &s.board.agents {
                if let Some(tools) = s.board.automation.tools.get(&a.id) {
                    for (id, url) in tools {
                        if s.mcp_servers
                            .iter()
                            .any(|server| server.id.as_ref() == id && server.url.as_ref() == url)
                        {
                            continue;
                        }
                        rows = rows
                            .child(body_text(crate::ui::locale::local_format!(
                                "{} cannot use {}. The server was changed or removed.",
                                "{} 无法使用 {}，服务已更改或移除。",
                                "{} 無法使用 {}，服務已更改或移除。",
                                a.name,
                                id
                            )))
                            .child(manage(
                                store,
                                "disconnect-unavailable-tool",
                                crate::ui::locale::l("Disconnect unavailable server"),
                                Control::Tool {
                                    bot: a.id.clone(),
                                    id: id.clone(),
                                    url: url.clone(),
                                    attach: false,
                                },
                            ));
                    }
                }
            }
            rows
        })
    })
}

pub fn upcoming(nav: Nav) -> impl IntoElement {
    dynamic(move || {
        let board = nav.board.get();
        let mut content = view().gap_2();
        let mut upcoming = board
            .automation
            .routines
            .iter()
            .filter(|r| r.next.is_some())
            .peekable();
        if upcoming.peek().is_some() {
            content = content.child(section_heading(crate::ui::locale::l("Coming up"), 2));
            for r in upcoming.take(5) {
                let id = r.id.to_string();
                let name = board
                    .agents
                    .iter()
                    .find(|a| a.id == r.bot.as_str())
                    .map_or(r.bot.as_str(), |a| &a.name);
                content = content.child(action_button(
                    "upcoming-task",
                    format!(
                        "{name} · {} · {}",
                        r.schedule.local(r.next.unwrap()),
                        r.prompt.title().as_str()
                    ),
                    ButtonVariant::Ghost,
                    ButtonSize::Sm,
                    Some("calendar-clock"),
                    false,
                    move || nav.start(&id),
                ))
            }
        }
        content = content.child(section_heading(crate::ui::locale::l("Recent results"), 2));
        let mut latest = board
            .topics
            .iter()
            .filter(|t| t.last_delivery_id.is_some() && !t.archived)
            .collect::<Vec<_>>();
        latest.sort_by_key(|t| std::cmp::Reverse(t.changed_seq));
        for t in latest.into_iter().take(5) {
            let group = t.group_id.clone();
            let id = t.id.clone();
            content = content
                .child(action_button(
                    "recent-result",
                    t.title.clone(),
                    ButtonVariant::Ghost,
                    ButtonSize::Sm,
                    Some("hash"),
                    false,
                    move || nav.open_group(Some(group.clone()), Some(id.clone())),
                ))
                .child(
                    text(t.summary.clone()).app_class("text-sm text-muted-foreground line-clamp-2"),
                );
        }
        content
    })
}

fn bot_picker(
    id: &'static str,
    store: BokiStore,
    changed: impl Fn() + Copy + 'static,
) -> (Memo<Option<crate::board::Agent>>, impl IntoElement) {
    let selected = signal(None::<String>);
    let agent = computed(move || {
        store.read(|s| {
            let mut active = s
                .board
                .agents
                .iter()
                .filter(|a| a.standing == Standing::Active);
            if let Some(id) = selected.get() {
                active.find(|a| a.id == id).cloned()
            } else {
                active
                    .clone()
                    .find(|a| s.board.thread_bots.get(s.active_thread_id.as_ref()) == Some(&a.id))
                    .or_else(|| active.next())
                    .cloned()
            }
        })
    });
    (
        agent,
        dynamic(move || {
            let mut menu = dropdown_menu().trigger(
                button()
                    .test_id(id)
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Outline)
                    .child(
                        agent
                            .get()
                            .map(|a| a.name)
                            .unwrap_or_else(|| crate::ui::locale::l("Choose a bot").into()),
                    )
                    .child(icon().name("chevron-down").size(14.)),
            );
            for a in store
                .read(|s| s.board.agents.clone())
                .into_iter()
                .filter(|a| a.standing == Standing::Active)
            {
                menu = menu.child(dropdown_menu_item().label(a.name).on_select(move |_: &()| {
                    selected.set(Some(a.id.clone()));
                    changed()
                }))
            }
            menu
        }),
    )
}

pub fn channels(store: BokiStore) -> impl IntoElement {
    use crate::board::channel::{Robot, Service};
    let target = signal(SharedString::default());
    let account = signal(SharedString::default());
    let password = signal(SharedString::default());
    let selected = signal(None::<Service>);
    let clear = move || {
        for field in [target, account, password] {
            field.set(SharedString::default())
        }
    };
    let (agent, menu) = bot_picker("channel-bot", store, clear);
    let data = computed(move || store.read(|s| s.board.automation.clone()));
    view().test_id("settings-page-channels").gap_3()
      .child(section_heading(crate::ui::locale::l("Channels"),1))
      .child(personal_wechat(store))
      .child(body_text(crate::ui::locale::l("Forward final answers from one bot. Incoming commands, tool requests and approvals stay off.")))
      .child(menu)
      .child(dynamic(move||{
          let Some(a)=agent.get() else{return caption_text(crate::ui::locale::l("Create an active bot first.")).into_element()};
          let current=data.get();
          let mut panel=view().gap_3();
          if let Some(route)=current.routes.get(&a.id){
              panel=panel.child(body_text(format!("{} → {}",a.name,crate::board::channel::label(route))))
               .child(manage(store,"channel-disable",crate::ui::locale::l("Stop forwarding"),Control::Feishu{bot:a.id.clone(),recipient:None}));
          } else {
              let id=a.id.clone();
              let service=selected.get();
              let mut types=dropdown_menu().trigger(button().test_id("channel-service").variant(ButtonVariant::Outline)
                .child(service.map_or(crate::ui::locale::l("Feishu"),Service::name)).child(icon().name("chevron-down").size(14.)));
              for choice in [None,Some(Service::DingTalk),Some(Service::WeCom)]{
                  types=types.child(dropdown_menu_item().label(choice.map_or(crate::ui::locale::l("Feishu"),Service::name)).on_select(move|_:&()|{clear();selected.set(choice)}));
              }
              panel=panel.child(types);
              let (recipient,hint)=match service{
                None=>(crate::ui::locale::l("Open ID"),crate::ui::locale::l("Configure lark-cli as a bot on this device.")),
                Some(Service::WeCom)=>(crate::ui::locale::l("Chat ID"),crate::ui::locale::l("Use a registered WeCom robot for a direct chat.")),
                Some(Service::DingTalk)=>(crate::ui::locale::l("Staff ID"),crate::ui::locale::l("Use an approved DingTalk enterprise robot with direct messaging enabled.")),
              };
              panel=panel.child(caption_text(hint));
              if let Some(platform)=service{
                  let title=match platform{Service::DingTalk=>crate::ui::locale::l("App key"),Service::WeCom=>crate::ui::locale::l("Bot ID")};
                  panel=panel.child(field("channel-account",title,title,account))
                    .child(super::workbench::secret_field_input("channel-secret",crate::ui::locale::l("Secret"),crate::ui::locale::l("Robot secret"),password));
              }
              let identity=store.read(|s|s.connections.get(&crate::connectors::Provider::Feishu).cloned());
              let unlinked=service.is_none()&&!matches!(identity,Some(crate::connectors::State::Connected{..}));
              if unlinked{
                  panel=panel.child(action_button("channel-connect-account",crate::ui::locale::l("Connections"),ButtonVariant::Outline,ButtonSize::Sm,None,false,move||store.set_desktop_tab(DesktopTab::Connections)));
              }
              if service.is_none() && let Some(crate::connectors::State::Connected{account,..})=identity.clone(){
                    panel=panel.child(action_button("channel-use-account",crate::ui::locale::l("Use connected account"),ButtonVariant::Outline,ButtonSize::Sm,None,false,move||target.set(account.clone().into())));
              }
              panel=panel.child(field("channel-address",recipient,recipient,target))
                .child(action_button("channel-enable",crate::ui::locale::l("Enable forwarding"),ButtonVariant::Default,ButtonSize::Sm,None,
                    move||unlinked||target.get().trim().is_empty()||(service.is_some()&&(account.get().trim().is_empty()||password.get().is_empty()))||store.read(|s|s.board_busy||s.maintenance_lock.blocks_mutations()),
                    move||{
                        let recipient=target.get_untracked().trim().to_owned();
                        let action=if let Some(service)=service{
                            let secret=zeroize::Zeroizing::new(password.get_untracked().to_string());
                            password.set(SharedString::default());
                            Control::Robot{bot:id.clone(),config:Robot{service,account:account.get_untracked().trim().to_owned(),recipient,secret}}
                        }else{
                            let Some(crate::connectors::State::Connected{account,profile})=identity.clone() else{return};
                            Control::Feishu{bot:id.clone(),recipient:Some(crate::board::channel::FeishuRoute{owner:account,app_id:profile,recipient})}
                        };
                        send(store,action);
                    }));
          }
          panel=panel.child(section_heading(crate::ui::locale::l("Recent deliveries"),2));
          if let Some(rows)=current.deliveries.get(&a.id){
              for d in rows{
                  let mut row=view().flex_row().gap_2().child(caption_text(format!("{} · {} · {}",d.channel,d.id,crate::ui::locale::l(d.state))));
                  if d.resend && current.routes.contains_key(&a.id){
                      row=row.child(manage(store,"channel-resend",crate::ui::locale::l("Send again"),Control::Resend(d.id.clone())))
                  }
                  panel=panel.child(row)
              }
          } else {panel=panel.child(caption_text(crate::ui::locale::l("No deliveries yet.")))}
          panel.into_element()
      }))
}

fn personal_wechat(store: BokiStore) -> impl IntoElement {
    use crate::wechat::{Command, State};
    let draft = signal(SharedString::default());
    let state = computed(move || store.read(|s| s.wechat.clone()));
    cleanup(move || {
        if store.read_untracked(|s| {
            matches!(
                s.wechat,
                State::Starting | State::Challenge(_) | State::Scanned
            )
        }) {
            store.wechat(Command::Cancel)
        }
    });
    let busy = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    let control = move |id: &'static str, label: &'static str, cmd: fn() -> Command| {
        action_button(
            id,
            label,
            ButtonVariant::Outline,
            ButtonSize::Sm,
            None,
            busy,
            move || store.wechat(cmd()),
        )
    };
    view().gap_2().test_id("wechat-section")
     .child(section_heading(crate::ui::locale::l("Personal WeChat"),2))
     .child(caption_text(crate::ui::locale::l("Scan with WeChat to send messages to yourself. Messages from WeChat cannot start tasks.")))
     .child(dynamic(move||{
        let status=state.get();
        let mut panel=view().gap_2();
        match &status{
            State::Off|State::Expired=>{
                panel=panel.child(control("wechat-connect",if status==State::Off{crate::ui::locale::l("Connect WeChat")}else{crate::ui::locale::l("Reconnect WeChat")},||Command::Connect));
            }
            State::Starting|State::Challenge(_)|State::Scanned=>{
                let auth=match &status{
                    State::Challenge(value)=>super::qr("wechat-signin-qr",crate::ui::locale::l("Scan with WeChat"),value,3),
                    State::Scanned=>body_text(crate::ui::locale::l("Confirm on your phone.")).into_element(),
                    _=>loading_spinner("wechat-loading",crate::ui::locale::l("Preparing QR code")).into_element(),
                };
                panel=panel.test_id("wechat-signin").child(auth).child(control("wechat-signin-cancel",crate::ui::locale::l("Cancel"),||Command::Cancel));
            }
            State::WaitingHello=>panel=panel.child(body_text(crate::ui::locale::l("Send a message to the bot in WeChat to complete the connection."))),
            State::Locked|State::Removing=>{
                panel=panel.child(body_text(if status==State::Removing{crate::ui::locale::l("WeChat disconnected. Unlock the key store to finish cleanup.")}else{crate::ui::locale::l("Unlock the key store to restore WeChat.")}))
                  .child(control("wechat-unlock-retry",crate::ui::locale::l("Retry"),||Command::Retry));
                #[cfg(target_os="macos")]
                {panel=panel.child(control("wechat-authorize",crate::ui::locale::l("Request WeChat Keychain access"),||Command::Authorize));}
            }
            State::Problem(reason)=>panel=panel.child(body_text(crate::ui::locale::l(reason))).child(control("wechat-retry",crate::ui::locale::l("Try again"),||Command::Retry)),
            State::Connected|State::Sent|State::Sending=>{
                panel=panel.child(caption_text(if status==State::Sent{crate::ui::locale::l("Sent to your WeChat.")}else{crate::ui::locale::l("Connected")}))
                 .child(field("wechat-message",crate::ui::locale::l("Message to myself"),crate::ui::locale::l("Write a message"),draft))
                 .child(action_button("wechat-send",crate::ui::locale::l("Send to myself"),ButtonVariant::Outline,ButtonSize::Sm,None,
                  move||busy.get()||state.get()==State::Sending||draft.get().trim().is_empty(),
                  move||store.wechat(Command::Send(draft.get_untracked().trim().to_owned()))));
            }
        }
        if matches!(status,State::WaitingHello|State::Problem(_)|State::Connected|State::Sent){
            panel=panel.child(action_button("wechat-disconnect",crate::ui::locale::l("Disconnect"),ButtonVariant::Ghost,ButtonSize::Sm,None,busy,move||{
                draft.set(SharedString::default());store.wechat(Command::Disconnect)
            }));
        }
        panel
     }))
}

pub fn abilities(store: BokiStore) -> impl IntoElement {
    let (agent, menu) = bot_picker("abilities-bot", store, || {});
    let rules = computed(move || store.read(|s| s.board.automation.rules.clone()));
    let servers = computed(move || store.read(|s| s.mcp_servers.clone()));
    let busy =
        computed(move || store.read(|s| s.board_busy || s.maintenance_lock.blocks_mutations()));
    view()
        .test_id("abilities-page")
        .gap_3()
        .child(section_heading(
            || super::settings::tr("settings.page.abilities"),
            1,
        ))
        .child(menu)
        .child(dynamic(move || {
            let Some(a) = agent.get() else {
                return caption_text(crate::ui::locale::l("No active bots.")).into_element();
            };
            view()
                .gap_2()
                .child(body_text(crate::ui::locale::local_format!(
                    "{} · autonomous work",
                    "{} · 自主工作",
                    "{} · 自主工作",
                    a.name
                )))
                .child(setting_switch(
                    "bot-auto",
                    crate::ui::locale::l("Allow autonomous work"),
                    a.mode == Mode::Auto,
                    busy,
                    move |v| {
                        send(
                            store,
                            Control::Mode {
                                bot: a.id.clone(),
                                mode: if *v { Mode::Auto } else { Mode::Observe },
                            },
                        )
                    },
                ))
                .child(caption_text(crate::ui::locale::l(
                    "Tool approvals and standing rules still apply.",
                )))
                .into_element()
        }))
        .child(section_heading(
            crate::ui::locale::l("Tool access by bot"),
            2,
        ))
        .child(dynamic(move || {
            let mut panel = view().gap_2();
            let enabled = servers
                .get()
                .into_iter()
                .filter(|m| m.enabled)
                .collect::<Vec<_>>();
            if enabled.is_empty() {
                panel = panel.child(caption_text(crate::ui::locale::l(
                    "No enabled MCP servers.",
                )))
            }
            for m in enabled {
                panel = panel.child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(body_text(m.name))
                        .child(tool_menu(store, m.id, m.url)),
                );
            }
            panel
        }))
        .child(disconnected_tools(store))
        .child(action_button(
            "abilities-manage",
            crate::ui::locale::l("Manage MCP servers"),
            ButtonVariant::Outline,
            ButtonSize::Sm,
            Some("plug"),
            busy,
            move || store.set_desktop_tab(DesktopTab::Mcp),
        ))
        .child(section_heading(
            crate::ui::locale::l("Standing rules · all bots"),
            2,
        ))
        .child(dynamic(move || {
            let mut panel = view().gap_2();
            if rules.get().is_empty() {
                panel = panel.child(caption_text(crate::ui::locale::l("No standing rules.")))
            }
            for rule in rules.get() {
                panel = panel.child(
                    view()
                        .flex_row()
                        .gap_2()
                        .items_center()
                        .child(body_text(format!(
                            "{:?} · {} · {:?}",
                            rule.scope(),
                            rule.action(),
                            rule.target()
                        )))
                        .child(manage(
                            store,
                            "abilities-revoke",
                            crate::ui::locale::l("Revoke"),
                            Control::Revoke(rule),
                        )),
                )
            }
            panel
        }))
}
