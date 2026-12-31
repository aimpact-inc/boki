//! Owner operations are issued to SDK services. Platform delivery state comes from the SDK outbox.
use super::*;
use byok_bot_collaboration::messaging::{Allowed, Content, Messaging, Shown};
use byok_bot_collaboration::{
    dream::{Dream, Dreaming, Nightly},
    routine::{New, Routines},
    rules::{Choice, Edit, Live, Mode, Prompt, Routine, Rule, Title},
    store::Bots,
    views::{PAGE_MAX, Views},
};
use byok_host::schedule::{Fields, Schedule};
pub(crate) const TOOLS: &str = "boki.tools";
const TASK_MODEL: &str = "boki.task_provider";
const SPECIALIST: &str = "boki.specialist_provider";
const LEAD_MODEL: &str = "boki.lead_model";
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadModel {
    pub provider: String,
    pub low_effort: bool,
}
const EFFORT: &str = "boki.effort";
/// How long a bot thinks. It counts only with the model that it was chosen for, because the levels
/// of another one can differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Effort {
    /// What the bot calls that model, also when it uses it without a choice of the owner.
    pub provider: String,
    pub level: String,
}
const BRIEFING: &str = "boki.chief_provider";
const MODEL: &str = "boki.preferred_provider";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    Robot {
        bot: String,
        config: messaging::Robot,
    },
    Feishu {
        bot: String,
        recipient: Option<messaging::FeishuRoute>,
    },
    Resend(String),
    Tool {
        bot: String,
        id: String,
        url: String,
        attach: bool,
    },
    LeadModel {
        bot: String,
        choice: Option<LeadModel>,
    },
    Effort {
        bot: String,
        choice: Option<Effort>,
    },
    TaskModel {
        bot: String,
        provider: Option<String>,
    },
    SpecialistModel {
        bot: String,
        provider: Option<String>,
    },
    ChiefModel {
        bot: String,
        provider: Option<String>,
    },
    Model {
        bot: String,
        provider: Option<String>,
    },
    Mode {
        bot: String,
        mode: Mode,
    },
    Thread {
        thread: String,
        op: ThreadOp,
    },
    Schedule {
        bot: String,
        id: String,
        prompt: String,
        hour: i8,
        minute: i8,
        zone: String,
    },
    Routine {
        id: String,
        edit: Edit,
    },
    Dream {
        bot: String,
        night: Option<Nightly>,
    },
    Revoke(Rule),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadOp {
    Rename(String),
    Close,
    Reopen,
    Clear,
    Read(TurnId),
    Review(TurnId, Choice),
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Automation {
    pub routes: BTreeMap<String, Allowed>,
    pub deliveries: BTreeMap<String, Vec<DeliveryRow>>,
    pub tools: BTreeMap<String, BTreeMap<String, String>>,
    pub routines: Vec<Routine>,
    pub dreams: BTreeMap<BotId, Dream>,
    pub rules: Vec<Rule>,
    pub lead_models: BTreeMap<String, LeadModel>,
    pub task_models: BTreeMap<String, String>,
    pub specialist_models: BTreeMap<String, String>,
    pub chief_models: BTreeMap<String, String>,
    pub models: BTreeMap<String, String>,
    pub efforts: BTreeMap<String, Effort>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRow {
    pub id: String,
    pub platform: String,
    pub at: u64,
    pub state: &'static str,
    pub resend: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadInfo {
    /// What the owner called it, for where its bot is known; elsewhere the name of the bot leads.
    pub title: String,
    pub open: bool,
    pub model: Option<String>,
    pub last: Option<TurnId>,
    pub review: Option<TurnId>,
}
fn problem(e: impl ToString) -> ChannelError {
    ChannelError::InvalidParams(e.to_string())
}

impl ChannelsStore {
    pub async fn tool_choices(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<BTreeMap<String, String>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, TOOLS, id.as_str()).await
    }
    pub async fn preferred(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<Option<String>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, MODEL, id.as_str()).await
    }
    async fn effort(&self, id: &BotId) -> Result<Option<Versioned<Option<Effort>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, EFFORT, id.as_str()).await
    }
    pub async fn task_model(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<Option<String>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, TASK_MODEL, id.as_str()).await
    }
    async fn specialist(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<Option<String>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, SPECIALIST, id.as_str()).await
    }
    async fn briefing(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<Option<String>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, BRIEFING, id.as_str()).await
    }
    pub(super) async fn lead_config(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<Option<LeadModel>>>, ChannelError> {
        load_json(&*self.store, &self.tenant, LEAD_MODEL, id.as_str()).await
    }
    pub async fn lead_model(
        &self,
        bot: &BotId,
        root: &TurnId,
    ) -> Result<Option<(LeadModel, Vec<RowCheck>)>, ChannelError> {
        let Some(config) = self.lead_config(bot).await? else {
            return Ok(None);
        };
        let Some(choice) = config.value else {
            return Ok(None);
        };
        let Some(dispatch) = load_json::<LeadDispatch>(
            &*self.store,
            &self.tenant,
            LEAD_DISPATCH_AREA,
            root.as_str(),
        )
        .await?
        else {
            return Ok(None);
        };
        if &dispatch.value.bot_id != bot || dispatch.value.delivery_id != root.as_str() {
            return Ok(None);
        }
        let Some(topic) = self.load_topic(&dispatch.value.topic_id).await? else {
            return Ok(None);
        };
        if topic.value.archived
            || !matches!(
                decide_lead_delivery(&topic.value, &dispatch.value),
                LeadDeliveryOutcome::Delivered { .. }
            )
        {
            return Ok(None);
        }
        Ok(Some((
            choice,
            vec![
                RowCheck {
                    area: LEAD_MODEL.into(),
                    key: bot.to_string(),
                    revision: config.revision,
                },
                RowCheck {
                    area: LEAD_DISPATCH_AREA.into(),
                    key: root.to_string(),
                    revision: dispatch.revision,
                },
                RowCheck {
                    area: TOPIC_AREA.into(),
                    key: dispatch.value.topic_id,
                    revision: topic.revision,
                },
            ],
        )))
    }
    /// The model of the next turn, and how long it thinks where that is the bot's own model.
    pub async fn model_and_basis(
        &self,
        id: &BotId,
        is_main: bool,
        next: Option<(&TurnId, &TurnId)>,
    ) -> Result<(Option<String>, Option<Effort>, Vec<RowCheck>), ChannelError> {
        if !is_main
            && let Some(chosen) = self.task_model(id).await?
            && chosen.value.is_some()
        {
            return Ok((
                chosen.value,
                None,
                vec![RowCheck {
                    area: TASK_MODEL.into(),
                    key: id.to_string(),
                    revision: chosen.revision,
                }],
            ));
        }
        // Only the exact main turn to which this assignment bound a BBS page
        // can use the briefing profile. Other conversations keep their selection.
        if let Some((turn, _)) = next
            && let Some(selected) = self.briefing(id).await?
            && selected.value.is_some()
        {
            for (scope, rev) in self.list_chief_scopes_for_bot(id).await? {
                let cursor = self.load_chief_cursor(&scope, id).await?;
                if cursor.value.pending.as_ref().is_some_and(|page| {
                    page.in_flight_turn_id.as_ref() == Some(turn) && page.assignment_revision == rev
                }) && let Some(a) = self.load_chief_assignment(&scope).await?
                    && a.value.bot_id.as_ref() == Some(id)
                    && a.value.revision == rev
                {
                    return Ok((
                        selected.value,
                        None,
                        vec![
                            RowCheck {
                                area: BRIEFING.into(),
                                key: id.to_string(),
                                revision: selected.revision,
                            },
                            RowCheck {
                                area: CHIEF_CURSOR_AREA.into(),
                                key: cursor.value.key(),
                                revision: cursor.revision,
                            },
                            RowCheck {
                                area: CHIEF_AREA.into(),
                                key: scope.key(),
                                revision: a.revision,
                            },
                        ],
                    ));
                }
            }
        }
        // Use the Host assignment, never a user-provided role name or message.
        if let Some((_, root)) = next
            && let Some(selected) = self.specialist(id).await?
            && selected.value.is_some()
            && let Some(job) = self.specialist_job(id, root).await?
        {
            return Ok((
                selected.value,
                None,
                vec![
                    job,
                    RowCheck {
                        area: SPECIALIST.into(),
                        key: id.to_string(),
                        revision: selected.revision,
                    },
                ],
            ));
        }
        let mut basis = Vec::new();
        let mut check = |area: &str, revision| {
            basis.push(RowCheck {
                area: area.into(),
                key: id.to_string(),
                revision,
            });
        };
        let preferred = self.preferred(id).await?.and_then(|row| {
            check(MODEL, row.revision);
            row.value
        });
        let effort = self.effort(id).await?.and_then(|row| {
            check(EFFORT, row.revision);
            row.value
        });
        Ok((preferred, effort, basis))
    }
}

pub struct Timers {
    pub(crate) messaging: Messaging,
    routines: Routines,
    dreams: Dreaming,
}
impl Timers {
    pub fn new(turns: &Turns, board: &ChannelsStore) -> Self {
        let bots = Bots::new(turns.runs().clone());
        Self {
            messaging: Messaging::new(board.store.clone(), turns.actions().clone()),
            routines: Routines::new(bots.clone()),
            dreams: Dreaming::new(bots),
        }
    }
    pub async fn advance(&self, now: u64) {
        match self.routines.advance(now).await {
            Ok(errors) => {
                for (_, error) in errors {
                    log::warn!("routine: {error}")
                }
            }
            Err(e) => log::warn!("routine scheduler: {e}"),
        }
        match self.dreams.advance(now).await {
            Ok(errors) => {
                for (_, error) in errors {
                    log::warn!("dreaming: {error}")
                }
            }
            Err(e) => log::warn!("dream scheduler: {e}"),
        }
    }
    pub async fn next(&self, turns: &Turns) -> Option<u64> {
        [
            turns.next_wake().await,
            turns.actions().next_wake().await,
            self.routines.next_wake().await,
            self.dreams.next_wake().await,
            self.messaging.next_wake().await,
        ]
        .into_iter()
        .filter_map(|v| v.ok().flatten())
        .min()
    }
}

impl Coordinator<'_> {
    pub async fn automation(&self, agents: &[Agent]) -> Result<Automation, ChannelError> {
        let views = Views::new(self.board.store.clone());
        let timers = Timers::new(self.turns, self.board);
        let tenant = &self.board.tenant;
        let mut out = Automation::default();
        for a in agents.iter().filter(|a| a.standing != Standing::Archived) {
            let id = BotId::new(a.id.clone()).map_err(problem)?;
            if let Some(route) = timers.messaging.allowed(tenant, &id).await? {
                out.routes.insert(a.id.clone(), route);
            }
            let rows = timers
                .messaging
                .deliveries(tenant, &id, 12)
                .await?
                .into_iter()
                .filter(|d| matches!(d.content, Content::Answer { .. }))
                .map(|d| {
                    let (state, resend) = match d.shown(self.now) {
                        Shown::Arrived => ("Delivered", false),
                        Shown::OnItsWay => ("Sending", false),
                        Shown::Superseded => ("Replaced by a newer one", false),
                        Shown::Refused(_) => ("Not delivered", true),
                        Shown::Unknown => (
                            "May not have arrived. Look there before sending again.",
                            true,
                        ),
                    };
                    DeliveryRow {
                        id: d.id,
                        platform: d.platform,
                        at: d.created_at,
                        state,
                        resend,
                    }
                })
                .collect::<Vec<_>>();
            if !rows.is_empty() {
                out.deliveries.insert(a.id.clone(), rows);
            }
            if let Some(v) = self.board.tool_choices(&id).await? {
                out.tools.insert(a.id.clone(), v.value);
            }
            let dream = timers.dreams.get(tenant, &id).await?;
            out.dreams.insert(id.clone(), dream);
            if let Some(v) = self.board.preferred(&id).await?.and_then(|row| row.value) {
                out.models.insert(a.id.clone(), v);
            }
            if let Some(v) = self.board.effort(&id).await?.and_then(|row| row.value) {
                out.efforts.insert(a.id.clone(), v);
            }
            if let Some(v) = self.board.lead_config(&id).await?.and_then(|r| r.value) {
                out.lead_models.insert(a.id.clone(), v);
            }
            if let Some(v) = self.board.task_model(&id).await?.and_then(|r| r.value) {
                out.task_models.insert(a.id.clone(), v);
            }
            if let Some(v) = self.board.specialist(&id).await?.and_then(|r| r.value) {
                out.specialist_models.insert(a.id.clone(), v);
            }
            if let Some(v) = self.board.briefing(&id).await?.and_then(|row| row.value) {
                out.chief_models.insert(a.id.clone(), v);
            }
            let mut after = None;
            loop {
                let page = views
                    .routines(tenant, self.owner, &id, after.as_ref(), PAGE_MAX)
                    .await?;
                out.routines
                    .extend(page.items.into_iter().map(|v| v.routine));
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
        }
        let mut after = None;
        loop {
            let page = views
                .rules(tenant, self.owner, after.as_ref(), PAGE_MAX)
                .await?;
            out.rules
                .extend(page.items.into_iter().filter(Rule::is_allowed));
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        out.routines.sort_by_key(|r| r.next.unwrap_or(u64::MAX));
        Ok(out)
    }
    pub(super) async fn control(&self, action: Control) -> Result<String, ChannelError> {
        let t = &self.board.tenant;
        let now = self.now;
        let owner = self.owner;
        let timers = Timers::new(self.turns, self.board);
        let intent = match action {
            Control::Robot { .. } => {
                return Err(problem("Robot connections require the desktop host."));
            }
            Control::Feishu { bot, recipient } => {
                let id = BotId::new(&bot).map_err(problem)?;
                match recipient {
                    Some(target) => timers
                        .messaging
                        .allow(t, owner, &id, "feishu".into(), target.encode()?)
                        .await
                        .map_err(problem)?,
                    None => timers
                        .messaging
                        .disallow(t, owner, &id)
                        .await
                        .map_err(problem)?,
                }
                return Ok(bot);
            }
            Control::Resend(id) => {
                return timers.messaging.again(t, owner, &id).await.map_err(problem);
            }
            Control::Tool {
                bot,
                id,
                url,
                attach,
            } => {
                let bot = BotId::new(bot).map_err(problem)?;
                if self
                    .turns
                    .profile(t, &bot)
                    .await?
                    .is_none_or(|p| p.owner != *owner)
                {
                    return Err(ChannelError::NotFound);
                }
                let old = self.board.tool_choices(&bot).await?;
                let revision = old.as_ref().map(|v| v.revision);
                let mut chosen = old.map(|v| v.value).unwrap_or_default();
                if attach {
                    chosen.insert(id, url);
                } else {
                    chosen.remove(&id);
                }
                if chosen.len() > 16 {
                    return Err(problem("Select up to 16 remote toolsets per bot"));
                }
                let change = json_change(TOOLS, bot.to_string(), revision, &chosen, vec![])?;
                write_rows(&*self.board.store, t, vec![], vec![change]).await?;
                return Ok(bot.to_string());
            }
            Control::LeadModel { bot, choice } => {
                let id = BotId::new(bot).map_err(problem)?;
                if self
                    .turns
                    .profile(t, &id)
                    .await?
                    .is_none_or(|p| p.owner != *owner)
                {
                    return Err(ChannelError::NotFound);
                }
                let rev = self.board.lead_config(&id).await?.map(|r| r.revision);
                let change = json_change(LEAD_MODEL, id.to_string(), rev, &choice, vec![])?;
                write_rows(&*self.board.store, t, vec![], vec![change]).await?;
                return Ok(id.to_string());
            }
            Control::Effort { bot, choice } => {
                let id = BotId::new(bot).map_err(problem)?;
                if self
                    .turns
                    .profile(t, &id)
                    .await?
                    .is_none_or(|p| p.owner != *owner)
                {
                    return Err(ChannelError::NotFound);
                }
                let revision = self.board.effort(&id).await?.map(|row| row.revision);
                let change = json_change(EFFORT, id.to_string(), revision, &choice, vec![])?;
                write_rows(&*self.board.store, t, vec![], vec![change]).await?;
                return Ok(id.to_string());
            }
            op @ (Control::Model { .. }
            | Control::TaskModel { .. }
            | Control::ChiefModel { .. }
            | Control::SpecialistModel { .. }) => {
                let (area, bot, provider) = match op {
                    Control::TaskModel { bot, provider } => (TASK_MODEL, bot, provider),
                    Control::SpecialistModel { bot, provider } => (SPECIALIST, bot, provider),
                    Control::ChiefModel { bot, provider } => (BRIEFING, bot, provider),
                    Control::Model { bot, provider } => (MODEL, bot, provider),
                    _ => unreachable!(),
                };
                let id = BotId::new(bot).map_err(problem)?;
                if self
                    .turns
                    .profile(t, &id)
                    .await?
                    .is_none_or(|p| p.owner != *owner)
                {
                    return Err(ChannelError::NotFound);
                }
                let revision =
                    load_json::<Option<String>>(&*self.board.store, t, area, id.as_str())
                        .await?
                        .map(|r| r.revision);
                let change = json_change(area, id.to_string(), revision, &provider, vec![])?;
                write_rows(&*self.board.store, t, vec![], vec![change]).await?;
                return Ok(id.to_string());
            }
            Control::Mode { bot, mode } => Intent::SetMode {
                bot: BotId::new(bot).map_err(problem)?,
                mode,
            },
            Control::Thread { thread, op } => {
                let thread = ThreadId::new(thread).map_err(problem)?;
                match op {
                    ThreadOp::Rename(s) => Intent::RenameThread {
                        thread,
                        title: Title::new(s).map_err(problem)?,
                    },
                    ThreadOp::Close => Intent::CloseThread {
                        thread,
                        routine_active: false,
                    },
                    ThreadOp::Reopen => Intent::ReopenThread { thread },
                    ThreadOp::Clear => Intent::ClearContext { thread },
                    ThreadOp::Read(result) => Intent::ViewThread { thread, result },
                    ThreadOp::Review(result, choice) => Intent::ReviewThread {
                        thread,
                        live: Live::default(),
                        result,
                        choice,
                    },
                }
            }
            Control::Schedule {
                bot,
                id,
                prompt,
                hour,
                minute,
                zone,
            } => {
                let new = New {
                    bot: BotId::new(bot).map_err(problem)?,
                    id: ThreadId::new(id.clone()).map_err(problem)?,
                    prompt: Prompt::new(prompt).map_err(problem)?,
                    schedule: Schedule::try_from(Fields {
                        hour,
                        minute,
                        tz: zone,
                        days_of_week: None,
                        day_of_month: None,
                        month: None,
                    })
                    .map_err(problem)?,
                    work_class: None,
                };
                timers
                    .routines
                    .create(t, owner, &new, now)
                    .await
                    .map_err(problem)?;
                return Ok(id);
            }
            Control::Routine { id, edit } => {
                timers
                    .routines
                    .edit(
                        t,
                        owner,
                        &ThreadId::new(id.clone()).map_err(problem)?,
                        &edit,
                        now,
                    )
                    .await
                    .map_err(problem)?;
                return Ok(id);
            }
            Control::Dream { bot, night } => {
                let id = BotId::new(bot).map_err(problem)?;
                match night {
                    Some(schedule) => timers.dreams.enable(t, owner, &id, &schedule, now).await,
                    None => timers.dreams.disable(t, owner, &id).await,
                }
                .map_err(problem)?;
                return Ok(id.to_string());
            }
            Control::Revoke(rule) => Intent::Revoke {
                by: owner.clone(),
                scope: rule.scope().clone(),
                action: rule.action().to_owned(),
                connection: rule.target().connection().map(str::to_owned),
            },
        };
        self.turns
            .command(t, owner, &Call::of_host(intent), now)
            .await?;
        Ok(String::new())
    }
}
