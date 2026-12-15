//! Durable release checkpoints. The parent and repository host retain all
//! deployment authority; these records prevent a restart from losing the
//! frozen candidate, outstanding evidence, or disposition step.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::planner_workflow::{PlannerRun, Receipt, WorkStatus, finished_revision};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Selected,
    CandidatePassed,
    StagingDeployed,
    StagingPassed,
    ProductionMerged,
    ProductionDeployed,
    ProductionPassed,
    Disposed,
    Failed,
    Abandoned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub stage: Stage,
    pub revision: String,
    #[serde(default)]
    pub works: BTreeMap<String, String>,
    #[serde(default)]
    pub replaces: Option<String>,
    #[serde(deserialize_with = "evidence_entries")]
    pub evidence: BTreeMap<String, String>,
}

/// Checkpoint evidence as a map, or as `[{"key": …, "value": …}]` entries normalized to that map (a key given
/// twice is refused). Chordzy 2026-11-29: an antigravity (gemini-4-neon) parent cannot emit `:` inside an object key,
/// so the host's `plan-complete:<work>` and `plan-proof:<work>:<key>` evidence was unsendable as a map.
fn evidence_entries<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        key: String,
        value: String,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Form {
        Map(BTreeMap<String, String>),
        Entries(Vec<Entry>),
    }
    match Form::deserialize(deserializer)? {
        Form::Map(map) => Ok(map),
        Form::Entries(entries) => {
            let mut map = BTreeMap::new();
            for entry in entries {
                if map.contains_key(&entry.key) {
                    return Err(serde::de::Error::custom(format!(
                        "evidence key `{}` is given twice",
                        entry.key
                    )));
                }
                map.insert(entry.key, entry.value);
            }
            Ok(map)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub candidate: String,
    pub works: BTreeMap<String, String>,
    pub checkpoints: Vec<Checkpoint>,
    pub superseded_by: Option<String>,
}

impl Release {
    pub fn stage(&self) -> Stage {
        self.checkpoints.last().map_or(Stage::Selected, |c| c.stage)
    }

    pub fn active(&self) -> bool {
        self.superseded_by.is_none() && !matches!(self.stage(), Stage::Disposed | Stage::Abandoned)
    }

    // A reordered merge can change the commit after selection. Only the SHA
    // may change, and only before any candidate evidence has been recorded.
    pub(crate) fn corrects_selection(&self, next: &Checkpoint) -> bool {
        self.active()
            && next.stage == Stage::Selected
            && full_sha(&next.revision)
            && full_sha(&self.candidate)
            && self.candidate != next.revision
            && !self.works.is_empty()
            && self.works == next.works
            && self.checkpoints.last().is_some_and(|old| {
                old.stage == Stage::Selected
                    && old.revision == self.candidate
                    && old.works == next.works
                    && old.replaces == next.replaces
                    && old.evidence == next.evidence
            })
    }
}

fn full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn evidence_key(stage: Stage) -> &'static str {
    match stage {
        Stage::Selected => "selection",
        Stage::CandidatePassed => "candidate-build",
        Stage::StagingDeployed => "staging-rollout",
        Stage::StagingPassed => "staging-smoke",
        Stage::ProductionMerged => "production-pr",
        Stage::ProductionDeployed => "production-rollout",
        Stage::ProductionPassed => "production-smoke",
        Stage::Disposed => "disposition-commit",
        Stage::Failed => "failure",
        Stage::Abandoned => "abandonment",
    }
}

pub fn record(run: &mut PlannerRun, id: &str, checkpoint: &Checkpoint) -> Result<(), String> {
    record_with_carried(
        run,
        id,
        checkpoint,
        &BTreeSet::new(),
        false,
        ROUND_LIMIT,
        None,
    )
}

/// Evidence naming the production-lane release a production merge carries forward.
pub const SUPERSEDES_PRODUCTION: &str = "supersedes-production";

/// The production revision a production-lane release last recorded, if it reached production.
fn production_revision(release: &Release) -> Option<&str> {
    release
        .checkpoints
        .iter()
        .any(|c| c.stage == Stage::ProductionMerged)
        .then(|| release.checkpoints.last().map(|c| c.revision.as_str()))
        .flatten()
}

/// Chordzy 2026-12-11 (production 19430 -> 19504): production build 19430 of a repair round failed
/// with its required mac shards timed out, and the next staging round was promoted over it. The
/// router then refused that round's production merge ("the preceding production release still needs
/// a passing smoke or repair"), and the failed round could no longer be recorded at its moved
/// environment ref, so staging admission waited on a checkpoint nothing could write. A production
/// merge whose revision descends from the occupying round's production revision already carries that
/// round to production; it may name it with `supersedes-production` and retire it. The repository
/// host verifies the occupying round's production failure independently.
async fn production_supersession(
    run: &PlannerRun,
    id: &str,
    checkpoint: &Checkpoint,
    checkout: &Path,
) -> Result<Option<String>, String> {
    let Some(previous) = checkpoint.evidence.get(SUPERSEDES_PRODUCTION) else {
        return Ok(None);
    };
    if checkpoint.stage != Stage::ProductionMerged {
        return Err(format!(
            "{SUPERSEDES_PRODUCTION} belongs only to a production-merged checkpoint"
        ));
    }
    let release = run
        .releases
        .get(previous)
        .filter(|_| previous != id)
        .ok_or_else(|| format!("{SUPERSEDES_PRODUCTION} names no other release"))?;
    let production = production_revision(release).filter(|revision| {
        full_sha(revision)
            && release.active()
            && matches!(
                release.stage(),
                Stage::ProductionMerged | Stage::ProductionDeployed | Stage::Failed
            )
    });
    let Some(production) = production else {
        return Err(format!(
            "{SUPERSEDES_PRODUCTION} must name the active release occupying the production lane"
        ));
    };
    if git_read(
        checkout,
        &[
            "merge-base",
            "--is-ancestor",
            production,
            &checkpoint.revision,
        ],
    )
    .await
    .is_none()
    {
        return Err(format!(
            "{SUPERSEDES_PRODUCTION} requires the production merge to carry {previous}'s production revision"
        ));
    }
    Ok(Some(previous.clone()))
}

/// Ephemeral repository-host attestation. No MCP argument deserializes this
/// type. The host must independently verify the active hold and its authority.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionAttestation {
    pub session_id: String,
    pub run_revision: u64,
    pub release_id: String,
    pub candidate: String,
    pub hold_input_id: String,
    pub human_input_id: String,
    pub repairs: BTreeMap<String, String>,
    pub allowed: BTreeMap<String, String>,
}

pub fn validate_attestation(
    run: &PlannerRun,
    sid: &str,
    id: &str,
    checkpoint: &Checkpoint,
    attestation: &SelectionAttestation,
) -> Result<(), String> {
    let a = attestation;
    if a.session_id != sid
        || a.run_revision != run.revision
        || a.release_id != id
        || a.candidate != checkpoint.revision
        || checkpoint.stage != Stage::Selected
        || checkpoint.evidence.get("repair-hold") != Some(&a.hold_input_id)
        || checkpoint.evidence.get("repair-authority") != Some(&a.human_input_id)
        || a.repairs.is_empty()
        || a.allowed != checkpoint.works
    {
        return Err("repair hold attestation does not bind this exact selection".into());
    }
    for input in [&a.hold_input_id, &a.human_input_id] {
        if !run.inputs.contains_key(input) || crate::planner_input::withdrawal(run, input).is_some()
        {
            return Err("repair hold attestation names an absent or withdrawn input".into());
        }
    }
    if run.inputs[&a.human_input_id].origin != "human" {
        return Err("repair hold authority must bind a durable human invocation".into());
    }
    // The host verifies semantics/active status; the router independently binds
    // every dependency to its reviewed source rather than accepting extra works.
    let mut closure = a.repairs.clone();
    let mut pending = a.repairs.keys().cloned().collect::<Vec<_>>();
    while let Some(work_id) = pending.pop() {
        let work = run
            .works
            .get(&work_id)
            .ok_or("unknown attested repair work")?;
        if !finished_revision(work, &closure[&work_id]) {
            return Err("attested repair/dependency is not qualified and finished".into());
        }
        for (dependency, revision) in &work.spec.ready_dependencies {
            if let Some(existing) = closure.get(dependency) {
                if existing != revision {
                    return Err("conflicting reviewed dependency revisions".into());
                }
            } else {
                closure.insert(dependency.clone(), revision.clone());
                pending.push(dependency.clone());
            }
        }
    }
    if closure != a.allowed {
        return Err(
            "repair hold selection must equal repairs and reviewed dependency closure".into(),
        );
    }
    Ok(())
}

/// Repository-observed ancestry exempts already carried heads from batching.
/// This does not integrate work, discharge proofs, or qualify selected heads.
pub async fn record_in_checkout(
    run: &mut PlannerRun,
    id: &str,
    checkpoint: &Checkpoint,
    checkout: &Path,
) -> Result<(), String> {
    record_in_checkout_attested(run, id, checkpoint, checkout, None).await
}

pub async fn record_in_checkout_attested(
    run: &mut PlannerRun,
    id: &str,
    checkpoint: &Checkpoint,
    checkout: &Path,
    authority: Option<(&str, &SelectionAttestation)>,
) -> Result<(), String> {
    record_in_checkout_with_policy(run, id, checkpoint, checkout, authority, ROUND_LIMIT).await
}

/// Batch fill is repository policy, supplied only by the trusted selection host.
/// It does not qualify selected revisions or bypass holds and ordered checkpoints.
pub async fn record_in_checkout_with_policy(
    run: &mut PlannerRun,
    id: &str,
    checkpoint: &Checkpoint,
    checkout: &Path,
    authority: Option<(&str, &SelectionAttestation)>,
    batch_target: usize,
) -> Result<(), String> {
    if batch_target == 0 {
        return Err("release batch target must be positive".into());
    }
    let correction = run
        .releases
        .get(id)
        .is_some_and(|r| r.corrects_selection(checkpoint));
    if let Some((sid, attestation)) = authority {
        validate_attestation(run, sid, id, checkpoint, attestation)?;
    } else if checkpoint.evidence.contains_key("repair-hold")
        && (!run.releases.contains_key(id) || correction)
    {
        return Err("repair hold requires a trusted repository-host attestation".into());
    }
    let superseding = production_supersession(run, id, checkpoint, checkout).await?;
    if correction {
        let release = &run.releases[id];
        let tip = staging_tip(checkout)
            .await
            .ok_or("cannot verify remote staging")?;
        if tip != checkpoint.revision {
            return Err("selection correction requires the current remote staging tip".into());
        }
        let tree = commit_tree(checkout, &release.candidate)
            .await
            .ok_or("cannot read selected commit")?;
        if commit_tree(checkout, &tip).await.as_ref() != Some(&tree) {
            return Err("selection correction requires the identical Git tree".into());
        }
        // Identical files alone do not prove that the reviewed commits landed.
        for (id, revision) in &release.works {
            let work = run.works.get(id).ok_or("missing selected work")?;
            if !finished_revision(work, revision) {
                return Err(format!(
                    "selected work {id} is no longer finished at {revision}"
                ));
            }
            for source in std::iter::once(revision).chain(work.spec.ready_dependencies.values()) {
                if !full_sha(source)
                    || git_read(checkout, &["merge-base", "--is-ancestor", source, &tip])
                        .await
                        .is_none()
                {
                    return Err(format!("staging does not carry selected source {source}"));
                }
            }
        }
        let release = run.releases.get_mut(id).unwrap();
        release.candidate = tip;
        release.checkpoints.push(checkpoint.clone());
        return Ok(());
    }
    let mut carried = BTreeSet::new();
    if checkpoint.stage == Stage::Selected
        && !run.releases.contains_key(id)
        && checkpoint.works.len() < batch_target
        && authority.is_none()
    {
        // Pin one actual remote tip and require its commit locally. A stale
        // tracking ref, missing object, failed read or unknown ancestry grants
        // no exemption. Never fetch or mutate repository refs here.
        if let Some(tip) = staging_tip(checkout).await {
            let revisions = run
                .works
                .values()
                .filter_map(|work| work.finish.as_ref().map(|finish| (work, &finish.revision)))
                .filter(|(work, revision)| finished_revision(work, revision))
                .map(|(_, revision)| revision.clone())
                .collect::<BTreeSet<_>>();
            for revision in revisions {
                if full_sha(&revision)
                    && git_read(checkout, &["merge-base", "--is-ancestor", &revision, &tip])
                        .await
                        .is_some()
                {
                    carried.insert(revision);
                }
            }
        }
    }
    record_with_carried(
        run,
        id,
        checkpoint,
        &carried,
        authority.is_some(),
        batch_target,
        superseding.as_deref(),
    )
}

pub fn batch_target_from_host(reply: &Value) -> Result<usize, String> {
    match reply.get("release_batch_target") {
        None => Ok(ROUND_LIMIT),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| "invalid host release_batch_target: expected a positive integer".into()),
    }
}

async fn staging_tip(checkout: &Path) -> Option<String> {
    let remote = git_read(
        checkout,
        &["ls-remote", "--exit-code", "origin", "refs/heads/staging"],
    )
    .await?;
    let (sha, name) = remote.trim().split_once('\t')?;
    (full_sha(sha) && name == "refs/heads/staging").then(|| sha.to_owned())
}

async fn commit_tree(checkout: &Path, revision: &str) -> Option<String> {
    let output = git_read(checkout, &["show", "-s", "--format=%T", revision, "--"]).await?;
    let tree = output.trim();
    full_sha(tree).then(|| tree.to_owned())
}

async fn git_read(checkout: &Path, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(crate::planner_workflow::NO_FSMONITOR)
        .arg("-C")
        .arg(checkout)
        .args(args)
        .kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn record_with_carried(
    run: &mut PlannerRun,
    id: &str,
    checkpoint: &Checkpoint,
    carried: &BTreeSet<String>,
    held: bool,
    batch_target: usize,
    superseding: Option<&str>,
) -> Result<(), String> {
    if id.trim().is_empty() || !full_sha(&checkpoint.revision) {
        return Err("release checkpoint requires a release id and full revision SHA".into());
    }
    if checkpoint
        .evidence
        .values()
        .any(|value| !crate::planner_workflow::valid_evidence(value))
        || !checkpoint
            .evidence
            .get(evidence_key(checkpoint.stage))
            .is_some_and(|value| crate::planner_workflow::valid_evidence(value))
    {
        return Err(format!(
            "release checkpoint requires {} evidence",
            evidence_key(checkpoint.stage)
        ));
    }
    if checkpoint.evidence.contains_key(SUPERSEDES_PRODUCTION) && superseding.is_none() {
        return Err(format!(
            "{SUPERSEDES_PRODUCTION} requires the checkout's verified production ancestry"
        ));
    }
    if let Some(release) = run.releases.get(id) {
        if release.checkpoints.last() == Some(checkpoint) {
            return Ok(());
        }
        // A failed staging candidate may be retired after a concurrent
        // production failure. Otherwise each failed round blocks replacing
        // the other, and neither release can make progress. Preserve the
        // failure checkpoint and require an explicit abandonment receipt.
        let failed_staging_abandonment = release.stage() == Stage::Failed
            && checkpoint.stage == Stage::Abandoned
            && !release.checkpoints.iter().any(|prior| {
                matches!(
                    prior.stage,
                    Stage::ProductionMerged | Stage::ProductionDeployed | Stage::ProductionPassed
                )
            });
        if release.superseded_by.is_some()
            || release.stage() == Stage::Disposed
            || (release.stage() == Stage::Failed && !failed_staging_abandonment)
            || release.stage() == Stage::Abandoned
        {
            return Err(
                "release is closed or failed; select a new bounded repair candidate".into(),
            );
        }
        if !checkpoint.works.is_empty() || checkpoint.replaces.is_some() {
            return Err(
                "release selection is frozen; works and replaces belong only to selection".into(),
            );
        }
        let next = match release.stage() {
            Stage::Selected => Stage::CandidatePassed,
            Stage::CandidatePassed => Stage::StagingDeployed,
            Stage::StagingDeployed => Stage::StagingPassed,
            Stage::StagingPassed => Stage::ProductionMerged,
            Stage::ProductionMerged => Stage::ProductionDeployed,
            Stage::ProductionDeployed => Stage::ProductionPassed,
            Stage::ProductionPassed => Stage::Disposed,
            Stage::Failed if failed_staging_abandonment => Stage::Abandoned,
            _ => unreachable!(),
        };
        let abandoning =
            checkpoint.stage == Stage::Abandoned && release.stage() < Stage::ProductionMerged;
        if checkpoint.stage != next && checkpoint.stage != Stage::Failed && !abandoning {
            return Err(format!("release must record {next:?} before advancing"));
        }
        if checkpoint.stage != Stage::ProductionMerged
            && checkpoint.revision != release.checkpoints.last().unwrap().revision
        {
            return Err(
                "release checkpoint revision does not match the candidate or production merge"
                    .into(),
            );
        }
        if checkpoint.stage == Stage::ProductionMerged
            && run.releases.iter().any(|(other_id, other)| {
                other_id != id
                    && Some(other_id.as_str()) != superseding
                    && other.active()
                    && matches!(
                        other.stage(),
                        Stage::ProductionMerged | Stage::ProductionDeployed | Stage::Failed
                    )
            })
        {
            return Err(
                "the preceding production release still needs a passing smoke or repair".into(),
            );
        }
        if checkpoint.stage == Stage::Disposed
            && release.works.iter().any(|(work_id, revision)| {
                !run.works.get(work_id).is_some_and(|work| {
                    (work.status == WorkStatus::Integrated
                        && work
                            .integration
                            .as_ref()
                            .is_some_and(|receipt| &receipt.revision == revision))
                        // The work continued past this shipped round; its
                        // reconciled source carries the released revision.
                        || work.reconciliation.released.get(id) == Some(revision)
                })
            })
        {
            return Err(
                "release disposition requires every selected work's verified integration receipt"
                    .into(),
            );
        }
        // A repair hold lifts on its candidate's staging pass. Retire it here, in the same
        // ledger revision, so the run never depends on anyone remembering to clear it.
        let bound_hold = (checkpoint.stage == Stage::StagingPassed)
            .then(|| {
                release
                    .checkpoints
                    .first()
                    .and_then(|selected| selected.evidence.get("repair-hold").cloned())
            })
            .flatten();
        run.releases
            .get_mut(id)
            .unwrap()
            .checkpoints
            .push(checkpoint.clone());
        if let Some(previous) = superseding {
            run.releases.get_mut(previous).unwrap().superseded_by = Some(id.into());
        }
        if let Some(hold) = bound_hold {
            crate::planner_input::retire_lifted_hold(
                run,
                &hold,
                &format!(
                    "lifted: release {id} recorded STAGING FULL PASS at {}",
                    checkpoint.revision
                ),
            );
        }
        return Ok(());
    }
    if checkpoint.stage != Stage::Selected || checkpoint.works.is_empty() {
        return Err("a release starts with a nonempty, frozen selection".into());
    }
    // A staging-passed release has left the staging lane; its production merge
    // waits only on a failed production release. Repairing that failure must
    // pass it, or neither release can advance.
    let production_repair = checkpoint
        .replaces
        .as_ref()
        .and_then(|previous| run.releases.get(previous))
        .is_some_and(|replaced| {
            replaced.stage() == Stage::Failed
                && replaced
                    .checkpoints
                    .iter()
                    .any(|prior| prior.stage == Stage::ProductionMerged)
        });
    if run.releases.iter().any(|(other_id, release)| {
        release.active()
            && (release.stage() < Stage::ProductionMerged || release.stage() == Stage::Failed)
            && !(production_repair && release.stage() == Stage::StagingPassed)
            && checkpoint.replaces.as_ref() != Some(other_id)
    }) {
        return Err("the staging lane already holds a candidate or unreconciled failure".into());
    }
    if let Some(previous) = &checkpoint.replaces {
        let release = run
            .releases
            .get(previous)
            .ok_or("replaced release does not exist")?;
        if release.stage() != Stage::Failed || release.superseded_by.is_some() {
            return Err("only an unreplaced failed release can be replaced".into());
        }
    }
    for (work_id, revision) in &checkpoint.works {
        if run.releases.iter().any(|(other_id, other)| {
            other.active()
                && checkpoint.replaces.as_ref() != Some(other_id)
                && other.works.get(work_id) == Some(revision)
        }) {
            return Err(format!(
                "work {work_id} is already selected in an active release"
            ));
        }
        let work = run
            .works
            .get(work_id)
            .ok_or("release selected an unknown work")?;
        for (dependency, source) in &work.spec.ready_dependencies {
            let integrated = run.works.get(dependency).is_some_and(|upstream| {
                upstream.status == WorkStatus::Integrated
                    && upstream
                        .integration
                        .as_ref()
                        .is_some_and(|receipt| &receipt.revision == source)
            });
            let preceding = run.releases.values().any(|other| {
                other.superseded_by.is_none()
                    && matches!(
                        other.stage(),
                        Stage::ProductionMerged
                            | Stage::ProductionDeployed
                            | Stage::ProductionPassed
                            | Stage::Disposed
                    )
                    && other.works.get(dependency) == Some(source)
            });
            if checkpoint.works.get(dependency) != Some(source) && !integrated && !preceding {
                return Err(format!(
                    "release must carry reviewed source dependency {dependency}@{source}"
                ));
            }
        }
        if !finished_revision(work, revision) {
            return Err(format!(
                "release work {work_id} must have an ended, accepted and finished exact revision"
            ));
        }
    }
    let waiting = waiting_heads(run, checkpoint, carried);
    if !held && checkpoint.works.len() < batch_target && !waiting.is_empty() {
        let oldest = waiting
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "release selection under-batches: {} accepted finished heads would wait another round \
             (oldest: {oldest}). A ready head waits at most one round, and only the first corrective \
             round after a failure may isolate its repair. Carry them oldest first, up to \
             {batch_target} works, or record `deferred:<work>` selection evidence naming the merge \
             conflict that sends one back to its worker",
            waiting.len()
        ));
    }
    if let Some(previous) = &checkpoint.replaces {
        run.releases.get_mut(previous).unwrap().superseded_by = Some(id.into());
    }
    run.releases.insert(
        id.into(),
        Release {
            candidate: checkpoint.revision.clone(),
            works: checkpoint.works.clone(),
            checkpoints: vec![checkpoint.clone()],
            superseded_by: None,
        },
    );
    Ok(())
}

/// Default batch fill for hosts that supply no repository-specific target.
const ROUND_LIMIT: usize = 12;

/// Releasable heads a new selection leaves out, oldest first. Only the first
/// corrective round after a failure (it replaces a release that was not
/// itself a replacement) may isolate its repair; otherwise consecutive
/// failures would keep every finished head out of staging indefinitely.
fn waiting_heads(
    run: &PlannerRun,
    checkpoint: &Checkpoint,
    carried: &BTreeSet<String>,
) -> Vec<String> {
    let replaced = checkpoint
        .replaces
        .as_ref()
        .and_then(|id| run.releases.get_key_value(id));
    if replaced.is_some_and(|(_, release)| {
        release
            .checkpoints
            .first()
            .is_none_or(|first| first.replaces.is_none())
    }) {
        return Vec::new();
    }
    let ready = |id: &str, revision: &str| {
        run.works.get(id).is_some_and(|work| {
            work.status == WorkStatus::Integrated
                && work
                    .integration
                    .as_ref()
                    .is_some_and(|receipt| receipt.revision == revision)
        }) || checkpoint
            .works
            .get(id)
            .is_some_and(|selected| selected == revision)
    };
    let mut waiting = run
        .works
        .iter()
        .filter(|(id, work)| {
            let Some(revision) = work.finish.as_ref().map(|finish| &finish.revision) else {
                return false;
            };
            finished_revision(work, revision)
                && !carried.contains(revision)
                && !checkpoint.works.contains_key(*id)
                && !checkpoint.evidence.contains_key(&format!("deferred:{id}"))
                && !run.releases.iter().any(|(other_id, other)| {
                    (other.active() || replaced.is_some_and(|(r, _)| r == other_id))
                        && other.works.contains_key(*id)
                })
                && work
                    .spec
                    .ready_dependencies
                    .iter()
                    .all(|(dependency, source)| ready(dependency, source))
        })
        .map(|(id, work)| (work.ready_at_ms.unwrap_or(0), id.clone()))
        .collect::<Vec<_>>();
    waiting.sort();
    waiting.into_iter().map(|(_, id)| id).collect()
}

pub fn integration_allowed(
    run: &PlannerRun,
    work_id: &str,
    receipt: &Receipt,
) -> Result<(), String> {
    let selected = run
        .releases
        .values()
        .any(|r| r.works.get(work_id) == Some(&receipt.revision));
    let Some(id) = receipt.evidence.get("release-round") else {
        return if selected {
            Err("selected work needs its recorded release-round".into())
        } else {
            Ok(())
        };
    };
    let Some(release) = run.releases.get(id) else {
        return if selected {
            Err("selected work cannot bypass its recorded release".into())
        } else {
            Ok(())
        };
    };
    if release.superseded_by.is_some()
        || !matches!(release.stage(), Stage::ProductionPassed | Stage::Disposed)
        || release.works.get(work_id) != Some(&receipt.revision)
    {
        return Err("integration requires the selected revision and a passing production release checkpoint".into());
    }
    Ok(())
}

pub fn status(run: &PlannerRun, work_id: Option<&str>) -> Value {
    json!(run.releases.iter().filter(|(_, release)| work_id.map_or_else(|| release.active(), |id| release.works.contains_key(id))).map(|(id, release)| json!({
        "release_id":id,"stage":release.stage(),"candidate":release.candidate,
        "works":release.works,"latest":release.checkpoints.last(),"superseded_by":release.superseded_by
    })).collect::<Vec<_>>())
}

#[cfg(test)]
mod evidence_form_tests {
    use super::{Checkpoint, Stage};

    #[test]
    fn evidence_entries_bind_like_a_map_and_refuse_a_repeated_key() {
        // Chordzy 2026-11-29: an antigravity parent cannot emit `:` in an object key.
        let sha = "a".repeat(40);
        let as_map: Checkpoint = serde_json::from_value(serde_json::json!({
            "stage": "selected", "revision": sha,
            "evidence": {"plan-complete:work": "guide@1", "selection": "rows"}
        }))
        .unwrap();
        let as_entries: Checkpoint = serde_json::from_value(serde_json::json!({
            "stage": "selected", "revision": sha,
            "evidence": [{"key": "plan-complete:work", "value": "guide@1"}, {"key": "selection", "value": "rows"}]
        }))
        .unwrap();
        assert_eq!(as_map, as_entries);
        assert_eq!(as_entries.stage, Stage::Selected);
        assert_eq!(as_entries.evidence["plan-complete:work"], "guide@1");
        let repeated = serde_json::from_value::<Checkpoint>(serde_json::json!({
            "stage": "selected", "revision": sha,
            "evidence": [{"key": "selection", "value": "a"}, {"key": "selection", "value": "b"}]
        }));
        assert!(
            repeated.is_err(),
            "a repeated evidence key must not silently overwrite"
        );
        let malformed = serde_json::from_value::<Checkpoint>(serde_json::json!({
            "stage": "selected", "revision": sha, "evidence": [{"key": "selection"}]
        }));
        assert!(malformed.is_err(), "an entry without a value is refused");
    }
}
