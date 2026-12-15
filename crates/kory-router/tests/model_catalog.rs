//! Model catalog downloads against a local stand-in for GitHub.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use kory_router::candidate::{BUILTIN_PROVIDERS, CandidateId, TaskClass};
use kory_router::config::Config;
use kory_router::model_catalog::{self, REFRESH_EVERY, Snapshot, Source};
use kory_router::session::Shared;
use serde_yaml::Value;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

struct Fixture {
    files: HashMap<String, String>,
    commit: String,
    committed: String,
    /// Every request: path, `ref` query, authorization header.
    requests: Vec<(String, Option<String>, Option<String>)>,
}

type FixtureState = Arc<Mutex<Fixture>>;

async fn head(
    State(fixture): State<FixtureState>,
    headers: HeaderMap,
) -> axum::Json<serde_json::Value> {
    let mut fixture = fixture.lock().unwrap();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    fixture.requests.push(("commits/main".into(), None, auth));
    axum::Json(serde_json::json!({
        "sha": fixture.commit,
        "commit": {"committer": {"date": fixture.committed}},
    }))
}

async fn contents(
    State(fixture): State<FixtureState>,
    UrlPath(file): UrlPath<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<String, StatusCode> {
    let mut fixture = fixture.lock().unwrap();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    fixture
        .requests
        .push((file.clone(), query.get("ref").cloned(), auth));
    let name = file.strip_suffix(".yaml").ok_or(StatusCode::NOT_FOUND)?;
    fixture
        .files
        .get(name)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)
}

async fn serve(fixture: FixtureState) -> String {
    let app = axum::Router::new()
        .route("/repos/hickoryai/kory-cli/commits/main", get(head))
        .route(
            "/repos/hickoryai/kory-cli/contents/crates/kory-router/data/providers/{file}",
            get(contents),
        )
        .with_state(fixture);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

fn source(api: &str, token: Option<&str>) -> Source {
    Source {
        repository_api: format!("{api}/repos/hickoryai/kory-cli"),
        branch: model_catalog::BRANCH.to_string(),
        token: token.map(str::to_string),
    }
}

#[tokio::test]
async fn the_default_source_reads_kory_cli_main_on_github() {
    let source = Source::github().await;
    assert_eq!(
        source.head_url(),
        "https://api.github.com/repos/hickoryai/kory-cli/commits/main"
    );
    assert_eq!(
        source.contents_url("codex", COMMIT),
        format!(
            "https://api.github.com/repos/hickoryai/kory-cli/contents/\
             crates/kory-router/data/providers/codex.yaml?ref={COMMIT}"
        )
    );
}

#[test]
fn an_overridden_repository_address_builds_its_own_urls() {
    let source = Source {
        repository_api: "http://127.0.0.1:9/repos/someone/fork/".into(),
        branch: "next".into(),
        token: None,
    };
    assert_eq!(
        source.head_url(),
        "http://127.0.0.1:9/repos/someone/fork/commits/next"
    );
    assert_eq!(
        source.contents_url("claude", "abc1234"),
        "http://127.0.0.1:9/repos/someone/fork/contents/\
         crates/kory-router/data/providers/claude.yaml?ref=abc1234"
    );
}

/// The built-in provider files, codex with a GPT-6.4 Astra row (6.2 Astra's numbers).
fn files_with_a_new_astra() -> HashMap<String, String> {
    let mut files: HashMap<String, String> = BUILTIN_PROVIDERS
        .iter()
        .map(|(name, text)| (name.to_string(), text.to_string()))
        .collect();
    let mut codex: Value = serde_yaml::from_str(&files["codex"]).unwrap();
    let astra = codex["models"]["astra"].as_sequence_mut().unwrap();
    let mut newer = astra
        .iter()
        .find(|row| row["id"] == "gpt-6.2-astra")
        .unwrap()
        .clone();
    newer["id"] = "gpt-6.4-astra".into();
    newer["version"] = 6.4.into();
    newer["display_name"] = "GPT-6.4 Astra".into();
    astra.insert(0, newer);
    files.insert("codex".into(), serde_yaml::to_string(&codex).unwrap());
    files
}

fn fixture(files: HashMap<String, String>) -> FixtureState {
    Arc::new(Mutex::new(Fixture {
        files,
        commit: COMMIT.into(),
        committed: "2099-01-01T00:00:00Z".into(),
        requests: Vec::new(),
    }))
}

#[tokio::test]
async fn a_download_reads_every_provider_file_at_the_head_commit() {
    let fixture = fixture(files_with_a_new_astra());
    let api = serve(fixture.clone()).await;

    let snapshot = model_catalog::fetch(&source(&api, Some("t0k")), None, 1_000)
        .await
        .unwrap();
    assert_eq!(snapshot.commit, COMMIT);
    assert_eq!(
        snapshot.committed_at,
        chrono::DateTime::parse_from_rfc3339("2099-01-01T00:00:00Z")
            .unwrap()
            .timestamp()
    );
    assert_eq!(snapshot.fetched_at, 1_000);
    assert_eq!(snapshot.files.len(), BUILTIN_PROVIDERS.len());
    assert!(snapshot.files["codex"].contains("gpt-6.4-astra"));
    {
        let fixture = fixture.lock().unwrap();
        assert_eq!(fixture.requests.len(), 1 + BUILTIN_PROVIDERS.len());
        for (path, reference, auth) in &fixture.requests {
            assert_eq!(auth.as_deref(), Some("Bearer t0k"), "{path}");
            if path != "commits/main" {
                assert_eq!(reference.as_deref(), Some(COMMIT), "{path}");
            }
        }
    }

    let again = model_catalog::fetch(&source(&api, None), Some(&snapshot), 2_000)
        .await
        .unwrap();
    assert_eq!(again.files, snapshot.files);
    assert_eq!(again.fetched_at, 2_000);
    let fixture_now = fixture.lock().unwrap();
    assert_eq!(
        fixture_now.requests.len(),
        2 + BUILTIN_PROVIDERS.len(),
        "an unchanged head reads no file"
    );
    assert_eq!(
        fixture_now.requests.last().unwrap().2,
        None,
        "no token, no header"
    );
}

#[tokio::test]
async fn a_download_missing_any_file_fails_whole() {
    let mut files = files_with_a_new_astra();
    files.remove("grok");
    let api = serve(fixture(files)).await;
    let err = model_catalog::fetch(&source(&api, None), None, 0)
        .await
        .unwrap_err();
    assert!(err.contains("grok.yaml"), "{err}");
    assert!(err.contains("404"), "{err}");
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_last_good_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-catalog.json");
    let good = Snapshot {
        commit: "f".repeat(40),
        committed_at: 1,
        fetched_at: 0,
        files: Default::default(),
    };
    std::fs::write(&path, serde_json::to_string(&good).unwrap()).unwrap();
    let mut files = files_with_a_new_astra();
    files.remove("kimi");
    let api = serve(fixture(files)).await;
    assert!(
        model_catalog::refresh_cache(&path, &source(&api, None), REFRESH_EVERY.as_secs() as i64)
            .await
            .is_err()
    );
    assert_eq!(model_catalog::load_cache(&path), Some(good));
}

#[tokio::test]
async fn malformed_provider_data_keeps_the_last_good_metadata_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::from_yaml(&format!(
        "state_file: {}\nagents:\n  - name: codex\n",
        dir.path().join("router.db").display()
    ))
    .unwrap();
    let path = dir.path().join("model-catalog.json");
    let candidate = CandidateId::new("codex", "gpt-6.3-astra");
    let baseline = Shared::new(cfg.clone()).unwrap();
    assert_ne!(
        baseline.scores().lookup(&candidate).quality(TaskClass::Ops),
        3.49
    );
    drop(baseline);

    let mut files = files_with_a_new_astra();
    let mut codex: Value = serde_yaml::from_str(&files["codex"]).unwrap();
    let astra = codex["models"]["astra"]
        .as_sequence_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["id"] == candidate.model.as_str())
        .unwrap();
    astra.as_mapping_mut().unwrap().shift_remove("quality");
    astra["default_quality"] = 3.49.into();
    files.insert("codex".into(), serde_yaml::to_string(&codex).unwrap());

    let fixture = fixture(files);
    let api = serve(fixture.clone()).await;
    let source = source(&api, None);
    let good = model_catalog::refresh_cache(&path, &source, 1_000)
        .await
        .unwrap()
        .unwrap();
    let running = Shared::new(cfg.clone()).unwrap();
    assert_eq!(
        running.scores().lookup(&candidate).quality(TaskClass::Ops),
        3.49
    );
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.commit = "e".repeat(40);
        fixture.committed = "2099-01-02T00:00:00Z".into();
        fixture.files.insert("codex".into(), "models: [".into());
    }
    let error =
        model_catalog::refresh_cache(&path, &source, 1_000 + REFRESH_EVERY.as_secs() as i64)
            .await
            .unwrap_err();
    assert!(
        error.contains("codex.yaml") && error.contains("invalid YAML"),
        "{error}"
    );
    assert_eq!(model_catalog::load_cache(&path), Some(good));

    drop(running);
    let restarted = Shared::new(cfg).unwrap();
    assert_eq!(
        restarted
            .scores()
            .lookup(&candidate)
            .quality(TaskClass::Ops),
        3.49
    );
}

#[tokio::test]
async fn downloaded_models_only_affect_scores_after_local_admission() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("router.db");
    let config = format!(
        r#"state_file: {}
agents:
  - name: codex
    provider: codex
    command: {{type: stdio, command: mock-codex}}
    model_selection:
      type: spawn-config
      process_template:
        args: ["--model", "${{model_id}}"]
        env:
          MODEL_ID: "${{model_id}}"
"#,
        state.display(),
    );
    let existing = CandidateId::new("codex", "gpt-6.3-astra");
    let new = CandidateId::new("codex", "gpt-6.4-astra");
    let alias = CandidateId::new("codex", "astra-custom");
    let mut cfg = Config::from_yaml(&config).unwrap();
    let mut alias_model = cfg.model_config(&existing).unwrap().clone();
    alias_model.id.clone_from(&alias.model);
    alias_model.api_model = Some(existing.model.clone());
    alias_model.family = None;
    cfg.agents[0].models.push(alias_model);
    let shared = Shared::new(cfg.clone()).unwrap();
    let before = shared.scores().lookup(&existing).quality(TaskClass::Ops);
    let before_keys = shared.target_keys();

    let mut files = files_with_a_new_astra();
    let mut codex: Value = serde_yaml::from_str(&files["codex"]).unwrap();
    for row in codex["models"]["astra"].as_sequence_mut().unwrap() {
        if row["id"] == existing.model.as_str() || row["id"] == new.model.as_str() {
            row.as_mapping_mut().unwrap().shift_remove("quality");
            row["default_quality"] = 3.49.into();
            row["pricing"]["input_per_mtok"] = 11.0.into();
            let alias = format!("remote-alias-{}", row["id"].as_str().unwrap());
            row["api_model"] = alias.into();
        }
    }
    files.insert("codex".into(), serde_yaml::to_string(&codex).unwrap());
    let fixture = fixture(files);
    let api = serve(fixture.clone()).await;

    model_catalog::tick(&shared, || async { source(&api, None) }).await;
    assert_ne!(before, 3.49);
    assert_eq!(
        shared.scores().lookup(&existing).quality(TaskClass::Ops),
        3.49
    );
    assert_eq!(
        shared
            .pricing_for("no-session", &existing)
            .unwrap()
            .input_per_mtok,
        11.0
    );
    assert_eq!(
        shared.runtime_config().wire_api_model(&existing),
        existing.model
    );
    assert!(shared.scores().row(&new).is_none());
    assert_eq!(shared.target_keys(), before_keys);
    for target in shared.targets.lock().unwrap().values() {
        assert!(
            !target
                .spec
                .args
                .iter()
                .any(|value| value.contains(&new.model))
        );
        assert!(
            !target
                .spec
                .env
                .iter()
                .any(|(_, value)| value.contains(&new.model))
        );
    }

    let cached_only = Shared::new(cfg.clone()).unwrap();
    assert_eq!(cached_only.target_keys(), before_keys);
    assert_eq!(
        cached_only.scores().lookup(&alias).quality(TaskClass::Ops),
        3.49
    );
    let requests = fixture.lock().unwrap().requests.len();
    model_catalog::tick(&shared, || async { source(&api, None) }).await;
    assert_eq!(fixture.lock().unwrap().requests.len(), requests);

    let mut off = cfg.clone();
    off.model_catalog.refresh = false;
    off.pinned_versions
        .insert("codex/astra".into(), "gpt-6.2-astra".into());
    shared.install_runtime_config(off);
    assert_eq!(
        shared.scores().lookup(&alias).quality(TaskClass::Ops),
        before
    );
    assert_ne!(
        shared
            .pricing_for("no-session", &existing)
            .unwrap()
            .input_per_mtok,
        11.0
    );
    assert!(
        !shared
            .candidates
            .lock()
            .unwrap()
            .iter()
            .find(|candidate| candidate.id == existing)
            .unwrap()
            .auto_eligible
    );
    assert_eq!(
        model_catalog::tick(&shared, || async { panic!("refresh disabled") }).await,
        REFRESH_EVERY
    );
    assert_eq!(
        shared.scores().lookup(&alias).quality(TaskClass::Ops),
        before
    );

    shared.install_runtime_config(cfg.clone());
    model_catalog::tick(&shared, || async { source(&api, None) }).await;
    assert_eq!(shared.scores().lookup(&alias).quality(TaskClass::Ops), 3.49);
    assert_eq!(fixture.lock().unwrap().requests.len(), requests);

    kory_router::model_discovery::observe(&shared, "codex", std::slice::from_ref(&new.model));
    assert_eq!(shared.scores().lookup(&new).quality(TaskClass::Ops), 3.49);
    assert!(
        shared
            .runtime_config()
            .model_config(&new)
            .unwrap()
            .provisional
            .is_none()
    );
    assert_eq!(shared.runtime_config().wire_api_model(&new), new.model);
    let downstream_key = kory_router::downstream::ProcessKey(format!("codex#{}", new.model));
    {
        let targets = shared.targets.lock().unwrap();
        let spec = &targets.get(&downstream_key).unwrap().spec;
        assert!(spec.args.contains(&new.model));
        assert!(
            spec.env
                .contains(&("MODEL_ID".to_string(), new.model.clone()))
        );
    }

    let restarted = Shared::new(cfg.clone()).unwrap();
    assert!(restarted.target_keys().contains(&downstream_key));
    assert_eq!(
        restarted.scores().lookup(&new).quality(TaskClass::Ops),
        3.49
    );

    kory_router::model_discovery::observe(&shared, "codex", &[]);
    assert!(!shared.target_keys().contains(&downstream_key));
    assert!(shared.scores().row(&new).is_none());

    let mut off = cfg;
    off.model_catalog.refresh = false;
    let off = Shared::new(off).unwrap();
    assert_eq!(
        off.scores().lookup(&existing).quality(TaskClass::Ops),
        before
    );
}
