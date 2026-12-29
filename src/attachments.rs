//! The files that the owner sends to a bot. They are copied into its home, where all its agents
//! start, so that each of them finds a file under the path in the message.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use byok_platform::directory::Directory;

/// Where they lie in the home of a bot.
pub(crate) const SHELF: &str = "files";
const MOST_BYTES: u64 = 100 * 1024 * 1024;

const TOO_BIG: &str = "A file can have 100 MB at most.";
const NOT_COPIED: &str = "Boki couldn’t copy the file. Check that it is still there.";

/// Copies `files` onto `shelf` and tells their paths from the home. All of them are kept, or none.
pub(crate) fn keep(shelf: &Directory, files: &[PathBuf]) -> Result<Vec<String>, String> {
    let mut kept = Vec::new();
    for file in files {
        if let Err(error) = copy(shelf, file, &mut kept) {
            for name in &kept {
                let _ = shelf.remove_file(Path::new(name));
            }
            log::warn!("attachment: {error}");
            return Err(if error.kind() == ErrorKind::FileTooLarge {
                TOO_BIG.into()
            } else {
                NOT_COPIED.into()
            });
        }
    }
    Ok(kept.iter().map(|name| format!("{SHELF}/{name}")).collect())
}

fn copy(shelf: &Directory, file: &Path, kept: &mut Vec<String>) -> io::Result<()> {
    let mut from = File::open(file)?;
    let about = from.metadata()?;
    if !about.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    if about.len() > MOST_BYTES {
        return Err(ErrorKind::FileTooLarge.into());
    }
    let (name, mut to) = free_name(shelf, file)?;
    // From here on a failure takes the new file away too.
    kept.push(name);
    io::copy(&mut from, &mut to)?;
    Ok(())
}

/// A new file named after `file`, with a number when the shelf has that name already.
fn free_name(shelf: &Directory, file: &Path) -> io::Result<(String, File)> {
    let part = |part: Option<&std::ffi::OsStr>| {
        // The name stands in a message, where a line break would end it.
        part.map(|p| p.to_string_lossy().replace(char::is_control, "_"))
    };
    let stem = part(file.file_stem()).ok_or(ErrorKind::InvalidFilename)?;
    let ending = part(file.extension()).map_or_else(String::new, |e| format!(".{e}"));
    for number in 1..1000 {
        let name = if number == 1 {
            format!("{stem}{ending}")
        } else {
            format!("{stem} ({number}){ending}")
        };
        match shelf.create_new_file(Path::new(&name)) {
            Ok(made) => return Ok((name, made)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_kept_together_or_not_at_all() {
        let root = tempfile::tempdir().unwrap();
        // The system's own directory for this can lie behind a link, which `Directory` refuses.
        let root = root.path().canonicalize().unwrap();
        let (home, desk) = (root.join("home"), root.join("desk"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&desk).unwrap();
        let shelf = Directory::open(&home).unwrap();
        let plan = desk.join("plan.md");
        std::fs::write(&plan, "first").unwrap();
        assert_eq!(
            keep(&shelf, std::slice::from_ref(&plan)).unwrap(),
            ["files/plan.md"]
        );
        std::fs::write(&plan, "second").unwrap();
        assert_eq!(
            keep(&shelf, std::slice::from_ref(&plan)).unwrap(),
            ["files/plan (2).md"]
        );
        assert_eq!(
            std::fs::read_to_string(home.join("plan.md")).unwrap(),
            "first"
        );
        assert!(keep(&shelf, &[plan, desk.join("gone.md")]).is_err());
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 2);
        assert!(keep(&shelf, &[desk]).is_err());
    }
}
