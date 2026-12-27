//! Durable, revisioned report sources. Rendering, reader filters and export
//! never change the saved document or the Host-owned table snapshot.
use super::*;
use crate::ui::locale::l;
use byok_bot_collaboration::views::Views;

const REPORTS: &str = "boki.report";
const PINS: &str = "boki.report.pins";
const EDITS: &str = "boki.report.actions";
pub const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Data {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}
impl Data {
    pub fn parse(name: String, raw: &[u8]) -> Result<Self, GroupError> {
        if raw.len() > MAX_BYTES {
            return Err(invalid());
        }
        let mut reader = csv::Reader::from_reader(raw);
        let fields = |r: &csv::StringRecord| r.iter().map(str::to_owned).collect::<Vec<_>>();
        let columns = fields(reader.headers().map_err(|_| invalid())?);
        let rows = reader
            .records()
            .map(|r| r.map(|r| fields(&r)).map_err(|_| invalid()))
            .collect::<Result<Vec<_>, _>>()?;
        let result = Self {
            name,
            columns,
            rows,
        };
        result.validate()?;
        Ok(result)
    }
    fn validate(&self) -> Result<(), GroupError> {
        if self.columns.is_empty()
            || self.columns.len() > 16
            || self.columns.iter().any(|v| v.trim().is_empty())
            || self.columns.iter().collect::<BTreeSet<_>>().len() != self.columns.len()
            || self.rows.is_empty()
            || self.rows.iter().any(|row| row.len() != self.columns.len())
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn filtered(&self, query: &str) -> Self {
        let needle = query.trim().to_lowercase();
        let mut out = self.clone();
        if !needle.is_empty() {
            out.rows
                .retain(|r| r.iter().any(|v| v.to_lowercase().contains(&needle)));
        }
        out
    }
    pub fn csv(&self) -> Result<Vec<u8>, GroupError> {
        let mut w = csv::Writer::from_writer(Vec::new());
        for row in std::iter::once(&self.columns).chain(&self.rows) {
            w.write_record(row.iter().map(|cell| {
                if cell.trim_start().starts_with(['=', '+', '-', '@'])
                    && cell.parse::<f64>().is_err()
                {
                    format!("'{cell}")
                } else {
                    cell.clone()
                }
            }))
            .map_err(|_| invalid())?;
        }
        w.into_inner().map_err(|_| invalid())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Draft {
    pub title: String,
    pub as_of: String,
    pub markdown: String,
    pub data: Option<Data>,
}
impl Draft {
    fn validate(&self) -> Result<(), GroupError> {
        if self.title.trim().is_empty()
            || self.title.chars().count() > 80
            || self.title.contains(['\n', '\r'])
            || self.as_of.chars().count() > 80
            || self.markdown.trim().is_empty()
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() > MAX_BYTES
        {
            return Err(invalid());
        }
        if let Some(data) = &self.data {
            data.validate()?
        }
        Ok(())
    }
    pub fn render(&self) -> String {
        let mut result = format!("# {}\n\n", self.title);
        if !self.as_of.is_empty() {
            result.push_str(&self.as_of);
            result.push_str("\n\n");
        }
        result.push_str(&self.markdown);
        if let Some(data) = &self.data {
            let line = |row: &[String]| {
                format!(
                    "| {} |\n",
                    row.iter()
                        .map(|s| s
                            .replace('\\', "\\\\")
                            .replace('|', "\\|")
                            .replace(['\r', '\n'], " "))
                        .collect::<Vec<_>>()
                        .join(" | ")
                )
            };
            result.push_str("\n\n");
            result.push_str(&line(&data.columns));
            result.push_str(&line(&vec!["---".to_string(); data.columns.len()]));
            for row in &data.rows {
                result.push_str(&line(row))
            }
        }
        result
    }
    pub fn html(&self) -> String {
        format!(
            "<!doctype html><html><head><meta charset=utf-8><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\"><style>@page{{size:A4;margin:18mm}}body{{font:14px/1.6 system-ui;overflow-wrap:anywhere;color:#202124}}h1,h2,h3{{break-after:avoid}}pre{{white-space:pre-wrap}}table{{border-collapse:collapse;width:100%}}th,td{{padding:5px;border-bottom:1px solid #bbb;text-align:left}}tr{{break-inside:avoid}}</style></head><body>{}</body></html>",
            markdown::to_html_with_options(&self.render(), &markdown::Options::gfm())
                .expect("GFM without MDX")
        )
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub bot: String,
    pub thread: String,
    pub origin: Option<String>,
    pub rev: u64,
    pub draft: Draft,
}
impl Report {
    pub fn identity(&self) -> String {
        json!(["document", self.bot, self.id]).to_string()
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Library {
    pub items: Vec<Arc<Report>>,
    pub subscriptions: BTreeMap<String, BTreeSet<String>>,
    pub pins: BTreeMap<String, Vec<String>>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Save {
        thread: String,
        id: String,
        origin: Option<String>,
        base: u64,
        draft: Draft,
    },
    Pin {
        id: String,
        pinned: bool,
    },
    Subscribe {
        bot: String,
        scope: String,
        enabled: bool,
    },
}
fn invalid() -> GroupError {
    GroupError::InvalidParams(l("Check the report title, text and data (64 KiB maximum).").into())
}
fn conflict() -> GroupError {
    GroupError::Conflict(l("This report changed. Reload it before saving.").into())
}
impl GroupsStore {
    pub async fn report(&self, id: &str) -> Result<Option<Versioned<Report>>, GroupError> {
        load_json(&*self.store, &self.tenant, REPORTS, id).await
    }
    async fn pins(&self, bot: &str) -> Result<Option<Versioned<Vec<String>>>, GroupError> {
        load_json(&*self.store, &self.tenant, PINS, bot).await
    }
    pub(super) async fn library(&self, agents: &[Agent]) -> Result<Library, GroupError> {
        let mut lib = Library::default();
        for a in agents.iter().filter(|a| a.standing != Standing::Archived) {
            if let Some(row) =
                load_json::<BTreeSet<String>>(&*self.store, &self.tenant, "boki.report.sync", &a.id)
                    .await?
            {
                lib.subscriptions.insert(a.id.clone(), row.value);
            }
            if let Some(row) = self.pins(&a.id).await? {
                lib.pins.insert(a.id.clone(), row.value);
            }
            let mut last = None;
            loop {
                let page = self
                    .store
                    .places(
                        &self.tenant,
                        REPORTS,
                        "bot",
                        &a.id,
                        last.as_ref(),
                        STORE_PAGE,
                    )
                    .await?;
                last = page.last().cloned();
                let done = page.len() < STORE_PAGE as usize;
                for (_, key) in page {
                    let r = self.report(&key).await?.ok_or(GroupError::NotFound)?.value;
                    if r.bot != a.id {
                        return Err(GroupError::NotFound);
                    }
                    lib.items.push(Arc::new(r))
                }
                if done {
                    break;
                }
            }
        }
        Ok(lib)
    }
    pub(super) async fn commit_report(
        &self,
        r: Report,
        now: u64,
        mut changes: Vec<RowChange>,
    ) -> Result<String, GroupError> {
        r.draft.validate()?;
        if r.id.is_empty() || r.id.len() > 160 || r.rev == 0 || r.rev > 100 {
            return Err(invalid());
        }
        let current = self.report(&r.id).await?;
        if let Some(old) = &current {
            if old.value.rev + 1 != r.rev
                || old.value.bot != r.bot
                || old.value.thread != r.thread
                || old.value.origin != r.origin
            {
                return Err(conflict());
            }
        } else if r.rev != 1 {
            return Err(conflict());
        }
        changes.push(json_change(
            REPORTS,
            r.id.clone(),
            current.map(|v| v.revision),
            &r,
            vec![Place {
                index: "bot".into(),
                group: r.bot.clone(),
                at: now,
            }],
        )?);
        write_rows(&*self.store, &self.tenant, vec![], changes)
            .await
            .map_err(|e| {
                if matches!(e, StoreError::Conflict) {
                    conflict()
                } else {
                    e.into()
                }
            })?;
        Ok(r.id)
    }
}
impl Coordinator<'_> {
    pub(super) async fn edit_report(&self, edit: Change) -> Result<String, GroupError> {
        let b = self.board;
        match edit {
            Change::Save {
                thread,
                id,
                origin,
                base,
                draft,
            } => {
                let tid = ThreadId::new(&thread).map_err(|_| invalid())?;
                let tv = Views::new(b.store.clone())
                    .thread(&b.tenant, self.owner, &tid)
                    .await
                    .map_err(StoreError::from)?;
                let bot = tv.thread.bot();
                self.active(bot).await?;
                b.commit_report(
                    Report {
                        id,
                        bot: bot.to_string(),
                        thread,
                        origin,
                        rev: base.checked_add(1).ok_or_else(invalid)?,
                        draft,
                    },
                    self.now,
                    vec![],
                )
                .await
            }
            Change::Subscribe {
                bot,
                scope,
                enabled,
            } => {
                self.active(&BotId::new(&bot).map_err(|_| invalid())?)
                    .await?;
                let area = "boki.report.sync";
                let row = load_json::<BTreeSet<String>>(&*b.store, &b.tenant, area, &bot).await?;
                let revision = row.as_ref().map(|v| v.revision);
                let mut selected = row.map(|v| v.value).unwrap_or_default();
                if enabled {
                    selected.insert(scope);
                } else {
                    selected.remove(&scope);
                }
                let change = json_change(area, bot.clone(), revision, &selected, vec![])?;
                write_rows(&*b.store, &b.tenant, vec![], vec![change]).await?;
                Ok(bot)
            }
            Change::Pin { id, pinned } => {
                let bot = b.report(&id).await?.ok_or(GroupError::NotFound)?.value.bot;
                self.active(&BotId::new(&bot).map_err(|_| invalid())?)
                    .await?;
                let row = b.pins(&bot).await?;
                let rev = row.as_ref().map(|v| v.revision);
                let mut ids = row.map(|v| v.value).unwrap_or_default();
                ids.retain(|n| n != &id);
                if pinned {
                    if ids.len() >= 3 {
                        return Err(GroupError::InvalidParams(
                            l("Pin up to three reports per bot.").into(),
                        ));
                    }
                    ids.push(id.clone())
                }
                let change = json_change(PINS, bot, rev, &ids, vec![])?;
                write_rows(&*b.store, &b.tenant, vec![], vec![change]).await?;
                Ok(id)
            }
        }
    }
}
pub(crate) mod tools;
