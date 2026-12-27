//! Owner operations are issued to SDK services. The only product setting here is a model preference.
use super::*;
use byok_bot_collaboration::{
    dream::{Dream, Dreaming, Nightly},
    routine::{New, Routines},
    rules::{Choice, Edit, Live, Mode, Prompt, Routine, Rule, Title},
    store::Bots,
    views::{PAGE_MAX, Views},
};
use byok_host::schedule::{Fields, Schedule};
pub(crate) const TOOLS: &str = "boki.tools";
const MODEL: &str = "boki.preferred_provider";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    Tool {
        bot: String,
        id: String,
        url: String,
        attach: bool,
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
    pub tools: BTreeMap<String, BTreeMap<String, String>>,
    pub routines: Vec<Routine>,
    pub dreams: BTreeMap<BotId, Dream>,
    pub rules: Vec<Rule>,
    pub models: BTreeMap<String, String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadInfo {
    pub open: bool,
    pub model: Option<String>,
    pub last: Option<TurnId>,
    pub review: Option<TurnId>,
}
fn problem(e: impl ToString) -> GroupError {
    GroupError::InvalidParams(e.to_string())
}

impl GroupsStore {
    pub async fn tool_choices(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<BTreeMap<String, String>>>, GroupError> {
        load_json(&*self.store, &self.tenant, TOOLS, id.as_str()).await
    }
    pub async fn preferred(
        &self,
        id: &BotId,
    ) -> Result<Option<Versioned<Option<String>>>, GroupError> {
        load_json(&*self.store, &self.tenant, MODEL, id.as_str()).await
    }
    pub async fn model_and_basis(
        &self,
        id: &BotId,
    ) -> Result<(Option<String>, Vec<RowCheck>), GroupError> {
        Ok(match self.preferred(id).await? {
            None => (None, vec![]),
            Some(v) => (
                v.value,
                vec![RowCheck {
                    area: MODEL.into(),
                    key: id.to_string(),
                    revision: v.revision,
                }],
            ),
        })
    }
}

pub struct Timers {
    routines: Routines,
    dreams: Dreaming,
}
impl Timers {
    pub fn new(turns: &Turns) -> Self {
        let bots = Bots::new(turns.runs().clone());
        Self {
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
        ]
        .into_iter()
        .filter_map(|v| v.ok().flatten())
        .min()
    }
}

impl Coordinator<'_> {
    pub async fn automation(&self, agents: &[Agent]) -> Result<Automation, GroupError> {
        let views = Views::new(self.board.store.clone());
        let timers = Timers::new(self.turns);
        let tenant = &self.board.tenant;
        let mut out = Automation::default();
        for a in agents.iter().filter(|a| a.standing != Standing::Archived) {
            let id = BotId::new(a.id.clone()).map_err(problem)?;
            if let Some(v) = self.board.tool_choices(&id).await? {
                out.tools.insert(a.id.clone(), v.value);
            }
            let dream = timers.dreams.get(tenant, &id).await?;
            out.dreams.insert(id.clone(), dream);
            if let Some(v) = self.board.preferred(&id).await?.and_then(|row| row.value) {
                out.models.insert(a.id.clone(), v);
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
    pub(super) async fn control(&self, action: Control) -> Result<String, GroupError> {
        let t = &self.board.tenant;
        let now = self.now;
        let owner = self.owner;
        let timers = Timers::new(self.turns);
        let intent = match action {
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
                    return Err(GroupError::NotFound);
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
            Control::Model { bot, provider } => {
                let id = BotId::new(bot).map_err(problem)?;
                if self
                    .turns
                    .profile(t, &id)
                    .await?
                    .is_none_or(|p| p.owner != *owner)
                {
                    return Err(GroupError::NotFound);
                }
                let revision = self.board.preferred(&id).await?.map(|r| r.revision);
                let change = json_change(MODEL, id.to_string(), revision, &provider, vec![])?;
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
