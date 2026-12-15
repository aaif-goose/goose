//! Person evidence the broker attaches to the Kory gateway's decision writes:
//! `put_decision`, `supersede_decision`, `resolve_conflict`, `link_work` and
//! `link_anchor`.
//!
//! Kory Source labels a decision human when a span it quotes appears in a
//! person event of the record's session or of its lineage: the sessions that
//! spawned it and the earlier legs it was continued from. The
//! transcripts live only on this box (`$KORY_CODE_ROOT/sessions`), so the
//! broker reads them and sends the person events as reserved JSON-RPC
//! metadata under the configured key, `params._meta[<meta_key>]`:
//! `{"session": <owning Kory Code session>, "events": [{"session","event","text"}]}`.
//!
//! The gateway URLs and the key come from the router config's
//! `decision_evidence` block, so the binary names no organization. Without it
//! nothing is attached or stripped, and Kory Source records an agent decision.
//!
//! The model never supplies it: every request through the broker loses any
//! metadata in the key's namespace, whatever the server or tool. The broker
//! adds it only to a `tools/call` of one of those tools sent to exactly a configured
//! gateway URL, for the Kory Code session that owns the calling router session.
//! The gateway adds the box owner's subject itself.
//!
//! The walk goes from the owning session back through every `spawnedBy` and
//! `continueFrom` link of the relay-written sidecars, never forward to a later
//! leg or sideways to a sibling. A missing or unreadable file, ambiguous
//! owner, or cycle omits the chain, and Kory Source
//! records an agent decision. Evidence is never truncated or capped: dropping a
//! person event would mislabel that person's decision as an agent's. Each
//! transcript is streamed once. Transcript text is never logged.
//!
//! A person event is exactly one of:
//! - a `user` event with `origin: "human"` and an `inputId`, except the first
//!   `user` event of a spawned session (the spawning agent's brief);
//! - an `elicitation_answered` event with `action: "accept"`,
//!   `origin: "human"`, an `id`, and non-empty answer text.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::DecisionEvidenceConfig;

/// The gateway tools whose call is authorized by the person's own words.
const TOOLS: [&str; 5] = [
    "put_decision",
    "supersede_decision",
    "resolve_conflict",
    "link_work",
    "link_anchor",
];
const PERSON_TYPES: [&[u8]; 2] = [
    b"{\"type\":\"user\",",
    b"{\"type\":\"elicitation_answered\",",
];

pub fn sessions_dir() -> PathBuf {
    std::env::var_os("KORY_CODE_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/dev/kory-code"))
        .join("sessions")
}

/// Whether `url` is exactly a configured gateway, both as `reqwest::Url`
/// serializes them. Transcript text goes nowhere else, including other hosts
/// under a gateway's domain.
pub fn is_gateway(config: &DecisionEvidenceConfig, url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    config
        .gateways
        .iter()
        .any(|gateway| reqwest::Url::parse(gateway).is_ok_and(|gateway| gateway == url))
}

/// The namespace session-sent metadata may never use: the key up to and
/// including its last `/` (config validation guarantees one).
fn reserved_prefix(config: &DecisionEvidenceConfig) -> &str {
    let end = config.meta_key.rfind('/').map_or(0, |i| i + 1);
    &config.meta_key[..end]
}

/// Remove every reserved-namespace key from `params._meta` (each message of a
/// batch).
pub fn strip_reserved(config: &DecisionEvidenceConfig, message: &mut Value) -> bool {
    match message {
        Value::Array(batch) => batch
            .iter_mut()
            .fold(false, |s, m| strip_reserved(config, m) | s),
        Value::Object(object) => {
            let Some(Value::Object(params)) = object.get_mut("params") else {
                return false;
            };
            let Some(Value::Object(meta)) = params.get_mut("_meta") else {
                return false;
            };
            let prefix = reserved_prefix(config);
            let before = meta.len();
            meta.retain(|key, _| !key.starts_with(prefix));
            meta.len() != before
        }
        _ => false,
    }
}

pub fn is_evidence_call(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("tools/call")
        && message
            .pointer("/params/name")
            .and_then(Value::as_str)
            .is_some_and(|name| TOOLS.contains(&name))
}

/// Whether the message, or any message of a batch, calls an evidence tool.
pub fn mentions_evidence_call(message: &Value) -> bool {
    match message {
        Value::Array(batch) => batch.iter().any(is_evidence_call),
        other => is_evidence_call(other),
    }
}

pub fn attach(config: &DecisionEvidenceConfig, message: &mut Value, evidence: Value) {
    let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) else {
        return;
    };
    let meta = params
        .entry("_meta")
        .or_insert_with(|| Value::Object(Map::new()));
    if !meta.is_object() {
        *meta = Value::Object(Map::new());
    }
    if let Some(meta) = meta.as_object_mut() {
        meta.insert(config.meta_key.clone(), evidence);
    }
}

/// The evidence for router session `router_sid`, or why there is none.
pub fn collect(dir: &Path, router_sid: &str) -> Result<Value, &'static str> {
    let owner = owning_session(dir, router_sid)?;
    let mut events = Vec::new();
    // Depth-first over the lineage. A session reached twice through different
    // links (a continued child whose legs share a spawner) is read once; only
    // a link back into the current path is a cycle.
    let mut path = vec![visit(dir, &owner, &mut events)?];
    let mut on_path = HashSet::from([owner.clone()]);
    let mut done = HashSet::new();
    while let Some(top) = path.last_mut() {
        let Some(link) = top.links.pop() else {
            let finished = path.pop().map(|leg| leg.id).unwrap_or_default();
            on_path.remove(&finished);
            done.insert(finished);
            continue;
        };
        if on_path.contains(&link) {
            return Err("session chain has a cycle");
        }
        if done.contains(&link) {
            continue;
        }
        path.push(visit(dir, &link, &mut events)?);
        on_path.insert(link);
    }
    Ok(json!({"session": owner, "events": events}))
}

struct Visited {
    id: String,
    /// Sessions still to walk from this one, last first.
    links: Vec<String>,
}

/// Emit session `id`'s person events and return the sessions it links back to:
/// the earlier leg it continues and the session that spawned it, both written
/// by the relay into its sidecar.
fn visit(dir: &Path, id: &str, out: &mut Vec<Value>) -> Result<Visited, &'static str> {
    let meta = read_meta(dir, id)?;
    let spawned_by = link(&meta, "spawnedBy", "unreadable spawnedBy")?;
    let continue_from = link(&meta, "continueFrom", "unreadable continueFrom")?;
    person_events(dir, id, spawned_by.is_some(), out)?;
    Ok(Visited {
        id: id.to_string(),
        links: spawned_by.into_iter().chain(continue_from).collect(),
    })
}

fn link(meta: &Value, key: &str, unreadable: &'static str) -> Result<Option<String>, &'static str> {
    match meta.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if is_session_id(id) => Ok(Some(id.clone())),
        Some(_) => Err(unreadable),
    }
}

fn owning_session(dir: &Path, router_sid: &str) -> Result<String, &'static str> {
    if router_sid.is_empty() {
        return Err("no router session");
    }
    let needle = serde_json::to_string(router_sid).map_err(|_| "no router session")?;
    let mut owner: Option<String> = None;
    for entry in fs::read_dir(dir)
        .map_err(|_| "no sessions directory")?
        .flatten()
    {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".meta.json")) else {
            continue;
        };
        if !is_session_id(id) {
            continue;
        }
        let Ok(raw) = read_regular(&entry.path()) else {
            continue;
        };
        if !contains(&raw, needle.as_bytes()) {
            continue;
        }
        let Ok(meta) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        let listed = meta
            .get("routerIds")
            .and_then(Value::as_array)
            .is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(router_sid)));
        if !listed || meta.get("id").and_then(Value::as_str) != Some(id) {
            continue;
        }
        if owner.replace(id.to_string()).is_some() {
            return Err("router session claimed by two sessions");
        }
    }
    owner.ok_or("no owning session")
}

fn read_meta(dir: &Path, id: &str) -> Result<Value, &'static str> {
    let raw = read_regular(&dir.join(format!("{id}.meta.json")))
        .map_err(|_| "session sidecar unreadable")?;
    let meta: Value = serde_json::from_slice(&raw).map_err(|_| "session sidecar unreadable")?;
    if meta.get("id").and_then(Value::as_str) != Some(id) {
        return Err("session sidecar names another session");
    }
    Ok(meta)
}

fn person_events(
    dir: &Path,
    id: &str,
    spawned: bool,
    out: &mut Vec<Value>,
) -> Result<(), &'static str> {
    let file =
        open_regular(&dir.join(format!("{id}.jsonl"))).map_err(|_| "transcript unreadable")?;
    let mut reader = BufReader::new(file);
    let (mut line, mut first_user) = (Vec::new(), true);
    // A later answer with the same id replaces or withdraws the earlier one in
    // place, so answers are emitted after the whole transcript is read.
    let mut answers: Vec<Option<(String, String)>> = Vec::new();
    let mut answer_slot: HashMap<String, usize> = HashMap::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|_| "transcript unreadable")?
            == 0
        {
            break;
        }
        // The relay writes `type` first. Skipping every other line keeps a
        // transcript of hundreds of megabytes of tool output cheap to read.
        if !PERSON_TYPES.iter().any(|prefix| line.starts_with(prefix)) {
            continue;
        }
        // A torn line can only hide an event (reads as agent), never add one.
        let Ok(event) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if event.get("type").and_then(Value::as_str) == Some("elicitation_answered") {
            let Some(event_id) = non_empty(event.get("id")) else {
                continue;
            };
            let answer = person_event(&event, spawned, &mut first_user);
            match (answer_slot.get(&event_id).copied(), answer) {
                (Some(slot), Some(answer)) => answers[slot] = Some(answer),
                (Some(slot), None) => {
                    answers[slot] = None;
                    answer_slot.remove(&event_id);
                }
                (None, Some(answer)) => {
                    answer_slot.insert(event_id, answers.len());
                    answers.push(Some(answer));
                }
                (None, None) => {}
            }
        } else if let Some((event_id, text)) = person_event(&event, spawned, &mut first_user) {
            out.push(json!({"session": id, "event": event_id, "text": text}));
        }
    }
    out.extend(
        answers
            .into_iter()
            .flatten()
            .map(|(event_id, text)| json!({"session": id, "event": event_id, "text": text})),
    );
    Ok(())
}

fn person_event(event: &Value, spawned: bool, first_user: &mut bool) -> Option<(String, String)> {
    let origin = event.get("origin").and_then(Value::as_str);
    match event.get("type").and_then(Value::as_str)? {
        "user" => {
            let brief = std::mem::replace(first_user, false) && spawned;
            if brief || origin != Some("human") {
                return None;
            }
            Some((
                non_empty(event.get("inputId"))?,
                non_empty(event.get("content"))?,
            ))
        }
        "elicitation_answered" => {
            if origin != Some("human")
                || event.get("action").and_then(Value::as_str) != Some("accept")
                || event
                    .get("superseded")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false))
            {
                return None;
            }
            let id = non_empty(event.get("id"))?;
            let text = answer_text(event.get("answers")?);
            (!text.trim().is_empty()).then_some((id, text))
        }
        _ => None,
    }
}

fn answer_text(answers: &Value) -> String {
    let values: Box<dyn Iterator<Item = &Value>> = match answers {
        Value::Object(map) => Box::new(map.values()),
        Value::Array(values) => Box::new(values.iter()),
        _ => return String::new(),
    };
    values
        .filter_map(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
}

fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
        })
}

fn open_regular(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn read_regular(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    open_regular(path)?.read_to_end(&mut raw)?;
    Ok(raw)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Synthetic coordinator and child sessions.
    pub(crate) const PARENT: &str = "00000000-0000-4000-8000-000000000001";
    pub(crate) const CHILD: &str = "00000000-0000-4000-8000-000000000002";
    pub(crate) const ROUTER: &str = "rtr-abc-0001";
    pub(crate) const PICK: &str = "Use the reviewed option";
    pub(crate) const GATEWAY: &str = "https://gateway.example/mcp";
    pub(crate) const META_KEY: &str = "example/decisionEvidence";

    pub(crate) fn config(gateways: &[&str]) -> DecisionEvidenceConfig {
        DecisionEvidenceConfig {
            gateways: gateways.iter().map(|g| g.to_string()).collect(),
            meta_key: META_KEY.into(),
        }
    }

    pub(crate) fn write_session(
        dir: &Path,
        id: &str,
        spawned_by: Option<&str>,
        router_ids: &[&str],
        events: &[Value],
    ) {
        fs::write(
            dir.join(format!("{id}.meta.json")),
            json!({"id": id, "spawnedBy": spawned_by, "routerIds": router_ids}).to_string(),
        )
        .unwrap();
        // `type` first, as the relay writes it.
        let lines: String = events
            .iter()
            .map(|e| {
                let mut rest = e.as_object().unwrap().clone();
                let kind = rest.remove("type").unwrap();
                let rest = Value::Object(rest).to_string();
                format!("{{\"type\":{kind},{}\n", &rest[1..])
            })
            .collect();
        fs::write(dir.join(format!("{id}.jsonl")), lines).unwrap();
    }

    /// Mark `id` as a later leg continued from `from`, as the relay records it.
    pub(crate) fn continue_from(dir: &Path, id: &str, from: &str) {
        let path = dir.join(format!("{id}.meta.json"));
        let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        meta["continueFrom"] = json!(from);
        meta["leg"] = json!(2);
        fs::write(path, meta.to_string()).unwrap();
    }

    /// An example session chain: the child's brief and its own agent noise,
    /// the parent's human pick plus every look-alike that must not count.
    pub(crate) fn fixture(dir: &Path) {
        write_session(
            dir,
            PARENT,
            None,
            &["rtr-parent"],
            &[
                json!({"type":"user","origin":"human","inputId":"in-root","content":"Build the attribution plan."}),
                json!({"type":"text","content":PICK}),
                json!({"type":"tool_result","content":PICK}),
                json!({"type":"tool_update","content":PICK}),
                json!({"type":"user","origin":"relay","inputId":"in-relay","content":PICK}),
                json!({"type":"elicitation_answered","id":"el-relay","action":"accept","origin":"relay","answers":{"q":PICK}}),
                json!({"type":"elicitation_answered","id":"el-decline","action":"decline","origin":"human","answers":null}),
                json!({"type":"elicitation_answered","id":"el-blank","action":"accept","origin":"human","answers":{"q":"  "}}),
                json!({"type":"user","origin":"human","content":"no input id"}),
                json!({"type":"elicitation_answered","id":"el-pick","action":"accept","origin":"human","answers":{"q":PICK,"multi":["a",""]}}),
            ],
        );
        write_session(
            dir,
            CHILD,
            Some(PARENT),
            &[ROUTER],
            &[
                json!({"type":"user","origin":"human","inputId":"in-brief","content":"Spawn brief quoting a choice"}),
                json!({"type":"text","content":"Recorded the decision."}),
                json!({"type":"user","origin":"human","inputId":"in-child","content":"Keep it."}),
            ],
        );
    }

    fn events(evidence: &Value) -> Vec<(String, String, String)> {
        evidence["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let field = |k: &str| e[k].as_str().unwrap().to_string();
                (field("session"), field("event"), field("text"))
            })
            .collect()
    }

    #[test]
    fn the_chain_yields_only_person_events_from_owner_to_root() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let evidence = collect(dir.path(), ROUTER).unwrap();
        assert_eq!(evidence["session"], CHILD);
        assert_eq!(
            events(&evidence),
            vec![
                (CHILD.into(), "in-child".into(), "Keep it.".into()),
                (
                    PARENT.into(),
                    "in-root".into(),
                    "Build the attribution plan.".into()
                ),
                (PARENT.into(), "el-pick".into(), PICK.to_owned()),
            ]
        );
    }

    const LEG_ONE: &str = "00000000-0000-4000-8000-000000000011";
    const LEG_TWO: &str = "00000000-0000-4000-8000-000000000012";
    const UNRELATED: &str = "00000000-0000-4000-8000-000000000099";

    #[test]
    fn a_continued_session_carries_its_earlier_legs_owner_messages() {
        let dir = tempfile::tempdir().unwrap();
        write_session(
            dir.path(),
            LEG_ONE,
            None,
            &["rtr-leg-one"],
            &[
                json!({"type":"user","origin":"human","inputId":"in-leg-one","content":"Start the rollout."}),
                json!({"type":"elicitation_answered","id":"el-leg-one","action":"accept","origin":"human","answers":{"q":PICK}}),
            ],
        );
        write_session(
            dir.path(),
            LEG_TWO,
            None,
            &[ROUTER],
            &[json!({"type":"user","origin":"human","inputId":"in-leg-two","content":"Carry on."})],
        );
        continue_from(dir.path(), LEG_TWO, LEG_ONE);
        let evidence = collect(dir.path(), ROUTER).unwrap();
        assert_eq!(evidence["session"], LEG_TWO);
        assert_eq!(
            events(&evidence),
            vec![
                (LEG_TWO.into(), "in-leg-two".into(), "Carry on.".into()),
                (
                    LEG_ONE.into(),
                    "in-leg-one".into(),
                    "Start the rollout.".into()
                ),
                (LEG_ONE.into(), "el-leg-one".into(), PICK.to_owned()),
            ]
        );
    }

    #[test]
    fn unrelated_later_and_sibling_sessions_are_never_included() {
        let dir = tempfile::tempdir().unwrap();
        let human = |id: &str| json!({"type":"user","origin":"human","inputId":id,"content":PICK});
        write_session(dir.path(), LEG_ONE, None, &[ROUTER], &[human("in-leg-one")]);
        write_session(
            dir.path(),
            LEG_TWO,
            None,
            &["rtr-leg-two"],
            &[human("in-leg-two")],
        );
        continue_from(dir.path(), LEG_TWO, LEG_ONE);
        write_session(
            dir.path(),
            UNRELATED,
            None,
            &["rtr-other"],
            &[human("in-other")],
        );
        write_session(
            dir.path(),
            CHILD,
            Some(LEG_ONE),
            &["rtr-child"],
            &[human("in-brief"), human("in-child")],
        );
        assert_eq!(
            events(&collect(dir.path(), ROUTER).unwrap()),
            vec![(LEG_ONE.into(), "in-leg-one".into(), PICK.into())]
        );
    }

    #[test]
    fn a_continued_child_keeps_its_spawner_and_reads_it_once() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        write_session(
            dir.path(),
            LEG_TWO,
            Some(PARENT),
            &["rtr-child-two"],
            &[
                json!({"type":"user","origin":"human","inputId":"in-leg-two","content":"Resume the child."}),
            ],
        );
        continue_from(dir.path(), LEG_TWO, CHILD);
        let evidence = collect(dir.path(), "rtr-child-two").unwrap();
        assert_eq!(
            events(&evidence),
            vec![
                (CHILD.into(), "in-child".into(), "Keep it.".into()),
                (
                    PARENT.into(),
                    "in-root".into(),
                    "Build the attribution plan.".into()
                ),
                (PARENT.into(), "el-pick".into(), PICK.to_owned()),
            ],
            "the second leg's own first turn is a spawn brief; the parent is read once"
        );

        fs::write(
            dir.path().join(format!("{LEG_TWO}.meta.json")),
            json!({"id": LEG_TWO, "spawnedBy": null, "continueFrom": CHILD, "routerIds": ["rtr-child-two"]}).to_string(),
        )
        .unwrap();
        let events = events(&collect(dir.path(), "rtr-child-two").unwrap());
        assert_eq!(
            events[0],
            (
                LEG_TWO.into(),
                "in-leg-two".into(),
                "Resume the child.".into()
            )
        );
        assert_eq!(
            events[1],
            (CHILD.into(), "in-child".into(), "Keep it.".into())
        );
        assert_eq!(events.len(), 4);
    }

    #[test]
    fn a_broken_continue_link_attaches_nothing() {
        let cycle = tempfile::tempdir().unwrap();
        write_session(cycle.path(), LEG_ONE, None, &[], &[]);
        write_session(cycle.path(), LEG_TWO, None, &[ROUTER], &[]);
        continue_from(cycle.path(), LEG_TWO, LEG_ONE);
        continue_from(cycle.path(), LEG_ONE, LEG_TWO);
        assert_eq!(
            collect(cycle.path(), ROUTER),
            Err("session chain has a cycle")
        );

        let bad = tempfile::tempdir().unwrap();
        write_session(bad.path(), LEG_TWO, None, &[ROUTER], &[]);
        continue_from(bad.path(), LEG_TWO, "../etc");
        assert_eq!(collect(bad.path(), ROUTER), Err("unreadable continueFrom"));

        let missing = tempfile::tempdir().unwrap();
        write_session(missing.path(), LEG_TWO, None, &[ROUTER], &[]);
        continue_from(missing.path(), LEG_TWO, LEG_ONE);
        assert_eq!(
            collect(missing.path(), ROUTER),
            Err("session sidecar unreadable")
        );
    }

    #[test]
    fn many_legs_are_all_followed() {
        let dir = tempfile::tempdir().unwrap();
        let legs = 300;
        let id = |i: usize| format!("00000000-0000-4000-8000-{i:012x}");
        for i in 0..legs {
            let router = if i == legs - 1 {
                ROUTER.to_string()
            } else {
                format!("rtr-{i}")
            };
            write_session(
                dir.path(),
                &id(i),
                None,
                &[&router],
                &[
                    json!({"type":"user","origin":"human","inputId":format!("in-{i}"),"content":"go"}),
                ],
            );
            if i > 0 {
                continue_from(dir.path(), &id(i), &id(i - 1));
            }
        }
        let events = events(&collect(dir.path(), ROUTER).unwrap());
        assert_eq!(events.len(), legs);
        assert_eq!(events[legs - 1], (id(0), "in-0".into(), "go".into()));
    }

    #[test]
    fn a_missing_parent_invalidates_the_chain() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        fs::remove_file(dir.path().join(format!("{PARENT}.meta.json"))).unwrap();
        assert_eq!(
            collect(dir.path(), ROUTER),
            Err("session sidecar unreadable")
        );
    }

    #[test]
    fn a_later_unverified_answer_invalidates_the_previous_pick() {
        let dir = tempfile::tempdir().unwrap();
        write_session(
            dir.path(),
            CHILD,
            None,
            &[ROUTER],
            &[
                json!({"type":"elicitation_answered","id":"pick","origin":"human","action":"accept","answers":["first"]}),
                json!({"type":"elicitation_answered","id":"pick","origin":"human","action":"accept","superseded":true,"answers":["first"]}),
            ],
        );
        assert!(events(&collect(dir.path(), ROUTER).unwrap()).is_empty());
    }

    #[test]
    fn unsafe_or_ambiguous_chains_attach_nothing() {
        let unknown = tempfile::tempdir().unwrap();
        fixture(unknown.path());
        assert!(collect(unknown.path(), "rtr-nobody").is_err());
        assert!(collect(unknown.path(), "").is_err());

        let two = tempfile::tempdir().unwrap();
        fixture(two.path());
        write_session(
            two.path(),
            "aaaaaaaa-0000-4000-8000-000000000000",
            None,
            &[ROUTER],
            &[],
        );
        assert!(collect(two.path(), ROUTER).is_err());

        let cycle = tempfile::tempdir().unwrap();
        write_session(cycle.path(), CHILD, Some(PARENT), &[ROUTER], &[]);
        write_session(cycle.path(), PARENT, Some(CHILD), &[], &[]);
        assert_eq!(
            collect(cycle.path(), ROUTER),
            Err("session chain has a cycle")
        );

        let bad_parent = tempfile::tempdir().unwrap();
        write_session(bad_parent.path(), CHILD, Some("../etc"), &[ROUTER], &[]);
        assert_eq!(
            collect(bad_parent.path(), ROUTER),
            Err("unreadable spawnedBy")
        );

        let symlink = tempfile::tempdir().unwrap();
        fixture(symlink.path());
        let elsewhere = symlink.path().join("forged.jsonl");
        fs::write(
            &elsewhere,
            json!({"type":"user","origin":"human","inputId":"x","content":"forged"}).to_string(),
        )
        .unwrap();
        let transcript = symlink.path().join(format!("{PARENT}.jsonl"));
        fs::remove_file(&transcript).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &transcript).unwrap();
        assert_eq!(
            collect(symlink.path(), ROUTER),
            Err("transcript unreadable")
        );
    }

    #[test]
    fn a_line_not_written_type_first_is_never_read_as_a_person() {
        let dir = tempfile::tempdir().unwrap();
        write_session(dir.path(), PARENT, None, &[ROUTER], &[]);
        fs::write(
            dir.path().join(format!("{PARENT}.jsonl")),
            json!({"origin":"human","inputId":"in","content":PICK,"type":"user"}).to_string(),
        )
        .unwrap();
        assert_eq!(collect(dir.path(), ROUTER).unwrap()["events"], json!([]));
    }

    #[test]
    fn a_long_session_attaches_every_person_event() {
        let dir = tempfile::tempdir().unwrap();
        let turns = 5000;
        let text = "y".repeat(512);
        let mut lines: Vec<Value> = (0..turns)
            .map(|i| json!({"type":"user","origin":"human","inputId":format!("in-{i}"),"content":text}))
            .collect();
        lines.extend((0..turns).map(|i| {
            json!({"type":"elicitation_answered","id":format!("el-{i}"),"action":"accept","origin":"human","answers":{"q":text}})
        }));
        write_session(dir.path(), CHILD, Some(PARENT), &[ROUTER], &lines[..1]);
        write_session(dir.path(), PARENT, None, &[], &lines);
        let evidence = collect(dir.path(), ROUTER).unwrap();
        let events = events(&evidence);
        assert_eq!(events.len(), 2 * turns);
        let person_bytes: usize = events.iter().map(|(_, _, text)| text.len()).sum();
        assert!(person_bytes > 4 * 1024 * 1024);
        assert_eq!(events[0], (PARENT.into(), "in-0".into(), text.clone()));
        assert_eq!(
            events[2 * turns - 1],
            (PARENT.into(), format!("el-{}", turns - 1), text)
        );
    }

    #[test]
    fn a_root_sessions_first_human_turn_counts() {
        let dir = tempfile::tempdir().unwrap();
        write_session(
            dir.path(),
            PARENT,
            None,
            &[ROUTER],
            &[json!({"type":"user","origin":"human","inputId":"in","content":"Ship it."})],
        );
        let evidence = collect(dir.path(), ROUTER).unwrap();
        assert_eq!(
            events(&evidence),
            vec![(PARENT.into(), "in".into(), "Ship it.".into())]
        );
    }

    #[test]
    fn reserved_metadata_is_stripped_from_objects_and_batches() {
        let config = config(&[GATEWAY]);
        let spoof = json!({META_KEY: {"session": "s", "events": []}, "example/other": 1, "progressToken": 7});
        let mut one = json!({"method":"tools/call","params":{"name":"put_decision","_meta":spoof}});
        assert!(strip_reserved(&config, &mut one));
        assert_eq!(one["params"]["_meta"], json!({"progressToken": 7}));
        assert!(!strip_reserved(&config, &mut one));

        let mut batch =
            json!([{"method":"ping"}, {"method":"tools/call","params":{"_meta":spoof}}]);
        assert!(strip_reserved(&config, &mut batch));
        assert_eq!(batch[1]["params"]["_meta"], json!({"progressToken": 7}));
        assert!(mentions_evidence_call(&json!([{"method":"ping"}, one])));
    }

    #[test]
    fn only_the_decision_write_tools_carry_evidence() {
        for tool in TOOLS {
            let call = json!({"method":"tools/call","params":{"name":tool}});
            assert!(is_evidence_call(&call), "{tool}");
            assert!(mentions_evidence_call(&json!([{"method":"ping"}, call])));
        }
        for tool in [
            "search_decisions",
            "get_decision_chain",
            "put_work",
            "put_evidence",
            "Put_decision",
            "link_anchor ",
        ] {
            let call = json!({"method":"tools/call","params":{"name":tool}});
            assert!(!is_evidence_call(&call), "{tool}");
        }
        assert!(!is_evidence_call(
            &json!({"method":"tools/list","params":{"name":"put_decision"}})
        ));
    }

    #[test]
    fn attach_replaces_a_non_object_meta() {
        let mut message =
            json!({"method":"tools/call","params":{"name":"put_decision","_meta":"x"}});
        attach(
            &config(&[GATEWAY]),
            &mut message,
            json!({"session": CHILD, "events": []}),
        );
        assert_eq!(message["params"]["_meta"][META_KEY]["session"], CHILD);
    }

    #[test]
    fn only_the_exact_configured_gateways_qualify() {
        let config = config(&[GATEWAY, "https://gateway-two.example/mcp"]);
        for url in [
            GATEWAY,
            "https://gateway-two.example/mcp",
            "https://GATEWAY.example:443/mcp",
        ] {
            assert!(is_gateway(&config, url), "{url}");
        }
        for url in [
            "http://gateway.example/mcp",
            "https://gateway.example/mcp/",
            "https://gateway.example/mcp?x=1",
            "https://gateway.example:8443/mcp",
            "https://user@gateway.example/mcp",
            "https://someone.gateway.example/mcp",
            "https://gateway.example.evil.com/mcp",
            "https://evilgateway.example/mcp",
            "https://127.0.0.1/mcp",
            "not a url",
        ] {
            assert!(!is_gateway(&config, url), "{url}");
        }
    }
}
