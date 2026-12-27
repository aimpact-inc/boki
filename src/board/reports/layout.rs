//! Product-neutral dynamic_report.v2. Element IDs, not array offsets, name
//! patch targets. Only a completely validated candidate can reach the store.
use super::*;
use gen_ui_core::visibility::{self, FilterSelection, FilterSpec};
use regex::Regex;
use serde_json::Map;
use std::sync::LazyLock;
type Result<T> = std::result::Result<T, ChannelError>;
pub(super) fn bad(rule: &str) -> ChannelError {
    ChannelError::InvalidParams(format!("Report: {rule}"))
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    pub schema_version: String,
    pub root: String,
    pub elements: Vec<Element>,
    pub sources: Vec<Source>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Element {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub props: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<Condition>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub filter: String,
    #[serde(rename = "in")]
    pub values: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub source_id: String,
    pub kind: String,
    pub binding: Binding,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub widget_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    id: String,
    label: String,
    default_value: String,
    options: Vec<Choice>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    value: String,
    label: String,
}

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z][a-z0-9_]{0,47}$").unwrap());
static SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new("^s_[a-z0-9_]{1,46}$").unwrap());
static COLUMN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[A-Za-z][A-Za-z0-9_.-]{0,63}$").unwrap());
static HTML: LazyLock<Regex> = LazyLock::new(|| Regex::new("</?[A-Za-z][^>]*>").unwrap());
fn text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= max
}
fn key(s: &str) -> bool {
    ID.is_match(s) && s.len() <= 32
}
pub(super) fn column_key(key: &str) -> bool {
    COLUMN.is_match(key)
}
impl Element {
    pub fn get(&self, name: &str) -> &str {
        self.props
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
    pub fn values(&self, name: &str) -> impl Iterator<Item = &str> {
        self.props
            .get(name)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }
    pub fn ids(&self) -> &[String] {
        self.children.as_deref().unwrap_or_default()
    }
    pub fn data(&self) -> bool {
        matches!(self.kind.as_str(), "table" | "data_block")
    }
    pub fn prose(&self) -> Option<&'static str> {
        match self.kind.as_str() {
            "narrative" => Some("markdown"),
            "callout" => Some("body"),
            _ => None,
        }
    }
    fn validate(&self) -> Result<()> {
        if !ID.is_match(&self.id) {
            return Err(bad("element_id"));
        }
        let (lo, hi, allowed): (_, _, &[&str]) = match self.kind.as_str() {
            "report_root" => (1, 12, &["title", "subtitle", "layout"]),
            "section" => (1, 8, &["heading", "description"]),
            "grid" => (2, 6, &["columns"]),
            "tabs" => (2, 5, &["defaultTabId"]),
            "tab_panel" => (1, 8, &["label"]),
            "filter_bar" => (0, 0, &["filters"]),
            "narrative" => (0, 0, &["markdown", "citations"]),
            "callout" => (0, 0, &["tone", "title", "body", "citations"]),
            "table" => (0, 0, &["sourceId", "columns", "title", "emphasis"]),
            "data_block" => (0, 0, &["sourceId", "emphasis"]),
            _ => return Err(bad("element_type")),
        };
        if !(lo..=hi).contains(&self.ids().len())
            || self.children.is_some() != (hi != 0)
            || self.props.keys().any(|k| !allowed.contains(&k.as_str()))
            || self.visible_when.is_some()
                && matches!(
                    self.kind.as_str(),
                    "report_root" | "tab_panel" | "filter_bar"
                )
        {
            return Err(bad("schema"));
        }
        let required = |k: &str, n| text(self.get(k), n);
        let opt = |k: &str, n| !self.props.contains_key(k) || required(k, n);
        let emphasis = matches!(self.get("emphasis"), "primary" | "compact");
        let valid = match self.kind.as_str() {
            "report_root" => {
                required("title", 80)
                    && opt("subtitle", 140)
                    && matches!(self.get("layout"), "report" | "dashboard")
            }
            "section" => required("heading", 60) && opt("description", 160),
            "grid" => matches!(
                self.props.get("columns").and_then(Value::as_u64),
                Some(2 | 3)
            ),
            "tabs" => self.ids().iter().any(|id| id == self.get("defaultTabId")),
            "tab_panel" => required("label", 24),
            "narrative" => required("markdown", 2000),
            "callout" => {
                required("title", 60)
                    && required("body", 400)
                    && matches!(self.get("tone"), "info" | "neutral" | "caution")
            }
            "data_block" => emphasis,
            "table" => {
                let mut keys = BTreeSet::new();
                for k in self.values("columns") {
                    if !column_key(k) || !keys.insert(k) {
                        return Err(bad("duplicate_or_invalid_column"));
                    }
                }
                opt("title", 80)
                    && (!self.props.contains_key("emphasis") || emphasis)
                    && (1..=16).contains(&keys.len())
                    && self
                        .props
                        .get("columns")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.len() == keys.len())
            }
            "filter_bar" => true,
            _ => false,
        };
        if !valid {
            return Err(bad(&format!("invalid props for {}", self.id)));
        }
        if let Some(field) = self.prose() {
            if HTML.is_match(self.get(field)) {
                return Err(bad("raw_html"));
            }
            if let Some(ids) = self.props.get("citations")
                && !ids
                    .as_array()
                    .is_some_and(|v| v.len() <= 8 && v.len() == self.values("citations").count())
            {
                return Err(bad("citations"));
            }
        }
        Ok(())
    }
}
impl Layout {
    pub fn element(&self, id: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }
    pub fn title(&self) -> &str {
        self.element(&self.root).map_or("", |e| e.get("title"))
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != "dynamic_report.v2"
            || !(2..=40).contains(&self.elements.len())
            || self.sources.len() > 8
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() > 16 * 1024
        {
            return Err(bad("schema or spec_bytes"));
        }
        let mut by_id = BTreeMap::new();
        for el in &self.elements {
            el.validate()?;
            if by_id.insert(&el.id, el).is_some() {
                return Err(bad("duplicate_id"));
            }
            if (el.id == self.root) != (el.kind == "report_root") {
                return Err(bad("invalid root"));
            }
        }
        if !by_id.contains_key(&self.root) {
            return Err(bad("root_not_report_root"));
        }
        let mut parents = BTreeMap::new();
        for el in &self.elements {
            for id in el.ids() {
                let child = by_id.get(id).ok_or_else(|| bad("unknown_child"))?;
                if *id == self.root || parents.insert(id, &el.id).is_some() {
                    return Err(bad("multiple_parents"));
                }
                if (el.kind == "tabs") != (child.kind == "tab_panel") {
                    return Err(bad("invalid_tab_panel"));
                }
                if el.kind == "grid" && matches!(child.kind.as_str(), "grid" | "tabs") {
                    return Err(bad("grid_nested_container"));
                }
            }
        }
        let mut filters = vec![];
        for el in &self.elements {
            let mut id = &el.id;
            let mut seen = BTreeSet::new();
            while id != &self.root {
                if !seen.insert(id) {
                    return Err(bad("cycle"));
                }
                id = *parents.get(id).ok_or_else(|| bad("orphan"))?;
            }
            if seen.len() >= 4 {
                return Err(bad("depth"));
            }
            if el.kind != "filter_bar" {
                continue;
            }
            if !filters.is_empty() || parents.get(&el.id) != Some(&&self.root) {
                return Err(bad("filter_bar_placement"));
            }
            let bars: Vec<Filter> =
                serde_json::from_value(el.props.get("filters").cloned().ok_or_else(invalid)?)
                    .map_err(|_| bad("filters"))?;
            if !(1..=3).contains(&bars.len()) {
                return Err(bad("filter count"));
            }
            for f in bars {
                if !key(&f.id)
                    || !text(&f.label, 24)
                    || !(2..=8).contains(&f.options.len())
                    || filters.iter().any(|o: &FilterSpec| o.filter_id == f.id)
                {
                    return Err(bad("invalid filter"));
                }
                let mut values = vec![];
                for o in f.options {
                    if !key(&o.value) || !text(&o.label, 24) || values.contains(&o.value) {
                        return Err(bad("filter option"));
                    }
                    values.push(o.value);
                }
                if !values.contains(&f.default_value) {
                    return Err(bad("default_filter_value_missing"));
                }
                filters.push(FilterSpec {
                    filter_id: f.id,
                    values,
                    default_value: f.default_value,
                });
            }
        }
        for e in &self.elements {
            if let Some(v) = &e.visible_when {
                let f = filters
                    .iter()
                    .find(|f| f.filter_id == v.filter)
                    .ok_or_else(|| bad("visible_when_unknown_filter"))?;
                if !(1..=8).contains(&v.values.len())
                    || v.values.iter().any(|s| !f.values.contains(s))
                {
                    return Err(bad("visible_when_unknown_value"));
                }
            }
        }
        for selection in visibility::enumerate_selections(&filters) {
            let visible = self.visible(&selection);
            for e in &self.elements {
                if visible.contains(&e.id)
                    && e.children.is_some()
                    && !e
                        .ids()
                        .iter()
                        .any(|id| visible.contains(id) && by_id[id].kind != "filter_bar")
                {
                    return Err(bad("filter_empty_container"));
                }
            }
        }
        let mut sources = BTreeSet::new();
        for source in &self.sources {
            let id = &source.binding.widget_id;
            if !SOURCE.is_match(&source.source_id)
                || source.kind != "data_table"
                || id.len() < 2
                || !id.starts_with('w')
                || !id[1..].bytes().all(|b| b.is_ascii_digit())
                || !sources.insert(source.source_id.as_str())
            {
                return Err(bad("invalid or duplicate data source"));
            }
        }
        let mut mounted = BTreeSet::new();
        for e in &self.elements {
            if e.data()
                && (!sources.contains(e.get("sourceId")) || !mounted.insert(e.get("sourceId")))
            {
                return Err(bad("source_not_mounted"));
            }
            if e.values("citations").any(|s| !sources.contains(s)) {
                return Err(bad("unknown_source"));
            }
        }
        if mounted != sources {
            return Err(bad("unmounted source"));
        }
        Ok(())
    }
    pub fn visible(&self, selection: &FilterSelection) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        let mut pending = vec![&self.root];
        while let Some(id) = pending.pop() {
            let Some(e) = self.element(id) else { continue };
            if let Some(rule) = &e.visible_when
                && let Some(value) = selection.get(&rule.filter)
                && !rule.values.contains(value)
            {
                continue;
            }
            if ids.insert(id.clone()) {
                pending.extend(e.ids())
            }
        }
        ids
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Patch {
    pub report_id: String,
    pub base_rev: u64,
    pub ops: Vec<Op>,
}
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Op {
    UpdateElement {
        element_id: String,
        #[serde(default, deserialize_with = "present")]
        props: Option<Map<String, Value>>,
        #[serde(default, deserialize_with = "present")]
        visible_when: Option<Option<Condition>>,
    },
    SetChildren {
        element_id: String,
        children: Vec<String>,
    },
    AddElement {
        parent_id: String,
        element: Element,
        #[serde(default, deserialize_with = "present")]
        index: Option<usize>,
    },
    RemoveElement {
        element_id: String,
    },
    AddSource {
        source: Source,
    },
    RemoveSource {
        source_id: String,
    },
}
impl Patch {
    pub fn check(&self) -> Result<()> {
        if !text(&self.report_id, 160) || self.base_rev == 0 || !(1..=16).contains(&self.ops.len())
        {
            return Err(bad("invalid patch"));
        }
        for op in &self.ops {
            match op {
                Op::UpdateElement {
                    element_id,
                    props,
                    visible_when,
                } => {
                    if !ID.is_match(element_id)
                        || props.is_none() && visible_when.is_none()
                        || props.as_ref().is_some_and(|p| p.contains_key("__proto__"))
                    {
                        return Err(bad("invalid update_element"));
                    }
                }
                Op::SetChildren {
                    element_id,
                    children,
                } => {
                    if !ID.is_match(element_id)
                        || !(1..=12).contains(&children.len())
                        || !children.iter().all(|id| ID.is_match(id))
                    {
                        return Err(bad("invalid children"));
                    }
                }
                Op::AddElement { element, .. } => element.validate()?,
                Op::RemoveElement { element_id } => {
                    if !ID.is_match(element_id) {
                        return Err(bad("element id"));
                    }
                }
                Op::AddSource { source } => {
                    if !SOURCE.is_match(&source.source_id) {
                        return Err(bad("source id"));
                    }
                }
                Op::RemoveSource { source_id } => {
                    if !SOURCE.is_match(source_id) {
                        return Err(bad("source id"));
                    }
                }
            }
        }
        Ok(())
    }
    pub fn apply(self, base: &Layout) -> Result<Layout> {
        self.check()?;
        let mut draft = base.clone();
        for (idx, op) in self.ops.into_iter().enumerate() {
            let err = |msg: &str| bad(&format!("ops[{idx}] {msg}"));
            match op {
                Op::UpdateElement {
                    element_id,
                    props,
                    visible_when,
                } => {
                    let item = draft
                        .elements
                        .iter_mut()
                        .find(|e| e.id == element_id)
                        .ok_or_else(|| err("element_not_found"))?;
                    if let Some(p) = props {
                        for (key, v) in p {
                            if item.data() && key == "sourceId" && v != item.get("sourceId") {
                                return Err(err("source_replace_forbidden"));
                            }
                            if v.is_null() {
                                item.props.remove(&key);
                            } else {
                                item.props.insert(key, v);
                            }
                        }
                    }
                    if let Some(condition) = visible_when {
                        item.visible_when = condition
                    }
                }
                Op::SetChildren {
                    element_id,
                    children,
                } => {
                    let parent = draft
                        .elements
                        .iter_mut()
                        .find(|e| e.id == element_id)
                        .ok_or_else(|| err("element_not_found"))?;
                    *parent
                        .children
                        .as_mut()
                        .ok_or_else(|| err("element_not_container"))? = children;
                }
                Op::AddElement {
                    parent_id,
                    element,
                    index,
                } => {
                    if draft.element(&element.id).is_some() {
                        return Err(err("duplicate_element_id"));
                    }
                    if element.data()
                        && base.element(&element.id).is_some_and(|old| {
                            old.data() && old.get("sourceId") != element.get("sourceId")
                        })
                    {
                        return Err(err("source_replace_forbidden"));
                    }
                    let parent = draft
                        .elements
                        .iter_mut()
                        .find(|e| e.id == parent_id)
                        .ok_or_else(|| err("parent_not_found"))?;
                    let ids = parent
                        .children
                        .as_mut()
                        .ok_or_else(|| err("element_not_container"))?;
                    if let Some(i) = index {
                        if i > ids.len() {
                            return Err(err("index_out_of_bounds"));
                        }
                        ids.insert(i, element.id.clone());
                    } else if !ids.contains(&element.id) {
                        ids.push(element.id.clone())
                    }
                    draft.elements.push(element);
                }
                Op::RemoveElement { element_id } => {
                    if draft.root == element_id {
                        return Err(err("root_remove_forbidden"));
                    }
                    let i = draft
                        .elements
                        .iter()
                        .position(|e| e.id == element_id)
                        .ok_or_else(|| err("element_not_found"))?;
                    draft.elements.remove(i);
                    for node in &mut draft.elements {
                        if let Some(ids) = &mut node.children {
                            ids.retain(|id| *id != element_id)
                        }
                    }
                }
                Op::AddSource { source } => {
                    if base
                        .sources
                        .iter()
                        .chain(&draft.sources)
                        .any(|x| x.source_id == source.source_id)
                    {
                        return Err(err("source_id_reused"));
                    }
                    draft.sources.push(source)
                }
                Op::RemoveSource { source_id } => {
                    let i = draft
                        .sources
                        .iter()
                        .position(|s| s.source_id == source_id)
                        .ok_or_else(|| err("source_not_found"))?;
                    draft.sources.remove(i);
                }
            }
        }
        draft.validate()?;
        Ok(draft)
    }
}

pub(super) fn schema(create: bool) -> (&'static str, Value) {
    let condition = json!({"type":"object","required":["filter","in"],"properties":{"filter":{"type":"string"},"in":{"type":"array","items":{"type":"string"}}},"additionalProperties":false});
    let source = json!({"type":"object","additionalProperties":false,"required":["sourceId","kind","binding"],"properties":{
        "sourceId":{"type":"string"},"kind":{"const":"data_table"},"binding":{"type":"object","required":["widgetId"],"additionalProperties":false,"properties":{"widgetId":{"type":"string"}}}
    }});
    let mut fields = Map::new();
    for key in [
        "title",
        "subtitle",
        "layout",
        "heading",
        "description",
        "defaultTabId",
        "label",
        "markdown",
        "body",
        "tone",
        "sourceId",
        "emphasis",
    ] {
        fields.insert(key.into(), json!({"type":["string","null"]}));
    }
    fields.insert(
        "columns".into(),
        json!({"type":["integer","array","null"],"items":{"type":"string"}}),
    );
    fields.insert(
        "citations".into(),
        json!({"type":["array","null"],"items":{"type":"string"}}),
    );
    fields.insert("filters".into(),json!({"type":"array","items":{"type":"object","required":["id","label","defaultValue","options"],"properties":{
        "id":{"type":"string"},"label":{"type":"string"},"defaultValue":{"type":"string"},
        "options":{"type":"array","items":{"type":"object","properties":{"label":{"type":"string"},"value":{"type":"string"}},"required":["label","value"]}}
    }}}));
    let props = json!({"type":"object","properties":fields,"additionalProperties":false});
    let children = json!({"type":"array","items":{"type":"string"},"minItems":1,"maxItems":12});
    let element = json!({"type":"object","required":["id","type","props"],"additionalProperties":false,"properties":{
        "id":{"type":"string"},"type":{"enum":["report_root","section","grid","tabs","tab_panel","narrative","callout","table","data_block","filter_bar"]},
        "props":props,"children":children,"visibleWhen":condition
    }});
    if create {
        (
            "Create dynamic_report.v2. Use a report_root with title, layout report/dashboard and children IDs, section.heading, grid.columns 2/3, tabs.defaultTabId and tab_panel.label. Narrative uses markdown, callout tone/title/body. Filter props.filters have id,label,defaultValue,options. Use only data_table widgetIds returned by read_report this turn. Never supply data rows. Cite source IDs for figures.",
            json!({"type":"object","additionalProperties":false,"required":["schemaVersion","root","elements","sources"],"properties":{
                "schemaVersion":{"const":"dynamic_report.v2"},"root":{"type":"string"},"elements":{"type":"array","minItems":2,"maxItems":40,"items":element},"sources":{"type":"array","maxItems":8,"items":source}
            }}),
        )
    } else {
        (
            "Read current baseRev first. Apply ordered element-ID edits atomically. Set fields or visibleWhen to null to remove them. Data bindings cannot be replaced.",
            json!({"type":"object","required":["reportId","baseRev","ops"],"additionalProperties":false,"properties":{
                "reportId":{"type":"string"},"baseRev":{"type":"integer","minimum":1},"ops":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"object","required":["op"],"additionalProperties":false,"properties":{
                    "op":{"enum":["update_element","set_children","add_element","remove_element","add_source","remove_source"]},
                    "elementId":{"type":"string"},"props":props,"visibleWhen":{"oneOf":[condition,{"type":"null"}]},"children":children,"element":element,"parentId":{"type":"string"},"index":{"type":"integer","minimum":0},"source":source,"sourceId":{"type":"string"}
                }}}
            }}),
        )
    }
}
