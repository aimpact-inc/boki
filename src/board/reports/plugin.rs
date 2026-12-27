//! Host-owned references for data_table. Model-facing tools only see the
//! widget projection. Replaying a request never takes new arguments from a report.
use super::*;
use byok_device::{
    gateway::{self, Permission, RemotePermission, Tools},
    plugins::Plugins,
};
use byok_runtime::ToolCall;
use serde_json::Map;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub plugin: String,
    pub digest: String,
    pub server: String,
    pub url: String,
    pub tool: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub target: Target,
    pub input: Map<String, Value>,
    pub pointer: Option<String>,
}
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("server", &self.target.server)
            .field("tool", &self.target.tool)
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Binding {
    pub request: Request,
    pub columns: Vec<Column>,
    pub as_of: String,
    pub source: Option<Source>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    label: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Column {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    kind: String,
    unit: Option<String>,
    currency: Option<String>,
    align: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Table {
    as_of: String,
    title: Option<String>,
    source: Option<Source>,
    columns: Vec<Column>,
    rows: Vec<Map<String, Value>>,
}
fn text(v: &str, max: usize) -> bool {
    !v.trim().is_empty() && v.encode_utf16().count() <= max
}
fn optional(v: &Option<String>, max: usize) -> bool {
    v.as_deref().is_none_or(|s| text(s, max))
}
fn malformed() -> ChannelError {
    ChannelError::InvalidParams("This plugin didn’t send a table Boki can read.".into())
}
impl Column {
    fn valid(&self) -> bool {
        layout::column_key(&self.key)
            && text(&self.label, 80)
            && matches!(
                self.kind.as_str(),
                "number" | "percent" | "currency" | "date" | "identifier" | "text"
            )
            && optional(&self.unit, 24)
            && optional(&self.currency, 16)
            && matches!(self.align.as_deref(), None | Some("start" | "end"))
    }
    fn cell(&self, value: &Value) -> Result<String, ChannelError> {
        match (self.kind.as_str(), value) {
            (_, Value::Null) => Ok(String::new()),
            ("percent" | "number" | "currency", Value::Number(n))
                if n.as_f64().is_some_and(f64::is_finite) =>
            {
                Ok(n.to_string())
            }
            ("identifier", Value::String(v)) if text(v, 120) => Ok(v.clone()),
            ("date", Value::String(v)) if text(v, 64) => Ok(v.clone()),
            ("text", Value::String(v)) if v.encode_utf16().count() <= 500 => Ok(v.clone()),
            ("text", Value::Bool(v)) => Ok(v.to_string()),
            _ => Err(malformed()),
        }
    }
}
impl Request {
    pub fn validate(&self) -> Result<(), ChannelError> {
        if serde_json::to_vec(self).map_err(|_| malformed())?.len() > 16 * 1024 {
            return Err(malformed());
        }
        if let Some(p) = self.pointer.as_deref()
            && !p.is_empty()
            && (!p.starts_with('/') || p.split('~').skip(1).any(|v| !v.starts_with(['0', '1'])))
        {
            return Err(ChannelError::InvalidParams(
                "There’s no table at that place in the answer.".into(),
            ));
        }
        Ok(())
    }
    fn table(&self, root: &Value) -> Result<Data, ChannelError> {
        let selected = root
            .pointer(self.pointer.as_deref().unwrap_or(""))
            .ok_or_else(malformed)?;
        let t: Table = serde_json::from_value(selected.clone()).map_err(|_| malformed())?;
        if !text(&t.as_of, 64)
            || !optional(&t.title, 120)
            || t.source
                .as_ref()
                .is_some_and(|s| !text(&s.label, 120) || !optional(&s.reference, 200))
            || !(1..=32).contains(&t.columns.len())
            || t.rows.len() > 200
            || t.columns.iter().any(|c| !c.valid())
        {
            return Err(malformed());
        }
        let columns = t.columns.iter().map(|c| c.key.clone()).collect::<Vec<_>>();
        let mut rows = Vec::with_capacity(t.rows.len());
        for row in t.rows {
            if row.keys().any(|key| !columns.contains(key)) {
                return Err(malformed());
            }
            rows.push(
                t.columns
                    .iter()
                    .map(|c| c.cell(row.get(&c.key).unwrap_or(&Value::Null)))
                    .collect::<Result<Vec<_>, _>>()?,
            )
        }
        let data = Data {
            name: t.title.unwrap_or_else(|| self.target.tool.clone()),
            columns,
            rows,
            file: None,
            plugin: Some(Box::new(Binding {
                request: self.clone(),
                columns: t.columns,
                source: t.source,
                as_of: t.as_of,
            })),
        };
        data.validate()?;
        if serde_json::to_vec(&data).map_err(|_| invalid())?.len() > MAX_BYTES {
            return Err(invalid());
        }
        Ok(data)
    }
}
impl Data {
    pub fn header(&self, key: &str) -> String {
        let Some(col) = self
            .plugin
            .as_ref()
            .and_then(|b| b.columns.iter().find(|c| c.key == key))
        else {
            return key.to_owned();
        };
        let unit = col.unit.as_deref().or(col.currency.as_deref());
        match unit {
            Some(u) => format!("{} ({})", col.label, u),
            None => col.label.clone(),
        }
    }
    pub fn plugin_target(&self) -> Option<&Target> {
        self.plugin.as_ref().map(|s| &s.request.target)
    }
    pub fn caption(&self) -> String {
        match &self.plugin {
            Some(p) => format!(
                "{} · {} · {}",
                self.name,
                p.source
                    .as_ref()
                    .map_or(p.request.target.plugin.as_str(), |s| &s.label),
                p.as_of
            ),
            None => self.name.clone(),
        }
    }
    pub(super) fn same_binding(&self, old: &Data) -> bool {
        match (&self.plugin, &old.plugin) {
            (Some(a), Some(b)) => a.request == b.request && a.columns == b.columns,
            (None, None) => self.file == old.file,
            _ => false,
        }
    }
}
pub(super) fn targets(plugins: &Plugins) -> Result<Vec<Target>, ChannelError> {
    let mut list = vec![];
    let installed = plugins.list();
    if installed.is_empty() {
        return Ok(list);
    }
    let allowed = plugins
        .remote_mcp()
        .list_allowlist()
        .map_err(|_| ChannelError::SourceUnavailable)?;
    for p in installed {
        for server in p.mcp_servers {
            for entry in allowed.iter().filter(|e| e.server_url == server.url) {
                list.push(Target {
                    plugin: p.manifest.name.clone(),
                    digest: p.digest.clone(),
                    server: server.id.as_str().to_owned(),
                    url: server.url.clone(),
                    tool: entry.tool.clone(),
                })
            }
        }
    }
    Ok(list)
}
impl ChannelsStore {
    pub(super) async fn authorized(
        &self,
        bot: &str,
        target: &Target,
    ) -> Result<Plugins, ChannelError> {
        let unavailable = || ChannelError::SourceUnavailable;
        let plugins = self.report_plugins.as_ref().ok_or_else(unavailable)?;
        let id = BotId::new(bot).map_err(|_| unavailable())?;
        if !self
            .tool_choices(&id)
            .await?
            .is_some_and(|row| row.value.get(&target.server) == Some(&target.url))
            || !targets(plugins)?.contains(target)
        {
            return Err(unavailable());
        }
        let info = plugins
            .remote_mcp()
            .get_server(&target.server)
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        if info.url != target.url || info.name != target.server {
            return Err(unavailable());
        }
        Ok(plugins.clone())
    }
    pub(super) async fn fetch_table(
        &self,
        bot: &str,
        request: &Request,
    ) -> Result<Data, ChannelError> {
        request.validate()?;
        let t = &request.target;
        let plugins = self.authorized(bot, t).await?;
        let store = plugins.remote_mcp().clone();
        let limits = gateway::Limits {
            time: Duration::from_secs(20),
            ..Default::default()
        };
        let server = tokio::time::timeout(limits.time, store.connect(&t.server, limits))
            .await
            .map_err(|_| ChannelError::SourceUnavailable)?
            .map_err(|_| ChannelError::SourceUnavailable)?;
        let result = async {
            if server.url() != t.url || server.name() != t.server {
                return Err(ChannelError::SourceUnavailable);
            }
            let list: Vec<Value> =
                serde_json::from_str(&server.listed().tools).map_err(|_| malformed())?;
            if list.iter().filter(|def| def["name"] == t.tool).count() != 1 {
                return Err(ChannelError::SourceUnavailable);
            }
            let args = serde_json::to_string(&request.input).map_err(|_| malformed())?;
            let call = ToolCall {
                name: format!("mcp__{}__{}", t.server, t.tool),
                arguments: args,
            };
            // Only the existing SDK permission can admit a call. Never grant on
            // a readOnlyHint, a model claim or a retry, and never install an allow rule.
            let (_holder, permission) = RemotePermission::new(store, server.clone(), None);
            let _grant = permission
                .ask(&call)
                .await
                .map_err(|_| ChannelError::SourceUnavailable)?;
            self.authorized(bot, t).await?;
            let reply =
                tokio::time::timeout(limits.time, server.call(&t.tool, &call.arguments)).await;
            self.authorized(bot, t).await?;
            let raw = reply
                .ok()
                .and_then(Result::ok)
                .ok_or(ChannelError::PluginExecution)?;
            let root = serde_json::from_str(&raw).map_err(|_| malformed())?;
            request.table(&root)
        }
        .await;
        server.close().await;
        result
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Reference {
    server: String,
    tool: String,
    input: Map<String, Value>,
    pointer: Option<String>,
    snapshot_id: Option<String>,
}

struct Observation {
    target: Target,
    call: String,
    input: Option<Map<String, Value>>,
    output: Option<Value>,
    finished: bool,
    ambiguous: bool,
}
#[derive(Default)]
struct Journal {
    calls: Vec<Observation>,
    unavailable: bool,
}
struct Widget {
    bot: String,
    thread: String,
    turn: String,
    id: String,
    data: Data,
}
#[derive(Default)]
pub(crate) struct Captures {
    runs: std::sync::Mutex<BTreeMap<(String, String), Journal>>,
    widgets: std::sync::Mutex<std::collections::VecDeque<Widget>>,
}
pub(crate) struct Watcher {
    cache: Arc<Captures>,
    run: String,
    allowed: BTreeMap<String, Target>,
}
impl Drop for Watcher {
    fn drop(&mut self) {
        if let Ok(mut runs) = self.cache.runs.lock() {
            runs.retain(|(r, _), _| r != &self.run);
        }
    }
}

impl ChannelsStore {
    pub(crate) async fn observe_tables(&self, run: String, bot: &BotId) -> Option<Watcher> {
        let plugins = self.report_plugins.as_ref()?;
        if plugins.list().is_empty() {
            return None;
        }
        let choices = self.tool_choices(bot).await.ok()??.value;
        let mut allowed = BTreeMap::new();
        for t in targets(plugins).ok()? {
            if choices.get(&t.server) == Some(&t.url) {
                let name = format!("mcp__{}__{}", t.server, t.tool);
                if allowed.insert(name, t).is_some() {
                    return None;
                }
            }
        }
        (!allowed.is_empty()).then(|| Watcher {
            cache: self.captures.clone(),
            run,
            allowed,
        })
    }
}
impl Watcher {
    pub(crate) fn observe(&self, attempt: &str, event: &byok_wire::v9::event::AgentEvent) {
        use byok_wire::v9::event::AgentEvent;
        let (tool, id) = match event {
            AgentEvent::ToolUse {
                tool,
                tool_call_id,
                agent_path: None,
                ..
            }
            | AgentEvent::ToolResult {
                tool,
                tool_call_id,
                agent_path: None,
                ..
            } => (tool, tool_call_id),
            _ => return,
        };
        let Some(target) = self.allowed.get(tool) else {
            return;
        };
        let Ok(mut runs) = self.cache.runs.lock() else {
            return;
        };
        let journal = runs.entry((self.run.clone(), attempt.into())).or_default();
        let Some(call) = id.as_ref().map(|v| v.as_str()) else {
            journal.unavailable = true;
            return;
        };
        let observed = journal.calls.iter_mut().find(|c| c.call == call);
        match event {
            AgentEvent::ToolUse { input, spill, .. } => {
                if let Some(o) = observed {
                    o.ambiguous = true;
                    return;
                }
                if journal.calls.len() >= 16 {
                    journal.unavailable = true;
                    return;
                }
                let input = if spill.is_none() {
                    input
                        .as_ref()
                        .and_then(|v| serde_json::from_str(&v.json().to_text()).ok())
                } else {
                    None
                };
                journal.calls.push(Observation {
                    target: target.clone(),
                    call: call.into(),
                    input,
                    output: None,
                    finished: false,
                    ambiguous: false,
                })
            }
            AgentEvent::ToolResult {
                output,
                is_error,
                spill,
                ..
            } => {
                let Some(o) = observed else {
                    journal.unavailable = true;
                    return;
                };
                if o.finished || o.target != *target {
                    o.ambiguous = true;
                    return;
                }
                o.finished = true;
                if *is_error == Some(false) && spill.is_none() {
                    o.output = output.as_ref().and_then(|v| {
                        let json = v.json().to_text();
                        if json.len() > MAX_BYTES {
                            return None;
                        }
                        let value: Value = serde_json::from_str(&json).ok()?;
                        match value {
                            Value::String(raw) => serde_json::from_str(&raw).ok(),
                            Value::Object(ref m) if m.contains_key("structuredContent") => {
                                m.get("structuredContent").cloned()
                            }
                            Value::Object(ref m) if m.contains_key("content") => {
                                let [part] = m["content"].as_array()?.as_slice() else {
                                    return None;
                                };
                                if part["type"] != "text" {
                                    return None;
                                }
                                serde_json::from_str(part["text"].as_str()?).ok()
                            }
                            _ => Some(value),
                        }
                    })
                }
            }
            _ => {}
        }
    }
}
impl Captures {
    fn resolve(
        &self,
        caller: &Caller<'_>,
        reference: Reference,
    ) -> Result<(String, Data), ToolError> {
        let denied = || ToolError::Refused("SNAPSHOT_REF_UNAVAILABLE".into());
        let run = caller.run.as_str();
        let attempt = caller.attempt.as_str();
        let runs = self.runs.lock().map_err(|_| denied())?;
        let journal = runs.get(&(run.into(), attempt.into())).ok_or_else(denied)?;
        if journal.unavailable {
            return Err(denied());
        }
        let mut matches = vec![];
        for c in &journal.calls {
            if c.target.server != reference.server || c.target.tool != reference.tool {
                continue;
            }
            if c.ambiguous || c.input.is_none() {
                return Err(denied());
            }
            if c.input.as_ref() != Some(&reference.input) {
                continue;
            }
            let digest = sha256_hex(
                json!([run, attempt, c.target.server, c.target.tool, c.call])
                    .to_string()
                    .as_bytes(),
            );
            let id = format!("s_{}", &digest[..24]);
            if reference
                .snapshot_id
                .as_ref()
                .is_none_or(|selected| selected == &id)
            {
                matches.push((id, c))
            }
        }
        if matches.len() > 1 {
            let ids = matches
                .iter()
                .filter(|(_, c)| c.output.is_some())
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>();
            return Err(ToolError::Refused(format!(
                "SNAPSHOT_REF_AMBIGUOUS: select snapshotId from {}",
                ids.join(", ")
            )));
        }
        let (id, call) = matches.pop().ok_or_else(denied)?;
        let request = Request {
            target: call.target.clone(),
            input: reference.input,
            pointer: reference.pointer,
        };
        request.validate()?;
        let data = request.table(call.output.as_ref().ok_or_else(denied)?)?;
        let key = sha256_hex(json!([id, request.pointer]).to_string().as_bytes());
        Ok((
            format!("w{}", u128::from_str_radix(&key[..32], 16).expect("digest")),
            data,
        ))
    }
    pub(super) fn widgets(
        &self,
        bot: &str,
        thread: &str,
        turn: &str,
    ) -> Result<BTreeMap<String, Data>, ChannelError> {
        let widgets = self.widgets.lock().map_err(|_| invalid())?;
        Ok(widgets
            .iter()
            .filter(|w| w.bot == bot && w.thread == thread && w.turn == turn)
            .map(|w| (w.id.clone(), w.data.clone()))
            .collect())
    }
}
impl ChannelsStore {
    pub(super) async fn bind_observed(
        &self,
        caller: &Caller<'_>,
        thread: String,
        turn: String,
        reference: Reference,
    ) -> Result<String, ToolError> {
        let (id, data) = self.captures.resolve(caller, reference)?;
        self.authorized(
            caller.agent.as_str(),
            data.plugin_target().ok_or_else(invalid)?,
        )
        .await?;
        let result = json!({"widgetId":id,"table":data.public()}).to_string();
        let mut widgets = self.captures.widgets.lock().map_err(|_| invalid())?;
        if !widgets.iter().any(|w| w.id == id) {
            if widgets.len() >= 64 {
                widgets.pop_front();
            }
            widgets.push_back(Widget {
                bot: caller.agent.as_str().into(),
                thread,
                turn,
                id,
                data,
            })
        }
        Ok(result)
    }
}
