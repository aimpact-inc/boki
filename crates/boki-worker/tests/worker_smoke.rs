#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod smoke {
    use byok_device::home::DeviceRoot;
    use byok_runtime::Runtime;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    #[cfg(unix)]
    fn assert_no_worker_process(program: &Path) {
        let needle = program.to_string_lossy();
        let output = std::process::Command::new("ps")
            .args(["-axo", "pid=,stat=,args="])
            .output()
            .expect("list processes with ps");
        assert!(output.status.success(), "ps failed: {:?}", output.status);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let alive: Vec<&str> = stdout
            .lines()
            .filter(|line| line.contains(needle.as_ref()))
            .collect();
        assert!(
            alive.is_empty(),
            "expected zero boki-worker processes for {needle}, found:\n{}",
            alive.join("\n")
        );
    }

    #[cfg(not(unix))]
    fn assert_no_worker_process(_program: &Path) {}

    #[tokio::test]
    async fn discovers_runtimes_and_cleans_up_worker_process() {
        let tmp = tempfile::tempdir().expect("create temporary device root");
        // DeviceRoot::open refuses symlinked path components (e.g. macOS /var -> /private/var).
        let place = tmp.path().canonicalize().expect("canonicalize temp dir");
        let root = DeviceRoot::open(&place).expect("open device root");
        let homes = root.recover().await;
        let program = PathBuf::from(env!("CARGO_BIN_EXE_boki-worker"));
        let env = byok_device::environment::of_agents(std::env::vars_os());
        let runtimes = homes
            .workers(program.clone())
            .runtimes(env)
            .await
            .expect("discover worker runtimes");

        let by_id: BTreeMap<&str, _> = runtimes
            .iter()
            .map(|runtime| (runtime.descriptor().id.as_str(), runtime))
            .collect();

        assert!(by_id.contains_key("codex"), "missing codex descriptor");
        assert!(by_id.contains_key("claude"), "missing claude descriptor");
        assert!(
            !by_id.contains_key("cursor"),
            "cursor driver should be removed"
        );
        for id in ["grok", "opencode", "agy", "dsh", "hermes", "omp"] {
            let driver = by_id.get(id).expect("missing task driver").descriptor();
            assert!(driver.mcp_servers && !driver.read_only, "{id}");
        }
        let pi = by_id.get("pi").expect("missing pi descriptor");
        assert!(pi.descriptor().tool_gate);
        assert!(pi.descriptor().provider);
        assert!(pi.descriptor().provider_key);

        assert_no_worker_process(&program);
        drop(homes);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn acp_tasks_obey_the_worker_lifecycle() {
        use byok_device::workspaces::Place;
        use byok_runtime::testing::{Prompts, check_runtime};
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        let home = path.join("work");
        let scratch = path.join("scratch");
        let state = path.join("state");
        for dir in [&home, &scratch, &state] {
            std::fs::create_dir(dir).unwrap();
        }
        let executable = path.join("fixture");
        std::fs::write(
            &executable,
            include_bytes!("../../../tests/fixtures/task-acp.py"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let place = Place {
            home,
            reads: None,
            scratch,
            state,
        };
        let root = DeviceRoot::open(&path).unwrap().recover().await;
        // The ordinary discovery test checks that no copies of its executable remain.
        let program = path.join("acp-worker");
        std::fs::copy(env!("CARGO_BIN_EXE_boki-worker"), &program).unwrap();
        let env = byok_device::environment::of_agents(std::env::vars_os());
        for runtime in root
            .workers(program.clone())
            .runtimes(env.clone())
            .await
            .unwrap()
        {
            if !matches!(runtime.descriptor().id.as_str(), "dsh" | "hermes" | "omp") {
                continue;
            }
            let mut launch = place.launch(env.clone());
            launch.executable = Some(executable.clone());
            assert!(matches!(
                byok_runtime::open(&runtime, launch.clone()).await,
                Err(byok_runtime::OpenError::Missing(_))
            ));
            launch.without_asking = true;
            check_runtime(
                &runtime,
                launch,
                Prompts {
                    short: "[[short]]",
                    endless: "[[hold]]",
                },
            )
            .await;
        }
        assert_no_worker_process(&program);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn managed_worker_uses_only_the_verified_private_pipe() {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixListener;
        use tokio::time::{Duration, timeout};

        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let path = directory.path().canonicalize().unwrap();
        // The ordinary discovery test checks that no copies of its executable remain.
        let worker = path.join("managed-worker");
        std::fs::copy(env!("CARGO_BIN_EXE_boki-worker"), &worker).unwrap();
        let root = DeviceRoot::open(&path.join("device"))
            .unwrap()
            .recover()
            .await;
        let workers = root.workers(worker.clone());
        for matches in [true, false] {
            let dir = tempfile::tempdir_in(&path).unwrap();
            let start = UnixListener::bind(dir.path().join("start")).unwrap();
            let mut env = byok_device::environment::of_agents(std::env::vars_os());
            env.insert("BYOK_BOKI_RENDEZVOUS".into(), dir.path().as_os_str().into());
            let begin = async {
                let (mut start, _) = start.accept().await.unwrap();
                let proxy = start.peer_cred().unwrap().pid().unwrap();
                let child = std::process::Command::new(&worker)
                    .arg("--hc-worker")
                    .arg(dir.path())
                    .arg(proxy.to_string())
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let pid = if matches {
                    child.id()
                } else {
                    std::process::id()
                };
                start.write_u32(pid).await.unwrap();
                tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
                    .await
                    .unwrap()
            };
            let (answer, child) = timeout(Duration::from_secs(30), async {
                tokio::join!(workers.runtimes(env), begin)
            })
            .await
            .expect("both ends must close");
            assert!(child.stdout.is_empty(), "the terminal saw worker frames");
            if matches {
                assert!(
                    answer
                        .unwrap()
                        .iter()
                        .any(|r| r.descriptor().id.as_str() == "pi")
                );
                assert!(child.status.success());
            } else {
                assert!(answer.is_err());
                assert!(!child.status.success());
            }
        }
        assert_no_worker_process(&worker);
    }
}
