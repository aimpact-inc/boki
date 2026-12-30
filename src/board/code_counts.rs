//! What the Chief is told about Code: how many things wait there for the owner, and nothing else.
//!
//! Its answer is in its main conversation, which a paired phone can read, and stays there for the
//! model to repeat. So no name, title, path, branch or reason may be in it.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use byok_bot_collaboration::rules::Source;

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

/// What the owner lets the Chief hear, at one moment.
pub struct CodeForChief {
    /// None: nobody can tell now.
    pub waits: Option<CodeWaits>,
    /// That the owner still says so, and for the same folders.
    pub consents: Vec<RowCheck>,
}

#[derive(Default, Serialize, Deserialize)]
struct Told {
    /// The [`ChiefAssignment::revision`]. Another Chief has heard nothing.
    assignment: u64,
    last: Numbers,
    /// On their way, the oldest first. Those of a turn that ends well become `last`.
    sent: Vec<Sent>,
}

#[derive(Serialize, Deserialize)]
struct Sent {
    turn: TurnId,
    /// Of the message. The same one again brings nothing to the Chief.
    request: String,
    numbers: Numbers,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Numbers {
    open: BTreeSet<String>,
    /// The Chief was told that nobody knows, and `open` says nothing.
    unknown: bool,
}

/// What goes with a message to the Chief.
pub(crate) struct CodeNews {
    pub block: String,
    bot: BotId,
    /// It may only go while these are as they were.
    checks: Vec<RowCheck>,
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
            checks: vec![],
            after: None,
        }
    }
}

impl ChannelsStore {
    /// The assignment of the Chief of everything, when that is this bot. The Chief of a channel has
    /// no claim on the projects.
    async fn chief_of_all(
        &self,
        bot: &BotId,
    ) -> Result<Option<Versioned<ChiefAssignment>>, ChannelError> {
        let row = self.load_chief_assignment(&BoardScope::Global).await?;
        Ok(row.filter(|it| it.value.bot_id.as_ref() == Some(bot)))
    }

    pub(crate) async fn is_chief_of_all(&self, bot: &BotId) -> Result<bool, ChannelError> {
        Ok(self.chief_of_all(bot).await?.is_some())
    }

    /// For a message of the owner to the Chief. None: there is nothing that it has not heard.
    pub(crate) async fn code_news(
        &self,
        bots: &Reader,
        bot: &BotId,
        code: CodeForChief,
    ) -> Result<Option<CodeNews>, ChannelError> {
        let Some(chief) = self.chief_of_all(bot).await? else {
            return Ok(None);
        };
        let (assignment, waits) = (chief.value.revision, code.waits);
        let mut checks = code.consents;
        checks.push(RowCheck {
            area: CHIEF_AREA.into(),
            key: BoardScope::Global.key(),
            revision: chief.revision,
        });
        let row: Option<Versioned<Told>> =
            load_json(&*self.store, &self.tenant, TOLD_AREA, bot.as_str()).await?;
        let expected = row.as_ref().map(|it| it.revision);
        let mut told = row
            .map(|it| it.value)
            .filter(|it| it.assignment == assignment)
            .unwrap_or_default();
        told.assignment = assignment;
        for sent in std::mem::take(&mut told.sent) {
            match bots.turn_end(&self.tenant, &sent.turn).await? {
                None => told.sent.push(sent),
                Some(end) if !matches!(end.ending, Ending::Succeeded { .. }) => {}
                Some(_) if sent.numbers.unknown => told.last.unknown = true,
                Some(_) => told.last = sent.numbers,
            }
        }
        let is_unknown = match told.sent.last() {
            Some(sent) => sent.numbers.unknown,
            None => told.last.unknown,
        };
        let mut sent = told.sent.iter().rev().map(|it| &it.numbers);
        let known = &sent.find(|it| !it.unknown).unwrap_or(&told.last).open;
        let open: Option<BTreeSet<String>> = waits.as_ref().map(|it| it.keys().cloned().collect());
        let is_same = match &open {
            None => is_unknown,
            Some(open) => !is_unknown && open == known,
        };
        if is_same {
            return Ok(None);
        }
        let counts = match waits {
            None => json!("unknown"),
            Some(waits) => {
                let count = |kind| {
                    let of_kind = || waits.iter().filter(move |(_, it)| **it == kind);
                    let new = of_kind().filter(|(id, _)| !known.contains(*id)).count();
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
            checks,
            after: Some((
                expected,
                told,
                Numbers {
                    unknown: open.is_none(),
                    open: open.unwrap_or_default(),
                },
            )),
        }))
    }

    /// Whether the owner still wants this Chief to hear it. The message may have waited since.
    pub(crate) async fn may_hear(&self, news: &CodeNews) -> bool {
        for check in &news.checks {
            let row = self.store.load_row(&self.tenant, &check.area, &check.key);
            if !matches!(row.await, Ok(Some(row)) if row.revision == check.revision) {
                return false;
            }
        }
        true
    }

    /// The message is with the Host, as this turn. When this is not kept, the Chief only hears the
    /// same again.
    pub(crate) async fn code_news_sent(
        &self,
        bots: &Reader,
        news: CodeNews,
        turn: TurnId,
        request: &str,
    ) -> Result<(), ChannelError> {
        // The owner can have changed their mind, or sent a message again that the Host has already.
        let source = bots.turn(&self.tenant, &turn).await?.map(|it| it.source);
        let went = matches!(source, Some(Source::Owner { messages, .. })
            if messages.iter().any(|it| it.quoted.contains(&news.block)));
        if !went {
            return Ok(());
        }
        let Some((expected, mut told, now)) = news.after else {
            return Ok(());
        };
        // That one can have had the very same numbers.
        let is_again = told.sent.iter().any(|it| it.request == request);
        if is_again || bots.turn_end(&self.tenant, &turn).await?.is_some() {
            return Ok(());
        }
        told.sent.push(Sent {
            turn,
            request: request.to_owned(),
            numbers: now,
        });
        let row = json_change(TOLD_AREA, news.bot.to_string(), expected, &told, vec![])?;
        write_rows(&*self.store, &self.tenant, vec![], vec![row]).await?;
        Ok(())
    }
}
