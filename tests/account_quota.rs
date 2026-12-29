//! What the Host keeps of an account's usage, with a runtime whose answers the test writes.

#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use boki_app::bridge::{BridgeError, PersonalHostBridge, PersonalHostConfig, RuntimeSource};
use boki_app::quota::{Answer, CheckFailure, Kind, QuotaState, Scope, SignIn, Usage, Used, Window};
use byok_device::runtimes::Candidate;
use byok_kernel::{Executor, TenantId};
use byok_runtime::{
    AccountConfig, AccountIdentity, AccountStatus, AccountUsage, AccountUsageScope,
    AccountUsageWindow, Descriptor, Found, Launch, OpenError, Runtime, Session,
};
use common::host::open_real_host;
use tempfile::TempDir;
use tokio::sync::Semaphore;

const RUNTIME: &str = "demo-rt";
const WEEK_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// The service as the test wants it.
struct Service {
    /// Who is signed in, `None` when nobody is.
    who: Mutex<Option<&'static str>>,
    /// `Err` when the runtime itself fails.
    usage: Mutex<Result<AccountUsage, ()>>,
    /// An answer needs one of these.
    answers: Semaphore,
    asked: AtomicUsize,
    asked_who: AtomicUsize,
}

struct Demo {
    descriptor: Descriptor,
    cli: PathBuf,
    service: Arc<Service>,
}

#[async_trait]
impl Runtime for Demo {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    async fn probe(&self, _: Launch) -> Result<Found, OpenError> {
        Ok(Found {
            executable: self.cli.clone(),
            version: None,
        })
    }

    async fn start(&self, _: Launch) -> Result<Session, OpenError> {
        Err(OpenError::Unsupported("start".into()))
    }

    async fn account_status(&self, _: Launch) -> Result<AccountStatus, OpenError> {
        self.service.asked_who.fetch_add(1, Ordering::SeqCst);
        Ok(match *self.service.who.lock().unwrap() {
            None => AccountStatus::SignedOut { reason: None },
            Some(email) => AccountStatus::SignedIn {
                subscription: true,
                identity: Some(AccountIdentity {
                    email: Some(email.into()),
                    ..AccountIdentity::default()
                }),
            },
        })
    }

    async fn account_usage(&self, _: Launch) -> Result<AccountUsage, OpenError> {
        self.service.asked.fetch_add(1, Ordering::SeqCst);
        // What the service says is fixed when it is asked, not when the answer arrives.
        let usage = self.service.usage.lock().unwrap().clone();
        self.service.answers.acquire().await.unwrap().forget();
        usage.map_err(|()| OpenError::Failed("offline".into()))
    }
}

fn told(windows: Vec<AccountUsageWindow>) -> AccountUsage {
    AccountUsage::Available {
        plan: None,
        email: None,
        display_name: None,
        rate_limited: false,
        windows,
        credits: None,
    }
}

fn window(label: &str, scope: Option<AccountUsageScope>, used_ratio: f64) -> AccountUsageWindow {
    AccountUsageWindow {
        label: label.into(),
        used_ratio,
        resets_at: Some("2027-01-05T00:00:00Z".into()),
        id: None,
        duration_ms: Some(WEEK_MS),
        scope,
    }
}

fn week(used_ratio: f64) -> AccountUsage {
    told(vec![window(
        "Weekly",
        Some(AccountUsageScope::Account),
        used_ratio,
    )])
}

fn host(root: &Path) -> (PersonalHostBridge, Arc<Service>) {
    let cli = root.join("demo-cli.sh");
    std::fs::write(
        &cli,
        "#!/bin/sh\necho https://auth.demo.example/in\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let candidate = common::installed_agent(RUNTIME, true, false);
    let mut descriptor = candidate.runtime.descriptor().clone();
    descriptor.id = Executor::new(RUNTIME).unwrap();
    descriptor.accounts = Some(AccountConfig {
        config_dir_env: "DEMO_RT_HOME".into(),
        keychain_service_prefix: None,
        login_args: vec!["login".into()],
        login_origins: vec!["https://auth.demo.example".into()],
        usage_probe: true,
    });
    let service = Arc::new(Service {
        who: Mutex::new(Some("mira@example.com")),
        usage: Mutex::new(Ok(week(0.61))),
        answers: Semaphore::new(100),
        asked: AtomicUsize::new(0),
        asked_who: AtomicUsize::new(0),
    });
    let runtime = Demo {
        descriptor: descriptor.clone(),
        cli: cli.clone(),
        service: Arc::clone(&service),
    };
    let tenant = TenantId::new("tenant-quota").unwrap();
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_account_descriptors(vec![descriptor])
        .with_runtime_source(RuntimeSource::Candidates(vec![Candidate {
            runtime: Arc::new(runtime),
            executable: Some(cli),
        }]));
    (open_real_host(config), service)
}

fn root(tmp: &TempDir) -> PathBuf {
    tmp.path().canonicalize().unwrap()
}

async fn shown(host: &PersonalHostBridge) -> (QuotaState, bool) {
    let accounts = host.snapshot().await.unwrap().accounts;
    let account = accounts.into_iter().find(|a| a.runtime == RUNTIME).unwrap();
    (account.quota, account.verification_required)
}

async fn check(host: &PersonalHostBridge) -> Answer {
    let told = host.probe_account_quota(RUNTIME, None).await.unwrap();
    assert_eq!(shown(host).await.0.last.as_ref(), Some(&told.quota));
    told.quota.answer
}

fn figures(answer: &Answer) -> Vec<String> {
    let usage: Option<&Usage> = match answer {
        Answer::Told(usage) => Some(usage),
        Answer::Failed { before, .. } => before.as_ref(),
        _ => None,
    };
    let windows = usage.into_iter().flat_map(|usage| &usage.windows);
    windows.map(|w| w.used.unwrap().percent()).collect()
}

async fn wait_for(what: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !what() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
async fn a_window_keeps_its_scope_and_what_is_missing_stays_unknown() {
    let tmp = TempDir::new().unwrap();
    let (host, service) = host(&root(&tmp));
    let model = |name: &str| Some(AccountUsageScope::Model { name: name.into() });
    let bare = AccountUsageWindow {
        resets_at: Some("soon".into()),
        duration_ms: None,
        ..window("Weekly", Some(AccountUsageScope::Account), 0.996)
    };
    *service.usage.lock().unwrap() = Ok(told(vec![
        window("Current week (Opus)", model("Opus"), 0.88),
        window("Current week (OAuth apps)", None, 0.12),
        window("Weekly", Some(AccountUsageScope::Account), 0.999_999),
        bare,
        window("Weekly", Some(AccountUsageScope::Account), f64::NAN),
        window("Weekly", Some(AccountUsageScope::Account), 1.2),
    ]));
    let Answer::Told(usage) = check(&host).await else {
        panic!("no figures");
    };
    let seen: Vec<_> = usage
        .windows
        .iter()
        .map(|w| {
            let used = w.used.map(|used| used.percent());
            (w.scope.clone(), w.kind(), used, w.resets_at.is_some())
        })
        .collect();
    let some = |percent: &str| Some(percent.to_owned());
    assert_eq!(
        seen,
        [
            (Scope::Model("Opus".into()), Kind::Week, some("88"), true),
            (Scope::NotStated, Kind::Week, some("12"), true),
            (Scope::Account, Kind::Week, some("99.9"), true),
            // Its name alone does not make it a week.
            (Scope::Account, Kind::Other, some("99.6"), false),
            (Scope::Account, Kind::Week, None, true),
            (Scope::Account, Kind::Week, None, true),
        ]
    );
}

#[tokio::test]
async fn every_way_a_check_ends_is_told_apart() {
    let tmp = TempDir::new().unwrap();
    let (host, service) = host(&root(&tmp));
    assert_eq!(shown(&host).await, (QuotaState::default(), false));

    let reason = || "why".to_owned();
    let failed = || Answer::Failed {
        why: CheckFailure::NoAnswer,
        before: None,
    };
    for (usage, answer, needs_sign_in) in [
        (
            Ok(AccountUsage::ReauthRequired { reason: None }),
            Answer::SignInNeeded,
            true,
        ),
        (
            Ok(AccountUsage::Unsupported { reason: reason() }),
            Answer::NotOffered,
            false,
        ),
        (
            Ok(AccountUsage::Unavailable { reason: reason() }),
            failed(),
            false,
        ),
        (Err(()), failed(), false),
    ] {
        *service.usage.lock().unwrap() = usage;
        assert_eq!(check(&host).await, answer);
        assert_eq!(shown(&host).await.1, needs_sign_in);
    }
    *service.who.lock().unwrap() = None;
    *service.usage.lock().unwrap() = Ok(week(0.5));
    assert_eq!(check(&host).await, Answer::SignInNeeded);
    assert!(shown(&host).await.1);
}

#[tokio::test]
async fn an_account_is_asked_once_at_a_time_and_not_for_ever() {
    let tmp = TempDir::new().unwrap();
    let (host, service) = host(&root(&tmp));
    service.answers.forget_permits(100);

    let both = async {
        tokio::join!(
            host.probe_account_quota(RUNTIME, None),
            host.probe_account_quota(RUNTIME, Some("default"))
        )
    };
    let release = async {
        wait_for(|| service.asked.load(Ordering::SeqCst) > 0).await;
        assert!(shown(&host).await.0.checking);
        tokio::time::sleep(Duration::from_millis(100)).await;
        service.answers.add_permits(2);
    };
    let ((one, other), ()) = tokio::join!(both, release);
    assert_eq!(one.unwrap().quota, other.unwrap().quota);
    assert_eq!(service.asked.load(Ordering::SeqCst), 1);
    service.answers.forget_permits(1);

    let within = Duration::from_millis(300);
    let silent = host.probe_account_quota_within(RUNTIME, None, within);
    let silent = silent.await.unwrap().quota.answer;
    let Answer::Failed { why, .. } = &silent else {
        panic!("{silent:?}");
    };
    assert_eq!(*why, CheckFailure::TimedOut);
    // The same person is signed in, so the figures from before still tell something.
    assert_eq!(figures(&silent), ["61"]);
    assert!(!shown(&host).await.0.checking);

    service.answers.add_permits(1);
    assert!(matches!(check(&host).await, Answer::Told(_)));
}

#[tokio::test]
async fn figures_go_with_the_sign_in_they_are_about() {
    let tmp = TempDir::new().unwrap();
    let (host, service) = host(&root(&tmp));
    let host = Arc::new(host);

    // Somebody else signed in outside of Boki, and the service does not answer about them.
    assert_eq!(figures(&check(&host).await), ["61"]);
    *service.who.lock().unwrap() = Some("sam@example.com");
    *service.usage.lock().unwrap() = Err(());
    assert_eq!(figures(&check(&host).await), [""; 0]);

    // The service already answers about somebody else than the CLI names.
    *service.usage.lock().unwrap() = Ok(week(0.7));
    assert_eq!(figures(&check(&host).await), ["70"]);
    let AccountUsage::Available { windows, .. } = week(0.2) else {
        unreachable!()
    };
    *service.usage.lock().unwrap() = Ok(AccountUsage::Available {
        plan: None,
        email: Some("mira@example.com".into()),
        display_name: None,
        rate_limited: false,
        windows,
        credits: None,
    });
    assert_eq!(figures(&check(&host).await), [""; 0]);
    assert_eq!(shown(&host).await.0.last.unwrap().sign_in, SignIn::Unknown);

    // A sign-in in Boki, while a check about the one before still runs.
    *service.usage.lock().unwrap() = Ok(week(0.7));
    assert_eq!(figures(&check(&host).await), ["70"]);
    service.answers.forget_permits(100);
    let asked = service.asked.load(Ordering::SeqCst);
    let late = tokio::spawn({
        let host = Arc::clone(&host);
        async move { host.probe_account_quota(RUNTIME, None).await }
    });
    wait_for(|| service.asked.load(Ordering::SeqCst) > asked).await;
    host.start_account_login(RUNTIME, Some("default"), None)
        .await
        .unwrap();
    assert_eq!(shown(&host).await.0.last, None);
    service.answers.add_permits(1);
    assert!(matches!(
        late.await.unwrap(),
        Err(BridgeError::SignInChanged)
    ));
    let changed = QuotaState {
        dropped: true,
        ..QuotaState::default()
    };
    assert_eq!(shown(&host).await.0, changed);
}

/// Boki looks for agents by itself. It drops figures of somebody who is not signed in any more, and
/// keeps those of somebody who still is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_look_for_agents_that_sees_another_sign_in_drops_the_figures() {
    let tmp = TempDir::new().unwrap();
    let (host, service) = host(&root(&tmp));
    host.bootstrap_host().await.unwrap();
    // The look is over soon after it has asked who is signed in.
    let look = || async {
        let asked = service.asked_who.load(Ordering::SeqCst);
        host.look_for_agents().unwrap();
        wait_for(|| service.asked_who.load(Ordering::SeqCst) > asked).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    look().await;
    assert_eq!(figures(&check(&host).await), ["61"]);
    look().await;
    let kept = shown(&host).await.0.last.unwrap();
    assert!(matches!(kept.sign_in, SignIn::In { .. }));
    assert_eq!(figures(&kept.answer), ["61"]);

    *service.who.lock().unwrap() = Some("sam@example.com");
    look().await;
    assert_eq!(shown(&host).await.0.last, None);
    host.shutdown().await;
}

/// The week is used up. That five hours start anew does not end it, the next week does.
#[test]
fn a_used_up_account_stays_so_until_that_window_starts_anew() {
    const MINUTE: u64 = 60_000;
    let window = |length_ms, used, resets_at| Window {
        scope: Scope::Account,
        label: String::new(),
        length_ms: Some(length_ms),
        used: Used::of_ratio(used),
        resets_at: Some(resets_at),
    };
    let usage = Usage {
        read_at: 0,
        plan: None,
        limited: true,
        credits: None,
        windows: vec![
            window(WEEK_MS / 7 / 24 * 5, 0.3, 5 * MINUTE),
            window(WEEK_MS, 1.0, 10 * MINUTE),
        ],
    };
    assert!(usage.is_limited(6 * MINUTE));
    assert!(!usage.is_limited(11 * MINUTE));
}
