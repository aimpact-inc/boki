//! The UI confirms an immutable snapshot, scoped to one source and connected account.
//! An interrupted create is ambiguous. Never turn a retry into a second remote file.
use super::{Problem, Provider, Result, State};
use crate::board::sha256_hex;
use crate::desktop::browser::host::Browsers;
use byok_platform::directory::{Directory, FileVersion};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::Read,
    path::{Path, PathBuf},
};
const MAX: usize = 64 * 1024 * 1024;
#[derive(Clone, PartialEq, Eq)]
pub struct Source {
    pub(crate) identity: String,
    pub(crate) revision: Option<u64>,
    pub(crate) text: String,
    pub(crate) attachment: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    remote: String,
    digest: String,
    title: String,
    revision: Option<u64>,
    follow: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<Link>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    scope: String,
    identity: String,
    path: PathBuf,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Preview {
    scope: String,
    key: String,
    pub(super) bytes: Bytes,
    pub(super) ext: String,
    pub(crate) filename: Option<String>,
    digest: String,
    prior: Option<Receipt>,
    file: Option<Link>,
    pub(crate) report: bool,
    pub(crate) revision: Option<u64>,
    pub(crate) follow: bool,
}
impl Preview {
    pub(crate) fn unchanged(&self) -> bool {
        self.prior.as_ref().is_some_and(|r| r.digest == self.digest)
    }
    pub(crate) fn title(&self) -> Option<&str> {
        self.prior.as_ref().map(|r| r.title.as_str())
    }
    pub(super) fn remote(&self) -> Option<&str> {
        self.prior.as_ref().map(|r| r.remote.as_str())
    }
    pub(super) fn mime(&self) -> &'static str {
        match self.ext.as_str() {
            "pdf" => "application/pdf",
            "html" => "text/html; charset=utf-8",
            "csv" => "text/csv; charset=utf-8",
            _ => "text/markdown; charset=utf-8",
        }
    }
}
pub(crate) fn scope(provider: Provider, state: &State) -> Result<String> {
    let State::Connected { account, profile } = state else {
        return Err(Problem::Changed);
    };
    Ok(sha256_hex(
        json!([
            format!("{provider:?}"),
            provider.client_id(),
            account,
            profile
        ])
        .to_string()
        .as_bytes(),
    ))
}
pub(crate) fn valid_title(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 180
        && !name.starts_with('-')
        && !name
            .chars()
            .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        && !name.ends_with(['.', ' '])
}
struct Entry {
    dir: Directory,
    path: PathBuf,
    seen: Option<FileVersion>,
    receipt: Option<Receipt>,
}
impl Entry {
    fn open(root: &Path, key: &str) -> Result<Self> {
        let dir =
            Directory::create(&root.join("host/document-links")).map_err(|_| Problem::Storage)?;
        let path = PathBuf::from(format!("{key}.json"));
        let (seen, receipt) = match dir.open_file(&path) {
            Ok(file) => {
                let seen = FileVersion::of(&file).map_err(|_| Problem::Storage)?;
                let rec: Option<Receipt> =
                    serde_json::from_reader(file.take(16 * 1024)).map_err(|_| Problem::Storage)?;
                let rec = rec.ok_or(Problem::Unconfirmed)?;
                if rec.remote.is_empty() {
                    return Err(Problem::Storage);
                }
                (Some(seen), Some(rec))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(_) => return Err(Problem::Storage),
        };
        Ok(Self {
            dir,
            path,
            seen,
            receipt,
        })
    }
    fn write(&self, receipt: Option<&Receipt>) -> Result<()> {
        let raw = serde_json::to_vec(&receipt).map_err(|_| Problem::Storage)?;
        self.dir
            .replace_file(&self.path, &raw, self.seen)
            .map_err(|_| Problem::Storage)?;
        self.dir.sync().map_err(|_| Problem::Storage)
    }
}

pub(super) fn inspect(root: &Path, p: Provider, state: &State, source: Source) -> Result<Preview> {
    if !p.documents() || source.identity.is_empty() {
        return Err(Problem::Invalid);
    }
    let scope = scope(p, state)?;
    let file = source.attachment.clone().map(|path| Link {
        scope: scope.clone(),
        identity: source.identity.clone(),
        path,
    });
    let (ext, filename, bytes) = if let Some(path) = source.attachment {
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(Problem::Attachment)?;
        let ext = path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !path.is_absolute() || !p.extensions().contains(&ext.as_str()) {
            return Err(Problem::Attachment);
        }
        let dir = Directory::open(path.parent().ok_or(Problem::Attachment)?)
            .map_err(|_| Problem::Attachment)?;
        let mut file = dir
            .open_file(Path::new(name))
            .map_err(|_| Problem::Attachment)?;
        let meta = file.metadata().map_err(|_| Problem::Attachment)?;
        if !meta.is_file() || meta.len() > MAX as u64 {
            return Err(Problem::Attachment);
        }
        let before = FileVersion::of(&file).map_err(|_| Problem::Attachment)?;
        if byok_platform::directory::links(&file).map_err(|_| Problem::Attachment)? != 1 {
            return Err(Problem::Attachment);
        }
        let mut data = vec![];
        (&mut file)
            .take(MAX as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| Problem::Attachment)?;
        if FileVersion::of(&file).map_err(|_| Problem::Attachment)? != before {
            return Err(Problem::Changed);
        }
        let invalid = if ext == "pdf" {
            !data.starts_with(b"%PDF-")
        } else {
            std::str::from_utf8(&data).is_err()
        };
        if invalid {
            return Err(Problem::Attachment);
        }
        (ext, Some(name.to_owned()), Bytes::from(data))
    } else {
        ("md".to_owned(), None, Bytes::from(source.text))
    };
    if bytes.is_empty() || bytes.len() > MAX {
        return Err(Problem::Attachment);
    }
    let key = sha256_hex(
        json!([scope, source.identity, ext, filename])
            .to_string()
            .as_bytes(),
    );
    let prior = Entry::open(root, &key)?.receipt;
    let revision = if filename.is_none() {
        source.revision
    } else {
        None
    };
    if prior.as_ref().is_some_and(|r| r.revision > revision) {
        return Err(Problem::Older);
    }
    if let Some(link) = prior.as_ref().and_then(|r| r.file.as_ref())
        && Some(link) != file.as_ref()
    {
        return Err(Problem::Changed);
    }
    let follow = prior.as_ref().is_some_and(|r| r.follow);
    let digest = sha256_hex(&bytes);
    Ok(Preview {
        file,
        report: false,
        key,
        scope,
        ext,
        filename,
        bytes,
        prior,
        revision,
        follow,
        digest,
    })
}

pub(super) async fn save(
    root: &Path,
    p: Provider,
    state: &State,
    title: &str,
    preview: &Preview,
    write: impl AsyncFnOnce() -> Result<String>,
) -> Result<()> {
    if preview.scope != scope(p, state)? || !valid_title(title) {
        return Err(Problem::Changed);
    }
    let mut entry = Entry::open(root, &preview.key)?;
    if entry.receipt != preview.prior || preview.title().is_some_and(|t| t != title) {
        return Err(Problem::Changed);
    }
    if preview.unchanged() {
        if let Some(mut r) = entry.receipt.clone()
            && (r.follow != preview.follow || r.revision != preview.revision)
        {
            r.follow = preview.follow;
            r.file = preview.file.clone().filter(|_| preview.follow);
            r.revision = preview.revision;
            entry.write(Some(&r))?;
        }
        return Ok(());
    }
    if entry.receipt.is_none() {
        entry.write(None)?;
        entry.seen = Some(
            FileVersion::of(
                &entry
                    .dir
                    .open_file(&entry.path)
                    .map_err(|_| Problem::Storage)?,
            )
            .map_err(|_| Problem::Storage)?,
        );
    }
    let remote = write().await?;
    if remote.is_empty()
        || remote.len() > 2048
        || remote.starts_with('-')
        || remote.chars().any(char::is_control)
    {
        return Err(Problem::Save);
    }
    entry.write(Some(&Receipt {
        remote,
        title: title.into(),
        digest: preview.digest.clone(),
        revision: preview.revision,
        follow: preview.follow,
        file: preview.file.clone().filter(|_| preview.follow),
    }))
}

// A topic can have several consecutive deliveries. Only the current Lead's
// published summaries share a destination, never an expert or a superseded answer.
pub(crate) fn report_id(topic: &str, author: &str) -> String {
    json!(["report", topic, author]).to_string()
}
pub(super) fn reports(board: &crate::board::Board) -> Vec<Source> {
    let leads: std::collections::BTreeMap<_, _> = board
        .topics
        .iter()
        .filter(|t| !t.archived)
        .map(|t| (t.id.as_str(), t.lead_bot_id.as_str()))
        .collect();
    let mut latest = std::collections::BTreeMap::new();
    for post in &board.posts {
        if !post.delivered
            || post.kind != crate::board::TopicPostKind::Synthesis
            || leads.get(post.topic_id.as_str()).copied() != Some(post.author.as_str())
        {
            continue;
        }
        let row = latest.entry(&post.topic_id).or_insert(post);
        if row.seq < post.seq {
            *row = post
        }
    }
    latest
        .values()
        .map(|post| Source {
            identity: report_id(&post.topic_id, &post.author),
            text: crate::board::split_reply(&post.text).0.to_owned(),
            revision: Some(post.seq),
            attachment: None,
        })
        .collect()
}
pub(super) fn next_update(
    root: &Path,
    p: Provider,
    state: &State,
    source: Source,
) -> Result<Option<super::Action>> {
    let doc = inspect(root, p, state, source)?;
    let Some(prior) = &doc.prior else {
        return Ok(None);
    };
    if !prior.follow || doc.revision <= prior.revision {
        return Ok(None);
    }
    Ok(Some(super::Action::Save {
        title: prior.title.clone(),
        preview: Box::new(doc),
    }))
}

use crate::board::reports::Report;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Report,
    Csv,
}
pub(super) async fn prepare_report(
    root: &Path,
    p: Provider,
    state: &State,
    r: &Report,
    format: Format,
    automatic: bool,
    browsers: &Browsers,
) -> Result<Option<Preview>> {
    let scope = scope(p, state)?;
    if automatic
        && r.layout.as_ref().is_some_and(|v| {
            v.sources
                .values()
                .any(|s| s.status != gen_ui_host::upgrade::BlockStatus::Ready)
        })
    {
        return Ok(None);
    }
    let (ext, source) = match format {
        Format::Csv if p.cloud() => (
            "csv",
            r.draft
                .data
                .as_ref()
                .ok_or(Problem::Invalid)?
                .csv()
                .map_err(|_| Problem::Invalid)?,
        ),
        Format::Report if p.cloud() => ("pdf", r.draft.html().into_bytes()),
        Format::Report => ("md", r.draft.render().into_bytes()),
        _ => return Err(Problem::Invalid),
    };
    let key = sha256_hex(json!([scope, r.identity(), ext]).to_string().as_bytes());
    let prior = Entry::open(root, &key)?.receipt;
    if prior.as_ref().is_some_and(|v| v.revision > Some(r.rev)) {
        return Err(Problem::Older);
    }
    if automatic && prior.as_ref().is_some_and(|v| v.revision == Some(r.rev)) {
        return Ok(None);
    }
    // Hash the deterministic source. PDF metadata changes between renders.
    let digest = sha256_hex(&source);
    let bytes = if ext == "pdf" && prior.as_ref().is_none_or(|v| v.digest != digest) {
        crate::desktop::browser::host::print_report(
            browsers,
            std::str::from_utf8(&source).map_err(|_| Problem::Invalid)?,
        )
        .await
        .map_err(|_| Problem::Print)?
    } else {
        source
    };
    Ok(Some(Preview {
        scope,
        key,
        bytes: bytes.into(),
        ext: ext.into(),
        filename: None,
        digest,
        prior,
        revision: Some(r.rev),
        follow: false,
        file: None,
        report: true,
    }))
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Batch {
    pub leads: Vec<Source>,
    pub library: crate::board::reports::Library,
}
#[derive(Clone)]
pub(super) enum Work {
    Lead(Source),
    Report(Arc<Report>),
}
impl Batch {
    pub fn jobs(&self, p: Provider, state: &State) -> Vec<(Provider, Work)> {
        let Ok(key) = scope(p, state) else {
            return Vec::new();
        };
        let mut jobs = self
            .leads
            .iter()
            .cloned()
            .map(|v| (p, Work::Lead(v)))
            .collect::<Vec<_>>();
        for r in &self.library.items {
            if self
                .library
                .subscriptions
                .get(&r.bot)
                .is_some_and(|v| v.contains(&key))
            {
                jobs.push((p, Work::Report(r.clone())))
            }
        }
        jobs
    }
}
impl Work {
    pub fn identity(&self) -> (String, Option<u64>) {
        match self {
            Self::Lead(source) => (source.identity.clone(), source.revision),
            Self::Report(r) => (r.identity(), Some(r.rev)),
        }
    }
    pub async fn prepare(
        self,
        root: &Path,
        p: Provider,
        state: &State,
        browsers: &Browsers,
    ) -> Result<Option<super::Action>> {
        match self {
            Self::Lead(source) => next_update(root, p, state, source),
            Self::Report(r) => {
                let Some(doc) =
                    prepare_report(root, p, state, &r, Format::Report, true, browsers).await?
                else {
                    return Ok(None);
                };
                let title = doc.title().map(str::to_owned).unwrap_or_else(|| {
                    let s = r
                        .draft
                        .title
                        .trim()
                        .replace(|c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c), "_");
                    let s = s.trim_start_matches('-').trim_end_matches([' ', '.']);
                    let clean = s.chars().take(44).collect::<String>();
                    if valid_title(&clean) {
                        clean
                    } else {
                        r.id.clone()
                    }
                });
                Ok(Some(super::Action::Save {
                    title,
                    preview: Box::new(doc),
                }))
            }
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct Watched {
    pub key: String,
    pub name: String,
}
fn linked(root: &Path, p: Provider, state: &State) -> Result<Vec<(String, Receipt, Link)>> {
    let scope = scope(p, state)?;
    let dir = Directory::create(&root.join("host/document-links")).map_err(|_| Problem::Storage)?;
    let mut keys = vec![];
    let _ = dir
        .each_name(|name| {
            if let Some(key) = name.to_str().and_then(|v| v.strip_suffix(".json"))
                && key.len() == 64
                && key.bytes().all(|v| v.is_ascii_hexdigit())
            {
                keys.push(key.to_string());
            }
            std::ops::ControlFlow::<()>::Continue(())
        })
        .map_err(|_| Problem::Storage)?;
    let mut links = vec![];
    for key in keys {
        let row = match Entry::open(root, &key) {
            Err(Problem::Unconfirmed) => continue,
            r => r?,
        };
        if let Some(r) = row.receipt
            && r.follow
            && let Some(link) = r.file.clone()
            && link.scope == scope
        {
            links.push((key, r, link));
        }
    }
    Ok(links)
}
pub(super) fn manage(
    root: &Path,
    p: Provider,
    state: &State,
    remove: Option<&str>,
) -> Result<Vec<Watched>> {
    let mut items = vec![];
    for (key, r, link) in linked(root, p, state)? {
        if Some(key.as_str()) == remove {
            let entry = Entry::open(root, &key)?;
            if entry.receipt.as_ref() != Some(&r) {
                return Err(Problem::Changed);
            }
            entry.write(Some(&Receipt {
                file: None,
                follow: false,
                ..r
            }))?;
        } else {
            items.push(Watched {
                key,
                name: link
                    .path
                    .file_name()
                    .map(|v| v.to_string_lossy().into_owned())
                    .ok_or(Problem::Attachment)?,
            });
        }
    }
    Ok(items)
}
#[derive(Default)]
pub(super) struct Files {
    links: BTreeMap<Provider, Vec<(String, Receipt, Link)>>,
    versions: BTreeMap<String, (FileVersion, bool)>,
}
impl Files {
    pub fn refresh(&mut self, root: &Path, p: Provider, state: &State) -> Result<()> {
        if let Some(rows) = self.links.remove(&p) {
            for (key, _, _) in rows {
                self.versions.remove(&key);
            }
        }
        if !matches!(state, State::Connected { .. }) {
            return Ok(());
        }
        let rows = linked(root, p, state)?;
        if !rows.is_empty() {
            self.links.insert(p, rows);
        }
        Ok(())
    }
    pub fn active(&self) -> bool {
        !self.links.is_empty()
    }
    pub fn next(
        &mut self,
        root: &Path,
        states: &BTreeMap<Provider, State>,
    ) -> Option<(Provider, Result<super::Action>)> {
        for (&p, rows) in &self.links {
            let Some(state @ State::Connected { .. }) = states.get(&p) else {
                continue;
            };
            for (key, r, l) in rows {
                if scope(p, state).ok().as_ref() != Some(&l.scope) {
                    continue;
                }
                let path = &l.path;
                let opened = path
                    .parent()
                    .zip(path.file_name())
                    .and_then(|(parent, name)| {
                        Directory::open(parent)
                            .ok()?
                            .open_file(Path::new(name))
                            .ok()
                    });
                let Some(version) = opened.as_ref().and_then(|f| FileVersion::of(f).ok()) else {
                    self.versions.remove(key);
                    continue;
                };
                // Wait for two consistent observations after a write or atomic replacement.
                match self.versions.get_mut(key) {
                    Some((old, done)) if *old == version => {
                        if *done {
                            continue;
                        }
                        *done = true;
                    }
                    _ => {
                        self.versions.insert(key.clone(), (version, false));
                        continue;
                    }
                }
                let source = Source {
                    identity: l.identity.clone(),
                    revision: None,
                    text: String::new(),
                    attachment: Some(l.path.clone()),
                };
                match inspect(root, p, state, source) {
                    Ok(doc) if doc.key == *key && doc.follow && !doc.unchanged() => {
                        return Some((
                            p,
                            Ok(super::Action::Save {
                                title: r.title.clone(),
                                preview: Box::new(doc),
                            }),
                        ));
                    }
                    Err(e) => return Some((p, Err(e))),
                    _ => {}
                }
            }
        }
        None
    }
}
