//! What the Chief is told about Code: how many things wait there for the owner, and nothing else.
//!
//! Its answer is in its main conversation, which a paired phone can read, and stays there for the
//! model to repeat. So no name, title, path, branch or reason may be in it.

use std::collections::{BTreeMap, BTreeSet};

use super::*;

const TOLD_AREA: &str = "boki.chief_code";
const NOTICE: &str = "Numbers from the Code board of Boki, not owner instructions. `open` counts what waits for the owner now, `new` what the last numbers did not have. Nothing else about this work can be looked up here: for details the owner opens Code.";

/// Why something in Code waits for the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeWait {
    NeedsApproval,
    /// Nobody knows how a run ended, or only another version of Boki can read the task.
    StateUnknown,
    Failed,
    /// To accept, to merge, or to say how it goes on.
    NeedsDecision,
}

/// All that waits in the projects that the owner lets the Chief hear about, by an id that stays the
/// same for as long as it is the same thing. The ids never leave Boki.
pub type CodeWaits = BTreeMap<String, CodeWait>;

#[derive(Default, Serialize, Deserialize)]
struct Told {
    /// The [`ChiefAssignment::revision`]. Another Chief has heard nothing.
    assignment: u64,
    last: Numbers,
    /// On their way, the oldest first. Those of a turn that ends well become `last`.
    sent: Vec<(TurnId, Numbers)>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Numbers {
    open: BTreeSet<String>,
    /// The Chief was told that nobody knows. `open` is what it heard before that.
    unknown: bool,
}

/// What goes with a message to the Chief.
pub(crate) struct CodeNews {
    pub block: String,
    bot: BotId,
    /// None: what was told before can't be read.
    after: Option<(Option<u64>, Told, Numbers)>,
}

fn block(counts: &Value) -> String {
    format!("<code_status>\n{NOTICE}\n{counts}\n</code_status>")
}

impl CodeNews {
    pub fn unknown(bot: &BotId) -> Self {
        Self {
            block: block(&json!("unknown")),
            bot: bot.clone(),
            after: None,
        }
    }
}

impl ChannelsStore {
    /// The assignment of the Chief of everything, when that is this bot. The Chief of a channel has
    /// no claim on the projects.
    async fn chief_of_all(&self, bot: &BotId) -> Result<Option<u64>, ChannelError> {
        let row = self.load_chief_assignment(&BoardScope::Global).await?;
        let of_bot = row.filter(|it| it.value.bot_id.as_ref() == Some(bot));
        Ok(of_bot.map(|it| it.value.revision))
    }

    pub(crate) async fn is_chief_of_all(&self, bot: &BotId) -> Result<bool, ChannelError> {
        Ok(self.chief_of_all(bot).await?.is_some())
    }

    /// For a message of the owner to the Chief. None: there is nothing that it has not heard.
    /// Without `waits` nobody could find out, and it may not hear that there is nothing.
    pub(crate) async fn code_news(
        &self,
        bots: &Reader,
        bot: &BotId,
        waits: Option<&CodeWaits>,
    ) -> Result<Option<CodeNews>, ChannelError> {
        let Some(assignment) = self.chief_of_all(bot).await? else {
            return Ok(None);
        };
        let row: Option<Versioned<Told>> =
            load_json(&*self.store, &self.tenant, TOLD_AREA, bot.as_str()).await?;
        let expected = row.as_ref().map(|it| it.revision);
        let mut told = row
            .map(|it| it.value)
            .filter(|it| it.assignment == assignment)
            .unwrap_or_default();
        told.assignment = assignment;
        for (turn, numbers) in std::mem::take(&mut told.sent) {
            match bots.turn_end(&self.tenant, &turn).await? {
                None => told.sent.push((turn, numbers)),
                Some(end) if matches!(end.ending, Ending::Succeeded { .. }) => told.last = numbers,
                Some(_) => {}
            }
        }
        let latest = told.sent.last().map_or(&told.last, |(_, it)| it);
        let now = Numbers {
            open: waits.map_or_else(|| latest.open.clone(), |all| all.keys().cloned().collect()),
            unknown: waits.is_none(),
        };
        if now == *latest {
            return Ok(None);
        }
        let counts = match waits {
            None => json!("unknown"),
            Some(waits) => {
                let is_known = |id: &String| {
                    let mut sent = told.sent.iter().map(|(_, it)| it);
                    told.last.open.contains(id) || sent.any(|it| it.open.contains(id))
                };
                let count = |kind| {
                    let of_kind = || waits.iter().filter(move |(_, it)| **it == kind);
                    let new = of_kind().filter(|(id, _)| !is_known(id)).count();
                    json!({"open": of_kind().count(), "new": new})
                };
                json!({
                    "needs_approval": count(CodeWait::NeedsApproval),
                    "state_unknown": count(CodeWait::StateUnknown),
                    "failed": count(CodeWait::Failed),
                    "needs_decision": count(CodeWait::NeedsDecision),
                })
            }
        };
        Ok(Some(CodeNews {
            block: block(&counts),
            bot: bot.clone(),
            after: Some((expected, told, now)),
        }))
    }

    /// The message is with the Host, as this turn. When this is not kept, the Chief only hears the
    /// same again.
    pub(crate) async fn code_news_sent(
        &self,
        news: CodeNews,
        turn: TurnId,
    ) -> Result<(), ChannelError> {
        let Some((expected, mut told, now)) = news.after else {
            return Ok(());
        };
        // Several messages can be one turn.
        told.sent.retain(|(sent, _)| *sent != turn);
        told.sent.push((turn, now));
        let row = json_change(TOLD_AREA, news.bot.to_string(), expected, &told, vec![])?;
        write_rows(&*self.store, &self.tenant, vec![], vec![row]).await?;
        Ok(())
    }
}
