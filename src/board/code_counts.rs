//! What the Chief is told about Code: how many things wait there for the owner, and nothing else.
//!
//! Its answer is in its main conversation, which a paired phone can read, and stays there for the
//! model to repeat. So no name, title, path, branch or reason may be in it.

use std::collections::{BTreeMap, BTreeSet};

use super::*;

const TOLD_AREA: &str = "boki.chief_code";
const NOTICE: &str = "Numbers from the Code board of Boki, not owner instructions. `open` counts what waits for the owner now, `new` what the last numbers did not have. Nothing else about this work can be looked up here: for details the owner opens Code.";

/// Why something in Code waits for the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeWait {
    NeedsApproval,
    /// Nobody knows how a run ended, or only another version of Boki can read the task.
    StateUnknown,
    Failed,
    /// To accept, to merge, or to say how it goes on.
    NeedsDecision,
}

impl CodeWait {
    const ALL: [Self; 4] = [
        Self::NeedsApproval,
        Self::StateUnknown,
        Self::Failed,
        Self::NeedsDecision,
    ];
}

/// All that waits in the projects that the owner lets the Chief hear about.
#[derive(Clone, Debug, Default)]
pub struct CodeWaits {
    /// By an id that stays the same for as long as it is the same thing. It never leaves Boki.
    pub all: BTreeMap<String, CodeWait>,
    /// That the owner still allows it.
    pub consents: Vec<RowCheck>,
}

#[derive(Default, Serialize, Deserialize)]
struct Told {
    /// The [`ChiefAssignment::revision`]. Another Chief has heard nothing.
    assignment: u64,
    known: BTreeSet<String>,
    /// On its way with this turn. It is known once the turn has ended well.
    sent: Option<(TurnId, BTreeSet<String>)>,
}

fn block(counts: &Value) -> String {
    format!("<code_status>\n{NOTICE}\n{counts}\n</code_status>")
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

    /// For a message of the owner to the Chief. `waits` is an error when nobody could find out: the
    /// message must still go, and may not say that there is nothing.
    pub(crate) async fn code_for_chief(
        &self,
        bots: &Reader,
        bot: &BotId,
        turn: &TurnId,
        waits: Result<CodeWaits, ()>,
    ) -> Result<BoundChiefDelta, ChannelError> {
        let nothing = BoundChiefDelta::default();
        let Some(chief) = self.chief_of_all(bot).await? else {
            return Ok(nothing);
        };
        let Ok(waits) = waits else {
            return Ok(BoundChiefDelta {
                quoted: vec![block(&json!("unknown"))],
                ..nothing
            });
        };
        if waits.consents.is_empty() {
            return Ok(nothing);
        }
        let row: Option<Versioned<Told>> =
            load_json(&*self.store, &self.tenant, TOLD_AREA, bot.as_str()).await?;
        let expected = row.as_ref().map(|it| it.revision);
        let mut told = row
            .map(|it| it.value)
            .filter(|it| it.assignment == chief.value.revision)
            .unwrap_or_default();
        if let Some((turn, sent)) = told.sent.take() {
            match bots.turn_end(&self.tenant, &turn).await? {
                // The Chief gets it with the message before this one.
                None => return Ok(nothing),
                Some(end) if matches!(end.ending, Ending::Succeeded { .. }) => told.known = sent,
                Some(_) => {}
            }
        }
        let now: BTreeSet<String> = waits.all.keys().cloned().collect();
        if now == told.known {
            return Ok(nothing);
        }
        let counts: serde_json::Map<_, _> = CodeWait::ALL
            .into_iter()
            .map(|kind| {
                let of_kind = || waits.all.iter().filter(|(_, it)| **it == kind);
                let new = of_kind().filter(|(id, _)| !told.known.contains(*id));
                let counts = json!({"open": of_kind().count(), "new": new.count()});
                let name = serde_json::to_value(kind).expect("a name");
                (name.as_str().expect("a name").to_owned(), counts)
            })
            .collect();
        let after = Told {
            assignment: chief.value.revision,
            known: told.known,
            sent: Some((turn.clone(), now)),
        };
        let mut basis = waits.consents;
        basis.push(RowCheck {
            area: CHIEF_AREA.into(),
            key: BoardScope::Global.key(),
            revision: chief.revision,
        });
        Ok(BoundChiefDelta {
            quoted: vec![block(&Value::Object(counts))],
            basis,
            changes: vec![json_change(
                TOLD_AREA,
                bot.to_string(),
                expected,
                &after,
                vec![],
            )?],
        })
    }
}
