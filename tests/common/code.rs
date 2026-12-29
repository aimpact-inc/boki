//! An isolated hc subscription plus a read-only GitHub CLI test double.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tempfile::TempDir;

pub struct CodeFixture {
    root: TempDir,
    done: Arc<AtomicBool>,
}

impl CodeFixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let fixture = Self { root, done };
        let socket = UnixListener::bind(fixture.socket()).unwrap();
        let done = fixture.done.clone();
        std::thread::spawn(move || {
            for mut stream in socket.incoming().flatten() {
                if done.load(Ordering::SeqCst) {
                    break;
                }
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                for (method, result) in [
                    (
                        "hello",
                        json!({
                            "generation":1, "framed":false, "core":{"id":"fixture"},
                            "features":["framed","attach","events","status","automatic_input"]
                        }),
                    ),
                    ("events.subscribe", json!({"terminals":[]})),
                ] {
                    line.clear();
                    if input.read_line(&mut line).unwrap_or_default() == 0 {
                        break;
                    }
                    let message: Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(message["method"], method);
                    let reply = json!({"jsonrpc":"2.0","id":1, "result":result});
                    let _ = writeln!(stream, "{reply}");
                }
            }
        });
        fs::write(fixture.gh(), r#"#!/bin/sh
set -eu
[ "$1" = api ] && [ "$2" = --hostname ] && [ "$3" = github.com ] && [ "$4" = --include ] || exit 1
cd "${0%/*}"
case "$(cat state)" in
login) printf 'HTTP/2.0 401 Unauthorized\r\n\r\n'; exit 1 ;;
offline) exit 1 ;;
limited) printf 'HTTP/2.0 429 Too Many Requests\r\n\r\n'; exit 1 ;;
esac
printf 'HTTP/2.0 200 OK\r\n\r\n'
case "$5" in
user) printf '{"id":17,"login":"fixture"}' ;;
graphql)
  [ "$(cat state)" != revoked ] || exit 1
  for arg in "$@"; do
    case "$arg" in
    owner=*) owner=${arg#owner=} ;;
    name=*) name=${arg#name=} ;;
    branch=*) branch=${arg#branch=refs/heads/} ;;
    esac
  done
  id=42
  [ "$name" != second ] || id=43
  sha=$(cat sha)
  printf '{"data":{"viewer":{"databaseId":17},"repository":{"databaseId":%d,"nameWithOwner":"%s/%s","defaultBranchRef":{"name":"main","target":{"oid":"%s"}},"requested":{"name":"%s","target":{"oid":"%s"}}}}}' "$id" "$owner" "$name" "$sha" "$branch" "$sha"
  ;;
*) exit 1 ;;
esac
"#).unwrap();
        fs::set_permissions(fixture.gh(), fs::Permissions::from_mode(0o700)).unwrap();
        fixture.set_sha(&"a".repeat(40));
        fixture.state("ok");
        fixture
    }

    pub fn socket(&self) -> PathBuf {
        self.root.path().join("core.sock")
    }

    pub fn gh(&self) -> PathBuf {
        self.root.path().join("gh")
    }

    pub fn state(&self, status: &str) {
        fs::write(self.root.path().join("state"), status).unwrap();
    }

    pub fn set_sha(&self, sha: &str) {
        fs::write(self.root.path().join("sha"), sha).unwrap();
    }

    pub fn connect(&self, dir: &Path, repo: &str) {
        let output = Command::new("git")
            .current_dir(dir)
            .args([
                "config",
                "--local",
                "remote.origin.url",
                &format!("https://github.com/{repo}.git"),
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
    }
}

impl Drop for CodeFixture {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.socket());
    }
}
