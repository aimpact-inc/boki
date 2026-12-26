//! The UI confirms an immutable snapshot, scoped to one source and connected account.
//! An interrupted create is ambiguous. Never turn a retry into a second remote file.
use super::{Problem, Provider, Result, State};
use crate::board::sha256_hex;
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
fn scope(provider: Provider, state: &State) -> Result<String> {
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
        let file = dir
            .open_file(Path::new(name))
            .map_err(|_| Problem::Attachment)?;
        let meta = file.metadata().map_err(|_| Problem::Attachment)?;
        if !meta.is_file() || meta.len() > MAX as u64 {
            return Err(Problem::Attachment);
        }
        let mut data = vec![];
        file.take(MAX as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| Problem::Attachment)?;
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
    let follow = prior.as_ref().is_some_and(|r| r.follow);
    let digest = sha256_hex(&bytes);
    Ok(Preview {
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
