use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agent_client_protocol::schema::v1::{ContentBlock, PromptRequest, ResourceLink};
use kory_router::config::{
    Config, DelegateLifecycleHook, PlannerAuditConfig, PlannerCapacityConfig, PlannerHostConfig,
    PlannerShutdownConfig, PlannerWorkspaceConfig,
};
use kory_router::planner_workflow::{
    self, Artifact, Operation, Receipt, RunStatus, WorkSpec, WorkStatus,
};
use kory_router::session::{RouterSession, Shared};
use kory_router::state::{PersistedSession, Retention, StateStore};
use serde_json::json;
use tempfile::TempDir;

const SID: &str = "planner-session";

struct Fixture {
    _tmp: TempDir,
    repo: PathBuf,
    state_path: PathBuf,
    shared: Arc<Shared>,
}

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        // A linked worktree or clone has no repository identity of its own.
        .env("GIT_AUTHOR_NAME", "Planner Test")
        .env("GIT_AUTHOR_EMAIL", "planner-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Planner Test")
        .env("GIT_COMMITTER_EMAIL", "planner-test@example.invalid")
        .output()
        .unwrap_or_else(|error| panic!("git {:?}: {error}", args));
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn repository(tmp: &TempDir) -> PathBuf {
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(
        &repo,
        &["config", "user.email", "planner-test@example.invalid"],
    );
    git(&repo, &["config", "user.name", "Planner Test"]);
    std::fs::write(repo.join("README.md"), "initial\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "--quiet", "-m", "initial"]);

    let origin = tmp.path().join("origin.git");
    std::fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "--bare", "--quiet"]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    repo
}

fn base_config(state_path: &Path) -> Config {
    let state = serde_json::to_string(&state_path).unwrap();
    Config::from_yaml(&format!(
        "router: planner\nstate_file: {state}\nagents:\n  - name: test\n    command:\n      type: stdio\n      command: /bin/true\n    model_selection:\n      type: config-option\n    models:\n      - id: model\n        cost_rank: 1\n"
    ))
    .unwrap()
}

fn shared_for(repo: &Path, state_path: &Path, configure: impl FnOnce(&mut Config)) -> Arc<Shared> {
    let mut cfg = base_config(state_path);
    configure(&mut cfg);
    let shared = Shared::new(cfg.clone()).unwrap();
    let persisted = PersistedSession {
        agent: "test".into(),
        model: "model".into(),
        downstream_session_id: "downstream".into(),
        cwd: repo.to_path_buf(),
        kind: "primary".into(),
        ..PersistedSession::default()
    };
    shared
        .state
        .lock()
        .unwrap()
        .upsert(SID.to_string(), persisted.clone());
    shared.sessions.lock().unwrap().insert(
        SID.to_string(),
        RouterSession::rehydrated(&cfg, &persisted, Vec::new()),
    );
    shared
}

fn fixture(configure: impl FnOnce(&mut Config)) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let shared = shared_for(&repo, &state_path, configure);
    Fixture {
        _tmp: tmp,
        repo,
        state_path,
        shared,
    }
}

#[test]
fn parent_credentials_are_replaced_and_revoked_on_close() {
    let f = fixture(|_| {});
    f.shared
        .delegate_socket
        .set(f.repo.join("delegate.sock"))
        .unwrap();
    let candidate = kory_router::candidate::CandidateId::parse("test/model").unwrap();
    kory_router::delegate_mcp::delegate_server_entry(&f.shared, SID, &candidate).unwrap();
    let first = f
        .shared
        .with_session(SID, |s| s.delegate_token.clone())
        .flatten()
        .unwrap();
    kory_router::delegate_mcp::delegate_server_entry(&f.shared, SID, &candidate).unwrap();
    let second = f
        .shared
        .with_session(SID, |s| s.delegate_token.clone())
        .flatten()
        .unwrap();
    assert_ne!(first, second);
    assert!(
        !f.shared
            .delegate_tokens
            .lock()
            .unwrap()
            .contains_key(&first)
    );
    assert_eq!(f.shared.delegate_tokens.lock().unwrap().len(), 1);
    kory_router::session::close_live_delegates_for(&f.shared, SID);
    assert!(f.shared.delegate_tokens.lock().unwrap().is_empty());
}

/// Chordzy 2026-11-22: 82 agent sessions stayed resident under 1-3 live
/// workers, most in trees whose attempts had ended. The census binds each
/// delegate session to the exact adapter process it runs in, and disposal
/// closes only the session whose attempt ended: its sibling on the same
/// adapter, the parent and an unattributable session all stay.
#[test]
fn ended_sessions_are_closed_one_at_a_time_and_the_census_names_the_rest() {
    use kory_router::planner_client::{SessionState, dispose_ended_sessions, session_census};
    let f = fixture(|_| {});
    let shared = &f.shared;
    authorize(shared);
    admit(shared, work("sibling"));
    admit(shared, work("fenced"));
    planner_workflow::mutate(shared, SID, |run| {
        let attempt = |id: &str, ended| planner_workflow::Attempt {
            id: id.into(),
            router_pid: std::process::id(),
            router_started_at_ms: 0,
            delegate_id: None,
            ended,
        };
        let sibling = run.works.get_mut("sibling").unwrap();
        sibling.status = WorkStatus::Running;
        sibling.attempt = Some(attempt("attempt-sibling", false));
        // Reconcile fenced the old attempt; its session was never closed.
        let fenced = run.works.get_mut("fenced").unwrap();
        fenced.status = WorkStatus::Admitted;
        fenced.attempt = None;
        Ok(())
    })
    .unwrap();
    let adapter = kory_router::downstream::ProcessKey("shared-adapter".into());
    let me = std::process::id();
    let birth = kory_router::resource_guard::process_birth(me).unwrap();
    shared.process_identities.lock().unwrap().insert(
        adapter.0.clone(),
        kory_router::transport::ProcessIdentity { pid: me, birth },
    );
    let delegate =
        |downstream: &str, planner: Option<(&str, &str)>| kory_router::session::LiveDelegate {
            resume_args: None,
            parent_sid: SID.into(),
            process_key: adapter.clone(),
            downstream_sid: downstream.into(),
            candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
            capture: Arc::default(),
            sub_sid: format!("sub-{downstream}"),
            lifecycle: None,
            worker_id: format!("w-{downstream}"),
            planner: planner.map(|(work_id, attempt_id)| planner_workflow::WorkerIdentity {
                work_id: work_id.into(),
                attempt_id: attempt_id.into(),
            }),
            worker_token: None,
            turns: 1,
        };
    shared.live_delegates.lock().unwrap().extend([
        (
            "d-sibling".to_string(),
            delegate("s1", Some(("sibling", "attempt-sibling"))),
        ),
        (
            "d-fenced".to_string(),
            delegate("s2", Some(("fenced", "attempt-old"))),
        ),
        (
            "d-unknown".to_string(),
            delegate("s3", Some(("not-in-this-run", "a"))),
        ),
        ("d-ordinary".to_string(), delegate("s4", None)),
    ]);
    let states = || {
        session_census(shared, SID)
            .into_iter()
            .map(|entry| (entry.delegate_id, entry.state))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        states(),
        vec![
            ("d-fenced".into(), SessionState::EndedResident),
            ("d-ordinary".into(), SessionState::Live),
            ("d-sibling".into(), SessionState::Live),
            ("d-unknown".into(), SessionState::Unknown),
        ]
    );
    let census = session_census(shared, SID);
    assert!(
        census.iter().all(|entry| entry.process
            == Some(kory_router::transport::ProcessIdentity { pid: me, birth })),
        "every session names its adapter's exact process"
    );

    assert_eq!(
        dispose_ended_sessions(shared, SID),
        vec!["d-fenced".to_string()]
    );
    assert_eq!(
        states(),
        vec![
            ("d-ordinary".into(), SessionState::Live),
            ("d-sibling".into(), SessionState::Live),
            ("d-unknown".into(), SessionState::Unknown),
        ],
        "after the batch the census is exactly the live sessions plus the unattributed one"
    );
    assert!(
        shared.with_session(SID, |_| ()).is_some(),
        "the parent stays"
    );
    assert!(dispose_ended_sessions(shared, SID).is_empty());

    // A recorded PID whose start identity changed is not reported as this adapter.
    shared.process_identities.lock().unwrap().insert(
        adapter.0.clone(),
        kory_router::transport::ProcessIdentity {
            pid: me,
            birth: birth.wrapping_add(1),
        },
    );
    assert!(
        session_census(shared, SID)
            .iter()
            .all(|entry| entry.process.is_none())
    );
}

fn authorize(shared: &Arc<Shared>) {
    let mut run = planner_workflow::ensure(shared, SID).unwrap();
    run.execution_request = Some("implement the admitted plan".into());
    run.phase = kory_router::config::PlannerPhase::Implementation;
    planner_workflow::save(shared, SID, &mut run).unwrap();
}

#[tokio::test]
async fn explicit_entrypoint_scope_survives_parent_and_worker_role_mappings() {
    for mapping in ["distinct", "parent", "worker"] {
        let f = fixture(|cfg| {
            if mapping == "parent" {
                cfg.routers.planner.select_plan.skill = Some("implement".into());
            } else if mapping == "worker" {
                cfg.routers.planner.implement_work.skill = Some("implement".into());
            }
        });
        let directory = f.repo.join(".agents/skills/implement");
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("SKILL.md");
        let duty = "Parent owns staging deployment and verification within existing gates.";
        let restriction = "Production publication is excluded from this invocation.";
        let contract = format!("{duty}\n{restriction}");
        std::fs::write(&file, &contract).unwrap();
        git(&f.repo, &["add", ".agents"]);
        git(&f.repo, &["commit", "--quiet", "-m", "repository workflow"]);

        let mut request =
            input_request(Some("explicit-contract"), "/implement plans/one.md", false);
        planner_workflow::user_command(&f.shared, SID, &mut request).unwrap();
        let parent = request
            .prompt
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(parent.contains("[kory planner role: select-plan]"));
        assert!(!parent.contains("[kory planner role: implement-work]"));
        assert_eq!(parent.matches(duty).count(), 1, "parent mapping: {mapping}");
        assert_eq!(
            parent.matches(restriction).count(),
            1,
            "parent mapping: {mapping}"
        );
        let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
        let recorded: kory_router::planner_skills::ResolvedSkill =
            serde_json::from_str(&run.receipts["entrypoint:explicit-contract"]).unwrap();
        assert_eq!(
            recorded.source,
            file.canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(recorded.text, contract);

        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Admit {
                key: "admit-one".into(),
                work: work("work-one"),
            },
        )
        .await
        .unwrap();
        let (identity, _, _, worker) = planner_workflow::begin_work(&f.shared, SID, "work-one")
            .await
            .unwrap();
        assert_eq!(identity.work_id, "work-one");
        assert!(worker.contains("[kory planner role: implement-work]"));
        assert!(!worker.contains("[kory planner role: select-plan]"));
        assert!(worker.contains("work_id: work-one"));
        assert_eq!(worker.matches(duty).count(), 1, "worker mapping: {mapping}");
        assert_eq!(
            worker.matches(restriction).count(),
            1,
            "worker mapping: {mapping}"
        );
    }
}

#[tokio::test]
async fn changed_entrypoint_content_is_not_hidden_by_a_same_path_role_snapshot() {
    for mapping in ["distinct", "parent", "worker"] {
        let f = fixture(|cfg| {
            if mapping == "parent" {
                cfg.routers.planner.select_plan.skill = Some("implement".into());
            } else if mapping == "worker" {
                cfg.routers.planner.implement_work.skill = Some("implement".into());
            }
        });
        let directory = f.repo.join(".agents/skills/implement");
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("SKILL.md");
        std::fs::write(&file, "Original workflow: inspect the assigned source.").unwrap();
        let mut original = input_request(Some("z-original"), "/implement inspect", false);
        planner_workflow::user_command(&f.shared, SID, &mut original).unwrap();
        let policy = planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .policy;

        let current = "Current workflow restriction: local validation only; no publication.";
        std::fs::write(&file, current).unwrap();
        git(&f.repo, &["add", ".agents"]);
        git(
            &f.repo,
            &["commit", "--quiet", "-m", "narrow repository workflow"],
        );
        // Input identities are opaque; their lexical order is not admission order.
        let mut request = input_request(Some("a-current"), "/implement local validation", false);
        planner_workflow::user_command(&f.shared, SID, &mut request).unwrap();
        let parent = request
            .prompt
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            parent.matches(current).count(),
            1,
            "current contract on parent: {mapping}"
        );
        assert_eq!(
            planner_workflow::load(&f.shared, SID)
                .unwrap()
                .unwrap()
                .policy,
            policy,
            "an invocation does not silently replace the durable role snapshot"
        );
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Admit {
                key: "admit-narrow".into(),
                work: work("narrow"),
            },
        )
        .await
        .unwrap();
        let (_, _, _, worker) = planner_workflow::begin_work(&f.shared, SID, "narrow")
            .await
            .unwrap();
        assert_eq!(
            worker.matches(current).count(),
            1,
            "current contract on worker: {mapping}"
        );
    }
}

#[tokio::test]
async fn an_execution_without_an_entrypoint_does_not_inherit_an_older_contract() {
    let f = fixture(|_| {});
    let directory = f.repo.join(".agents/skills/implement");
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("SKILL.md");
    let obsolete = "This invocation may only inspect the piano tutorial.";
    std::fs::write(&file, obsolete).unwrap();
    let mut original = input_request(Some("z-original"), "/implement inspect", false);
    planner_workflow::user_command(&f.shared, SID, &mut original).unwrap();

    std::fs::remove_file(file).unwrap();
    let mut current = input_request(Some("a-current"), "/implement plans/one.md", false);
    planner_workflow::user_command(&f.shared, SID, &mut current).unwrap();
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Admit {
            key: "admit-one".into(),
            work: work("work-one"),
        },
    )
    .await
    .unwrap();
    let (_, _, _, worker) = planner_workflow::begin_work(&f.shared, SID, "work-one")
        .await
        .unwrap();
    assert!(worker.contains("[kory planner role: implement-work]"));
    assert!(!worker.contains(obsolete));
}

#[tokio::test]
async fn status_execution_context_is_unpaginated_and_requires_human_admission() {
    let f = fixture(|_| {});
    let mut request = PromptRequest::new(
        SID,
        vec![ContentBlock::from(
            "# Loaded Skill: implement (skill)\n\nExpanded contract\nARGUMENTS: Docs/Plans/ONE.md\n## Supporting Files\nignored",
        )],
    );
    planner_workflow::user_command(&f.shared, SID, &mut request).unwrap();
    let id = planner_workflow::load(&f.shared, SID)
        .unwrap()
        .unwrap()
        .execution_input_id
        .unwrap();
    for control in ["human", "agent", "unadmitted", "missing", "withdrawn"] {
        planner_workflow::mutate(&f.shared, SID, |run| {
            let input = run.inputs.get_mut(&id).unwrap();
            input.acknowledged = true;
            input.origin = if control == "agent" { "agent" } else { "human" }.into();
            if control == "unadmitted" {
                run.commands.remove(&id);
            } else {
                run.commands.insert(id.clone());
            }
            run.execution_input_id = Some(if control == "missing" {
                "absent".into()
            } else {
                id.clone()
            });
            if control == "withdrawn" {
                run.receipts.insert(
                    format!("input-withdrawal:{id}"),
                    serde_json::to_string(&planner_workflow::InputWithdrawal {
                        at_ms: 1,
                        reason: "operator withdrew".into(),
                    })
                    .unwrap(),
                );
            }
            Ok(())
        })
        .unwrap();
        let result = planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 1000,
                work_id: None,
            },
        )
        .await
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&result).unwrap();
        if control == "human" {
            assert_eq!(value["execution"]["input_id"], id);
            assert_eq!(value["execution"]["command"], "implement");
            assert_eq!(value["execution"]["arguments"], "Docs/Plans/ONE.md");
            assert!(value["inputs"].as_array().unwrap().is_empty());
        } else {
            assert!(value["execution"].is_null(), "invalid source: {control}");
        }
    }
}

#[tokio::test]
async fn execution_context_distinguishes_resumed_run_from_shutdown_checkpoint() {
    let f = fixture(|_| {});
    let mut start = PromptRequest::new(SID, vec![ContentBlock::from("/implement")]);
    assert!(
        planner_workflow::user_command(&f.shared, SID, &mut start)
            .unwrap()
            .is_some()
    );
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Paused;
        run.checkpoint = Some(planner_workflow::CheckpointReceipt {
            event: "shutdown".into(),
            run_revision: run.revision,
            saved_at_ms: 1234,
        });
        Ok(())
    })
    .unwrap();
    let paused = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let read = || {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
    };
    let before: serde_json::Value = serde_json::from_str(&read().await.unwrap()).unwrap();
    assert_eq!(before["execution"]["run_status"], "paused");
    let mut resume = PromptRequest::new(SID, vec![ContentBlock::from("/implement")]);
    assert!(
        planner_workflow::user_command(&f.shared, SID, &mut resume)
            .unwrap()
            .is_some()
    );
    let after: serde_json::Value = serde_json::from_str(&read().await.unwrap()).unwrap();
    assert_eq!(after["execution"]["run_status"], "running");
    assert!(after["execution"]["run_revision"].as_u64().unwrap() > paused.revision);
    assert_ne!(
        after["execution"]["input_id"],
        before["execution"]["input_id"]
    );
    assert_eq!(
        after["execution"]["last_checkpoint"],
        before["execution"]["last_checkpoint"]
    );
    assert_eq!(after["execution"]["last_checkpoint"]["event"], "shutdown");
    assert_eq!(after["execution"]["last_checkpoint"]["saved_at_ms"], 1234);
}

#[test]
fn audit_dependency_readiness_follows_the_native_dependency_gate() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    admit(&f.shared, work("base"));
    let mut dependent = work("dependent");
    dependent.dependencies = vec!["base".into()];
    admit(&f.shared, dependent);
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let ready = |run: &planner_workflow::PlannerRun, id: &str| {
        let row = kory_router::planner_guard::works_json(run)
            .into_iter()
            .find(|row| row["work_id"] == id)
            .unwrap();
        assert!(
            row.get("dispatch_ready").is_none(),
            "allocation eligibility is host-owned"
        );
        (
            row["dependencies_ready"].as_bool(),
            row["recovery_prerequisites_met"].as_bool(),
        )
    };
    assert_eq!(ready(&run, "base"), (Some(true), Some(true)));
    assert_eq!(ready(&run, "dependent"), (Some(false), Some(false)));
    run.works.get_mut("base").unwrap().status = WorkStatus::Integrated;
    assert_eq!(ready(&run, "dependent"), (Some(true), Some(true)));
    run.works
        .get_mut("dependent")
        .unwrap()
        .reconciliation
        .required = true;
    assert_eq!(
        ready(&run, "dependent"),
        (Some(true), Some(false)),
        "reconciliation is a separate prerequisite"
    );
    run.works.remove("base");
    assert_eq!(
        ready(&run, "dependent"),
        (Some(false), Some(false)),
        "a missing dependency cannot enable dispatch"
    );
}

#[test]
fn audit_worker_activity_tracks_attempts_instead_of_stale_work_status() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    admit(&f.shared, work("release-repair"));
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let active = |run: &planner_workflow::PlannerRun| {
        kory_router::planner_guard::works_json(run)[0]["attempt_active"]
            .as_bool()
            .unwrap()
    };
    assert!(!active(&run));
    let work = run.works.get_mut("release-repair").unwrap();
    work.status = WorkStatus::Interrupted;
    work.attempt = Some(planner_workflow::Attempt {
        id: "attempt".into(),
        router_pid: std::process::id(),
        router_started_at_ms: 0,
        delegate_id: None,
        ended: false,
    });
    assert!(active(&run));
    let work = run.works.get_mut("release-repair").unwrap();
    work.status = WorkStatus::Running;
    work.attempt.as_mut().unwrap().ended = true;
    assert!(
        !active(&run),
        "a stale running label hid the absence of an active repair attempt"
    );
    assert_eq!(
        kory_router::planner_guard::works_json(&run)[0]["paused"],
        false
    );
    run.works.get_mut("release-repair").unwrap().paused = true;
    assert_eq!(
        kory_router::planner_guard::works_json(&run)[0]["paused"],
        true
    );
}

#[test]
fn a_steered_input_is_acknowledged_in_the_persisted_run_so_a_restart_does_not_replay_it() {
    // 2026-11-12: every monitor steer into an operator command turn (a turn that never ends) stayed
    // unacknowledged, and the run a restarted client adopted replayed 168 of them at once.
    let f = fixture(|_| {});
    authorize(&f.shared);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner::current());
        Ok(())
    })
    .unwrap();
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    kory_router::planner_input::send(&store, SID, &f.repo, "monitor-steer", "advice").unwrap();
    kory_router::planner_input::send(&store, SID, &f.repo, "monitor-later", "later advice")
        .unwrap();
    planner_workflow::mutate(&f.shared, SID, |run| {
        planner_workflow::acknowledge_steered_input(run, "monitor-steer", SID);
        Ok(())
    })
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let steered = &run.inputs["monitor-steer"];
    assert!(steered.acknowledged && steered.delivered_to.contains(SID));
    assert!(run.wakes["input:monitor-steer"].acknowledged);
    assert!(
        run.parent_queue
            .iter()
            .all(|q| q.input_id != "monitor-steer")
    );
    // Negative control: an input that was not steered stays pending.
    assert!(!run.inputs["monitor-later"].acknowledged);
    assert!(
        run.parent_queue
            .iter()
            .any(|q| q.input_id == "monitor-later")
    );
    let resend =
        kory_router::planner_input::send(&store, SID, &f.repo, "monitor-steer", "advice").unwrap();
    assert!(!resend.queued && resend.delivered && resend.acknowledged);
}

#[test]
fn external_monitor_input_is_durable_agent_origin_and_idempotent_after_delivery() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner::current());
        run.approval_waits
            .insert("existing-operator-decision".into());
        Ok(())
    })
    .unwrap();
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    let send =
        |message| kory_router::planner_input::send(&store, SID, &f.repo, "monitor-1", message);
    let first = send("/implement this is advice, not new authorization").unwrap();
    assert!(first.queued && first.awaiting_approval && first.owner_alive);
    assert!(!first.delivered && !first.acknowledged);
    assert!(
        send("/implement this is advice, not new authorization")
            .unwrap()
            .queued
    );
    assert!(
        send("different text")
            .unwrap_err()
            .contains("different original message")
    );
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.parent_queue.len(), 1);
    assert_eq!(run.inputs["monitor-1"].origin, "agent");
    assert!(!planner_workflow::human_prompt(
        &run.parent_queue[0].request
    ));
    assert!(planner_workflow::command(&run.parent_queue[0].request).is_none());
    assert_eq!(
        run.execution_request.as_deref(),
        Some("implement the admitted plan")
    );
    assert!(run.wakes.contains_key("input:monitor-1"));
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.parent_queue.clear();
        let input = run.inputs.get_mut("monitor-1").unwrap();
        input.delivered_to.insert(SID.into());
        input.acknowledged = true;
        Ok(())
    })
    .unwrap();
    let retry = send("/implement this is advice, not new authorization").unwrap();
    assert!(!retry.queued && retry.delivered && retry.acknowledged);
    let readonly = StateStore::open_readonly(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    )
    .unwrap();
    assert!(
        kory_router::planner_input::status(&readonly, SID, "monitor-1")
            .unwrap()
            .acknowledged
    );
}

#[tokio::test]
async fn parent_turn_end_requires_acknowledgment_of_delivered_input() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let request = input_request(Some("acted-on"), "Continue the authorized repair", false);
    planner_workflow::record_steered_input(&f.shared, SID, &request).unwrap();
    // The parent acted, but forgot its input receipt. Do not wait for restart
    // to rediscover this, and do not treat the action as proof of acknowledgment.
    admit(&f.shared, work("repair"));
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.wakes.contains_key("input:acted-on"));
    assert!(!run.inputs["acted-on"].acknowledged);
    assert!(
        run.wakes["input:acted-on"]
            .reason
            .contains("acknowledge-input")
    );
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::AcknowledgeInput {
            key: "ack-acted-on".into(),
            input_id: "acted-on".into(),
            owner: None,
        },
    )
    .await
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.inputs["acted-on"].acknowledged && run.wakes["input:acted-on"].acknowledged);
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes["input:acted-on"]
            .acknowledged
    );
}

#[test]
fn steered_human_followup_resumes_paused_state_without_duplicating_input() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Paused;
        run.approval_waits.insert("old-permission".into());
        Ok(())
    })
    .unwrap();
    let mut monitor = input_request(Some("monitor"), "check current progress", false);
    monitor.meta =
        serde_json::from_value(json!({"router_acp":{"input_id":"monitor","agent_origin":true}}))
            .ok();
    planner_workflow::record_steered_input(&f.shared, SID, &monitor).unwrap();
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Paused
    );
    let human = input_request(Some("human"), "what is the worker doing?", false);
    planner_workflow::record_steered_input(&f.shared, SID, &human).unwrap();
    planner_workflow::record_steered_input(&f.shared, SID, &human).unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert!(run.approval_waits.is_empty());
    assert_eq!(
        run.inputs
            .values()
            .filter(|input| input.text == "what is the worker doing?")
            .count(),
        1
    );
}

fn input_wakes(shared: &Arc<Shared>) -> Vec<String> {
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    run.wakes
        .iter()
        .filter(|(id, wake)| id.starts_with("input:") && !wake.acknowledged)
        .map(|(id, _)| id.clone())
        .collect()
}

/// A coordinator answered each human message in full and was then woken to
/// answer it again ("was delivered but your turn ended without its
/// acknowledgment"). A turn that replied handled the inputs it was delivered.
#[test]
fn a_parent_turn_that_replies_acknowledges_its_inputs_and_is_not_woken() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let id = "f95f9796-faf3-419d-9983-fd1197c11f6f";
    let request = input_request(Some(id), "The square looping is a little weird", false);
    planner_workflow::record_steered_input(&f.shared, SID, &request).unwrap();
    planner_workflow::acknowledge_answered_inputs(&f.shared, SID, true).unwrap();
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.inputs[id].acknowledged);
    assert!(
        input_wakes(&f.shared).is_empty(),
        "an answered input was woken again"
    );
}

/// A turn with no reply, an error or a cancel did not handle its input: turn
/// end still wakes the parent for it once.
#[test]
fn a_parent_turn_without_a_reply_still_wakes_once_for_its_input() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let id = "bb27f646-cfaa-4bf0-b231-74fb35d09880";
    let request = input_request(Some(id), "what is the 53% thing?", false);
    planner_workflow::record_steered_input(&f.shared, SID, &request).unwrap();
    planner_workflow::acknowledge_answered_inputs(&f.shared, SID, false).unwrap();
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    assert_eq!(input_wakes(&f.shared), vec![format!("input:{id}")]);
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(!run.inputs[id].acknowledged);
    // The unanswered input does not ride along with a later turn's reply.
    planner_workflow::acknowledge_answered_inputs(&f.shared, SID, true).unwrap();
    assert_eq!(input_wakes(&f.shared), vec![format!("input:{id}")]);
}

/// The agent's own acknowledge-input and the automatic one record a single
/// acknowledgment: the second changes nothing.
#[tokio::test]
async fn explicit_and_automatic_acknowledgment_record_one_acknowledgment() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let id = "6a5c0d5e-c7b5-4979-beaa-d9e9e5de6833";
    let request = input_request(Some(id), "Should we change the font size", false);
    planner_workflow::record_steered_input(&f.shared, SID, &request).unwrap();
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::AcknowledgeInput {
            key: "ack-font".into(),
            input_id: id.into(),
            owner: None,
        },
    )
    .await
    .unwrap();
    let before = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    planner_workflow::acknowledge_answered_inputs(&f.shared, SID, true).unwrap();
    let after = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(after.inputs[id].acknowledged);
    assert_eq!(
        after.revision, before.revision,
        "the automatic acknowledgment wrote again"
    );
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    assert!(input_wakes(&f.shared).is_empty());
}

/// Two "Review Sub-tasks" auto prompts, each answered in its own turn, came
/// back bundled in one wake. Answered queued inputs leave both the queue and
/// the wake list, so nothing is re-delivered or merged with the next prompt.
#[test]
fn answered_queued_agent_inputs_are_not_bundled_into_a_later_wake() {
    use kory_router::planner_input;
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    let first = "9825a1c5-9f7e-4ec1-bde8-01a968984372";
    let second = "b2660b01-3d38-4f9c-b65e-bd6da6394841";
    for id in [first, second] {
        planner_input::send(&store, SID, &f.repo, id, "Review Sub-tasks").unwrap();
    }
    for id in [first, second] {
        planner_workflow::mark_input_delivered(&f.shared, SID, id, SID).unwrap();
        planner_workflow::acknowledge_answered_inputs(&f.shared, SID, true).unwrap();
        kory_router::planner_guard::parent_turn_ended(
            &f.shared,
            SID,
            chrono::Utc::now().timestamp(),
        );
    }
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.inputs[first].acknowledged && run.inputs[second].acknowledged);
    assert!(run.parent_queue.is_empty());
    assert!(input_wakes(&f.shared).is_empty());
}

/// An interrupting input says its interrupt cancelled the previous turn's tool calls, which the client words as a
/// refusal; an ordinary input does not (2026-11-10: a parent read cancelled acknowledgements as "paused").
#[test]
fn an_interrupting_input_says_cancelled_calls_were_not_refused() {
    use kory_router::planner_input;
    let interrupting = planner_input::framed(Some("monitor agent"), true, "fix it");
    assert!(
        interrupting.contains("interrupted your previous turn"),
        "{interrupting}"
    );
    assert!(
        interrupting.contains("not \n     refused") || interrupting.contains("not refused"),
        "{interrupting}"
    );
    assert!(interrupting.ends_with("\n\nfix it"));
    let ordinary = planner_input::framed(Some("monitor agent"), false, "fix it");
    assert!(!ordinary.contains("interrupted"), "{ordinary}");
}

/// A standing agent instruction that is no longer in force (a lifted repair
/// hold, a served correction) is retired by id after its acknowledgment, so
/// a host that counts unwithdrawn holds as active stops counting it. A bulk
/// drain still takes only unresolved input, and a retired input stays retired.
#[test]
fn an_acknowledged_agent_input_is_retired_only_by_id() {
    use kory_router::planner_input;
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    let hold = "repair-hold:play-alignment:2026-10-31";
    planner_input::send(&store, SID, &f.repo, hold, "hold until staging passes").unwrap();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.inputs.get_mut(hold).unwrap().acknowledged = true;
        Ok(())
    })
    .unwrap();
    assert!(
        planner_input::withdraw(&store, SID, &f.repo, None, false, "drain", false)
            .unwrap()
            .is_empty(),
        "a bulk drain took an acknowledged input"
    );
    let retired = planner_input::withdraw(
        &store,
        SID,
        &f.repo,
        Some(hold),
        false,
        "lifted on 7101",
        true,
    )
    .unwrap();
    assert_eq!(retired.len(), 1);
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(
        planner_input::withdrawal(&run, hold).unwrap().reason,
        "lifted on 7101"
    );
    assert!(run.inputs[hold].acknowledged);
    assert!(
        planner_input::withdraw(&store, SID, &f.repo, Some(hold), false, "again", true)
            .unwrap()
            .is_empty(),
        "a retired input was withdrawn twice"
    );
}

#[test]
fn queue_withdrawal_is_explicit_atomic_and_survives_adoption() {
    use kory_router::planner_input;
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    planner_input::send(&store, SID, &f.repo, "monitor-old", "old correction").unwrap();
    planner_workflow::record_steered_input(
        &f.shared,
        SID,
        &input_request(Some("human-old"), "operator instruction", true),
    )
    .unwrap();
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    let before = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let preview = planner_input::withdraw(&store, SID, &f.repo, None, false, "", false).unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].input_id, "monitor-old");
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .revision,
        before.revision
    );
    assert!(
        planner_input::withdraw(
            &store,
            SID,
            &f.repo,
            Some("human-old"),
            false,
            "obsolete",
            true
        )
        .unwrap_err()
        .contains("--include-human")
    );
    let me = planner_workflow::RunOwner::current();
    planner_workflow::mutate(&f.shared, SID, |run| {
        let wake = run.wakes.get_mut("input:monitor-old").unwrap();
        wake.claim_pid = me.pid;
        wake.claim_started_at_ms = me.started_at_ms;
        Ok(())
    })
    .unwrap();
    assert!(
        planner_input::withdraw(&store, SID, &f.repo, None, true, "obsolete", true)
            .unwrap_err()
            .contains("active delivery")
    );
    assert_eq!(planner_input::list(&store, SID).unwrap().len(), 2);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.wakes.get_mut("input:monitor-old").unwrap().claim_pid = 0;
        Ok(())
    })
    .unwrap();
    let deleted =
        planner_input::withdraw(&store, SID, &f.repo, None, false, "superseded", true).unwrap();
    assert!(
        !deleted[0].acknowledged && deleted[0].withdrawn.as_ref().unwrap().reason == "superseded"
    );
    assert!(!deleted[0].queued);
    assert_eq!(planner_input::list(&store, SID).unwrap().len(), 1);
    assert!(
        !planner_input::send(&store, SID, &f.repo, "monitor-old", "old correction")
            .unwrap()
            .queued
    );
    planner_input::withdraw(
        &store,
        SID,
        &f.repo,
        None,
        true,
        "explicitly superseded",
        true,
    )
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.inputs["human-old"].attachments.len(), 1);
    assert!(run.inputs["monitor-old"].text.contains("old correction"));
    assert!(run.parent_queue.is_empty() && run.wakes.values().all(|w| w.acknowledged));
    // Ordinary old-version-compatible state writes keep the terminal flag and
    // receipt map; adoption must neither replay nor relabel withdrawn input.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    let persisted = store.get(SID).unwrap();
    store.upsert("after-cleanup".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "after-cleanup".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "after-cleanup").unwrap();
    kory_router::planner_adopt::adopt(&store, SID, "after-cleanup").unwrap();
    let adopted = planner_workflow::load(&f.shared, "after-cleanup")
        .unwrap()
        .unwrap();
    assert!(!adopted.wakes.contains_key("input:human-old"));
    assert!(
        planner_input::status(&store, "after-cleanup", "human-old")
            .unwrap()
            .withdrawn
            .is_some()
    );
}

#[test]
fn planner_input_cli_previews_and_applies_selected_deletion() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    kory_router::planner_input::send(&store, SID, &f.repo, "monitor-cli", "obsolete").unwrap();
    let invoke = |apply: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kory-router-test-cli"));
        command
            .args(["planner-input", "--state"])
            .arg(&f.state_path)
            .args(["--session", SID, "--cwd"])
            .arg(&f.repo)
            .args(["--id", "monitor-cli", "--delete", "--reason", "superseded"]);
        if apply {
            command.arg("--apply");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert!(invoke(false)[0]["withdrawn"].is_null());
    assert!(
        kory_router::planner_input::status(&store, SID, "monitor-cli")
            .unwrap()
            .queued
    );
    assert_eq!(invoke(true)[0]["withdrawn"]["reason"], "superseded");
    assert!(
        !kory_router::planner_input::status(&store, SID, "monitor-cli")
            .unwrap()
            .queued
    );
}

#[test]
fn external_monitor_input_refuses_wrong_checkout_dead_or_stopped_run() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    assert!(
        kory_router::planner_input::send(&store, SID, f._tmp.path(), "monitor-1", "test")
            .unwrap_err()
            .contains("checkout")
    );
    for run_status in [
        RunStatus::Paused,
        RunStatus::Draining,
        RunStatus::Complete,
        RunStatus::Cancelled,
        RunStatus::Superseded,
    ] {
        planner_workflow::mutate(&f.shared, SID, |run| {
            run.owner = Some(planner_workflow::RunOwner::current());
            run.status = run_status;
            Ok(())
        })
        .unwrap();
        assert!(
            kory_router::planner_input::send(&store, SID, &f.repo, "monitor-1", "test")
                .unwrap_err()
                .contains("not running")
        );
    }
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Running;
        run.owner = None;
        Ok(())
    })
    .unwrap();
    assert!(
        kory_router::planner_input::send(&store, SID, &f.repo, "monitor-1", "test")
            .unwrap_err()
            .contains("no live owner")
    );
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.inputs.is_empty() && run.parent_queue.is_empty());
}

#[test]
fn external_monitor_input_preserves_concurrent_senders() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner::current());
        Ok(())
    })
    .unwrap();
    std::thread::scope(|scope| {
        let barrier = Arc::new(std::sync::Barrier::new(4));
        for n in 0..4 {
            let barrier = barrier.clone();
            let state_path = &f.state_path;
            let repo = &f.repo;
            scope.spawn(move || {
                let store = StateStore::load(
                    state_path,
                    Retention {
                        max_age: std::time::Duration::MAX,
                    },
                );
                barrier.wait();
                kory_router::planner_input::send(
                    &store,
                    SID,
                    repo,
                    &format!("monitor-{n}"),
                    "test",
                )
                .unwrap();
            });
        }
    });
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.parent_queue.len(), 4);
    assert_eq!(run.inputs.len(), 4);
}

fn admit(shared: &Arc<Shared>, work: WorkSpec) {
    authorize(shared);
    futures::executor::block_on(planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Admit {
            key: format!("admit-{}", work.work_id),
            work,
        },
    ))
    .unwrap();
}

fn work(work_id: &str) -> WorkSpec {
    WorkSpec {
        work_id: work_id.into(),
        plan_id: "plan-1".into(),
        scope: "change README.md and run the checks".into(),
        dependencies: Vec::new(),
        ready_dependencies: BTreeMap::new(),
        legacy_owned_paths: (),
        required_checks: Vec::new(),
        required_integration_evidence: Vec::new(),
        repository: None,
        external_id: Some("external-1".into()),
        completion_contract_version: None,
    }
}

#[test]
fn work_spec_without_repository_deserializes_for_saved_runs() {
    let work: WorkSpec = serde_json::from_value(json!({
        "work_id": "work-1",
        "plan_id": "plan-1",
        "scope": "preserve old saved work"
    }))
    .unwrap();

    assert_eq!(work.repository, None);
}

#[test]
fn completion_contract_version_is_backward_compatible_and_validated() {
    let legacy: WorkSpec = serde_json::from_value(json!({
        "work_id": "work-1",
        "plan_id": "plan-1",
        "scope": "preserve old saved work"
    }))
    .unwrap();
    assert_eq!(legacy.completion_contract_version, None);
    assert!(
        !serde_json::to_value(&legacy)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("completion_contract_version")
    );

    for version in [1, 2] {
        let work: WorkSpec = serde_json::from_value(json!({
            "work_id": "work-1",
            "plan_id": "plan-1",
            "scope": "accept supported contract",
            "completion_contract_version": version
        }))
        .unwrap();
        assert_eq!(work.completion_contract_version, Some(version));
    }

    let fixture = fixture(|_| {});
    authorize(&fixture.shared);
    let mut unsupported = work("unsupported");
    unsupported.completion_contract_version = Some(3);
    let error = futures::executor::block_on(planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Admit {
            key: "admit-unsupported-contract".into(),
            work: unsupported,
        },
    ))
    .unwrap_err();
    assert!(
        error.contains("unsupported completion contract version"),
        "{error}"
    );
}

#[test]
fn admitted_completion_contract_version_cannot_change_on_readmit_or_reconcile() {
    let fixture = fixture(|_| {});
    let mut original = work("versioned");
    original.completion_contract_version = Some(1);
    admit(&fixture.shared, original.clone());

    let mut readmit = original.clone();
    readmit.completion_contract_version = Some(2);
    let error = futures::executor::block_on(planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Admit {
            key: "readmit-new-contract".into(),
            work: readmit.clone(),
        },
    ))
    .unwrap_err();
    assert!(error.contains("different assignment"), "{error}");

    let error = futures::executor::block_on(planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "reconcile-new-contract".into(),
            work: readmit,
            source_revision: "0".repeat(40),
            evidence: vec!["parent custody".into()],
        },
    ))
    .unwrap_err();
    assert!(
        error.contains("cannot change the admitted completion contract version"),
        "{error}"
    );
    assert_eq!(
        planner_workflow::load(&fixture.shared, SID)
            .unwrap()
            .unwrap()
            .works["versioned"]
            .spec
            .completion_contract_version,
        Some(1)
    );
}

fn artifact(revision: &str) -> Artifact {
    Artifact {
        revision: revision.into(),
        changed_paths: vec!["README.md".into()],
        checks: BTreeMap::new(),
        evidence: vec!["check-log.txt".into()],
        unresolved: Vec::new(),
        integration_requirements: BTreeMap::new(),
    }
}

fn receipt(revision: &str, evidence_key: &str) -> Receipt {
    Receipt {
        revision: revision.into(),
        evidence: BTreeMap::from([(evidence_key.into(), "verified-log.txt".into())]),
    }
}

fn current_revision(path: &Path) -> String {
    git(path, &["rev-parse", "HEAD"])
}

fn input_request(input_id: Option<&str>, text: &str, attachment: bool) -> PromptRequest {
    let mut content = vec![ContentBlock::from(text.to_string())];
    if attachment {
        content.push(ContentBlock::ResourceLink(ResourceLink::new(
            "attachment.txt",
            "file:///tmp/attachment.txt",
        )));
    }
    let mut request = PromptRequest::new("downstream", content);
    if let Some(input_id) = input_id {
        request.meta = serde_json::from_value(json!({
            "router_acp": {"input_id": input_id}
        }))
        .ok();
    }
    request
}

#[test]
fn policy_snapshot_survives_policy_source_and_config_change() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    std::fs::write(repo.join("policy.md"), "policy version one\n").unwrap();
    let state_path = tmp.path().join("state.db");
    let first = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.profile = Some("policy.md".into());
    });
    let saved = planner_workflow::ensure(&first, SID).unwrap();
    assert_eq!(saved.policy.policy.text, "policy version one\n");
    drop(first);

    std::fs::write(repo.join("policy.md"), "policy version two\n").unwrap();
    std::fs::write(repo.join("new-policy.md"), "new configured policy\n").unwrap();
    let second = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.profile = Some("new-policy.md".into());
    });
    let resumed = planner_workflow::load(&second, SID).unwrap().unwrap();
    assert_eq!(resumed.policy.policy.text, "policy version one\n");
    assert_eq!(resumed.policy.identity, saved.policy.identity);
    planner_workflow::mutate(&second, SID, |run| {
        run.status = RunStatus::Paused;
        Ok(())
    })
    .unwrap();
    let mut command = input_request(
        Some("restart-policy"),
        "/implement resume admitted scope",
        false,
    );
    planner_workflow::user_command(&second, SID, &mut command).unwrap();
    let restarted = planner_workflow::load(&second, SID).unwrap().unwrap();
    assert_eq!(restarted.policy.policy.text, "new configured policy\n");
    assert_eq!(restarted.prior_policies[0].identity, saved.policy.identity);
}

#[tokio::test]
async fn worker_brief_preserves_current_custody_without_replaying_archived_specs() {
    let fixture = fixture(|_| {});
    let mut current = work("work-1");
    current.scope = "Implement the current approved scope".into();
    admit(&fixture.shared, current.clone());
    let revision = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let mut archived = current.clone();
    archived.scope = "superseded-assignment-content ".repeat(50_000);
    planner_workflow::mutate(&fixture.shared, SID, |run| {
        let reconciliation = &mut run.works.get_mut("work-1").unwrap().reconciliation;
        reconciliation.source_revision = Some(revision.clone());
        reconciliation.evidence = vec!["Preserve the reconciled product changes".into()];
        reconciliation.prior_specs.push(archived.clone());
        reconciliation
            .prior_completions
            .push(planner_workflow::CompletionRecord {
                spec: archived.clone(),
                status: WorkStatus::Integrated,
                artifact: None,
                review: None,
                finish: None,
                integration: None,
            });
        Ok(())
    })
    .unwrap();
    let (_, _, _, instructions) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    assert!(instructions.contains(&current.scope));
    assert!(instructions.contains(&revision));
    assert!(instructions.contains("Preserve the reconciled product changes"));
    assert!(!instructions.contains("superseded-assignment-content"));
    // This is the adapter's actual input-size boundary, not a runtime budget.
    assert!(instructions.chars().count() < 1_048_576);
    let saved = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(saved.works["work-1"].spec, current);
    let reconciliation = &saved.works["work-1"].reconciliation;
    assert_eq!(reconciliation.prior_specs, vec![archived.clone()]);
    assert_eq!(reconciliation.prior_completions.len(), 1);
    assert_eq!(reconciliation.prior_completions[0].spec, archived);
    assert_eq!(reconciliation.source_revision.as_ref(), Some(&revision));
}

#[tokio::test]
async fn return_to_planning_preserves_active_work_but_stops_new_dispatch() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (actor, _, child, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let mut planning = input_request(Some("planning-input"), "/plan refine scope", false);
    planner_workflow::user_command(&fixture.shared, SID, &mut planning).unwrap();
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(run.works["work-1"].child_id, child);
    assert!(!run.works["work-1"].attempt.as_ref().unwrap().ended);
    assert!(
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .unwrap_err()
            .contains("not authorized")
    );
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &actor,
        None,
        "paused for refinement".into(),
        true,
    )
    .unwrap();
    let mut implementation = input_request(
        Some("implementation-input"),
        "/implement resume scope",
        false,
    );
    planner_workflow::user_command(&fixture.shared, SID, &mut implementation).unwrap();
    let (replacement, _, same_child, _) =
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .unwrap();
    assert_eq!(same_child, child);
    assert_ne!(replacement.attempt_id, actor.attempt_id);
}

#[test]
fn implementation_resume_keeps_failed_environment_priority_and_operator_arguments() {
    use kory_router::planner_guard::{Observation, ObservationState};
    for environment in ["staging", "production"] {
        for failed in [true, false] {
            let f = fixture(|_| {});
            planner_workflow::ensure(&f.shared, SID).unwrap();
            planner_workflow::mutate(&f.shared, SID, |run| {
                run.status = RunStatus::Paused;
                run.observations.insert(
                    format!("ci:{environment}"),
                    Observation {
                        revision: "a".repeat(40),
                        reference: environment.into(),
                        state: if failed {
                            ObservationState::Failed
                        } else {
                            ObservationState::Passed
                        },
                        evidence: "required environment gate".into(),
                    },
                );
                Ok(())
            })
            .unwrap();
            let mut command =
                input_request(Some("resume"), "/implement admitted scope only", false);
            planner_workflow::user_command(&f.shared, SID, &mut command).unwrap();
            let expected = if failed {
                "integrate-plan"
            } else {
                "select-plan"
            };
            assert_eq!(
                command.meta.as_ref().unwrap()["router_acp"]["planner_role"],
                expected,
                "resume demoted {environment} recovery to general selection"
            );
            assert!(command.prompt.iter().any(|block| matches!(block,
                ContentBlock::Text(text) if text.text.contains("Arguments: admitted scope only"))));
            let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
            assert_eq!(run.status, RunStatus::Running);
            assert_eq!(run.execution_input_id.as_deref(), Some("resume"));
            // An explicit return to planning is still a change of authorization.
            let mut planning = input_request(Some("plan-again"), "/plan refine scope", false);
            planner_workflow::user_command(&f.shared, SID, &mut planning).unwrap();
            assert_eq!(
                planning.meta.as_ref().unwrap()["router_acp"]["planner_role"],
                "create-plan"
            );
        }
    }
}

#[test]
fn adopted_command_refresh_preserves_concurrent_state_and_input_authority() {
    use kory_router::planner_guard::{Observation, ObservationState};
    let f = fixture(|_| {});
    let original = input_request(Some("resume"), "/implement admitted scope only", false);
    let mut admitted = original.clone();
    planner_workflow::user_command(&f.shared, SID, &mut admitted).unwrap();
    // Adoption changes the next role after the command was already admitted.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.observations.insert(
            "ci:production".into(),
            Observation {
                revision: "a".repeat(40),
                reference: "production".into(),
                state: ObservationState::Failed,
                evidence: "deployment failed".into(),
            },
        );
        Ok(())
    })
    .unwrap();
    let mut concurrent = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let mut refreshed = original.clone();
    planner_workflow::reshape_admitted_command(&f.shared, SID, &original, &mut refreshed).unwrap();
    assert_eq!(
        refreshed.meta.as_ref().unwrap()["router_acp"]["planner_role"],
        "integrate-plan"
    );
    assert!(refreshed.prompt.iter().any(|block| matches!(block,
        ContentBlock::Text(text) if text.text.contains("Arguments: admitted scope only"))));
    // Refresh is a read, so a writer that loaded before it can still commit.
    concurrent
        .receipts
        .insert("concurrent-audit".into(), "retained".into());
    planner_workflow::save(&f.shared, SID, &mut concurrent).unwrap();
    let revision = concurrent.revision;
    let altered = input_request(Some("resume"), "/implement different scope", false);
    assert!(
        planner_workflow::reshape_admitted_command(&f.shared, SID, &altered, &mut original.clone())
            .is_err()
    );
    let unknown = input_request(Some("unknown"), "/implement admitted scope only", false);
    assert!(
        planner_workflow::reshape_admitted_command(&f.shared, SID, &unknown, &mut unknown.clone())
            .is_err()
    );
    // Ordinary replay must still be refused; refresh cannot admit a command.
    assert!(planner_workflow::user_command(&f.shared, SID, &mut original.clone()).is_err());
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .revision,
        revision
    );
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Paused;
        Ok(())
    })
    .unwrap();
    assert!(
        planner_workflow::reshape_admitted_command(
            &f.shared,
            SID,
            &original,
            &mut original.clone()
        )
        .is_err()
    );
}

/// Adoption moves every work into the adopting run and marks the old run
/// superseded, but the workspace claims stay under the old session. The adopting
/// run must take each claim over; a live run's claim on its own work is kept.
#[test]
fn a_superseded_holder_releases_its_workspace_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let store = StateStore::load(&tmp.path().join("state.db"), Retention::default());
    let adopted = tmp.path().join("adopted");
    let kept = tmp.path().join("kept");
    store
        .save_planner_run(
            "old-session",
            0,
            &json!({"status": "superseded", "works": {}}),
        )
        .unwrap();
    store
        .save_planner_run(
            "live-session",
            0,
            &json!({"status": "running", "works": {"work-2": {}}}),
        )
        .unwrap();
    store
        .claim_planner_workspace(&adopted, "old-session", "work-1", "old-lease")
        .unwrap();
    store
        .claim_planner_workspace(&kept, "live-session", "work-2", "live-lease")
        .unwrap();

    store
        .claim_planner_workspace(&adopted, "new-session", "work-1", "new-lease")
        .expect("a superseded run's claim is taken over by the adopting run");
    let error = store
        .claim_planner_workspace(&kept, "new-session", "work-2", "new-lease")
        .unwrap_err();
    assert!(error.contains("held by another"), "{error}");
}

#[test]
fn stale_cas_update_is_rejected_across_two_state_files() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state.db");
    let first = StateStore::load(&path, Retention::default());
    let second = StateStore::load(&path, Retention::default());
    let initial = json!({"status": "running"});
    assert_eq!(first.save_planner_run(SID, 0, &initial).unwrap(), 1);
    let (_, stale) = second.planner_run(SID).unwrap().unwrap();
    assert_eq!(
        first.save_planner_run(SID, 1, &json!({"status": "updated"})),
        Ok(2)
    );
    let error = second.save_planner_run(SID, 1, &stale).unwrap_err();
    assert!(error.contains("changed concurrently"), "{error}");
}

#[test]
fn planner_delete_fences_revision_and_releases_only_owned_workspace_claims() {
    let fixture = fixture(|_| {});
    let owned_workspace = fixture._tmp.path().join("owned-workspace");
    let other_workspace = fixture._tmp.path().join("other-workspace");
    let repository_artifact = fixture.repo.join("planner-artifact.txt");
    std::fs::write(&repository_artifact, "keep this repository artifact\n").unwrap();

    let state = fixture.shared.state.lock().unwrap();
    state.upsert(
        "other-session".into(),
        PersistedSession {
            agent: "test".into(),
            model: "model".into(),
            downstream_session_id: "other-downstream".into(),
            cwd: fixture.repo.clone(),
            kind: "primary".into(),
            ..PersistedSession::default()
        },
    );
    assert_eq!(
        state.save_planner_run(SID, 0, &json!({"status": "running"})),
        Ok(1)
    );
    state
        .claim_planner_workspace(&owned_workspace, SID, "work-1", "owned-lease")
        .unwrap();
    state
        .claim_planner_workspace(&other_workspace, "other-session", "work-2", "other-lease")
        .unwrap();
    assert_eq!(
        state.save_planner_run(SID, 1, &json!({"status": "complete"})),
        Ok(2)
    );

    let error = state.remove_planner_session(SID, 1).unwrap_err();
    assert!(error.contains("changed concurrently"), "{error}");
    assert_eq!(
        state.planner_run(SID).unwrap(),
        Some((2, json!({"status": "complete"})))
    );
    assert!(state.get(SID).is_some());
    assert!(
        state
            .claim_planner_workspace(&owned_workspace, "other-session", "work-3", "other-lease")
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(&repository_artifact).unwrap(),
        "keep this repository artifact\n"
    );

    state.remove_planner_session(SID, 2).unwrap();
    assert_eq!(state.planner_run(SID).unwrap(), None);
    assert!(state.get(SID).is_none());
    state
        .claim_planner_workspace(&owned_workspace, "other-session", "work-3", "new-lease")
        .unwrap();
    assert!(
        state
            .claim_planner_workspace(&other_workspace, "third-session", "work-4", "third-lease")
            .is_err()
    );
    assert!(state.get("other-session").is_some());
    assert_eq!(
        std::fs::read_to_string(&repository_artifact).unwrap(),
        "keep this repository artifact\n"
    );
}

#[test]
fn native_rehydration_keeps_planner_routing_without_claiming_old_effort() {
    let fixture = fixture(|_| {});
    fixture
        .shared
        .state
        .lock()
        .unwrap()
        .patch_session_routing(
            SID,
            &json!({
                "planner_phase": "implementation",
                "coordinator": true,
                "effort": {
                    "requested": "high",
                    "explicit": true,
                    "confirmed": true
                }
            }),
        )
        .unwrap();

    let persisted = fixture.shared.state.lock().unwrap().get(SID).unwrap();
    let restored = RouterSession::rehydrated(&fixture.shared.cfg, &persisted, Vec::new());
    assert_eq!(
        restored.planner_phase,
        Some(kory_router::config::PlannerPhase::Implementation)
    );
    assert!(restored.coordinator);
    assert_eq!(
        restored.effort_request,
        Some(kory_router::candidate::EffortLevel::High)
    );
    assert!(
        restored.resolved_effort.is_none(),
        "a fresh native adapter must confirm effort again"
    );
}

#[tokio::test]
async fn close_keeps_terminal_planner_runs_and_durable_assignment() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (_, workspace, child_id, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    fixture.shared.with_session(SID, |session| {
        session
            .delegates
            .push(kory_router::session::DelegateHandle {
                process_key: kory_router::downstream::ProcessKey("test".into()),
                downstream_sid: "running-child".into(),
            });
    });

    for terminal in [RunStatus::Complete, RunStatus::Cancelled] {
        planner_workflow::mutate(&fixture.shared, SID, |run| {
            run.status = terminal;
            Ok(())
        })
        .unwrap();
        kory_router::session::close_live_delegates_for(&fixture.shared, SID);

        let run = planner_workflow::load(&fixture.shared, SID)
            .unwrap()
            .unwrap();
        assert_eq!(run.status, terminal);
        assert_eq!(run.works["work-1"].child_id, child_id);
        assert_eq!(
            run.works["work-1"].workspace.as_ref().unwrap().path,
            workspace.path
        );
    }
    assert!(
        fixture
            .shared
            .with_session(SID, |session| session.cancelled)
            .unwrap()
    );
    assert!(
        fixture
            .shared
            .with_session(SID, |session| session.delegates.is_empty())
            .unwrap()
    );
}

#[test]
fn duplicate_admission_is_idempotent_but_conflicting_identity_fails() {
    let fixture = fixture(|_| {});
    let mut spec = work("work-1");
    admit(&fixture.shared, spec.clone());
    let first = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    let child_id = first.works["work-1"].child_id.clone();

    let replay = futures::executor::block_on(planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Admit {
            key: "admit-replay".into(),
            work: spec.clone(),
        },
    ))
    .unwrap();
    assert!(!replay.contains("replayed"));
    let same = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(same.works.len(), 1);
    assert_eq!(same.works["work-1"].child_id, child_id);

    spec.scope = "a different scope".into();
    let error = futures::executor::block_on(planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Admit {
            key: "admit-conflict".into(),
            work: spec,
        },
    ))
    .unwrap_err();
    assert!(error.contains("different assignment"), "{error}");
}

#[tokio::test]
async fn worker_cannot_review_integrate_or_retire_parent_state() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let review = Operation::Review {
        key: "worker-review".into(),
        work_id: "work-1".into(),
        revision: current_revision(&fixture.repo),
        accepted: true,
        evidence: vec!["review.txt".into()],
        corrections: None,
    };
    let error = planner_workflow::operate(&fixture.shared, SID, Some(&identity), review)
        .await
        .unwrap_err();
    assert!(error.contains("cannot coordinate"), "{error}");

    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Integrate {
            key: "worker-integrate".into(),
            work_id: "work-1".into(),
            receipt: receipt(&current_revision(&fixture.repo), "merge"),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("cannot coordinate"), "{error}");

    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Disposition {
            key: "worker-retire".into(),
            work_id: "work-1".into(),
            status: WorkStatus::Blocked,
            reason: "waiting for parent decision".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("cannot coordinate"), "{error}");
}

#[tokio::test]
async fn stale_attempt_is_fenced_and_child_workspace_stay_stable() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (old, first_workspace, first_child, _) =
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &old,
        None,
        "worker stopped".into(),
        true,
    )
    .unwrap();
    let (current, second_workspace, second_child, _) =
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .unwrap();
    assert_ne!(old.attempt_id, current.attempt_id);
    assert_eq!(first_workspace.path, second_workspace.path);
    assert_eq!(first_child, second_child);

    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&old),
        Operation::Artifact {
            key: "stale-artifact".into(),
            work_id: "work-1".into(),
            attempt_id: old.attempt_id.clone(),
            artifact: artifact(&current_revision(&second_workspace.path)),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("stale or ended"), "{error}");
}

#[tokio::test]
async fn corrections_reuse_child_and_workspace_before_new_attempt() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (identity, workspace, child, _) =
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .unwrap();
    let revision = current_revision(&workspace.path);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: artifact(&revision),
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Review {
            key: "corrections".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: false,
            evidence: vec!["review.txt".into()],
            corrections: Some("add a regression test".into()),
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "returned for corrections".into(),
        false,
    )
    .unwrap();
    let old_wake = format!("{}:{}", identity.work_id, identity.attempt_id);
    let historical_wake = format!("work-1:{}", uuid::Uuid::new_v4());
    let foreign_wake = format!("work-1:{}", uuid::Uuid::new_v4());
    let non_stop_wake = format!("work-1:{}", uuid::Uuid::new_v4());
    let unrelated = [
        "input:operator",
        "recovery:work-1",
        "work-1:not-an-attempt",
        &foreign_wake,
        &non_stop_wake,
    ];
    planner_workflow::mutate(&fixture.shared, SID, |run| {
        run.wakes.insert(
            historical_wake.clone(),
            planner_workflow::Wake {
                work_id: "work-1".into(),
                reason: "child state: Interrupted".into(),
                ..Default::default()
            },
        );
        for id in unrelated {
            run.wakes.insert(
                id.into(),
                planner_workflow::Wake {
                    work_id: if id == foreign_wake {
                        "work-2"
                    } else {
                        "work-1"
                    }
                    .into(),
                    reason: if id == non_stop_wake {
                        "independent reconciliation still owed"
                    } else {
                        "child state: Interrupted"
                    }
                    .into(),
                    ..Default::default()
                },
            );
        }
        Ok(())
    })
    .unwrap();
    let followup = planner_workflow::begin_followup(&fixture.shared, SID, &identity).unwrap();
    assert!(followup.contains(&identity.attempt_id));
    let after_followup = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(after_followup.works["work-1"].child_id, child);
    for id in [&old_wake, &historical_wake] {
        assert!(
            after_followup.wakes[id].acknowledged,
            "resuming ownership left a superseded stop notification pending: {id}"
        );
    }
    for id in unrelated {
        assert!(!after_followup.wakes[id].acknowledged);
    }
    assert_eq!(
        after_followup.works["work-1"]
            .workspace
            .as_ref()
            .unwrap()
            .path,
        workspace.path
    );

    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "stopped again".into(),
        true,
    )
    .unwrap();
    // A failed replacement must not dispose of the existing stop notification.
    let unavailable = workspace.path.with_extension("unavailable");
    std::fs::rename(&workspace.path, &unavailable).unwrap();
    assert!(
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .is_err()
    );
    assert!(
        !planner_workflow::load(&fixture.shared, SID)
            .unwrap()
            .unwrap()
            .wakes[&old_wake]
            .acknowledged
    );
    std::fs::rename(&unavailable, &workspace.path).unwrap();
    let (new_attempt, new_workspace, new_child, _) =
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .unwrap();
    assert_ne!(new_attempt.attempt_id, identity.attempt_id);
    assert_eq!(new_workspace.path, workspace.path);
    assert_eq!(new_child, child);
    let replaced = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert!(replaced.wakes[&old_wake].acknowledged);
    assert!(
        replaced.wakes.contains_key(&historical_wake),
        "retain notification history"
    );
    for id in unrelated {
        assert!(!replaced.wakes[id].acknowledged);
    }

    // A fresh unreviewed artifact still needs the parent; neither resume path may
    // consume its notification merely because the child has stopped.
    let mut corrected_artifact = artifact(&revision);
    corrected_artifact
        .evidence
        .push("corrected-check.txt".into());
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&new_attempt),
        Operation::Artifact {
            key: "corrected-artifact".into(),
            work_id: "work-1".into(),
            attempt_id: new_attempt.attempt_id.clone(),
            artifact: corrected_artifact,
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &new_attempt,
        None,
        "ready for review".into(),
        false,
    )
    .unwrap();
    assert!(
        planner_workflow::begin_work(&fixture.shared, SID, "work-1")
            .await
            .is_err()
    );
    assert!(planner_workflow::begin_followup(&fixture.shared, SID, &new_attempt).is_err());
    let pending = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert!(!pending.wakes[&format!("work-1:{}", new_attempt.attempt_id)].acknowledged);
}

#[tokio::test]
async fn acknowledged_wake_is_rearmed_for_same_attempt_followup() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "returned for corrections".into(),
        false,
    )
    .unwrap();
    let wake_id = format!("{}:{}", identity.work_id, identity.attempt_id);
    planner_workflow::mutate(&fixture.shared, SID, |run| {
        let wake = run.wakes.get_mut(&wake_id).unwrap();
        wake.acknowledged = true;
        wake.deliveries = 3;
        wake.retry_after = i64::MAX;
        wake.claim_pid = 42;
        wake.claim_started_at_ms = 7;
        Ok(())
    })
    .unwrap();

    planner_workflow::begin_followup(&fixture.shared, SID, &identity).unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "stopped again".into(),
        true,
    )
    .unwrap();

    let wake = &planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap()
        .wakes[&wake_id];
    assert!(!wake.acknowledged);
    assert_eq!(wake.deliveries, 0);
    assert_eq!(wake.retry_after, 0);
    assert_eq!(wake.claim_pid, 0);
    assert_eq!(wake.claim_started_at_ms, 0);
}

#[tokio::test]
async fn dead_and_reused_process_identity_allows_attempt_replacement() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();

    planner_workflow::mutate(&fixture.shared, SID, |run| {
        let attempt = run
            .works
            .get_mut("work-1")
            .unwrap()
            .attempt
            .as_mut()
            .unwrap();
        attempt.router_pid = std::process::id();
        attempt.router_started_at_ms = u64::MAX;
        Ok(())
    })
    .unwrap();
    let (reused, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    assert_ne!(reused.attempt_id, identity.attempt_id);

    planner_workflow::mutate(&fixture.shared, SID, |run| {
        let attempt = run
            .works
            .get_mut("work-1")
            .unwrap()
            .attempt
            .as_mut()
            .unwrap();
        attempt.router_pid = 0;
        attempt.router_started_at_ms = 1;
        Ok(())
    })
    .unwrap();
    let (dead, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    assert_ne!(dead.attempt_id, reused.attempt_id);
}

#[test]
fn planner_status_schema_advertises_offset() {
    let schema = planner_workflow::tool_definition();
    assert_eq!(
        schema["inputSchema"]["properties"]["offset"]["type"],
        "integer"
    );
}

/// The published per-action fields must be exactly the fields serde accepts:
/// serde's unknown-field error lists every field of the variant.
#[test]
fn planner_action_fields_match_the_operation_variants() {
    let schema = planner_workflow::tool_definition();
    let actions: Vec<&str> = schema["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let published: Vec<&str> = planner_workflow::ACTION_FIELDS
        .iter()
        .map(|(a, _)| *a)
        .collect();
    assert_eq!(
        published, actions,
        "every advertised action has one field signature"
    );
    for (action, fields) in planner_workflow::ACTION_FIELDS {
        let error = serde_json::from_value::<Operation>(json!({"action": action, "zz_unknown": 1}))
            .unwrap_err()
            .to_string();
        let expected = error
            .split_once("expected")
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        let mut accepted: Vec<&str> = expected.split('`').skip(1).step_by(2).collect();
        let mut signature: Vec<&str> = fields
            .split(", ")
            .map(|f| f.trim_end_matches(['?', '[', ']', '{', '}']))
            .collect();
        accepted.sort_unstable();
        signature.sort_unstable();
        assert_eq!(signature, accepted, "{action}: {error}");
        assert!(
            schema["description"]
                .as_str()
                .unwrap()
                .contains(&format!("{action}({fields})")),
            "the description publishes {action}"
        );
    }
}

#[test]
fn planner_argument_errors_name_the_actions_fields() {
    // The live parent's most frequent rejections: an extra field on
    // acknowledge-wake and a retire with array evidence.
    for (arguments, signature) in [
        (
            json!({"action": "acknowledge-wake", "key": "k", "wake_id": "w", "detail": "seen"}),
            "`acknowledge-wake` takes exactly: key, wake_id",
        ),
        (
            json!({"action": "retire", "key": "k", "work_id": "w", "reason": "r", "evidence": ["x"]}),
            "`retire` takes exactly: key, work_id, reason, evidence{}",
        ),
    ] {
        let error = serde_json::from_value::<Operation>(arguments.clone()).unwrap_err();
        let text = planner_workflow::argument_error(&arguments, &error);
        assert!(
            text.starts_with("invalid planner_workflow arguments: "),
            "{text}"
        );
        assert!(text.contains(signature), "{text}");
    }
    let arguments = json!({"action": "promote"});
    let error = serde_json::from_value::<Operation>(arguments.clone()).unwrap_err();
    let text = planner_workflow::argument_error(&arguments, &error);
    assert!(
        text.contains("review(key, work_id, revision, accepted, evidence[], corrections?)"),
        "{text}"
    );
}

#[tokio::test]
async fn required_checks_and_missing_evidence_block_acceptance_and_integration() {
    let fixture = fixture(|_| {});
    let mut spec = work("work-1");
    spec.required_checks = vec!["tests".into()];
    spec.required_integration_evidence = vec!["merge".into()];
    admit(&fixture.shared, spec);
    let (identity, workspace, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let revision = current_revision(&workspace.path);

    let mut missing_check = artifact(&revision);
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "missing-check".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: missing_check.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("required check"), "{error}");

    missing_check.checks.insert("tests".into(), "pass".into());
    missing_check.evidence.clear();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "missing-artifact-evidence".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: missing_check.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("usable evidence"), "{error}");

    missing_check.evidence = vec!["check-log.txt".into()];
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "valid-artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: missing_check,
        },
    )
    .await
    .unwrap();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Review {
            key: "unknown-review-evidence".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: true,
            evidence: vec!["unknown".into()],
            corrections: None,
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("independent evidence"), "{error}");
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Review {
            key: "accepted-review".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: true,
            evidence: vec!["review.txt".into()],
            corrections: None,
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Finished {
            key: "finished".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            receipt: receipt(&revision, "handoff"),
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "finished".into(),
        false,
    )
    .unwrap();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Integrate {
            key: "missing-integration-evidence".into(),
            work_id: "work-1".into(),
            receipt: receipt(&revision, "other"),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("required integration evidence"), "{error}");
}

#[tokio::test]
async fn changing_head_after_artifact_blocks_acceptance_but_allows_corrections() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (identity, workspace, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let revision = current_revision(&workspace.path);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: artifact(&revision),
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "submitted for review".into(),
        false,
    )
    .unwrap();
    let status = |works_only| {
        planner_workflow::operate(
            &fixture.shared,
            SID,
            None,
            Operation::Status {
                works_only,
                offset: 0,
                work_id: Some("work-1".into()),
            },
        )
    };
    for compact in [false, true] {
        let page: serde_json::Value =
            serde_json::from_str(&status(compact).await.unwrap()).unwrap();
        let row = &page["works"][0];
        assert_eq!(row["revision"], revision);
        let blocker = row["dispatch_blocker"].as_str().unwrap();
        assert!(blocker.contains("planner_workflow review"));
        assert!(blocker.contains("delegate_task"));
    }
    let refusal = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(refusal.contains("planner_workflow review"), "{refusal}");
    std::fs::write(workspace.path.join("README.md"), "changed after artifact\n").unwrap();
    git(&workspace.path, &["add", "README.md"]);
    git(
        &workspace.path,
        &["commit", "--quiet", "-m", "changed-head"],
    );
    let changed_revision = current_revision(&workspace.path);
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Review {
            key: "review-after-head-change".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: true,
            evidence: vec!["review.txt".into()],
            corrections: None,
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("HEAD changed"), "{error}");
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Review {
            key: "correct-after-head-change".into(),
            work_id: "work-1".into(),
            revision,
            accepted: false,
            evidence: vec!["workspace-head-comparison.txt".into()],
            corrections: Some("Submit an artifact and proof for the current workspace".into()),
        },
    )
    .await
    .unwrap();
    let page: serde_json::Value = serde_json::from_str(&status(true).await.unwrap()).unwrap();
    assert_eq!(page["works"][0]["status"], "corrections");
    assert!(page["works"][0].get("dispatch_blocker").is_none());
    let (replacement, resumed, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    assert_ne!(replacement.attempt_id, identity.attempt_id);
    assert_eq!(resumed.path, workspace.path);
    assert_eq!(current_revision(&resumed.path), changed_revision);
}

#[tokio::test]
async fn completion_requires_acknowledged_inputs_wakes_and_no_active_work() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let mut request = PromptRequest::new(
        "downstream",
        vec![ContentBlock::from("/implement".to_string())],
    );
    request.meta = serde_json::from_value(json!({"router_acp": {"input_id": "input-1"}})).ok();
    planner_workflow::user_command(&fixture.shared, SID, &mut request).unwrap();
    let mut duplicate_request = PromptRequest::new(
        "downstream",
        vec![ContentBlock::from("/implement".to_string())],
    );
    duplicate_request.meta =
        serde_json::from_value(json!({"router_acp": {"input_id": "input-1"}})).ok();
    let duplicate =
        planner_workflow::user_command(&fixture.shared, SID, &mut duplicate_request).unwrap_err();
    assert!(duplicate.contains("already admitted"), "{duplicate}");

    let (identity, workspace, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let (blocks, receipts) =
        planner_workflow::input_blocks(&fixture.shared, SID, &identity, &["input-1".into()])
            .unwrap();
    assert!(!blocks.is_empty());
    for id in receipts {
        planner_workflow::mark_input_delivered(&fixture.shared, SID, &id, &identity.work_id)
            .unwrap();
    }
    let revision = current_revision(&workspace.path);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: artifact(&revision),
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Review {
            key: "review".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: true,
            evidence: vec!["review.txt".into()],
            corrections: None,
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&identity),
        Operation::Finished {
            key: "finished".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            receipt: receipt(&revision, "handoff"),
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(&fixture.shared, SID, &identity, None, "done".into(), false)
        .unwrap();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Integrate {
            key: "integrate".into(),
            work_id: "work-1".into(),
            receipt: receipt(&revision, "merge"),
        },
    )
    .await
    .unwrap();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Complete {
            key: "complete-before-acks".into(),
            queue_evidence: "queue verified".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("input and wakes"), "{error}");

    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::AcknowledgeInput {
            key: "ack-input".into(),
            input_id: "input-1".into(),
            owner: Some("work-1".into()),
        },
    )
    .await
    .unwrap();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::AcknowledgeInput {
            key: "wrong-owner".into(),
            input_id: "input-1".into(),
            owner: None,
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("original work owner"), "{error}");

    let wake_id = format!("{}:{}", identity.work_id, identity.attempt_id);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::AcknowledgeWake {
            key: "ack-wake".into(),
            wake_id,
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Complete {
            key: "complete".into(),
            queue_evidence: "queue verified".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        planner_workflow::load(&fixture.shared, SID)
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Complete
    );
}

/// Integration is the work's terminal state: the router queues exactly one
/// `work_finished` naming the work, its child id and workspace, so a host can
/// retire the tree. A refusing host keeps it queued and never fails the
/// `integrate` operation; a later save does not repeat it.
#[tokio::test]
async fn integration_queues_one_work_finished_event_for_the_host() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let accepting = tmp.path().join("accepting");
    let events = tmp.path().join("events.jsonl");
    let script = format!(
        "[ -e '{}' ] || exit 1; cat >> '{}'",
        accepting.display(),
        events.display()
    );
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.delegation.lifecycle_hook = Some(DelegateLifecycleHook {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.clone()],
            timeout_ms: 5_000,
            max_continuations: 3,
        });
    });
    admit(&shared, work("work-1"));
    let (identity, workspace, _, _) = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    let revision = current_revision(&workspace.path);
    planner_workflow::operate(
        &shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: artifact(&revision),
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &shared,
        SID,
        None,
        Operation::Review {
            key: "review".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: true,
            evidence: vec!["review.txt".into()],
            corrections: None,
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        &shared,
        SID,
        Some(&identity),
        Operation::Finished {
            key: "finished".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            receipt: receipt(&revision, "handoff"),
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(&shared, SID, &identity, None, "done".into(), false).unwrap();
    let finished_events = |shared: &Arc<Shared>| {
        shared
            .state
            .lock()
            .unwrap()
            .outbox_pending(100)
            .into_iter()
            .filter_map(|(_, payload)| serde_json::from_str::<serde_json::Value>(&payload).ok())
            .filter(|event| event["event"] == "work_finished")
            .collect::<Vec<_>>()
    };
    assert!(
        finished_events(&shared).is_empty(),
        "a finished but unintegrated work still needs its workspace"
    );

    planner_workflow::operate(
        &shared,
        SID,
        None,
        Operation::Integrate {
            key: "integrate".into(),
            work_id: "work-1".into(),
            receipt: receipt(&revision, "merge"),
        },
    )
    .await
    .expect("a refusing host never fails integration");
    let queued = finished_events(&shared);
    assert_eq!(queued.len(), 1, "{queued:?}");
    let event = &queued[0];
    let run = planner_workflow::load(&shared, SID).unwrap().unwrap();
    let integrated = &run.works["work-1"];
    assert_eq!(integrated.status, WorkStatus::Integrated);
    assert_eq!(event["work_id"], "work-1");
    assert_eq!(event["plan_id"], "plan-1");
    assert_eq!(event["external_id"], "external-1");
    assert_eq!(event["status"], "integrated");
    assert_eq!(event["parent_router_session_id"], SID);
    assert_eq!(event["worker_id"], integrated.child_id.as_str());
    assert_eq!(event["child_id"], integrated.child_id.as_str());
    assert_eq!(event["cwd"], workspace.path.display().to_string());
    assert_eq!(event["attempt_id"], identity.attempt_id.as_str());
    assert_eq!(event["attempt_ended"], true);
    assert_eq!(event["revision"], revision.as_str());
    assert_eq!(event["router_pid"], std::process::id());

    // A later save of the integrated work queues nothing more.
    let mut run = run;
    planner_workflow::save(&shared, SID, &mut run).unwrap();
    assert_eq!(finished_events(&shared).len(), 1);

    // Let the immediate delivery `integrate` spawned finish being refused.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    std::fs::write(&accepting, "").unwrap();
    let hook = shared.cfg.delegation.lifecycle_hook.clone().unwrap();
    kory_router::delegate_hook::flush(&shared, &hook).await;
    assert!(finished_events(&shared).is_empty());
    let delivered = std::fs::read_to_string(&events).unwrap();
    let finished = delivered
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["event"] == "work_finished")
        .collect::<Vec<_>>();
    assert_eq!(finished.len(), 1, "{delivered}");
    assert_eq!(finished[0]["work_id"], "work-1");
}

#[tokio::test]
async fn paused_run_blocks_dependent_actions() {
    let fixture = fixture(|_| {});
    authorize(&fixture.shared);
    let mut run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    run.status = RunStatus::Paused;
    planner_workflow::save(&fixture.shared, SID, &mut run).unwrap();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Admit {
            key: "paused-admit".into(),
            work: work("work-1"),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("suspended"), "{error}");
}

#[tokio::test]
async fn allocator_rejects_parent_workspace_and_claim_lease_is_unique() {
    let fixture = fixture(|cfg| {
        let parent = cfg.state_file.clone();
        let _ = parent;
    });
    let parent = fixture.repo.to_string_lossy().replace('"', "\\\"");
    let mut cfg = base_config(&fixture.state_path);
    cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
        command: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            format!("cat >/dev/null; printf '%s' '{{\"path\":\"{parent}\",\"lease\":\"shared\"}}'"),
        ],
        timeout_ms: 5_000,
    });
    let shared = Shared::new(cfg.clone()).unwrap();
    let persisted = PersistedSession {
        agent: "test".into(),
        model: "model".into(),
        downstream_session_id: "downstream".into(),
        cwd: fixture.repo.clone(),
        kind: "primary".into(),
        ..PersistedSession::default()
    };
    shared
        .state
        .lock()
        .unwrap()
        .upsert(SID.to_string(), persisted.clone());
    shared.sessions.lock().unwrap().insert(
        SID.to_string(),
        RouterSession::rehydrated(&cfg, &persisted, Vec::new()),
    );
    admit(&shared, work("work-1"));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(error.contains("isolated workspace"), "{error}");

    let path = fixture._tmp.path().join("claimed");
    let first = StateStore::load(&fixture._tmp.path().join("leases.db"), Retention::default());
    let second = StateStore::load(&fixture._tmp.path().join("leases.db"), Retention::default());
    first
        .claim_planner_workspace(&path, SID, "work-1", "lease-1")
        .unwrap();
    let error = second
        .claim_planner_workspace(&path, "other-session", "work-2", "lease-2")
        .unwrap_err();
    assert!(error.contains("held by another"), "{error}");
}

/// Chordzy 2026-11-21: session-insert-deadlock and log-file-submit-duplicate
/// held v1 allocator leases under v2 specs. The allocator refused the spec and
/// reconcile refused the lease's version, so neither could ever dispatch. The
/// allocator's refusal now records the lease's version for that same lease, and
/// reconcile accepts that version (or a version-less restatement) only then.
#[tokio::test]
async fn reconcile_restates_a_work_under_its_existing_lease_contract_and_dispatches() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let workspace = tmp.path().join("worker");
    assert!(
        std::process::Command::new("git")
            .args(["clone", "--quiet"])
            .arg(&repo)
            .arg(&workspace)
            .status()
            .unwrap()
            .success()
    );
    let head = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&workspace)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let receipt = tmp.path().join("workspace.json");
    let write_receipt = |version: Option<u32>| {
        std::fs::write(
            &receipt,
            serde_json::to_vec(&json!({
                "path": workspace, "lease": "stable", "completion_contract_version": version
            }))
            .unwrap(),
        )
        .unwrap();
    };
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(),
                "case \"$(cat)\" in *adopt-native*) echo '{\"adopted\":null}';; *) cat \"$1\";; esac".into(),
                "allocator".into(), receipt.display().to_string()],
            timeout_ms: 5_000,
        });
    });
    admit(&shared, work("work-1"));
    let interrupt = || {
        let mut run = planner_workflow::load(&shared, SID).unwrap().unwrap();
        let work = run.works.get_mut("work-1").unwrap();
        work.attempt.as_mut().unwrap().ended = true;
        work.status = WorkStatus::Interrupted;
        planner_workflow::save(&shared, SID, &mut run).unwrap();
    };
    let reconcile = |key: &str, version: Option<u32>| {
        let mut spec = work("work-1");
        spec.completion_contract_version = version;
        planner_workflow::operate(
            &shared,
            SID,
            None,
            Operation::Reconcile {
                key: key.into(),
                work: spec,
                source_revision: head.clone(),
                evidence: vec!["parent custody".into()],
            },
        )
    };
    let version = || {
        planner_workflow::load(&shared, SID).unwrap().unwrap().works["work-1"]
            .spec
            .completion_contract_version
    };
    // The work becomes v2 on a v2 lease, as the live works did.
    write_receipt(None);
    planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    interrupt();
    write_receipt(Some(2));
    planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    interrupt();
    assert_eq!(version(), Some(2));

    // Negative control: without a lease that holds it, v1 is still refused.
    let error = reconcile("before-refusal", Some(1)).await.unwrap_err();
    assert!(
        error.contains("cannot change the admitted completion contract version"),
        "{error}"
    );

    // The same lease now holds v1: the allocator refuses and records it.
    write_receipt(Some(1));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(
        error.contains("cannot change an explicit completion contract"),
        "{error}"
    );
    let run = planner_workflow::load(&shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works["work-1"].reconciliation.lease_contract_version,
        Some(1)
    );
    assert!(
        run.works["work-1"]
            .reason
            .as_deref()
            .unwrap()
            .contains("reconcile it under that version")
    );

    // A version-less reconcile restates the admitted v2 instead of being refused.
    reconcile("restate", None).await.unwrap();
    assert_eq!(version(), Some(2));

    // Reconciling under the lease's version is accepted and the work dispatches.
    reconcile("lease-version", Some(1)).await.unwrap();
    assert_eq!(version(), Some(1));
    let run = planner_workflow::load(&shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works["work-1"]
            .reconciliation
            .prior_specs
            .last()
            .unwrap()
            .completion_contract_version,
        Some(2)
    );
    let (_, dispatched, _, _) = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    assert_eq!(dispatched.lease, "stable");
    let run = planner_workflow::load(&shared, SID).unwrap().unwrap();
    assert_eq!(run.works["work-1"].status, WorkStatus::Running);
    assert_eq!(
        run.works["work-1"].reconciliation.lease_contract_version,
        None
    );
}

#[tokio::test]
async fn resumed_workspace_refreshes_tool_environment_without_moving_source() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let workspace = tmp.path().join("worker");
    assert!(
        std::process::Command::new("git")
            .args(["clone", "--quiet"])
            .arg(&repo)
            .arg(&workspace)
            .status()
            .unwrap()
            .success()
    );
    let receipt = tmp.path().join("workspace.json");
    let write_receipt = |lease: &str, cache: &str, version: Option<u32>| {
        std::fs::write(
            &receipt,
            serde_json::to_vec(&json!({
                "path": workspace, "lease": lease,
                "environment": {"CHORDZY_HOOK_CACHE": cache},
                "completion_contract_version": version
            }))
            .unwrap(),
        )
        .unwrap();
    };
    write_receipt("stable", "/old/cache", None);
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(),
                "case \"$(cat)\" in *adopt-native*) echo '{\"adopted\":null}';; *) cat \"$1\";; esac".into(),
                "allocator".into(), receipt.display().to_string()],
            timeout_ms: 5_000,
        });
    });
    admit(&shared, work("work-1"));
    write_receipt("stable", "/old/cache", Some(2));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(error.contains("without the same existing lease"), "{error}");
    write_receipt("stable", "/old/cache", None);
    let first = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    let interrupt = || {
        let mut run = planner_workflow::load(&shared, SID).unwrap().unwrap();
        let work = run.works.get_mut("work-1").unwrap();
        work.attempt.as_mut().unwrap().ended = true;
        work.status = WorkStatus::Interrupted;
        planner_workflow::save(&shared, SID, &mut run).unwrap();
    };
    interrupt();
    write_receipt("stable", "/physical/current/cache", Some(2));
    let second = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    assert_eq!(first.1.path, second.1.path);
    assert_eq!(
        second.1.environment["CHORDZY_HOOK_CACHE"],
        "/physical/current/cache"
    );
    assert_eq!(first.1.lease, second.1.lease);
    let recovered = planner_workflow::load(&shared, SID).unwrap().unwrap();
    assert_eq!(
        recovered.works["work-1"].spec.completion_contract_version,
        Some(2)
    );
    assert_eq!(
        recovered.works["work-1"]
            .reconciliation
            .prior_specs
            .last()
            .unwrap()
            .completion_contract_version,
        None
    );
    interrupt();
    write_receipt("stable", "/physical/current/cache", Some(1));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(
        error.contains("cannot change an explicit completion contract"),
        "{error}"
    );
    assert_eq!(
        planner_workflow::load(&shared, SID).unwrap().unwrap().works["work-1"]
            .spec
            .completion_contract_version,
        Some(2)
    );
    let mut explicit_legacy = planner_workflow::load(&shared, SID).unwrap().unwrap();
    explicit_legacy
        .works
        .get_mut("work-1")
        .unwrap()
        .spec
        .completion_contract_version = Some(1);
    planner_workflow::save(&shared, SID, &mut explicit_legacy).unwrap();
    write_receipt("stable", "/physical/current/cache", Some(2));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(
        error.contains("cannot change an explicit completion contract"),
        "{error}"
    );
    assert_eq!(
        planner_workflow::load(&shared, SID).unwrap().unwrap().works["work-1"]
            .spec
            .completion_contract_version,
        Some(1)
    );
    write_receipt("stable", "/physical/current/cache", Some(3));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(
        error.contains("unsupported completion contract version"),
        "{error}"
    );
    write_receipt("different-lease", "/physical/current/cache", Some(2));
    let error = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(
        error.contains("changed the existing source path or lease"),
        "{error}"
    );
    let saved = planner_workflow::load(&shared, SID).unwrap().unwrap();
    assert_eq!(
        saved.works["work-1"].workspace.as_ref().unwrap().lease,
        "stable"
    );
}

#[tokio::test]
async fn allocator_receives_repository_and_resume_keeps_the_allocated_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let workspace = tmp.path().join("worker");
    let request = tmp.path().join("allocation.json");
    assert!(
        std::process::Command::new("git")
            .args(["clone", "--quiet"])
            .arg(&repo)
            .arg(&workspace)
            .status()
            .unwrap()
            .success()
    );
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "input=$(cat); case \"$input\" in *adopt-native*) echo '{\"adopted\":null}';; *) printf '%s' \"$input\" >\"$1\"; printf '{\"path\":\"%s\",\"lease\":\"stable\"}' \"$2\";; esac".into(),
                "allocator".into(),
                request.display().to_string(),
                workspace.display().to_string(),
            ],
            timeout_ms: 5_000,
        });
    });
    let mut allocated_work = work("work-1");
    allocated_work.repository = Some("router-acp".into());
    admit(&shared, allocated_work);

    let first = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    let allocation: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&request).unwrap()).unwrap();
    assert_eq!(allocation["event"], "planner_allocate");
    assert_eq!(allocation["work"]["repository"], "router-acp");

    let mut run = planner_workflow::load(&shared, SID).unwrap().unwrap();
    let work = run.works.get_mut("work-1").unwrap();
    work.attempt.as_mut().unwrap().ended = true;
    work.status = WorkStatus::Interrupted;
    planner_workflow::save(&shared, SID, &mut run).unwrap();

    let resumed = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    assert_eq!(resumed.1.path, first.1.path);
    assert_eq!(resumed.1.lease, first.1.lease);
}

#[tokio::test]
async fn allocation_failure_ends_interruption_and_can_retry_in_same_router() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let marker = tmp.path().join("allocator-failed-once");
    let workspace = tmp.path().join("retry-workspace");
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "case \"$(cat)\" in *adopt-native*) echo '{\"adopted\":null}'; exit 0;; esac; if [ -e \"$1\" ]; then git clone --quiet \"$2\" \"$3\"; printf '{\"path\":\"%s\",\"lease\":\"retry\"}' \"$3\"; else touch \"$1\"; exit 1; fi".into(),
                "allocator".into(),
                marker.display().to_string(),
                repo.display().to_string(),
                workspace.display().to_string(),
            ],
            timeout_ms: 5_000,
        });
    });
    admit(&shared, work("work-1"));

    let first = planner_workflow::begin_work(&shared, SID, "work-1").await;
    assert!(first.is_err(), "the first allocator call must fail");
    let interrupted = planner_workflow::load(&shared, SID).unwrap().unwrap();
    let failed_work = &interrupted.works["work-1"];
    assert_eq!(failed_work.status, WorkStatus::Interrupted);
    assert!(
        failed_work
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.ended)
    );

    let retry = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    assert_eq!(retry.1.path, std::fs::canonicalize(workspace).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_input_and_attempt_stop_retain_both_receipts() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let input_shared = (0..8)
        .map(|_| shared_for(&fixture.repo, &fixture.state_path, |_| {}))
        .collect::<Vec<_>>();
    let stop_shared = shared_for(&fixture.repo, &fixture.state_path, |_| {});

    std::thread::scope(|scope| {
        let barrier = Arc::new(std::sync::Barrier::new(input_shared.len() + 1));
        let input_threads = input_shared
            .into_iter()
            .enumerate()
            .map(|(index, input_shared)| {
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    let input = input_request(
                        Some(&format!("racing-input-{index}")),
                        "a prompt racing a worker stop",
                        false,
                    );
                    planner_workflow::observe_input(&input_shared, SID, &input)
                })
            })
            .collect::<Vec<_>>();
        let stop_barrier = barrier.clone();
        let stop_identity = identity.clone();
        let stop_thread = scope.spawn(move || {
            stop_barrier.wait();
            planner_workflow::attempt_ended(
                &stop_shared,
                SID,
                &stop_identity,
                None,
                "worker stopped while input was arriving".into(),
                true,
            )
        });
        for input_thread in input_threads {
            input_thread.join().unwrap().unwrap();
        }
        stop_thread.join().unwrap().unwrap();
    });

    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    for index in 0..8 {
        assert!(run.inputs.contains_key(&format!("racing-input-{index}")));
    }
    assert!(
        run.wakes
            .contains_key(&format!("{}:{}", identity.work_id, identity.attempt_id))
    );
}

#[tokio::test]
async fn input_owner_acknowledgment_requires_delivery_receipt() {
    let fixture = fixture(|_| {});
    admit(&fixture.shared, work("work-1"));
    let request = input_request(Some("attachment-input"), "deliver this attachment", true);
    planner_workflow::observe_input(&fixture.shared, SID, &request).unwrap();

    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::AcknowledgeInput {
            key: "ack-undelivered".into(),
            input_id: "attachment-input".into(),
            owner: Some("work-1".into()),
        },
    )
    .await
    .unwrap_err();
    assert!(error.to_ascii_lowercase().contains("deliver"), "{error}");
    assert!(
        !planner_workflow::load(&fixture.shared, SID)
            .unwrap()
            .unwrap()
            .inputs["attachment-input"]
            .acknowledged
    );
}

#[tokio::test]
async fn unacknowledged_wake_redelivers_after_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repository(&tmp);
    let state_path = tmp.path().join("state.db");
    let accepting = tmp.path().join("accepting");
    let events = tmp.path().join("events.jsonl");
    let script = format!(
        "[ -e '{}' ] || exit 1; cat >> '{}'",
        accepting.display(),
        events.display()
    );
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.delegation.lifecycle_hook = Some(DelegateLifecycleHook {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.clone()],
            timeout_ms: 5_000,
            max_continuations: 3,
        });
    });
    admit(&shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::attempt_ended(&shared, SID, &identity, None, "worker stopped".into(), true)
        .unwrap();

    for _ in 0..100 {
        if !shared.state.lock().unwrap().outbox_pending(10).is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(!shared.state.lock().unwrap().outbox_pending(10).is_empty());
    assert!(
        !planner_workflow::load(&shared, SID).unwrap().unwrap().wakes
            [&format!("{}:{}", identity.work_id, identity.attempt_id)]
            .acknowledged
    );

    let resumed = shared_for(&repo, &state_path, |cfg| {
        cfg.delegation.lifecycle_hook = Some(DelegateLifecycleHook {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.clone()],
            timeout_ms: 5_000,
            max_continuations: 3,
        });
    });
    std::fs::write(&accepting, "").unwrap();
    let hook = resumed.cfg.delegation.lifecycle_hook.clone().unwrap();
    kory_router::delegate_hook::flush(&resumed, &hook).await;

    assert!(resumed.state.lock().unwrap().outbox_pending(10).is_empty());
    let delivered = std::fs::read_to_string(events).unwrap();
    assert!(delivered.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|event| {
                event
                    .get("event")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            })
            .as_deref()
            == Some("planner_wake")
    }));
}

/// Kory Code's accepted-plan handoff is a human `[router: phase=…]`
/// directive, not a slash command. On a finished planning run it must reopen
/// the run in implementation, as `/implement` does, so its work can be admitted.
#[tokio::test]
async fn human_phase_directive_reopens_a_complete_run_for_implementation() {
    let fixture = fixture(|_| {});
    authorize(&fixture.shared);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Complete {
            key: "complete-planning".into(),
            queue_evidence: "queue verified".into(),
        },
    )
    .await
    .unwrap();
    let mut run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    run.phase = kory_router::config::PlannerPhase::Planning;
    run.execution_request = None;
    planner_workflow::save(&fixture.shared, SID, &mut run).unwrap();

    let handoff = "[router: phase=implementation]\n[planner-handoff] The user accepted the plan.";
    let mut agent = input_request(Some("agent-handoff"), handoff, false);
    agent.meta = serde_json::from_value(json!({
        "router_acp": {"input_id": "agent-handoff", "agent_origin": true}
    }))
    .ok();
    let error = planner_workflow::observe_input(&fixture.shared, SID, &agent).unwrap_err();
    assert!(
        error.contains("complete"),
        "an agent cannot reopen the run: {error}"
    );
    assert_eq!(
        fixture
            .shared
            .with_session(SID, |s| s.planner_explicit_phase)
            .flatten(),
        None,
        "an agent's directive does not choose the routing pool"
    );

    planner_workflow::observe_input(
        &fixture.shared,
        SID,
        &input_request(Some("human-handoff"), handoff, false),
    )
    .unwrap();
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);
    assert_eq!(run.execution_input_id.as_deref(), Some("human-handoff"));
    assert_eq!(
        fixture
            .shared
            .with_session(SID, |s| s.planner_explicit_phase)
            .flatten(),
        Some(kory_router::config::PlannerPhase::Implementation),
        "a human phase directive routes from that phase's pool, as the command does"
    );
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Admit {
            key: "admit-after-handoff".into(),
            work: work("work-1"),
        },
    )
    .await
    .unwrap();
}

/// A child that completed its own run must still take its coordinator's
/// correction. The client-attested implementation directive reopens it, as
/// a person's does; plain agent input and an attested planning directive
/// stay refused, and the child never becomes a parent.
#[tokio::test]
async fn delegated_implementation_directive_reopens_a_complete_child_run() {
    let fixture = fixture(|_| {});
    authorize(&fixture.shared);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Complete {
            key: "child-closed-own-run".into(),
            queue_evidence: "queue verified".into(),
        },
    )
    .await
    .unwrap();
    let agent = |id: &str, text: &str, router: serde_json::Value| {
        let mut req = input_request(Some(id), text, false);
        req.meta = serde_json::from_value(json!({ "router_acp": router })).ok();
        req
    };
    let attested = |id: &str| json!({"input_id": id, "agent_origin": true, "delegated_approval": {"by": "coordinator"}});
    let correction = "[router: phase=implementation]\nRebase and fix the rounding.";

    for refused in [
        agent(
            "plain",
            correction,
            json!({"input_id": "plain", "agent_origin": true}),
        ),
        agent(
            "planning",
            "[router: phase=planning]\nrevise",
            attested("planning"),
        ),
    ] {
        let error = planner_workflow::observe_input(&fixture.shared, SID, &refused).unwrap_err();
        assert!(error.contains("complete"), "{error}");
    }

    planner_workflow::observe_input(
        &fixture.shared,
        SID,
        &agent("fix", correction, attested("fix")),
    )
    .unwrap();
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.phase, kory_router::config::PlannerPhase::Implementation);
    assert_eq!(run.execution_input_id.as_deref(), Some("fix"));
    assert_eq!(run.inputs["fix"].origin, "coordinator");
    assert!(
        !run.coordinator,
        "a coordinator's correction never makes a parent"
    );
}

#[tokio::test]
async fn post_completion_agent_input_is_rejected_without_new_unresolved_input() {
    let fixture = fixture(|_| {});
    authorize(&fixture.shared);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Complete {
            key: "complete-empty-run".into(),
            queue_evidence: "queue verified".into(),
        },
    )
    .await
    .unwrap();

    let mut late = input_request(Some("late-input"), "arrived after completion", false);
    late.meta = serde_json::from_value(json!({
        "router_acp": {"input_id": "late-input", "agent_origin": true}
    }))
    .ok();
    let error = planner_workflow::observe_input(&fixture.shared, SID, &late).unwrap_err();
    assert!(error.to_ascii_lowercase().contains("complete"), "{error}");
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(run.status, RunStatus::Complete);
    assert!(!run.inputs.contains_key("late-input"));
}

/// A person's plain follow-up to a finished run (e.g. "edit the plan") is the
/// next turn of the conversation, not an error; it reopens the run in its last
/// phase and stays unresolved until the planner reconciles it.
#[tokio::test]
async fn post_completion_human_follow_up_reopens_the_run_in_its_phase() {
    let fixture = fixture(|_| {});
    authorize(&fixture.shared);
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Complete {
            key: "complete-planning".into(),
            queue_evidence: "queue verified".into(),
        },
    )
    .await
    .unwrap();
    let mut run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    run.phase = kory_router::config::PlannerPhase::Planning;
    planner_workflow::save(&fixture.shared, SID, &mut run).unwrap();

    planner_workflow::observe_input(
        &fixture.shared,
        SID,
        &input_request(
            Some("follow-up"),
            "Boundaries are approved; edit the plan.",
            false,
        ),
    )
    .unwrap();
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.phase, kory_router::config::PlannerPhase::Planning);
    assert!(!run.inputs["follow-up"].acknowledged);
}

#[test]
fn identical_human_messages_without_client_ids_remain_distinct_inputs() {
    let fixture = fixture(|_| {});
    planner_workflow::ensure(&fixture.shared, SID).unwrap();
    let first = input_request(None, "repeat this exact human message", false);
    let second = input_request(None, "repeat this exact human message", false);
    planner_workflow::observe_input(&fixture.shared, SID, &first).unwrap();
    planner_workflow::observe_input(&fixture.shared, SID, &second).unwrap();

    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert_eq!(run.inputs.len(), 2);
    assert!(
        run.inputs
            .values()
            .all(|input| input.text == "repeat this exact human message")
    );
}

/// goose sends a typed `/implement` that names a repository skill as that
/// skill's expansion, with its `<turn-context>` span in a separate block.
fn goose_skill_expansion(skill: &str, args: &str) -> Vec<ContentBlock> {
    vec![
        ContentBlock::from(
            "<turn-context>\n<t>2026-10-12</t>\nCurrent tasks and notes: (none)\n</turn-context>"
                .to_string(),
        ),
        ContentBlock::from(format!(
            "# Loaded Skill: {skill} (skill)\nThe skill description.\n\n## Content\n\n# {skill}\n\nARGUMENTS: inside the skill text\n\nBody.\n\nARGUMENTS: {args}\n\n## Supporting Files\n\nSkill directory: /repo/.agents/skills/{skill}\n"
        )),
    ]
}

#[test]
fn goose_skill_expansions_are_the_authentic_mode_commands() {
    let request = |prompt: Vec<ContentBlock>| PromptRequest::new("downstream", prompt);
    let implement = request(goose_skill_expansion("implement", "Docs/Plans/X.md extra"));
    assert_eq!(
        planner_workflow::command(&implement),
        Some(kory_router::config::PlannerPhase::Implementation)
    );
    assert!(planner_workflow::explicit_command(&implement));
    assert_eq!(
        planner_workflow::command(&request(goose_skill_expansion("plan", ""))),
        Some(kory_router::config::PlannerPhase::Planning)
    );
    // Another skill's expansion, or prose that only mentions one, is no command.
    assert_eq!(
        planner_workflow::command(&request(goose_skill_expansion("review", ""))),
        None
    );
    assert_eq!(
        planner_workflow::command(&request(vec![ContentBlock::from(
            "please # Loaded Skill: implement (skill)".to_string()
        )])),
        None
    );
    // Slash commands behind a turn-context block are explicit. Prose that
    // merely starts with the verb is never a command.
    let behind_context = request(vec![
        ContentBlock::from("<turn-context>x</turn-context>".to_string()),
        ContentBlock::from("/implement".to_string()),
    ]);
    assert!(planner_workflow::explicit_command(&behind_context));
    let bare = request(vec![ContentBlock::from(
        "implement the login fix".to_string(),
    )]);
    assert_eq!(planner_workflow::command(&bare), None);
    assert!(!planner_workflow::explicit_command(&bare));
    // An internal role invocation never re-selects a mode.
    let mut internal = request(goose_skill_expansion("implement", ""));
    internal.meta =
        serde_json::from_value(json!({"router_acp": {"planner_role": "select-plan"}})).ok();
    assert_eq!(planner_workflow::command(&internal), None);
}

#[test]
fn a_goose_expansion_becomes_the_role_invocation_with_its_typed_arguments() {
    let fixture = fixture(|_| {});
    let mut request = PromptRequest::new(
        "downstream",
        goose_skill_expansion("implement", "Docs/Plans/X.md extra"),
    );
    let phase = planner_workflow::user_command(&fixture.shared, SID, &mut request).unwrap();
    assert_eq!(
        phase,
        Some(kory_router::config::PlannerPhase::Implementation)
    );
    let ContentBlock::Text(context) = &request.prompt[0] else {
        panic!("turn context block changed type")
    };
    assert!(
        context.text.starts_with("<turn-context>"),
        "{}",
        context.text
    );
    let ContentBlock::Text(invocation) = &request.prompt[1] else {
        panic!("command block changed type")
    };
    assert!(
        invocation.text.contains("[kory planner role: select-plan]"),
        "{}",
        invocation.text
    );
    assert!(
        invocation
            .text
            .ends_with("Arguments: Docs/Plans/X.md extra"),
        "{}",
        invocation.text
    );
    assert!(
        !invocation.text.contains("# Loaded Skill"),
        "{}",
        invocation.text
    );
}

#[tokio::test]
async fn repair_dispatch_discovers_related_accepted_source_without_selecting_it() {
    let f = fixture(|_| {});
    let sha = current_revision(&f.repo);
    for id in [
        "repair",
        "ready",
        "unreviewed",
        "stale",
        "other-plan",
        "integrated",
        "active",
    ] {
        let mut spec = work(id);
        if id == "other-plan" {
            spec.plan_id = "another-plan".into();
        }
        admit(&f.shared, spec);
    }
    planner_workflow::mutate(&f.shared, SID, |run| {
        for id in [
            "ready",
            "unreviewed",
            "stale",
            "other-plan",
            "integrated",
            "active",
        ] {
            let source = run.works.get_mut(id).unwrap();
            source.status = if id == "integrated" {
                WorkStatus::Integrated
            } else {
                WorkStatus::Finished
            };
            source.artifact = Some(artifact(&sha));
            source.review = Some(planner_workflow::Review {
                revision: if id == "stale" {
                    "different-revision".into()
                } else {
                    sha.clone()
                },
                accepted: id != "unreviewed",
                evidence: vec!["review.txt".into()],
                corrections: None,
            });
            if id == "active" {
                source.attempt = Some(planner_workflow::Attempt {
                    id: "finishing".into(),
                    router_pid: std::process::id(),
                    router_started_at_ms: 0,
                    delegate_id: None,
                    ended: false,
                });
            }
        }
        Ok(())
    })
    .unwrap();
    let (actor, _, _, prompt) = planner_workflow::begin_work(&f.shared, SID, "repair")
        .await
        .unwrap();
    let sources = |text: &str| -> serde_json::Value {
        serde_json::from_str(
            text.split("\n[Related accepted source]\n")
                .nth(1)
                .expect("dispatch omitted accepted same-plan source")
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap()
    };
    let discovered = sources(&prompt);
    assert_eq!(discovered.as_array().unwrap().len(), 1);
    assert_eq!(discovered[0]["work_id"], "ready");
    assert_eq!(discovered[0]["revision"], sha);
    assert_eq!(discovered[0]["changed_paths"], json!(["README.md"]));
    assert_eq!(discovered[0]["selected"], false);
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works["repair"]
            .spec
            .ready_dependencies
            .is_empty()
    );

    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            &f.shared,
            SID,
            Some(&actor),
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: Some("repair".into()),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status["works"][0]["related_ready_sources"], discovered);
    let queue: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(
        queue["works"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["related_ready_sources"].is_null())
    );

    planner_workflow::attempt_ended(&f.shared, SID, &actor, None, "retry".into(), false).unwrap();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .get_mut("repair")
            .unwrap()
            .spec
            .ready_dependencies
            .insert("ready".into(), sha.clone());
        run.works
            .get_mut("unreviewed")
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .accepted = true;
        Ok(())
    })
    .unwrap();
    let followup = planner_workflow::begin_followup(&f.shared, SID, &actor).unwrap();
    let refreshed = sources(&followup);
    assert_eq!(refreshed.as_array().unwrap().len(), 2);
    assert_eq!(refreshed[0]["work_id"], "ready");
    assert_eq!(refreshed[0]["selected"], true);
    assert_eq!(refreshed[1]["work_id"], "unreviewed");
    assert_eq!(refreshed[1]["selected"], false);
}

#[tokio::test]
async fn an_attempt_that_handed_off_reads_as_that_handoff() {
    let fixture = fixture(|_| {});
    let query = || Operation::Status {
        works_only: false,
        offset: 0,
        work_id: Some("work-1".into()),
    };
    let message = "WAITING build 3729 is still running\n\nThe source under test is identical to staging; merging staging did not change the failing fixture.";
    admit(&fixture.shared, work("work-1"));
    let (actor, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::record_handoff(
        &fixture.shared,
        SID,
        &actor,
        kory_router::delegate_hook::Handoff {
            kind: "waiting".into(),
            message: message.into(),
        },
    )
    .unwrap();
    planner_workflow::attempt_ended(&fixture.shared, SID, &actor, None, "done".into(), false)
        .unwrap();
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    let stopped = &run.works["work-1"];
    assert_eq!(stopped.status, planner_workflow::WorkStatus::Interrupted);
    assert_eq!(
        stopped.reason.as_deref(),
        Some("handed off `waiting`: WAITING build 3729 is still running")
    );
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(&fixture.shared, SID, None, query())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status["works"][0]["handoff"]["kind"], "waiting");
    assert_eq!(status["works"][0]["handoff"]["message"], message);
    let list: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            &fixture.shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(
        list["works"][0]["handoff"].is_null(),
        "queue reads stay compact"
    );

    // Targeting a work does not let another worker read its handoff.
    admit(&fixture.shared, work("work-2"));
    let (other, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-2")
        .await
        .unwrap();
    let hidden: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(&fixture.shared, SID, Some(&other), query())
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(hidden["works"].as_array().unwrap().is_empty());

    // A new attempt forgets the old handoff; ending it without one reads as before.
    let (next, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::record_handoff(
        &fixture.shared,
        SID,
        &actor,
        kory_router::delegate_hook::Handoff {
            kind: "waiting".into(),
            message: "stale evidence".into(),
        },
    )
    .unwrap();
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(&fixture.shared, SID, None, query())
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        status["works"][0]["handoff"].is_null(),
        "a new attempt clears old evidence and ignores stale writes"
    );
    planner_workflow::attempt_ended(&fixture.shared, SID, &next, None, "gone".into(), false)
        .unwrap();
    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    assert!(
        run.works["work-1"]
            .reason
            .as_deref()
            .unwrap()
            .starts_with("attempt stopped without a valid artifact")
    );
}

/// A parent that ended its turn blocked on something outside the run has no
/// child left to wake it. With no worker running it gets a heartbeat wake every
/// 20 idle minutes, with no backoff: only finished work ends a run, so a parent
/// that stopped on a reason of its own is woken to act on it.
#[tokio::test]
async fn idle_parent_with_no_running_worker_gets_heartbeats_without_backoff() {
    // One slot, so the running worker below fills the run.
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 1);
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    let heartbeats = || {
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .wakes
            .into_iter()
            .filter(|(id, _)| id.starts_with("heartbeat:"))
            .collect::<Vec<_>>()
    };
    let beat = |now: i64| {
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        kory_router::planner_wake::heartbeat(shared, SID, &run, now);
    };
    let acknowledge_all = || {
        planner_workflow::mutate(shared, SID, |run| {
            run.wakes.values_mut().for_each(|w| w.acknowledged = true);
            Ok(())
        })
        .unwrap();
    };
    shared.state.lock().unwrap().log(
        SID,
        &kory_router::state::LogEntry {
            kind: "agent_response".into(),
            role: "agent".into(),
            summary: "blocked".into(),
            ..Default::default()
        },
    );
    let (last, _) = shared.state.lock().unwrap().last_activity(SID).unwrap();

    // A run whose every slot holds a running worker will wake the parent itself.
    beat(last + 3 * 3600);
    assert!(heartbeats().is_empty());

    planner_workflow::attempt_ended(shared, SID, &identity, None, "stopped".into(), true).unwrap();
    // The worker's own wake is still unacknowledged.
    beat(last + 3 * 3600);
    assert!(heartbeats().is_empty());
    acknowledge_all();

    beat(last + 19 * 60);
    assert!(heartbeats().is_empty());
    beat(last + 21 * 60);
    assert_eq!(heartbeats().len(), 1);
    let reason = heartbeats()[0].1.reason.clone();
    assert!(reason.starts_with("heartbeat:"));
    assert!(reason.contains("ends only when all of its work is done"));
    assert!(!reason.contains("same waiting reason"));
    // An unacknowledged heartbeat is not doubled.
    beat(last + 25 * 60);
    assert_eq!(heartbeats().len(), 1);
    acknowledge_all();
    // The next one comes at once: no backoff.
    beat(last + 22 * 60);
    assert_eq!(heartbeats().len(), 2);
    assert_eq!(
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .idle_heartbeats,
        2
    );
}

/// A parent that left worker slots empty (host memory was short, the roadmap
/// had nothing runnable) gets no child event when that changes while its other
/// workers run quietly. A free slot alone earns it a heartbeat, and every wake
/// carries the census of used and free slots.
#[tokio::test]
async fn idle_parent_below_its_worker_limit_gets_capacity_heartbeats() {
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 3);
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    admit(shared, work("work-2"));
    planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::mutate(shared, SID, |run| {
        run.works.get_mut("work-2").unwrap().status = planner_workflow::WorkStatus::Interrupted;
        Ok(())
    })
    .unwrap();
    shared.state.lock().unwrap().log(
        SID,
        &kory_router::state::LogEntry {
            kind: "agent_response".into(),
            role: "agent".into(),
            summary: "waiting on host memory".into(),
            ..Default::default()
        },
    );
    let (last, _) = shared.state.lock().unwrap().last_activity(SID).unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();

    let census = kory_router::planner_wake::capacity_line(shared, &run);
    assert!(census.starts_with("[Capacity] 1 of 3 worker slots in use, 2 free."));
    assert!(census.contains("Interrupted, awaiting retry: work-2."));
    assert!(census.contains("fill the free slots"));

    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 19 * 60);
    let beats = |run: &planner_workflow::PlannerRun| {
        run.wakes
            .iter()
            .filter(|(id, _)| id.starts_with("heartbeat:"))
            .map(|(_, w)| w.reason.clone())
            .collect::<Vec<_>>()
    };
    assert!(beats(&planner_workflow::load(shared, SID).unwrap().unwrap()).is_empty());
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 21 * 60);
    let reasons = beats(&planner_workflow::load(shared, SID).unwrap().unwrap());
    assert_eq!(reasons.len(), 1);
    assert!(reasons[0].starts_with("heartbeat: 1 of 3 worker slots are in use"));
}

/// A planner child keeps one worker id across attempts. Closing an older
/// attempt's delegate revokes that delegate's `router-worker` token only: the
/// token a newer attempt (finish-work) was just given must survive, or its MCP
/// helper connects with an unknown token and the worker can never hand off.
#[tokio::test]
async fn closing_an_older_attempt_keeps_the_newer_attempts_worker_token() {
    use kory_router::delegate_mcp::{DelegateBinding, WorkerBinding};
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    let binding = || DelegateBinding {
        router_sid: SID.into(),
        active: true,
        delegation_enabled: false,
        worker: Some(WorkerBinding {
            worker_id: "child-1".into(),
            candidate: "test/model".into(),
            parent_downstream_sid: "down-parent".into(),
            planner: None,
        }),
    };
    {
        let mut tokens = shared.delegate_tokens.lock().unwrap();
        tokens.insert("old-token".into(), binding());
        tokens.insert("new-token".into(), binding());
    }
    let older = kory_router::session::LiveDelegate {
        resume_args: None,
        parent_sid: SID.into(),
        process_key: kory_router::downstream::ProcessKey("key-old".into()),
        downstream_sid: "down-old".into(),
        candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
        capture: Arc::default(),
        sub_sid: "sub-old".into(),
        lifecycle: None,
        worker_id: "child-1".into(),
        planner: None,
        worker_token: Some("old-token".into()),
        turns: 1,
    };
    older.finish(shared, "closed");
    let tokens = shared.delegate_tokens.lock().unwrap();
    assert!(
        !tokens.contains_key("old-token"),
        "the closed delegate's token was kept"
    );
    assert!(
        tokens.contains_key("new-token"),
        "the newer attempt's token was revoked"
    );
}

/// Each planner attempt runs in its own agent process, kept open after its
/// turn for a follow-up. Once the attempt can take no further turn its
/// session is closed, so finished workers stop holding memory.
#[tokio::test]
async fn sessions_of_attempts_that_cannot_take_another_turn_are_closed() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    for id in ["finished", "accepted", "superseded"] {
        admit(shared, work(id));
    }
    let mut identities = BTreeMap::new();
    for id in ["finished", "accepted", "superseded"] {
        let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, id).await.unwrap();
        identities.insert(id, identity);
    }
    planner_workflow::mutate(shared, SID, |run| {
        for (id, status) in [
            ("finished", planner_workflow::WorkStatus::Finished),
            ("accepted", planner_workflow::WorkStatus::Accepted),
            ("superseded", planner_workflow::WorkStatus::Running),
        ] {
            let work = run.works.get_mut(id).unwrap();
            work.status = status;
            work.attempt.as_mut().unwrap().ended = id != "superseded";
        }
        // A newer attempt replaced the one the open session belongs to.
        run.works
            .get_mut("superseded")
            .unwrap()
            .attempt
            .as_mut()
            .unwrap()
            .id = "newer".into();
        Ok(())
    })
    .unwrap();
    for (id, identity) in &identities {
        shared.live_delegates.lock().unwrap().insert(
            format!("d-{id}"),
            kory_router::session::LiveDelegate {
                resume_args: None,
                parent_sid: SID.into(),
                process_key: kory_router::downstream::ProcessKey(format!("key-{id}")),
                downstream_sid: format!("down-{id}"),
                candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
                capture: Arc::default(),
                sub_sid: format!("sub-{id}"),
                lifecycle: None,
                worker_id: format!("w-{id}"),
                planner: Some(identity.clone()),
                worker_token: None,
                turns: 1,
            },
        );
    }
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::close_stale_delegates(shared, SID, &run);
    let mut open = shared
        .live_delegates
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    open.sort();
    assert_eq!(open, vec!["d-accepted".to_string()]);
}

/// A planner parent that awaits its background workers holds its own turn,
/// and with it every wake and review, until the slowest worker finishes (a
/// live run sat 25 minutes in one await). Planner work delegates report
/// through router wakes, so the await skips them and says so.
#[tokio::test]
async fn awaiting_background_work_never_waits_on_planner_workers() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    let job = |planner: bool, result: Option<Result<String, String>>| {
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "job".into(),
            started: std::time::Instant::now(),
            result,
            planner,
            claim: None,
            resume_of: None,
        }
    };
    let await_all = || {
        kory_router::delegate_mcp::run_delegate_await(
            shared,
            SID,
            kory_router::delegate_mcp::DelegateAwaitArgs {
                delegate_ids: vec![],
                timeout_seconds: Some(5),
            },
        )
    };
    shared
        .background_delegates
        .lock()
        .unwrap()
        .insert("b-worker".into(), job(true, None));
    let started = std::time::Instant::now();
    let out = await_all().await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(out.starts_with("Planner work delegates are not awaited"));

    // An ordinary background job is still collected, with the note beside it.
    shared
        .background_delegates
        .lock()
        .unwrap()
        .insert("b-other".into(), job(false, Some(Ok("done".into()))));
    let out = await_all().await.unwrap();
    assert!(out.contains("=== delegate b-other — done ==="));
    assert!(out.contains("Planner work delegates are not awaited"));
    assert!(
        shared
            .background_delegates
            .lock()
            .unwrap()
            .contains_key("b-worker")
    );

    // A failed launch may have no attempt/child to produce a lifecycle wake.
    // Collect its error immediately, while the live planner remains untouched.
    shared.background_delegates.lock().unwrap().insert(
        "b-failed".into(),
        job(true, Some(Err("workspace claim refused".into()))),
    );
    let started = std::time::Instant::now();
    let out = await_all().await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(out.contains("delegate b-failed — FAILED"), "{out}");
    assert!(out.contains("workspace claim refused"), "{out}");
    assert!(
        shared
            .background_delegates
            .lock()
            .unwrap()
            .contains_key("b-worker")
    );
    assert!(
        !shared
            .background_delegates
            .lock()
            .unwrap()
            .contains_key("b-failed")
    );
}

#[tokio::test]
async fn background_planner_claim_failure_is_returned_before_started_ack() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let result = kory_router::delegate_mcp::start_background_delegate(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateTaskArgs {
            work_id: Some("missing-work".into()),
            task: "apply the reviewed correction".into(),
            background: true,
            ..Default::default()
        },
    )
    .await;
    assert!(result.unwrap_err().contains("admit this work identity"));
    assert!(f.shared.background_delegates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn background_planner_failure_is_observable_without_a_child_session() {
    let f = fixture(|_| {});
    admit(&f.shared, work("work-1"));
    let ack = kory_router::delegate_mcp::start_planner_worker(
        &f.shared,
        SID,
        "work-1",
        "implement".into(),
    )
    .await
    .unwrap();
    assert!(ack.contains("background delegate"));
    // This fixture has no pinned provider: the claimed attempt fails before session/new.
    attempt_settled(&f.shared, "work-1").await;
    let id = f
        .shared
        .background_delegates
        .lock()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let result = kory_router::delegate_mcp::run_delegate_result(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateResultArgs {
            delegate_id: id.clone(),
        },
    )
    .unwrap();
    assert!(result.contains("FAILED"), "{result}");
    assert!(result.contains("not pinned"), "{result}");
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.wakes.contains_key(&format!("delegate-failed:{id}")));
    assert!(
        kory_router::delegate_mcp::run_delegate_result(
            &f.shared,
            "other-parent",
            kory_router::delegate_mcp::DelegateResultArgs { delegate_id: id },
        )
        .is_err()
    );
}

#[test]
fn background_result_reports_unlinked_job_activity_as_unverified() {
    let f = fixture(|_| {});
    f.shared.background_delegates.lock().unwrap().insert(
        "b-queued".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "pending".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: true,
            claim: None,
            resume_of: None,
        },
    );
    let result = kory_router::delegate_mcp::run_delegate_result(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateResultArgs {
            delegate_id: "b-queued".into(),
        },
    )
    .unwrap();
    assert!(result.contains("pending"), "{result}");
    assert!(
        result.contains("No child session is linked to this job id"),
        "{result}"
    );
    assert!(result.contains("verify the owning attempt"), "{result}");
}

#[tokio::test]
async fn unlinked_background_job_names_its_live_attempt_and_a_second_claim_is_refused() {
    let f = fixture(|_| {});
    admit(&f.shared, work("design-jam"));
    let (identity, _, child_id, _) = planner_workflow::begin_work(&f.shared, SID, "design-jam")
        .await
        .unwrap();
    f.shared.background_delegates.lock().unwrap().insert(
        "b-queued".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "pending".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: true,
            claim: Some(kory_router::session::PlannerJobClaim {
                work_id: identity.work_id.clone(),
                attempt_id: identity.attempt_id.clone(),
                child_id: child_id.clone(),
            }),
            resume_of: None,
        },
    );
    let result = kory_router::delegate_mcp::run_delegate_result(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateResultArgs {
            delegate_id: "b-queued".into(),
        },
    )
    .unwrap();
    assert!(result.contains("session-unlinked"), "{result}");
    assert!(result.contains(&identity.attempt_id), "{result}");
    assert!(result.contains(&child_id), "{result}");
    assert!(result.contains("do not start another attempt"), "{result}");
    assert!(
        result.contains("A background job id is not startup evidence"),
        "{result}"
    );
    let second = planner_workflow::begin_work(&f.shared, SID, "design-jam")
        .await
        .unwrap_err();
    assert!(second.contains("live owning attempt"), "{second}");
}

#[tokio::test]
async fn unlinked_background_job_names_an_ended_attempt_before_any_retry() {
    let f = fixture(|_| {});
    admit(&f.shared, work("design-jam"));
    let (identity, _, child_id, _) = planner_workflow::begin_work(&f.shared, SID, "design-jam")
        .await
        .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &identity, None, "stopped".into(), true)
        .unwrap();
    f.shared.background_delegates.lock().unwrap().insert(
        "b-ended".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "pending".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: true,
            claim: Some(kory_router::session::PlannerJobClaim {
                work_id: identity.work_id.clone(),
                attempt_id: identity.attempt_id.clone(),
                child_id: child_id.clone(),
            }),
            resume_of: None,
        },
    );
    let result = kory_router::delegate_mcp::run_delegate_result(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateResultArgs {
            delegate_id: "b-ended".into(),
        },
    )
    .unwrap();
    assert!(result.contains("attempt-ended"), "{result}");
    assert!(result.contains(&identity.attempt_id), "{result}");
    assert!(result.contains("not the live owner"), "{result}");
    assert!(
        result.contains("A background job id is not startup evidence"),
        "{result}"
    );
}

#[test]
fn unlinked_background_job_names_a_claim_missing_from_the_run() {
    let f = fixture(|_| {});
    f.shared.background_delegates.lock().unwrap().insert(
        "b-missing".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "pending".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: true,
            claim: Some(kory_router::session::PlannerJobClaim {
                work_id: "design-jam".into(),
                attempt_id: "attempt-missing".into(),
                child_id: "child-missing".into(),
            }),
            resume_of: None,
        },
    );
    let result = kory_router::delegate_mcp::run_delegate_result(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateResultArgs {
            delegate_id: "b-missing".into(),
        },
    )
    .unwrap();
    assert!(result.contains("Startup stage: unknown"), "{result}");
    assert!(result.contains("attempt-missing"), "{result}");
    assert!(result.contains("child-missing"), "{result}");
    assert!(
        result.contains("A background job id is not startup evidence"),
        "{result}"
    );
}

#[tokio::test]
async fn running_background_followup_queues_named_input_without_a_second_worker() {
    use kory_router::delegate_mcp::{DelegateFollowupArgs, run_delegate_followup};
    let f = fixture(|_| {});
    admit(&f.shared, work("design-jam"));
    let (identity, _, child_id, _) = planner_workflow::begin_work(&f.shared, SID, "design-jam")
        .await
        .unwrap();
    let child = format!("{SID}::delegate-running");
    f.shared.with_session(SID, |session| {
        session
            .delegates
            .push(kory_router::session::DelegateHandle {
                process_key: kory_router::downstream::ProcessKey("live-process".into()),
                downstream_sid: "down-running".into(),
            })
    });
    f.shared.state.lock().unwrap().upsert(
        format!("{SID}::delegate-old"),
        PersistedSession {
            agent: "test".into(),
            model: "model".into(),
            downstream_session_id: "down-old".into(),
            cwd: f.repo.clone(),
            kind: "delegate".into(),
            parent_session_id: Some(SID.into()),
            routing: Some(json!({"worker_id": child_id, "background_id": "b-running"})),
            ..PersistedSession::default()
        },
    );
    f.shared.state.lock().unwrap().upsert(
        child.clone(),
        PersistedSession {
            agent: "test".into(),
            model: "model".into(),
            downstream_session_id: "down-running".into(),
            cwd: f.repo.clone(),
            kind: "delegate".into(),
            parent_session_id: Some(SID.into()),
            routing: Some(json!({"worker_id": child_id, "background_id": "b-running"})),
            ..PersistedSession::default()
        },
    );
    f.shared.background_delegates.lock().unwrap().insert(
        "b-running".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "repair".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: true,
            claim: Some(kory_router::session::PlannerJobClaim {
                work_id: identity.work_id.clone(),
                attempt_id: identity.attempt_id.clone(),
                child_id,
            }),
            resume_of: None,
        },
    );
    let args = || DelegateFollowupArgs {
        delegate_id: "b-running".into(),
        message: "Inspect the failed required job.".into(),
        ..DelegateFollowupArgs::default()
    };
    let response = run_delegate_followup(&f.shared, SID, args()).await.unwrap();
    assert!(
        response.contains("Queued") && response.contains(&child),
        "{response}"
    );
    let response = run_delegate_followup(&f.shared, SID, args()).await.unwrap();
    assert!(response.contains("Queued"), "{response}");
    assert_eq!(f.shared.background_delegates.lock().unwrap().len(), 1);
    let inputs = kory_router::session_input::list(&f.shared.state.lock().unwrap(), &child).unwrap();
    assert_eq!(inputs.len(), 2);
    assert!(
        inputs
            .iter()
            .all(|input| input.queued && !input.delivered && input.origin == "agent")
    );
    for input in &inputs {
        let (_, value) = f
            .shared
            .state
            .lock()
            .unwrap()
            .session_input(&child, &input.input_id)
            .unwrap()
            .unwrap();
        let input: kory_router::session_input::SessionInput =
            serde_json::from_value(value).unwrap();
        assert_eq!(input.sender.as_deref(), Some("parent session"));
        assert_eq!(input.text, "Inspect the failed required job.");
        assert!(!input.interrupt);
    }
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let attempt = run.works["design-jam"].attempt.as_ref().unwrap();
    assert_eq!(attempt.id, identity.attempt_id);
    assert!(!attempt.ended);
    assert!(
        run_delegate_followup(&f.shared, "foreign-parent", args())
            .await
            .is_err()
    );
    let mut receipts = args();
    receipts.input_ids = vec!["operator-original".into()];
    assert!(
        run_delegate_followup(&f.shared, SID, receipts)
            .await
            .is_err()
    );
    f.shared
        .background_delegates
        .lock()
        .unwrap()
        .get_mut("b-running")
        .unwrap()
        .claim
        .as_mut()
        .unwrap()
        .attempt_id = "stale-attempt".into();
    assert!(run_delegate_followup(&f.shared, SID, args()).await.is_err());
    assert_eq!(
        kory_router::session_input::list(&f.shared.state.lock().unwrap(), &child)
            .unwrap()
            .len(),
        2
    );
    f.shared.background_delegates.lock().unwrap().insert(
        "b-unlinked".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "starting".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: false,
            claim: None,
            resume_of: None,
        },
    );
    let mut unlinked = args();
    unlinked.delegate_id = "b-unlinked".into();
    assert!(
        run_delegate_followup(&f.shared, SID, unlinked)
            .await
            .unwrap_err()
            .contains("no unique linked child")
    );
}

#[test]
fn follow_up_background_job_reports_the_open_child_session() {
    let f = fixture(|_| {});
    f.shared.state.lock().unwrap().upsert(
        "sub-follow".into(),
        PersistedSession {
            agent: "planner".into(),
            model: "sol".into(),
            downstream_session_id: "down-follow".into(),
            cwd: f.repo.clone(),
            kind: "delegate".into(),
            parent_session_id: Some(SID.into()),
            routing: Some(json!({
                "worker_id": "child-live",
                "background_id": "b-original"
            })),
            ..PersistedSession::default()
        },
    );
    f.shared.live_delegates.lock().unwrap().insert(
        "d-live".into(),
        kory_router::session::LiveDelegate {
            resume_args: None,
            parent_sid: SID.into(),
            process_key: kory_router::downstream::ProcessKey("key-follow".into()),
            downstream_sid: "down-follow".into(),
            candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
            capture: Arc::default(),
            sub_sid: "sub-follow".into(),
            lifecycle: None,
            worker_id: "child-live".into(),
            planner: Some(kory_router::planner_workflow::WorkerIdentity {
                work_id: "design-jam".into(),
                attempt_id: "attempt-live".into(),
            }),
            worker_token: None,
            turns: 1,
        },
    );
    f.shared.background_delegates.lock().unwrap().insert(
        "b-follow".into(),
        kory_router::session::BackgroundDelegate {
            parent_sid: SID.into(),
            summary: "follow-up".into(),
            started: std::time::Instant::now(),
            result: None,
            planner: true,
            claim: Some(kory_router::session::PlannerJobClaim {
                work_id: "design-jam".into(),
                attempt_id: "attempt-live".into(),
                child_id: "child-live".into(),
            }),
            resume_of: Some("d-live".into()),
        },
    );
    let result = kory_router::delegate_mcp::run_delegate_result(
        &f.shared,
        SID,
        kory_router::delegate_mcp::DelegateResultArgs {
            delegate_id: "b-follow".into(),
        },
    )
    .unwrap();
    assert!(result.contains("planner/sol — still running"), "{result}");
    assert!(!result.contains("No child session is linked"), "{result}");
}

// ---------------------------------------------------------------------------
// Router-enforced capacity (`routers.planner.capacity`)
// ---------------------------------------------------------------------------

fn candidate_json(id: &str) -> serde_json::Value {
    json!({"work":{"work_id":format!("work-{id}"),"plan_id":format!("plan-{id}"),
        "scope":format!("implement plan-{id}"),"external_id":format!("EXT-{id}")},
        "task":format!("Implement plan-{id} end to end.")})
}

/// A fake capacity host: copies its stdin to `stdin_copy` and answers with
/// the given candidates, in order.
fn host_script(ids: &[&str], stdin_copy: &Path) -> String {
    let reply = json!({"candidates": ids.iter().map(|id| candidate_json(id)).collect::<Vec<_>>()});
    format!("cat > '{}'; printf '%s' '{}'", stdin_copy.display(), reply)
}

fn capacity_host(
    cfg: &mut Config,
    script: String,
    auto_admit_after_wakes: u32,
    auto_admit_after_secs: u64,
) {
    cfg.routers.planner.capacity = Some(PlannerCapacityConfig {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), script],
        timeout_ms: 5_000,
        wake_after_secs: 60,
        auto_admit_after_wakes,
        auto_admit_after_secs,
        inflight_wake_secs: 300,
    });
}

/// The parent's turn ended at the returned unix second.
fn parent_turn_ended(shared: &Arc<Shared>) -> i64 {
    shared.state.lock().unwrap().log(
        SID,
        &kory_router::state::LogEntry {
            kind: "agent_response".into(),
            role: "agent".into(),
            summary: "turn ended".into(),
            ..Default::default()
        },
    );
    shared.state.lock().unwrap().last_activity(SID).unwrap().0
}

fn pin_parent(shared: &Arc<Shared>) {
    shared.with_session(SID, |s| {
        s.pin = Some(kory_router::session::PinInfo {
            candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
            process_key: kory_router::downstream::ProcessKey("parent".into()),
            downstream_sid: "downstream".into(),
            available_modes: Vec::new(),
        });
    });
}

fn wakes_with(shared: &Arc<Shared>, prefix: &str) -> Vec<(String, planner_workflow::Wake)> {
    planner_workflow::load(shared, SID)
        .unwrap()
        .unwrap()
        .wakes
        .into_iter()
        .filter(|(id, _)| id.starts_with(prefix))
        .collect()
}

/// What a delivery does to router-owned wakes.
fn deliver_all(shared: &Arc<Shared>) {
    planner_workflow::mutate(shared, SID, |run| {
        run.wakes.values_mut().for_each(|w| {
            w.deliveries += 1;
            w.acknowledged = true;
        });
        Ok(())
    })
    .unwrap();
}

async fn tick(shared: &Arc<Shared>, now: i64) {
    kory_router::planner_capacity::tick(shared, SID, now).await;
}

fn parent_tool_activity(shared: &Arc<Shared>, now: i64) {
    shared.state.lock().unwrap().log(
        SID,
        &kory_router::state::LogEntry {
            ts: Some(now),
            kind: "tool_call".into(),
            role: "agent".into(),
            summary: "reviewing an existing worker".into(),
            ..Default::default()
        },
    );
}

#[tokio::test]
async fn busy_parent_capacity_queries_and_wakes_survive_continuous_tool_activity() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| {
        cfg.delegation.max_concurrent = 2;
        capacity_host(cfg, script, 1, 5);
    });
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    shared.with_session(SID, |s| s.prompt_activity = 1);
    let start = parent_turn_ended(shared);
    for elapsed in [1, 2, 30, 61] {
        let now = start + elapsed;
        parent_tool_activity(shared, now);
        tick(shared, now).await;
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        let host = run
            .capacity
            .host
            .expect("busy parent must still query capacity");
        assert!(host.ok);
        if elapsed < 31 {
            assert_eq!(
                host.at_ms,
                (start + 1) * 1000,
                "activity must not cause host polling on every tick"
            );
        }
        assert!(
            run.works.is_empty(),
            "auto-admission still waits for the idle parent"
        );
    }
    assert_eq!(
        wakes_with(shared, "capacity:").len(),
        1,
        "tool activity must not postpone the wake"
    );
    tick(shared, start + 62).await;
    assert_eq!(
        wakes_with(shared, "capacity:").len(),
        1,
        "pending wake is not duplicated"
    );
    deliver_all(shared);
    shared.with_session(SID, |s| s.prompt_activity = 0);
    tick(shared, start + 63).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(
        run.works.contains_key("work-a"),
        "existing idle auto-admission remains available"
    );
}

/// A parent that never idles (one long `/implement` turn; live 2026-11-06: 0
/// children for an hour while it polled production) is filled by the router.
#[tokio::test]
async fn busy_parent_that_leaves_capacity_wakes_unanswered_is_auto_admitted() {
    // Pending and unanswered for auto_admit_after_secs.
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a", "b"], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| {
        cfg.delegation.max_concurrent = 1;
        capacity_host(cfg, script, 1_000, 120);
    });
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    shared.with_session(SID, |s| s.prompt_activity = 1);
    let start = parent_turn_ended(shared);
    for elapsed in [1, 61, 120, 180] {
        parent_tool_activity(shared, start + elapsed);
        tick(shared, start + elapsed).await;
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        assert!(run.works.is_empty(), "too early at {elapsed}");
    }
    parent_tool_activity(shared, start + 182);
    tick(shared, start + 182).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works.keys().cloned().collect::<Vec<_>>(),
        vec!["work-a"]
    );
    assert!(run.works["work-a"].attempt.is_some(), "started");

    // Delivered (steered) but answered by nothing, auto_admit_after_wakes times.
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| capacity_host(cfg, script, 2, 1_000_000));
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    shared.with_session(SID, |s| s.prompt_activity = 1);
    let start = parent_turn_ended(shared);
    for elapsed in [1, 61] {
        parent_tool_activity(shared, start + elapsed);
        tick(shared, start + elapsed).await;
    }
    assert_eq!(wakes_with(shared, "capacity:").len(), 1);
    deliver_all(shared);
    parent_tool_activity(shared, start + 70);
    tick(shared, start + 70).await;
    assert!(
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .works
            .is_empty(),
        "one ignored wake is not yet enough"
    );
    parent_tool_activity(shared, start + 125);
    tick(shared, start + 125).await;
    assert_eq!(wakes_with(shared, "capacity:").len(), 2);
    deliver_all(shared);
    parent_tool_activity(shared, start + 130);
    tick(shared, start + 130).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(run.works.contains_key("work-a"), "busy parent was filled");
    assert_eq!(run.capacity.unfilled_wakes, 0);
}

/// An adopted run marks every work for reconciliation, and the host lists only
/// plans without a work (live 2026-11-06: 42 interrupted works, 0 children, the
/// production repair owner among them, and no capacity wake). The waiting works
/// keep the condition open and are named; nothing is auto-admitted for them.
#[tokio::test]
async fn works_waiting_only_on_reconcile_raise_a_capacity_wake_that_names_them() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&[], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| capacity_host(cfg, script, 1, 5));
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    admit(shared, work("repair"));
    planner_workflow::mutate(shared, SID, |run| {
        let work = run.works.get_mut("repair").unwrap();
        work.status = planner_workflow::WorkStatus::Interrupted;
        work.reconciliation.required = true;
        Ok(())
    })
    .unwrap();
    let last = parent_turn_ended(shared);
    tick(shared, last + 30).await;
    assert!(
        wakes_with(shared, "capacity:").is_empty(),
        "not unfilled long enough"
    );
    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1, "waiting works keep the condition open");
    assert!(
        wakes[0].1.reason.contains("reconcile"),
        "{}",
        wakes[0].1.reason
    );
    assert!(
        wakes[0].1.reason.contains("repair"),
        "{}",
        wakes[0].1.reason
    );
    deliver_all(shared);
    tick(shared, last + 200).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works.len(),
        1,
        "nothing is auto-admitted for a reconcile"
    );
    // Negative control: once reconciled, nothing waits and the condition resets.
    planner_workflow::mutate(shared, SID, |run| {
        run.works.get_mut("repair").unwrap().reconciliation.required = false;
        Ok(())
    })
    .unwrap();
    tick(shared, last + 400).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(
        run.capacity.unfilled_since.is_none(),
        "no waiting work, no unfilled condition"
    );
}

#[tokio::test]
async fn dormant_dispositions_keep_custody_without_requesting_automatic_recovery() {
    use planner_workflow::WorkStatus::{Blocked, Interrupted, Watching};

    let f = fixture(|_| {});
    let shared = &f.shared;
    authorize(shared);
    for (id, status) in [
        ("watch", Watching),
        ("blocked", Blocked),
        ("repair", Interrupted),
    ] {
        admit(shared, work(id));
        planner_workflow::mutate(shared, SID, |run| {
            let work = run.works.get_mut(id).unwrap();
            work.status = status;
            work.reason = Some("external prerequisite".into());
            work.reconciliation.required = true;
            Ok(())
        })
        .unwrap();
    }
    tick(shared, parent_turn_ended(shared) + 1).await;
    let wakes = wakes_with(shared, "recovery:");
    assert!(wakes.iter().any(|(id, _)| id == "recovery:repair"));
    assert!(
        !wakes
            .iter()
            .any(|(id, _)| id == "recovery:watch" || id == "recovery:blocked")
    );
    for id in ["watch", "blocked"] {
        let error = planner_workflow::begin_work(shared, SID, id)
            .await
            .unwrap_err();
        assert!(error.contains("reconciliation required"), "{error}");
    }
}

#[tokio::test]
async fn stale_dormant_recovery_is_hidden_without_hiding_changed_prerequisites() {
    use planner_workflow::Wake;

    let f = fixture(|_| {});
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    admit(shared, work("watch"));
    planner_workflow::mutate(shared, SID, |run| {
        let watching = run.works.get_mut("watch").unwrap();
        watching.status = WorkStatus::Watching;
        watching.reason = Some("waiting for external access".into());
        watching.reconciliation.required = true;
        run.wakes.insert(
            "recovery:watch".into(),
            Wake {
                work_id: "watch".into(),
                reason: "reconcile the adopted assignment".into(),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
    let now = parent_turn_ended(shared) + 3600;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, now);
    assert!(
        !wakes_with(shared, "heartbeat:").is_empty(),
        "stale recovery cannot displace an independent heartbeat"
    );
    planner_workflow::mutate(shared, SID, |run| {
        for (id, reason) in [
            (
                "observation:external-access",
                "external access is now available",
            ),
            ("release:round", "release has reached its next checkpoint"),
        ] {
            run.wakes.insert(
                id.into(),
                Wake {
                    work_id: "watch".into(),
                    reason: reason.into(),
                    ..Default::default()
                },
            );
        }
        Ok(())
    })
    .unwrap();
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(status["wakes"].get("recovery:watch").is_none());
    assert!(status["wakes"].get("observation:external-access").is_some());
    assert!(status["wakes"].get("release:round").is_some());
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(!run.wakes["recovery:watch"].acknowledged);
    assert!(run.works["watch"].reconciliation.required);
}

/// A host may reoffer an admitted assignment after adoption. It still needs
/// reconciliation, so it must raise recovery rather than attempt auto-admission.
#[tokio::test]
async fn reoffered_adopted_candidate_waits_for_reconcile_before_admission() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["repair"], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| capacity_host(cfg, script, 1, 5));
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    admit(
        shared,
        serde_json::from_value(candidate_json("repair")["work"].clone()).unwrap(),
    );
    planner_workflow::mutate(shared, SID, |run| {
        run.works
            .get_mut("work-repair")
            .unwrap()
            .reconciliation
            .required = true;
        Ok(())
    })
    .unwrap();
    let last = parent_turn_ended(shared);
    tick(shared, last + 30).await;
    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(!kory_router::planner_capacity::awaiting_reconciliation(&run, last + 61).is_empty());
    assert!(kory_router::planner_capacity::unheld_candidates(&run, (last + 61) * 1000).is_empty());
    deliver_all(shared);
    tick(shared, last + 200).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.capacity.auto_admit_runs, 0);
    assert!(run.works["work-repair"].reconciliation.required);
    assert_eq!(run.works.len(), 1);
    planner_workflow::mutate(shared, SID, |run| {
        // An older router may already have held the failed auto-admission.
        // Successful reconciliation must clear this prerequisite immediately.
        run.capacity.holds.insert(
            "work-repair".into(),
            kory_router::planner_capacity::Hold {
                plan_id: "work-repair".into(),
                reason: kory_router::planner_capacity::RECONCILIATION.into(),
                detail: "automatic admission required reconciliation".into(),
                expires_at_ms: (last + 2000) * 1000,
            },
        );
        run.works
            .get_mut("work-repair")
            .unwrap()
            .reconciliation
            .required = false;
        Ok(())
    })
    .unwrap();
    let mut run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        kory_router::planner_capacity::unheld_candidates(&run, (last + 200) * 1000).len(),
        1
    );
    assert!(kory_router::planner_capacity::awaiting_reconciliation(&run, last + 200).is_empty());
    run.capacity.holds.get_mut("work-repair").unwrap().reason = "dependency".into();
    assert!(kory_router::planner_capacity::unheld_candidates(&run, (last + 200) * 1000).is_empty());
    run.capacity.holds.get_mut("work-repair").unwrap().reason =
        kory_router::planner_capacity::RECONCILIATION.into();
    run.works.remove("work-repair");
    assert!(kory_router::planner_capacity::unheld_candidates(&run, (last + 200) * 1000).is_empty());
}

/// Live 2026-11-15: an adopted run's reconcile wake named 119 works, about 30
/// of them live; the rest were old records a newer work on the same plan had
/// already carried on. The parent dismissed the whole list as stale and left 48
/// of 50 slots empty for seven hours. A superseded record is not named; the host
/// is told which works need a reconcile; a reconcile refusal is labelled so.
#[tokio::test]
async fn a_reconcile_wake_names_only_works_no_sibling_has_carried_on() {
    let tmp = tempfile::tempdir().unwrap();
    let stdin = tmp.path().join("stdin.json");
    let script = host_script(&[], &stdin);
    let f = fixture(|cfg| capacity_host(cfg, script, 1, 5));
    let shared = &f.shared;
    authorize(shared);
    pin_parent(shared);
    let on = |id: &str, plan: &str| WorkSpec {
        plan_id: plan.into(),
        external_id: Some(plan.into()),
        ..work(id)
    };
    admit(shared, on("plan-a-old", "plan-a"));
    admit(shared, on("plan-a-new", "plan-a"));
    admit(shared, on("plan-b-sole", "plan-b"));
    planner_workflow::mutate(shared, SID, |run| {
        for id in ["plan-a-old", "plan-b-sole"] {
            let work = run.works.get_mut(id).unwrap();
            work.status = planner_workflow::WorkStatus::Interrupted;
            work.reconciliation.required = true;
        }
        run.works.get_mut("plan-a-new").unwrap().status = planner_workflow::WorkStatus::Finished;
        Ok(())
    })
    .unwrap();
    let last = parent_turn_ended(shared);
    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(
        wakes.len(),
        1,
        "the sole waiting work keeps the condition open"
    );
    let reason = &wakes[0].1.reason;
    assert!(reason.contains("plan-b-sole"), "{reason}");
    assert!(
        !reason.contains("plan-a-old"),
        "a record its sibling carried on is not waiting: {reason}"
    );
    let request = std::fs::read_to_string(&stdin).unwrap();
    assert!(
        request.contains("\"reconciliation_required\":true"),
        "the host is told which works need a reconcile: {request}"
    );
    // Negative control: with no sibling past admission, both are named.
    planner_workflow::mutate(shared, SID, |run| {
        run.works.get_mut("plan-a-new").unwrap().status = planner_workflow::WorkStatus::Admitted;
        Ok(())
    })
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let waiting = kory_router::planner_capacity::awaiting_reconciliation(&run, last + 61);
    assert!(waiting.contains(&"plan-a-old".to_string()), "{waiting:?}");
    assert!(waiting.contains(&"plan-b-sole".to_string()), "{waiting:?}");

    use kory_router::planner_capacity::start_refusal_reason;
    assert_eq!(
        start_refusal_reason(
            "parent reconciliation required: record current scope and preserved source with planner_workflow reconcile before resuming"
        ),
        "reconciliation"
    );
    assert_eq!(
        start_refusal_reason("unmet dependencies: plan-b"),
        "dependency"
    );
}

/// Live 2026-11-13: one capacity wake was delivered 47 times, still reading
/// "103 works" waiting while status had moved on, and its list counted
/// accepted custody work as runnable. A pending wake now follows the current
/// snapshot without a new wake or a changed count, and only work a slot could
/// take keeps the condition open.
#[tokio::test]
async fn a_pending_capacity_wake_follows_the_current_runnable_snapshot() {
    use kory_router::planner_capacity::{awaiting_reconciliation, custody_awaiting_reconciliation};
    use kory_router::planner_guard::{AuditSnapshot, Observation, ObservationState};
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&[], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| capacity_host(cfg, script, 100, 100_000));
    let shared = &f.shared;
    authorize(shared);
    let ids = [
        "runnable",
        "accepted",
        "paused",
        "blocked-dep",
        "ci-pending",
        "ci-failed",
    ];
    for (i, id) in ids.iter().enumerate() {
        admit(
            shared,
            WorkSpec {
                plan_id: format!("plan-{i}"),
                external_id: Some(format!("plan-{i}")),
                ..work(id)
            },
        );
    }
    let sha = "a".repeat(40);
    let last = parent_turn_ended(shared);
    planner_workflow::mutate(shared, SID, |run| {
        for id in ids {
            let work = run.works.get_mut(id).unwrap();
            work.status = planner_workflow::WorkStatus::Interrupted;
            work.reconciliation.required = true;
        }
        run.works.get_mut("accepted").unwrap().status = planner_workflow::WorkStatus::Accepted;
        run.works.get_mut("paused").unwrap().paused = true;
        run.works.get_mut("blocked-dep").unwrap().spec.dependencies = vec!["runnable".into()];
        for id in ["ci-pending", "ci-failed"] {
            run.works.get_mut(id).unwrap().handoff = Some(kory_router::delegate_hook::Handoff {
                kind: "waiting".into(),
                message: format!("own-branch build 1 running ci:{id}@{sha}"),
            });
            run.observations.insert(
                format!("ci:{id}"),
                Observation {
                    revision: sha.clone(),
                    reference: "build 1".into(),
                    state: if id == "ci-pending" {
                        ObservationState::Pending
                    } else {
                        ObservationState::Failed
                    },
                    evidence: String::new(),
                },
            );
        }
        run.capacity.audit = Some(AuditSnapshot {
            at_ms: (last + 61) * 1000,
            host_defects: None,
            ok: true,
            error: None,
            defects: Vec::new(),
            observed: ["ci:ci-pending".to_string(), "ci:ci-failed".to_string()].into(),
            completed_guides: None,
        });
        Ok(())
    })
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        awaiting_reconciliation(&run, last + 61),
        vec!["ci-failed".to_string(), "runnable".to_string()],
        "accepted, paused, dependency-blocked and fresh pending-CI work are not filler"
    );
    assert_eq!(
        custody_awaiting_reconciliation(&run),
        vec!["accepted".to_string()]
    );
    // Negative control: once the observation is stale, its wait is actionable again.
    assert!(awaiting_reconciliation(&run, last + 61 + 121).contains(&"ci-pending".to_string()));

    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1);
    let (wake_id, first) = wakes[0].clone();
    assert!(
        first.reason.contains("2 work(s) wait only"),
        "{}",
        first.reason
    );
    assert!(
        first.reason.contains("ci-failed, runnable"),
        "{}",
        first.reason
    );
    assert!(
        first.reason.contains("accepted work(s)"),
        "{}",
        first.reason
    );
    let counted = planner_workflow::load(shared, SID)
        .unwrap()
        .unwrap()
        .capacity
        .unfilled_wakes;

    // An identical snapshot coalesces into the same wake.
    tick(shared, last + 70).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1);
    assert_eq!((&wakes[0].0, &wakes[0].1.reason), (&wake_id, &first.reason));

    // Reconciling the runnable work changes the pending wake in place.
    planner_workflow::mutate(shared, SID, |run| {
        run.works
            .get_mut("runnable")
            .unwrap()
            .reconciliation
            .required = false;
        Ok(())
    })
    .unwrap();
    tick(shared, last + 80).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1, "a refresh is not a new wake");
    assert_eq!(wakes[0].0, wake_id);
    assert!(
        wakes[0].1.reason.contains("1 work(s) wait only"),
        "{}",
        wakes[0].1.reason
    );
    assert!(
        !wakes[0].1.reason.contains("runnable"),
        "{}",
        wakes[0].1.reason
    );
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        run.capacity.unfilled_wakes, counted,
        "a refresh does not count as another wake"
    );
}

#[tokio::test]
async fn busy_parent_capacity_clock_resets_when_all_candidates_are_held() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| capacity_host(cfg, script, 100, 100_000));
    let shared = &f.shared;
    authorize(shared);
    shared.with_session(SID, |s| s.prompt_activity = 1);
    let start = parent_turn_ended(shared);
    parent_tool_activity(shared, start);
    tick(shared, start).await;
    planner_workflow::mutate(shared, SID, |run| {
        kory_router::planner_capacity::record_hold(
            run,
            "plan-a",
            "dependency",
            "waiting for plan-b",
            (start + 10) * 1000,
        )?;
        Ok(())
    })
    .unwrap();
    parent_tool_activity(shared, start + 40);
    tick(shared, start + 40).await;
    planner_workflow::mutate(shared, SID, |run| {
        run.capacity.holds.clear();
        Ok(())
    })
    .unwrap();
    parent_tool_activity(shared, start + 61);
    tick(shared, start + 61).await;
    assert!(
        wakes_with(shared, "capacity:").is_empty(),
        "held time must not count as unfilled time"
    );
    parent_tool_activity(shared, start + 122);
    tick(shared, start + 122).await;
    assert_eq!(wakes_with(shared, "capacity:").len(), 1);
}

#[tokio::test]
async fn idle_parent_below_its_limit_gets_capacity_wakes_that_never_give_up() {
    let tmp = tempfile::tempdir().unwrap();
    let stdin_copy = tmp.path().join("host-stdin.json");
    let script = host_script(&["a", "b"], &stdin_copy);
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 3;
        capacity_host(cfg, script, 1_000, 1_000_000);
    });
    let shared = &fixture.shared;
    authorize(shared);
    let last = parent_turn_ended(shared);

    tick(shared, last + 30).await;
    assert!(
        wakes_with(shared, "capacity:").is_empty(),
        "not idle long enough"
    );
    let asked: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stdin_copy).unwrap()).unwrap();
    assert_eq!(asked["event"], "capacity");
    assert_eq!(asked["free"], 3);
    assert_eq!(asked["max"], 3);
    assert_eq!(asked["cwd"], json!(fixture.repo));

    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1);
    let reason = &wakes[0].1.reason;
    assert!(reason.contains("3 free"), "{reason}");
    assert!(
        reason.contains("1. work_id work-a (external_id EXT-a"),
        "{reason}"
    );
    assert!(
        reason.contains("2. work_id work-b (external_id EXT-b"),
        "{reason}"
    );
    assert!(reason.contains("`hold`"), "{reason}");
    assert!(reason.contains("Breadth is always permitted"), "{reason}");

    // An undelivered capacity wake is not doubled.
    tick(shared, last + 200).await;
    assert_eq!(wakes_with(shared, "capacity:").len(), 1);

    // The heartbeat yields to capacity wakes while candidates exist.
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    deliver_all(shared);
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 21 * 60);
    assert!(wakes_with(shared, "heartbeat:").is_empty());

    // Every wake_after_secs, with no give-up after any number of deliveries.
    let mut now = last + 200;
    for delivered in 1..=8 {
        now += 61;
        tick(shared, now).await;
        assert_eq!(wakes_with(shared, "capacity:").len(), delivered + 1);
        deliver_all(shared);
    }
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.capacity.unfilled_wakes, 9);
    assert!(
        run.works.is_empty(),
        "auto-admission is configured far away"
    );

    // Status and the census carry the same block.
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let capacity = &status["capacity"];
    assert_eq!(capacity["live"], 0);
    assert_eq!(capacity["max"], 3);
    assert_eq!(capacity["free"], 3);
    assert_eq!(capacity["host"]["ok"], true);
    assert_eq!(capacity["unheld"], json!(["work-a", "work-b"]));
    let census = kory_router::planner_wake::capacity_line(shared, &run);
    assert!(
        census.contains(
            "Capacity host candidates no hold covers, in order: work-a (EXT-a), work-b (EXT-b)."
        ),
        "{census}"
    );
}

#[tokio::test]
async fn unanswered_capacity_wakes_make_the_router_admit_and_start_exactly_the_free_slots() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a", "b", "c"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 2;
        capacity_host(cfg, script, 2, 1_000_000);
    });
    let shared = &fixture.shared;
    authorize(shared);
    pin_parent(shared);
    let last = parent_turn_ended(shared);

    tick(shared, last + 61).await;
    assert_eq!(wakes_with(shared, "capacity:").len(), 1);
    deliver_all(shared);
    tick(shared, last + 122).await;
    assert_eq!(wakes_with(shared, "capacity:").len(), 2);
    assert!(
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .works
            .is_empty()
    );
    deliver_all(shared);

    // Two capacity wakes went unanswered: the router fills the slots itself.
    tick(shared, last + 130).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works.keys().cloned().collect::<Vec<_>>(),
        vec!["work-a".to_string(), "work-b".to_string()],
        "exactly the free count, in host order"
    );
    for id in ["work-a", "work-b"] {
        let work = &run.works[id];
        assert!(run.receipts.contains_key(&format!("auto-admit:{id}:1")));
        assert!(work.attempt.is_some(), "{id} was started");
        let workspace = work
            .workspace
            .as_ref()
            .expect("allocated through the workspace path");
        assert_ne!(
            workspace.path,
            std::fs::canonicalize(&fixture.repo).unwrap()
        );
        assert_eq!(
            work.spec.external_id.as_deref(),
            Some(&*format!("EXT-{}", &id[5..]))
        );
    }
    let jobs = shared.background_delegates.lock().unwrap();
    assert_eq!(jobs.values().filter(|j| j.planner).count(), 2);
    drop(jobs);
    let auto = run.capacity.last_auto_admission.as_ref().unwrap();
    assert_eq!(auto.admitted, vec!["work-a", "work-b"]);
    assert_eq!(auto.free, 2);
    let notice = &run.wakes["auto-admit:1"].reason;
    assert!(
        notice.contains(
            "router admitted work-a, work-b to fill 2 free slots; review them as normal."
        ),
        "{notice}"
    );
    assert_eq!(run.capacity.unfilled_wakes, 0);
}

#[tokio::test]
async fn adopted_custody_recovery_does_not_starve_independent_capacity_wakes() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["independent"], &tmp.path().join("stdin.json"));
    let f = fixture(|cfg| capacity_host(cfg, script, 1_000, 1_000_000));
    admit(&f.shared, work("recovery"));
    // An admitted assignment restored from an older run can need reconciliation
    // even before its first attempt; tick must queue its wake and still fill slots.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .get_mut("recovery")
            .unwrap()
            .reconciliation
            .required = true;
        Ok(())
    })
    .unwrap();
    let last = parent_turn_ended(&f.shared);
    tick(&f.shared, last + 61).await;
    assert_eq!(wakes_with(&f.shared, "recovery:").len(), 1);
    assert_eq!(wakes_with(&f.shared, "capacity:").len(), 1);
    deliver_all(&f.shared);
    tick(&f.shared, last + 122).await;
    assert_eq!(wakes_with(&f.shared, "capacity:").len(), 2);
    assert_eq!(wakes_with(&f.shared, "recovery:").len(), 1);
    assert!(
        planner_workflow::begin_work(&f.shared, SID, "recovery")
            .await
            .unwrap_err()
            .contains("reconciliation required")
    );
}

#[tokio::test]
async fn adopted_custody_auto_admits_work_on_the_same_files_but_keeps_dependency_gates() {
    // Works never own files: a candidate naming the recovery work's file is admitted.
    let mut independent = candidate_json("independent");
    independent["work"]["owned_paths"] = json!(["independent"]);
    let mut conflict = candidate_json("conflict");
    conflict["work"]["owned_paths"] = json!(["shared/file.rs"]);
    let mut dependent = candidate_json("dependent");
    dependent["work"]["dependencies"] = json!(["recovery"]);
    let reply = json!({"candidates":[conflict, dependent, independent]});
    let f = fixture(|cfg| {
        cfg.delegation.max_concurrent = 4;
        capacity_host(
            cfg,
            format!("cat >/dev/null; printf '%s' '{reply}'"),
            1_000,
            300,
        );
    });
    admit(&f.shared, work("recovery"));
    pin_parent(&f.shared);
    let (identity, _, _, _) = planner_workflow::begin_work(&f.shared, SID, "recovery")
        .await
        .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &identity, None, "stopped".into(), false)
        .unwrap();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .get_mut("recovery")
            .unwrap()
            .reconciliation
            .required = true;
        Ok(())
    })
    .unwrap();
    let last = parent_turn_ended(&f.shared);
    tick(&f.shared, last + 301).await;
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let admitted = &run.capacity.last_auto_admission.as_ref().unwrap().admitted;
    assert_eq!(admitted.len(), 2, "{admitted:?}");
    assert!(admitted.iter().any(|w| w == "work-independent"));
    assert!(admitted.iter().any(|w| w == "work-conflict"));
    assert!(run.works["work-independent"].attempt.is_some());
    assert!(run.works["work-conflict"].attempt.is_some());
    assert!(run.works["work-dependent"].attempt.is_none());
    assert_eq!(
        run.works["recovery"].attempt.as_ref().unwrap().id,
        identity.attempt_id
    );
    assert!(run.works["recovery"].reconciliation.required);
    assert_eq!(run.capacity.holds["plan-dependent"].reason, "dependency");
    assert_eq!(wakes_with(&f.shared, "recovery:recovery").len(), 1);
}

#[tokio::test]
async fn a_parent_idle_past_the_limit_is_auto_admitted_without_wakes() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 2;
        capacity_host(cfg, script, 1_000, 300);
    });
    let shared = &fixture.shared;
    authorize(shared);
    pin_parent(shared);
    let last = parent_turn_ended(shared);
    tick(shared, last + 301).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.works.keys().collect::<Vec<_>>(), vec!["work-a"]);
    assert!(run.wakes.contains_key("auto-admit:1"));
}

#[tokio::test]
async fn only_three_hold_reasons_keep_a_candidate_out_and_holds_expire() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a", "b"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 3;
        capacity_host(cfg, script, 1_000, 1_000_000);
    });
    let shared = &fixture.shared;
    authorize(shared);
    let hold = |key: &str, plan_id: &str, reason: &str, detail: &str| {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Hold {
                key: key.into(),
                plan_id: plan_id.into(),
                reason: reason.into(),
                detail: detail.into(),
            },
        )
    };
    let error = hold("h0", "plan-a", "waiting-for-review", "later")
        .await
        .unwrap_err();
    for reason in ["source-conflict", "dependency", "disk-floor", "not allowed"] {
        assert!(error.contains(reason), "{error}");
    }
    let error = hold("h1", "plan-a", "source-conflict", "touches the same files")
        .await
        .unwrap_err();
    assert!(error.contains("live work_id"), "{error}");
    let error = hold("h2", "plan-a", "disk-floor", "low").await.unwrap_err();
    assert!(error.contains("free bytes"), "{error}");
    hold("h3", "plan-a", "disk-floor", "free 1073741824 bytes")
        .await
        .unwrap();
    // A known production failure under repair is declared with the production SHA and its evidence.
    let error = hold("hp0", "production", "production-failure", "it broke")
        .await
        .unwrap_err();
    assert!(error.contains("production SHA"), "{error}");
    hold(
        "hp1",
        "production",
        "production-failure",
        "production 05290d4f897f FULL FAIL in Docs/Plans/data/implementation/round-i.md",
    )
    .await
    .unwrap();

    let last = parent_turn_ended(shared);
    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "capacity:");
    assert_eq!(wakes.len(), 1);
    assert!(
        !wakes[0].1.reason.contains("work-a"),
        "held: {}",
        wakes[0].1.reason
    );
    assert!(wakes[0].1.reason.contains("work-b"));
    deliver_all(shared);

    // With every candidate held the parent gets no capacity wake, and the
    // 20-minute heartbeat re-checks the blockers instead.
    hold("h4", "plan-b", "dependency", "waits for plan-a")
        .await
        .unwrap();
    let last = parent_turn_ended(shared);
    tick(shared, last + 61).await;
    assert_eq!(wakes_with(shared, "capacity:").len(), 1);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 21 * 60);
    assert_eq!(wakes_with(shared, "heartbeat:").len(), 1);

    // Holds expire after 30 minutes.
    let now_ms = chrono::Utc::now().timestamp_millis();
    assert!(kory_router::planner_capacity::unheld_candidates(&run, now_ms).is_empty());
    let later: Vec<_> =
        kory_router::planner_capacity::unheld_candidates(&run, now_ms + 31 * 60 * 1000)
            .into_iter()
            .map(|c| c.work.work_id)
            .collect();
    assert_eq!(later, vec!["work-a", "work-b"]);
}

#[tokio::test]
async fn a_failed_host_is_unknown_never_no_work() {
    for (script, expected) in [
        ("cat >/dev/null; echo boom >&2; exit 3", "boom"),
        ("cat >/dev/null; printf 'not json'", "invalid JSON"),
    ] {
        let fixture = fixture(|cfg| {
            cfg.delegation.max_concurrent = 2;
            capacity_host(cfg, script.into(), 1, 1);
        });
        let shared = &fixture.shared;
        authorize(shared);
        pin_parent(shared);
        let last = parent_turn_ended(shared);
        let mut now = last;
        for _ in 0..3 {
            now += 61;
            tick(shared, now).await;
            deliver_all(shared);
        }
        let wakes = wakes_with(shared, "capacity:");
        assert_eq!(wakes.len(), 3, "an unknown answer keeps waking the parent");
        assert!(wakes.iter().all(|(_, w)| w.reason.contains("UNAVAILABLE")
            && w.reason.contains(expected)
            && w.reason.contains("not \"no work\"")));
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        assert!(
            run.works.is_empty(),
            "nothing is auto-admitted from an unknown answer"
        );
        assert!(!run.capacity.host.as_ref().unwrap().ok);
        let error = planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Complete {
                key: format!("complete-{expected}"),
                queue_evidence: "queue-census.md".into(),
            },
        )
        .await
        .unwrap_err();
        assert!(error.contains("capacity host is unavailable"), "{error}");
        assert!(error.contains(expected), "{error}");
    }
}

#[tokio::test]
async fn completion_is_refused_while_an_unheld_candidate_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| capacity_host(cfg, script, 1_000, 1_000_000));
    let shared = &fixture.shared;
    authorize(shared);
    let complete = |key: &'static str| {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Complete {
                key: key.into(),
                queue_evidence: "queue-census.md".into(),
            },
        )
    };
    let error = complete("complete-1").await.unwrap_err();
    assert!(error.contains("work-a (EXT-a)"), "{error}");
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Hold {
            key: "hold-a".into(),
            plan_id: "plan-a".into(),
            reason: "dependency".into(),
            detail: "plan-z must land first".into(),
        },
    )
    .await
    .unwrap();
    complete("complete-2").await.unwrap();
    assert_eq!(
        planner_workflow::load(shared, SID).unwrap().unwrap().status,
        RunStatus::Complete
    );
}

#[tokio::test]
async fn completion_lists_unfinished_works() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    let error = planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Complete {
            key: "complete".into(),
            queue_evidence: "queue-census.md".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("work-1 (Admitted)"), "{error}");
}

/// Wait for a background attempt to end (the test agent cannot serve it).
async fn attempt_settled(shared: &Arc<Shared>, work_id: &str) {
    for _ in 0..200 {
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        let work = &run.works[work_id];
        let pending_job = shared
            .background_delegates
            .lock()
            .unwrap()
            .values()
            .any(|job| job.parent_sid == SID && job.planner && job.result.is_none());
        if !pending_job
            && work.status == WorkStatus::Interrupted
            && work.attempt.as_ref().is_some_and(|a| a.ended)
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("attempt of {work_id} never ended");
}

#[tokio::test(flavor = "multi_thread")]
async fn unchanged_worker_failures_suspend_retries_without_stopping_other_work() {
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 2);
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    admit(shared, work("asks-parent"));
    pin_parent(shared);
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::attempt_ended(
        shared,
        SID,
        &identity,
        None,
        "stopped to wait".into(),
        false,
    )
    .unwrap();
    // A handoff that asks the parent for something is the parent's to answer.
    let (asks, _, _, _) = planner_workflow::begin_work(shared, SID, "asks-parent")
        .await
        .unwrap();
    planner_workflow::record_handoff(
        shared,
        SID,
        &asks,
        kory_router::delegate_hook::Handoff {
            kind: "lease_requested".into(),
            message: "need the unity lease".into(),
        },
    )
    .unwrap();
    planner_workflow::attempt_ended(shared, SID, &asks, None, "handed off".into(), false).unwrap();

    let resumes = |id: &str| {
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .resumes
            .get(id)
            .cloned()
    };
    let mut now = chrono::Utc::now().timestamp() + 10_000;
    let mut previous_attempt = identity.attempt_id.clone();
    for (round, delay) in [30, 120].into_iter().enumerate() {
        planner_workflow::mutate(shared, SID, |run| {
            run.works.get_mut("work-1").unwrap().reason = Some("unchanged host refusal".into());
            Ok(())
        })
        .unwrap();
        tick(shared, now).await;
        let state = resumes("work-1").unwrap();
        assert_eq!(state.count, round as u32);
        assert_eq!(state.due_at, Some(now + delay), "backoff step {round}");
        tick(shared, now + delay - 1).await;
        assert_eq!(
            resumes("work-1").unwrap().count,
            round as u32,
            "not before its backoff"
        );
        tick(shared, now + delay).await;
        assert_eq!(resumes("work-1").unwrap().count, round as u32 + 1);
        // The resumption is a fresh attempt on the same work and workspace.
        attempt_settled(shared, "work-1").await;
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        let attempt = run.works["work-1"].attempt.as_ref().unwrap().id.clone();
        assert_ne!(attempt, previous_attempt);
        previous_attempt = attempt;
        now += delay + 1;
    }
    planner_workflow::mutate(shared, SID, |run| {
        run.works.get_mut("work-1").unwrap().reason = Some("unchanged host refusal".into());
        Ok(())
    })
    .unwrap();
    tick(shared, now).await;
    let blocked = resumes("work-1").unwrap();
    assert_eq!(blocked.same_failure_count, 3);
    assert!(blocked.suspended.is_some());
    assert_eq!(blocked.count, 2);
    for later in [300, 3_000, 30_000] {
        tick(shared, now + later).await;
    }
    assert_eq!(resumes("work-1").unwrap().count, 2);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(run.wakes.contains_key("recovery:work-1"));
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.works["work-1"].status, WorkStatus::Interrupted);
    assert!(run.works["work-1"].finish.is_none());
    assert!(resumes("asks-parent").is_none());
    assert_eq!(
        planner_workflow::load(shared, SID).unwrap().unwrap().works["asks-parent"]
            .attempt
            .as_ref()
            .unwrap()
            .id,
        asks.attempt_id
    );
}

/// A worker parked on its own exact build is waiting, not failing. When the observer cannot read that build (an
/// Unknown or older-revision observation), the worker is resumed with backoff but never suspended
/// (2026-11-09: engraver-release-v2 and r9409 were suspended while their full builds 9433/9435 ran).
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_parked_on_its_own_unobserved_build_is_never_suspended() {
    use kory_router::planner_guard::{Observation, ObservationState};
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 2);
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    pin_parent(shared);
    let revision = "5daa9247ff9f60be1913e5a388027e6566cb4cd2";
    let park = |shared: &std::sync::Arc<kory_router::session::Shared>, round| {
        planner_workflow::mutate(shared, SID, |run| {
            run.observations.insert(
                "ci:work-1".into(),
                Observation {
                    revision: if round < 3 { "older-build" } else { revision }.into(),
                    reference: "wip/work-1".into(),
                    state: if round < 3 {
                        ObservationState::Failed
                    } else {
                        ObservationState::Unknown
                    },
                    evidence: "read failed".into(),
                },
            );
            Ok(())
        })
        .unwrap();
    };
    let mut now = chrono::Utc::now().timestamp() + 10_000;
    for round in 0..5 {
        let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
            .await
            .unwrap();
        planner_workflow::record_handoff(
            shared,
            SID,
            &identity,
            kory_router::delegate_hook::Handoff {
                kind: "waiting".into(),
                message: format!("full build running: ci:work-1@{revision}"),
            },
        )
        .unwrap();
        planner_workflow::attempt_ended(shared, SID, &identity, None, "waiting".into(), false)
            .unwrap();
        park(shared, round);
        tick(shared, now).await;
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        let state = run.capacity.resumes.get("work-1").cloned().unwrap();
        assert!(
            state.suspended.is_none(),
            "suspended while parked on its own build: {state:?}"
        );
        assert_eq!(
            state.same_failure_count, 1,
            "a parked wait counted as a repeated failure"
        );
        assert!(!run.wakes.contains_key("recovery:work-1"));
        now += 100_000;
        tick(shared, now).await;
        attempt_settled(shared, "work-1").await;
    }
}

#[tokio::test]
async fn a_waiting_build_rearms_repeat_suspension_only_without_its_terminal_result() {
    use kory_router::planner_guard::{Observation, ObservationState};
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    let revision = "5daa9247ff9f60be1913e5a388027e6566cb4cd2";
    planner_workflow::record_handoff(
        shared,
        SID,
        &identity,
        kory_router::delegate_hook::Handoff {
            kind: "waiting".into(),
            message: format!("own build running ci:work-1@{revision}"),
        },
    )
    .unwrap();
    planner_workflow::attempt_ended(shared, SID, &identity, None, "waiting".into(), false).unwrap();
    let now = chrono::Utc::now().timestamp() + 10_000;
    tick(shared, now).await;
    // Replay persisted suspension from three normal waits while the audit still
    // named an older build. No model is pinned, so ticks only schedule recovery.
    for (observed_revision, verdict, should_resume) in [
        ("older-build", ObservationState::Failed, true),
        ("older-build", ObservationState::Passed, true),
        (revision, ObservationState::Unknown, true),
        (revision, ObservationState::Pending, true),
        (revision, ObservationState::Failed, false),
        (revision, ObservationState::Passed, false),
    ] {
        planner_workflow::mutate(shared, SID, |run| {
            run.capacity.audit = Some(kory_router::planner_guard::AuditSnapshot {
                host_defects: None,
                at_ms: now * 1000,
                ok: true,
                error: None,
                defects: vec![],
                observed: ["ci:work-1".into()].into(),
                completed_guides: None,
            });
            run.observations.insert(
                "ci:work-1".into(),
                Observation {
                    revision: observed_revision.into(),
                    reference: "wip/work-1".into(),
                    state: verdict,
                    evidence: "fixture build result".into(),
                },
            );
            let state = run.capacity.resumes.get_mut("work-1").unwrap();
            state.same_failure_count = 3;
            state.suspended = Some("3 consecutive unchanged failures".into());
            state.due_at = None;
            run.wakes.insert(
                "recovery:work-1".into(),
                planner_workflow::Wake {
                    work_id: "work-1".into(),
                    ..Default::default()
                },
            );
            Ok(())
        })
        .unwrap();
        tick(shared, now + 1).await;
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        let state = &run.capacity.resumes["work-1"];
        assert_eq!(state.suspended.is_none(), should_resume);
        assert_eq!(state.due_at.is_some(), should_resume);
        assert_eq!(run.wakes["recovery:work-1"].acknowledged, should_resume);
        assert!(run.works["work-1"].artifact.is_none());
        assert!(run.works["work-1"].finish.is_none());
    }
}

#[tokio::test]
async fn an_idle_parent_with_a_release_in_flight_is_woken() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    let mut release = work("release-1");
    release.plan_id = "release".into();
    admit(shared, release);
    planner_workflow::begin_work(shared, SID, "release-1")
        .await
        .unwrap();
    let last = parent_turn_ended(shared);
    tick(shared, last + 59).await;
    assert!(wakes_with(shared, "inflight:").is_empty());
    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "inflight:");
    assert_eq!(wakes.len(), 1);
    assert!(
        wakes[0].1.reason.contains("release-1"),
        "{}",
        wakes[0].1.reason
    );
    assert!(wakes[0].1.reason.contains("smokescreen"));
    deliver_all(shared);
    tick(shared, last + 200).await;
    assert_eq!(
        wakes_with(shared, "inflight:").len(),
        1,
        "spaced by inflight_wake_secs"
    );
    tick(shared, last + 361).await;
    assert_eq!(wakes_with(shared, "inflight:").len(), 2);
}

#[tokio::test]
async fn a_workspace_refusal_during_auto_admission_becomes_a_recorded_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 2;
        capacity_host(cfg, script, 1_000, 300);
        cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "cat >/dev/null; echo 'disk floor: 1048576 bytes free' >&2; exit 1".into(),
            ],
            timeout_ms: 5_000,
        });
    });
    let shared = &fixture.shared;
    authorize(shared);
    pin_parent(shared);
    let last = parent_turn_ended(shared);
    tick(shared, last + 301).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let hold = &run.capacity.holds["plan-a"];
    assert_eq!(hold.reason, "disk-floor");
    assert!(
        hold.detail.contains("1048576 bytes free"),
        "{}",
        hold.detail
    );
    let notice = &run.wakes["auto-admit:1"].reason;
    assert!(
        notice.contains("Not started (recorded as holds): work-a (disk-floor"),
        "{notice}"
    );
    // The held candidate is no longer counted as unfilled work.
    let now_ms = (last + 302) * 1000;
    assert!(kory_router::planner_capacity::unheld_candidates(&run, now_ms).is_empty());
    assert!(
        !kory_router::planner_capacity::unheld_candidates(&run, now_ms + 31 * 60 * 1000).is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_follow_up_resumption_falls_back_to_a_fresh_attempt() {
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 2);
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    pin_parent(shared);
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    shared.live_delegates.lock().unwrap().insert(
        "d-1".into(),
        kory_router::session::LiveDelegate {
            resume_args: None,
            parent_sid: SID.into(),
            process_key: kory_router::downstream::ProcessKey("key-1".into()),
            downstream_sid: "down-1".into(),
            candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
            capture: Arc::default(),
            sub_sid: "sub-1".into(),
            lifecycle: None,
            worker_id: "w-1".into(),
            planner: Some(identity.clone()),
            worker_token: None,
            turns: 1,
        },
    );
    planner_workflow::attempt_ended(
        shared,
        SID,
        &identity,
        Some("d-1".into()),
        "stopped".into(),
        false,
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp() + 10_000;
    tick(shared, now).await;
    tick(shared, now + 30).await;
    let state = planner_workflow::load(shared, SID)
        .unwrap()
        .unwrap()
        .capacity
        .resumes["work-1"]
        .clone();
    assert_eq!(
        state.followup,
        Some(("d-1".to_string(), 1)),
        "first resumption follows up"
    );
    attempt_settled(shared, "work-1").await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works["work-1"].attempt.as_ref().unwrap().id,
        identity.attempt_id
    );

    // That follow-up completed no turn, so the next resumption is a fresh attempt.
    tick(shared, now + 31).await;
    tick(shared, now + 31 + 120).await;
    attempt_settled(shared, "work-1").await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_ne!(
        run.works["work-1"].attempt.as_ref().unwrap().id,
        identity.attempt_id
    );
    assert_eq!(run.capacity.resumes["work-1"].count, 2);
}

#[tokio::test]
async fn a_missing_workspace_is_reconciled_before_any_model_attempt() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    pin_parent(shared);
    let (identity, workspace, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::attempt_ended(shared, SID, &identity, None, "stopped".into(), false).unwrap();
    let preserved = workspace.path.with_extension("preserved");
    std::fs::rename(&workspace.path, &preserved).unwrap();
    let error = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap_err();
    assert!(error.contains("workspace unavailable"), "{error}");
    let now = chrono::Utc::now().timestamp() + 10_000;
    tick(shared, now).await;
    tick(shared, now + 600).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works["work-1"].attempt.as_ref().unwrap().id,
        identity.attempt_id
    );
    assert_eq!(run.capacity.resumes["work-1"].count, 0);
    assert!(
        run.capacity.resumes["work-1"]
            .suspended
            .as_ref()
            .unwrap()
            .contains("workspace unavailable")
    );
    assert_eq!(
        run.wakes
            .keys()
            .filter(|id| id.starts_with("recovery:"))
            .count(),
        1
    );
    std::fs::rename(&preserved, &workspace.path).unwrap();
    tick(shared, now + 601).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(run.capacity.resumes["work-1"].suspended.is_none());
    assert_eq!(run.capacity.resumes["work-1"].due_at, Some(now + 631));
    assert!(run.wakes["recovery:work-1"].acknowledged);
}

#[tokio::test]
async fn accepted_artifacts_survive_interruption_and_exact_packet_replay() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    let revision = finished_work(shared).await;
    planner_workflow::mutate(shared, SID, |run| {
        let work = run.works.get_mut("work-1").unwrap();
        work.status = WorkStatus::Interrupted;
        work.finish = None;
        work.attempt.as_mut().unwrap().ended = true;
        Ok(())
    })
    .unwrap();
    let (identity, _, _, instructions) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    assert!(instructions.contains("finish-work"), "{instructions}");
    let packet = planner_workflow::load(shared, SID).unwrap().unwrap().works["work-1"]
        .artifact
        .clone()
        .unwrap();
    planner_workflow::operate(
        shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "reconnected-artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: packet.clone(),
        },
    )
    .await
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.works["work-1"].status, WorkStatus::Accepted);
    assert!(run.works["work-1"].review.as_ref().unwrap().accepted);
    planner_workflow::operate(
        shared,
        SID,
        Some(&identity),
        Operation::Finished {
            key: "reconnected-finish".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            receipt: receipt(&revision, "remote"),
        },
    )
    .await
    .unwrap();
    // Reusing a SHA does not excuse changed evidence from independent review.
    let mut changed = packet;
    changed.evidence.push("different-check-log.txt".into());
    planner_workflow::operate(
        shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "changed-evidence".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: changed,
        },
    )
    .await
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.works["work-1"].status, WorkStatus::ReviewPending);
    assert!(run.works["work-1"].review.is_none());
    assert!(run.works["work-1"].finish.is_none());
}

#[tokio::test]
async fn targeted_status_keeps_worker_visibility_and_reports_outstanding_integration() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    finished_work(shared).await;
    admit(shared, work("work-2"));
    let query = |id: &str| Operation::Status {
        works_only: false,
        offset: 0,
        work_id: Some(id.into()),
    };
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(shared, SID, None, query("work-1"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status["works"].as_array().unwrap().len(), 1);
    assert_eq!(status["works"][0]["work_id"], "work-1");
    assert_eq!(status["progress"]["awaiting_integration"], 1);
    assert_eq!(status["progress"]["integrated"], 0);
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-2")
        .await
        .unwrap();
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(shared, SID, Some(&identity), query("work-1"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(status["works"].as_array().unwrap().is_empty());

    // A census must enumerate later works without paging through unrelated run
    // history. Reuse this workflow fixture and the real status boundary.
    for n in 3..=40 {
        admit(shared, work(&format!("work-{n}")));
    }
    planner_workflow::mutate(shared, SID, |run| {
        for work in run.works.values_mut() {
            let mut prior = work.spec.clone();
            prior.scope = "historical assignment ".repeat(5_000);
            work.reconciliation.prior_specs.push(prior);
        }
        Ok(())
    })
    .unwrap();
    let expected: std::collections::BTreeSet<_> = (1..=40).map(|n| format!("work-{n}")).collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut offset = 0;
    loop {
        let query = serde_json::from_value(serde_json::json!({
            "action": "status", "works_only": true, "offset": offset
        }))
        .unwrap();
        let page: serde_json::Value = serde_json::from_str(
            &planner_workflow::operate(shared, SID, None, query)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            page.to_string().len() < 13_000,
            "census must fit the tool-result allowance despite accumulated work history"
        );
        assert_eq!(page["matched_works"], expected.len());
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        let persisted = planner_workflow::persisted_work_census(
            run.revision,
            serde_json::to_value(&run).unwrap(),
            offset as usize,
        )
        .unwrap();
        assert_eq!(persisted["works"], page["works"]);
        assert_eq!(persisted["membership"], page["membership"]);
        assert_eq!(persisted["owner"], serde_json::to_value(run.owner).unwrap());
        for field in ["inputs", "wakes", "capacity", "releases", "checkpoint"] {
            assert!(
                page.get(field).is_none(),
                "work census repeated {field} history"
            );
        }
        for row in page["works"].as_array().unwrap() {
            assert!(seen.insert(row["work_id"].as_str().unwrap().to_string()));
        }
        let Some(next) = page["next_offset"].as_u64() else {
            break;
        };
        assert!(next > offset && next < expected.len() as u64);
        offset = next;
    }
    assert_eq!(seen, expected);
    let restricted: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            shared,
            SID,
            Some(&identity),
            Operation::Status {
                offset: 0,
                work_id: None,
                works_only: true,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(restricted["matched_works"], 1);
    assert_eq!(restricted["works"][0]["work_id"], "work-2");
    assert!(restricted["next_offset"].is_null());
    assert!(restricted.to_string().len() < 13_000);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let denied = planner_workflow::work_census(&run, 0, Some("work-1"), Some("work-2")).unwrap();
    assert_eq!(denied["matched_works"], 0);
    assert!(denied["works"].as_array().unwrap().is_empty());
    assert!(denied["next_offset"].is_null());
    let exhausted = planner_workflow::work_census(&run, 40, None, None).unwrap();
    assert!(exhausted["works"].as_array().unwrap().is_empty());
    assert!(exhausted["next_offset"].is_null());
    let mut long_ids = run.clone();
    for work in long_ids.works.values_mut() {
        work.child_id = "é".repeat(1_000);
    }
    let bounded = planner_workflow::work_census(&long_ids, 0, None, None).unwrap();
    assert!(bounded["works"].as_array().unwrap().len() < 32);
    assert!(bounded.to_string().len() < 13_000);
    long_ids.works.get_mut("work-1").unwrap().child_id = "é".repeat(12_000);
    assert!(planner_workflow::work_census(&long_ids, 0, None, None).is_err());
}

// ---------------------------------------------------------------------------
#[tokio::test]
async fn source_dependencies_can_start_before_deployment_but_not_before_acceptance() {
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut dependent = work("dependent");
    dependent
        .ready_dependencies
        .insert("work-1".into(), revision);
    admit(&f.shared, dependent);
    let (identity, _, _, _) = planner_workflow::begin_work(&f.shared, SID, "dependent")
        .await
        .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &identity, None, "stopped".into(), false)
        .unwrap();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .get_mut("work-1")
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .accepted = false;
        Ok(())
    })
    .unwrap();
    assert!(
        planner_workflow::begin_followup(&f.shared, SID, &identity)
            .unwrap_err()
            .contains("source dependency")
    );
    assert!(
        planner_workflow::begin_work(&f.shared, SID, "dependent")
            .await
            .unwrap_err()
            .contains("source dependency")
    );
    admit(&f.shared, work("independent"));
    planner_workflow::begin_work(&f.shared, SID, "independent")
        .await
        .unwrap();
}

/// Works never own files: two live works that both name the same file, a
/// migration directory and a submodule pointer in a legacy `owned_paths` key
/// are both admitted and started, and the key is not kept in the saved spec.
#[tokio::test]
async fn works_never_own_files() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    for id in ["first", "second"] {
        let mut spec = serde_json::to_value(work(id)).unwrap();
        spec["owned_paths"] = json!([
            "Smokescreen/AppHost.cs",
            "TuneWeb/Server/Migrations",
            "inzania-engine"
        ]);
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Admit {
                key: format!("admit-{id}"),
                work: serde_json::from_value(spec).unwrap(),
            },
        )
        .await
        .unwrap();
        planner_workflow::begin_work(&f.shared, SID, id)
            .await
            .unwrap();
    }
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let saved = serde_json::to_value(&run.works["second"].spec).unwrap();
    assert!(saved.get("owned_paths").is_none());
}

/// A repair hold lifts on its candidate's staging pass, and the ledger retires every receipt of
/// that hold in the same revision. No agent, and no later reminder, is needed to clear it; an
/// unrelated hold stays in force. (Chordzy, 2026-11-01: a hold lifted on 10-31 stayed in force.)
#[tokio::test]
async fn a_staging_pass_retires_the_repair_hold_its_selection_bound() {
    use kory_router::planner_input;
    use kory_router::planner_release::{self, Checkpoint, Release, Stage};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let receipt = |text: &str| planner_workflow::InputReceipt {
        origin: "agent".into(),
        replayed_from: None,
        text: text.into(),
        attachments: vec![],
        owner: None,
        acknowledged: true,
        delivered_to: Default::default(),
    };
    for id in [
        "repair-hold:resize:2026-11-01",
        "repair-hold:resize:2026-11-01:v2",
        "repair-hold:other:2026-11-01",
    ] {
        run.inputs.insert(id.into(), receipt("Repair hold"));
    }
    let checkpoint = |stage, key: &str| Checkpoint {
        stage,
        revision: revision.clone(),
        works: BTreeMap::new(),
        replaces: None,
        evidence: BTreeMap::from([(key.into(), "preserved-evidence.md".into())]),
    };
    let mut selected = checkpoint(Stage::Selected, "selection");
    selected.works.insert("work-1".into(), revision.clone());
    selected.evidence.insert(
        "repair-hold".into(),
        "repair-hold:resize:2026-11-01:v2".into(),
    );
    run.releases.insert(
        "held".into(),
        Release {
            candidate: revision.clone(),
            works: selected.works.clone(),
            checkpoints: vec![
                selected,
                checkpoint(Stage::CandidatePassed, "candidate-build"),
                checkpoint(Stage::StagingDeployed, "staging-rollout"),
            ],
            superseded_by: None,
        },
    );
    planner_release::record(
        &mut run,
        "held",
        &checkpoint(Stage::StagingPassed, "staging-smoke"),
    )
    .unwrap();
    for id in [
        "repair-hold:resize:2026-11-01",
        "repair-hold:resize:2026-11-01:v2",
    ] {
        let retired = planner_input::withdrawal(&run, id).expect("lifted hold stayed in force");
        assert!(
            retired
                .reason
                .contains("release held recorded STAGING FULL PASS")
        );
    }
    assert!(planner_input::withdrawal(&run, "repair-hold:other:2026-11-01").is_none());
}

#[tokio::test]
async fn release_checkpoints_keep_every_gate_and_the_two_release_lanes() {
    use kory_router::planner_release::{self, Checkpoint, Stage};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    // A host-verified proof wait retains finished source, not guide completion.
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Disposition {
            key: "proof-wait".into(),
            work_id: "work-1".into(),
            status: WorkStatus::Watching,
            reason: "future population and operator gates remain owed".into(),
        },
    )
    .await
    .unwrap();
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let checkpoint = |stage, key: &str| Checkpoint {
        stage,
        revision: revision.clone(),
        works: BTreeMap::new(),
        replaces: None,
        evidence: BTreeMap::from([(key.into(), "preserved-evidence.md".into())]),
    };
    let mut selected = checkpoint(Stage::Selected, "selection");
    selected.works.insert("work-1".into(), revision.clone());
    for control in [
        "unaccepted",
        "artifact-revision",
        "finish-revision",
        "review-revision",
        "unfinished",
        "running",
        "unqualified",
        "unresolved",
        "custody",
        "reason",
        "blocked",
    ] {
        let mut invalid = run.clone();
        let source = invalid.works.get_mut("work-1").unwrap();
        match control {
            "unaccepted" => source.review.as_mut().unwrap().accepted = false,
            "artifact-revision" => source.artifact.as_mut().unwrap().revision = "wrong".into(),
            "finish-revision" => source.finish.as_mut().unwrap().revision = "wrong".into(),
            "review-revision" => source.review.as_mut().unwrap().revision = "wrong".into(),
            "unfinished" => source.finish = None,
            "running" => source.attempt.as_mut().unwrap().ended = false,
            "unqualified" => source.spec.required_checks.push("qualification".into()),
            "unresolved" => source
                .artifact
                .as_mut()
                .unwrap()
                .unresolved
                .push("owed coding".into()),
            "custody" => source.workspace = None,
            "reason" => source.reason = None,
            "blocked" => source.status = WorkStatus::Blocked,
            _ => unreachable!(),
        }
        assert!(
            planner_release::record(&mut invalid, "invalid", &selected).is_err(),
            "{control}"
        );
    }
    let before = run.works["work-1"].clone();
    run.works
        .get_mut("work-1")
        .unwrap()
        .spec
        .ready_dependencies
        .insert("missing-source".into(), revision.clone());
    assert!(
        planner_release::record(&mut run, "round-1", &selected)
            .unwrap_err()
            .contains("source dependency")
    );
    run.works
        .get_mut("work-1")
        .unwrap()
        .spec
        .ready_dependencies
        .clear();
    planner_release::record(&mut run, "round-1", &selected).unwrap();
    assert_eq!(run.works["work-1"].status, WorkStatus::Watching);
    assert_eq!(run.works["work-1"].reason, before.reason);
    assert!(run.works["work-1"].integration.is_none());
    assert_eq!(
        run.works["work-1"].spec.required_integration_evidence,
        before.spec.required_integration_evidence
    );
    assert_eq!(run.works["work-1"].artifact, before.artifact);
    planner_release::record(&mut run, "round-1", &selected).unwrap();
    assert_eq!(run.releases["round-1"].checkpoints.len(), 1);
    assert!(
        planner_release::record(
            &mut run,
            "round-1",
            &checkpoint(Stage::ProductionPassed, "production-smoke")
        )
        .is_err()
    );
    assert!(
        planner_release::integration_allowed(&run, "work-1", &receipt(&revision, "merge")).is_err()
    );
    assert!(planner_release::record(&mut run, "round-2", &selected).is_err());
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
        (Stage::StagingPassed, "staging-smoke"),
        (Stage::ProductionMerged, "production-pr"),
    ] {
        planner_release::record(&mut run, "round-1", &checkpoint(stage, key)).unwrap();
    }
    let mut second = run.works["work-1"].clone();
    assert!(
        planner_release::record(&mut run, "duplicate-head", &selected)
            .unwrap_err()
            .contains("already selected")
    );
    second.spec.work_id = "work-2".into();
    second
        .spec
        .ready_dependencies
        .insert("work-1".into(), revision.clone());
    run.works.insert("work-2".into(), second);
    selected.works = BTreeMap::from([("work-2".into(), revision.clone())]);
    planner_release::record(&mut run, "round-2", &selected).unwrap();
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
        (Stage::StagingPassed, "staging-smoke"),
    ] {
        planner_release::record(&mut run, "round-2", &checkpoint(stage, key)).unwrap();
    }
    assert!(
        planner_release::record(
            &mut run,
            "round-2",
            &checkpoint(Stage::ProductionMerged, "production-pr")
        )
        .is_err()
    );
    let mut failed_overlap = run.clone();
    planner_release::record(
        &mut failed_overlap,
        "round-1",
        &checkpoint(Stage::Failed, "failure"),
    )
    .unwrap();
    planner_release::record(
        &mut failed_overlap,
        "round-2",
        &checkpoint(Stage::Abandoned, "abandonment"),
    )
    .unwrap();
    let mut repair = checkpoint(Stage::Selected, "selection");
    repair.works.insert("work-1".into(), revision.clone());
    repair.replaces = Some("round-1".into());
    // Selection belongs to the operator/parent policy. A replacement may also
    // explicitly select another qualified head; it still owes every release gate.
    let mut scoped_repair = repair.clone();
    scoped_repair
        .works
        .insert("work-2".into(), revision.clone());
    let mut scoped_run = failed_overlap.clone();
    planner_release::record(&mut scoped_run, "scoped-repair", &scoped_repair).unwrap();
    assert_eq!(scoped_run.releases["scoped-repair"].works.len(), 2);
    assert!(
        planner_release::integration_allowed(&scoped_run, "work-2", &receipt(&revision, "merge"))
            .is_err()
    );
    let mut unqualified_run = failed_overlap.clone();
    unqualified_run.works.get_mut("work-2").unwrap().status = WorkStatus::Running;
    assert!(
        planner_release::record(&mut unqualified_run, "scoped-repair", &scoped_repair).is_err()
    );
    planner_release::record(&mut failed_overlap, "repair", &repair).unwrap();
    assert_eq!(failed_overlap.works["work-2"].status, WorkStatus::Watching);
    assert!(
        planner_release::integration_allowed(
            &failed_overlap,
            "work-2",
            &receipt(&revision, "merge")
        )
        .is_err()
    );
    for (stage, key) in [
        (Stage::ProductionDeployed, "production-rollout"),
        (Stage::ProductionPassed, "production-smoke"),
    ] {
        planner_release::record(&mut run, "round-1", &checkpoint(stage, key)).unwrap();
    }
    let mut integration = receipt(&revision, "merge");
    integration
        .evidence
        .insert("release-round".into(), "round-1".into());
    planner_release::integration_allowed(&run, "work-1", &integration).unwrap();
    assert!(
        planner_release::record(
            &mut run,
            "round-1",
            &checkpoint(Stage::Disposed, "disposition-commit")
        )
        .is_err()
    );
    let work = run.works.get_mut("work-1").unwrap();
    work.status = WorkStatus::Integrated;
    work.integration = Some(integration);
    planner_release::record(
        &mut run,
        "round-1",
        &checkpoint(Stage::Disposed, "disposition-commit"),
    )
    .unwrap();
    planner_release::record(
        &mut run,
        "round-2",
        &checkpoint(Stage::ProductionMerged, "production-pr"),
    )
    .unwrap();
    planner_release::record(&mut run, "round-2", &checkpoint(Stage::Failed, "failure")).unwrap();
    assert!(
        planner_release::record(
            &mut run,
            "round-2",
            &checkpoint(Stage::ProductionPassed, "production-smoke")
        )
        .is_err()
    );
    selected.replaces = Some("round-2".into());
    planner_release::record(&mut run, "repair", &selected).unwrap();
    assert!(
        planner_release::integration_allowed(&run, "work-2", &receipt(&revision, "merge")).is_err()
    );
    assert_eq!(
        run.releases["round-2"].superseded_by.as_deref(),
        Some("repair")
    );
    planner_workflow::save(&f.shared, SID, &mut run).unwrap();
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .releases["repair"]
            .stage(),
        Stage::Selected
    );
}

// A failed production rollout may overlap a staging failure. The latter must
// keep its failure history while freeing the staging lane for the former's repair.
#[tokio::test]
async fn two_failed_release_lanes_require_exact_staging_abandonment_before_repair() {
    use kory_router::planner_release::{self, Checkpoint, Stage};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let checkpoint = |stage, key: &str| Checkpoint {
        stage,
        revision: revision.clone(),
        works: BTreeMap::new(),
        replaces: None,
        evidence: BTreeMap::from([(key.into(), "preserved-evidence.md".into())]),
    };
    let mut production = checkpoint(Stage::Selected, "selection");
    production.works.insert("work-1".into(), revision.clone());
    planner_release::record(&mut run, "production", &production).unwrap();
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
        (Stage::StagingPassed, "staging-smoke"),
        (Stage::ProductionMerged, "production-pr"),
    ] {
        planner_release::record(&mut run, "production", &checkpoint(stage, key)).unwrap();
    }
    let mut second = run.works["work-1"].clone();
    second.spec.work_id = "work-2".into();
    run.works.insert("work-2".into(), second);
    let mut staging = checkpoint(Stage::Selected, "selection");
    staging.works.insert("work-2".into(), revision.clone());
    planner_release::record(&mut run, "staging", &staging).unwrap();
    planner_release::record(
        &mut run,
        "production",
        &checkpoint(Stage::Failed, "failure"),
    )
    .unwrap();
    planner_release::record(&mut run, "staging", &checkpoint(Stage::Failed, "failure")).unwrap();

    let mut repair = checkpoint(Stage::Selected, "selection");
    repair.works = BTreeMap::from([
        ("work-1".into(), revision.clone()),
        ("work-2".into(), revision.clone()),
    ]);
    repair.replaces = Some("production".into());
    assert!(planner_release::record(&mut run, "repair", &repair).is_err());
    assert!(
        planner_release::record(
            &mut run,
            "production",
            &checkpoint(Stage::Abandoned, "abandonment")
        )
        .is_err()
    );
    let mut foreign = checkpoint(Stage::Abandoned, "abandonment");
    foreign.revision = "f".repeat(40);
    assert!(planner_release::record(&mut run, "staging", &foreign).is_err());
    planner_release::record(
        &mut run,
        "staging",
        &checkpoint(Stage::Abandoned, "abandonment"),
    )
    .unwrap();
    assert_eq!(run.releases["staging"].checkpoints.len(), 3);
    assert_eq!(run.releases["staging"].checkpoints[1].stage, Stage::Failed);
    assert!(
        planner_release::record(
            &mut run,
            "staging",
            &checkpoint(Stage::Abandoned, "abandonment")
        )
        .is_ok()
    );
    assert!(planner_release::record(&mut run, "unreplaced", &staging).is_err());
    planner_release::record(&mut run, "repair", &repair).unwrap();
    assert!(
        planner_release::record(
            &mut run,
            "repair",
            &checkpoint(Stage::ProductionPassed, "production-smoke")
        )
        .is_err()
    );
    assert!(
        planner_release::integration_allowed(&run, "work-1", &receipt(&revision, "merge")).is_err()
    );
    assert_eq!(
        run.releases["production"].superseded_by.as_deref(),
        Some("repair")
    );
}

// A staging-passed release queues its production merge behind a failed
// production release. That failure's repair must pass it, or neither advances.
#[tokio::test]
async fn a_production_repair_passes_a_staging_passed_release_waiting_behind_it() {
    use kory_router::planner_release::{self, Checkpoint, Stage};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let checkpoint = |stage, key: &str| Checkpoint {
        stage,
        revision: revision.clone(),
        works: BTreeMap::new(),
        replaces: None,
        evidence: BTreeMap::from([(key.into(), "preserved-evidence.md".into())]),
    };
    // Each work finishes just before its release selects it: a finished head
    // left out of a selection would trip the under-batching rule instead.
    let finish = |run: &mut planner_workflow::PlannerRun, id: &str| {
        let mut work = run.works["work-1"].clone();
        work.spec.work_id = id.into();
        run.works.insert(id.into(), work);
    };
    let mut production = checkpoint(Stage::Selected, "selection");
    production.works.insert("work-1".into(), revision.clone());
    planner_release::record(&mut run, "production", &production).unwrap();
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
        (Stage::StagingPassed, "staging-smoke"),
        (Stage::ProductionMerged, "production-pr"),
    ] {
        planner_release::record(&mut run, "production", &checkpoint(stage, key)).unwrap();
    }
    finish(&mut run, "work-2");
    let mut staging = checkpoint(Stage::Selected, "selection");
    staging.works.insert("work-2".into(), revision.clone());
    planner_release::record(&mut run, "staging", &staging).unwrap();
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
    ] {
        planner_release::record(&mut run, "staging", &checkpoint(stage, key)).unwrap();
    }
    planner_release::record(
        &mut run,
        "production",
        &checkpoint(Stage::Failed, "failure"),
    )
    .unwrap();

    finish(&mut run, "work-3");
    let mut repair = checkpoint(Stage::Selected, "selection");
    repair.works.insert("work-3".into(), revision.clone());
    repair.replaces = Some("production".into());
    // A candidate still deploying to staging holds the lane.
    assert!(
        planner_release::record(&mut run, "repair", &repair)
            .unwrap_err()
            .contains("staging lane")
    );
    planner_release::record(
        &mut run,
        "staging",
        &checkpoint(Stage::StagingPassed, "staging-smoke"),
    )
    .unwrap();
    assert!(
        planner_release::record(
            &mut run,
            "staging",
            &checkpoint(Stage::ProductionMerged, "production-pr")
        )
        .unwrap_err()
        .contains("preceding production release")
    );
    // Only the failed production release's repair passes it.
    let mut unrelated = repair.clone();
    unrelated.replaces = None;
    assert!(planner_release::record(&mut run, "unrelated", &unrelated).is_err());
    planner_release::record(&mut run, "repair", &repair).unwrap();
    assert_eq!(
        run.releases["production"].superseded_by.as_deref(),
        Some("repair")
    );
    for (stage, key) in [
        (Stage::ProductionMerged, "production-pr"),
        (Stage::ProductionDeployed, "production-rollout"),
        (Stage::ProductionPassed, "production-smoke"),
    ] {
        planner_release::record(&mut run, "staging", &checkpoint(stage, key)).unwrap();
    }
}

// Chordzy 2026-12-11: production 19430 of a repair round failed and the next staging round was
// promoted over it. Its production merge must be recordable by naming the round it carries, and only
// when the merge revision descends from that round's production revision.
#[tokio::test]
async fn a_production_merge_supersedes_the_round_it_carries_only_with_verified_ancestry() {
    use kory_router::planner_release::{
        self, Checkpoint, SUPERSEDES_PRODUCTION, Stage, record_in_checkout,
    };
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let checkpoint = |stage, key: &str| Checkpoint {
        stage,
        revision: revision.clone(),
        works: BTreeMap::new(),
        replaces: None,
        evidence: BTreeMap::from([(key.into(), "preserved-evidence.md".into())]),
    };
    let finish = |run: &mut planner_workflow::PlannerRun, id: &str| {
        let mut work = run.works["work-1"].clone();
        work.spec.work_id = id.into();
        run.works.insert(id.into(), work);
    };
    let mut production = checkpoint(Stage::Selected, "selection");
    production.works.insert("work-1".into(), revision.clone());
    planner_release::record(&mut run, "production", &production).unwrap();
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
        (Stage::StagingPassed, "staging-smoke"),
        (Stage::ProductionMerged, "production-pr"),
        (Stage::ProductionDeployed, "production-rollout"),
    ] {
        planner_release::record(&mut run, "production", &checkpoint(stage, key)).unwrap();
    }
    finish(&mut run, "work-2");
    let mut staging = checkpoint(Stage::Selected, "selection");
    staging.works.insert("work-2".into(), revision.clone());
    planner_release::record(&mut run, "staging", &staging).unwrap();
    for (stage, key) in [
        (Stage::CandidatePassed, "candidate-build"),
        (Stage::StagingDeployed, "staging-rollout"),
        (Stage::StagingPassed, "staging-smoke"),
    ] {
        planner_release::record(&mut run, "staging", &checkpoint(stage, key)).unwrap();
    }
    let merged = checkpoint(Stage::ProductionMerged, "production-pr");
    // Without naming the occupying round the serial production lane still holds.
    assert!(
        record_in_checkout(&mut run.clone(), "staging", &merged, &f.repo)
            .await
            .unwrap_err()
            .contains("preceding production release")
    );
    let mut superseding = merged.clone();
    superseding
        .evidence
        .insert(SUPERSEDES_PRODUCTION.into(), "production".into());
    // A record without checkout ancestry cannot supersede.
    assert!(
        planner_release::record(&mut run.clone(), "staging", &superseding)
            .unwrap_err()
            .contains("verified production ancestry")
    );
    // Only another release that occupies the production lane can be named.
    for named in ["staging", "absent"] {
        let mut wrong = merged.clone();
        wrong
            .evidence
            .insert(SUPERSEDES_PRODUCTION.into(), named.into());
        assert!(
            record_in_checkout(&mut run.clone(), "staging", &wrong, &f.repo)
                .await
                .is_err(),
            "{named} superseded the production lane"
        );
    }
    // A merge that does not carry the occupying round's production revision is refused.
    let mut unrelated = run.clone();
    unrelated
        .releases
        .get_mut("production")
        .unwrap()
        .checkpoints
        .last_mut()
        .unwrap()
        .revision = "f".repeat(40);
    assert!(
        record_in_checkout(&mut unrelated, "staging", &superseding, &f.repo)
            .await
            .unwrap_err()
            .contains("carry")
    );
    record_in_checkout(&mut run, "staging", &superseding, &f.repo)
        .await
        .unwrap();
    assert_eq!(
        run.releases["production"].superseded_by.as_deref(),
        Some("staging")
    );
    assert_eq!(run.releases["staging"].stage(), Stage::ProductionMerged);
    // The carried round is closed; the superseding round continues its own production gates.
    assert!(
        planner_release::record(
            &mut run,
            "production",
            &checkpoint(Stage::ProductionPassed, "production-smoke")
        )
        .is_err()
    );
    planner_release::record(
        &mut run,
        "staging",
        &checkpoint(Stage::ProductionDeployed, "production-rollout"),
    )
    .unwrap();
}

#[tokio::test]
async fn release_reselects_only_the_identical_staging_tree_before_candidate_proof() {
    use kory_router::planner_release::{Checkpoint, Stage, record_in_checkout};
    let f = fixture(|_| {});
    let work = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let tree = git(&f.repo, &["rev-parse", &format!("{work}^{{tree}}")]);
    let candidate = git(
        &f.repo,
        &["commit-tree", &tree, "-p", &work, "-m", "selected"],
    );
    let pushed = git(
        &f.repo,
        &["commit-tree", &tree, "-p", &work, "-m", "reordered"],
    );
    let orphan = git(
        &f.repo,
        &["commit-tree", &tree, "-m", "without reviewed source"],
    );
    let selected = Checkpoint {
        stage: Stage::Selected,
        revision: candidate.clone(),
        works: BTreeMap::from([("work-1".into(), work)]),
        replaces: None,
        evidence: BTreeMap::from([("selection".into(), "round.md".into())]),
    };
    record_in_checkout(&mut run, "round", &selected, &f.repo)
        .await
        .unwrap();
    let original = run.releases["round"].clone();
    let push = |sha: &str| {
        git(
            &f.repo,
            &["push", "origin", &format!("+{sha}:refs/heads/staging")],
        );
    };
    let corrected = Checkpoint {
        revision: pushed.clone(),
        ..selected.clone()
    };
    push(&orphan);
    for revision in [orphan, pushed.clone()] {
        let invalid = Checkpoint {
            revision,
            ..selected.clone()
        };
        assert!(
            record_in_checkout(&mut run, "round", &invalid, &f.repo)
                .await
                .is_err()
        );
    }
    std::fs::write(f.repo.join("other"), "unreviewed").unwrap();
    git(&f.repo, &["add", "other"]);
    let changed_tree = git(&f.repo, &["write-tree"]);
    let changed = git(
        &f.repo,
        &[
            "commit-tree",
            &changed_tree,
            "-p",
            &candidate,
            "-m",
            "changed",
        ],
    );
    push(&changed);
    let invalid = Checkpoint {
        revision: changed,
        ..selected.clone()
    };
    assert!(
        record_in_checkout(&mut run, "round", &invalid, &f.repo)
            .await
            .is_err()
    );
    push(&pushed);
    for invalid in [
        Checkpoint {
            works: BTreeMap::from([("other".into(), pushed.clone())]),
            ..corrected.clone()
        },
        Checkpoint {
            replaces: Some("other".into()),
            ..corrected.clone()
        },
        Checkpoint {
            evidence: BTreeMap::from([("selection".into(), "other.md".into())]),
            ..corrected.clone()
        },
    ] {
        assert!(
            record_in_checkout(&mut run, "round", &invalid, &f.repo)
                .await
                .is_err()
        );
    }
    assert_eq!(run.releases["round"], original);
    let mut passed = Checkpoint {
        stage: Stage::CandidatePassed,
        revision: candidate,
        works: BTreeMap::new(),
        replaces: None,
        evidence: BTreeMap::from([("candidate-build".into(), "build.md".into())]),
    };
    let mut advanced = run.clone();
    record_in_checkout(&mut advanced, "round", &passed, &f.repo)
        .await
        .unwrap();
    assert!(
        record_in_checkout(&mut advanced, "round", &corrected, &f.repo)
            .await
            .is_err()
    );
    record_in_checkout(&mut run, "round", &corrected, &f.repo)
        .await
        .unwrap();
    record_in_checkout(&mut run, "round", &corrected, &f.repo)
        .await
        .unwrap();
    assert_eq!(run.releases["round"].candidate, pushed);
    assert_eq!(run.releases["round"].checkpoints, [selected, corrected]);
    assert!(
        record_in_checkout(&mut run, "round", &passed, &f.repo)
            .await
            .is_err()
    );
    passed.revision = pushed;
    record_in_checkout(&mut run, "round", &passed, &f.repo)
        .await
        .unwrap();
}

// Historical finished heads already on staging must not crowd out new source.
#[tokio::test]
async fn release_batching_excludes_only_verified_staging_ancestors() {
    use kory_router::planner_release::{Checkpoint, Stage, record_in_checkout};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let historical = run.works["work-1"].clone();
    run.works.insert("historical".into(), historical.clone());
    let selected = Checkpoint {
        stage: Stage::Selected,
        revision: revision.clone(),
        works: BTreeMap::from([("work-1".into(), revision.clone())]),
        replaces: None,
        evidence: BTreeMap::from([("selection".into(), "round.md".into())]),
    };
    // A missing remote branch is unknown, even if both heads equal HEAD.
    assert!(
        record_in_checkout(&mut run.clone(), "round", &selected, &f.repo)
            .await
            .unwrap_err()
            .contains("under-batches")
    );
    // A repository-host attestation can isolate a repair even with uncarried
    // ready heads. It cannot qualify work or discharge release proof.
    use kory_router::planner_release::{SelectionAttestation, record_in_checkout_attested};
    let mut held = selected.clone();
    held.evidence
        .insert("repair-authority".into(), "human".into());
    held.evidence
        .insert("repair-hold".into(), "repair-hold:fixture:date".into());
    let input = planner_workflow::InputReceipt {
        origin: "human".into(),
        replayed_from: None,
        text: "explicit repair scope".into(),
        attachments: vec![],
        owner: None,
        acknowledged: true,
        delivered_to: Default::default(),
    };
    run.inputs.insert("human".into(), input.clone());
    run.inputs.insert(
        "repair-hold:fixture:date".into(),
        planner_workflow::InputReceipt {
            origin: "agent".into(),
            ..input
        },
    );
    let authority = SelectionAttestation {
        session_id: SID.into(),
        run_revision: run.revision,
        release_id: "held".into(),
        candidate: revision.clone(),
        hold_input_id: "repair-hold:fixture:date".into(),
        human_input_id: "human".into(),
        repairs: held.works.clone(),
        allowed: held.works.clone(),
    };
    record_in_checkout_attested(
        &mut run.clone(),
        "held",
        &held,
        &f.repo,
        Some((SID, &authority)),
    )
    .await
    .unwrap();
    assert!(
        record_in_checkout(&mut run.clone(), "held", &held, &f.repo)
            .await
            .is_err()
    );
    for control in [
        "stale",
        "session",
        "candidate",
        "hold",
        "human",
        "scope",
        "unchecked",
        "unaccepted",
        "unended",
        "dependency",
        "forged-origin",
    ] {
        let mut invalid = run.clone();
        let mut forged = authority.clone();
        match control {
            "stale" => forged.run_revision += 1,
            "session" => forged.session_id = "other".into(),
            "candidate" => forged.candidate = "e".repeat(40),
            "hold" => forged.hold_input_id = "absent".into(),
            "human" => forged.human_input_id = "absent".into(),
            "scope" => {
                forged.allowed.insert("historical".into(), revision.clone());
            }
            "unchecked" => invalid
                .works
                .get_mut("work-1")
                .unwrap()
                .spec
                .required_checks
                .push("missing".into()),
            "unaccepted" => {
                invalid
                    .works
                    .get_mut("work-1")
                    .unwrap()
                    .review
                    .as_mut()
                    .unwrap()
                    .accepted = false
            }
            "unended" => {
                invalid
                    .works
                    .get_mut("work-1")
                    .unwrap()
                    .attempt
                    .as_mut()
                    .unwrap()
                    .ended = false
            }
            "dependency" => {
                invalid
                    .works
                    .get_mut("work-1")
                    .unwrap()
                    .spec
                    .ready_dependencies
                    .insert("historical".into(), revision.clone());
            }
            _ => invalid.inputs.get_mut("human").unwrap().origin = "agent".into(),
        }
        assert!(
            record_in_checkout_attested(&mut invalid, "held", &held, &f.repo, Some((SID, &forged)))
                .await
                .is_err(),
            "{control}"
        );
    }
    git(
        &f.repo,
        &["push", "origin", &format!("{revision}:refs/heads/staging")],
    );
    record_in_checkout(&mut run, "round", &selected, &f.repo)
        .await
        .unwrap();
    assert_eq!(run.works["historical"].status, historical.status);
    assert!(run.works["historical"].integration.is_none());
    assert_eq!(run.works["historical"].artifact, historical.artifact);
    run.releases.clear();

    // A genuinely uncarried descendant still demands a place in the batch.
    git(&f.repo, &["commit", "--allow-empty", "-m", "uncarried"]);
    let uncarried = git(&f.repo, &["rev-parse", "HEAD"]);
    for candidate in [&uncarried, &"f".repeat(40)] {
        let work = run.works.get_mut("historical").unwrap();
        work.artifact.as_mut().unwrap().revision = candidate.clone();
        work.review.as_mut().unwrap().revision = candidate.clone();
        work.finish.as_mut().unwrap().revision = candidate.clone();
        assert!(
            record_in_checkout(&mut run.clone(), "round", &selected, &f.repo)
                .await
                .unwrap_err()
                .contains("historical")
        );
    }
    run.works.insert("historical".into(), historical);
    git(
        &f.repo,
        &["push", "origin", &format!("{uncarried}:refs/heads/staging")],
    );
    record_in_checkout(&mut run.clone(), "descendant", &selected, &f.repo)
        .await
        .unwrap();
    // A stale tracking ref is not remote custody after the branch disappears.
    git(&f.repo, &["push", "origin", ":refs/heads/staging"]);
    git(
        &f.repo,
        &["update-ref", "refs/remotes/origin/staging", &revision],
    );
    assert!(
        record_in_checkout(&mut run.clone(), "round", &selected, &f.repo)
            .await
            .unwrap_err()
            .contains("under-batches")
    );
    git(
        &f.repo,
        &["push", "origin", &format!("{revision}:refs/heads/staging")],
    );
    // Ancestry never qualifies an unchecked or failed selected artifact.
    for control in ["unaccepted", "unchecked", "unresolved"] {
        let mut invalid = run.clone();
        let work = invalid.works.get_mut("work-1").unwrap();
        match control {
            "unaccepted" => work.review.as_mut().unwrap().accepted = false,
            "unchecked" => work.spec.required_checks.push("missing-gate".into()),
            _ => work
                .artifact
                .as_mut()
                .unwrap()
                .unresolved
                .push("failed-gate".into()),
        }
        assert!(
            record_in_checkout(&mut invalid, "round", &selected, &f.repo)
                .await
                .is_err(),
            "{control}"
        );
    }
}

#[tokio::test]
async fn release_attestation_is_taken_only_from_the_configured_host() {
    use kory_router::planner_release::{Checkpoint, SelectionAttestation, Stage};
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let request_file = tmp.path().join("request");
    let f = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
        command: "/bin/sh".into(),
        args: vec!["-c".into(),
            "read -r request; case \"$request\" in *release-selection-check*) printf '%s\\n' \"$request\" > \"$2\"; cat \"$1\";; *) echo '{\"verified_action\":\"release\"}';; esac".into(),
            "fixture".into(), reply.display().to_string(), request_file.display().to_string()], timeout_ms: 5000,
    })
    });
    let revision = finished_work(&f.shared).await;
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .insert("waiting".into(), run.works["work-1"].clone());
        run.inputs.insert(
            "human".into(),
            planner_workflow::InputReceipt {
                origin: "human".into(),
                replayed_from: None,
                text: "/implement Docs/Plans/REPAIR.md".into(),
                attachments: vec![],
                owner: None,
                acknowledged: true,
                delivered_to: Default::default(),
            },
        );
        let mut hold = run.inputs["human"].clone();
        hold.origin = "agent".into();
        run.execution_input_id = Some("human".into());
        run.commands.insert("human".into());
        run.works.get_mut("work-1").unwrap().spec.external_id = Some("Docs/Plans/REPAIR.md".into());
        run.works
            .get_mut("work-1")
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .integration_requirements
            .insert("production-read".into(), "Read the deployed result".into());
        run.inputs.insert("repair-hold:fixture:date".into(), hold);
        Ok(())
    })
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let checkpoint = Checkpoint {
        stage: Stage::Selected,
        revision: revision.clone(),
        works: BTreeMap::from([("work-1".into(), revision.clone())]),
        replaces: None,
        evidence: BTreeMap::from([
            ("selection".into(), "round.md".into()),
            ("repair-authority".into(), "human".into()),
            ("repair-hold".into(), "repair-hold:fixture:date".into()),
            (
                "selection_attestation".into(),
                "forged model evidence".into(),
            ),
        ]),
    };
    let authority = SelectionAttestation {
        session_id: SID.into(),
        run_revision: run.revision,
        release_id: "held".into(),
        candidate: revision,
        hold_input_id: "repair-hold:fixture:date".into(),
        human_input_id: "human".into(),
        repairs: checkpoint.works.clone(),
        allowed: checkpoint.works.clone(),
    };
    let select = || {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Release {
                key: "selection".into(),
                release_id: "held".into(),
                checkpoint: checkpoint.clone(),
            },
        )
    };
    for invalid in [
        json!({}),
        json!({"verified_action":"release-selection-check"}),
        json!({"verified_action":"release-selection-check", "selection_attestation":{"forged":true}}),
    ] {
        std::fs::write(&reply, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(select().await.is_err());
        assert!(
            planner_workflow::load(&f.shared, SID)
                .unwrap()
                .unwrap()
                .releases
                .is_empty()
        );
    }
    std::fs::write(
        &reply,
        serde_json::to_vec(&json!({"verified_action":"release-selection-check",
        "selection_attestation":authority}))
        .unwrap(),
    )
    .unwrap();
    select().await.unwrap();
    let sent: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&request_file).unwrap()).unwrap();
    assert_eq!(sent["execution_context"]["input_id"], "human");
    assert_eq!(sent["execution_context"]["command"], "implement");
    assert_eq!(
        sent["execution_context"]["arguments"],
        "Docs/Plans/REPAIR.md"
    );
    assert_eq!(sent["admitted_plans"]["work-1"], "Docs/Plans/REPAIR.md");
    assert_eq!(
        sent["artifact_revisions"]["work-1"],
        checkpoint.works["work-1"]
    );
    assert_eq!(
        sent["selected_works"]["work-1"]["artifact"]["integration_requirements"]["production-read"],
        "Read the deployed result"
    );
    assert_eq!(
        sent["selected_works"]["work-1"]["review"]["revision"],
        checkpoint.works["work-1"]
    );
    assert!(sent["selected_works"]["waiting"].is_null());
    let saved = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(saved.releases["held"].stage(), Stage::Selected);
    assert!(saved.works["work-1"].integration.is_none());
    select().await.unwrap(); // identical operation replay needs no new authority
}

#[tokio::test]
async fn release_batch_target_comes_from_host_without_qualifying_unfinished_work() {
    use kory_router::planner_release::{Checkpoint, Stage};
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let f = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(),
                "read -r request; case \"$request\" in *release-selection-check*) cat \"$1\";; *) echo '{\"verified_action\":\"release\"}';; esac".into(),
                "fixture".into(), reply.display().to_string()],
            timeout_ms: 5000,
        });
    });
    let revision = finished_work(&f.shared).await;
    planner_workflow::mutate(&f.shared, SID, |run| {
        let mut waiting = run.works["work-1"].clone();
        waiting.spec.work_id = "waiting".into();
        run.works.insert("waiting".into(), waiting);
        let mut unfinished = run.works["work-1"].clone();
        unfinished.spec.work_id = "unfinished".into();
        unfinished.finish = None;
        run.works.insert("unfinished".into(), unfinished);
        Ok(())
    })
    .unwrap();
    let checkpoint = Checkpoint {
        stage: Stage::Selected,
        revision: revision.clone(),
        works: BTreeMap::from([("work-1".into(), revision)]),
        replaces: None,
        evidence: BTreeMap::from([
            ("selection".into(), "round.md".into()),
            ("release_batch_target".into(), "1".into()),
        ]),
    };
    let select = |checkpoint: Checkpoint| {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Release {
                key: "selection".into(),
                release_id: "single".into(),
                checkpoint,
            },
        )
    };
    // Caller evidence cannot override the default; malformed host policy fails closed.
    for target in [
        None,
        Some(json!(2)),
        Some(json!(0)),
        Some(json!(-1)),
        Some(json!("1")),
    ] {
        let mut response = json!({"verified_action":"release-selection-check"});
        if let Some(target) = target {
            response["release_batch_target"] = target;
        }
        std::fs::write(&reply, serde_json::to_vec(&response).unwrap()).unwrap();
        assert!(select(checkpoint.clone()).await.is_err());
        assert!(
            planner_workflow::load(&f.shared, SID)
                .unwrap()
                .unwrap()
                .releases
                .is_empty()
        );
    }
    std::fs::write(
        &reply,
        serde_json::to_vec(&json!({
            "verified_action":"release-selection-check", "release_batch_target":1
        }))
        .unwrap(),
    )
    .unwrap();
    let mut unfinished = checkpoint.clone();
    unfinished.works = BTreeMap::from([("unfinished".into(), checkpoint.revision.clone())]);
    assert!(select(unfinished).await.is_err());
    let mut held = checkpoint.clone();
    held.evidence
        .insert("repair-hold".into(), "repair-hold:fixture:date".into());
    assert!(select(held).await.is_err());
    select(checkpoint).await.unwrap();
    let saved = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(saved.releases["single"].works.len(), 1);
    assert_eq!(saved.releases["single"].stage(), Stage::Selected);
    assert!(saved.works["work-1"].integration.is_none());
    assert_eq!(saved.works["waiting"].status, WorkStatus::Finished);
}

// Staging 2026-10-21: six corrective rounds in a row each carried one repair
// while 50 accepted heads waited, so the "clean round after a corrective"
// never came and nothing reached production.
#[tokio::test]
async fn chained_corrective_rounds_carry_the_heads_already_waiting() {
    use kory_router::planner_release::{self, Checkpoint, Stage};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    let mut run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let add = |run: &mut planner_workflow::PlannerRun, id: &str| {
        let mut work = run.works["work-1"].clone();
        work.spec.work_id = id.into();
        run.works.insert(id.into(), work);
    };
    for id in ["product-1", "product-2", "conflicted"] {
        add(&mut run, id);
    }
    let watched = run.works.get_mut("product-1").unwrap();
    watched.status = WorkStatus::Watching;
    watched.reason = Some("await population without losing finished source".into());
    let select = |works: &[&str], replaces: Option<&str>| Checkpoint {
        stage: Stage::Selected,
        revision: revision.clone(),
        works: works
            .iter()
            .map(|id| (id.to_string(), revision.clone()))
            .collect(),
        replaces: replaces.map(Into::into),
        evidence: BTreeMap::from([("selection".into(), "round.md".into())]),
    };
    let failed = Checkpoint {
        works: BTreeMap::new(),
        evidence: BTreeMap::from([("failure".into(), "round.md".into())]),
        stage: Stage::Failed,
        ..select(&[], None)
    };
    let clean =
        planner_release::record(&mut run.clone(), "lone", &select(&["work-1"], None)).unwrap_err();
    assert!(clean.contains("under-batches"), "{clean}");
    let all = ["work-1", "product-1", "product-2", "conflicted"];
    planner_release::record(&mut run, "round-1", &select(&all, None)).unwrap();
    planner_release::record(&mut run, "round-1", &failed).unwrap();
    add(&mut run, "repair-a");
    add(&mut run, "repair-b");
    // The first corrective round may isolate the failed candidate's repair;
    // round-1's heads go back to waiting once it is replaced.
    planner_release::record(&mut run, "round-2", &select(&["repair-a"], Some("round-1"))).unwrap();
    planner_release::record(&mut run, "round-2", &failed).unwrap();
    let chained = planner_release::record(
        &mut run.clone(),
        "round-3",
        &select(&["repair-b"], Some("round-2")),
    )
    .unwrap_err();
    assert!(
        chained.contains("under-batches") && chained.contains("product-1"),
        "{chained}"
    );
    let mut deferred = select(
        &["repair-b", "work-1", "product-1", "product-2"],
        Some("round-2"),
    );
    let partial = planner_release::record(&mut run.clone(), "round-3", &deferred).unwrap_err();
    assert!(partial.contains("conflicted"), "{partial}");
    deferred.evidence.insert(
        "deferred:conflicted".into(),
        "merge conflict in TuneCore/Song.cs; back to its worker".into(),
    );
    planner_release::record(&mut run, "round-3", &deferred).unwrap();
    assert_eq!(run.releases["round-3"].works.len(), 4);
}

#[tokio::test]
async fn parent_finalization_is_host_verified_and_release_proofs_remain_required() {
    let tmp = tempfile::tempdir().unwrap();
    let verdict = tmp.path().join("verdict");
    std::fs::write(&verdict, "reject").unwrap();
    let f = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "cat >/dev/null; v=$(cat '{}'); if [ \"$v\" = legacy ]; then exit 0; fi; test \"$v\" = ok || exit 2; echo '{{\"verified_action\":\"finalize\"}}'",
                    verdict.display()
                ),
            ],
            timeout_ms: 5_000,
        })
    });
    let revision = finished_work(&f.shared).await;
    planner_workflow::mutate(&f.shared, SID, |run| {
        let work = run.works.get_mut("work-1").unwrap();
        work.status = WorkStatus::Accepted;
        work.finish = None;
        work.artifact
            .as_mut()
            .unwrap()
            .integration_requirements
            .insert(
                "signup-proof".into(),
                "verify signup on deployed candidate".into(),
            );
        Ok(())
    })
    .unwrap();
    let finalize = || {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Finalize {
                key: "finalize".into(),
                work_id: "work-1".into(),
                receipt: receipt(&revision, "handoff"),
            },
        )
    };
    assert!(finalize().await.unwrap_err().contains("rejected"));
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works["work-1"]
            .status,
        WorkStatus::Accepted
    );
    std::fs::write(&verdict, "legacy").unwrap();
    assert!(
        finalize()
            .await
            .unwrap_err()
            .contains("explicitly acknowledge")
    );
    std::fs::write(&verdict, "ok").unwrap();
    // A generic legacy action acknowledgment cannot mint selection authority.
    assert!(
        kory_router::planner_guard::integrate_check(
            &f.shared,
            SID,
            &json!({"action":"release-selection-check"})
        )
        .await
        .unwrap_err()
        .contains("explicitly acknowledge")
    );
    finalize().await.unwrap();
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Disposition {
            key: "watch".into(),
            work_id: "work-1".into(),
            status: WorkStatus::Watching,
            reason: "population gate remains in owning guide".into(),
        },
    )
    .await
    .unwrap();
    let mut evidence = receipt(&revision, "merge");
    let missing = planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Integrate {
            key: "integrate".into(),
            work_id: "work-1".into(),
            receipt: evidence.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(missing.contains("signup-proof"));
    evidence
        .evidence
        .insert("signup-proof".into(), "production-proof.md".into());
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Integrate {
            key: "integrate".into(),
            work_id: "work-1".into(),
            receipt: evidence,
        },
    )
    .await
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.works["work-1"].status, WorkStatus::Integrated);
    assert_eq!(
        run.works["work-1"].reason.as_deref(),
        Some("population gate remains in owning guide")
    );
}

#[tokio::test]
async fn audit_freshness_starts_when_the_host_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("log");
    std::fs::write(&reply, json!({"defects":[],"observations":{}}).to_string()).unwrap();
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    admit(&f.shared, work("work-1"));
    let before = chrono::Utc::now().timestamp();
    // Worker recovery can consume the entire freshness window before the host
    // is called. Backdate the scheduling input instead of sleeping through it.
    kory_router::planner_guard::audit_tick(&f.shared, SID, before - 180).await;
    let audit = planner_workflow::load(&f.shared, SID)
        .unwrap()
        .unwrap()
        .capacity
        .audit
        .unwrap();
    assert!(audit.ok);
    // Assert event order, never execution speed: any slower host still passes.
    assert!(
        audit.at_ms >= before * 1000,
        "a new answer inherited the scheduling clock from before worker recovery: {}",
        audit.at_ms
    );
}

#[tokio::test]
async fn audit_observations_wake_once_per_change_and_never_complete_work() {
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("log");
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    admit(&f.shared, work("work-1"));
    let revision = current_revision(&f.repo);
    let response = |state: &str| {
        json!({"defects":[],"observations":{"branch:42":{"revision":revision,"reference":"build:42","state":state,"evidence":"ci-result.json"}}}).to_string()
    };
    let now = chrono::Utc::now().timestamp();
    std::fs::write(&reply, response("pending")).unwrap();
    kory_router::planner_guard::audit_tick(&f.shared, SID, now).await;
    assert!(wakes_with(&f.shared, "observation:").is_empty());
    std::fs::write(&reply, response("passed")).unwrap();
    kory_router::planner_guard::audit_tick(&f.shared, SID, now + 61).await;
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.works["work-1"].status, WorkStatus::Admitted);
    assert_eq!(wakes_with(&f.shared, "observation:").len(), 1);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.wakes
            .get_mut("observation:branch:42")
            .unwrap()
            .acknowledged = true;
        Ok(())
    })
    .unwrap();
    kory_router::planner_guard::audit_tick(&f.shared, SID, now + 122).await;
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes["observation:branch:42"]
            .acknowledged
    );
    std::fs::write(&reply, response("failed")).unwrap();
    kory_router::planner_guard::audit_tick(&f.shared, SID, now + 183).await;
    assert!(
        !planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes["observation:branch:42"]
            .acknowledged
    );
    std::fs::write(&reply, response("invented-pass")).unwrap();
    kory_router::planner_guard::audit_tick(&f.shared, SID, now + 244).await;
    assert!(
        !planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .audit
            .unwrap()
            .ok
    );
}

#[test]
fn runtime_worker_capacity_increases_permits_without_disturbing_live_workers() {
    let f = fixture(|cfg| cfg.delegation.max_concurrent = 2);
    let permit = f.shared.delegate_semaphore.try_acquire().unwrap();
    f.shared.increase_delegate_limit(5).unwrap();
    assert_eq!(f.shared.delegate_limit(), 5);
    assert_eq!(f.shared.delegate_semaphore.available_permits(), 4);
    assert!(f.shared.increase_delegate_limit(1).is_err());
    assert!(f.shared.increase_delegate_limit(0).is_err());
    f.shared.increase_delegate_limit(5).unwrap();
    drop(permit);
    assert_eq!(f.shared.delegate_semaphore.available_permits(), 5);
    let run = planner_workflow::ensure(&f.shared, SID).unwrap();
    let status = kory_router::planner_capacity::status_block(&f.shared, &run, 0);
    assert_eq!(status["effective_limit"], 5);
    assert_eq!(status["configured_at_start"], 2);
}

#[tokio::test]
async fn a_new_ci_wait_rejects_cached_and_inflight_branch_results_on_the_same_head() {
    use kory_router::planner_guard::{ObservationState, audit_tick, works_json};

    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("requests");
    let hold = tmp.path().join("hold");
    let started = tmp.path().join("started");
    let f = fixture(|cfg| {
        let script = format!(
            "if test -f '{0}'; then touch '{1}'; while test -f '{0}'; do sleep 0.01; done; fi; {2}",
            hold.display(),
            started.display(),
            audit_script(&reply, &log)
        );
        audit_host(cfg, script);
        cfg.routers.planner.audit.as_mut().unwrap().interval_secs = 0;
    });
    admit(&f.shared, work("work-1"));
    let (actor, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, "work-1")
        .await
        .unwrap();
    let revision = current_revision(&workspace.path);
    let load = || planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let answer = |state: &str, evidence: &str, neighbor: &str| {
        let result = json!({"defects":[], "observations":{
            "ci:work-1":{"reference":"wip/work-1","revision":revision,"state":state,"evidence":evidence},
            "ci:other":{"reference":"wip/other","revision":revision,"state":neighbor,"evidence":"other build"}
        }});
        std::fs::write(&reply, result.to_string()).unwrap();
    };
    let now = || chrono::Utc::now().timestamp();
    answer("passed", "branch build 20074", "pending");
    audit_tick(&f.shared, SID, now()).await;
    assert_eq!(
        load().observations["ci:work-1"].state,
        ObservationState::Passed
    );

    // Hold the second answer until the worker has handed off and stopped.
    answer("passed", "branch build 20074", "passed");
    std::fs::write(&hold, "").unwrap();
    let audit = audit_tick(&f.shared, SID, now());
    tokio::pin!(audit);
    tokio::select! {
        _ = &mut audit => panic!("host returned before the handoff"),
        _ = async { while !started.exists() { tokio::task::yield_now().await; } } => {}
    }
    planner_workflow::record_handoff(
        &f.shared,
        SID,
        &actor,
        kory_router::delegate_hook::Handoff {
            kind: "waiting".into(),
            message: format!("chordzy-gpu build 113 running ci:work-1@{revision}"),
        },
    )
    .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &actor, None, "waiting".into(), false).unwrap();
    let check_wait = || {
        let run = load();
        assert!(!run.observations.contains_key("ci:work-1"));
        assert!(!run.capacity.audit.unwrap().observed.contains("ci:work-1"));
        assert!(run.wakes["observation:ci:work-1"].acknowledged);
    };
    check_wait();
    std::fs::remove_file(hold).unwrap();
    audit.await;
    check_wait();
    assert_eq!(
        load().observations["ci:other"].state,
        ObservationState::Passed
    );
    assert!(!load().wakes["observation:ci:other"].acknowledged);

    answer("pending", "GPU build 113 pending", "passed");
    audit_tick(&f.shared, SID, now()).await;
    assert_eq!(
        load().observations["ci:work-1"].state,
        ObservationState::Pending
    );
    assert_eq!(works_json(&load())[0]["waiting_build_revision"], revision);
    answer("passed", "GPU build 113 passed", "passed");
    audit_tick(&f.shared, SID, now()).await;
    let finished = load();
    assert_eq!(
        finished.observations["ci:work-1"].state,
        ObservationState::Passed
    );
    assert!(!finished.wakes["observation:ci:work-1"].acknowledged);
}

#[tokio::test]
async fn a_fresh_exact_ci_observation_parks_a_wait_without_spawning_a_retry() {
    let f = fixture(|_| {});
    admit(&f.shared, work("work-1"));
    let (identity, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, "work-1")
        .await
        .unwrap();
    let revision = current_revision(&workspace.path);
    planner_workflow::attempt_ended(
        &f.shared,
        SID,
        &identity,
        None,
        "waiting for own build".into(),
        false,
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works.get_mut("work-1").unwrap().handoff = Some(kory_router::delegate_hook::Handoff {
            kind: "waiting".into(),
            message: format!("ci:work-1@{revision} build 42 running"),
        });
        run.observations.insert(
            "ci:work-1".into(),
            kory_router::planner_guard::Observation {
                revision: revision.clone(),
                reference: "wip/work-1".into(),
                state: kory_router::planner_guard::ObservationState::Pending,
                evidence: "build:42".into(),
            },
        );
        run.capacity.audit = Some(kory_router::planner_guard::AuditSnapshot {
            host_defects: None,
            at_ms: now * 1000,
            ok: true,
            error: None,
            defects: vec![],
            observed: ["ci:work-1".into()].into(),
            completed_guides: None,
        });
        Ok(())
    })
    .unwrap();
    let parked = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let census = kory_router::planner_wake::capacity_line(&f.shared, &parked);
    assert!(
        !census.contains("Interrupted, awaiting retry: work-1"),
        "the parent was told to retry a worker that automatic recovery correctly parks"
    );
    assert!(census.contains("Waiting for exact-head CI: work-1"));
    assert_eq!(
        kory_router::planner_guard::works_json(&parked)[0]["waiting_build_revision"],
        revision
    );
    // The host can still audit a handoff when its provider read fails.
    // Keep the ordinary interruption actionable in the same parent wake.
    let mut outage = parked.clone();
    outage.observations.get_mut("ci:work-1").unwrap().state =
        kory_router::planner_guard::ObservationState::Unknown;
    let mut neighbor = outage.works["work-1"].clone();
    neighbor.spec.work_id = "other".into();
    neighbor.handoff = None;
    outage.works.insert("other".into(), neighbor);
    let census = kory_router::planner_wake::capacity_line(&f.shared, &outage);
    let retry = census
        .split("awaiting retry: ")
        .nth(1)
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    assert!(retry.contains("other") && !retry.contains("work-1"));
    assert!(census.contains("CI unknown: work-1"));
    outage.works.remove("other");
    assert!(kory_router::planner_guard::works_json(&outage)[0]["waiting_build_revision"].is_null());
    outage.capacity.audit.as_mut().unwrap().observed.clear();
    assert!(
        kory_router::planner_wake::capacity_line(&f.shared, &outage)
            .contains("Interrupted, awaiting retry: work-1")
    );
    for variant in 0..5 {
        let mut changed = parked.clone();
        match variant {
            0 => {
                changed.observations.get_mut("ci:work-1").unwrap().state =
                    kory_router::planner_guard::ObservationState::Failed
            }
            1 => {
                changed.observations.get_mut("ci:work-1").unwrap().state =
                    kory_router::planner_guard::ObservationState::Passed
            }
            2 => changed.observations.get_mut("ci:work-1").unwrap().revision = "f".repeat(40),
            3 => changed.capacity.audit.as_mut().unwrap().at_ms -= 121_000,
            _ => changed.capacity.audit.as_mut().unwrap().ok = false,
        }
        assert!(
            kory_router::planner_guard::works_json(&changed)[0]["waiting_build_revision"].is_null()
        );
        assert!(
            kory_router::planner_wake::capacity_line(&f.shared, &changed)
                .contains("Interrupted, awaiting retry: work-1")
        );
    }
    tick(&f.shared, now + 60).await;
    assert!(
        !planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .resumes
            .contains_key("work-1")
    );
    tick(&f.shared, now + 121).await;
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .resumes["work-1"]
            .due_at
            .is_some(),
        "stale observation must not suppress recovery indefinitely"
    );
}

#[tokio::test]
async fn resume_note_is_stored_with_the_run_and_carried_by_adoption() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let record = |key: &str, text: &str| {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::RecordContinuation {
                key: key.into(),
                text: text.into(),
            },
        )
    };
    assert!(
        record("empty", "   ").await.is_err(),
        "an empty note is refused"
    );
    record("note-1", "resume at the review of work-1")
        .await
        .unwrap();
    let status: serde_json::Value = serde_json::from_str(
        &planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        status["continuation"]["text"],
        "resume at the review of work-1"
    );
    assert_eq!(status["continuation"]["session_id"], SID);

    planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "next").unwrap();
    {
        let store = f.shared.state.lock().unwrap();
        kory_router::planner_adopt::adopt(&*store, SID, "next").unwrap();
    }
    let adopted = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    let note = adopted
        .continuation
        .as_ref()
        .expect("adoption dropped the resume note");
    assert_eq!(note.text, "resume at the review of work-1");
    let brief = planner_workflow::continuation_brief(&adopted).unwrap();
    assert!(brief.contains("resume at the review of work-1"), "{brief}");
}

#[tokio::test]
async fn adoption_preserves_release_checkpoints_recovery_and_newer_destination_progress() {
    use kory_router::planner_adopt::{self, RunStore};
    use kory_router::planner_release::{self, Checkpoint, Stage};
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    admit(&f.shared, work("retry"));
    let (identity, _, _, _) = planner_workflow::begin_work(&f.shared, SID, "retry")
        .await
        .unwrap();
    planner_workflow::attempt_ended(
        &f.shared,
        SID,
        &identity,
        None,
        "unchanged failure".into(),
        false,
    )
    .unwrap();
    let mut source = planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        run.capacity
            .resumes
            .entry("retry".into())
            .or_default()
            .suspended = Some("missing prerequisite".into());
        planner_release::record(
            run,
            "round",
            &Checkpoint {
                stage: Stage::Selected,
                revision: revision.clone(),
                works: BTreeMap::from([("work-1".into(), revision.clone())]),
                replaces: None,
                evidence: BTreeMap::from([("selection".into(), "selection.md".into())]),
            },
        )
    })
    .unwrap();
    let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "next").unwrap();
    // Adoption now marks only custody that could be lost (a clean tree at its
    // recorded HEAD resumes at once; `adoption_custody_tests`). Uncommitted
    // source in the retried work's tree is such custody.
    let retry_tree = source.works["retry"]
        .workspace
        .as_ref()
        .unwrap()
        .path
        .clone();
    std::fs::write(
        retry_tree.join("uncommitted-adoption-source.txt"),
        "unsaved",
    )
    .unwrap();
    {
        let store = f.shared.state.lock().unwrap();
        planner_adopt::adopt(&*store, SID, "next").unwrap();
    }
    let adopted = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert!(adopted.works["retry"].reconciliation.required);
    // Adoption retains custody gating even while the destination still awaits its
    // own execution authorization. The dedicated reconciliation test exercises dispatch.
    assert!(
        planner_workflow::begin_work(&f.shared, "next", "retry")
            .await
            .is_err()
    );
    assert_eq!(
        adopted.capacity.resumes["retry"].suspended.as_deref(),
        Some("missing prerequisite")
    );
    assert_eq!(adopted.releases["round"].stage(), Stage::Selected);
    planner_workflow::mutate(&f.shared, "next", |run| {
        planner_release::record(
            run,
            "round",
            &Checkpoint {
                stage: Stage::CandidatePassed,
                revision: revision.clone(),
                works: BTreeMap::new(),
                replaces: None,
                evidence: BTreeMap::from([("candidate-build".into(), "build.md".into())]),
            },
        )
    })
    .unwrap();
    // Simulate the destination save surviving a crash before source retirement.
    source.revision = planner_workflow::load(&f.shared, SID)
        .unwrap()
        .unwrap()
        .revision;
    planner_workflow::save(&f.shared, SID, &mut source).unwrap();
    let store = f.shared.state.lock().unwrap();
    planner_adopt::adopt(&*store, SID, "next").unwrap();
    assert_eq!(
        RunStore::load(&*store, "next").unwrap().unwrap().releases["round"].stage(),
        Stage::CandidatePassed
    );
    drop(store);
    let mut command = input_request(
        Some("adopted-resume"),
        "/implement continue admitted scope",
        false,
    );
    command.session_id = "next".into();
    planner_workflow::user_command(&f.shared, "next", &mut command).unwrap();
    assert_eq!(
        command.meta.as_ref().unwrap()["router_acp"]["planner_role"],
        "integrate-plan"
    );
    let resumed = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert!(resumed.works["retry"].reconciliation.required);
    assert_eq!(resumed.releases["round"].stage(), Stage::CandidatePassed);
}

#[tokio::test]
async fn ownership_handoffs_require_reconciliation_before_restarting_the_same_brief() {
    for kind in ["ownership_requested", "reassignment_required"] {
        let f = fixture(|_| {});
        admit(&f.shared, work("release-repair"));
        let (old, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, "release-repair")
            .await
            .unwrap();
        planner_workflow::record_handoff(
            &f.shared,
            SID,
            &old,
            kory_router::delegate_hook::Handoff {
                kind: kind.into(),
                message: "owned fixes pass; the suite blocker needs additional source ownership"
                    .into(),
            },
        )
        .unwrap();
        planner_workflow::attempt_ended(
            &f.shared,
            SID,
            &old,
            None,
            "requested parent ownership".into(),
            false,
        )
        .unwrap();
        let error = planner_workflow::begin_work(&f.shared, SID, "release-repair")
            .await
            .expect_err("the unchanged brief must not be replayed after an ownership request");
        assert!(error.contains("reconcile"));
        let mut corrected = work("release-repair");
        corrected.scope = "fix the named suite blocker in suite-fixture.cs".into();
        let revision = git(&workspace.path, &["rev-parse", "HEAD"]);
        let unchanged = planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Reconcile {
                key: "custody-only".into(),
                work: work("release-repair"),
                source_revision: revision.clone(),
                evidence: vec!["the same worktree is clean and pushed".into()],
            },
        )
        .await
        .unwrap_err();
        assert!(
            unchanged.contains("corrected scope"),
            "custody-only reconciliation replayed the unresolved request"
        );
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Reconcile {
                key: "resolve-request".into(),
                work: corrected,
                source_revision: revision.clone(),
                evidence: vec![
                    "parent resolved the exact request and preserved its qualified source".into(),
                ],
            },
        )
        .await
        .unwrap();
        let (current, _, _, prompt) =
            planner_workflow::begin_work(&f.shared, SID, "release-repair")
                .await
                .unwrap();
        assert_ne!(current.attempt_id, old.attempt_id);
        assert!(prompt.contains("named suite blocker"));
        assert_eq!(git(&workspace.path, &["rev-parse", "HEAD"]), revision);
        planner_workflow::record_handoff(
            &f.shared,
            SID,
            &old,
            kory_router::delegate_hook::Handoff {
                kind: kind.into(),
                message: "stale request".into(),
            },
        )
        .unwrap();
        assert!(
            !planner_workflow::load(&f.shared, SID)
                .unwrap()
                .unwrap()
                .works["release-repair"]
                .reconciliation
                .required
        );
    }
}

#[tokio::test]
async fn reconciliation_fences_old_briefs_and_pins_transferred_source() {
    let f = fixture(|_| {});
    admit(&f.shared, work("handoff"));
    let (old, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, "handoff")
        .await
        .unwrap();
    let mut updated = work("handoff");
    updated.scope = "carry the combined transferred repair, not the old three-file patch".into();
    std::fs::write(workspace.path.join("transfer.txt"), "preserved source\n").unwrap();
    git(&workspace.path, &["add", "transfer.txt"]);
    git(&workspace.path, &["commit", "--quiet", "-m", "transfer"]);
    let revision = git(&workspace.path, &["rev-parse", "HEAD"]);
    let operation = Operation::Reconcile {
        key: "handoff".into(),
        work: updated.clone(),
        source_revision: revision.clone(),
        evidence: vec!["preserved source reviewed against CONTINUE".into()],
    };
    assert!(
        planner_workflow::operate(&f.shared, SID, None, operation.clone())
            .await
            .unwrap_err()
            .contains("stop first")
    );
    planner_workflow::attempt_ended(&f.shared, SID, &old, None, "interrupted".into(), false)
        .unwrap();
    let old_notice = format!("handoff:{}", old.attempt_id);
    planner_workflow::mutate(&f.shared, SID, |run| {
        assert!(!run.wakes[&old_notice].acknowledged);
        run.wakes.insert(
            "audit:release:still-due".into(),
            planner_workflow::Wake {
                work_id: SID.into(),
                reason: "release evidence still required".into(),
                ..Default::default()
            },
        );
        run.works
            .get_mut("handoff")
            .unwrap()
            .reconciliation
            .required = true;
        Ok(())
    })
    .unwrap();
    assert!(
        planner_workflow::begin_work(&f.shared, SID, "handoff")
            .await
            .unwrap_err()
            .contains("reconciliation required")
    );
    assert!(
        planner_workflow::operate(&f.shared, SID, Some(&old), operation.clone())
            .await
            .is_err()
    );
    planner_workflow::operate(&f.shared, SID, None, operation.clone())
        .await
        .unwrap();
    assert!(
        planner_workflow::operate(&f.shared, SID, None, operation)
            .await
            .unwrap()
            .contains("replayed")
    );
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(
        run.wakes[&old_notice].acknowledged,
        "verified reconciliation must close the obsolete attempt notification before any new worker starts"
    );
    assert!(
        !run.wakes["audit:release:still-due"].acknowledged,
        "source reconciliation cannot acknowledge a release duty"
    );
    assert_eq!(
        run.works["handoff"].reconciliation.prior_specs,
        vec![work("handoff")]
    );
    assert!(run.works["handoff"].attempt.is_none());
    let (current, _, _, prompt) = planner_workflow::begin_work(&f.shared, SID, "handoff")
        .await
        .unwrap();
    assert_ne!(current.attempt_id, old.attempt_id);
    assert!(prompt.contains(&updated.scope) && prompt.contains(&revision));
    planner_workflow::attempt_ended(&f.shared, SID, &current, None, "interrupted".into(), false)
        .unwrap();
    assert!(
        !planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes[&format!("handoff:{}", current.attempt_id)]
            .acknowledged,
        "the next attempt's interruption must still notify the parent"
    );
    git(&workspace.path, &["reset", "--hard", "HEAD~1"]);
    assert!(
        planner_workflow::begin_work(&f.shared, SID, "handoff")
            .await
            .unwrap_err()
            .contains("reconciled source is not carried")
    );
}

#[tokio::test]
async fn historical_release_membership_resumes_clean_local_descendants_with_ended_custody() {
    use kory_router::planner_release::{Checkpoint, Release, Stage};

    let f = fixture(|_| {});
    let spec = work("release-recovery");
    admit(&f.shared, spec.clone());
    let (attempt, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, &spec.work_id)
        .await
        .unwrap();
    let path = &workspace.path;
    let released = current_revision(path);
    let commit = |message: &str| {
        git(
            path,
            &[
                "-c",
                "user.name=Planner Test",
                "-c",
                "user.email=planner-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                message,
            ],
        );
        current_revision(path)
    };
    let source = commit("preserved source after release");
    let branch = git(path, &["symbolic-ref", "HEAD"]);
    let release = |stage, revision: &str| {
        let works = BTreeMap::from([(spec.work_id.clone(), revision.to_owned())]);
        Release {
            candidate: revision.into(),
            works: works.clone(),
            checkpoints: vec![Checkpoint {
                stage,
                revision: revision.into(),
                works,
                replaces: None,
                evidence: BTreeMap::from([("fixture".into(), "release-receipt.md".into())]),
            }],
            superseded_by: None,
        }
    };
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.releases
            .insert("disposed".into(), release(Stage::Disposed, &released));
        run.releases
            .insert("abandoned".into(), release(Stage::Abandoned, &released));
        let work = run.works.get_mut(&spec.work_id).unwrap();
        work.artifact = Some(artifact(&released));
        work.reconciliation.source_revision = Some(source.clone());
        work.reconciliation.required = true;
        Ok(())
    })
    .unwrap();
    let reconcile = |key: &str, work: WorkSpec, source_revision: String| {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Reconcile {
                key: key.into(),
                work,
                source_revision,
                evidence: vec!["preserved-source.md".into()],
            },
        )
    };
    git(
        path,
        &["push", "--quiet", "origin", &format!("HEAD:{branch}")],
    );
    assert!(
        reconcile("live", spec.clone(), source.clone())
            .await
            .is_err()
    );
    planner_workflow::attempt_ended(&f.shared, SID, &attempt, None, "interrupted".into(), false)
        .unwrap();

    for (name, stage) in [("active", Stage::StagingPassed), ("failed", Stage::Failed)] {
        planner_workflow::mutate(&f.shared, SID, |run| {
            run.releases.insert(name.into(), release(stage, &released));
            Ok(())
        })
        .unwrap();
        assert!(
            reconcile(name, spec.clone(), source.clone()).await.is_err(),
            "{name}"
        );
        planner_workflow::mutate(&f.shared, SID, |run| {
            run.releases.remove(name);
            Ok(())
        })
        .unwrap();
    }
    // A failed round that another round replaced is history, so it stays in
    // place for the reconciliation below.
    planner_workflow::mutate(&f.shared, SID, |run| {
        let mut replaced = release(Stage::Failed, &released);
        replaced.superseded_by = Some("abandoned".into());
        run.releases.insert("replaced".into(), replaced);
        Ok(())
    })
    .unwrap();

    let mut changed_spec = spec.clone();
    changed_spec.scope.push_str("; additional work");
    assert!(
        reconcile("changed-brief", changed_spec, source.clone())
            .await
            .is_err()
    );
    std::fs::write(path.join("uncommitted.txt"), "local work").unwrap();
    assert!(
        reconcile("dirty", spec.clone(), source.clone())
            .await
            .is_err()
    );
    std::fs::remove_file(path.join("uncommitted.txt")).unwrap();

    // A sibling of the preserved source drops it. The rounds deployed it, so
    // the pushed tip may move forward from it but never rewind past it.
    git(path, &["reset", "--hard", &released]);
    let changed_source = commit("different revision");
    // Move the real remote through a different checkout. The worktree's
    // tracking ref still shows the original push.
    git(
        &f.repo,
        &["fetch", "--quiet", path.to_str().unwrap(), "HEAD"],
    );
    git(
        &f.repo,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("+FETCH_HEAD:{branch}"),
        ],
    );
    assert!(
        reconcile("changed-source", spec.clone(), changed_source.clone())
            .await
            .is_err()
    );
    git(path, &["reset", "--hard", &source]);
    assert!(
        reconcile("remote-drift", spec.clone(), source.clone())
            .await
            .is_err()
    );
    git(
        path,
        &[
            "push",
            "--quiet",
            "--force",
            "origin",
            &format!("HEAD:{branch}"),
        ],
    );

    // A clean pushed tip and a source pin do not resolve a competing artifact
    // that the closed rounds cannot account for.
    let competing = changed_source;
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works.get_mut(&spec.work_id).unwrap().artifact = Some(artifact(&competing));
        Ok(())
    })
    .unwrap();
    assert!(
        reconcile("conflicting-artifact", spec.clone(), source.clone())
            .await
            .is_err()
    );
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.releases
            .insert("competing".into(), release(Stage::Disposed, &competing));
        Ok(())
    })
    .unwrap();
    assert!(
        reconcile("uncarried-artifact", spec.clone(), source.clone())
            .await
            .is_err()
    );
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.releases.remove("competing");
        run.works.get_mut(&spec.work_id).unwrap().artifact = Some(artifact(&released));
        Ok(())
    })
    .unwrap();

    let pushed_source = source;
    let source = commit("local repair awaiting verification before push");
    assert!(
        reconcile("old-source", spec.clone(), pushed_source.clone())
            .await
            .is_err(),
        "the historical remote source cannot stand in for the current HEAD"
    );
    let before = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(before.works[&spec.work_id].reconciliation.required);
    assert!(
        before.works[&spec.work_id]
            .reconciliation
            .resume_custody
            .is_none()
    );
    reconcile("preserved-local", spec.clone(), source.clone())
        .await
        .unwrap();
    let after = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let work = &after.works[&spec.work_id];
    assert_eq!(work.spec, spec);
    assert!(!work.reconciliation.required);
    assert_eq!(work.reconciliation.source_revision, Some(source.clone()));
    let custody = work.reconciliation.resume_custody.as_ref().unwrap();
    assert_eq!(custody.source_revision, source);
    assert_eq!(custody.origin_revision, pushed_source);
    assert_eq!(custody.prior_attempt_id, attempt.attempt_id);
    assert!(after.receipts.contains_key(&custody.key));
    assert_eq!(custody.release_revisions.len(), before.releases.len());
    for (id, revision) in &custody.release_revisions {
        assert_eq!(before.releases[id].works[&spec.work_id], *revision);
    }
    assert!(
        work.artifact.is_none(),
        "the old artifact cannot qualify the new source"
    );
    let (next, resumed, _, _) = planner_workflow::begin_work(&f.shared, SID, &spec.work_id)
        .await
        .unwrap();
    assert_ne!(next.attempt_id, attempt.attempt_id);
    assert_eq!(resumed.path, workspace.path);
    assert_eq!(
        git(path, &["ls-remote", "--refs", "origin", &branch]),
        format!("{pushed_source}\t{branch}"),
        "resuming local work must not publish it"
    );
    git(
        path,
        &["push", "--quiet", "origin", &format!("HEAD:{branch}")],
    );
    let resumed_run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(
        resumed_run.works[&spec.work_id]
            .reconciliation
            .resume_custody
            .as_ref()
            .unwrap()
            .origin_revision,
        pushed_source,
        "a later legitimate push must not erase the verified local-only resume"
    );
    assert_eq!(
        serde_json::to_vec(&before.releases).unwrap(),
        serde_json::to_vec(&resumed_run.releases).unwrap(),
        "resuming from the current source must leave every release receipt byte-for-byte unchanged"
    );
}

/// Chordzy 2026-11-27: jam-lan-smoke reset its branch past a rejected artifact
/// to the last green base, and licensing merged staging onto its accepted
/// artifact. Both had round memberships and a pin the artifact did not descend
/// from, so reconcile refused "conflicting artifact and source revisions" and
/// neither child could ever submit its current artifact.
#[tokio::test]
async fn reconcile_accepts_source_past_a_rejected_artifact_or_descending_from_an_accepted_one() {
    use kory_router::planner_release::{Checkpoint, Release, Stage};

    let f = fixture(|_| {});
    let spec = work("custody-artifact");
    admit(&f.shared, spec.clone());
    let (attempt, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, &spec.work_id)
        .await
        .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &attempt, None, "interrupted".into(), false)
        .unwrap();
    let path = &workspace.path;
    let branch = git(path, &["symbolic-ref", "HEAD"]);
    let base = current_revision(path);
    let commit = |message: &str| {
        git(
            path,
            &[
                "-c",
                "user.name=Planner Test",
                "-c",
                "user.email=planner-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                message,
            ],
        );
        current_revision(path)
    };
    let pin = commit("an earlier preserved pin");
    git(path, &["reset", "--quiet", "--hard", &base]);
    let built = commit("the worker's artifact, not built on the pin");
    let set_custody = |accepted: bool| {
        planner_workflow::mutate(&f.shared, SID, |run| {
            let works = BTreeMap::from([(spec.work_id.clone(), base.clone())]);
            run.releases.insert(
                "abandoned".into(),
                Release {
                    candidate: base.clone(),
                    works: works.clone(),
                    checkpoints: vec![Checkpoint {
                        stage: Stage::Abandoned,
                        revision: base.clone(),
                        works,
                        replaces: None,
                        evidence: BTreeMap::from([("fixture".into(), "release-receipt.md".into())]),
                    }],
                    superseded_by: None,
                },
            );
            let work = run.works.get_mut(&spec.work_id).unwrap();
            work.status = WorkStatus::Interrupted;
            work.artifact = Some(artifact(&built));
            work.review = Some(planner_workflow::Review {
                revision: built.clone(),
                accepted,
                evidence: vec!["review.txt".into()],
                corrections: (!accepted).then(|| "rejected".into()),
            });
            work.reconciliation.source_revision = Some(pin.clone());
            work.reconciliation.required = true;
            Ok(())
        })
        .unwrap();
    };
    let push = |revision: &str| {
        git(path, &["reset", "--quiet", "--hard", revision]);
        git(
            path,
            &[
                "push",
                "--quiet",
                "--force",
                "origin",
                &format!("HEAD:{branch}"),
            ],
        );
    };
    let reconcile = |key: &str, source_revision: String| {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Reconcile {
                key: key.into(),
                work: spec.clone(),
                source_revision,
                evidence: vec!["preserved-source.md".into()],
            },
        )
    };

    // Negative control: an accepted artifact the source neither carries nor
    // follows is still a competing claim.
    set_custody(true);
    push(&base);
    assert!(
        reconcile("competing", base.clone())
            .await
            .unwrap_err()
            .contains("conflicting artifact and source")
    );

    // jam-lan-smoke: the rejected artifact was dropped for the last green base.
    set_custody(false);
    reconcile("rejected-dropped", base.clone()).await.unwrap();
    let (resumed, _, _, _) = planner_workflow::begin_work(&f.shared, SID, &spec.work_id)
        .await
        .expect("the child resumes to submit its current artifact");
    planner_workflow::attempt_ended(&f.shared, SID, &resumed, None, "interrupted".into(), false)
        .unwrap();

    // licensing: staging merged onto the accepted artifact and pushed.
    set_custody(true);
    git(path, &["reset", "--quiet", "--hard", &built]);
    let merged = commit("merge green staging");
    push(&merged);
    reconcile("accepted-carried", merged.clone()).await.unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let work = &run.works[&spec.work_id];
    assert_eq!(
        work.reconciliation.source_revision.as_deref(),
        Some(merged.as_str())
    );
    assert!(
        work.artifact.is_none(),
        "the new head needs its own fresh artifact"
    );
    assert_eq!(run.releases.len(), 1, "custody history is kept");
    planner_workflow::begin_work(&f.shared, SID, &spec.work_id)
        .await
        .expect("the child resumes as an implementer at its pushed head");
}

/// Chordzy 2026-11-28: five ended works could not be handed back. A worker's
/// artifact built on its pin read as a competing claim, a branch that moved
/// past recorded custody read as drift, a reassignment request answered with
/// a new pushed source was refused, and a production-passed round held its
/// continuing work frozen while its disposition waited on that same work.
#[tokio::test]
async fn historical_custody_moves_forward_rewinds_only_undeployed_and_releases_shipped_rounds() {
    use kory_router::planner_release::{Checkpoint, Release, Stage};

    let f = fixture(|_| {});
    let spec = work("custody-forward");
    admit(&f.shared, spec.clone());
    let (attempt, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, &spec.work_id)
        .await
        .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &attempt, None, "interrupted".into(), false)
        .unwrap();
    let path = &workspace.path;
    let branch = git(path, &["symbolic-ref", "HEAD"]);
    let commit = |message: &str| {
        git(
            path,
            &[
                "-c",
                "user.name=Planner Test",
                "-c",
                "user.email=planner-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                message,
            ],
        );
        current_revision(path)
    };
    let push = || {
        git(
            path,
            &[
                "push",
                "--quiet",
                "--force",
                "origin",
                &format!("HEAD:{branch}"),
            ],
        );
    };
    let release = |stages: &[Stage], revision: &str| {
        let works = BTreeMap::from([(spec.work_id.clone(), revision.to_owned())]);
        Release {
            candidate: revision.into(),
            works: works.clone(),
            checkpoints: stages
                .iter()
                .map(|stage| Checkpoint {
                    stage: *stage,
                    revision: revision.into(),
                    works: works.clone(),
                    replaces: None,
                    evidence: BTreeMap::from([("fixture".into(), "release-receipt.md".into())]),
                })
                .collect(),
            superseded_by: None,
        }
    };
    let reconcile = |key: &str, source_revision: String| {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Reconcile {
                key: key.into(),
                work: spec.clone(),
                source_revision,
                evidence: vec!["preserved-source.md".into()],
            },
        )
    };
    let ended_attempt = planner_workflow::load(&f.shared, SID)
        .unwrap()
        .unwrap()
        .works[&spec.work_id]
        .attempt
        .clone();
    assert!(ended_attempt.as_ref().is_some_and(|attempt| attempt.ended));
    let base = current_revision(path);
    let pinned = commit("pinned source");
    let accepted = commit("accepted artifact on the pin");
    let docs = commit("docs-only commit past the accepted artifact");
    push();
    let set_custody = |artifact_revision: &str, handoff: Option<&str>| {
        planner_workflow::mutate(&f.shared, SID, |run| {
            let work = run.works.get_mut(&spec.work_id).unwrap();
            work.artifact = Some(artifact(artifact_revision));
            work.reconciliation.source_revision = Some(pinned.clone());
            work.reconciliation.required = true;
            work.status = WorkStatus::Interrupted;
            work.attempt = ended_attempt.clone();
            work.handoff = handoff.map(|kind| kory_router::delegate_hook::Handoff {
                kind: kind.into(),
                message: "the worker cannot continue on the recorded source".into(),
            });
            Ok(())
        })
        .unwrap();
    };

    // Abandoned rounds selected the pin; the worker's newer artifact and a
    // later docs commit carry it, so the pushed tip moves custody forward.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.releases.insert(
            "abandoned".into(),
            release(&[Stage::Selected, Stage::Abandoned], &pinned),
        );
        Ok(())
    })
    .unwrap();
    set_custody(&accepted, Some("waiting"));
    reconcile("forward", docs.clone()).await.unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let work = &run.works[&spec.work_id];
    assert_eq!(work.reconciliation.source_revision, Some(docs.clone()));
    assert!(work.artifact.is_none(), "the moved tip needs fresh review");
    assert!(work.reconciliation.released.is_empty());

    // A reassignment request is answered by a new pushed source, never by
    // re-dispatching the unchanged custody it refused.
    set_custody(&docs, Some("reassignment_required"));
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .get_mut(&spec.work_id)
            .unwrap()
            .reconciliation
            .source_revision = Some(docs.clone());
        Ok(())
    })
    .unwrap();
    assert!(
        reconcile("unchanged-reassignment", docs.clone())
            .await
            .unwrap_err()
            .contains("reassignment")
    );
    let answered = commit("answers the reassignment request");
    push();
    reconcile("answered-reassignment", answered.clone())
        .await
        .unwrap();

    // A parked worker asks for a corrected brief on unchanged source: the
    // request, not the released custody, decides the new scope.
    set_custody(&answered, Some("reassignment_required"));
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works
            .get_mut(&spec.work_id)
            .unwrap()
            .reconciliation
            .source_revision = Some(answered.clone());
        Ok(())
    })
    .unwrap();
    let rescope = |key: &str, work: WorkSpec| {
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Reconcile {
                key: key.into(),
                work,
                source_revision: answered.clone(),
                evidence: vec!["preserved-source.md".into()],
            },
        )
    };
    let mut moved_guide = spec.clone();
    moved_guide.scope = "the parked remainder".into();
    moved_guide.external_id = Some("Docs/Plans/OTHER.md".into());
    assert!(rescope("moved-guide", moved_guide).await.is_err());
    let mut corrected = spec.clone();
    corrected.scope = "the parked remainder after staging passes".into();
    rescope("corrected-scope", corrected.clone()).await.unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.works[&spec.work_id].spec, corrected);
    // Restore the original brief for the remaining custody cases.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.works.get_mut(&spec.work_id).unwrap().spec = spec.clone();
        Ok(())
    })
    .unwrap();

    // Rewinding past custody no round ever deployed is the worker's call.
    git(path, &["reset", "--hard", &base]);
    let rewound = commit("rewound onto green staging");
    push();
    set_custody(&accepted, Some("reassignment_required"));
    reconcile("undeployed-rewind", rewound.clone())
        .await
        .unwrap();

    // Once a round deployed it, the same rewind is refused.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.releases.insert(
            "deployed".into(),
            release(
                &[
                    Stage::Selected,
                    Stage::CandidatePassed,
                    Stage::StagingDeployed,
                    Stage::Failed,
                ],
                &pinned,
            ),
        );
        run.releases.get_mut("deployed").unwrap().superseded_by = Some("abandoned".into());
        Ok(())
    })
    .unwrap();
    set_custody(&accepted, Some("reassignment_required"));
    assert!(
        reconcile("deployed-rewind", rewound.clone())
            .await
            .unwrap_err()
            .contains("cannot be rewound")
    );

    // A production-passed round shipped the accepted artifact. The work that
    // continued past it reconciles forward, and the round can then be disposed.
    git(path, &["reset", "--hard", &docs]);
    let continued = commit("continued after production");
    push();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.releases.remove("deployed");
        run.releases.insert(
            "shipped".into(),
            release(
                &[
                    Stage::Selected,
                    Stage::CandidatePassed,
                    Stage::StagingDeployed,
                    Stage::StagingPassed,
                    Stage::ProductionMerged,
                    Stage::ProductionDeployed,
                    Stage::ProductionPassed,
                ],
                &accepted,
            ),
        );
        Ok(())
    })
    .unwrap();
    set_custody(&accepted, Some("reassignment_required"));
    let dispose = |run: &mut planner_workflow::PlannerRun| {
        kory_router::planner_release::record(
            run,
            "shipped",
            &Checkpoint {
                stage: Stage::Disposed,
                revision: accepted.clone(),
                works: BTreeMap::new(),
                replaces: None,
                evidence: BTreeMap::from([("disposition-commit".into(), "disposition.md".into())]),
            },
        )
    };
    planner_workflow::mutate(&f.shared, SID, |run| {
        assert!(dispose(run).unwrap_err().contains("integration receipt"));
        Ok(())
    })
    .unwrap();
    reconcile("shipped-forward", continued.clone())
        .await
        .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(
        run.works[&spec.work_id].reconciliation.released,
        BTreeMap::from([("shipped".to_string(), accepted.clone())])
    );
    planner_workflow::mutate(&f.shared, SID, |run| dispose(run)).unwrap();
}

#[tokio::test]
async fn obsolete_worker_retirement_is_verified_terminal_and_not_integration() {
    let temp = tempfile::tempdir().unwrap();
    let verdict = temp.path().join("verdict");
    std::fs::write(&verdict, "legacy").unwrap();
    let f = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "cat >/dev/null; test \"$(cat '{}')\" = ok && echo '{{\"verified_action\":\"retire\"}}'; exit 0",
                    verdict.display()
                ),
            ],
            timeout_ms: 5_000,
        });
    });
    admit(&f.shared, work("release-old"));
    let (attempt, workspace, _, _) = planner_workflow::begin_work(&f.shared, SID, "release-old")
        .await
        .unwrap();
    let operation = Operation::Retire {
        key: "retire-old".into(),
        work_id: "release-old".into(),
        reason: "parent now owns releases; source and proof remain owed".into(),
        evidence: BTreeMap::from([("parent-takeover".into(), "evidence.md".into())]),
    };
    assert!(
        planner_workflow::operate(&f.shared, SID, None, operation.clone())
            .await
            .is_err()
    );
    planner_workflow::attempt_ended(&f.shared, SID, &attempt, None, "stopped".into(), false)
        .unwrap();
    let branch = "observation:ci:release-old";
    let neighbors = [
        "observation:ci:release-old-followup",
        "observation:ci:staging",
        "observation:ci:production",
        "delegate-failed:b-123",
    ];
    let pending = || planner_workflow::Wake {
        work_id: SID.into(),
        reason: "failed".into(),
        ..Default::default()
    };
    planner_workflow::mutate(&f.shared, SID, |run| {
        for id in [branch].into_iter().chain(neighbors) {
            run.wakes.insert(id.into(), pending());
        }
        Ok(())
    })
    .unwrap();
    assert!(
        planner_workflow::operate(&f.shared, SID, None, operation.clone())
            .await
            .unwrap_err()
            .contains("explicitly acknowledge")
    );
    assert!(
        !planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes[branch]
            .acknowledged
    );
    std::fs::write(&verdict, "ok").unwrap();
    planner_workflow::operate(&f.shared, SID, None, operation.clone())
        .await
        .unwrap();
    assert!(
        planner_workflow::operate(&f.shared, SID, None, operation)
            .await
            .unwrap()
            .contains("replayed")
    );
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let retired = &run.works["release-old"];
    assert_eq!(retired.status, WorkStatus::Retired);
    assert!(run.wakes[branch].acknowledged);
    assert!(run.wakes[branch].retired_ci_at_ms.is_some());
    for id in neighbors {
        assert!(!run.wakes[id].acknowledged, "retirement consumed {id}");
    }
    // A repository audit started before the retirement can arrive afterwards.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.wakes.insert(branch.into(), pending());
        Ok(())
    })
    .unwrap();
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes[branch]
            .acknowledged
    );
    assert!(retired.integration.is_none() && retired.artifact.is_none() && workspace.path.exists());
    assert!(
        planner_workflow::begin_work(&f.shared, SID, "release-old")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_an_active_release_membership_blocks_retirement() {
    use kory_router::planner_release::{Checkpoint, Release, Stage};

    let temp = tempfile::tempdir().unwrap();
    let called = temp.path().join("called");
    let f = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "cat > '{}'; echo '{{\"verified_action\":\"retire\"}}'",
                    called.display()
                ),
            ],
            timeout_ms: 5_000,
        });
    });
    let revision = "a".repeat(40);
    let cases = [
        ("selected", Stage::Selected, None, false),
        ("deployed", Stage::StagingPassed, None, false),
        ("failed", Stage::Failed, None, false),
        ("replaced", Stage::Failed, Some("next"), true),
        ("abandoned", Stage::Abandoned, None, true),
        ("disposed", Stage::Disposed, None, true),
    ];
    for (name, stage, superseded_by, retires) in cases {
        let _ = std::fs::remove_file(&called);
        admit(&f.shared, work(name));
        let release_id = format!("round-{name}");
        planner_workflow::mutate(&f.shared, SID, |run| {
            let works = BTreeMap::from([(name.to_string(), revision.clone())]);
            run.releases.insert(
                release_id.clone(),
                Release {
                    candidate: revision.clone(),
                    works: works.clone(),
                    checkpoints: vec![Checkpoint {
                        stage,
                        revision: revision.clone(),
                        works,
                        replaces: None,
                        evidence: BTreeMap::from([("fixture".into(), "receipt.md".into())]),
                    }],
                    superseded_by: superseded_by.map(Into::into),
                },
            );
            Ok(())
        })
        .unwrap();
        let before = planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .releases;
        let result = planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::Retire {
                key: format!("retire-{name}"),
                work_id: name.into(),
                reason: "another assignment owns this scope".into(),
                evidence: BTreeMap::from([("parent-takeover".into(), "evidence.md".into())]),
            },
        )
        .await;
        // Repository policy still decides every retirement the router allows.
        assert_eq!(called.exists(), retires, "{name}: host check");
        let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
        if retires {
            result.unwrap();
            assert_eq!(run.works[name].status, WorkStatus::Retired, "{name}");
        } else {
            assert!(result.unwrap_err().contains(&release_id), "{name}");
            assert_eq!(run.works[name].status, WorkStatus::Admitted, "{name}");
        }
        assert_eq!(before, run.releases, "{name}: release receipts");
    }
}

#[tokio::test]
async fn retirement_supplies_the_successor_from_the_same_durable_run() {
    let temp = tempfile::tempdir().unwrap();
    let captured = temp.path().join("request.json");
    let f = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "cat > '{}'; echo '{{\"verified_action\":\"retire\"}}'",
                    captured.display()
                ),
            ],
            timeout_ms: 5_000,
        });
    });
    admit(&f.shared, work("old"));
    admit(&f.shared, work("successor"));
    let operation = |id: &str| Operation::Retire {
        key: format!("retire-via-{id}"),
        work_id: "old".into(),
        reason: "successor preserves the scope; host checks source".into(),
        evidence: BTreeMap::from([("superseded-by".into(), id.into())]),
    };
    for invalid in ["old", "missing"] {
        assert!(
            planner_workflow::operate(&f.shared, SID, None, operation(invalid))
                .await
                .is_err()
        );
        assert!(!captured.exists(), "invalid identity reached the host");
    }
    planner_workflow::operate(&f.shared, SID, None, operation("successor"))
        .await
        .unwrap();
    let request: serde_json::Value =
        serde_json::from_slice(&std::fs::read(captured).unwrap()).unwrap();
    assert_eq!(request["assignment"]["spec"]["work_id"], "old");
    assert_eq!(
        request["successor_assignment"]["spec"]["work_id"],
        "successor"
    );
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.works["old"].status, WorkStatus::Retired);
    assert_eq!(run.works["successor"].status, WorkStatus::Admitted);
    assert!(run.works["old"].integration.is_none());
}

#[tokio::test]
async fn implement_retries_adoption_after_the_previous_router_finishes_draining() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Draining;
        run.owner = Some(planner_workflow::RunOwner::current());
        Ok(())
    })
    .unwrap();
    let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "next").unwrap();
    planner_workflow::mutate(&f.shared, "next", |run| {
        run.phase = kory_router::config::PlannerPhase::Implementation;
        run.execution_request = Some("implement".into());
        Ok(())
    })
    .unwrap();
    {
        let store = f.shared.state.lock().unwrap();
        assert!(planner_adopt::adopt_on_implement(&*store, "next").is_none());
    }
    // The old owner must keep its state while it is still alive.
    kory_router::planner_capacity::tick(&f.shared, "next", chrono::Utc::now().timestamp()).await;
    assert!(
        planner_workflow::load(&f.shared, "next")
            .unwrap()
            .unwrap()
            .works
            .is_empty()
    );
    let refused = planner_workflow::operate(
        &f.shared,
        "next",
        None,
        Operation::Admit {
            key: "premature-admit".into(),
            work: work("premature"),
        },
    )
    .await
    .unwrap_err();
    assert!(refused.contains("adoption"));
    f.shared.sessions.lock().unwrap().remove(SID);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    // No repeated implement command, monitor input or manual adopt-run.
    kory_router::planner_capacity::tick(&f.shared, "next", chrono::Utc::now().timestamp() + 15)
        .await;
    let adopted = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert_eq!(
        adopted
            .works
            .get("work-1")
            .and_then(|w| w.artifact.as_ref())
            .map(|a| &a.revision),
        Some(&revision)
    );
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Superseded
    );
    assert!(adopted.capacity.pending_adoption.is_none());
}

fn pending_source(shared: &Arc<Shared>, status: RunStatus, superseded_by: Option<&str>) {
    let persisted = shared.state.lock().unwrap().get(SID).unwrap();
    shared
        .state
        .lock()
        .unwrap()
        .upsert("source".into(), persisted);
    let mut source = planner_workflow::load(shared, SID).unwrap().unwrap();
    source.revision = 0;
    source.status = status;
    source.superseded_by = superseded_by.map(str::to_string);
    source.owner = Some(planner_workflow::RunOwner::current());
    planner_workflow::save(shared, "source", &mut source).unwrap();
    planner_workflow::mutate(shared, SID, |run| {
        run.capacity.pending_adoption = Some("source".into());
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn terminal_adoption_source_clears_itself_and_capacity_still_fills_slots() {
    for (status, successor, expected) in [
        (
            RunStatus::Superseded,
            Some("third-session"),
            "superseded by session third-session",
        ),
        (RunStatus::Cancelled, None, "Cancelled"),
        (RunStatus::Complete, None, "Complete"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let called = tmp.path().join("capacity.json");
        let f = fixture(|cfg| capacity_host(cfg, host_script(&["a"], &called), 1000, 1000000));
        authorize(&f.shared);
        pending_source(&f.shared, status, successor);
        let last = parent_turn_ended(&f.shared);
        tick(&f.shared, last + 61).await;
        let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
        assert!(run.capacity.pending_adoption.is_none());
        assert!(run.wakes["adoption:handoff"].reason.contains(expected));
        assert!(called.exists() && !wakes_with(&f.shared, "capacity:").is_empty());
    }
}

#[tokio::test]
async fn missing_adoption_source_clears_itself() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.capacity.pending_adoption = Some("deleted-session".into());
        Ok(())
    })
    .unwrap();
    tick(&f.shared, chrono::Utc::now().timestamp()).await;
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.capacity.pending_adoption.is_none());
    assert!(run.wakes["adoption:handoff"].reason.contains("disappeared"));
}

#[tokio::test]
async fn cancellation_census_is_read_only_and_counts_live_workers_and_admissible_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(|cfg| {
        cfg.delegation.max_concurrent = 3;
        capacity_host(
            cfg,
            host_script(&["a", "b"], &tmp.path().join("capacity.json")),
            1000,
            1000000,
        );
    });
    admit(&f.shared, work("running"));
    planner_workflow::begin_work(&f.shared, SID, "running")
        .await
        .unwrap();
    let now = parent_turn_ended(&f.shared);
    tick(&f.shared, now).await;
    let before = planner_workflow::load(&f.shared, SID)
        .unwrap()
        .unwrap()
        .revision;
    let census =
        kory_router::planner_shutdown::status(&f.shared, &json!({"sessionId":SID})).unwrap();
    assert_eq!(census, json!({"status":"running","live":1,"admissible":2}));
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .revision,
        before
    );
}

#[tokio::test]
async fn pending_adoption_only_blocks_admission_and_retries_every_fifteen_seconds() {
    let tmp = tempfile::tempdir().unwrap();
    let capacity = tmp.path().join("capacity.json");
    let log = tmp.path().join("audit.jsonl");
    let reply = tmp.path().join("audit.json");
    std::fs::write(&reply, defects(&["STAGING_IDLE", "DATADOG_DUE"])).unwrap();
    let f = fixture(|cfg| {
        capacity_host(cfg, host_script(&["a"], &capacity), 1000, 1000000);
        audit_host(cfg, audit_script(&reply, &log));
    });
    admit(&f.shared, work("stopped"));
    let (worker, _, _, _) = planner_workflow::begin_work(&f.shared, SID, "stopped")
        .await
        .unwrap();
    planner_workflow::attempt_ended(&f.shared, SID, &worker, None, "interrupted".into(), true)
        .unwrap();
    pending_source(&f.shared, RunStatus::Draining, None);
    let now = parent_turn_ended(&f.shared) + 61;
    tick(&f.shared, now).await;
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.capacity.resumes.contains_key("stopped"));
    assert_eq!(run.capacity.audit.as_ref().unwrap().defects.len(), 2);
    assert!(!host_calls(&log).is_empty());
    assert!(!wakes_with(&f.shared, "audit:").is_empty());
    assert!(!capacity.exists(), "only admission waits");
    assert!(
        run.wakes["adoption:handoff"]
            .reason
            .contains(&format!("pid {}", std::process::id()))
    );
    // A source transition is deliberately not loaded until the next retry.
    planner_workflow::mutate(&f.shared, "source", |run| {
        run.superseded_by = Some("third".into());
        Ok(())
    })
    .unwrap();
    for offset in 1..15 {
        tick(&f.shared, now + offset).await;
    }
    let pending = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(pending.capacity.pending_adoption.is_some());
    assert_eq!(pending.capacity.last_adoption_retry_at, now);
    let notices = f
        .shared
        .with_session(SID, |s| {
            s.pending_disclosure
                .iter()
                .filter(|s| s.contains("Adoption of source is waiting"))
                .count()
        })
        .unwrap();
    assert_eq!(notices, 1);
    tick(&f.shared, now + 15).await;
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .pending_adoption
            .is_none()
    );
    assert!(capacity.exists());
}

#[tokio::test]
async fn turn_end_excludes_commands_and_wake_acknowledgment_resolves_input() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    for (id, origin) in [
        ("operator-message", false),
        ("monitor-message", true),
        ("command", false),
    ] {
        let mut request = input_request(Some(id), "input text", false);
        if origin {
            request.meta =
                serde_json::from_value(json!({"router_acp":{"input_id":id,"agent_origin":true}}))
                    .ok();
        }
        planner_workflow::record_steered_input(&f.shared, SID, &request).unwrap();
    }
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.commands.insert("command".into());
        Ok(())
    })
    .unwrap();
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(!run.wakes.contains_key("input:command"));
    assert!(
        run.wakes["input:operator-message"]
            .reason
            .contains("origin: human")
    );
    assert!(
        run.wakes["input:monitor-message"]
            .reason
            .contains("origin: agent")
    );
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::AcknowledgeWake {
            key: "ack-via-wake".into(),
            wake_id: "input:operator-message".into(),
        },
    )
    .await
    .unwrap();
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, chrono::Utc::now().timestamp());
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(run.inputs["operator-message"].acknowledged);
    assert!(run.wakes["input:operator-message"].acknowledged);
}

#[tokio::test]
async fn adopted_input_is_historical_and_one_wake_acknowledgment_closes_both_records() {
    for (stale_queue, owned, acknowledgment) in [
        (false, false, "wake"),
        (true, false, "wake"),
        (false, true, "wake"),
        (true, true, "input"),
        (false, true, "reply"),
    ] {
        let f = fixture(|_| {});
        authorize(&f.shared);
        if owned {
            planner_workflow::operate(
                &f.shared,
                SID,
                None,
                Operation::Admit {
                    key: "admit-owner".into(),
                    work: work("original-owner"),
                },
            )
            .await
            .unwrap();
        }
        let request = input_request(
            Some("old-message"),
            "previously handled operator request",
            false,
        );
        planner_workflow::record_steered_input(&f.shared, SID, &request).unwrap();
        let pending = input_request(
            Some("never-delivered"),
            "still needs its first delivery",
            false,
        );
        planner_workflow::observe_input(&f.shared, SID, &pending).unwrap();
        planner_workflow::mutate(&f.shared, SID, |run| {
            if owned {
                // Assigned before the old parent exited; never delivered to the child.
                run.inputs.get_mut("old-message").unwrap().owner = Some("original-owner".into());
            }
            run.parent_queue.push(planner_workflow::QueuedParentInput {
                input_id: "never-delivered".into(),
                request: pending.clone(),
            });
            if stale_queue {
                run.parent_queue.push(planner_workflow::QueuedParentInput {
                    input_id: "old-message".into(),
                    request: request.clone(),
                });
            }
            run.owner = Some(planner_workflow::RunOwner {
                pid: u32::MAX,
                started_at_ms: 1,
            });
            Ok(())
        })
        .unwrap();
        let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
        f.shared
            .state
            .lock()
            .unwrap()
            .upsert("next".into(), persisted.clone());
        f.shared.sessions.lock().unwrap().insert(
            "next".into(),
            RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
        );
        planner_workflow::ensure(&f.shared, "next").unwrap();
        f.shared.sessions.lock().unwrap().remove(SID); // The old router exited.
        kory_router::planner_adopt::adopt(f.shared.as_ref(), SID, "next").unwrap();
        let run = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
        assert_eq!(
            run.inputs["old-message"].replayed_from.as_deref(),
            Some(SID)
        );
        assert!(run.wakes["input:old-message"].reason.contains("HISTORICAL"));
        assert_eq!(run.parent_queue.len(), 1);
        assert_eq!(run.parent_queue[0].input_id, "never-delivered");
        assert!(
            run.inputs["never-delivered"].replayed_from.is_none(),
            "never discard an undelivered request"
        );
        let ids = vec!["old-message".into()];
        let blocks = planner_workflow::parent_input_blocks(&f.shared, "next", &ids).unwrap();
        let ContentBlock::Text(text) = &blocks[0] else {
            panic!("historical header missing")
        };
        assert!(text.text.starts_with("[HISTORICAL input: old-message"));
        assert!(text.text.contains(&format!("replayed_from: {SID}")));
        assert!(
            text.text
                .contains("acknowledge it, do not answer or act on it again")
        );
        let ack = || Operation::AcknowledgeWake {
            key: "ack-history-once".into(),
            wake_id: "input:old-message".into(),
        };
        assert!(
            planner_workflow::operate(&f.shared, "next", None, ack())
                .await
                .is_err(),
            "adoption is not delivery to the new parent"
        );
        planner_workflow::queue_delivery(&f.shared, "next", "next", "next", ids.clone());
        planner_workflow::confirm_delivery(&f.shared, "next").unwrap();
        if acknowledgment == "reply" {
            planner_workflow::acknowledge_answered_inputs(&f.shared, "next", true).unwrap();
        } else {
            let operation = if acknowledgment == "input" {
                Operation::AcknowledgeInput {
                    key: "ack-history-once".into(),
                    input_id: "old-message".into(),
                    owner: None,
                }
            } else {
                ack()
            };
            planner_workflow::operate(&f.shared, "next", None, operation)
                .await
                .unwrap();
        }
        let run = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
        assert!(
            run.inputs["old-message"].acknowledged && run.wakes["input:old-message"].acknowledged
        );
        assert_eq!(
            run.inputs["old-message"].owner.as_deref(),
            owned.then_some("original-owner")
        );
        assert!(
            !run.inputs["old-message"]
                .delivered_to
                .contains("original-owner"),
            "parent reconciliation must not invent child delivery"
        );
        assert!(!run.inputs["never-delivered"].acknowledged);
        assert!(
            planner_workflow::parent_input_blocks(&f.shared, "next", &ids)
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn adoption_skips_resolved_inputs_even_when_old_wakes_and_queue_entries_remain() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    kory_router::planner_input::send(&store, SID, &f.repo, "resolved", "already handled").unwrap();
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.inputs.get_mut("resolved").unwrap().acknowledged = true;
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    let persisted = store.get(SID).unwrap();
    store.upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "next").unwrap();
    let report = kory_router::planner_adopt::adopt(&store, SID, "next").unwrap();
    let next = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert!(next.inputs["resolved"].resolved());
    assert!(!next.wakes.contains_key("input:resolved"));
    assert!(next.parent_queue.is_empty() && report.operator_inputs.is_empty());
}

// Chordzy 2026-11-20 09:43Z: a restart adopted the previous run, which was itself still waiting to
// adopt the run holding every work; that pending handoff was dropped and 878 works were stranded.
#[tokio::test]
async fn adopting_a_run_continues_the_adoption_it_was_awaiting() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.capacity.pending_adoption = Some("older".into());
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    let persisted = store.get(SID).unwrap();
    store.upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "next").unwrap();
    planner_workflow::mutate(&f.shared, "next", |run| {
        run.capacity.pending_adoption = None;
        Ok(())
    })
    .unwrap();
    kory_router::planner_adopt::adopt(&store, SID, "next").unwrap();
    let next = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert_eq!(next.capacity.pending_adoption.as_deref(), Some("older"));
    assert!(next.wakes["adoption:handoff"].reason.contains("older"));
}

#[tokio::test]
async fn explicit_implement_adopts_a_cleanly_drained_run_without_losing_accepted_work() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Paused;
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    let empty = planner_workflow::ensure(&f.shared, "next").unwrap();
    assert!(
        empty.works.is_empty(),
        "ordinary session loading must not resume a paused run"
    );
    {
        let store = f.shared.state.lock().unwrap();
        let report = planner_adopt::adopt_on_implement(&*store, "next").unwrap();
        assert_eq!(report.works.len(), 1);
    }
    let adopted = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert_eq!(adopted.works["work-1"].status, WorkStatus::Finished);
    assert_eq!(
        adopted.works["work-1"].artifact.as_ref().unwrap().revision,
        revision
    );
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Superseded
    );
}

#[tokio::test]
async fn explicit_implement_skips_a_newer_plain_chat_run_in_the_same_checkout() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    finished_work(&f.shared).await;
    let dead = planner_workflow::RunOwner {
        pid: u32::MAX,
        started_at_ms: 1,
    };
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Paused;
        run.owner = Some(dead);
        Ok(())
    })
    .unwrap();
    let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
    // An ordinary chat in the checkout, updated after the paused run: it has
    // only the empty planning run every coordinator session gets.
    let mut chat = persisted.clone();
    chat.updated_at = Some(persisted.updated_at.unwrap_or(0) + 1_000);
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert("chat".into(), chat.clone());
    f.shared.sessions.lock().unwrap().insert(
        "chat".into(),
        RouterSession::rehydrated(&f.shared.cfg, &chat, Vec::new()),
    );
    let plain = planner_workflow::ensure(&f.shared, "chat").unwrap();
    assert!(plain.execution_request.is_none() && plain.works.is_empty());
    f.shared.sessions.lock().unwrap().remove("chat");
    planner_workflow::mutate(&f.shared, "chat", |run| {
        run.owner = Some(dead);
        Ok(())
    })
    .unwrap();
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert("next".into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        "next".into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, "next").unwrap();
    {
        let store = f.shared.state.lock().unwrap();
        let report = planner_adopt::adopt_on_implement(&*store, "next").unwrap();
        assert_eq!(report.from, SID);
        assert_eq!(report.works.len(), 1);
    }
    let chat_run = planner_workflow::load(&f.shared, "chat").unwrap().unwrap();
    assert_eq!(chat_run.status, RunStatus::Running);
    assert!(chat_run.superseded_by.is_none());
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .superseded_by
            .as_deref(),
        Some("next")
    );
}

// The native implement-all watcher's guarantees (`planner_guard`) and the
// `/shutdown` drain (`planner_shutdown`)
// ---------------------------------------------------------------------------

fn audit_host(cfg: &mut Config, script: String) {
    cfg.routers.planner.audit = Some(PlannerAuditConfig {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), script],
        timeout_ms: 5_000,
        interval_secs: 60,
    });
}

/// A fake audit host: appends each request to `log` (one per line) and
/// answers whatever `reply` holds at that moment.
fn audit_script(reply: &Path, log: &Path) -> String {
    format!(
        "cat >> '{log}'; echo >> '{log}'; cat '{reply}'",
        log = log.display(),
        reply = reply.display()
    )
}

fn host_calls(log: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn defects(codes: &[&str]) -> String {
    json!({"defects": codes
        .iter()
        .map(|code| json!({"code": code, "detail": format!("{code} detail")}))
        .collect::<Vec<_>>()})
    .to_string()
}

async fn status_json(shared: &Arc<Shared>) -> serde_json::Value {
    serde_json::from_str(
        &planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Status {
                works_only: false,
                offset: 0,
                work_id: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap()
}

fn set_status(shared: &Arc<Shared>, status: RunStatus) {
    planner_workflow::mutate(shared, SID, |run| {
        run.status = status;
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn actionable_audit_cannot_be_acknowledged_until_fresh_evidence_clears_it() {
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("audit-log");
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    authorize(&f.shared);
    for wake in ["audit:release:due", "gate:due", "worker:unrelated"] {
        planner_workflow::mutate(&f.shared, SID, |run| {
            run.wakes.insert(
                wake.into(),
                planner_workflow::Wake {
                    work_id: SID.into(),
                    reason: "repository duty".into(),
                    ..Default::default()
                },
            );
            Ok(())
        })
        .unwrap();
    }
    std::fs::write(
        &reply,
        json!({"defects":[{"code":"NEXT_MERGE_DUE", "blocks_acknowledgement":true}]}).to_string(),
    )
    .unwrap();
    let ack = |wake: &str| Operation::AcknowledgeWake {
        key: format!("ack-{wake}"),
        wake_id: wake.into(),
    };
    for wake in ["audit:release:due", "gate:due"] {
        assert!(
            planner_workflow::operate(&f.shared, SID, None, ack(wake))
                .await
                .is_err()
        );
        assert!(
            !planner_workflow::load(&f.shared, SID)
                .unwrap()
                .unwrap()
                .wakes[wake]
                .acknowledged
        );
    }
    planner_workflow::operate(&f.shared, SID, None, ack("worker:unrelated"))
        .await
        .unwrap();
    assert_eq!(
        host_calls(&log).len(),
        2,
        "ordinary receipt acknowledgement must not re-poll CI"
    );
    // A pending build is advisory to this guard; only actionable duties block.
    std::fs::write(&reply, defects(&["CI_PENDING"])).unwrap();
    planner_workflow::operate(&f.shared, SID, None, ack("audit:release:due"))
        .await
        .unwrap();
    // Unknown evidence cannot silently dismiss a previously actionable gate.
    std::fs::write(&reply, "not-json").unwrap();
    assert!(
        planner_workflow::operate(&f.shared, SID, None, ack("gate:due"))
            .await
            .is_err()
    );
    std::fs::write(&reply, defects(&[])).unwrap();
    planner_workflow::operate(&f.shared, SID, None, ack("gate:due"))
        .await
        .unwrap();
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .wakes["gate:due"]
            .acknowledged
    );
}

#[tokio::test]
async fn repeated_idle_duty_survives_turn_end_until_a_fresh_audit_clears_it() {
    use kory_router::planner_guard;
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("audit-log");
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    authorize(&f.shared);
    let at = parent_turn_ended(&f.shared) + 10;
    std::fs::write(
        &reply,
        json!({"defects":[
            {"code":"IDLE_UNDER_LIMIT","detail":"live=0/50","urgent":true},
            {"code":"DISPATCH_DUE","urgent":true,"blocks_acknowledgement":true}
        ]})
        .to_string(),
    )
    .unwrap();
    planner_guard::parent_turn_ended(&f.shared, SID, at);
    tick(&f.shared, at).await;
    let gates = || {
        wakes_with(&f.shared, "gate:")
            .into_iter()
            .filter(|(_, wake)| !wake.acknowledged)
            .collect::<Vec<_>>()
    };
    let first = gates();
    assert_eq!(first.len(), 1);
    assert!(first[0].1.reason.contains("DISPATCH_DUE"));
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.wakes.get_mut(&first[0].0).unwrap().deliveries = 1;
        Ok(())
    })
    .unwrap();
    planner_guard::parent_turn_ended(&f.shared, SID, at + 61);
    tick(&f.shared, at + 61).await;
    assert_eq!(gates().len(), 1);
    assert_eq!(gates()[0].0, first[0].0);
    std::fs::write(&reply, "not-json").unwrap();
    planner_guard::audit_tick(&f.shared, SID, at + 122).await;
    assert_eq!(gates().len(), 1);
    std::fs::write(&reply, defects(&["CI_PENDING"])).unwrap();
    planner_guard::audit_tick(&f.shared, SID, at + 183).await;
    assert!(gates().is_empty());
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works
            .is_empty()
    );
}

#[tokio::test]
async fn starting_a_correction_supersedes_queued_and_late_dispatch_advice() {
    use kory_router::planner_guard::{audit_findings, audit_tick, audit_wake, gate_tick};
    let response = json!({"defects":[
        {"code":"DISPATCH","detail":"resume alpha","urgent":true,"unstarted_correction":"alpha"},
        {"code":"DISPATCH","detail":"resume beta","urgent":true,"unstarted_correction":"beta"},
        {"code":"ROUTINE","detail":"regular census"},
        {"code":"REVIEW","detail":"check alpha artifact","urgent":true,"blocks_acknowledgement":true}
    ]});
    let f = fixture(|cfg| audit_host(cfg, format!("cat >/dev/null; echo '{response}'")));
    admit(&f.shared, work("alpha"));
    admit(
        &f.shared,
        WorkSpec {
            plan_id: "plan-2".into(),
            external_id: Some("external-2".into()),
            ..work("beta")
        },
    );
    pin_parent(&f.shared);
    planner_workflow::mutate(&f.shared, SID, |run| {
        for w in run.works.values_mut() {
            w.status = WorkStatus::Corrections;
        }
        Ok(())
    })
    .unwrap();
    let start = parent_turn_ended(&f.shared);
    audit_tick(&f.shared, SID, start + 1).await;
    let read = || planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let sampled = read();
    audit_wake(&f.shared, SID, &sampled, start + 120, start);
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, start);
    gate_tick(&f.shared, SID, &sampled, start + 120);
    for prefix in ["audit:", "gate:"] {
        assert!(
            wakes_with(&f.shared, prefix)
                .iter()
                .any(|(_, w)| w.reason.contains("resume alpha")),
            "missing initial {prefix} dispatch request"
        );
    }
    planner_workflow::mutate(&f.shared, SID, |run| {
        // An abandoned claim from an earlier owner cannot protect stale text.
        for (id, wake) in &mut run.wakes {
            if id.starts_with("audit:") {
                wake.claim_pid = std::process::id();
                wake.claim_started_at_ms = 1;
            }
        }
        Ok(())
    })
    .unwrap();
    let (worker, ..) = planner_workflow::begin_work(&f.shared, SID, "alpha")
        .await
        .unwrap();
    let check = || {
        let current = read();
        let findings = audit_findings(&current);
        let receipt = current.capacity.correction_started.unwrap();
        assert_eq!(receipt.work_id, worker.work_id);
        assert_eq!(receipt.attempt_id, worker.attempt_id);
        let original = current.capacity.audit.unwrap().host_defects.unwrap();
        assert_eq!(original[0].unstarted_correction.as_deref(), Some("alpha"));
        assert!(!findings.iter().any(|line| line.contains("resume alpha")));
        assert!(findings.iter().any(|line| line.contains("resume beta")));
        for prefix in ["audit:", "gate:"] {
            let pending: Vec<_> = wakes_with(&f.shared, prefix)
                .into_iter()
                .filter(|(_, w)| !w.acknowledged)
                .collect();
            assert!(!pending.is_empty());
            for (_, wake) in pending {
                assert!(!wake.reason.contains("resume alpha"));
                assert_eq!(wake.reason.contains("regular census"), prefix == "gate:");
                assert!(
                    wake.reason.contains("resume beta")
                        && wake.reason.contains("check alpha artifact")
                );
            }
        }
    };
    check();
    // An old reader queuing a reminder and a slow host returning the same old
    // answer must both respect the attempt already committed.
    audit_wake(&f.shared, SID, &sampled, start + 240, start);
    audit_tick(&f.shared, SID, start + 300).await;
    assert!(read().capacity.audit.unwrap().at_ms >= (start + 300) * 1000);
    check();
}

#[tokio::test]
async fn changed_urgent_audit_replaces_an_unacknowledged_obsolete_wake() {
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("audit-log");
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    authorize(&f.shared);
    pin_parent(&f.shared);
    f.shared.with_session(SID, |s| s.prompt_activity = 1);
    let response = |code: &str, census: &str| {
        json!({
            "defects": [{"code":code, "detail":"qualified transition is due", "urgent":true},
                {"code":"ROUTINE_CENSUS", "detail":census}],
            "observations": {"ci:staging": {"revision":current_revision(&f.repo),
                "reference":"staging", "state":"passed", "evidence":"fixture"}}
        })
        .to_string()
    };
    std::fs::write(&reply, response("READY_TRANSITION", "first census")).unwrap();
    let start = parent_turn_ended(&f.shared);
    kory_router::planner_guard::audit_tick(&f.shared, SID, start).await;
    deliver_all(&f.shared);
    parent_tool_activity(&f.shared, start + 61);
    tick(&f.shared, start + 61).await;
    let original = wakes_with(&f.shared, "audit:release:");
    assert_eq!(original.len(), 1);
    assert!(!original[0].1.acknowledged);
    std::fs::write(
        &reply,
        response("READY_TRANSITION", "changed routine census"),
    )
    .unwrap();
    parent_tool_activity(&f.shared, start + 122);
    tick(&f.shared, start + 122).await;
    assert_eq!(wakes_with(&f.shared, "audit:release:").len(), 1);

    // A claimed delivery keeps its evidence until its owner releases the claim.
    planner_workflow::mutate(&f.shared, SID, |run| {
        let wake = run.wakes.get_mut(&original[0].0).unwrap();
        wake.claim_pid = std::process::id();
        Ok(())
    })
    .unwrap();
    std::fs::write(
        &reply,
        response("NEXT_TRANSITION", "changed routine census"),
    )
    .unwrap();
    parent_tool_activity(&f.shared, start + 183);
    tick(&f.shared, start + 183).await;
    assert_eq!(wakes_with(&f.shared, "audit:release:").len(), 1);
    planner_workflow::mutate(&f.shared, SID, |run| {
        let wake = run.wakes.get_mut(&original[0].0).unwrap();
        wake.claim_pid = 0;
        wake.claim_started_at_ms = 0;
        Ok(())
    })
    .unwrap();
    // No acknowledgment arrived. A new release obligation must still be deliverable.
    parent_tool_activity(&f.shared, start + 244);
    tick(&f.shared, start + 244).await;
    let changed = wakes_with(&f.shared, "audit:release:");
    let pending: Vec<_> = changed
        .iter()
        .filter(|(_, wake)| !wake.acknowledged)
        .collect();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].1.reason.contains("NEXT_TRANSITION"));
    assert!(!pending[0].1.reason.contains("READY_TRANSITION"));
    assert_ne!(pending[0].0, original[0].0);
    assert!(
        changed
            .iter()
            .any(|(id, wake)| id == &original[0].0 && wake.acknowledged)
    );
    parent_tool_activity(&f.shared, start + 305);
    tick(&f.shared, start + 305).await;
    assert_eq!(wakes_with(&f.shared, "audit:release:").len(), changed.len());
    std::fs::write(
        &reply,
        response("READY_TRANSITION", "changed routine census"),
    )
    .unwrap();
    parent_tool_activity(&f.shared, start + 366);
    tick(&f.shared, start + 366).await;
    let recurring = wakes_with(&f.shared, "audit:release:");
    let pending: Vec<_> = recurring
        .iter()
        .filter(|(_, wake)| !wake.acknowledged)
        .collect();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].1.reason.contains("READY_TRANSITION"));
    assert_ne!(pending[0].0, original[0].0);
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works
            .is_empty()
    );
}

#[tokio::test]
async fn host_urgent_audit_reaches_busy_parent_without_a_failed_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("audit-log");
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    authorize(&f.shared);
    pin_parent(&f.shared);
    f.shared.with_session(SID, |s| s.prompt_activity = 1);
    let response = |urgent: bool| {
        json!({
        "defects": [{"code":"READY_TRANSITION", "detail":"qualified next transition is due", "urgent":urgent},
            {"code":"ROUTINE_CENSUS", "detail":"routine status"}],
        "observations": {"ci:staging": {"revision":current_revision(&f.repo),
            "reference":"staging", "state":"passed", "evidence":"ci-result.json"}}
    }).to_string()
    };
    std::fs::write(&reply, response(true)).unwrap();
    let start = parent_turn_ended(&f.shared);
    kory_router::planner_guard::audit_tick(&f.shared, SID, start).await;
    deliver_all(&f.shared);
    parent_tool_activity(&f.shared, start + 61);
    tick(&f.shared, start + 61).await;
    let wakes = wakes_with(&f.shared, "audit:release:");
    assert_eq!(
        wakes.len(),
        1,
        "a host's urgent transition must not wait for a red environment"
    );
    assert!(wakes[0].1.reason.contains("READY_TRANSITION"));
    assert!(!wakes[0].1.reason.contains("ROUTINE_CENSUS"));
    deliver_all(&f.shared);
    std::fs::write(
        &reply,
        response(true).replace("routine status", "updated routine status"),
    )
    .unwrap();
    parent_tool_activity(&f.shared, start + 122);
    tick(&f.shared, start + 122).await;
    assert_eq!(
        wakes_with(&f.shared, "audit:release:").len(),
        1,
        "unchanged findings must not keep interrupting active work"
    );
    std::fs::write(&reply, response(false)).unwrap();
    parent_tool_activity(&f.shared, start + 183);
    tick(&f.shared, start + 183).await;
    assert!(
        wakes_with(&f.shared, "audit:release:")
            .iter()
            .all(|(_, wake)| wake.acknowledged),
        "a withdrawn urgency must not retain permission to interrupt"
    );
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works
            .is_empty(),
        "audit delivery must not create, dispatch or admit work"
    );
}

#[tokio::test]
async fn failed_environment_audit_reaches_a_continuously_busy_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let log = tmp.path().join("audit-log");
    let f = fixture(|cfg| audit_host(cfg, audit_script(&reply, &log)));
    authorize(&f.shared);
    pin_parent(&f.shared);
    f.shared.with_session(SID, |s| s.prompt_activity = 1);
    let response = |state: &str| {
        json!({
            "defects": [{"code":"CHECKPOINT_REGISTER_MISSING", "detail":"primary handoff absent"}],
            "observations": {"ci:staging": {"revision":current_revision(&f.repo),
                "reference":"staging", "state":state, "evidence":"ci-result.json"}}
        })
        .to_string()
    };
    std::fs::write(&reply, response("failed")).unwrap();
    let start = parent_turn_ended(&f.shared);
    kory_router::planner_guard::audit_tick(&f.shared, SID, start).await;
    deliver_all(&f.shared); // The original environment notification was already handled.
    for elapsed in [1, 30, 61] {
        parent_tool_activity(&f.shared, start + elapsed);
        tick(&f.shared, start + elapsed).await;
    }
    let wakes = wakes_with(&f.shared, "audit:release:");
    assert_eq!(
        wakes.len(),
        1,
        "busy coordination must not hide release audit defects"
    );
    assert!(wakes[0].1.reason.contains("CHECKPOINT_REGISTER_MISSING"));
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works
            .is_empty(),
        "an audit wake must not dispatch or select product work"
    );
    deliver_all(&f.shared);
    parent_tool_activity(&f.shared, start + 122);
    tick(&f.shared, start + 122).await;
    assert_eq!(
        wakes_with(&f.shared, "audit:release:").len(),
        1,
        "unchanged delivered findings must not repeatedly interrupt active repairs"
    );
    std::fs::write(
        &reply,
        response("failed").replace("primary handoff absent", "another prerequisite missing"),
    )
    .unwrap();
    parent_tool_activity(&f.shared, start + 183);
    tick(&f.shared, start + 183).await;
    assert_eq!(
        wakes_with(&f.shared, "audit:release:").len(),
        2,
        "continued tool activity must not hide changed findings"
    );
    std::fs::write(&reply, response("passed")).unwrap();
    parent_tool_activity(&f.shared, start + 244);
    tick(&f.shared, start + 244).await;
    assert!(
        wakes_with(&f.shared, "audit:release:")
            .iter()
            .all(|(_, wake)| wake.acknowledged),
        "a recovered environment must release urgent audit priority"
    );
}

#[tokio::test]
async fn large_audit_bootstrap_is_bounded_and_findings_remain_losslessly_readable() {
    use kory_router::planner_guard::{self, AuditSnapshot, Defect};
    let f = fixture(|cfg| audit_host(cfg, String::new()));
    planner_workflow::ensure(&f.shared, SID).unwrap();
    pin_parent(&f.shared);
    let ended = parent_turn_ended(&f.shared);
    let mut defects = (0..1300)
        .map(|i| Defect {
            code: format!("FINDING_{i}"),
            unstarted_correction: None,
            detail: format!("{} end-{i}", "evidence ".repeat(70)),
            urgent: false,
            blocks_acknowledgement: false,
        })
        .collect::<Vec<_>>();
    defects[0].detail = "🦀é\n".repeat(8_000);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.capacity.audit = Some(AuditSnapshot {
            at_ms: (ended + 1) * 1000,
            host_defects: None,
            ok: true,
            error: None,
            defects: defects.clone(),
            observed: Default::default(),
            completed_guides: None,
        });
        Ok(())
    })
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    planner_guard::audit_wake(&f.shared, SID, &run, ended + 120, ended);
    let wake = wakes_with(&f.shared, "audit:").pop().unwrap().1;
    assert!(wake.reason.chars().count() < 15_000);
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let expected = planner_guard::audit_findings(&run);
    assert!(
        !run.capacity
            .audit_delivered
            .as_ref()
            .unwrap()
            .findings
            .contains(&expected[0]),
        "a shortened preview must not claim full delivery"
    );
    planner_guard::parent_turn_ended(&f.shared, SID, ended);
    planner_guard::gate_tick(&f.shared, SID, &run, ended + 120);
    let gate = wakes_with(&f.shared, "gate:").pop().unwrap().1;
    assert!(gate.reason.chars().count() < 15_000);

    // Retained pre-upgrade wakes must not refill the new parent's status response.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.wakes.insert(
            "audit:legacy".into(),
            planner_workflow::Wake {
                work_id: SID.into(),
                reason: expected.join("\n"),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
    let status = status_json(&f.shared).await;
    assert!(status.to_string().chars().count() < 80_000);
    assert_eq!(status["capacity"]["audit"]["total_defects"], 1300);
    assert_eq!(status["capacity"]["audit"]["preview_complete"], false);
    assert_eq!(status["wakes"]["audit:legacy"]["reason_truncated"], true);

    let mut recovered = vec![String::new(); expected.len()];
    let (mut offset, mut detail_offset, mut revision) = (0, 0, None);
    for page_number in 0..200 {
        let result = planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::AuditFindings {
                offset,
                detail_offset,
                revision: revision.clone(),
            },
        )
        .await
        .unwrap();
        assert!(result.chars().count() < 40_000);
        let page: serde_json::Value = serde_json::from_str(&result).unwrap();
        for entry in page["findings"].as_array().unwrap() {
            recovered[entry["index"].as_u64().unwrap() as usize]
                .push_str(entry["text"].as_str().unwrap());
        }
        revision = Some(page["revision"].as_str().unwrap().to_owned());
        if page["complete"] == true {
            break;
        }
        offset = page["next_offset"].as_u64().unwrap() as usize;
        detail_offset = page["next_detail_offset"].as_u64().unwrap() as usize;
        // Ordinary audits refresh the timestamp while preserving the same evidence.
        if page_number == 0 {
            planner_workflow::mutate(&f.shared, SID, |run| {
                run.capacity.audit.as_mut().unwrap().at_ms += 1000;
                Ok(())
            })
            .unwrap();
        }
    }
    assert_eq!(recovered, expected);
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.capacity.audit.as_mut().unwrap().defects[0]
            .detail
            .push_str(" changed");
        Ok(())
    })
    .unwrap();
    assert!(
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            Operation::AuditFindings {
                offset: 1,
                detail_offset: 0,
                revision,
            }
        )
        .await
        .is_err(),
        "changed evidence cannot silently continue an old cursor"
    );
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.capacity.audit.unwrap().defects.len(), 1300);
    assert!(
        !run.wakes["audit:legacy"].acknowledged,
        "reading never clears custody"
    );
}

#[tokio::test]
async fn audit_defects_wake_the_idle_parent_whatever_the_free_slots_and_never_give_up() {
    let tmp = tempfile::tempdir().unwrap();
    let (reply, log) = (
        tmp.path().join("reply.json"),
        tmp.path().join("audit.jsonl"),
    );
    std::fs::write(&reply, defects(&["STAGING_IDLE"])).unwrap();
    let script = audit_script(&reply, &log);
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 1;
        audit_host(cfg, script);
    });
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    let last = parent_turn_ended(shared);

    tick(shared, last + 10).await;
    let calls = host_calls(&log);
    assert_eq!(calls.len(), 1, "audited with every slot full");
    assert_eq!(calls[0]["event"], "audit");
    assert_eq!(calls[0]["completing"], false);
    assert_eq!(calls[0]["run_status"], "running");
    assert_eq!(calls[0]["free"], 0);
    assert_eq!(calls[0]["max"], 1);
    assert_eq!(calls[0]["works"][0]["work_id"], "work-1");
    assert_eq!(calls[0]["works"][0]["status"], "running");
    assert!(calls[0].get("hold_check").is_none());
    assert!(
        wakes_with(shared, "audit:").is_empty(),
        "not idle long enough"
    );

    tick(shared, last + 40).await;
    assert_eq!(host_calls(&log).len(), 1, "at most every interval_secs");
    tick(shared, last + 61).await;
    let wakes = wakes_with(shared, "audit:");
    assert_eq!(wakes.len(), 1);
    assert!(
        wakes[0]
            .1
            .reason
            .contains("STAGING_IDLE: STAGING_IDLE detail"),
        "{}",
        wakes[0].1.reason
    );
    tick(shared, last + 71).await;
    assert_eq!(host_calls(&log).len(), 2);
    assert_eq!(wakes_with(shared, "audit:").len(), 1, "not doubled");

    // An unchanged notice backs off (60 s doubled per repeat, at most 15 min) and never gives up.
    let mut now = last + 71;
    for delivered in 1..=6u32 {
        deliver_all(shared);
        let spacing = kory_router::planner_guard::unchanged_audit_wait(60, delivered - 1);
        if spacing > 60 {
            tick(shared, now + 61).await;
            assert_eq!(
                wakes_with(shared, "audit:").len(),
                delivered as usize,
                "an unchanged audit is not resent at the ordinary cadence after a repeat"
            );
        }
        now += spacing + 1;
        tick(shared, now).await;
        assert_eq!(
            wakes_with(shared, "audit:").len(),
            delivered as usize + 1,
            "no give-up"
        );
    }
    assert_eq!(
        [0, 1, 2, 3, 4, 9].map(|r| kory_router::planner_guard::unchanged_audit_wait(60, r)),
        [60, 120, 240, 480, 900, 900]
    );
    let status = status_json(shared).await;
    assert_eq!(status["capacity"]["audit"]["ok"], true);
    assert_eq!(
        status["capacity"]["audit"]["defects"][0]["code"],
        "STAGING_IDLE"
    );
    assert_eq!(
        status["capacity"]["audit_findings"],
        json!(["STAGING_IDLE: STAGING_IDLE detail"])
    );
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let census = kory_router::planner_wake::capacity_line(shared, &run);
    assert!(census.contains("Audit defects: STAGING_IDLE."), "{census}");

    // A clean audit ends the wakes.
    std::fs::write(&reply, defects(&[])).unwrap();
    deliver_all(shared);
    now += 61;
    tick(shared, now).await;
    let settled = wakes_with(shared, "audit:").len();
    now += 61;
    tick(shared, now).await;
    assert_eq!(wakes_with(shared, "audit:").len(), settled);
}

#[tokio::test]
async fn an_unavailable_audit_host_is_never_a_clean_audit() {
    for (script, expected) in [
        ("cat >/dev/null; echo crashed >&2; exit 4", "crashed"),
        ("cat >/dev/null; printf nope", "invalid JSON"),
    ] {
        let fixture = fixture(|cfg| audit_host(cfg, script.into()));
        let shared = &fixture.shared;
        authorize(shared);
        let last = parent_turn_ended(shared);
        tick(shared, last + 61).await;
        let wakes = wakes_with(shared, "audit:");
        assert_eq!(wakes.len(), 1);
        assert!(
            wakes[0].1.reason.contains("UNAVAILABLE") && wakes[0].1.reason.contains(expected),
            "{}",
            wakes[0].1.reason
        );
        let run = planner_workflow::load(shared, SID).unwrap().unwrap();
        assert!(!run.capacity.audit.as_ref().unwrap().ok);
        assert!(kory_router::planner_guard::audit_open(&run));
        deliver_all(shared);
        let error = planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Complete {
                key: "complete".into(),
                queue_evidence: "queue-census.md".into(),
            },
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("audit host is UNAVAILABLE") && error.contains(expected),
            "{error}"
        );
    }
}

#[tokio::test]
async fn a_parent_turn_end_with_audit_defects_is_re_prompted_at_once_then_on_backoff_without_limit()
{
    let tmp = tempfile::tempdir().unwrap();
    let (reply, log) = (
        tmp.path().join("reply.json"),
        tmp.path().join("audit.jsonl"),
    );
    std::fs::write(&reply, defects(&["PROD_SMOKE_OVERDUE"])).unwrap();
    let script = audit_script(&reply, &log);
    let fixture = fixture(|cfg| audit_host(cfg, script));
    let shared = &fixture.shared;
    authorize(shared);
    let last = parent_turn_ended(shared);
    let end = |at: i64| kory_router::planner_guard::parent_turn_ended(shared, SID, at);

    let mut at = last + 1;
    end(at);
    tick(shared, at).await;
    let gates = wakes_with(shared, "gate:");
    assert_eq!(gates.len(), 1, "re-prompted at once");
    let reason = &gates[0].1.reason;
    assert!(
        reason.contains("PROD_SMOKE_OVERDUE: PROD_SMOKE_OVERDUE detail"),
        "{reason}"
    );
    assert!(reason.contains("re-prompt 1"), "{reason}");
    assert!(reason.contains("Do not end your turn"), "{reason}");
    tick(shared, at + 1).await;
    assert_eq!(
        wakes_with(shared, "gate:").len(),
        1,
        "one turn end, one re-prompt"
    );

    // Each further turn end on the same defects: 30 s, 2 min, then every
    // 5 min, with no limit.
    for (n, delay) in [30, 120, 300, 300, 300].into_iter().enumerate() {
        deliver_all(shared);
        at += 400;
        end(at);
        tick(shared, at + delay - 1).await;
        assert_eq!(
            wakes_with(shared, "gate:").len(),
            n + 1,
            "not before its {delay} s backoff"
        );
        tick(shared, at + delay).await;
        assert_eq!(wakes_with(shared, "gate:").len(), n + 2, "after {delay} s");
    }
    assert!(
        host_calls(&log).len() >= 6,
        "every turn end was audited afresh"
    );

    // A turn end the audit finds clean releases the gate and resets it.
    std::fs::write(&reply, defects(&[])).unwrap();
    deliver_all(shared);
    let before = wakes_with(shared, "gate:").len();
    at += 400;
    end(at);
    tick(shared, at).await;
    tick(shared, at + 600).await;
    assert_eq!(wakes_with(shared, "gate:").len(), before);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.capacity.gate.count, 0);
}

#[tokio::test]
async fn a_parent_turn_end_with_a_free_slot_and_an_unheld_candidate_is_re_prompted() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 2;
        capacity_host(cfg, script, 1_000, 1_000_000);
    });
    let shared = &fixture.shared;
    authorize(shared);
    let last = parent_turn_ended(shared);
    let end = |at: i64| kory_router::planner_guard::parent_turn_ended(shared, SID, at);
    end(last + 1);
    tick(shared, last + 1).await;
    let gates = wakes_with(shared, "gate:");
    assert_eq!(gates.len(), 1);
    let reason = &gates[0].1.reason;
    assert!(reason.contains("2 free"), "{reason}");
    assert!(
        reason.contains("1. work_id work-a (external_id EXT-a"),
        "{reason}"
    );
    assert!(reason.contains("`hold`"), "{reason}");

    // A held candidate no longer gates the turn end.
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Hold {
            key: "hold-a".into(),
            plan_id: "plan-a".into(),
            reason: "dependency".into(),
            detail: "plan-z must land first".into(),
        },
    )
    .await
    .unwrap();
    deliver_all(shared);
    end(last + 100);
    tick(shared, last + 100).await;
    tick(shared, last + 500).await;
    assert_eq!(wakes_with(shared, "gate:").len(), 1);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(run.capacity.gate.count, 0);
}

#[tokio::test]
async fn planner_wakes_are_never_dropped_after_any_number_of_deliveries() {
    use kory_router::planner_guard::{planner_wake_retry_secs, wake_retry_secs};
    assert_eq!(
        [1, 2, 3, 4, 40].map(wake_retry_secs),
        [30, 120, 300, 300, 300]
    );
    // A durable planner wake keeps repeating, but an unchanged one backs off to hourly.
    assert_eq!(
        [1, 2, 3, 4, 5, 6, 40].map(planner_wake_retry_secs),
        [30, 120, 300, 900, 1800, 3600, 3600]
    );
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    authorize(shared);
    planner_workflow::mutate(shared, SID, |run| {
        run.wakes.insert(
            "work-9:attempt".into(),
            planner_workflow::Wake {
                reason: "child state: Interrupted".into(),
                work_id: "work-9".into(),
                deliveries: 9,
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
    let last = parent_turn_ended(shared);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 21 * 60);
    assert!(
        wakes_with(shared, "heartbeat:").is_empty(),
        "a wake delivered nine times is still owed, so nothing stands in for it"
    );
}

#[tokio::test]
async fn full_worker_slots_do_not_silence_the_heartbeat_while_the_audit_has_defects() {
    let tmp = tempfile::tempdir().unwrap();
    let (reply, log) = (
        tmp.path().join("reply.json"),
        tmp.path().join("audit.jsonl"),
    );
    std::fs::write(&reply, defects(&["DISK_FLOOR"])).unwrap();
    let script = audit_script(&reply, &log);
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 1;
        audit_host(cfg, script);
    });
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    let last = parent_turn_ended(shared);
    let acknowledge_all = || {
        planner_workflow::mutate(shared, SID, |run| {
            run.wakes.values_mut().for_each(|w| w.acknowledged = true);
            Ok(())
        })
        .unwrap();
    };
    tick(shared, last + 10).await;
    acknowledge_all();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 21 * 60);
    assert_eq!(wakes_with(shared, "heartbeat:").len(), 1);

    std::fs::write(&reply, defects(&[])).unwrap();
    tick(shared, last + 80).await;
    acknowledge_all();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 50 * 60);
    assert_eq!(
        wakes_with(shared, "heartbeat:").len(),
        1,
        "a clean audit lets full slots excuse it again"
    );
}

#[tokio::test]
async fn a_planner_stop_refused_for_unpushed_source_interrupts_the_work_and_is_accepted() {
    let script = "e=$(cat); case \"$e\" in *'\"event\":\"delegate_stop\"'*) \
                  echo 'ROUTER_WORKER_STOPPED_UNPUSHED work-1: has uncommitted files' >&2; \
                  exit 2;; esac; exit 0";
    let fixture = fixture(|cfg| {
        cfg.delegation.lifecycle_hook = Some(DelegateLifecycleHook {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            timeout_ms: 5_000,
            max_continuations: 3,
        });
    });
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    let (identity, workspace, child, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    planner_workflow::record_handoff(
        shared,
        SID,
        &identity,
        kory_router::delegate_hook::Handoff {
            kind: "waiting".into(),
            message: "CI build 12".into(),
        },
    )
    .unwrap();
    planner_workflow::attempt_ended(shared, SID, &identity, None, "waiting".into(), false).unwrap();
    let stop = |worker: &str| kory_router::delegate_hook::DelegateEvent {
        event: "delegate_stop",
        worker_id: worker.into(),
        parent_router_session_id: SID.into(),
        parent_downstream_session_id: "downstream".into(),
        parent_candidate: "test/model".into(),
        candidate: "test/model".into(),
        lineage: "test".into(),
        downstream_session_id: "child-downstream".into(),
        state_session_id: format!("{SID}::delegate-child"),
        cwd: workspace.path.display().to_string(),
        effort: None,
        background: true,
        keep_open: true,
        task_summary: "work-1".into(),
        router_pid: std::process::id(),
        router_started_at_ms: 1,
        turn: None,
        last_message: None,
        handoff: None,
        outcome: Some("closed".into()),
        detail: None,
    };
    let stops = || {
        shared
            .state
            .lock()
            .unwrap()
            .outbox_pending(100)
            .into_iter()
            .filter(|(_, payload)| payload.contains("\"delegate_stop\""))
            .count()
    };
    kory_router::delegate_hook::deliver_now(shared, &stop(&child)).await;
    assert_eq!(stops(), 0, "accepted, not redelivered forever");
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let work = &run.works["work-1"];
    assert_eq!(work.status, WorkStatus::Interrupted);
    let reason = work.reason.as_deref().unwrap();
    assert!(
        reason.contains("dirty or unpushed source") && reason.contains("has uncommitted files"),
        "{reason}"
    );
    assert!(
        work.handoff.is_none(),
        "the owed source outranks the `waiting` handoff"
    );

    // Worker resumption brings it back to commit and push.
    tick(shared, chrono::Utc::now().timestamp() + 10_000).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(run.capacity.resumes["work-1"].due_at.is_some());

    // Any other delegate's refused stop stays queued for redelivery.
    kory_router::delegate_hook::deliver_now(shared, &stop("w-ordinary")).await;
    assert_eq!(stops(), 1);
}

#[tokio::test]
async fn a_planner_child_may_keep_continuing_until_its_run_or_attempt_stops() {
    assert_eq!(
        kory_router::planner_guard::CHILD_CONTINUE_BACKOFF_SECS,
        [0, 30, 120, 300]
    );
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    admit(shared, work("work-1"));
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    let may = || kory_router::planner_guard::child_may_continue(shared, SID, &identity);
    assert!(may());
    set_status(shared, RunStatus::Draining);
    assert!(
        !may(),
        "a drain saves the existing turn; it must not launch another continuation"
    );
    set_status(shared, RunStatus::Paused);
    assert!(!may());
    set_status(shared, RunStatus::Running);
    planner_workflow::attempt_ended(shared, SID, &identity, None, "done".into(), false).unwrap();
    assert!(!may());
}

#[tokio::test]
async fn completion_requires_a_clean_completing_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let (reply, log) = (
        tmp.path().join("reply.json"),
        tmp.path().join("audit.jsonl"),
    );
    std::fs::write(&reply, defects(&["CONTINUE_NOT_FINISHED"])).unwrap();
    let script = audit_script(&reply, &log);
    let fixture = fixture(|cfg| audit_host(cfg, script));
    let shared = &fixture.shared;
    authorize(shared);
    let complete = |key: &'static str| {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Complete {
                key: key.into(),
                queue_evidence: "queue-census.md".into(),
            },
        )
    };
    let error = complete("complete-1").await.unwrap_err();
    assert!(
        error.contains("CONTINUE_NOT_FINISHED: CONTINUE_NOT_FINISHED detail"),
        "{error}"
    );
    let calls = host_calls(&log);
    assert_eq!(calls.last().unwrap()["completing"], true);
    std::fs::write(&reply, defects(&[])).unwrap();
    complete("complete-2").await.unwrap();
    assert_eq!(
        planner_workflow::load(shared, SID).unwrap().unwrap().status,
        RunStatus::Complete
    );
}

/// Prepare `work-1` through review on its current workspace revision.
async fn prepared_work(
    shared: &Arc<Shared>,
    completion_contract_version: Option<u32>,
) -> (planner_workflow::WorkerIdentity, String) {
    let mut assignment = work("work-1");
    assignment.completion_contract_version = completion_contract_version;
    admit(shared, assignment);
    let (identity, workspace, _, _) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    let revision = current_revision(&workspace.path);
    planner_workflow::operate(
        shared,
        SID,
        Some(&identity),
        Operation::Artifact {
            key: "artifact".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            artifact: artifact(&revision),
        },
    )
    .await
    .unwrap();
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Review {
            key: "review".into(),
            work_id: "work-1".into(),
            revision: revision.clone(),
            accepted: true,
            evidence: vec!["review.txt".into()],
            corrections: None,
        },
    )
    .await
    .unwrap();
    (identity, revision)
}

/// Take `work-1` to `finished` on its current workspace revision.
async fn finished_work(shared: &Arc<Shared>) -> String {
    let (identity, revision) = prepared_work(shared, None).await;
    planner_workflow::operate(
        shared,
        SID,
        Some(&identity),
        Operation::Finished {
            key: "finished".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            receipt: receipt(&revision, "handoff"),
        },
    )
    .await
    .unwrap();
    planner_workflow::attempt_ended(shared, SID, &identity, None, "done".into(), false).unwrap();
    revision
}

async fn finish_prepared_work(
    shared: &Arc<Shared>,
    identity: &planner_workflow::WorkerIdentity,
    revision: &str,
) -> Result<String, String> {
    planner_workflow::operate(
        shared,
        SID,
        Some(identity),
        Operation::Finished {
            key: "finished".into(),
            work_id: "work-1".into(),
            attempt_id: identity.attempt_id.clone(),
            receipt: receipt(revision, "handoff"),
        },
    )
    .await
}

fn trusted_finish_fixture() -> Fixture {
    fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/echo".into(),
            args: vec![r#"{"verified_action":"finished"}"#.into()],
            timeout_ms: 5_000,
        });
    })
}

#[tokio::test]
async fn terminal_correction_reuses_identity_and_preserves_frozen_release_proof() {
    for version in [None, Some(1), Some(2)] {
        terminal_correction_preserves_proof(version).await;
    }
}

async fn terminal_correction_preserves_proof(version: Option<u32>) {
    let fixture = trusted_finish_fixture();
    let (identity, revision) = prepared_work(&fixture.shared, version).await;
    finish_prepared_work(&fixture.shared, &identity, &revision)
        .await
        .unwrap();
    planner_workflow::attempt_ended(
        &fixture.shared,
        SID,
        &identity,
        None,
        "finished".into(),
        false,
    )
    .unwrap();

    planner_workflow::mutate(&fixture.shared, SID, |run| {
        run.releases.insert(
            "historical-release".into(),
            serde_json::from_value(json!({
                "candidate": revision.clone(),
                "works": {"work-1": revision.clone()},
                "checkpoints": [],
                "superseded_by": null
            }))
            .unwrap(),
        );
        Ok(())
    })
    .unwrap();

    if version == Some(2) {
        planner_workflow::mutate(&fixture.shared, SID, |run| {
            let mut predecessor = run.works["work-1"].clone();
            predecessor.spec.work_id = "a-retired-predecessor".into();
            predecessor.status = WorkStatus::Retired;
            run.works
                .insert(predecessor.spec.work_id.clone(), predecessor);
            Ok(())
        })
        .unwrap();
        let mut duplicate = work("new-repair");
        duplicate.completion_contract_version = version;
        let error = planner_workflow::operate(
            &fixture.shared,
            SID,
            None,
            Operation::Admit {
                key: "correction-owner".into(),
                work: duplicate,
            },
        )
        .await
        .unwrap_err();
        assert!(error.contains("work-1"), "{error}");
        assert!(!error.contains("a-retired-predecessor"), "{error}");
    }

    let mut correction = work("work-1");
    correction.completion_contract_version = version;
    correction.scope = "fix the bounded regression found after the accepted release".into();
    planner_workflow::operate(
        &fixture.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "v2-correction".into(),
            work: correction,
            source_revision: revision.clone(),
            evidence: vec!["post-release-regression.md".into()],
        },
    )
    .await
    .unwrap();

    let run = planner_workflow::load(&fixture.shared, SID)
        .unwrap()
        .unwrap();
    let reopened = &run.works["work-1"];
    assert_eq!(reopened.spec.completion_contract_version, version);
    assert_eq!(reopened.status, WorkStatus::Admitted);
    assert!(reopened.attempt.is_none());
    assert!(reopened.artifact.is_none());
    assert!(reopened.review.is_none());
    assert!(reopened.finish.is_none());
    assert!(reopened.integration.is_none());
    assert_eq!(reopened.reconciliation.prior_completions.len(), 1);
    let prior = &reopened.reconciliation.prior_completions[0];
    assert_eq!(prior.finish.as_ref().unwrap().revision, revision);
    assert!(prior.review.as_ref().unwrap().accepted);
    assert_eq!(
        run.releases["historical-release"].works["work-1"], revision,
        "the correction must not rewrite the historical release candidate"
    );

    let (replacement, _, _, _) = planner_workflow::begin_work(&fixture.shared, SID, "work-1")
        .await
        .unwrap();
    let error = planner_workflow::operate(
        &fixture.shared,
        SID,
        Some(&replacement),
        Operation::Finished {
            key: "corrected-finish-without-artifact".into(),
            work_id: "work-1".into(),
            attempt_id: replacement.attempt_id.clone(),
            receipt: receipt(&revision, "handoff"),
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("current artifact has no acceptance"),
        "{error}"
    );
}

#[tokio::test]
async fn terminal_correction_refuses_wrong_identity_version_and_live_attempt() {
    for version in [None, Some(1), Some(2)] {
        terminal_correction_refuses_invalid_custody(version).await;
    }
}

async fn terminal_correction_refuses_invalid_custody(version: Option<u32>) {
    let v2 = trusted_finish_fixture();
    let (identity, revision) = prepared_work(&v2.shared, version).await;
    finish_prepared_work(&v2.shared, &identity, &revision)
        .await
        .unwrap();

    let mut changed = work("work-1");
    changed.completion_contract_version = version;
    changed.scope = "a bounded correction".into();
    let error = planner_workflow::operate(
        &v2.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "live-v2-correction".into(),
            work: changed.clone(),
            source_revision: revision.clone(),
            evidence: vec!["regression.md".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("prior attempt to be ended"), "{error}");

    planner_workflow::attempt_ended(&v2.shared, SID, &identity, None, "done".into(), false)
        .unwrap();
    let mut wrong_version = changed.clone();
    wrong_version.completion_contract_version = if version == Some(2) { Some(1) } else { Some(2) };
    let error = planner_workflow::operate(
        &v2.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "wrong-version".into(),
            work: wrong_version,
            source_revision: revision.clone(),
            evidence: vec!["regression.md".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("cannot change the admitted completion contract version"),
        "{error}"
    );
    let mut wrong_plan = changed.clone();
    wrong_plan.plan_id = "other-plan".into();
    let error = planner_workflow::operate(
        &v2.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "wrong-plan".into(),
            work: wrong_plan,
            source_revision: revision.clone(),
            evidence: vec!["regression.md".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("same admitted plan"), "{error}");
    let mut wrong_external = changed.clone();
    wrong_external.external_id = Some("other-guide".into());
    let error = planner_workflow::operate(
        &v2.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "wrong-external".into(),
            work: wrong_external,
            source_revision: revision.clone(),
            evidence: vec!["regression.md".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("retain its external guide"), "{error}");

    let mut unchanged_scope = changed;
    unchanged_scope.scope = work("work-1").scope;
    let error = planner_workflow::operate(
        &v2.shared,
        SID,
        None,
        Operation::Reconcile {
            key: "unchanged-terminal-scope".into(),
            work: unchanged_scope,
            source_revision: revision,
            evidence: vec!["regression.md".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("changed bounded scope"), "{error}");
}

/// Review Mode's accepted owner was Watching. Reconcile refused that state, and a
/// second admission refused the same guide. A verified proof wait reopens only for
/// new implementation on the preserved source; the accepted proofs stay.
#[tokio::test]
async fn verified_proof_wait_reopens_for_runnable_scope_without_a_second_identity() {
    use kory_router::planner_release::{Checkpoint, Release, Stage};

    let fixture = trusted_finish_fixture();
    let shared = &fixture.shared;
    let (identity, revision) = prepared_work(shared, Some(2)).await;
    finish_prepared_work(shared, &identity, &revision)
        .await
        .unwrap();
    planner_workflow::attempt_ended(shared, SID, &identity, None, "finished".into(), false)
        .unwrap();
    planner_workflow::mutate(shared, SID, |run| {
        let artifact = run
            .works
            .get_mut("work-1")
            .unwrap()
            .artifact
            .as_mut()
            .unwrap();
        artifact.integration_requirements.insert(
            "review-listen-web".into(),
            "signed-in web listen still owed".into(),
        );
        Ok(())
    })
    .unwrap();
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Disposition {
            key: "proof-wait".into(),
            work_id: "work-1".into(),
            status: WorkStatus::Watching,
            reason: "release proof remains owed".into(),
        },
    )
    .await
    .unwrap();

    let mut same = work("work-1");
    same.completion_contract_version = Some(2);
    let error = planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Reconcile {
            key: "unchanged-proof-wait".into(),
            work: same.clone(),
            source_revision: revision.clone(),
            evidence: vec!["Docs/Plans/REVIEW-MODE-FOLLOWUP-20261124.md#r-review-web-check".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("cannot rewrite finished work or a frozen release"),
        "{error}"
    );

    let mut duplicate = work("review-mode-again");
    duplicate.completion_contract_version = Some(2);
    let error = planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Admit {
            key: "duplicate-guide".into(),
            work: duplicate,
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("already has work identity work-1"),
        "{error}"
    );

    let mut correction = same.clone();
    correction.scope = "add the signed-in web listen check".into();
    let reopen = |key: &str, work: WorkSpec, source: String, evidence: Vec<String>| {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Reconcile {
                key: key.into(),
                work,
                source_revision: source,
                evidence,
            },
        )
    };
    let evidence = vec!["Docs/Plans/REVIEW-MODE-FOLLOWUP-20261124.md#r-review-web-check".into()];
    let error = reopen(
        "pending-evidence",
        correction.clone(),
        revision.clone(),
        vec!["pending".into()],
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("cannot rewrite finished work or a frozen release"),
        "{error}"
    );
    let mut other_guide = correction.clone();
    other_guide.external_id = Some("Docs/Plans/OTHER.md".into());
    let error = reopen(
        "other-guide",
        other_guide,
        revision.clone(),
        evidence.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("cannot rewrite finished work or a frozen release"),
        "{error}"
    );
    let error = reopen(
        "other-source",
        correction.clone(),
        "0123456789abcdef0123456789abcdef01234567".into(),
        evidence.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("cannot rewrite finished work or a frozen release"),
        "{error}"
    );

    planner_workflow::mutate(shared, SID, |run| {
        run.works
            .get_mut("work-1")
            .unwrap()
            .attempt
            .as_mut()
            .unwrap()
            .ended = false;
        Ok(())
    })
    .unwrap();
    let error = reopen(
        "live-owner",
        correction.clone(),
        revision.clone(),
        evidence.clone(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("owning attempt to stop first"), "{error}");
    planner_workflow::mutate(shared, SID, |run| {
        run.works
            .get_mut("work-1")
            .unwrap()
            .attempt
            .as_mut()
            .unwrap()
            .ended = true;
        let checkpoint = Checkpoint {
            stage: Stage::StagingPassed,
            revision: revision.clone(),
            works: BTreeMap::from([("work-1".into(), revision.clone())]),
            replaces: None,
            evidence: BTreeMap::from([("staging-smoke".into(), "preserved-evidence.md".into())]),
        };
        run.releases.insert(
            "frozen".into(),
            Release {
                candidate: revision.clone(),
                works: BTreeMap::from([("work-1".into(), revision.clone())]),
                checkpoints: vec![checkpoint],
                superseded_by: None,
            },
        );
        Ok(())
    })
    .unwrap();
    let frozen_before = planner_workflow::load(shared, SID)
        .unwrap()
        .unwrap()
        .releases;
    let error = reopen(
        "frozen-release",
        correction.clone(),
        revision.clone(),
        evidence.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("cannot rewrite finished work or a frozen release"),
        "{error}"
    );
    let frozen_after = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(frozen_after.works["work-1"].status, WorkStatus::Watching);
    assert_eq!(frozen_after.releases, frozen_before);
    assert_eq!(
        frozen_after.works["work-1"]
            .artifact
            .as_ref()
            .unwrap()
            .integration_requirements["review-listen-web"],
        "signed-in web listen still owed"
    );

    planner_workflow::mutate(shared, SID, |run| {
        run.releases.get_mut("frozen").unwrap().superseded_by = Some("later-round".into());
        Ok(())
    })
    .unwrap();
    let historical = planner_workflow::load(shared, SID)
        .unwrap()
        .unwrap()
        .releases;
    reopen(
        "runnable-scope",
        correction,
        revision.clone(),
        evidence.clone(),
    )
    .await
    .unwrap();

    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let reopened = &run.works["work-1"];
    assert_eq!(reopened.status, WorkStatus::Admitted);
    assert_eq!(reopened.spec.scope, "add the signed-in web listen check");
    assert!(reopened.attempt.is_none());
    assert_eq!(reopened.artifact.as_ref().unwrap().revision, revision);
    assert_eq!(
        reopened.artifact.as_ref().unwrap().integration_requirements["review-listen-web"],
        "signed-in web listen still owed"
    );
    assert!(reopened.review.as_ref().unwrap().accepted);
    assert_eq!(reopened.review.as_ref().unwrap().revision, revision);
    assert_eq!(reopened.finish.as_ref().unwrap().revision, revision);
    assert_eq!(reopened.reconciliation.prior_completions.len(), 1);
    assert_eq!(
        reopened.reconciliation.prior_completions[0].status,
        WorkStatus::Watching
    );
    assert_eq!(
        reopened.reconciliation.prior_completions[0]
            .artifact
            .as_ref()
            .unwrap()
            .revision,
        revision
    );
    assert_eq!(reopened.reconciliation.evidence, evidence);
    assert_eq!(run.releases, historical);
    assert_eq!(run.releases["frozen"].checkpoints[0].revision, revision);
    assert_eq!(run.releases["frozen"].works["work-1"], revision);

    let error = planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Admit {
            key: "duplicate-after-reopen".into(),
            work: {
                let mut duplicate = work("review-mode-again");
                duplicate.completion_contract_version = Some(2);
                duplicate
            },
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("already has work identity work-1"),
        "{error}"
    );

    let (resumed, _, _, instructions) = planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    assert!(instructions.contains("[kory planner role: implement-work]"));
    assert!(instructions.contains("add the signed-in web listen check"));
    assert!(!instructions.contains("[kory planner role: finish-work]"));
    let resumed_work = &planner_workflow::load(shared, SID).unwrap().unwrap().works["work-1"];
    assert_eq!(resumed_work.status, WorkStatus::Running);
    assert_eq!(
        resumed_work.attempt.as_ref().unwrap().id,
        resumed.attempt_id
    );
    assert_eq!(
        resumed_work
            .artifact
            .as_ref()
            .unwrap()
            .integration_requirements["review-listen-web"],
        "signed-in web listen still owed"
    );
}

#[test]
fn v2_admission_refuses_a_second_work_id_for_the_same_plan_and_external_guide() {
    let fixture = fixture(|_| {});
    let mut original = work("original-v2");
    original.completion_contract_version = Some(2);
    admit(&fixture.shared, original);
    for (suffix, alternate_plan, alternate_guide) in [
        ("both", false, false),
        ("guide", true, false),
        ("plan", false, true),
    ] {
        let mut duplicate = work("duplicate-v2");
        duplicate.completion_contract_version = Some(2);
        if alternate_plan {
            duplicate.plan_id = "different-plan".into();
        }
        if alternate_guide {
            duplicate.external_id = Some("Docs/Plans/DIFFERENT.md".into());
        }
        let error = futures::executor::block_on(planner_workflow::operate(
            &fixture.shared,
            SID,
            None,
            Operation::Admit {
                key: format!("duplicate-v2-{suffix}"),
                work: duplicate,
            },
        ))
        .unwrap_err();
        assert!(
            error.contains("already has work identity original-v2"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn completion_contract_v2_requires_an_explicit_trusted_finish_verifier() {
    let without_host = fixture(|_| {});
    let (identity, revision) = prepared_work(&without_host.shared, Some(2)).await;
    assert!(
        finish_prepared_work(&without_host.shared, &identity, &revision)
            .await
            .unwrap_err()
            .contains("completion contract v2 requires a trusted finish verifier")
    );

    let tmp = tempfile::tempdir().unwrap();
    let reply = tmp.path().join("reply");
    let request = tmp.path().join("request");
    std::fs::write(&reply, "reject").unwrap();
    let host_script = format!(
        "cat > '{}'; v=$(cat '{}'); if [ \"$v\" = reject ]; then echo refused >&2; exit 2; fi; if [ \"$v\" = empty ]; then exit 0; fi; cat '{}'",
        request.display(),
        reply.display(),
        reply.display()
    );
    let with_host = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), host_script],
            timeout_ms: 5_000,
        });
    });
    let (identity, revision) = prepared_work(&with_host.shared, Some(2)).await;
    for response in ["reject", "empty", "{}"] {
        std::fs::write(&reply, response).unwrap();
        let error = finish_prepared_work(&with_host.shared, &identity, &revision)
            .await
            .unwrap_err();
        assert!(
            error.contains("rejected by the integrate-check host")
                || error.contains("did not explicitly acknowledge this action"),
            "{response}: {error}"
        );
        assert_eq!(
            planner_workflow::load(&with_host.shared, SID)
                .unwrap()
                .unwrap()
                .works["work-1"]
                .status,
            WorkStatus::Accepted
        );
    }

    std::fs::write(&reply, r#"{"verified_action":"finished"}"#).unwrap();
    finish_prepared_work(&with_host.shared, &identity, &revision)
        .await
        .unwrap();
    let request_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&request).unwrap()).unwrap();
    assert_eq!(request_value["action"], "finished");
    assert_eq!(request_value["receipt"]["revision"], revision);
    assert_eq!(
        request_value["receipt"]["evidence"]["handoff"],
        "verified-log.txt"
    );
    assert_eq!(
        request_value["assignment"]["spec"]["completion_contract_version"],
        2
    );
    assert_eq!(
        planner_workflow::load(&with_host.shared, SID)
            .unwrap()
            .unwrap()
            .works["work-1"]
            .status,
        WorkStatus::Finished
    );

    let legacy = fixture(|_| {});
    let (identity, revision) = prepared_work(&legacy.shared, None).await;
    finish_prepared_work(&legacy.shared, &identity, &revision)
        .await
        .unwrap();
    assert_eq!(
        planner_workflow::load(&legacy.shared, SID)
            .unwrap()
            .unwrap()
            .works["work-1"]
            .status,
        WorkStatus::Finished
    );
}

#[tokio::test]
async fn integration_and_blocked_dispositions_pass_the_integrate_check_host() {
    let tmp = tempfile::tempdir().unwrap();
    let (verdict, stdin) = (tmp.path().join("verdict"), tmp.path().join("stdin.json"));
    let script = format!(
        "cat > '{stdin}'; v=$(cat '{verdict}'); \
         if [ \"$v\" = ok ]; then exit 0; fi; \
         if [ \"$v\" = reject ]; then echo 'a plan integrates with disposition evidence naming its guide outcome' >&2; exit 2; fi; \
         echo host-crashed >&2; exit 1",
        stdin = stdin.display(),
        verdict = verdict.display()
    );
    let fixture = fixture(|cfg| {
        cfg.routers.planner.integrate_check = Some(PlannerHostConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            timeout_ms: 5_000,
        });
    });
    let shared = &fixture.shared;
    let revision = finished_work(shared).await;
    std::fs::write(&verdict, "ok").unwrap();
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Disposition {
            key: "watch".into(),
            work_id: "work-1".into(),
            status: WorkStatus::Watching,
            reason: "future operator and population gates remain".into(),
        },
    )
    .await
    .unwrap();
    let integrate = || {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Integrate {
                key: "integrate".into(),
                work_id: "work-1".into(),
                receipt: receipt(&revision, "merge"),
            },
        )
    };
    let asked = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(&stdin).unwrap()).unwrap()
    };

    std::fs::write(&verdict, "reject").unwrap();
    let error = integrate().await.unwrap_err();
    assert!(
        error.contains("rejected by the integrate-check host")
            && error.contains("naming its guide outcome"),
        "{error}"
    );
    assert_eq!(asked()["action"], "integrate");
    assert_eq!(asked()["work_id"], "work-1");
    assert_eq!(asked()["receipt"]["revision"], revision.as_str());
    assert_eq!(asked()["receipt"]["evidence"]["merge"], "verified-log.txt");
    let status = |id: &str| planner_workflow::load(shared, SID).unwrap().unwrap().works[id].status;
    assert_eq!(status("work-1"), WorkStatus::Watching);

    std::fs::write(&verdict, "crash").unwrap();
    let error = integrate().await.unwrap_err();
    assert!(
        error.contains("unavailable")
            && error.contains("retryable")
            && error.contains("host-crashed"),
        "{error}"
    );
    assert_eq!(status("work-1"), WorkStatus::Watching);

    std::fs::write(&verdict, "ok").unwrap();
    integrate().await.unwrap();
    assert_eq!(status("work-1"), WorkStatus::Integrated);

    admit(shared, work("work-2"));
    let assignment = serde_json::to_value(
        &planner_workflow::load(shared, SID).unwrap().unwrap().works["work-2"],
    )
    .unwrap();
    let dispose = || {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Disposition {
                key: "dispose".into(),
                work_id: "work-2".into(),
                status: WorkStatus::Blocked,
                reason: "waits on Docs/BLOCKED.md#gated-key".into(),
            },
        )
    };
    std::fs::write(&verdict, "reject").unwrap();
    let error = dispose().await.unwrap_err();
    assert!(error.contains("disposition rejected"), "{error}");
    assert_eq!(asked()["action"], "disposition");
    assert_eq!(asked()["status"], "blocked");
    assert_eq!(asked()["assignment"], assignment);
    assert_eq!(asked()["reason"], "waits on Docs/BLOCKED.md#gated-key");
    assert_eq!(status("work-2"), WorkStatus::Admitted);
    std::fs::write(&verdict, "ok").unwrap();
    dispose().await.unwrap();
    assert_eq!(status("work-2"), WorkStatus::Blocked);
}

#[tokio::test]
async fn a_hold_is_verified_by_the_audit_hosts_hold_check() {
    let tmp = tempfile::tempdir().unwrap();
    let (reply, log) = (
        tmp.path().join("reply.json"),
        tmp.path().join("audit.jsonl"),
    );
    let script = audit_script(&reply, &log);
    let fixture = fixture(|cfg| audit_host(cfg, script));
    let shared = &fixture.shared;
    authorize(shared);
    let hold = |key: &'static str, reason: &'static str| {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Hold {
                key: key.into(),
                plan_id: "plan-a".into(),
                reason: reason.into(),
                detail: "plan-z must land first".into(),
            },
        )
    };
    let holds = || {
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .holds
    };

    std::fs::write(
        &reply,
        json!({"defects":[],"hold_valid":false,"reason":"plan-z is already integrated"})
            .to_string(),
    )
    .unwrap();
    let error = hold("hold-1", "dependency").await.unwrap_err();
    assert!(
        error.contains("hold refused") && error.contains("plan-z is already integrated"),
        "{error}"
    );
    let check = host_calls(&log).last().unwrap()["hold_check"].clone();
    assert_eq!(check["plan_id"], "plan-a");
    assert_eq!(check["reason"], "dependency");
    assert_eq!(check["detail"], "plan-z must land first");
    assert!(holds().is_empty());

    // The router's own rules still refuse an invalid reason without asking.
    let asked = host_calls(&log).len();
    let error = hold("hold-2", "waiting-for-review").await.unwrap_err();
    assert!(error.contains("not allowed"), "{error}");
    assert_eq!(host_calls(&log).len(), asked);

    // A host that cannot answer refuses the hold, retryably.
    std::fs::write(&reply, "nope").unwrap();
    let error = hold("hold-3", "dependency").await.unwrap_err();
    assert!(
        error.contains("UNAVAILABLE") && error.contains("retryable"),
        "{error}"
    );
    assert!(holds().is_empty());

    std::fs::write(&reply, json!({"defects":[],"hold_valid":true}).to_string()).unwrap();
    hold("hold-4", "dependency").await.unwrap();
    assert_eq!(holds()["plan-a"].reason, "dependency");
}

#[tokio::test]
async fn the_first_allocation_takes_over_an_active_native_run_and_reports_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (log, busy) = (tmp.path().join("adopt.jsonl"), tmp.path().join("busy-once"));
    let fixture_tmp = tempfile::tempdir().unwrap();
    let repo = repository(&fixture_tmp);
    let adopted = json!({"adopted":{"run":"native-7","session_id":"codex-1","runtime":"codex",
        "cancelled":true,"workers":[{"agent_id":"w1","worktree":"/repo/.scratch/plan-a"}]}});
    let script = format!(
        "e=$(cat); case \"$e\" in *adopt-native*) printf '%s\\n' \"$e\" >> '{log}'; \
         if [ ! -e '{busy}' ]; then touch '{busy}'; echo 'RAM guard busy' >&2; exit 1; fi; \
         printf '%s' '{adopted}'; exit 0;; esac; \
         child=$(printf '%s' \"$e\" | sed -n 's/.*\"child_id\":\"\\([^\"]*\\)\".*/\\1/p'); \
         d='{root}'/ws-$child; [ -d \"$d\" ] || git clone --quiet '{repo}' \"$d\" >/dev/null 2>&1; \
         printf '{{\"path\":\"%s\",\"lease\":\"lease-%s\"}}' \"$d\" \"$child\"",
        log = log.display(),
        busy = busy.display(),
        root = tmp.path().display(),
        repo = repo.display(),
    );
    let state_path = fixture_tmp.path().join("state.db");
    let shared = shared_for(&repo, &state_path, |cfg| {
        cfg.routers.planner.workspace = Some(PlannerWorkspaceConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            timeout_ms: 10_000,
        });
    });
    admit(&shared, work("work-1"));
    admit(&shared, work("work-2"));
    planner_workflow::begin_work(&shared, SID, "work-1")
        .await
        .unwrap();
    let calls = host_calls(&log);
    assert_eq!(calls.len(), 2, "retried after the RAM guard's refusal");
    assert!(calls.iter().all(|c| c["event"] == "adopt-native"));
    let wakes = wakes_with(&shared, "adopt-native:");
    assert_eq!(wakes.len(), 1);
    let reason = &wakes[0].1.reason;
    assert!(
        reason.contains("native-7") && reason.contains("w1") && reason.contains("Reconcile"),
        "{reason}"
    );
    let status = status_json(&shared).await;
    assert_eq!(status["capacity"]["native_adoption"]["ok"], true);
    assert_eq!(
        status["capacity"]["native_adoption"]["adopted"]["run"],
        "native-7"
    );

    planner_workflow::begin_work(&shared, SID, "work-2")
        .await
        .unwrap();
    assert_eq!(host_calls(&log).len(), 2, "asked once per run");

    // Reconciliation can allocate a work that failed before it had a workspace.
    // Rechecking completed native adoption must not invalidate that operation's
    // revision on every one of its optimistic retries.
    let mut corrected = work("work-3");
    admit(&shared, corrected.clone());
    corrected.scope = "corrected dependency and preserved source".into();
    planner_workflow::operate(
        &shared,
        SID,
        None,
        Operation::Reconcile {
            key: "allocate-corrected-work".into(),
            work: corrected.clone(),
            source_revision: current_revision(&repo),
            evidence: vec!["reviewed original source and corrected dependency".into()],
        },
    )
    .await
    .unwrap();
    let run = planner_workflow::load(&shared, SID).unwrap().unwrap();
    assert_eq!(run.works["work-3"].spec, corrected);
    assert!(run.works["work-3"].workspace.is_some());
    let revision = run.revision;
    kory_router::planner_guard::adopt_native_once(
        &shared,
        SID,
        shared.cfg.routers.planner.workspace.as_ref().unwrap(),
    )
    .await;
    assert_eq!(
        planner_workflow::load(&shared, SID)
            .unwrap()
            .unwrap()
            .revision,
        revision,
        "an already completed adoption check must not write planner state"
    );
}

/// Wait until the run reaches `status`.
async fn run_reaches(shared: &Arc<Shared>, status: RunStatus) {
    for _ in 0..400 {
        if planner_workflow::load(shared, SID).unwrap().unwrap().status == status {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the run never reached {status:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_interrupts_an_operator_turn_instead_of_waiting_for_it() {
    let f = fixture(|_| {});
    authorize(&f.shared);
    pin_parent(&f.shared);
    f.shared.with_session(SID, |s| s.prompt_activity = 1);
    kory_router::planner_shutdown::request(&f.shared, &json!({"sessionId":SID})).unwrap();
    let waiting = || {
        kory_router::planner_shutdown::progress(&f.shared, SID)
            .iter()
            .filter(|p| {
                p["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("interrupting the parent turn"))
            })
            .count()
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while waiting() < 1 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("shutdown interrupts an existing parent turn immediately");
    assert!(kory_router::planner_preempt::preempted(&f.shared, SID));
    assert!(
        !kory_router::planner_shutdown::progress(&f.shared, SID)
            .iter()
            .any(|p| p["message"]
                .as_str()
                .is_some_and(|m| m.contains("prompting the parent")))
    );
    f.shared.with_session(SID, |s| s.prompt_activity = 0);
    run_reaches(&f.shared, RunStatus::Paused).await;
}

#[tokio::test]
async fn shutdown_with_only_ended_attempts_never_restarts_them() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    admit(shared, work("already-recorded"));
    let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, "already-recorded")
        .await
        .unwrap();
    planner_workflow::attempt_ended(shared, SID, &identity, None, "waiting for CI".into(), false)
        .unwrap();
    let before =
        planner_workflow::load(shared, SID).unwrap().unwrap().works["already-recorded"].clone();
    kory_router::planner_shutdown::request(shared, &json!({"sessionId":SID})).unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        run_reaches(shared, RunStatus::Paused),
    )
    .await
    .expect("zero live children must not wait for a drain timeout");
    let after =
        planner_workflow::load(shared, SID).unwrap().unwrap().works["already-recorded"].clone();
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(after).unwrap()
    );
    let updates = kory_router::planner_shutdown::progress(shared, SID);
    assert!(updates.iter().all(|p| p["workersTotal"] == 0));
}

#[tokio::test]
async fn shutdown_saves_the_resume_state_stops_every_worker_and_pauses_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let stdin = tmp.path().join("shutdown-stdin.json");
    let answer = json!({"saved":["Docs/Plans/data/implementation/resume.md",".scratch/router-host/shutdown/x.json"],
        "summary":"3 works, 1 with unpushed or uncommitted source"});
    let script = format!("cat > '{}'; printf '%s' '{answer}'", stdin.display());
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 3;
        // A configured file the host does not report saving: the parent is prompted.
        cfg.routers.planner.continuation = Some("Docs/CONTINUE.md".into());
        cfg.routers.planner.shutdown = Some(PlannerShutdownConfig {
            command: Some("/bin/sh".into()),
            args: vec!["-c".into(), script],
            timeout_ms: 5_000,
            drain_timeout_secs: 2,
        });
    });
    let shared = &fixture.shared;
    for id in ["work-1", "work-2", "work-3"] {
        admit(shared, work(id));
    }
    // work-1 is mid-turn and never ends it: cancelled at its drain bound.
    planner_workflow::begin_work(shared, SID, "work-1")
        .await
        .unwrap();
    // work-2 is idle on an open sub-session: its state is already recorded;
    // shutdown must not start a follow-up or alter its attempt.
    let (second, _, _, _) = planner_workflow::begin_work(shared, SID, "work-2")
        .await
        .unwrap();
    shared.live_delegates.lock().unwrap().insert(
        "d-2".into(),
        kory_router::session::LiveDelegate {
            resume_args: None,
            parent_sid: SID.into(),
            process_key: kory_router::downstream::ProcessKey("gone".into()),
            downstream_sid: "down-2".into(),
            candidate: kory_router::candidate::CandidateId::parse("test/model").unwrap(),
            capture: Arc::default(),
            sub_sid: "sub-2".into(),
            lifecycle: None,
            worker_id: "w-2".into(),
            planner: Some(second.clone()),
            worker_token: None,
            turns: 1,
        },
    );
    planner_workflow::attempt_ended(
        shared,
        SID,
        &second,
        Some("d-2".into()),
        "waiting".into(),
        false,
    )
    .unwrap();
    // work-3 was admitted and never started: no live worker.

    use kory_router::planner_shutdown;
    assert!(planner_shutdown::request(shared, &json!({"sessionId":"no-such-session"})).is_err());
    let reply = planner_shutdown::request(shared, &json!({"sessionId": SID})).unwrap();
    assert_eq!(reply, json!({"accepted":true}));
    run_reaches(shared, RunStatus::Draining).await;
    assert!(
        planner_workflow::begin_followup(shared, SID, &second).is_err(),
        "even an explicit follow-up cannot revive an idle child during shutdown"
    );
    assert_eq!(
        planner_shutdown::request(shared, &json!({"sessionId": SID})).unwrap(),
        json!({"accepted":true}),
        "a second request joins the drain"
    );
    let error = planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Admit {
            key: "admit-4".into(),
            work: work("work-4"),
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("run is shutting down"), "{error}");
    // Capacity, audit and resumption are all off while draining.
    tick(shared, chrono::Utc::now().timestamp() + 10_000).await;
    assert!(
        planner_workflow::load(shared, SID)
            .unwrap()
            .unwrap()
            .capacity
            .resumes
            .is_empty()
    );
    // A `/implement` cannot reopen a run mid-drain.
    let mut implement = input_request(Some("mid-drain"), "/implement continue", false);
    assert!(
        planner_workflow::user_command(shared, SID, &mut implement)
            .unwrap_err()
            .contains("shutting down")
    );

    run_reaches(shared, RunStatus::Paused).await;
    let progress = planner_shutdown::progress(shared, SID);
    for update in &progress {
        for key in [
            "sessionId",
            "phase",
            "message",
            "saved",
            "workersTotal",
            "workersStopped",
            "workers",
        ] {
            assert!(update.get(key).is_some(), "{key} missing from {update}");
        }
        assert_eq!(update["sessionId"], SID);
    }
    let phases = progress
        .iter()
        .map(|p| p["phase"].as_str().unwrap())
        .collect::<Vec<_>>();
    let save_index = phases.iter().position(|p| *p == "saving").unwrap();
    assert!(save_index > 0, "children stop before saving: {phases:?}");
    assert_eq!(phases[save_index + 1], "saved");
    assert_eq!(*phases.last().unwrap(), "drained", "{phases:?}");
    assert_eq!(
        progress[save_index + 1]["saved"],
        json!([
            "Docs/Plans/data/implementation/resume.md",
            ".scratch/router-host/shutdown/x.json"
        ])
    );
    assert_eq!(
        progress[save_index + 1]["message"],
        "3 works, 1 with unpushed or uncommitted source"
    );
    assert!(
        progress[save_index + 2]["message"]
            .as_str()
            .unwrap()
            .contains("not loaded"),
        "an unloaded parent is not prompted: {}",
        progress[save_index + 2]
    );
    let done = progress.last().unwrap();
    assert_eq!(done["workersTotal"], 1);
    assert_eq!(done["workersStopped"], 1);
    assert_eq!(
        done["workers"],
        json!([{"workId":"work-1","status":"cancelled"}])
    );
    let idle = planner_workflow::load(shared, SID).unwrap().unwrap().works["work-2"]
        .attempt
        .clone()
        .unwrap();
    assert_eq!(idle.id, second.attempt_id);
    assert!(idle.ended);
    assert_eq!(shared.live_delegates.lock().unwrap()["d-2"].turns, 1);
    let asked: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stdin).unwrap()).unwrap();
    assert_eq!(asked["event"], "shutdown");
    assert_eq!(asked["session_id"], SID);
    assert_eq!(asked["run_status"], "running");
    assert_eq!(asked["works"].as_array().unwrap().len(), 3);

    // The next `/implement` resumes the paused run.
    let mut resume = input_request(Some("after-drain"), "/implement continue", false);
    planner_workflow::user_command(shared, SID, &mut resume).unwrap();
    assert_eq!(
        planner_workflow::load(shared, SID).unwrap().unwrap().status,
        RunStatus::Running
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_resume_save_is_reported_and_the_drain_still_finishes() {
    let fixture = fixture(|cfg| {
        cfg.routers.planner.shutdown = Some(PlannerShutdownConfig {
            command: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                "cat >/dev/null; echo 'disk full' >&2; exit 1".into(),
            ],
            timeout_ms: 5_000,
            drain_timeout_secs: 1,
        });
    });
    let shared = &fixture.shared;
    authorize(shared);
    kory_router::planner_shutdown::request(shared, &json!({"sessionId": SID})).unwrap();
    run_reaches(shared, RunStatus::Paused).await;
    let progress = kory_router::planner_shutdown::progress(shared, SID);
    let failed = progress.iter().find(|p| p["phase"] == "failed").unwrap();
    assert!(failed["message"].as_str().unwrap().contains("disk full"));
    assert_eq!(progress.last().unwrap()["phase"], "drained");
}

#[tokio::test]
async fn a_run_left_draining_by_a_dead_router_resumes_on_the_next_implement() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    authorize(shared);
    set_status(shared, RunStatus::Draining);
    let mut request = input_request(Some("resume"), "/implement continue", false);
    planner_workflow::user_command(shared, SID, &mut request).unwrap();
    assert_eq!(
        planner_workflow::load(shared, SID).unwrap().unwrap().status,
        RunStatus::Running
    );
}

#[tokio::test]
async fn reconciliation_allocates_an_unallocated_identity_with_its_corrected_brief() {
    let f = fixture(|_| {});
    let mut original = work("allocation-recovery");
    original.external_id = Some("Docs/Plans/OLD.md".into());
    admit(&f.shared, original.clone());
    let revision = git(&f.repo, &["rev-parse", "HEAD"]);
    let child = planner_workflow::load(&f.shared, SID)
        .unwrap()
        .unwrap()
        .works["allocation-recovery"]
        .child_id
        .clone();
    let mut corrected = original.clone();
    corrected.external_id = Some("Docs/Completed/OLD.md".into());
    corrected.scope =
        "reconcile preserved completed-guide evidence without changing its disposition".into();
    let operation = |revision: String, key: &str| Operation::Reconcile {
        key: key.into(),
        work: corrected.clone(),
        source_revision: revision,
        evidence: vec![
            "original allocator refused the stale guide; preserved source reviewed".into(),
        ],
    };
    assert!(
        planner_workflow::operate(
            &f.shared,
            SID,
            None,
            operation("0".repeat(40), "bad-source")
        )
        .await
        .is_err()
    );
    assert!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .works["allocation-recovery"]
            .workspace
            .is_none()
    );
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        operation(revision.clone(), "corrected-allocation"),
    )
    .await
    .unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let current = &run.works["allocation-recovery"];
    assert_eq!(current.child_id, child);
    assert_eq!(current.spec, corrected);
    assert_eq!(current.reconciliation.prior_specs, vec![original]);
    assert_eq!(
        current.reconciliation.source_revision.as_ref(),
        Some(&revision)
    );
    let allocated = current.workspace.as_ref().unwrap();
    assert_ne!(allocated.path, f.repo);
    assert_eq!(git(&allocated.path, &["rev-parse", "HEAD"]), revision);
    let (_, resumed, resumed_child, prompt) =
        planner_workflow::begin_work(&f.shared, SID, "allocation-recovery")
            .await
            .unwrap();
    assert_eq!(resumed.path, allocated.path);
    assert_eq!(resumed_child, child);
    assert!(prompt.contains(&corrected.scope));
}

/// A planning parent has no authorized work: the idle heartbeat must not tell
/// it to fill worker slots, and its wake census carries no fill exhortation.
#[tokio::test]
async fn a_planning_parent_gets_no_slot_filling_heartbeat() {
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 3);
    let shared = &fixture.shared;
    let mut run = planner_workflow::ensure(shared, SID).unwrap();
    run.phase = kory_router::config::PlannerPhase::Planning;
    planner_workflow::save(shared, SID, &mut run).unwrap();
    let last = parent_turn_ended(shared);

    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 3 * 3600);
    assert!(wakes_with(shared, "heartbeat:").is_empty());
    let census = kory_router::planner_wake::capacity_line(shared, &run);
    assert!(!census.contains("fill the free slots"), "{census}");

    // The human's accept moves the run to implementation; then the free
    // slots earn the heartbeat again.
    authorize(shared);
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 3 * 3600);
    assert_eq!(wakes_with(shared, "heartbeat:").len(), 1);
    assert!(kory_router::planner_wake::capacity_line(shared, &run).contains("fill the free slots"));
}

/// The human said "Not yet": the parent records that as a run-wide hold that
/// quotes them. No heartbeat, capacity wake or auto-admission fills slots
/// until the human's next message clears it.
#[tokio::test]
async fn an_awaiting_human_hold_silences_slot_filling_until_the_human_speaks() {
    let tmp = tempfile::tempdir().unwrap();
    let script = host_script(&["a"], &tmp.path().join("stdin.json"));
    let fixture = fixture(|cfg| {
        cfg.delegation.max_concurrent = 3;
        capacity_host(cfg, script, 1_000, 1_000_000);
    });
    let shared = &fixture.shared;
    authorize(shared);
    let hold = |key: &str, detail: &str| {
        planner_workflow::operate(
            shared,
            SID,
            None,
            Operation::Hold {
                key: key.into(),
                plan_id: "epic".into(),
                reason: "awaiting-human".into(),
                detail: detail.into(),
            },
        )
    };
    let error = hold("h0", "the human is not ready").await.unwrap_err();
    assert!(error.contains("quote"), "{error}");
    hold("h1", "human said \"Not yet\" to implementation")
        .await
        .unwrap();

    let last = parent_turn_ended(shared);
    tick(shared, last + 3 * 3600).await;
    assert!(wakes_with(shared, "capacity:").is_empty());
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    // It does not expire like a candidate hold.
    assert!(kory_router::planner_capacity::human_hold(&run).is_some());
    kory_router::planner_wake::heartbeat(shared, SID, &run, last + 3 * 3600);
    assert!(wakes_with(shared, "heartbeat:").is_empty());
    assert!(
        !kory_router::planner_wake::capacity_line(shared, &run).contains("fill the free slots")
    );
    assert_eq!(kory_router::planner_wake::live_workers(&run), 0);

    planner_workflow::observe_input(
        shared,
        SID,
        &input_request(Some("go"), "Yes, start implementation.", false),
    )
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(kory_router::planner_capacity::human_hold(&run).is_none());

    // The human's words lift the hold on every path they arrive by. A steer
    // into a router-owned turn is the common one while workers keep the
    // parent busy, and the one that once left a run parked overnight: the
    // human's "continue" was steered, the hold stayed, and once the child
    // wakes ran dry nothing could reach the idle parent for ten hours.
    hold("h2", "human said \"Not yet\" to the next plan")
        .await
        .unwrap();
    planner_workflow::record_steered_input(
        shared,
        SID,
        &input_request(Some("steer-1"), "continue", false),
    )
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(kory_router::planner_capacity::human_hold(&run).is_none());
    // A monitor's agent-origin message is not the human speaking.
    hold("h3", "human said \"Not yet\" once more")
        .await
        .unwrap();
    let mut monitor = input_request(Some("monitor-1"), "External monitor message", false);
    monitor.meta = serde_json::from_value(json!({
        "router_acp": {"input_id": "monitor-1", "origin": "monitor"}
    }))
    .ok();
    planner_workflow::record_steered_input(shared, SID, &monitor).unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(kory_router::planner_capacity::human_hold(&run).is_some());
}

/// An awaiting-human hold parks admission only. The parent still learns of
/// an in-flight release, and admitted work outside the held plan still
/// recovers when it stops early; the held plan's own workers wait with the
/// human. (Before this, the hold returned the whole capacity tick early.)
#[tokio::test(flavor = "multi_thread")]
async fn an_awaiting_human_hold_parks_only_admission() {
    let fixture = fixture(|cfg| cfg.delegation.max_concurrent = 4);
    let shared = &fixture.shared;
    let mut release = work("release-1");
    release.plan_id = "release".into();
    admit(shared, release);
    admit(shared, work("work-1"));
    let mut held = work("held-1");
    held.plan_id = "epic".into();
    admit(shared, held);
    pin_parent(shared);
    planner_workflow::begin_work(shared, SID, "release-1")
        .await
        .unwrap();
    for id in ["work-1", "held-1"] {
        let (identity, _, _, _) = planner_workflow::begin_work(shared, SID, id).await.unwrap();
        planner_workflow::attempt_ended(
            shared,
            SID,
            &identity,
            None,
            "stopped to wait".into(),
            false,
        )
        .unwrap();
    }
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Hold {
            key: "h1".into(),
            plan_id: "epic".into(),
            reason: "awaiting-human".into(),
            detail: "human said \"Not yet\" to the epic".into(),
        },
    )
    .await
    .unwrap();
    deliver_all(shared);
    let last = parent_turn_ended(shared);
    tick(shared, last + 61).await;
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(kory_router::planner_capacity::human_hold(&run).is_some());
    assert!(wakes_with(shared, "capacity:").is_empty());
    assert_eq!(
        wakes_with(shared, "inflight:").len(),
        1,
        "the in-flight release still wakes the idle parent"
    );
    assert!(
        run.capacity.resumes.contains_key("work-1"),
        "recovery of admitted work outside the held plan proceeds"
    );
    assert!(
        !run.capacity.resumes.contains_key("held-1"),
        "the held plan's worker waits with the human"
    );
}

/// An idle parent that no wake can reach is disclosed to the operator with
/// the gate that parks it, after ten idle minutes and then every thirty,
/// and the disclosure clears with the gate.
#[tokio::test]
async fn a_parked_idle_parent_is_disclosed_with_its_reason() {
    let fixture = fixture(|_| {});
    let shared = &fixture.shared;
    authorize(shared);
    pin_parent(shared);
    let notices = || {
        shared
            .state
            .lock()
            .unwrap()
            .log_for(SID, 50)
            .into_iter()
            .filter(|e| e.kind == "router_notice" && e.summary.contains("parked"))
            .map(|e| e.summary)
            .collect::<Vec<_>>()
    };
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(kory_router::planner_wake::parked_reason(&run).is_none());
    planner_workflow::operate(
        shared,
        SID,
        None,
        Operation::Hold {
            key: "h1".into(),
            plan_id: "epic".into(),
            reason: "awaiting-human".into(),
            detail: "human said \"Not yet\"".into(),
        },
    )
    .await
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let reason = kory_router::planner_wake::parked_reason(&run).unwrap();
    assert!(
        reason.contains("awaiting-human") && reason.contains("`epic`"),
        "{reason}"
    );
    assert!(reason.contains("\"Not yet\""), "{reason}");

    let last = parent_turn_ended(shared);
    let first = last + kory_router::planner_wake::PARKED_NOTICE_SECS;
    kory_router::planner_wake::parked_notice(shared, SID, &run, first - 1);
    assert!(notices().is_empty(), "not yet idle long enough");
    kory_router::planner_wake::parked_notice(shared, SID, &run, first + 1);
    let seen = notices();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0].contains("parked for 10 min") && seen[0].contains("`epic`"),
        "{}",
        seen[0]
    );
    kory_router::planner_wake::parked_notice(shared, SID, &run, first + 600);
    assert_eq!(notices().len(), 1, "repeats are throttled");
    kory_router::planner_wake::parked_notice(
        shared,
        SID,
        &run,
        first + 1 + kory_router::planner_wake::PARKED_REPEAT_SECS,
    );
    let seen = notices();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[1].contains("parked for 40 min"), "{}", seen[1]);

    // A busy parent is not parked, whatever the gate.
    shared.with_session(SID, |s| s.prompt_activity = 1);
    kory_router::planner_wake::parked_notice(shared, SID, &run, first + 2 * 3600);
    assert_eq!(notices().len(), 2);
    shared.with_session(SID, |s| s.prompt_activity = 0);

    // The human's words clear the gate and the disclosure with it.
    planner_workflow::observe_input(shared, SID, &input_request(Some("go"), "continue", false))
        .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert!(kory_router::planner_wake::parked_reason(&run).is_none());
    kory_router::planner_wake::parked_notice(shared, SID, &run, first + 3 * 3600);
    assert_eq!(notices().len(), 2);

    // An unanswered permission request parks the run the same way.
    planner_workflow::mutate(shared, SID, |run| {
        run.approval_waits.insert("downstream:7".into());
        Ok(())
    })
    .unwrap();
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    let reason = kory_router::planner_wake::parked_reason(&run).unwrap();
    assert!(
        reason.contains("1 unanswered permission") && reason.contains("downstream:7"),
        "{reason}"
    );
}

// ---------------------------------------------------------------------------
// Ownership is a lease, not a process (`planner_adopt::live_owner`).
// ---------------------------------------------------------------------------

/// A second session of the same checkout with an authorized implement run and
/// `pending_adoption` of `SID`, as a replacement `/implement` records it.
fn receiving_run(shared: &Arc<Shared>, into: &str) {
    let persisted = shared.state.lock().unwrap().get(SID).unwrap();
    shared
        .state
        .lock()
        .unwrap()
        .upsert(into.to_string(), persisted.clone());
    shared.sessions.lock().unwrap().insert(
        into.to_string(),
        RouterSession::rehydrated(&shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(shared, into).unwrap();
    planner_workflow::mutate(shared, into, |run| {
        run.phase = kory_router::config::PlannerPhase::Implementation;
        run.execution_request = Some("implement".into());
        run.capacity.pending_adoption = Some(SID.into());
        run.wakes.insert(
            "adoption:handoff".into(),
            planner_workflow::Wake {
                work_id: into.into(),
                reason: format!("Awaiting adoption of planner run {SID}"),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
}

/// `SID` is no longer loaded in this router (the operator closed it) while
/// this process keeps running: the surviving host of an ended coordinator.
fn unload_parent(shared: &Arc<Shared>) {
    shared.sessions.lock().unwrap().remove(SID);
}

fn lease(shared: &Arc<Shared>, owner: Option<planner_workflow::RunOwner>, heartbeat_at: i64) {
    planner_workflow::mutate(shared, SID, |run| {
        run.owner = owner;
        run.owner_heartbeat_at = heartbeat_at;
        Ok(())
    })
    .unwrap();
}

fn live_owner_of(shared: &Arc<Shared>, now: i64) -> Option<String> {
    let run = planner_workflow::load(shared, SID).unwrap().unwrap();
    kory_router::planner_adopt::live_owner(shared.as_ref(), SID, &run, now)
}

/// A unix second after which `SID`'s lease and session activity both count as
/// stale.
fn quiet_after(shared: &Arc<Shared>) -> i64 {
    let last = shared
        .state
        .lock()
        .unwrap()
        .last_activity(SID)
        .map_or(0, |(at, _)| at);
    last.max(chrono::Utc::now().timestamp()) + kory_router::planner_adopt::OWNER_STALE_SECS + 1
}

/// Everything adoption must carry over besides works: a hold, a release, an
/// undelivered operator input in the parent queue and an unacknowledged wake.
fn seed_transferable_state(shared: &Arc<Shared>, revision: &str) {
    planner_workflow::mutate(shared, SID, |run| {
        run.capacity.holds.insert(
            "plan-held".into(),
            serde_json::from_value(json!({"plan_id":"plan-held","reason":"dependency",
                "detail":"waits for work-1","expires_at_ms": i64::MAX / 2}))
            .unwrap(),
        );
        run.releases.insert(
            "release-1".into(),
            serde_json::from_value(json!({"candidate": "a".repeat(40),
                "works": {"work-1": revision},
                "checkpoints": [{"stage":"selected","revision":"a".repeat(40),"works":{},
                    "replaces":null,"evidence":{}}],
                "superseded_by": null}))
            .unwrap(),
        );
        run.inputs.insert(
            "queued-input".into(),
            planner_workflow::InputReceipt {
                origin: "human".into(),
                replayed_from: None,
                text: "operator follow-up".into(),
                attachments: vec![],
                owner: None,
                acknowledged: false,
                delivered_to: Default::default(),
            },
        );
        run.parent_queue.push(planner_workflow::QueuedParentInput {
            input_id: "queued-input".into(),
            request: PromptRequest::new(
                SID.to_string(),
                vec![ContentBlock::from("operator follow-up".to_string())],
            )
            .meta(serde_json::from_value(json!({"router_acp": {"input_id": "queued-input"}})).ok()),
        });
        run.wakes.insert(
            "ci:work-1".into(),
            planner_workflow::Wake {
                reason: "CI finished for work-1".into(),
                work_id: "work-1".into(),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
}

fn assert_lossless_transfer(shared: &Arc<Shared>, into: &str, revision: &str) {
    let adopted = planner_workflow::load(shared, into).unwrap().unwrap();
    assert_eq!(
        adopted
            .works
            .get("work-1")
            .and_then(|w| w.artifact.as_ref())
            .map(|a| &a.revision),
        Some(&revision.to_string())
    );
    assert!(adopted.works.contains_key("admitted-later"));
    assert!(adopted.capacity.holds.contains_key("plan-held"));
    assert_eq!(
        adopted.releases["release-1"]
            .works
            .get("work-1")
            .map(String::as_str),
        Some(revision)
    );
    assert_eq!(
        adopted
            .parent_queue
            .iter()
            .map(|q| q.input_id.as_str())
            .collect::<Vec<_>>(),
        vec!["queued-input"],
        "the undelivered operator input leads the new parent's queue"
    );
    assert!(adopted.inputs.contains_key("queued-input"));
    assert!(adopted.wakes.contains_key("input:queued-input"));
    assert!(!adopted.wakes["ci:work-1"].acknowledged);
    assert!(adopted.capacity.pending_adoption.is_none());
    let old = planner_workflow::load(shared, SID).unwrap().unwrap();
    assert_eq!(old.status, RunStatus::Superseded);
    assert_eq!(old.superseded_by.as_deref(), Some(into));
    assert!(old.works.is_empty() && old.releases.is_empty());
    assert!(old.capacity.holds.is_empty() && old.parent_queue.is_empty());
    assert!(old.wakes["ci:work-1"].acknowledged);
}

#[tokio::test]
async fn adoption_recomputes_capacity_wakes_and_busy_parent_recovery() {
    let mut dependent = candidate_json("dependent");
    dependent["work"]["dependencies"] = json!(["admitted-later"]);
    let reply = json!({"candidates": [
        candidate_json("held"), dependent, candidate_json("independent")
    ]});
    let f = fixture(|cfg| {
        cfg.delegation.max_concurrent = 3;
        capacity_host(
            cfg,
            format!("cat >/dev/null; printf '%s' '{reply}'"),
            1_000,
            120,
        );
    });
    let shared = &f.shared;
    let revision = finished_work(shared).await;
    admit(shared, work("admitted-later"));
    seed_transferable_state(shared, &revision);
    planner_workflow::mutate(shared, SID, |run| {
        run.capacity.last_wake_at = 1;
        run.capacity.unfilled_wakes = 5;
        run.works
            .get_mut("admitted-later")
            .unwrap()
            .reconciliation
            .required = true;
        run.wakes.insert(
            "capacity:old".into(),
            planner_workflow::Wake {
                reason: "capacity: stale inventory from the previous owner".into(),
                work_id: SID.into(),
                ..Default::default()
            },
        );
        Ok(())
    })
    .unwrap();
    pin_parent(shared);
    let pin = shared.with_session(SID, |s| s.pin.clone()).unwrap();
    receiving_run(shared, "next");
    shared.with_session("next", |s| {
        s.pin = pin;
        s.prompt_activity = 1;
    });
    unload_parent(shared);
    lease(shared, None, 0);
    let start = quiet_after(shared);
    kory_router::planner_adopt::adopt_at(shared.as_ref(), SID, "next", start).unwrap();
    assert_lossless_transfer(shared, "next", &revision);
    let run = planner_workflow::load(shared, "next").unwrap().unwrap();
    assert!(
        run.wakes["capacity:old"].acknowledged,
        "the previous inventory must not suppress the new owner's capacity clock"
    );
    kory_router::planner_capacity::tick(shared, "next", start).await;
    assert_eq!(
        planner_workflow::load(shared, "next")
            .unwrap()
            .unwrap()
            .capacity
            .last_wake_at,
        0,
        "queued operator input still takes precedence"
    );
    // Simulate the normal delivery of that operator turn before capacity resumes.
    planner_workflow::mutate(shared, "next", |run| {
        run.parent_queue.clear();
        run.inputs.get_mut("queued-input").unwrap().acknowledged = true;
        run.wakes
            .get_mut("input:queued-input")
            .unwrap()
            .acknowledged = true;
        Ok(())
    })
    .unwrap();
    shared.state.lock().unwrap().log(
        "next",
        &kory_router::state::LogEntry {
            ts: Some(start),
            kind: "tool_call".into(),
            role: "agent".into(),
            summary: "parent processing the operator turn".into(),
            ..Default::default()
        },
    );
    for elapsed in [1, 61, 120, 180] {
        kory_router::planner_capacity::tick(shared, "next", start + elapsed).await;
        let run = planner_workflow::load(shared, "next").unwrap().unwrap();
        assert!(
            !run.works.contains_key("work-independent"),
            "too early at {elapsed}"
        );
    }
    let run = planner_workflow::load(shared, "next").unwrap().unwrap();
    assert!(run.capacity.last_wake_at >= start);
    assert!(
        run.wakes
            .iter()
            .any(|(id, wake)| id.starts_with("capacity:")
                && !wake.acknowledged
                && wake.reason.contains("work-independent"))
    );
    kory_router::planner_capacity::tick(shared, "next", start + 182).await;
    let run = planner_workflow::load(shared, "next").unwrap().unwrap();
    assert!(
        run.works["work-independent"].attempt.is_some(),
        "busy parent recovered"
    );
    assert!(
        !run.works.contains_key("work-held"),
        "adopted hold still applies"
    );
    assert!(
        run.works["work-dependent"].attempt.is_none(),
        "dependency still applies"
    );
    assert!(run.works["admitted-later"].reconciliation.required);
    assert!(run.works["admitted-later"].attempt.is_none());
}

#[tokio::test]
async fn a_surviving_host_whose_coordinator_ended_no_longer_owns_the_run() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    admit(&f.shared, work("admitted-later"));
    seed_transferable_state(&f.shared, &revision);
    let now = chrono::Utc::now().timestamp();
    // Loaded here: owned, whatever the lease says.
    lease(
        &f.shared,
        Some(planner_workflow::RunOwner::current()),
        now - 100_000,
    );
    assert!(
        live_owner_of(&f.shared, now)
            .unwrap()
            .contains("loaded in this router")
    );
    // Unloaded, but this process (the owner) survives with a fresh lease: the
    // wake loop may simply not have run yet; still owned.
    unload_parent(&f.shared);
    lease(
        &f.shared,
        Some(planner_workflow::RunOwner::current()),
        now - 5,
    );
    let reason = live_owner_of(&f.shared, now).unwrap();
    assert!(
        reason.contains("confirmed it drives this run 5 s ago"),
        "{reason}"
    );
    // The lease went stale and the session has been quiet as long: the host
    // survives, the coordinator ended. The run is adoptable, losslessly.
    let quiet = quiet_after(&f.shared);
    assert_eq!(live_owner_of(&f.shared, quiet), None);
    receiving_run(&f.shared, "next");
    let report = planner_adopt::retry_pending_at(f.shared.as_ref(), "next", quiet)
        .unwrap()
        .expect("adopted");
    assert_eq!(report.works.len(), 2, "{}", report.summary());
    assert_eq!(report.holds, vec!["plan-held".to_string()]);
    assert_eq!(report.releases, vec!["release-1".to_string()]);
    assert_eq!(report.operator_inputs, vec!["queued-input".to_string()]);
    assert!(report.wakes.contains(&"ci:work-1".to_string()));
    assert_lossless_transfer(&f.shared, "next", &revision);
}

#[tokio::test]
async fn closing_the_parent_releases_ownership_at_once() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    finished_work(&f.shared).await;
    // The coordinator just answered: its session is active.
    let now = parent_turn_ended(&f.shared);
    lease(&f.shared, Some(planner_workflow::RunOwner::current()), now);
    // What `session/close` and `session/delete` do (`lifecycle::close`).
    unload_parent(&f.shared);
    planner_adopt::release(f.shared.as_ref(), SID).unwrap();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.owner, None);
    assert_eq!(run.owner_heartbeat_at, 0);
    // No owner: only the legacy quiet period stands between the run and a
    // replacement, because the session was active moments ago.
    let reason = live_owner_of(&f.shared, now).unwrap();
    assert!(reason.contains("legacy quiet period"), "{reason}");
    assert_eq!(live_owner_of(&f.shared, now + 601), None);
    // Releasing someone else's lease is not this router's to do.
    let other = planner_workflow::RunOwner {
        pid: u32::MAX,
        started_at_ms: 1,
    };
    lease(&f.shared, Some(other), now);
    planner_adopt::release(f.shared.as_ref(), SID).unwrap();
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .owner,
        Some(other)
    );
}

#[tokio::test]
async fn the_wake_loop_heartbeat_writes_only_when_due_and_never_on_a_superseded_run() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    authorize(&f.shared);
    let now = chrono::Utc::now().timestamp();
    let me = planner_workflow::RunOwner::current();
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    // `ensure` stamped this router; a fresh lease is not rewritten.
    assert_eq!(run.owner, Some(me));
    planner_adopt::heartbeat(f.shared.as_ref(), SID, &run, now).unwrap();
    let same = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(
        same.revision, run.revision,
        "no write while the lease is fresh"
    );
    // Due: renewed with the current second.
    let due = now + planner_adopt::OWNER_HEARTBEAT_SECS;
    planner_adopt::heartbeat(f.shared.as_ref(), SID, &same, due).unwrap();
    let renewed = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(renewed.owner_heartbeat_at, due);
    assert!(renewed.revision > same.revision);
    // Another router's stamp is taken over outright: this router has it loaded.
    lease(
        &f.shared,
        Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        }),
        0,
    );
    let foreign = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    planner_adopt::heartbeat(f.shared.as_ref(), SID, &foreign, due + 1).unwrap();
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .owner,
        Some(me)
    );
    // Superseded: adopted elsewhere, never re-stamped.
    let before = planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Superseded;
        run.superseded_by = Some("next".into());
        run.owner = None;
        Ok(())
    })
    .unwrap();
    planner_adopt::heartbeat(f.shared.as_ref(), SID, &before, due + 100).unwrap();
    let after = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(after.owner, None);
    assert_eq!(after.revision, before.revision);
}

#[tokio::test]
async fn a_living_coordinator_or_worker_keeps_the_run_whatever_its_host_pid_says() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    admit(&f.shared, work("stopped"));
    let (worker, _, _, _) = planner_workflow::begin_work(&f.shared, SID, "stopped")
        .await
        .unwrap();
    unload_parent(&f.shared);
    let me = planner_workflow::RunOwner::current();

    // A live worker attempt fences the run even with a stale parent lease.
    let quiet = quiet_after(&f.shared);
    lease(&f.shared, Some(me), 1);
    let reason = live_owner_of(&f.shared, quiet).unwrap();
    assert!(reason.contains("live attempt owner"), "{reason}");
    planner_workflow::attempt_ended(&f.shared, SID, &worker, None, "interrupted".into(), true)
        .unwrap();

    // A stale lease but recent session activity (the coordinator is mid-turn
    // and the wake loop merely late): still owned.
    let last = parent_turn_ended(&f.shared);
    lease(&f.shared, Some(me), 1);
    let reason = live_owner_of(&f.shared, last + 10).unwrap();
    assert!(reason.contains("session was active"), "{reason}");

    // A lease a pre-heartbeat router stamped: trusted while its process exists.
    let quiet = quiet_after(&f.shared);
    lease(&f.shared, Some(me), 0);
    let reason = live_owner_of(&f.shared, quiet).unwrap();
    assert!(reason.contains("predates ownership heartbeats"), "{reason}");
    receiving_run(&f.shared, "next");
    assert!(
        planner_adopt::retry_pending_at(f.shared.as_ref(), "next", quiet)
            .unwrap()
            .is_none()
    );
    let next = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    assert_eq!(next.capacity.pending_adoption.as_deref(), Some(SID));
    assert!(
        next.wakes["adoption:handoff"]
            .reason
            .contains("predates ownership heartbeats"),
        "{}",
        next.wakes["adoption:handoff"].reason
    );
    assert!(next.works.is_empty());
    assert_eq!(
        planner_workflow::load(&f.shared, SID)
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Running
    );

    // A dead process holds nothing, legacy stamp or not.
    lease(
        &f.shared,
        Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        }),
        0,
    );
    assert_eq!(live_owner_of(&f.shared, quiet), None);
}

/// When the source's owner comes back during adoption.
#[derive(Clone, Copy, PartialEq)]
enum Race {
    /// Before the adopter's first write: the retry claim on the destination.
    BeforeRetryClaim,
    /// Between the liveness check and the claim write on the source.
    OnSourceClaim,
}

/// A store that renews the source's lease at the chosen moment, as the old
/// router's wake loop would, then performs the adopter's write.
struct RacingStore<'a> {
    shared: &'a Shared,
    race: Race,
    raced: std::sync::atomic::AtomicBool,
}

impl RacingStore<'_> {
    fn renew_source_lease(&self) {
        let source = planner_workflow::load(self.shared, SID).unwrap().unwrap();
        kory_router::planner_adopt::heartbeat(
            self.shared,
            SID,
            &source,
            chrono::Utc::now().timestamp() + 1_000_000,
        )
        .unwrap();
    }
}

impl kory_router::planner_adopt::RunStore for RacingStore<'_> {
    fn load(&self, sid: &str) -> Result<Option<planner_workflow::PlannerRun>, String> {
        self.shared.load(sid)
    }
    fn save(&self, sid: &str, run: &mut planner_workflow::PlannerRun) -> Result<(), String> {
        let trigger = match self.race {
            Race::BeforeRetryClaim => sid != SID,
            Race::OnSourceClaim => sid == SID,
        };
        if trigger && !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.renew_source_lease();
        }
        self.shared.save(sid, run)
    }
    fn last_activity(&self, sid: &str) -> Option<i64> {
        self.shared.last_activity(sid)
    }
    fn updated_at(&self, sid: &str) -> Option<u64> {
        self.shared.updated_at(sid)
    }
    fn run_ids_beside(&self, sid: &str) -> Result<Vec<String>, String> {
        self.shared.run_ids_beside(sid)
    }
    fn loaded_here(&self, _sid: &str) -> bool {
        false
    }
    fn session_exists(&self, sid: &str) -> bool {
        self.shared.session_exists(sid)
    }
}

#[tokio::test]
async fn an_owner_renewing_its_lease_during_adoption_keeps_the_run() {
    use kory_router::planner_adopt::{self, RunStore};
    for race in [Race::BeforeRetryClaim, Race::OnSourceClaim] {
        let f = fixture(|_| {});
        let revision = finished_work(&f.shared).await;
        unload_parent(&f.shared);
        let quiet = quiet_after(&f.shared);
        lease(&f.shared, Some(planner_workflow::RunOwner::current()), 1);
        receiving_run(&f.shared, "next");
        let store = RacingStore {
            shared: &f.shared,
            race,
            raced: Default::default(),
        };
        // Without the race the run is adoptable at `quiet`.
        assert_eq!(
            planner_adopt::live_owner(&store, SID, &store.load(SID).unwrap().unwrap(), quiet),
            None
        );
        let outcome = planner_adopt::retry_pending_at(&store, "next", quiet);
        assert!(store.raced.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            matches!(outcome, Ok(None) | Err(_)),
            "a renewed lease must refuse the takeover: {outcome:?}"
        );
        let source = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
        assert_eq!(source.status, RunStatus::Running, "{race:?}");
        assert_eq!(
            source
                .works
                .get("work-1")
                .and_then(|w| w.artifact.as_ref())
                .map(|a| &a.revision),
            Some(&revision)
        );
        let next = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
        assert!(next.works.is_empty(), "no partial takeover ({race:?})");
        assert_eq!(next.capacity.pending_adoption.as_deref(), Some(SID));
        assert!(
            next.wakes["adoption:handoff"]
                .reason
                .contains("confirmed it drives this run"),
            "{}",
            next.wakes["adoption:handoff"].reason
        );
    }
}

impl std::fmt::Debug for Race {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Race::BeforeRetryClaim => "before the retry claim",
            Race::OnSourceClaim => "on the source claim",
        })
    }
}

#[tokio::test]
async fn an_adoption_interrupted_after_its_claim_resumes_losslessly() {
    use kory_router::planner_adopt;
    let f = fixture(|_| {});
    let revision = finished_work(&f.shared).await;
    admit(&f.shared, work("admitted-later"));
    seed_transferable_state(&f.shared, &revision);
    unload_parent(&f.shared);
    // Phase 1 happened, the adopter died before phases 2 and 3.
    planner_workflow::mutate(&f.shared, SID, |run| {
        run.status = RunStatus::Superseded;
        run.superseded_by = Some("next".into());
        Ok(())
    })
    .unwrap();
    receiving_run(&f.shared, "next");
    // The claimed run is fenced for its old coordinator meanwhile.
    let refused = planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Admit {
            key: "late-admit".into(),
            work: work("late"),
        },
    )
    .await
    .unwrap_err();
    assert!(refused.contains("resumed by session next"), "{refused}");
    let report = planner_adopt::retry_pending_at(f.shared.as_ref(), "next", quiet_after(&f.shared))
        .unwrap()
        .expect("resumed adoption");
    assert_eq!(report.works.len(), 2, "{}", report.summary());
    assert_lossless_transfer(&f.shared, "next", &revision);
    // Status still answers on the superseded record.
    planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Status {
            works_only: false,
            offset: 0,
            work_id: None,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn pending_adoption_audits_and_gates_describe_recovery_instead_of_demanding_admission() {
    let tmp = tempfile::tempdir().unwrap();
    let capacity = tmp.path().join("capacity.json");
    let log = tmp.path().join("audit.jsonl");
    let reply = tmp.path().join("audit.json");
    std::fs::write(&reply, defects(&["RELEASE_BUILD_FAILED"])).unwrap();
    let f = fixture(|cfg| {
        capacity_host(cfg, host_script(&["a"], &capacity), 1000, 1000000);
        audit_host(cfg, audit_script(&reply, &log));
    });
    authorize(&f.shared);
    pending_source(&f.shared, RunStatus::Draining, None);
    // An idle parent with open findings: the audit wake carries the notice.
    let now = parent_turn_ended(&f.shared) + 61;
    tick(&f.shared, now).await;
    let run = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert_eq!(run.capacity.pending_adoption.as_deref(), Some("source"));
    let handoff = run.wakes["adoption:handoff"].reason.clone();
    assert!(handoff.contains("source"), "{handoff}");
    // The audit keeps its findings but tells the parent what the router refuses.
    let audits = wakes_with(&f.shared, "audit:");
    assert!(!audits.is_empty());
    for (_, wake) in &audits {
        assert!(
            wake.reason.contains("RELEASE_BUILD_FAILED"),
            "{}",
            wake.reason
        );
        assert!(
            wake.reason.contains("Ownership recovery is pending"),
            "{}",
            wake.reason
        );
        assert!(wake.reason.contains(&handoff), "{}", wake.reason);
    }
    // A turn that ends on those findings: the gate never lists the capacity
    // host's candidates for admission.
    kory_router::planner_guard::parent_turn_ended(&f.shared, SID, now + 1);
    tick(&f.shared, now + 1).await;
    let gates = wakes_with(&f.shared, "gate:");
    assert_eq!(gates.len(), 1);
    let gate = &gates[0].1.reason;
    assert!(gate.contains("Ownership recovery is pending"), "{gate}");
    assert!(!gate.contains("Admit up to"), "{gate}");
    assert!(!gate.contains("work_id work-a"), "{gate}");
    // Admission and dispatch of the not-yet-transferred identity say why.
    let admit_error = planner_workflow::operate(
        &f.shared,
        SID,
        None,
        Operation::Admit {
            key: "premature".into(),
            work: work("premature"),
        },
    )
    .await
    .unwrap_err();
    assert!(
        admit_error.contains("adoption of source is pending"),
        "{admit_error}"
    );
    assert!(admit_error.contains(&handoff), "{admit_error}");
    let dispatch_error = planner_workflow::begin_work(&f.shared, SID, "work-from-source")
        .await
        .unwrap_err();
    assert!(
        dispatch_error.contains("adoption of source is pending")
            && dispatch_error.contains("do not re-admit"),
        "{dispatch_error}"
    );
    // Hosts read the same state.
    let status = status_json(&f.shared).await;
    assert_eq!(status["capacity"]["pending_adoption"], json!("source"));
    assert_eq!(
        status["capacity"]["pending_adoption_reason"],
        json!(handoff)
    );
}

#[test]
fn send_input_to_a_session_without_a_planner_run_is_durable_idempotent_and_withdrawable() {
    use kory_router::session_input;
    let f = fixture(|_| {});
    let store = StateStore::load(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    );
    assert!(planner_workflow::load(&f.shared, SID).unwrap().is_none());
    assert!(!session_input::planner_session(&store, SID).unwrap());
    let send = |id: &str, message: &str| session_input::send(&store, SID, &f.repo, id, message);
    assert!(
        send("bad id!", "text")
            .unwrap_err()
            .contains("input id must be")
    );
    assert!(
        session_input::send(&store, SID, Path::new("/"), "review-1", "text")
            .unwrap_err()
            .contains("does not match --cwd")
    );
    let first = send("review-1", "Real fixtures must gate again").unwrap();
    assert!(!first.planner && first.queued && !first.delivered && !first.acknowledged);
    assert_eq!(first.origin, "agent");
    // The same id with the same text is a receipt, not a second message.
    let retry = send("review-1", "Real fixtures must gate again").unwrap();
    assert!(retry.queued && retry.delivery.is_none());
    assert!(
        send("review-1", "different text")
            .unwrap_err()
            .contains("different original message")
    );
    send("review-2", "Second correction").unwrap();
    let readonly = StateStore::open_readonly(
        &f.state_path,
        Retention {
            max_age: std::time::Duration::MAX,
        },
    )
    .unwrap();
    assert!(
        session_input::status(&readonly, SID, "review-1")
            .unwrap()
            .queued
    );
    assert!(
        session_input::status(&readonly, SID, "missing")
            .unwrap_err()
            .contains("unknown session input")
    );
    let listed = session_input::list(&readonly, SID).unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|s| s.input_id.as_str())
            .collect::<Vec<_>>(),
        ["review-1", "review-2"]
    );
    // Preview selects without writing; apply needs a reason and keeps the text.
    let preview =
        session_input::withdraw(&store, SID, &f.repo, Some("review-1"), false, "", false).unwrap();
    assert_eq!(preview.len(), 1);
    assert!(preview[0].withdrawn.is_none());
    assert!(
        session_input::withdraw(&store, SID, &f.repo, Some("review-1"), false, "", true)
            .unwrap_err()
            .contains("requires a reason")
    );
    let withdrawn = session_input::withdraw(
        &store,
        SID,
        &f.repo,
        Some("review-1"),
        false,
        "obsolete",
        true,
    )
    .unwrap();
    assert_eq!(withdrawn[0].withdrawn.as_ref().unwrap().reason, "obsolete");
    assert!(!withdrawn[0].queued && !withdrawn[0].acknowledged);
    assert_eq!(session_input::list(&store, SID).unwrap().len(), 1);
    // A withdrawn id cannot be reopened by resending it.
    assert!(
        !send("review-1", "Real fixtures must gate again")
            .unwrap()
            .queued
    );
    let drained =
        session_input::withdraw(&store, SID, &f.repo, None, false, "superseded", true).unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].input_id, "review-2");
    assert!(session_input::list(&store, SID).unwrap().is_empty());
    // Once the session has a planner run, the command routes to the run's queue.
    authorize(&f.shared);
    assert!(session_input::planner_session(&store, SID).unwrap());
}

/// Adds a session (and its empty run) beside SID, as a restarted parent would have.
fn sibling_run(f: &Fixture, sid: &str) {
    let persisted = f.shared.state.lock().unwrap().get(SID).unwrap();
    f.shared
        .state
        .lock()
        .unwrap()
        .upsert(sid.into(), persisted.clone());
    f.shared.sessions.lock().unwrap().insert(
        sid.into(),
        RouterSession::rehydrated(&f.shared.cfg, &persisted, Vec::new()),
    );
    planner_workflow::ensure(&f.shared, sid).unwrap();
}

/// SID holds two interrupted works with trees; the run `next` admitted its own copies first.
/// `tree` keeps a tree on next's copy of "started" (the negative control).
async fn split_admission_fixture() -> Fixture {
    let f = fixture(|_| {});
    let mut started = work("started");
    started.external_id = Some("external-2".into());
    for spec in [work("retry"), started] {
        let id = spec.work_id.clone();
        admit(&f.shared, spec);
        let (identity, _, _, _) = planner_workflow::begin_work(&f.shared, SID, &id)
            .await
            .unwrap();
        planner_workflow::attempt_ended(
            &f.shared,
            SID,
            &identity,
            None,
            "router exited".into(),
            false,
        )
        .unwrap();
    }
    let source = planner_workflow::mutate(&f.shared, SID, |run| {
        run.owner = Some(planner_workflow::RunOwner {
            pid: u32::MAX,
            started_at_ms: 1,
        });
        Ok(())
    })
    .unwrap();
    assert!(source.works["retry"].workspace.is_some());
    sibling_run(&f, "next");
    planner_workflow::mutate(&f.shared, "next", |run| {
        for id in ["retry", "started"] {
            let mut copy = source.works[id].clone();
            copy.child_id = format!("child-next-{id}");
            copy.spec.scope = "resume the existing branch".into();
            copy.reconciliation = Default::default();
            if id == "retry" {
                // Admitted, allocation refused: an ended attempt and no tree.
                copy.workspace = None;
            }
            copy.status = WorkStatus::Interrupted;
            run.works.insert(id.into(), copy);
        }
        Ok(())
    })
    .unwrap();
    f
}

#[tokio::test]
async fn adoption_gives_an_unstarted_duplicate_the_source_tree_identity() {
    use kory_router::planner_adopt;
    let f = split_admission_fixture().await;
    let source = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    let report = {
        let store = f.shared.state.lock().unwrap();
        planner_adopt::adopt(&*store, SID, "next").unwrap()
    };
    assert_eq!(report.conflicting_works, vec!["started".to_string()]);
    let next = planner_workflow::load(&f.shared, "next").unwrap().unwrap();
    let retry = &next.works["retry"];
    assert_eq!(retry.child_id, source.works["retry"].child_id);
    assert_eq!(retry.spec, source.works["retry"].spec);
    assert_eq!(
        retry.workspace.as_ref().map(|w| (&w.path, &w.lease)),
        source.works["retry"]
            .workspace
            .as_ref()
            .map(|w| (&w.path, &w.lease))
    );
    assert!(
        retry
            .reconciliation
            .prior_specs
            .iter()
            .any(|spec| spec.scope == "resume the existing branch")
    );
    // A destination copy that holds its own tree keeps its identity.
    assert_eq!(next.works["started"].child_id, "child-next-started");
    let left = planner_workflow::load(&f.shared, SID).unwrap().unwrap();
    assert!(!left.works.contains_key("retry"));
    assert!(left.works.contains_key("started"));
}

#[tokio::test]
async fn split_works_readopt_through_the_successor_chain_and_only_from_a_superseded_run() {
    use kory_router::planner_adopt;
    let f = split_admission_fixture().await;
    sibling_run(&f, "mid");
    let store = f.shared.state.lock().unwrap();
    // A running source is adopted the ordinary way, never by --split-works.
    assert!(planner_adopt::readopt_split_works(&*store, SID, "next").is_err());
    // The split as routers before this fix left it: SID superseded by "mid", "mid" by "next",
    // both works still with SID.
    for (sid, by) in [(SID, "mid"), ("mid", "next")] {
        let mut run = planner_adopt::RunStore::load(&*store, sid)
            .unwrap()
            .unwrap();
        run.status = RunStatus::Superseded;
        run.superseded_by = Some(by.into());
        planner_adopt::RunStore::save(&*store, sid, &mut run).unwrap();
    }
    // A run outside the chain cannot take them.
    assert!(planner_adopt::readopt_split_works(&*store, "mid", SID).is_err());
    let report = planner_adopt::readopt_split_works(&*store, SID, "next").unwrap();
    assert_eq!(
        report
            .works
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["retry"]
    );
    assert_eq!(report.conflicting_works, vec!["started".to_string()]);
    let next = planner_adopt::RunStore::load(&*store, "next")
        .unwrap()
        .unwrap();
    let left = planner_adopt::RunStore::load(&*store, SID)
        .unwrap()
        .unwrap();
    assert!(next.works["retry"].workspace.is_some());
    assert_eq!(next.works["started"].child_id, "child-next-started");
    assert!(!left.works.contains_key("retry"));
    assert!(left.works.contains_key("started"));
    // Idempotent: nothing more moves.
    let again = planner_adopt::readopt_split_works(&*store, SID, "next").unwrap();
    assert!(again.works.is_empty());
}
