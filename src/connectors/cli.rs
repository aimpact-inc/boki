//! Per-installation native CLIs. No shell, inherited personal CLI profile or global install.
use super::{Problem, Provider, Result, State, Updates};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use url::Url;

pub(crate) struct Cli {
    kind: Provider,
    home: PathBuf,
    package: &'static str,
    version: &'static str,
    bin: PathBuf,
    manifest: PathBuf,
}
impl Cli {
    pub fn new(root: &Path, kind: Provider) -> Self {
        let (name, package, version, dir) = match kind {
            Provider::Feishu => ("lark-cli", "@larksuite/cli", "1.0.101", "bin"),
            Provider::DingTalk => ("dws", "dingtalk-workspace-cli", "1.0.72", "vendor"),
            _ => unreachable!("not a document CLI"),
        };
        let home = root.join("host/tools").join(name);
        let prefix = if cfg!(windows) {
            home.clone()
        } else {
            home.join("lib")
        };
        let package_dir = prefix.join("node_modules").join(package);
        let bin = package_dir
            .join(dir)
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        Self {
            kind,
            home,
            bin,
            manifest: package_dir.join("package.json"),
            package,
            version,
        }
    }
    fn present(&self) -> bool {
        let Ok(raw) = std::fs::read(&self.manifest) else {
            return false;
        };
        self.bin.is_file()
            && serde_json::from_slice::<Value>(&raw)
                .is_ok_and(|v| v["version"] == self.version && v["name"] == self.package)
    }
    pub fn command(&self) -> Result<Command> {
        if !self.present() {
            return Err(Problem::Missing);
        }
        let mut c = Command::new(&self.bin);
        #[cfg(windows)]
        c.creation_flags(0x08000000);
        let config = self.home.join("config");
        if self.kind == Provider::Feishu {
            c.env("LARKSUITE_CLI_CONFIG_DIR", config)
                .env("LARKSUITE_CLI_NO_UPDATE_NOTIFIER", "1");
        } else {
            c.env("DWS_CONFIG_DIR", config)
                .env("DWS_LANG", "zh")
                .env("DWS_NO_UPDATE_CHECK", "1")
                .env("DWS_NO_SKILLS", "1");
        }
        c.current_dir(&self.home).kill_on_drop(true);
        Ok(c)
    }
    pub async fn install(&self) -> Result<State> {
        if self.present() {
            return Ok(State::Off);
        }
        byok_platform::directory::Directory::create(&self.home).map_err(|_| Problem::Storage)?;
        let pin = format!("{}@{}", self.package, self.version);
        #[cfg(not(windows))]
        let mut npm = Command::new("npm");
        #[cfg(windows)]
        let mut npm = {
            let node = std::env::var_os("ProgramFiles")
                .map(PathBuf::from)
                .ok_or(Problem::Install)?
                .join("nodejs");
            let mut command = Command::new(node.join("node.exe"));
            command
                .arg(node.join("node_modules/npm/bin/npm-cli.js"))
                .creation_flags(0x08000000);
            command
        };
        let installed = npm
            .args(["install", "--global", "--prefix"])
            .arg(&self.home)
            .args([
                "--no-audit",
                "--no-fund",
                "--no-progress",
                "--registry=https://registry.npmjs.org",
                &format!("--allow-scripts={pin}"),
                &pin,
            ])
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|_| Problem::Install)?;
        if !installed.success() || !self.present() {
            return Err(Problem::Install);
        }
        Ok(State::Off)
    }
    async fn run(
        &self,
        args: &[&str],
        updates: Option<&Updates>,
        body: Option<&str>,
    ) -> Result<Value> {
        let mut child = self
            .command()?
            .args(args)
            .stdin(if body.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Problem::Missing)?;
        let input = child.stdin.take();
        let mut stdout = child.stdout.take().unwrap().take(1024 * 1024);
        let mut stderr = BufReader::new(child.stderr.take().unwrap().take(1024 * 1024)).lines();
        let mut data = Vec::new();
        let mut failure = Problem::Cli;
        let write = async move {
            if let (Some(mut stream), Some(text)) = (input, body) {
                stream.write_all(text.as_bytes()).await?;
            }
            std::io::Result::Ok(())
        };
        let read = async {
            let mut next = false;
            while let Some(line) = stderr.next_line().await? {
                let text = line.trim();
                if let Some(events) = updates
                    && let Ok(url) = Url::parse(text)
                    && url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && (next
                        || self.kind == Provider::Feishu
                            && url.path() == "/page/cli"
                            && url.query_pairs().any(|(key, _)| key == "user_code"))
                {
                    events.send_replace(State::Challenge(text.into()));
                }
                next = matches!(
                    text,
                    "授权链接（已填入授权码）："
                        | "如果浏览器未自动打开，请手动访问:"
                        | "手动输入授权码的链接："
                );
                if let Ok(v) = serde_json::from_str::<Value>(text) {
                    match v["error"]["subtype"].as_str() {
                        Some("not_configured") => failure = Problem::Setup,
                        Some("forbidden" | "permission_denied") => failure = Problem::Admin,
                        _ => {}
                    }
                }
                if text.contains("管理员") {
                    failure = Problem::Admin
                }
            }
            std::io::Result::Ok(())
        };
        let (status, _, _, _) =
            tokio::try_join!(child.wait(), write, stdout.read_to_end(&mut data), read)
                .map_err(|_| Problem::Cli)?;
        if !status.success() {
            return Err(failure);
        }
        if args == ["auth", "logout"] {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&data).map_err(|_| Problem::Invalid)
    }
    pub async fn status(&self) -> Result<State> {
        match self.kind {
            Provider::Feishu => {
                let v = self.run(&["auth", "status", "--json"], None, None).await?;
                let user = &v["identities"]["user"];
                if user["available"] == false
                    && matches!(user["status"].as_str(), Some("missing" | "not_configured"))
                {
                    return Ok(if user["openId"].is_string() {
                        State::Expired
                    } else {
                        State::Off
                    });
                }
                if user["available"] != true {
                    return Err(Problem::Invalid);
                }
                let account = super::required(user, "openId")?;
                let app = super::required(&v, "appId")?;
                Ok(State::Connected {
                    account,
                    profile: app,
                })
            }
            Provider::DingTalk => {
                let v = self
                    .run(
                        &["auth", "status", "--readonly", "--format", "json"],
                        None,
                        None,
                    )
                    .await?;
                if v["success"] != true {
                    return Err(Problem::Invalid);
                }
                if v["authenticated"] == false && v["reason"].is_null() {
                    let list = self
                        .run(&["profile", "list", "--format", "json"], None, None)
                        .await?;
                    if list["success"] != true {
                        return Err(Problem::Invalid);
                    }
                    let profiles = list["profiles"].as_array().ok_or(Problem::Invalid)?;
                    return Ok(
                        if profiles.iter().any(|v| {
                            v["isCurrent"] == true
                                && matches!(v["status"].as_str(), Some("expired" | "revoked"))
                        }) {
                            State::Expired
                        } else {
                            State::Off
                        },
                    );
                }
                if v["authenticated"] != true {
                    return Err(Problem::Invalid);
                }
                let account = super::required(&v, "user_id")?;
                let corp = super::required(&v, "corp_id")?;
                Ok(State::Connected {
                    profile: format!("{corp}:{account}"),
                    account,
                })
            }
            _ => unreachable!(),
        }
    }
    pub async fn login(&self, updates: &Updates) -> Result<State> {
        let status = self.status().await;
        match status {
            Ok(v @ State::Connected { .. }) => return Ok(v),
            Err(Problem::Setup) if self.kind == Provider::Feishu => {}
            Err(e) => return Err(e),
            _ => {}
        }
        if self.kind == Provider::Feishu {
            if status == Err(Problem::Setup) {
                let result = self
                    .run(
                        &[
                            "config", "init", "--new", "--brand", "feishu", "--lang", "en",
                        ],
                        Some(updates),
                        None,
                    )
                    .await;
                if result.is_err() {
                    self.status().await?;
                }
            }
            let v = self
                .run(
                    &[
                        "auth",
                        "login",
                        "--domain",
                        "docs,drive",
                        "--no-wait",
                        "--json",
                    ],
                    None,
                    None,
                )
                .await?;
            let url = super::required(&v, "verification_url")?;
            let code = zeroize::Zeroizing::new(super::required(&v, "device_code")?);
            let seconds = v["expires_in"]
                .as_u64()
                .filter(|s| *s > 0)
                .ok_or(Problem::Invalid)?;
            super::challenge(updates, url)?;
            tokio::time::timeout(
                std::time::Duration::from_secs(seconds.min(600)),
                self.run(
                    &["auth", "login", "--device-code", &code, "--json"],
                    None,
                    None,
                ),
            )
            .await
            .map_err(|_| Problem::Timeout)??;
        } else {
            let v = self
                .run(
                    &[
                        "auth",
                        "login",
                        "--device",
                        "--no-browser",
                        "--format",
                        "json",
                    ],
                    Some(updates),
                    None,
                )
                .await?;
            if v["success"] != true {
                return Err(Problem::Cli);
            }
        }
        match self.status().await? {
            v @ State::Connected { .. } => Ok(v),
            _ => Err(Problem::Cli),
        }
    }
    pub async fn logout(&self) -> Result<State> {
        if self.kind == Provider::Feishu {
            if self.run(&["auth", "logout", "--json"], None, None).await?["ok"] != true {
                return Err(Problem::Cli);
            }
        } else {
            self.run(&["auth", "logout"], None, None).await?;
        }
        Ok(State::Off)
    }
    pub(super) async fn document(
        &self,
        expected: &State,
        title: &str,
        doc: &super::documents::Preview,
    ) -> Result<String> {
        let actual = self.status().await?;
        let State::Connected { profile, .. } = &actual else {
            return Err(Problem::Changed);
        };
        if &actual != expected {
            return Err(Problem::Changed);
        }
        let old = doc.remote();
        let feishu = self.kind == Provider::Feishu;
        let name = format!("{title}.{}", doc.ext);
        let dws = ["--profile", profile, "--format", "json"];
        if doc.ext != "md" {
            let tmp = tempfile::Builder::new()
                .prefix("export-")
                .tempdir_in(&self.home)
                .map_err(|_| Problem::Storage)?;
            let filename = format!("artifact.{}", doc.ext);
            let dir = byok_platform::directory::Directory::open(tmp.path())
                .map_err(|_| Problem::Storage)?;
            let mut file = dir
                .create_new_file(Path::new(&filename))
                .map_err(|_| Problem::Storage)?;
            std::io::Write::write_all(&mut file, &doc.bytes).map_err(|_| Problem::Storage)?;
            drop(file);
            let relative = tmp
                .path()
                .strip_prefix(&self.home)
                .map_err(|_| Problem::Storage)?
                .join(filename);
            let path = relative.to_str().ok_or(Problem::Storage)?;
            let mut args = if feishu {
                vec![
                    "drive", "+upload", "--as", "user", "--file", path, "--name", &name,
                ]
            } else {
                vec!["drive", "+upload", "--file", path, "--file-name", &name]
            };
            if let Some(id) = old {
                args.extend([if feishu { "--file-token" } else { "--node" }, id]);
            }
            if !feishu {
                args.push("--yes");
                args.extend(dws);
            }
            let v = self.run(&args, None, None).await?;
            return if feishu && v["ok"] == true {
                super::required(&v["data"], "file_token")
            } else if !feishu && v["success"] == true {
                super::required(&v, "nodeId")
            } else {
                Err(Problem::Save)
            };
        }
        let mut args = vec![if feishu { "docs" } else { "doc" }];
        if let Some(id) = old {
            args.extend([
                "+update",
                if feishu { "--doc" } else { "--node" },
                id,
                "--command",
                "overwrite",
            ]);
            if !feishu {
                args.push("--yes");
            }
        } else {
            args.extend(["+create", if feishu { "--title" } else { "--name" }, title]);
        }
        if feishu {
            args.extend(["--as", "user"]);
        }
        args.extend(["--doc-format", "markdown", "--content", "-"]);
        if !feishu {
            args.extend(dws);
        }
        let body = std::str::from_utf8(&doc.bytes).map_err(|_| Problem::Invalid)?;
        let v = self.run(&args, None, Some(body)).await?;
        if v["ok"] != true || !feishu && v["complete"] != true {
            return Err(Problem::Cli);
        }
        if let Some(id) = old {
            return Ok(id.to_owned());
        }
        if feishu {
            super::required(&v["data"]["document"], "document_id")
        } else {
            super::required(&v["data"], "nodeId")
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    #[tokio::test]
    async fn isolated_document_connectors_require_confirmed_account() {
        for kind in [Provider::Feishu, Provider::DingTalk] {
            let root = tempfile::tempdir().unwrap();
            let cli = Cli::new(&root.path().canonicalize().unwrap(), kind);
            assert!(matches!(cli.command(), Err(Problem::Missing)));
            std::fs::create_dir_all(cli.bin.parent().unwrap()).unwrap();
            std::fs::write(
                &cli.manifest,
                serde_json::json!({"name":cli.package,"version":cli.version}).to_string(),
            )
            .unwrap();
            let mut script = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(&cli.bin)
                .unwrap();
            script.write_all(br##"#!/bin/sh
set -eu
if [ -n "${LARKSUITE_CLI_CONFIG_DIR:-}" ]; then
  test "$LARKSUITE_CLI_CONFIG_DIR" = "$PWD/config"
  case "$*" in
    "auth status --json")
      if test -f connected;then echo '{"appId":"app","identities":{"user":{"available":true,"openId":"ou_fixture"}}}'
      else echo '{"appId":"app","identities":{"user":{"available":false,"status":"missing"}}}';fi;;
    "auth login --domain docs,drive --no-wait --json") echo '{"device_code":"fixture","verification_url":"https://example.invalid/login","expires_in":15}';;
    "auth login --device-code fixture --json") touch connected;echo '{"ok":true}';;
    "docs +create --title Sample --as user --doc-format markdown --content -") test "$(cat)" = "Example";echo '{"ok":true,"data":{"document":{"document_id":"local"}}}';;
    "docs +update --doc local --command overwrite --as user --doc-format markdown --content -") test "$(cat)" = "Updated"; echo '{"ok":true}';;
    "drive +upload --as user --file "*" --name Sample.pdf") test "$(cat "$6")" = '%PDF-test';echo '{"ok":true,"data":{"file_token":"pdfA"}}';;
    "drive +upload --as user --file "*" --name Sample.pdf --file-token pdfA") test "$(cat "$6")" = '%PDF-next';echo '{"ok":true,"data":{"file_token":"pdfA"}}';;
    "auth logout --json") rm connected;echo '{"ok":true}';;
    *) exit 1;;
  esac
else
  test "$DWS_CONFIG_DIR" = "$PWD/config"
  case "$*" in
    "auth status --readonly --format json")
      if test -f connected;then echo '{"success":true,"authenticated":true,"user_id":"local","corp_id":"org"}'
      else echo '{"success":true,"authenticated":false}';fi;;
    "profile list --format json") echo '{"success":true,"profiles":[]}';;
    "auth login --device --no-browser --format json") touch connected;echo '{"success":true}';;
    "doc +create --name Sample --doc-format markdown --content - --profile org:local --format json") test "$(cat)" = "Example";echo '{"ok":true,"complete":true,"data":{"nodeId":"local"}}';;
    "doc +update --node local --command overwrite --yes --doc-format markdown --content - --profile org:local --format json") test "$(cat)" = "Updated";echo '{"ok":true,"complete":true}';;
    "drive +upload --file "*" --file-name Sample.pdf --yes --profile org:local --format json") test "$(cat "$4")" = '%PDF-test';echo '{"success":true,"nodeId":"pdfA"}';;
    "drive +upload --file "*" --file-name Sample.pdf --node pdfA --yes --profile org:local --format json") test "$(cat "$4")" = '%PDF-next';echo '{"success":true,"nodeId":"pdfA"}';;
    "auth logout") rm connected;;
    *) exit 1;;
  esac
fi
"##).unwrap();
            drop(script);
            let (events, _) = tokio::sync::watch::channel(State::Off);
            let account = cli
                .login(&events)
                .await
                .unwrap_or_else(|e| panic!("{kind:?}: {e:?}"));
            assert!(matches!(account, State::Connected { .. }));
            use crate::connectors::documents::{Source, inspect, save};
            let dir = root.path().canonicalize().unwrap();
            let preview = |text: &str, attachment: Option<PathBuf>| {
                inspect(
                    &dir,
                    kind,
                    &account,
                    Source {
                        revision: None,
                        identity: "thread/one/message".into(),
                        text: text.into(),
                        attachment,
                    },
                )
                .unwrap()
            };
            let doc = preview("Example", None);
            assert_eq!(
                cli.document(&State::Off, "Sample", &doc).await,
                Err(Problem::Changed)
            );
            let send = async |d: &crate::connectors::documents::Preview| {
                save(&dir, kind, &account, "Sample", d, async || {
                    cli.document(&account, "Sample", d).await
                })
                .await
            };
            send(&doc).await.unwrap();
            assert_eq!(send(&doc).await, Err(Problem::Changed));
            let same = preview("Example", None);
            assert_eq!(same.remote(), Some("local"));
            assert!(same.unchanged());
            save(&dir, kind, &account, "Sample", &same, async || {
                panic!("duplicate write")
            })
            .await
            .unwrap();
            let changed = preview("Updated", None);
            send(&changed).await.unwrap();
            assert!(preview("Updated", None).unchanged());
            let pdf = dir.join("Report.pdf");
            std::fs::write(&pdf, b"%PDF-test").unwrap();
            let mut first = preview("", Some(pdf.clone()));
            first.follow = true;
            assert!(first.remote().is_none());
            std::fs::write(&pdf, b"%PDF-next").unwrap();
            send(&first).await.unwrap();
            use super::super::{
                Action,
                documents::{Files, manage},
            };
            let mut watcher = Files::default();
            watcher.refresh(&dir, kind, &account).unwrap();
            let states = std::collections::BTreeMap::from([(kind, account.clone())]);
            assert!(watcher.next(&dir, &states).is_none());
            let Some((
                _,
                Ok(Action::Save {
                    preview: second, ..
                }),
            )) = watcher.next(&dir, &states)
            else {
                panic!("expected automatic revision")
            };
            assert_eq!(second.remote(), Some("pdfA"));
            send(&second).await.unwrap();
            assert!(watcher.next(&dir, &states).is_none());
            let links = manage(&dir, kind, &account, None).unwrap();
            assert_eq!(links.len(), 1);
            let other = State::Connected {
                profile: "different".into(),
                account: "other".into(),
            };
            assert!(manage(&dir, kind, &other, None).unwrap().is_empty());
            assert!(
                manage(&dir, kind, &account, Some(&links[0].key))
                    .unwrap()
                    .is_empty()
            );
            watcher.refresh(&dir, kind, &account).unwrap();
            std::fs::write(pdf, b"%PDF-not-authorized").unwrap();
            assert!(!watcher.active());
            assert_eq!(
                save(
                    &dir,
                    kind,
                    &State::Connected {
                        profile: "wrong".into(),
                        account: "other".into()
                    },
                    "Sample",
                    &second,
                    async || panic!("account changed")
                )
                .await,
                Err(Problem::Changed)
            );
            assert_eq!(cli.status().await.unwrap(), account);
            let mut route = crate::board::messaging::FeishuRoute {
                app_id: "app".into(),
                owner: "ou_fixture".into(),
                recipient: "ou_test".into(),
            };
            if kind == Provider::Feishu {
                assert!(route.verified_command(&cli).await.is_some());
                route.app_id = "another-app".into();
                assert!(route.verified_command(&cli).await.is_none());
                route.app_id = "app".into();
                route.owner = "ou_different".into();
                assert!(route.verified_command(&cli).await.is_none());
                route.owner = "ou_fixture".into();
            }
            cli.logout().await.unwrap();
            assert_eq!(cli.status().await.unwrap(), State::Off);
            if kind == Provider::Feishu {
                assert!(route.verified_command(&cli).await.is_none());
            }
        }
    }
}
