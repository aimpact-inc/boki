//! The file locator belongs to the Host. Only the immutable table and an
//! opaque, turn-scoped widget ID are ever projected to a model.
use super::layout::{Element, Layout, bad};
use super::*;
use gen_ui_core::visibility::{FilterSelection, selection_of};
use gen_ui_host::report::{
    EvidenceNumber, EvidenceUnit,
    numbers::{NumberCheckOptions, default_number_comparator},
};
use gen_ui_host::upgrade::BlockStatus;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub data: Data,
    pub attempts: u8,
    pub status: BlockStatus,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Surface {
    pub spec: Layout,
    pub sources: BTreeMap<String, Snapshot>,
    retired: BTreeSet<String>,
    bindings: BTreeMap<String, String>,
}
impl Data {
    pub fn refreshable(&self) -> bool {
        self.file.is_some() || self.plugin.is_some()
    }
    pub fn read_csv(path: &std::path::Path) -> Result<Self, ChannelError> {
        use std::io::Read;
        let error = || ChannelError::SourceUnavailable;
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("csv"))
        {
            return Err(error());
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(error)?;
        let dir = byok_platform::directory::Directory::open(path.parent().ok_or_else(error)?)
            .map_err(|_| error())?;
        let mut file = dir
            .open_file(std::path::Path::new(name))
            .map_err(|_| error())?;
        let before = byok_platform::directory::FileVersion::of(&file).map_err(|_| error())?;
        if !file.metadata().map_err(|_| error())?.is_file()
            || byok_platform::directory::links(&file).map_err(|_| error())? != 1
        {
            return Err(error());
        }
        let mut bytes = vec![];
        (&mut file)
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| error())?;
        if before != byok_platform::directory::FileVersion::of(&file).map_err(|_| error())? {
            return Err(error());
        }
        let mut data = Self::parse(name.to_owned(), &bytes)?;
        data.file = Some(path.to_owned());
        Ok(data)
    }
    pub(super) fn public(&self) -> Value {
        json!({"name":self.name,"columns":self.columns,"rows":self.rows})
    }
    fn project(&self, el: &Element) -> Result<Data, ChannelError> {
        if el.kind == "data_block" {
            return Ok(self.clone());
        }
        let columns = el.values("columns").map(str::to_owned).collect::<Vec<_>>();
        let indices = columns
            .iter()
            .map(|name| {
                self.columns
                    .iter()
                    .position(|c| c == name)
                    .ok_or_else(|| bad("unknown column"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let rows = self
            .rows
            .iter()
            .map(|row| indices.iter().map(|i| row[*i].clone()).collect())
            .collect();
        Ok(Self {
            name: self.name.clone(),
            columns,
            rows,
            file: None,
            plugin: self.plugin.clone(),
        })
    }
    fn evidence(&self) -> impl Iterator<Item = EvidenceNumber> + '_ {
        self.rows.iter().flatten().filter_map(|s| {
            let plain = s.trim();
            let (value, unit) = match plain.strip_suffix('%') {
                Some(v) => (v, EvidenceUnit::Percent),
                None => (plain, EvidenceUnit::Plain),
            };
            let value = value.parse::<f64>().ok()?;
            value.is_finite().then_some(EvidenceNumber { value, unit })
        })
    }
}
pub(super) fn widget(turn: &str, r: &Report, source: &str) -> String {
    let key = sha256_hex(
        json!([turn, r.bot, r.thread, r.id, r.rev, source])
            .to_string()
            .as_bytes(),
    );
    format!(
        "w{}",
        u128::from_str_radix(&key[..32], 16).expect("hex digest")
    )
}
impl Report {
    pub(super) fn widgets(&self, turn: &str) -> Vec<(String, &Data)> {
        let mut all = vec![];
        if let Some(surface) = &self.layout {
            for (id, s) in &surface.sources {
                if s.status == BlockStatus::Ready {
                    all.push((widget(turn, self, id), &s.data));
                }
            }
        } else if let Some(d) = &self.draft.data {
            all.push((widget(turn, self, "csv"), d));
        }
        all
    }
}
impl ChannelsStore {
    pub(super) async fn available_sources(
        &self,
        bot: &str,
        thread: &str,
        turn: &str,
    ) -> Result<BTreeMap<String, Data>, ChannelError> {
        let mut out = self.captures.widgets(bot, thread, turn)?;
        let mut last = None;
        loop {
            let page = self
                .store
                .places(&self.tenant, REPORTS, "bot", bot, last.as_ref(), STORE_PAGE)
                .await?;
            last = page.last().cloned();
            let done = page.len() < STORE_PAGE as usize;
            for (_, key) in page {
                if let Some(row) = self.report(&key).await?
                    && row.value.thread == thread
                    && row.value.bot == bot
                {
                    for (id, data) in row.value.widgets(turn) {
                        out.insert(id, data.clone());
                    }
                }
            }
            if done {
                return Ok(out);
            }
        }
    }
}
impl Surface {
    pub fn admit(
        spec: Layout,
        previous: Option<&Self>,
        available: &BTreeMap<String, Data>,
    ) -> Result<Self, ChannelError> {
        spec.validate()?;
        let mut bindings = previous.map(|v| v.bindings.clone()).unwrap_or_default();
        let mut retired = previous.map(|v| v.retired.clone()).unwrap_or_default();
        let mut sources = BTreeMap::new();
        for source in &spec.sources {
            if retired.contains(&source.source_id) {
                return Err(bad("source_id_reused"));
            }
            let old = previous.and_then(|v| {
                v.spec
                    .sources
                    .iter()
                    .find(|s| s.source_id == source.source_id)
            });
            let snapshot = if let Some(prior) = old {
                if prior != source {
                    return Err(bad("source_replace_forbidden"));
                }
                previous
                    .and_then(|s| s.sources.get(&source.source_id))
                    .ok_or_else(invalid)?
                    .clone()
            } else {
                let data = available
                    .get(&source.binding.widget_id)
                    .ok_or_else(|| bad("source_ref_not_found"))?
                    .clone();
                Snapshot {
                    data,
                    attempts: 1,
                    status: BlockStatus::Ready,
                }
            };
            snapshot.data.validate()?;
            sources.insert(source.source_id.clone(), snapshot);
        }
        if let Some(old) = previous {
            for key in old.sources.keys() {
                if !sources.contains_key(key) {
                    retired.insert(key.clone());
                }
            }
        }
        for e in &spec.elements {
            if let Some(id) = bindings.get(&e.id)
                && (!e.data() || id != e.get("sourceId"))
            {
                return Err(bad("source_replace_forbidden"));
            }
            if e.data() {
                bindings.insert(e.id.clone(), e.get("sourceId").to_owned());
            }
        }
        let result = Self {
            spec,
            sources,
            retired,
            bindings,
        };
        result.check()?;
        Ok(result)
    }
    pub(super) fn check(&self) -> Result<(), ChannelError> {
        if serde_json::to_vec(self).map_err(|_| invalid())?.len() > MAX_BYTES {
            return Err(bad("payload_limit"));
        }
        let comparator = default_number_comparator();
        for el in &self.spec.elements {
            if el.data() {
                let snapshot = self.sources.get(el.get("sourceId")).ok_or_else(invalid)?;
                snapshot.data.project(el)?;
            }
            if let Some(field) = el.prose() {
                let mut evidence = vec![];
                for id in el.values("citations") {
                    let source = self.sources.get(id).ok_or_else(invalid)?;
                    let mount = self
                        .spec
                        .elements
                        .iter()
                        .find(|e| e.data() && e.get("sourceId") == id)
                        .ok_or_else(invalid)?;
                    evidence.extend(source.data.project(mount)?.evidence());
                }
                if comparator
                    .find_unsupported_number(
                        el.get(field),
                        &mut NumberCheckOptions {
                            evidence: &evidence,
                            cited: el.values("citations").next().is_some(),
                            extra_scrubber: None,
                            is_exempt: None,
                        },
                    )
                    .is_some()
                {
                    return Err(bad("unsupported number in narrative or callout"));
                }
            }
        }
        Ok(())
    }
    pub fn defaults(&self) -> FilterSelection {
        selection_of(&self.filter_components(), |_| None)
    }
    pub fn reader_selection(&self, store: &str, bot: &str, report: &str) -> FilterSelection {
        gen_ui_nsh::compute_filter_selection(Some(store), bot, report, &self.filter_components())
    }
    pub fn model(&self, report: &str, query: &str) -> Value {
        json!({"version":"1.0","createSurface":{"surfaceId":report,"catalogId":"aimpact-inc/gen-ui/standard/v1","components":self.components(query),"dataModel":{"status":self.status()}}})
    }
    fn filter_components(&self) -> Vec<Value> {
        self.spec.elements.iter().filter(|e|e.kind=="filter_bar").flat_map(|e|e.props["filters"].as_array().unwrap()).map(|v|json!({"id":format!("F_{}",v["id"].as_str().unwrap()),"component":"FilterBar","filterId":v["id"],"label":v["label"],"options":v["options"],"defaultValue":v["defaultValue"]})).collect()
    }
    fn children(&self, el: &Element) -> Vec<String> {
        let mut out = vec![];
        for id in el.ids() {
            if self.spec.element(id).unwrap().kind == "filter_bar" {
                out.extend(
                    self.filter_components()
                        .iter()
                        .map(|v| v["id"].as_str().unwrap().to_string()),
                )
            } else {
                out.push(self.mapped(id))
            }
        }
        out
    }
    pub fn mapped(&self, id: &str) -> String {
        if id == self.spec.root {
            "root".to_owned()
        } else if id == "root" {
            "Root".to_owned()
        } else {
            id.to_owned()
        }
    }
    pub fn table(&self, el: &Element, query: &str) -> Option<Data> {
        let snapshot = self.sources.get(el.get("sourceId"))?;
        if snapshot.status != BlockStatus::Ready {
            return None;
        }
        snapshot.data.project(el).ok().map(|d| d.filtered(query))
    }
    pub fn components(&self, query: &str) -> Vec<Value> {
        let mut parts = self.filter_components();
        for e in &self.spec.elements {
            let id = self.mapped(&e.id);
            let children = self.children(e);
            let mut c = match e.kind.as_str() {
                "report_root" | "section" => {
                    let root = e.kind == "report_root";
                    let mut body = children;
                    let caption = e.get(if root { "subtitle" } else { "description" });
                    if !caption.is_empty() {
                        let note = format!("D_{id}");
                        parts.push(json!({"id":note,"component":"Text","text":caption}));
                        body.insert(0, note);
                    }
                    let group = format!("C_{id}");
                    parts.push(json!({"id":group,"component":"Column","children":body}));
                    json!({"component":"Card","title":e.get(if root{"title"}else{"heading"}),"child":group})
                }
                "grid" => {
                    let count = e.props["columns"].as_u64().unwrap() as usize;
                    let mut rows = vec![];
                    for (index, row) in children.chunks(count).enumerate() {
                        let key = format!("G_{id}_{index}");
                        rows.push(key.clone());
                        parts.push(json!({"id":key,"component":"Row","children":row}));
                    }
                    json!({"component":"Column","children":rows})
                }
                "tabs" => {
                    let mut panels = e.ids().iter().collect::<Vec<_>>();
                    panels.sort_by_key(|v| v.as_str() != e.get("defaultTabId"));
                    let tabs=panels.iter().map(|k|json!({"title":self.spec.element(k).unwrap().get("label"),"child":self.mapped(k)})).collect::<Vec<_>>();
                    json!({"component":"Tabs","tabs":tabs})
                }
                "tab_panel" => json!({"component":"Column","children":children}),
                "filter_bar" => continue,
                "narrative" | "callout" => {
                    let citations = e
                        .values("citations")
                        .filter_map(|key| {
                            self.spec
                                .elements
                                .iter()
                                .find(|n| n.data() && n.get("sourceId") == key)
                        })
                        .map(|n| self.mapped(&n.id))
                        .collect::<Vec<_>>();
                    let mut body = if e.kind == "callout" {
                        json!({"component":"Callout","title":e.get("title"),"text":e.get("body"),"tone":if e.get("tone")=="caution"{"warning"}else{"neutral"}})
                    } else {
                        json!({"component":"Narrative","text":e.get("markdown")})
                    };
                    if !citations.is_empty() {
                        body["citations"] = json!(citations)
                    }
                    body
                }
                _ => match self.table(e, query) {
                    Some(d) => {
                        let caption = d.caption();
                        let title = e
                            .props
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or(&caption);
                        let label = if d.rows.len() > 50 {
                            format!("{} · 50 / {} {}", title, d.rows.len(), "rows")
                        } else {
                            title.to_owned()
                        };
                        json!({"component":"Table","title":label,"columns":d.columns.iter().map(|key|json!({"label":d.header(key)})).collect::<Vec<_>>(),"rows":d.rows.iter().take(50).map(|row|row.iter().map(|v|json!({"valueText":v})).collect::<Vec<_>>()).collect::<Vec<_>>()})
                    }
                    None => {
                        json!({"component":"Text","text":self.sources[e.get("sourceId")].data.name})
                    }
                },
            };
            c["id"] = json!(id);
            if let Some(v) = &e.visible_when {
                c["visibleWhen"] = json!(v)
            }
            parts.push(c);
        }
        parts
    }
    pub fn status(&self) -> Value {
        let mut status = json!({});
        for e in self.spec.elements.iter().filter(|e| e.data()) {
            let s = &self.sources[e.get("sourceId")];
            if s.status != BlockStatus::Ready {
                status[self.mapped(&e.id)] =
                    json!(if s.attempts < 4 { "failed" } else { "degraded" });
            }
        }
        status
    }
    pub fn tables(&self, filters: &FilterSelection, query: &str) -> Vec<(String, Data)> {
        let visible = self.spec.visible(filters);
        self.spec
            .elements
            .iter()
            .filter(|e| e.data() && visible.contains(&e.id))
            .filter_map(|e| self.table(e, query).map(|v| (e.id.clone(), v)))
            .collect()
    }
    pub fn project(&self, filters: &FilterSelection, query: &str) -> Draft {
        let visible = self.spec.visible(filters);
        let root = self.spec.element(&self.spec.root).unwrap();
        let mut lines = vec![];
        let mut stack = vec![root];
        while let Some(e) = stack.pop() {
            if !visible.contains(&e.id) {
                continue;
            }
            match e.kind.as_str() {
                "section" => lines.push(format!(
                    "## {}\n\n{}",
                    e.get("heading"),
                    e.get("description")
                )),
                "tab_panel" => lines.push(format!("### {}", e.get("label"))),
                "narrative" => lines.push(e.get("markdown").to_owned()),
                "callout" => lines.push(format!("> **{}** — {}", e.get("title"), e.get("body"))),
                _ if e.data() => {
                    if let Some(d) = self.table(e, query) {
                        lines.push(format!(
                            "### {}\n\n{}",
                            e.props
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or(&d.caption()),
                            d.markdown()
                        ))
                    } else {
                        lines.push(format!(
                            "> {} · {}",
                            self.sources[e.get("sourceId")].data.name,
                            "This data can’t be loaded right now."
                        ))
                    }
                }
                _ => {}
            }
            stack.extend(e.ids().iter().rev().filter_map(|id| self.spec.element(id)));
        }
        Draft {
            title: self.spec.title().to_owned(),
            as_of: root.get("subtitle").to_owned(),
            markdown: lines.join("\n\n"),
            data: None,
        }
    }
    pub fn retryable(&self, id: &str) -> Option<&Snapshot> {
        let el = self.spec.element(id)?;
        self.sources
            .get(el.get("sourceId"))
            .filter(|s| s.attempts < 4 && s.data.refreshable())
    }
    pub(super) fn refreshed(
        &self,
        id: &str,
        new: Result<Data, ChannelError>,
    ) -> Result<Self, ChannelError> {
        let old = self
            .retryable(id)
            .ok_or_else(|| bad("retry unavailable or limit reached"))?;
        let key = self.spec.element(id).unwrap().get("sourceId");
        let mut candidate = self.clone();
        let slot = candidate.sources.get_mut(key).unwrap();
        slot.attempts += 1;
        if let Ok(data) = new
            && data.same_binding(&old.data)
        {
            slot.data = data;
            slot.status = BlockStatus::Ready;
            if old.data.plugin.is_some() {
                candidate.check()?;
                return Ok(candidate);
            }
            if candidate.check().is_ok() {
                return Ok(candidate);
            }
        }
        let slot = candidate.sources.get_mut(key).unwrap();
        slot.data = old.data.clone();
        slot.status = BlockStatus::Failed;
        Ok(candidate)
    }
}

impl Surface {
    pub(crate) fn simple(&self) -> bool {
        self.spec.elements.len() == 2
            && self.spec.sources.is_empty()
            && self.spec.root == "root"
            && self
                .spec
                .element("body")
                .is_some_and(|e| e.kind == "narrative")
            && self
                .spec
                .element("root")
                .is_some_and(|e| e.get("layout") == "report")
    }
}

type SharedAttempt = tokio::sync::OnceCell<std::result::Result<String, String>>;
#[derive(Default)]
pub(crate) struct Retries {
    pending: std::sync::Mutex<BTreeMap<(String, u64, String), std::sync::Weak<SharedAttempt>>>,
    reports: std::sync::Mutex<BTreeMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
}
impl Retries {
    pub(super) async fn lock(
        &self,
        id: &str,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, ChannelError> {
        let lock = {
            let mut map = self.reports.lock().map_err(|_| invalid())?;
            map.retain(|_, entry| entry.strong_count() > 0);
            let slot = map.entry(id.into()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                *slot = Arc::downgrade(&lock);
                lock
            })
        };
        Ok(lock.lock_owned().await)
    }
}
impl ChannelsStore {
    pub(super) async fn refresh_report(
        &self,
        r: Report,
        element: String,
        now: u64,
    ) -> Result<String, ChannelError> {
        let key = (r.id.clone(), r.rev, element.clone());
        let cell = {
            let mut entries = self.retries.pending.lock().map_err(|_| invalid())?;
            entries.retain(|_, v| v.strong_count() > 0);
            let slot = entries.entry(key).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let cell = Arc::new(SharedAttempt::new());
                *slot = Arc::downgrade(&cell);
                cell
            })
        };
        cell.get_or_init(|| async move {
            self.reload(r, element, now)
                .await
                .map_err(|e| e.to_string())
        })
        .await
        .clone()
        .map_err(ChannelError::InvalidParams)
    }
    async fn reload(
        &self,
        mut report: Report,
        id: String,
        now: u64,
    ) -> Result<String, ChannelError> {
        let _guard = self.retries.lock(&report.id).await?;
        if self
            .report(&report.id)
            .await?
            .is_none_or(|r| r.value.rev != report.rev)
        {
            return Err(conflict());
        }
        let source = if let Some(surface) = &report.layout {
            surface.retryable(&id).map(|s| &s.data)
        } else if id == "table" {
            report.draft.data.as_ref()
        } else {
            None
        }
        .ok_or_else(|| bad("retry unavailable or limit reached"))?;
        let result = if let Some(plugin) = &source.plugin {
            match self.fetch_table(&report.bot, &plugin.request).await {
                Ok(data) if source.same_binding(&data) => Ok(data),
                Ok(_) => {
                    return Err(ChannelError::InvalidParams(
                        "The columns of this table have changed. Add it again.".into(),
                    ));
                }
                Err(ChannelError::PluginExecution) => Err(ChannelError::PluginExecution),
                Err(other) => return Err(other),
            }
        } else {
            let path = source.file.clone().ok_or(ChannelError::SourceUnavailable)?;
            let result = tokio::task::spawn_blocking(move || Data::read_csv(&path))
                .await
                .map_err(|_| ChannelError::SourceUnavailable)?;
            if matches!(result, Err(ChannelError::SourceUnavailable)) {
                return Err(ChannelError::SourceUnavailable);
            }
            result
        };
        if let Some(surface) = &report.layout {
            let updated = surface.refreshed(&id, result)?;
            report.draft = updated.project(&updated.defaults(), "");
            report.layout = Some(updated);
        } else {
            report.draft.data = Some(result?);
        }
        report.rev += 1;
        self.commit_report(report, now, vec![]).await
    }
}

impl Report {
    pub(super) fn spec(&self, turn: &str) -> Option<Layout> {
        self.as_surface(turn).ok().map(|s| s.spec)
    }
    pub(super) fn as_surface(&self, turn: &str) -> Result<Surface, ChannelError> {
        if let Some(surface) = &self.layout {
            return Ok(surface.clone());
        }
        let mut root = json!({"id":"root","type":"report_root","children":["body"],"props":{"title":self.draft.title,"layout":"report"}});
        if !self.draft.as_of.is_empty() {
            root["props"]["subtitle"] = json!(self.draft.as_of);
        }
        let mut elements =
            vec![json!({"id":"body","type":"narrative","props":{"markdown":self.draft.markdown}})];
        let mut sources = vec![];
        let mut available = BTreeMap::new();
        if let Some(d) = &self.draft.data {
            let (kind, source) = if d.plugin.is_some() {
                ("plugin", "s_plugin")
            } else {
                ("csv", "s_csv")
            };
            let id = widget(turn, self, kind);
            available.insert(id.clone(), d.clone());
            root["children"] = json!(["body", "table"]);
            elements[0]["props"]["citations"] = json!([source]);
            elements.push(json!({"id":"table","type":"data_block","props":{"sourceId":source,"emphasis":"primary"}}));
            sources.push(json!({"sourceId":source,"kind":"data_table","binding":{"widgetId":id}}));
        }
        elements.insert(0, root);
        let spec=serde_json::from_value(json!({"schemaVersion":"dynamic_report.v2","root":"root","elements":elements,"sources":sources})).map_err(|_|invalid())?;
        Surface::admit(spec, None, &available)
    }
}
