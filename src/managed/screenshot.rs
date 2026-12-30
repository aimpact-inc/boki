//! Only the desktop picker reads the source path. The Host stores the original and a small
//! preview privately and resolves their hashes through the task's evidence, never from a UI path.
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

use super::controller::{Controller, blocking, error};
use crate::board::sha256_hex;
use crate::bridge::write_private_atomic;
use crate::tasks::{Fact, Seen, TaskError, UserStep};
use byok_platform::directory::Directory;
use image::{ImageFormat, ImageReader, Limits};

const MAX_BYTES: u64 = 12 * 1024 * 1024;
const SIDE: u32 = 8192;
const PIXELS: u64 = 8192 * 4320;
const BAD_IMAGE: &str = "Choose a PNG or JPEG screenshot up to 12 MB and 8192 × 4320 pixels.";
const GONE: &str = "This screenshot is missing or has changed.";
const PICTURES: &str = "task-screenshots";

#[derive(Clone, PartialEq, Eq)]
pub struct Screenshot(Arc<[u8]>);

impl std::fmt::Debug for Screenshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Screenshot").field(&self.0.len()).finish()
    }
}

impl Screenshot {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, TaskError> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(TaskError::Refused(BAD_IMAGE));
        }
        Ok(Self(bytes.into()))
    }

    pub(crate) fn pick(path: &Path) -> Result<Self, TaskError> {
        let fail = || TaskError::Refused(BAD_IMAGE);
        let parent = path
            .parent()
            .ok_or_else(fail)?
            .canonicalize()
            .map_err(|_| fail())?;
        let name = path.file_name().ok_or_else(fail)?;
        let dir = Directory::open(&parent).map_err(|_| fail())?;
        let file = dir.open_file(Path::new(name)).map_err(|_| fail())?;
        let mut data = vec![];
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|_| fail())?;
        Self::from_bytes(data)
    }
}

/// A decoded picture for one view. No local path reaches the renderer.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub evidence: String,
    pub commit: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

fn decode(bytes: &[u8], side: u32) -> Result<image::DynamicImage, TaskError> {
    let fail = || TaskError::Refused(BAD_IMAGE);
    let format = image::guess_format(bytes).map_err(|_| fail())?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(fail());
    }
    let reader = || ImageReader::with_format(Cursor::new(bytes), format);
    let (w, h) = reader().into_dimensions().map_err(|_| fail())?;
    if w == 0 || h == 0 || w > side || h > side || u64::from(w) * u64::from(h) > PIXELS {
        return Err(fail());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(160 * 1024 * 1024);
    let mut read = reader();
    read.limits(limits);
    read.decode().map_err(|_| fail())
}

fn keep(root: &Path, shot: Screenshot) -> Result<String, TaskError> {
    let original = decode(&shot.0, SIDE)?;
    let mut thumb = Cursor::new(Vec::new());
    original
        .thumbnail(240, 160)
        .write_to(&mut thumb, ImageFormat::Png)
        .map_err(error)?;
    let folder = Directory::open(root)
        .map_err(error)?
        .create_dir_all(Path::new(PICTURES))
        .map_err(error)?;
    let save = |data: &[u8]| {
        let digest = sha256_hex(data);
        write_private_atomic(&folder, &digest, "screenshot", data).map_err(error)?;
        Ok::<_, TaskError>(digest)
    };
    Ok(format!("{}:{}", save(&shot.0)?, save(&thumb.into_inner())?))
}

impl Controller {
    pub(super) async fn attach_screenshot(
        &self,
        task: &str,
        request: &str,
        candidate: String,
        seen: Seen,
        picture: Screenshot,
    ) -> Result<(), TaskError> {
        self.tasks.verified_task(task).await?;
        let root = self.root.clone();
        let artifact = blocking(move || keep(&root, picture)).await?;
        let _guard = self.gate.lock().await;
        let basis = self.tasks.basis(task).await?;
        if self.is_merging(task) {
            return Err(TaskError::Stale);
        }
        let facts = self.facts(&basis).await?;
        let step = UserStep::Screenshot {
            candidate,
            artifact,
        };
        self.tasks
            .evidence()
            .user(request, step, seen, &facts)
            .await?;
        Ok(())
    }

    pub(crate) async fn screenshot(
        &self,
        task: &str,
        id: Option<&str>,
        original: bool,
    ) -> Result<Option<Picture>, TaskError> {
        self.tasks.dependencies().readable().await?;
        let record = self.tasks.evidence().record(task).await?;
        let current = record.candidate();
        let Some((request, shot)) = record
            .evidence()
            .filter(|(request, e)| {
                matches!(e.fact, Fact::Screenshot)
                    && match id {
                        Some(wanted) => wanted == *request,
                        None => current.is_some_and(|v| v.id == e.candidate),
                    }
            })
            .last()
        else {
            return Ok(None);
        };
        let commit = record
            .candidates()
            .find(|v| v.id == shot.candidate)
            .ok_or(TaskError::Stale)?
            .commit
            .clone();
        let evidence = request.to_owned();
        let (full, small) = shot
            .artifact
            .split_once(':')
            .ok_or(TaskError::Refused(GONE))?;
        let digest = if original { full } else { small }.to_string();
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(TaskError::Refused(GONE));
        }
        let root = self.root.clone();
        blocking(move || {
            let gone = || TaskError::Refused(GONE);
            let file = Directory::open(&root)
                .and_then(|dir| dir.open_dir(Path::new(PICTURES)))
                .and_then(|dir| dir.open_file(Path::new(&digest)))
                .map_err(|_| gone())?;
            let mut data = vec![];
            let max = if original { MAX_BYTES } else { 256 * 1024 };
            file.take(max + 1)
                .read_to_end(&mut data)
                .map_err(|_| gone())?;
            if data.len() as u64 > max || sha256_hex(&data) != digest {
                return Err(gone());
            }
            let image = decode(&data, if original { SIDE } else { 240 })?.into_rgba8();
            Ok(Some(Picture {
                evidence,
                commit,
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw().into(),
            }))
        })
        .await
    }
}
