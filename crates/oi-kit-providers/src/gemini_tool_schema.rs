//! Rewrites JSON Schema tool parameters into the subset Gemini accepts.
//!
//! Gateways that translate OpenAI-style tools into Gemini `function_declarations`
//! send each tool's `parameters` as a Gemini `Schema`, which rejects JSON Schema
//! keys it doesn't know (`$schema`, `$ref`/`$defs`, `uniqueItems`, `examples`, ...)
//! and `"type"` lists. This keeps the fields of Gemini's `Schema`, inlines local
//! `$ref`s (with their sibling keywords' constraints, except under drafts 04 to
//! 07, where those are ignored), merges `allOf`, turns `oneOf` into `anyOf`, a
//! string `const` into a one-value `enum` (from draft-06 on), and type lists
//! into `nullable`/`anyOf` (or, next to an `anyOf`, into the branches they
//! allow), and lets a tuple (a draft-07 `items` list, or a 2020-12 `prefixItems`)
//! take any item. Each embedded schema resource follows its own `$schema`. A schema it
//! can't express (a missing, non-local or recursive `$ref`, one inside an
//! embedded schema resource, one past the limits, or `allOf` entries, `$ref`
//! siblings or a type list and an `anyOf` that conflict) is an error naming the
//! tool, so the request fails before it is sent.

use std::collections::HashSet;
use std::fmt::{self, Write as _};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

/// How many `$ref`s may be expanded inside one another.
const MAX_REF_DEPTH: usize = 32;
/// How many schema nodes one tool's parameters may expand to.
const MAX_EXPANDED_NODES: usize = 10_000;
/// How many bytes of data one tool's rewrite may copy, as `Budget` counts
/// them: a local guardrail far above any real tool's parameters, so a small
/// schema whose `$ref`s copy large values many times fails before it uses up
/// memory.
const MAX_COPIED_BYTES: usize = 8 * 1024 * 1024;
/// What each copied value counts toward the byte budget besides its text.
const VALUE_BYTES: usize = 8;

/// Fields of Gemini's `Schema`.
const KEPT_KEYS: [&str; 22] = [
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "enum",
    "maxItems",
    "minItems",
    "properties",
    "required",
    "minProperties",
    "maxProperties",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "anyOf",
    "propertyOrdering",
    "default",
    "items",
    "minimum",
    "maximum",
];

/// Keys that describe a value without constraining it. Under drafts 04 to 07,
/// these are the only sibling keywords a `$ref` keeps.
const ANNOTATION_KEYS: [&str; 4] = ["title", "description", "default", "example"];

/// Keys that only apply to arrays, moved onto the array branch of a type list.
const ARRAY_KEYS: [&str; 4] = ["items", "prefixItems", "minItems", "maxItems"];

/// Keywords whose value is one schema.
const SCHEMA_KEYS: [&str; 12] = [
    "items",
    "additionalItems",
    "additionalProperties",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contentSchema",
];

/// Keywords whose value lists schemas (`items` in its draft-07 tuple form).
const SCHEMA_LISTS: [&str; 5] = ["anyOf", "oneOf", "allOf", "prefixItems", "items"];

/// Keys whose values map names to schemas.
const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
];

/// What a keyword's value holds, in the one rule for schema positions that
/// `reject_embedded_refs` and `Cleaner::context_at` share. It depends on the
/// node's dialect, since some keywords exist only in some dialects.
#[derive(Clone, Copy, PartialEq)]
enum Holds {
    /// A schema.
    Schema,
    /// A list of schemas, or a map from names to schemas.
    Schemas,
    /// `dependencies`: a map whose object or boolean values are schemas; its
    /// other values list property names.
    Dependencies,
    /// No schema: data (`enum`, `default`, ...), names, or keywords this
    /// doesn't know, such as `x-` extension metadata, which the rewrite drops.
    Nothing,
}

impl Holds {
    fn of(key: &str, value: &Value, dialect: Dialect) -> Self {
        if (key == "prefixItems" && dialect.ignores_prefix_items)
            || (key == "additionalItems" && dialect.ignores_additional_items)
        {
            return Self::Nothing;
        }
        match value {
            Value::Object(_) | Value::Bool(_) if SCHEMA_KEYS.contains(&key) => Self::Schema,
            Value::Array(_) if SCHEMA_LISTS.contains(&key) => Self::Schemas,
            Value::Object(_) if SCHEMA_MAPS.contains(&key) => Self::Schemas,
            Value::Object(_) if key == "dependencies" => Self::Dependencies,
            _ => Self::Nothing,
        }
    }

    /// Whether `entry`, one entry of a value this holds, is a schema.
    fn entry_is_schema(self, entry: &Value) -> bool {
        match self {
            Self::Schemas => true,
            Self::Dependencies => entry.is_object() || entry.is_boolean(),
            Self::Schema | Self::Nothing => false,
        }
    }

    /// The schemas in `value`, the value of a keyword this holds.
    fn schemas(self, value: &Value) -> Vec<&Value> {
        match (self, value) {
            (Self::Schema, _) => vec![value],
            (_, Value::Array(entries)) => entries
                .iter()
                .filter(|entry| self.entry_is_schema(entry))
                .collect(),
            (_, Value::Object(entries)) => entries
                .values()
                .filter(|entry| self.entry_is_schema(entry))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// What a schema's `$schema` dialect changes in the rewrite.
#[derive(Clone, Copy, Default)]
struct Dialect {
    /// Before 2019-09 a `$ref` replaces its siblings.
    legacy_refs: bool,
    /// `const` arrived in draft-06.
    no_const: bool,
    /// Before draft-06 a schema resource is named by `id`, not `$id`.
    legacy_ids: bool,
    /// `prefixItems` arrived in 2020-12; before it, `items` covers every element.
    no_prefix_items: bool,
    /// `$dynamicRef` is a keyword only from 2020-12 on; before it, it is an
    /// unknown keyword the rewrite drops.
    ignores_dynamic_ref: bool,
    /// `$recursiveRef` is a keyword only in 2019-09; 2020-12 keeps it only as
    /// deprecated, so there and before 2019-09 the rewrite drops it.
    ignores_recursive_ref: bool,
    /// `prefixItems` is a keyword only from 2020-12 on; before it, it is an
    /// unknown keyword the rewrite drops, so it holds no schema.
    ignores_prefix_items: bool,
    /// 2020-12 replaced `additionalItems` with `items`, so there it is an
    /// unknown keyword that holds no schema.
    ignores_additional_items: bool,
}

/// The published JSON Schema meta-schemas that `$schema` can name exactly.
#[derive(Clone, Copy, PartialEq)]
enum MetaSchema {
    /// draft-04, draft-06 or draft-07.
    Draft04To07,
    Draft2019_09,
    Draft2020_12,
}

impl MetaSchema {
    /// The meta-schema `uri` names, matched exactly (`http` or `https`, with or
    /// without an empty fragment), so a custom URI that only contains a draft's
    /// name is unrecognized.
    fn of(uri: &str) -> Option<Self> {
        let path = uri
            .strip_prefix("https://json-schema.org/")
            .or_else(|| uri.strip_prefix("http://json-schema.org/"))?;
        match path.strip_suffix('#').unwrap_or(path) {
            "draft-04/schema" | "draft-06/schema" | "draft-07/schema" => Some(Self::Draft04To07),
            "draft/2019-09/schema" => Some(Self::Draft2019_09),
            "draft/2020-12/schema" => Some(Self::Draft2020_12),
            _ => None,
        }
    }
}

impl Dialect {
    /// The dialect a schema declares, if it declares one.
    fn of(schema: &Value) -> Option<Self> {
        let uri = schema.get("$schema")?.as_str()?;
        let before_draft_06 = ["draft-00", "draft-01", "draft-02", "draft-03", "draft-04"]
            .iter()
            .any(|old| uri.contains(old));
        // An unrecognized dialect keeps both dynamic keywords, so they fail,
        // and walks both `prefixItems` and `additionalItems`.
        let meta_schema = MetaSchema::of(uri);
        Some(Self {
            legacy_refs: uri.contains("draft-0"),
            no_const: before_draft_06,
            legacy_ids: before_draft_06,
            no_prefix_items: uri.contains("draft-0") || uri.contains("2019-09"),
            ignores_dynamic_ref: matches!(
                meta_schema,
                Some(MetaSchema::Draft04To07 | MetaSchema::Draft2019_09)
            ),
            ignores_recursive_ref: matches!(
                meta_schema,
                Some(MetaSchema::Draft04To07 | MetaSchema::Draft2020_12)
            ),
            ignores_prefix_items: matches!(
                meta_schema,
                Some(MetaSchema::Draft04To07 | MetaSchema::Draft2019_09)
            ),
            ignores_additional_items: meta_schema == Some(MetaSchema::Draft2020_12),
        })
    }

    /// Whether this dialect ignores the sibling keywords of `object`'s `$ref`.
    fn ignores_ref_siblings(self, object: &Map<String, Value>) -> bool {
        self.legacy_refs && object.get("$ref").is_some_and(Value::is_string)
    }

    /// Whether `object` (not the root) opens an embedded schema resource: it
    /// declares `$schema`, or an id that isn't empty or only a fragment (`#foo`,
    /// a plain-name anchor that keeps the current base). The id is `id` before
    /// draft-06 and `$id` from it on; the other is an unknown keyword. Ids
    /// beside a `$ref` that this dialect ignores open nothing.
    fn opens_resource(self, object: &Map<String, Value>) -> bool {
        let id_key = if self.legacy_ids { "id" } else { "$id" };
        !self.ignores_ref_siblings(object)
            && (object.get("$schema").is_some_and(Value::is_string)
                || object
                    .get(id_key)
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty() && !id.starts_with('#')))
    }
}

/// Rewrites one tool's parameter schema for Gemini.
pub fn sanitize(schema: &Value) -> Result<Value> {
    sanitize_within(schema, MAX_COPIED_BYTES)
}

/// `sanitize` with a byte budget of `max_bytes`.
fn sanitize_within(schema: &Value, max_bytes: usize) -> Result<Value> {
    let dialect = Dialect::of(schema).unwrap_or_default();
    reject_embedded_refs(schema, dialect, false, true)?;
    Cleaner {
        root: schema,
        root_dialect: dialect,
        dialect,
        stack: Vec::new(),
        checked: Vec::new(),
        budget: Budget::new(max_bytes),
    }
    .clean(schema)
}

/// Rewrites every `tools[].function.parameters` in an OpenAI chat request.
pub fn sanitize_chat_tools(payload: &mut Value) -> Result<()> {
    let Some(tools) = payload.get_mut("tools").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for tool in tools {
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if let Some(parameters) = function.get_mut("parameters") {
            *parameters =
                sanitize(parameters).map_err(|error| anyhow!("tool \"{name}\": {error}"))?;
        }
    }
    Ok(())
}

/// Fails on references the rewrite can't inline. A `$dynamicRef` or
/// `$recursiveRef` resolves at evaluation time, so it has no fixed target; each
/// fails only where the node's dialect knows it (`$recursiveRef` in 2019-09,
/// `$dynamicRef` in 2020-12, both when the dialect is absent or unrecognized),
/// and is otherwise an unknown keyword the `Cleaner` drops. A
/// `$ref` inside an embedded schema resource (a non-root `$id`, `id` before
/// draft-06, or `$schema`; an id that is only a fragment is an anchor, not a
/// resource) resolves against that resource, not the tool's root,
/// so inlining it from the root could pick the wrong schema.
fn reject_embedded_refs(
    schema: &Value,
    dialect: Dialect,
    in_resource: bool,
    is_root: bool,
) -> Result<()> {
    let object = match schema {
        Value::Object(object) => object,
        Value::Array(items) => {
            return items
                .iter()
                .try_for_each(|item| reject_embedded_refs(item, dialect, in_resource, false));
        }
        _ => return Ok(()),
    };
    let dialect = Dialect::of(schema).unwrap_or(dialect);
    let in_resource = in_resource || (!is_root && dialect.opens_resource(object));
    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        if in_resource {
            bail!("$ref \"{reference}\" is inside an embedded schema resource (a nested $id, draft-04 id or $schema), which Gemini tool schemas can't express");
        }
    }
    // This runs before the legacy return below: a recognized legacy dialect
    // ignores both keywords anyway, and an unrecognized `$schema` that only
    // looks legacy must still fail on one beside a `$ref`.
    for (key, ignored) in [
        ("$dynamicRef", dialect.ignores_dynamic_ref),
        ("$recursiveRef", dialect.ignores_recursive_ref),
    ] {
        if ignored {
            continue;
        }
        if let Some(reference) = object.get(key).and_then(Value::as_str) {
            bail!("{key} \"{reference}\" has no fixed target, which Gemini tool schemas can't express");
        }
    }
    // Before 2019-09 a `$ref`'s siblings are ignored, so none of them is
    // walked; the `Cleaner` checks a target found below them when it inlines it.
    if dialect.ignores_ref_siblings(object) {
        return Ok(());
    }
    for (key, value) in object {
        for schema in Holds::of(key, value, dialect).schemas(value) {
            reject_embedded_refs(schema, dialect, in_resource, false)?;
        }
    }
    Ok(())
}

/// Decodes the `%XX` escapes of a `$ref` fragment; `None` when one is malformed.
fn percent_decode(text: &str) -> Option<String> {
    let digit = |byte: &u8| (*byte as char).to_digit(16);
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first != b'%' {
            bytes.push(*first);
            continue;
        }
        let [high, low, tail @ ..] = rest else {
            return None;
        };
        bytes.push((digit(high)? * 16 + digit(low)?) as u8);
        rest = tail;
    }
    String::from_utf8(bytes).ok()
}

fn add_required(required: &mut Vec<Value>, more: Vec<Value>) {
    let keep: Vec<bool> = {
        let mut seen: HashSet<&Value> = required.iter().collect();
        more.iter().map(|name| seen.insert(name)).collect()
    };
    required.extend(
        more.into_iter()
            .zip(keep)
            .filter_map(|(name, keep)| keep.then_some(name)),
    );
}

fn is_open(schema: &Value) -> bool {
    schema.as_object().is_some_and(Map::is_empty)
}

/// Whether a cleaned schema accepts `null`: it is `nullable`, or of type
/// `null`, or has an `anyOf` branch that accepts it, or names no type at all
/// (an enum names strings, since cleaned enums hold strings only).
fn allows_null(schema: &Map<String, Value>) -> bool {
    if schema.get("nullable") == Some(&Value::Bool(true)) {
        return true;
    }
    if let Some(kind) = schema.get("type") {
        return kind.as_str() == Some("null");
    }
    if schema.contains_key("enum") {
        return false;
    }
    match schema.get("anyOf").and_then(Value::as_array) {
        Some(options) => options
            .iter()
            .any(|option| option.as_object().is_none_or(allows_null)),
        None => true,
    }
}

/// Drops `nullable` from a cleaned schema and the `anyOf` branches inside it.
fn exclude_null(schema: &mut Map<String, Value>) {
    schema.remove("nullable");
    if let Some(Value::Array(options)) = schema.get_mut("anyOf") {
        for option in options.iter_mut().filter_map(Value::as_object_mut) {
            exclude_null(option);
        }
    }
}

/// Merges `entry` into `base` where both must hold: an `allOf` entry, or a
/// `$ref`'s sibling keywords (`siblings`). `properties` merge recursively,
/// `required` is unioned, enums intersect, bounds keep the stricter value,
/// `number` beside `integer` narrows to `integer`, `anyOf` lists that hold the
/// same distinct branches in any order agree (keeping `base`'s list) and an open
/// `{}` gives way. `null` stays allowed only when both sides allow it, so a type that leaves
/// it out wins, while a side with no type (`{}`, or only a description) keeps
/// the other's. Other annotations keep `base`'s value, or take the sibling's.
/// Anything else that disagrees is an error.
fn merge_schemas(
    base: &mut Map<String, Value>,
    entry: Map<String, Value>,
    siblings: bool,
) -> Result<()> {
    let nullable = allows_null(base) && allows_null(&entry);
    let marked = base.get("nullable") == Some(&Value::Bool(true))
        || entry.get("nullable") == Some(&Value::Bool(true));
    for (key, value) in entry {
        if key == "nullable" {
            continue;
        }
        let Some(existing) = base.get_mut(&key) else {
            base.insert(key, value);
            continue;
        };
        if ANNOTATION_KEYS.contains(&key.as_str()) {
            if siblings {
                *existing = value;
            }
            continue;
        }
        if *existing == value || is_open(&value) {
            continue;
        }
        if is_open(existing) {
            *existing = value;
            continue;
        }
        match (key.as_str(), existing, value) {
            ("properties", Value::Object(properties), Value::Object(more)) => {
                for (name, schema) in more {
                    match properties.get_mut(&name) {
                        None => {
                            properties.insert(name, schema);
                        }
                        Some(Value::Object(current)) if schema.is_object() => {
                            if let Value::Object(schema) = schema {
                                merge_schemas(current, schema, siblings)?;
                            }
                        }
                        Some(current) if *current == schema => {}
                        Some(_) => return Err(conflict(&format!("properties.{name}"), siblings)),
                    }
                }
            }
            // Every integer is a number, so both hold for an integer.
            ("type", existing, Value::String(kind))
                if matches!(
                    (existing.as_str(), kind.as_str()),
                    (Some("number"), "integer") | (Some("integer"), "number")
                ) =>
            {
                *existing = Value::String("integer".to_string());
            }
            // Branch order doesn't change what an `anyOf` allows.
            ("anyOf", Value::Array(options), Value::Array(more))
                if same_branches(options, &more) => {}
            ("required", Value::Array(required), Value::Array(more)) => {
                add_required(required, more);
            }
            ("items", Value::Object(current), Value::Object(more)) => {
                merge_schemas(current, more, siblings)?;
            }
            ("enum", Value::Array(values), Value::Array(more)) => {
                let allowed: HashSet<&Value> = more.iter().collect();
                values.retain(|value| allowed.contains(value));
                if values.is_empty() {
                    return Err(conflict("enum", siblings));
                }
            }
            (key, existing, value) if key.starts_with("min") || key.starts_with("max") => {
                let (Some(current), Some(other)) = (existing.as_f64(), value.as_f64()) else {
                    return Err(conflict(key, siblings));
                };
                if (key.starts_with("min") && other > current)
                    || (key.starts_with("max") && other < current)
                {
                    *existing = value;
                }
            }
            (key, _, _) => return Err(conflict(key, siblings)),
        }
    }
    if !nullable {
        exclude_null(base);
    } else if marked {
        base.insert("nullable".to_string(), Value::Bool(true));
    }
    Ok(())
}

/// Whether two `anyOf` lists allow the same values: an `anyOf` needs only one
/// branch to match, so order and repeats don't matter and the lists agree when
/// they hold the same set of distinct branches. `[A, A, B]` and `[B, A]` agree,
/// while `[A, A]` and `[A, B]` don't. Branches compare as whole cleaned
/// schemas, so ones of the same type with different `items`, `enum` or
/// `nullable` differ.
fn same_branches(options: &[Value], more: &[Value]) -> bool {
    let left: HashSet<&Value> = options.iter().collect();
    let right: HashSet<&Value> = more.iter().collect();
    left == right
}

fn conflict(key: &str, siblings: bool) -> anyhow::Error {
    let what = if siblings {
        "a $ref and its sibling keywords"
    } else {
        "allOf entries"
    };
    anyhow!("{what} conflict on \"{key}\", which Gemini tool schemas can't express")
}

/// Splits `"type": [A, B, ...]` into `anyOf` branches, each still to be
/// cleaned; `None` when there is nothing to split. The copies it makes count
/// toward `budget`.
fn split_type_list(budget: &mut Budget, object: &Map<String, Value>) -> Result<Option<Value>> {
    let Some(types) = object.get("type").and_then(Value::as_array) else {
        return Ok(None);
    };
    let named: Vec<&Value> = types
        .iter()
        .filter(|kind| kind.as_str() != Some("null"))
        .collect();
    if named.len() < 2 || object.contains_key("anyOf") || object.contains_key("oneOf") {
        return Ok(None);
    }
    let mut dropped = vec!["type"];
    dropped.extend(ARRAY_KEYS);
    let mut parent = budget.copy_without(object, &dropped)?;
    let mut options = Vec::new();
    for kind in &named {
        let mut option = Map::new();
        option.insert("type".to_string(), budget.copy(kind)?);
        if kind.as_str() == Some("array") {
            for key in ARRAY_KEYS {
                if let Some(value) = object.get(key) {
                    option.insert(key.to_string(), budget.copy(value)?);
                }
            }
        }
        options.push(Value::Object(option));
    }
    if named.len() < types.len() {
        parent.insert("nullable".to_string(), Value::Bool(true));
    }
    parent.insert("anyOf".to_string(), Value::Array(options));
    Ok(Some(Value::Object(parent)))
}

/// Keeps what a type list allows of the cleaned `anyOf` branches beside it,
/// since both must hold: a branch of a listed type stays (`number` narrows to a
/// listed `integer`), an untyped branch splits into one per listed type, and
/// `null` stays only when listed and the branch allows it. Each copy of a split branch counts toward
/// `budget`'s nodes and bytes.
fn restrict_to_types(
    options: Vec<Value>,
    types: &[Value],
    budget: &mut Budget,
) -> Result<Vec<Value>> {
    let listed = |kind: &str| types.iter().any(|listed| listed.as_str() == Some(kind));
    let mut kept = Vec::new();
    for option in options {
        let Value::Object(mut option) = option else {
            continue;
        };
        if !listed("null") {
            option.remove("nullable");
        }
        match option.get("type").and_then(Value::as_str) {
            Some("number") if !listed("number") && listed("integer") => {
                option.insert("type".to_string(), Value::String("integer".to_string()));
            }
            Some("integer") if listed("number") => {}
            Some(kind) if listed(kind) => {}
            Some(_) => continue,
            None if option.contains_key("anyOf") => {
                bail!("a type list next to an anyOf with an untyped nested anyOf can't be expressed in Gemini tool schemas")
            }
            None => {
                // Gemini enums hold strings only, so an enum keeps a branch to strings.
                let enum_only = option.contains_key("enum");
                let size = 1 + option.values().map(schema_nodes).sum::<usize>();
                let mut copies = 0;
                for listed_type in types {
                    let Some(kind) = listed_type.as_str() else {
                        continue;
                    };
                    if kind == "null" || (enum_only && kind != "string") {
                        continue;
                    }
                    // The first copy stands in for the branch, whose nodes are
                    // already counted; every copy's bytes count, since each is made.
                    if copies > 0 {
                        budget.nodes(size)?;
                    }
                    copies += 1;
                    let mut branch = budget.copy_without(&option, &[])?;
                    branch.insert("type".to_string(), budget.copy(listed_type)?);
                    if kind == "array" && !branch.contains_key("items") {
                        branch.insert("items".to_string(), Value::Object(Map::new()));
                    }
                    // A string enum leaves null out, even when the list has it.
                    if listed("null") && !enum_only {
                        branch.insert("nullable".to_string(), Value::Bool(true));
                    }
                    kept.push(Value::Object(branch));
                }
                continue;
            }
        }
        kept.push(Value::Object(option));
    }
    if kept.is_empty() {
        bail!("\"type\" and \"anyOf\" share no type, which Gemini tool schemas can't express");
    }
    Ok(kept)
}

/// How many schema nodes (objects) a cleaned schema holds.
fn schema_nodes(schema: &Value) -> usize {
    match schema {
        Value::Object(object) => 1 + object.values().map(schema_nodes).sum::<usize>(),
        Value::Array(items) => items.iter().map(schema_nodes).sum(),
        _ => 0,
    }
}

/// What one tool's rewrite may spend, so a small schema can't expand into a
/// huge one. `nodes` counts the schema objects it cleans, up to
/// `MAX_EXPANDED_NODES`. `bytes` counts the data it copies, up to `max_bytes`,
/// and is charged before each copy is made: kept keywords' values (a
/// `description`, an `enum`, a `default` and everything nested in it), a
/// `$ref`'s siblings and an `allOf`'s other keys, type-list branches and the
/// copies a type list makes of the `anyOf` branches beside it, property names,
/// and a `$ref`'s text each time it is inlined. Every copy counts, temporary
/// ones too, so a target `$ref`'d from many places pays for each copy. A value
/// counts `VALUE_BYTES`, plus the UTF-8 length of its text (a string, or a
/// number as written), plus what its items or its keys and their values count.
struct Budget {
    nodes: usize,
    bytes: usize,
    max_bytes: usize,
}

impl Budget {
    fn new(max_bytes: usize) -> Self {
        Self {
            nodes: 0,
            bytes: 0,
            max_bytes,
        }
    }

    /// Adds `count` schema nodes, failing past the limit.
    fn nodes(&mut self, count: usize) -> Result<()> {
        self.nodes = self.nodes.saturating_add(count);
        if self.nodes > MAX_EXPANDED_NODES {
            bail!(
                "parameters expand to more than {MAX_EXPANDED_NODES} schema nodes after inlining $refs"
            );
        }
        Ok(())
    }

    /// Adds `count` copied bytes, failing past the limit.
    fn bytes(&mut self, count: usize) -> Result<()> {
        match self.bytes.checked_add(count) {
            Some(total) if total <= self.max_bytes => {
                self.bytes = total;
                Ok(())
            }
            _ => Err(self.over_bytes()),
        }
    }

    fn over_bytes(&self) -> anyhow::Error {
        anyhow!(
            "parameters copy more than {} bytes of schema data after inlining $refs",
            self.max_bytes
        )
    }

    /// Charges for a copy of `value`, then makes it.
    fn copy(&mut self, value: &Value) -> Result<Value> {
        let size =
            copy_size(value, self.max_bytes - self.bytes).ok_or_else(|| self.over_bytes())?;
        self.bytes += size;
        Ok(value.clone())
    }

    /// Charges for a copy of `object`'s entries other than `dropped`, then makes it.
    fn copy_without(
        &mut self,
        object: &Map<String, Value>,
        dropped: &[&str],
    ) -> Result<Map<String, Value>> {
        object
            .iter()
            .filter(|(key, _)| !dropped.contains(&key.as_str()))
            .map(|(key, value)| {
                self.bytes(key.len())?;
                Ok((key.clone(), self.copy(value)?))
            })
            .collect()
    }
}

/// What a copy of `value` counts toward the byte budget (see `Budget`), or
/// `None` once that passes `limit`. It stops there, so measuring a huge value
/// walks no more of it than the budget left allows.
fn copy_size(value: &Value, limit: usize) -> Option<usize> {
    let text = match value {
        Value::String(text) => text.len(),
        Value::Number(number) => written_len(number),
        _ => 0,
    };
    let mut size = VALUE_BYTES
        .checked_add(text)
        .filter(|size| *size <= limit)?;
    match value {
        Value::Array(items) => {
            for item in items {
                size += copy_size(item, limit - size)?;
            }
        }
        Value::Object(object) => {
            for (key, item) in object {
                size = size.checked_add(key.len()).filter(|size| *size <= limit)?;
                size += copy_size(item, limit - size)?;
            }
        }
        _ => {}
    }
    Some(size)
}

/// How long `number` is as written, without building the text.
fn written_len(number: &serde_json::Number) -> usize {
    struct Count(usize);
    impl fmt::Write for Count {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.0 += text.len();
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = write!(count, "{number}");
    count.0
}

struct Cleaner<'a> {
    root: &'a Value,
    root_dialect: Dialect,
    /// The dialect of the schema resource being cleaned.
    dialect: Dialect,
    stack: Vec<String>,
    /// Targets below ignored `$ref` siblings already checked for embedded refs.
    checked: Vec<String>,
    budget: Budget,
}

impl<'a> Cleaner<'a> {
    /// Finds a local `$ref`'s target and its decoded JSON Pointer.
    fn resolve(&self, reference: &str) -> Result<(String, &'a Value)> {
        let Some(fragment) = reference.strip_prefix('#') else {
            bail!("$ref \"{reference}\" is not a local reference, which Gemini tool schemas can't express");
        };
        percent_decode(fragment)
            .and_then(|pointer| Some((pointer.clone(), self.root.pointer(&pointer)?)))
            .ok_or_else(|| anyhow!("$ref \"{reference}\" doesn't resolve in the schema"))
    }

    /// What holds at a `$ref`'s target from the way down to it: the dialect
    /// (the last `$schema` declared above it; `clean` reads the target's own),
    /// whether an ancestor opened an embedded schema resource, and whether the
    /// path left what `reject_embedded_refs` walks (below an ignored `$ref`
    /// sibling, or through a position `Holds` says holds no schema). Past such
    /// a position every object still counts as a schema here, so an id there
    /// still opens a resource for the target's check.
    fn context_at(&self, pointer: &str) -> (Dialect, bool, bool) {
        let mut dialect = self.root_dialect;
        let mut in_resource = false;
        let mut unwalked = false;
        let mut node = self.root;
        // What holds the current node: `None` when it is a schema, else the
        // keyword value (a list or map of schemas) it is.
        let mut holder: Option<Holds> = None;
        let tokens: Vec<String> = pointer
            .split('/')
            .skip(1)
            .map(|token| token.replace("~1", "/").replace("~0", "~"))
            .collect();
        for (at, token) in tokens.iter().enumerate() {
            let next = match node {
                Value::Object(object) => object.get(token),
                Value::Array(items) => token.parse::<usize>().ok().and_then(|at| items.get(at)),
                _ => None,
            };
            let Some(next) = next else {
                break;
            };
            holder = match (holder, node) {
                (None, Value::Object(object)) => {
                    if at > 0 {
                        dialect = Dialect::of(node).unwrap_or(dialect);
                        in_resource |= dialect.opens_resource(object);
                    }
                    let holds = Holds::of(token, next, dialect);
                    unwalked |= dialect.ignores_ref_siblings(object) || holds == Holds::Nothing;
                    match holds {
                        Holds::Schemas | Holds::Dependencies => Some(holds),
                        Holds::Schema | Holds::Nothing => None,
                    }
                }
                (None, _) => None,
                (Some(holds), _) => {
                    unwalked |= !holds.entry_is_schema(next);
                    None
                }
            };
            node = next;
        }
        (dialect, in_resource, unwalked)
    }

    fn inline(&mut self, reference: &str) -> Result<Value> {
        // Resolving copies the reference's pointer.
        self.budget.bytes(reference.len())?;
        let (pointer, target) = self.resolve(reference)?;
        if self.stack.contains(&pointer) {
            bail!("$ref \"{reference}\" is recursive, which Gemini tool schemas can't express");
        }
        if self.stack.len() >= MAX_REF_DEPTH {
            bail!("$ref \"{reference}\" nests more than {MAX_REF_DEPTH} references deep");
        }
        let (dialect, in_resource, unwalked) = self.context_at(&pointer);
        // The preflight skipped this target, so check it here, from the
        // resource state its ancestors leave.
        if unwalked && !self.checked.contains(&pointer) {
            reject_embedded_refs(target, dialect, in_resource, pointer.is_empty())?;
            self.checked.push(pointer.clone());
        }
        let outer = std::mem::replace(&mut self.dialect, dialect);
        self.stack.push(pointer);
        let resolved = self.clean(target);
        self.stack.pop();
        self.dialect = outer;
        resolved
    }

    fn clean(&mut self, schema: &Value) -> Result<Value> {
        self.budget.nodes(1)?;
        let Some(object) = schema.as_object() else {
            // `true`/`false` schemas have no Gemini form; accept anything.
            return if schema.is_boolean() {
                Ok(Value::Object(Map::new()))
            } else {
                self.budget.copy(schema)
            };
        };
        // An embedded schema resource may declare its own dialect.
        let Some(dialect) = Dialect::of(schema) else {
            return self.clean_object(object);
        };
        let outer = std::mem::replace(&mut self.dialect, dialect);
        let cleaned = self.clean_object(object);
        self.dialect = outer;
        cleaned
    }

    /// Whether `object` constrains leading items with a non-empty `prefixItems`
    /// that its dialect knows, so its `items` holds only after them.
    fn has_prefix_items(&self, object: &Map<String, Value>) -> bool {
        !self.dialect.no_prefix_items
            && object
                .get("prefixItems")
                .and_then(Value::as_array)
                .is_some_and(|prefix| !prefix.is_empty())
    }

    fn clean_object(&mut self, object: &Map<String, Value>) -> Result<Value> {
        if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
            let mut out = self.inline(reference)?;
            let mut siblings = self.budget.copy_without(object, &["$ref"])?;
            if self.dialect.legacy_refs {
                siblings.retain(|key, _| ANNOTATION_KEYS.contains(&key.as_str()));
            }
            if let (Value::Object(base), Value::Object(siblings)) =
                (&mut out, self.clean(&Value::Object(siblings))?)
            {
                merge_schemas(base, siblings, true)?;
            }
            return Ok(out);
        }

        if let Some(entries) = object.get("allOf").and_then(Value::as_array) {
            let rest = self.budget.copy_without(object, &["allOf"])?;
            let mut out = self.clean(&Value::Object(rest))?;
            for entry in entries {
                if let (Value::Object(base), Value::Object(entry)) = (&mut out, self.clean(entry)?)
                {
                    merge_schemas(base, entry, false)?;
                }
            }
            return Ok(out);
        }

        if let Some(split) = split_type_list(&mut self.budget, object)? {
            return self.clean(&split);
        }

        let mut out = Map::new();
        for (key, value) in object {
            // `oneOf` becomes `anyOf`; next to an `anyOf` it is dropped.
            let key = match key.as_str() {
                "oneOf" if object.contains_key("anyOf") => continue,
                "oneOf" => "anyOf",
                key if KEPT_KEYS.contains(&key) => key,
                _ => continue,
            };
            let cleaned = match key {
                "properties" => match value.as_object() {
                    Some(properties) => Value::Object(
                        properties
                            .iter()
                            .map(|(name, property)| {
                                self.budget.bytes(name.len())?;
                                Ok((name.clone(), self.clean(property)?))
                            })
                            .collect::<Result<_>>()?,
                    ),
                    None => continue,
                },
                // Tuple form (draft-07, or `prefixItems` from 2020-12): Gemini
                // has no per-position items, so any item is allowed.
                "items" if value.is_array() || self.has_prefix_items(object) => {
                    Value::Object(Map::new())
                }
                "items" => self.clean(value)?,
                "anyOf" => match value.as_array() {
                    Some(options) => Value::Array(
                        options
                            .iter()
                            .map(|option| self.clean(option))
                            .collect::<Result<_>>()?,
                    ),
                    None => continue,
                },
                _ => self.budget.copy(value)?,
            };
            out.insert(key.to_string(), cleaned);
        }

        if let Some(constant) = object
            .get("const")
            .and_then(Value::as_str)
            .filter(|_| !self.dialect.no_const)
        {
            // A one-string list, as `copy_size` counts it.
            self.budget.bytes(2 * VALUE_BYTES + constant.len())?;
            out.insert("enum".to_string(), json!([constant]));
        }

        let types = match out.get("type") {
            Some(types @ Value::Array(_)) => Some(self.budget.copy(types)?),
            _ => None,
        };
        if let Some(Value::Array(types)) = types {
            let named: Vec<Value> = types
                .iter()
                .filter(|kind| kind.as_str() != Some("null"))
                .map(|kind| self.budget.copy(kind))
                .collect::<Result<_>>()?;
            out.remove("type");
            match (named.as_slice(), out.remove("anyOf")) {
                // Several types next to an `anyOf`: keep the branches they allow.
                ([_, _, ..], Some(Value::Array(options))) => {
                    let options = restrict_to_types(options, &types, &mut self.budget)?;
                    out.insert("anyOf".to_string(), Value::Array(options));
                }
                (named, options) => {
                    if let Some(options) = options {
                        out.insert("anyOf".to_string(), options);
                    }
                    if named.len() < types.len() {
                        out.insert("nullable".to_string(), Value::Bool(true));
                    }
                    match named {
                        [] => {
                            out.insert("type".to_string(), Value::String("null".to_string()));
                        }
                        [only] => {
                            out.insert("type".to_string(), self.budget.copy(only)?);
                        }
                        _ => {}
                    }
                }
            }
        }

        // Gemini enums hold strings only.
        let string_enum = out
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().all(Value::is_string));
        if string_enum {
            // A kept enum lists strings only, so it leaves `null` out, whatever
            // a type list or `nullable` beside it says.
            exclude_null(&mut out);
        } else {
            out.remove("enum");
        }

        // Gemini requires `items` on every array.
        if out.get("type").and_then(Value::as_str) == Some("array") && !out.contains_key("items") {
            out.insert("items".to_string(), Value::Object(Map::new()));
        }

        Ok(Value::Object(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn drops_keys_gemini_rejects() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "x",
            "$comment": "c",
            "title": "Params",
            "type": "object",
            "properties": {
                "types": {
                    "type": "array",
                    "items": {"type": "string", "enum": ["a", "b"]},
                    "uniqueItems": true,
                    "minItems": 1
                },
                "n": {"type": "integer", "format": "uint32", "minimum": 0, "exclusiveMinimum": 0, "multipleOf": 2},
                "s": {"type": "string", "examples": ["x"], "deprecated": true, "readOnly": true},
                "m": {"type": "object", "patternProperties": {"^x": {}}, "propertyNames": {}, "additionalProperties": false}
            },
            "required": ["types"]
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "title": "Params",
                "type": "object",
                "properties": {
                    "types": {"type": "array", "items": {"type": "string", "enum": ["a", "b"]}, "minItems": 1},
                    "n": {"type": "integer", "format": "uint32", "minimum": 0},
                    "s": {"type": "string"},
                    "m": {"type": "object"}
                },
                "required": ["types"]
            })
        );
    }

    #[test]
    fn inlines_local_refs() {
        let schema = json!({
            "type": "object",
            "properties": {
                "crop": {"anyOf": [{"$ref": "#/$defs/Crop"}, {"type": "null"}], "default": null},
                "box": {"$ref": "#/$defs/Box", "description": "outer"}
            },
            "$defs": {
                "Crop": {"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]},
                "Box": {"type": "object", "properties": {"crop": {"$ref": "#/$defs/Crop"}}}
            }
        });
        let crop =
            json!({"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "crop": {"anyOf": [crop, {"type": "null"}], "default": null},
                    "box": {"type": "object", "properties": {"crop": crop}, "description": "outer"}
                }
            })
        );
    }

    #[test_case::test_case(
        json!({"$defs": {"Node": {"type": "object", "properties": {"child": {"$ref": "#/$defs/Node"}}}}, "$ref": "#/$defs/Node"}),
        "$ref \"#/$defs/Node\" is recursive" ; "recursive"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/Nope"}}}),
        "$ref \"#/$defs/Nope\" doesn't resolve" ; "missing"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"a": {"$ref": "https://example.com/a.json"}}}),
        "$ref \"https://example.com/a.json\" is not a local reference" ; "not local"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/%zz"}}, "$defs": {"%zz": {}}}),
        "$ref \"#/$defs/%zz\" doesn't resolve" ; "bad percent escape"
    )]
    #[test_case::test_case(
        json!({
            "type": "object",
            "$defs": {"Mode": {"type": "string", "enum": ["fast", "slow"]}},
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "embedded": {
                    "$id": "https://example.com/embedded",
                    "$defs": {"Mode": {"type": "string", "enum": ["other"]}},
                    "properties": {"inner": {"$ref": "#/$defs/Mode"}}
                }
            }
        }),
        "$ref \"#/$defs/Mode\" is inside an embedded schema resource" ; "embedded id"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"a": {"$ref": "#/$defs/A"}},
            "$defs": {"A": {"$schema": "http://json-schema.org/draft-07/schema#", "items": {"$ref": "#"}}}
        }),
        "$ref \"#\" is inside an embedded schema resource" ; "embedded schema"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "definitions": {"Mode": {"type": "string", "enum": ["fast", "slow"]}},
            "properties": {
                "mode": {"$ref": "#/definitions/Mode"},
                "embedded": {
                    "id": "https://example.com/embedded",
                    "definitions": {"Mode": {"type": "string", "enum": ["other"]}},
                    "properties": {"inner": {"$ref": "#/definitions/Mode"}}
                }
            }
        }),
        "$ref \"#/definitions/Mode\" is inside an embedded schema resource" ; "embedded draft-04 id"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"args": {"$dynamicRef": "#/$defs/Args"}},
            "$defs": {"Args": {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}}
        }),
        "$dynamicRef \"#/$defs/Args\" has no fixed target" ; "dynamic ref"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "type": "object",
            "properties": {"tree": {"type": "object", "properties": {"child": {"$recursiveRef": "#"}}}}
        }),
        "$recursiveRef \"#\" has no fixed target" ; "recursive ref"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Mode": {"type": "string", "enum": ["fast"]}},
            "properties": {"mode": {"$ref": "#/$defs/Mode", "$id": "https://example.com/other"}}
        }),
        "$ref \"#/$defs/Mode\" is inside an embedded schema resource" ; "modern ref beside its own id"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "#/definitions/Outer",
            "definitions": {
                "Mode": {"type": "string", "enum": ["fast"]},
                "Outer": {"type": "object", "properties": {"x": {"$id": "inner.json", "properties": {"y": {"$ref": "#/definitions/Mode"}}}}}
            }
        }),
        "$ref \"#/definitions/Mode\" is inside an embedded schema resource" ; "legacy root ref to a target holding a resource"
    )]
    #[test_case::test_case(
        json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "#/definitions/Unused/properties/x",
            "definitions": {
                "Mode": {"type": "string", "enum": ["fast"]},
                "Unused": {"$id": "unused.json", "type": "object", "properties": {"x": {"$ref": "#/definitions/Mode"}}}
            }
        }),
        "$ref \"#/definitions/Mode\" is inside an embedded schema resource" ; "legacy root ref below a resource"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"x-ui": {"$dynamicRef": "#x"}}}),
        "$dynamicRef \"#x\" has no fixed target" ; "property named like metadata"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"w": {"$ref": "#/x-ui"}}, "x-ui": {"$dynamicRef": "#x"}}),
        "$dynamicRef \"#x\" has no fixed target" ; "ref to skipped metadata"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"w": {"$ref": "#/x-ui/widget"}}, "x-ui": {"widget": {"$dynamicRef": "#x"}}}),
        "$dynamicRef \"#x\" has no fixed target" ; "ref into skipped metadata"
    )]
    #[test_case::test_case(
        json!({
            "type": "object",
            "$defs": {"Mode": {"type": "string"}},
            "properties": {"w": {"$ref": "#/x-ui/widget"}},
            "x-ui": {"$id": "ui.json", "widget": {"$ref": "#/$defs/Mode"}}
        }),
        "$ref \"#/$defs/Mode\" is inside an embedded schema resource" ; "ref into skipped metadata holding a resource"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"w": {"$dynamicRef": "#x"}}}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref under properties"
    )]
    #[test_case::test_case(
        json!({"type": "array", "items": {"$dynamicRef": "#x"}}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref under items"
    )]
    #[test_case::test_case(
        json!({"anyOf": [{"type": "string"}, {"$dynamicRef": "#x"}]}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref under anyOf"
    )]
    #[test_case::test_case(
        json!({"oneOf": [{"type": "string"}, {"$dynamicRef": "#x"}]}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref under oneOf"
    )]
    #[test_case::test_case(
        json!({"type": "object", "allOf": [{"$dynamicRef": "#x"}]}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref under allOf"
    )]
    #[test_case::test_case(
        json!({"type": "object", "$defs": {"Unused": {"$dynamicRef": "#x"}}}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref in an unused definition"
    )]
    #[test_case::test_case(
        json!({"type": "object", "dependencies": {"a": {"properties": {"b": {"$dynamicRef": "#x"}}}}}),
        "$dynamicRef \"#x\" has no fixed target" ; "dynamic ref in a schema dependency"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"w": {"$ref": "#/dependencies/a/0"}}, "dependencies": {"a": [{"$dynamicRef": "#x"}]}}),
        "$dynamicRef \"#x\" has no fixed target" ; "ref into a property dependency list"
    )]
    fn rejects_refs_it_cannot_inline(schema: Value, error: &str) {
        let message = sanitize(&schema).unwrap_err().to_string();
        assert!(message.starts_with(error), "{message}");
    }

    #[test]
    fn skips_keywords_that_hold_no_schema() {
        let schema = json!({
            "type": "object",
            "x-ui": {"$dynamicRef": "#widget", "form": {"$id": "form.json", "$ref": "#/$defs/Mode"}},
            "properties": {"mode": {"type": "string", "x-ui": {"$recursiveRef": "#"}}},
            "dependencies": {"mode": ["other", {"$dynamicRef": "#widget"}]},
            "examples": [{"$dynamicRef": "#widget"}]
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "properties": {"mode": {"type": "string"}}})
        );
    }

    #[test]
    fn decodes_percent_escapes_in_refs() {
        let schema = json!({
            "type": "object",
            "properties": {
                "mode": {"$ref": "#/$defs/Mode%20Name"},
                "path": {"$ref": "#/$defs/a~1b%25"}
            },
            "$defs": {
                "Mode Name": {"type": "string", "enum": ["fast"]},
                "a/b%": {"type": "integer"}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["fast"]},
                    "path": {"type": "integer"}
                }
            })
        );
    }

    #[test]
    fn keeps_embedded_resources_without_refs() {
        let schema = json!({
            "type": "object",
            "properties": {"inner": {"$id": "https://example.com/inner", "type": "string", "default": {"$ref": "#"}}}
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "properties": {"inner": {"type": "string", "default": {"$ref": "#"}}}})
        );
    }

    #[test]
    fn keeps_draft_04_ids_that_open_no_resource() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "definitions": {"Mode": {"type": "string", "enum": ["fast"]}},
            "properties": {
                "anchored": {"id": "#anchor", "type": "object", "properties": {"mode": {"$ref": "#/definitions/Mode"}}},
                "id": {"type": "object", "properties": {"mode": {"$ref": "#/definitions/Mode"}}},
                "data": {
                    "type": "object",
                    "default": {"id": "https://example.com/data"},
                    "enum": [{"id": "https://example.com/data"}],
                    "properties": {"mode": {"$ref": "#/definitions/Mode"}}
                }
            }
        });
        let mode =
            json!({"type": "object", "properties": {"mode": {"type": "string", "enum": ["fast"]}}});
        let mut data = mode.clone();
        data["default"] = json!({"id": "https://example.com/data"});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "properties": {"anchored": mode, "id": mode, "data": data}})
        );
    }

    #[test]
    fn drops_dynamic_anchors_without_refs() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {"a": {"$recursiveAnchor": true, "type": "string"}}
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "properties": {"a": {"type": "string"}}})
        );
    }

    #[test_case::test_case(Some("http://json-schema.org/draft-04/schema#"), "$dynamicRef", false ; "draft-04 dynamic ref")]
    #[test_case::test_case(Some("http://json-schema.org/draft-04/schema#"), "$recursiveRef", false ; "draft-04 recursive ref")]
    #[test_case::test_case(Some("http://json-schema.org/draft-06/schema#"), "$dynamicRef", false ; "draft-06 dynamic ref")]
    #[test_case::test_case(Some("http://json-schema.org/draft-06/schema#"), "$recursiveRef", false ; "draft-06 recursive ref")]
    #[test_case::test_case(Some("http://json-schema.org/draft-07/schema#"), "$dynamicRef", false ; "draft-07 dynamic ref")]
    #[test_case::test_case(Some("http://json-schema.org/draft-07/schema#"), "$recursiveRef", false ; "draft-07 recursive ref")]
    #[test_case::test_case(Some("https://json-schema.org/draft-07/schema"), "$dynamicRef", false ; "draft-07 https without fragment")]
    #[test_case::test_case(Some("https://json-schema.org/draft-07/schema#"), "$dynamicRef", false ; "draft-07 https with fragment")]
    #[test_case::test_case(Some("http://json-schema.org/draft-07/schema"), "$dynamicRef", false ; "draft-07 http without fragment")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2019-09/schema"), "$dynamicRef", false ; "2019-09 dynamic ref")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2019-09/schema"), "$recursiveRef", true ; "2019-09 recursive ref")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2020-12/schema"), "$dynamicRef", true ; "2020-12 dynamic ref")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2020-12/schema"), "$recursiveRef", false ; "2020-12 recursive ref")]
    #[test_case::test_case(Some("http://json-schema.org/draft/2020-12/schema#"), "$recursiveRef", false ; "2020-12 http with fragment")]
    #[test_case::test_case(None, "$dynamicRef", true ; "no dialect dynamic ref")]
    #[test_case::test_case(None, "$recursiveRef", true ; "no dialect recursive ref")]
    #[test_case::test_case(Some("https://example.org/draft-07/schema"), "$dynamicRef", true ; "custom dialect dynamic ref")]
    #[test_case::test_case(Some("https://example.org/draft-07/schema"), "$recursiveRef", true ; "custom dialect recursive ref")]
    #[test_case::test_case(Some("https://json-schema.org/draft-07/schema/"), "$dynamicRef", true ; "near miss dialect dynamic ref")]
    fn rejects_dynamic_keywords_only_in_their_dialect(
        dialect: Option<&str>,
        key: &str,
        rejects: bool,
    ) {
        let mut schema = json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"]
        });
        schema["properties"]["name"][key] = json!("#unused");
        if let Some(dialect) = dialect {
            schema["$schema"] = json!(dialect);
        }
        match sanitize(&schema) {
            Ok(cleaned) => {
                assert!(!rejects, "{schema} should be refused");
                assert_eq!(
                    cleaned,
                    json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]})
                );
            }
            Err(error) => {
                assert!(rejects, "{schema} failed: {error}");
                let message = error.to_string();
                assert!(
                    message.starts_with(&format!("{key} \"#unused\" has no fixed target")),
                    "{message}"
                );
            }
        }
    }

    #[test]
    fn reads_dynamic_keywords_in_each_nodes_dialect() {
        let draft_07 = "http://json-schema.org/draft-07/schema#";
        let draft_2019 = "https://json-schema.org/draft/2019-09/schema";
        let draft_2020 = "https://json-schema.org/draft/2020-12/schema";
        let dropped = |root: &str, inner: &str, key: &str| {
            sanitize(&json!({
                "$schema": root,
                "type": "object",
                "properties": {"inner": {"$schema": inner, "type": "string", (key): "#x"}}
            }))
        };
        assert_eq!(
            dropped(draft_2020, draft_07, "$dynamicRef").unwrap(),
            json!({"type": "object", "properties": {"inner": {"type": "string"}}})
        );
        assert_eq!(
            dropped(draft_2019, draft_2020, "$recursiveRef").unwrap(),
            json!({"type": "object", "properties": {"inner": {"type": "string"}}})
        );
        for (root, inner, key) in [
            (draft_07, draft_2020, "$dynamicRef"),
            (draft_2020, draft_2019, "$recursiveRef"),
            (
                draft_07,
                "https://example.org/draft-07/schema",
                "$dynamicRef",
            ),
        ] {
            let message = dropped(root, inner, key).unwrap_err().to_string();
            assert!(
                message.starts_with(&format!("{key} \"#x\" has no fixed target")),
                "{message}"
            );
        }

        // A target below an ignored root `$ref`, which only `inline` checks,
        // in its own dialect.
        let pointed = |root: &str, target: Value| {
            sanitize(
                &json!({"$schema": root, "$ref": "#/definitions/Name", "definitions": {"Name": target}}),
            )
        };
        assert_eq!(
            pointed(draft_07, json!({"type": "string", "$dynamicRef": "#x"})).unwrap(),
            json!({"type": "string"})
        );
        for (root, target) in [
            (
                draft_07,
                json!({"$schema": draft_2020, "type": "string", "$dynamicRef": "#x"}),
            ),
            (
                "https://example.org/draft-07/schema",
                json!({"type": "string", "$dynamicRef": "#x"}),
            ),
        ] {
            let message = pointed(root, target).unwrap_err().to_string();
            assert!(
                message.starts_with("$dynamicRef \"#x\" has no fixed target"),
                "{message}"
            );
        }
    }

    #[test]
    fn rejects_dynamic_keywords_beside_refs_in_unrecognized_dialects() {
        let schema = |dialect: &str| {
            json!({
                "$schema": dialect,
                "type": "object",
                "definitions": {"Mode": {"type": "string", "enum": ["fast", "slow"]}},
                "properties": {"mode": {"$ref": "#/definitions/Mode", "$dynamicRef": "#unused"}}
            })
        };
        let message = sanitize(&schema("https://example.org/draft-07/schema"))
            .unwrap_err()
            .to_string();
        assert!(
            message.starts_with("$dynamicRef \"#unused\" has no fixed target"),
            "{message}"
        );
        assert_eq!(
            sanitize(&schema("http://json-schema.org/draft-07/schema#")).unwrap(),
            json!({"type": "object", "properties": {"mode": {"type": "string", "enum": ["fast", "slow"]}}})
        );
    }

    #[test_case::test_case(Some("https://json-schema.org/draft/2019-09/schema"), "prefixItems", json!([{"$recursiveRef": "#"}]), None ; "2019-09 ignores prefix items")]
    #[test_case::test_case(Some("http://json-schema.org/draft-07/schema#"), "prefixItems", json!([{"$id": "inner.json", "properties": {"a": {"$ref": "#/definitions/Mode"}}}]), None ; "draft-07 ignores prefix items")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2020-12/schema"), "prefixItems", json!([{"$dynamicRef": "#x"}]), Some("$dynamicRef \"#x\"") ; "2020-12 walks prefix items")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2020-12/schema"), "additionalItems", json!({"$dynamicRef": "#x"}), None ; "2020-12 ignores additional items")]
    #[test_case::test_case(Some("https://json-schema.org/draft/2019-09/schema"), "additionalItems", json!({"$recursiveRef": "#"}), Some("$recursiveRef \"#\"") ; "2019-09 walks additional items")]
    #[test_case::test_case(None, "prefixItems", json!([{"$dynamicRef": "#x"}]), Some("$dynamicRef \"#x\"") ; "no dialect walks prefix items")]
    #[test_case::test_case(None, "additionalItems", json!({"$dynamicRef": "#x"}), Some("$dynamicRef \"#x\"") ; "no dialect walks additional items")]
    #[test_case::test_case(Some("https://example.org/draft/2019-09/schema"), "prefixItems", json!([{"$recursiveRef": "#"}]), Some("$recursiveRef \"#\"") ; "custom dialect walks prefix items")]
    #[test_case::test_case(Some("https://example.org/draft/2020-12/schema"), "additionalItems", json!({"$dynamicRef": "#x"}), Some("$dynamicRef \"#x\"") ; "custom dialect walks additional items")]
    fn walks_array_keywords_only_in_their_dialect(
        dialect: Option<&str>,
        key: &str,
        value: Value,
        rejects: Option<&str>,
    ) {
        let mut schema = json!({
            "type": "array",
            "items": {"type": "string"},
            "definitions": {"Mode": {"type": "string"}}
        });
        schema[key] = value;
        if let Some(dialect) = dialect {
            schema["$schema"] = json!(dialect);
        }
        match (sanitize(&schema), rejects) {
            (Ok(cleaned), None) => {
                assert_eq!(
                    cleaned,
                    json!({"type": "array", "items": {"type": "string"}})
                );
            }
            (Err(error), Some(prefix)) => {
                let message = error.to_string();
                assert!(message.starts_with(prefix), "{message}");
            }
            (result, _) => panic!("{schema}: unexpected {result:?}"),
        }
    }

    #[test]
    fn reads_array_keywords_in_each_nodes_dialect() {
        let draft_2019 = "https://json-schema.org/draft/2019-09/schema";
        let draft_2020 = "https://json-schema.org/draft/2020-12/schema";
        let nested = |root: &str, inner: &str, key: &str, value: Value| {
            let mut tags = json!({"$schema": inner, "type": "array", "items": {"type": "string"}});
            tags[key] = value;
            sanitize(&json!({"$schema": root, "type": "object", "properties": {"tags": tags}}))
        };
        let tags = json!({"type": "object", "properties": {"tags": {"type": "array", "items": {"type": "string"}}}});
        assert_eq!(
            nested(
                draft_2020,
                draft_2019,
                "prefixItems",
                json!([{"$recursiveRef": "#"}])
            )
            .unwrap(),
            tags
        );
        assert_eq!(
            nested(
                draft_2019,
                draft_2020,
                "additionalItems",
                json!({"$dynamicRef": "#x"})
            )
            .unwrap(),
            tags
        );
        for (root, inner, key, value, prefix) in [
            (
                draft_2019,
                draft_2020,
                "prefixItems",
                json!([{"$dynamicRef": "#x"}]),
                "$dynamicRef \"#x\"",
            ),
            (
                draft_2020,
                draft_2019,
                "additionalItems",
                json!({"$recursiveRef": "#"}),
                "$recursiveRef \"#\"",
            ),
        ] {
            let message = nested(root, inner, key, value).unwrap_err().to_string();
            assert!(message.starts_with(prefix), "{message}");
        }

        // A `$ref` into a keyword the dialect ignores still checks what it reaches.
        for (dialect, key, value, pointer, prefix) in [
            (
                draft_2019,
                "prefixItems",
                json!([{"$recursiveRef": "#"}]),
                "#/properties/tags/prefixItems/0",
                "$recursiveRef \"#\"",
            ),
            (
                draft_2020,
                "additionalItems",
                json!({"$dynamicRef": "#x"}),
                "#/properties/tags/additionalItems",
                "$dynamicRef \"#x\"",
            ),
        ] {
            let mut tags = json!({"type": "array", "items": {"type": "string"}});
            tags[key] = value;
            let schema = json!({
                "$schema": dialect,
                "type": "object",
                "properties": {"tags": tags, "first": {"$ref": pointer}}
            });
            let message = sanitize(&schema).unwrap_err().to_string();
            assert!(message.starts_with(prefix), "{message}");
        }
    }

    #[test_case::test_case("http://json-schema.org/draft-04/schema#", "id", true ; "draft-04 id")]
    #[test_case::test_case("http://json-schema.org/draft-04/schema#", "$id", false ; "draft-04 dollar id")]
    #[test_case::test_case("http://json-schema.org/draft-06/schema#", "$id", true ; "draft-06 dollar id")]
    #[test_case::test_case("http://json-schema.org/draft-06/schema#", "id", false ; "draft-06 id")]
    #[test_case::test_case("http://json-schema.org/draft-07/schema#", "$id", true ; "draft-07 dollar id")]
    #[test_case::test_case("http://json-schema.org/draft-07/schema#", "id", false ; "draft-07 id")]
    #[test_case::test_case("https://json-schema.org/draft/2020-12/schema", "$id", true ; "2020-12 dollar id")]
    #[test_case::test_case("https://json-schema.org/draft/2020-12/schema", "id", false ; "2020-12 id")]
    fn reads_only_its_dialects_id_keyword(dialect: &str, key: &str, opens: bool) {
        // The id sits on an ancestor of the `$ref`, not beside it.
        let mode = json!({"type": "string", "enum": ["fast", "slow"]});
        let mut holder =
            json!({"type": "object", "properties": {"mode": {"$ref": "#/definitions/Mode"}}});
        holder[key] = json!("inner.json");
        let nested = json!({
            "$schema": dialect,
            "type": "object",
            "properties": {"inner": holder},
            "definitions": {"Mode": mode}
        });
        // A root pointer below the id, which only `context_at` sees for legacy
        // `$ref` dialects.
        let pointed = json!({
            "$schema": dialect,
            "$ref": "#/definitions/Outer/properties/mode",
            "definitions": {"Mode": mode, "Outer": holder}
        });
        let resolved = [
            json!({"type": "object", "properties": {"inner": {"type": "object", "properties": {"mode": mode}}}}),
            mode.clone(),
        ];
        for (schema, expected) in [nested, pointed].iter().zip(resolved) {
            match sanitize(schema) {
                Ok(cleaned) => {
                    assert!(!opens, "{schema} should be refused");
                    assert_eq!(cleaned, expected);
                }
                Err(error) => {
                    assert!(opens, "{schema} failed: {error}");
                    let message = error.to_string();
                    assert!(
                        message.starts_with(
                            "$ref \"#/definitions/Mode\" is inside an embedded schema resource"
                        ),
                        "{message}"
                    );
                }
            }
        }
    }

    #[test]
    fn reads_id_as_a_resource_only_before_draft_06() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "$defs": {"Mode": {"type": "string", "enum": ["fast"]}},
            "properties": {"inner": {"id": "not-a-resource", "type": "object", "properties": {"mode": {"$ref": "#/$defs/Mode"}}}}
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {"inner": {"type": "object", "properties": {"mode": {"type": "string", "enum": ["fast"]}}}}
            })
        );
    }

    #[test]
    fn rejects_refs_nested_past_the_depth_limit() {
        let defs: Map<String, Value> = (0..=MAX_REF_DEPTH)
            .map(|level| {
                let next = json!({"type": "object", "properties": {"next": {"$ref": format!("#/$defs/L{}", level + 1)}}});
                let schema = if level == MAX_REF_DEPTH { json!({"type": "string"}) } else { next };
                (format!("L{level}"), schema)
            })
            .collect();
        let mut schema = json!({"$ref": "#/$defs/L0", "$defs": defs});
        let message = sanitize(&schema).unwrap_err().to_string();
        assert!(
            message.contains(&format!("nests more than {MAX_REF_DEPTH}")),
            "{message}"
        );

        schema["$ref"] = json!("#/$defs/L1");
        assert!(sanitize(&schema).is_ok());
    }

    #[test]
    fn rejects_schemas_that_expand_past_the_size_limit() {
        let wide: Map<String, Value> = (0..100)
            .map(|index| (format!("p{index}"), json!({"$ref": "#/$defs/Wide"})))
            .collect();
        let leaves: Map<String, Value> = (0..100)
            .map(|index| (format!("p{index}"), json!({"type": "string"})))
            .collect();
        let schema = json!({
            "type": "object",
            "properties": wide,
            "$defs": {"Wide": {"type": "object", "properties": leaves}}
        });
        let message = sanitize(&schema).unwrap_err().to_string();
        assert!(
            message.contains(&format!("more than {MAX_EXPANDED_NODES} schema nodes")),
            "{message}"
        );
    }

    #[test]
    fn counts_split_type_list_branches_toward_the_size_limit() {
        // Each level copies the expanded level below once per listed type.
        let mut schema = json!({"type": "string"});
        for _ in 0..14 {
            schema = json!({
                "type": ["object", "string"],
                "anyOf": [{"properties": {"child": schema}}]
            });
        }
        let message = sanitize(&json!({"type": "object", "properties": {"p": schema}}))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains(&format!("more than {MAX_EXPANDED_NODES} schema nodes")),
            "{message}"
        );
    }

    /// The bytes `sanitize` charges for `schema`, with no byte limit.
    fn spent(schema: &Value) -> usize {
        let dialect = Dialect::of(schema).unwrap_or_default();
        let mut cleaner = Cleaner {
            root: schema,
            root_dialect: dialect,
            dialect,
            stack: Vec::new(),
            checked: Vec::new(),
            budget: Budget::new(usize::MAX),
        };
        cleaner.clean(schema).unwrap();
        cleaner.budget.bytes
    }

    fn byte_error(max_bytes: usize) -> String {
        format!("parameters copy more than {max_bytes} bytes of schema data after inlining $refs")
    }

    const BIG: usize = 4096;

    fn big() -> String {
        "x".repeat(BIG)
    }

    /// `copies` properties, each `$ref`ing `Def`.
    fn refs_to(def: Value, copies: usize) -> Value {
        let properties: Map<String, Value> = (0..copies)
            .map(|index| (format!("p{index}"), json!({"$ref": "#/$defs/Def"})))
            .collect();
        json!({"type": "object", "properties": properties, "$defs": {"Def": def}})
    }

    fn kept_description(copies: usize) -> Value {
        let properties: Map<String, Value> = (0..copies)
            .map(|index| {
                (
                    format!("p{index}"),
                    json!({"type": "string", "description": big()}),
                )
            })
            .collect();
        json!({"type": "object", "properties": properties})
    }

    fn repeated_ref(copies: usize) -> Value {
        refs_to(json!({"type": "string", "description": big()}), copies)
    }

    fn nested_default(copies: usize) -> Value {
        refs_to(
            json!({"type": "object", "default": {"a": {"b": [big(), 1, null]}}}),
            copies,
        )
    }

    fn big_enum(copies: usize) -> Value {
        let values: Vec<Value> = (0..BIG / 8)
            .map(|index| json!(format!("v{index:06}")))
            .collect();
        refs_to(json!({"type": "string", "enum": values}), copies)
    }

    fn all_of_rest(copies: usize) -> Value {
        refs_to(
            json!({"description": big(), "allOf": [{"type": "string"}]}),
            copies,
        )
    }

    fn ref_siblings(copies: usize) -> Value {
        let properties: Map<String, Value> = (0..copies)
            .map(|index| {
                (
                    format!("p{index}"),
                    json!({"$ref": "#/$defs/Def", "description": big()}),
                )
            })
            .collect();
        json!({"type": "object", "properties": properties, "$defs": {"Def": {"type": "string"}}})
    }

    fn split_array_branch(copies: usize) -> Value {
        refs_to(
            json!({"type": ["string", "array"], "items": {"type": "string", "description": big()}}),
            copies,
        )
    }

    fn split_any_of_branch(copies: usize) -> Value {
        refs_to(
            json!({"type": ["string", "integer"], "anyOf": [{"description": big()}]}),
            copies,
        )
    }

    fn string_const(copies: usize) -> Value {
        refs_to(json!({"type": "string", "const": big()}), copies)
    }

    fn property_name(copies: usize) -> Value {
        refs_to(
            json!({"type": "object", "properties": {(big()): {"type": "string"}}}),
            copies,
        )
    }

    fn ref_text(copies: usize) -> Value {
        let name = big();
        let properties: Map<String, Value> = (0..copies)
            .map(|index| {
                (
                    format!("p{index}"),
                    json!({"$ref": format!("#/$defs/{name}")}),
                )
            })
            .collect();
        json!({"type": "object", "properties": properties, "$defs": {(name): {"type": "string"}}})
    }

    // `copies`: how many times the rewrite copies the big value for each `$ref`
    // or property, temporary copies included.
    #[test_case::test_case(kept_description, 1 ; "kept description")]
    #[test_case::test_case(repeated_ref, 1 ; "repeated ref")]
    #[test_case::test_case(nested_default, 1 ; "nested default data")]
    #[test_case::test_case(big_enum, 1 ; "enum")]
    #[test_case::test_case(all_of_rest, 2 ; "allOf rest and its clean copy")]
    #[test_case::test_case(ref_siblings, 2 ; "ref siblings and their clean copy")]
    #[test_case::test_case(split_array_branch, 2 ; "split array branch and its clean copy")]
    #[test_case::test_case(split_any_of_branch, 3 ; "anyOf branch and its copy per listed type")]
    #[test_case::test_case(string_const, 1 ; "string const")]
    #[test_case::test_case(property_name, 1 ; "property name")]
    #[test_case::test_case(ref_text, 1 ; "ref text")]
    fn charges_every_copy_toward_the_byte_budget(build: fn(usize) -> Value, copies: usize) {
        // Each extra `$ref` or property pays for every copy of the big value,
        // plus a little for the small values around it.
        let once = spent(&build(1));
        let twice = spent(&build(2));
        let thrice = spent(&build(3));
        let each = twice - once;
        assert!(once >= copies * BIG, "{once}");
        assert!(
            (copies * BIG..(copies + 1) * BIG).contains(&each),
            "{once} then {twice}"
        );
        assert_eq!(thrice - twice, each);

        // The limit holds exactly at what the rewrite copies.
        let schema = build(3);
        let expected = sanitize(&schema).unwrap();
        assert_eq!(sanitize_within(&schema, thrice).unwrap(), expected);
        assert_eq!(sanitize_within(&schema, thrice + 1).unwrap(), expected);
        assert_eq!(
            sanitize_within(&schema, thrice - 1)
                .unwrap_err()
                .to_string(),
            byte_error(thrice - 1)
        );
        // Two copies fit where three don't.
        assert!(sanitize_within(&build(2), thrice - 1).is_ok());
    }

    #[test]
    fn charges_each_type_a_split_branch_takes() {
        // Each empty branch splits into one per listed type, copying the type
        // into each: 2 × ((8 + "string") + (8 + "integer")) = 58 bytes.
        let options = || vec![json!({}), json!({})];
        let types = [json!("string"), json!("integer")];
        assert_eq!(
            restrict_to_types(options(), &types, &mut Budget::new(57))
                .unwrap_err()
                .to_string(),
            byte_error(57)
        );
        let mut budget = Budget::new(58);
        assert_eq!(
            restrict_to_types(options(), &types, &mut budget).unwrap(),
            vec![
                json!({"type": "string"}),
                json!({"type": "integer"}),
                json!({"type": "string"}),
                json!({"type": "integer"}),
            ]
        );
        assert_eq!(budget.bytes, 58);
    }

    #[test]
    fn rejects_refs_that_copy_past_the_byte_budget() {
        // Codex's case, scaled down: a few nodes, each copying one large description.
        let budget = 64 * 1024;
        let description = "d".repeat(30 * 1024);
        let schema = |copies| {
            refs_to(
                json!({"type": "string", "description": description}),
                copies,
            )
        };
        assert!(sanitize_within(&schema(1), budget).is_ok());
        assert!(sanitize_within(&schema(2), budget).is_ok());
        assert_eq!(
            sanitize_within(&schema(3), budget).unwrap_err().to_string(),
            byte_error(budget)
        );
    }

    #[test]
    fn measures_values_as_the_budget_counts_them() {
        assert_eq!(copy_size(&json!(null), usize::MAX), Some(VALUE_BYTES));
        assert_eq!(copy_size(&json!("abc"), usize::MAX), Some(VALUE_BYTES + 3));
        assert_eq!(copy_size(&json!(-12.5), usize::MAX), Some(VALUE_BYTES + 5));
        assert_eq!(
            copy_size(&json!({"ab": [1, null]}), usize::MAX),
            Some(VALUE_BYTES + 2 + VALUE_BYTES + (VALUE_BYTES + 1) + VALUE_BYTES)
        );
        // It stops once the value passes the limit.
        let value = json!(["abc", "de"]);
        let size = 3 * VALUE_BYTES + 5;
        assert_eq!(copy_size(&value, size), Some(size));
        assert_eq!(copy_size(&value, size - 1), None);
        assert_eq!(copy_size(&json!("abc"), 0), None);
    }

    #[test]
    fn adds_bytes_without_overflowing() {
        let mut budget = Budget::new(usize::MAX);
        budget.bytes(usize::MAX - 1).unwrap();
        assert_eq!(
            budget.bytes(2).unwrap_err().to_string(),
            byte_error(usize::MAX)
        );
        budget.bytes(1).unwrap();
        assert!(budget.copy(&json!(null)).is_err());

        let mut budget = Budget::new(10);
        assert!(budget.copy(&json!("ab")).is_ok());
        assert_eq!(
            budget.copy(&json!(null)).unwrap_err().to_string(),
            byte_error(10)
        );
        assert_eq!(budget.bytes, 10);
    }

    #[test]
    fn rewrites_type_lists() {
        let schema = json!({
            "type": "object",
            "properties": {
                "a": {"type": ["integer", "null"], "minimum": 0},
                "b": {"type": ["string", "integer"]},
                "c": {"type": ["null"]}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "integer", "nullable": true, "minimum": 0},
                    "b": {"anyOf": [{"type": "string"}, {"type": "integer"}]},
                    "c": {"type": "null", "nullable": true}
                }
            })
        );
    }

    #[test]
    fn keeps_ref_fields_when_merging_siblings() {
        let schema = json!({
            "type": "object",
            "$ref": "#/$defs/Args",
            "$defs": {
                "Args": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
            },
            "properties": {},
            "required": []
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]})
        );

        let schema = json!({
            "$ref": "#/$defs/Args",
            "$defs": {
                "Args": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
            },
            "properties": {"mode": {"type": "string", "$comment": "c"}},
            "required": ["mode", "path"]
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {"path": {"type": "string"}, "mode": {"type": "string"}},
                "required": ["path", "mode"]
            })
        );
    }

    #[test]
    fn keeps_sibling_constraints_on_refs() {
        let schema = json!({
            "type": "object",
            "properties": {
                "locked": {"$ref": "#/$defs/Mode", "enum": ["safe"]},
                "short": {"$ref": "#/$defs/Name", "maxLength": 8, "minLength": 1},
                "loose": {"$ref": "#/$defs/Name", "maxLength": 64}
            },
            "$defs": {
                "Mode": {"type": "string", "enum": ["safe", "fast"]},
                "Name": {"type": "string", "minLength": 2, "maxLength": 32}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "locked": {"type": "string", "enum": ["safe"]},
                    "short": {"type": "string", "minLength": 2, "maxLength": 8},
                    "loose": {"type": "string", "minLength": 2, "maxLength": 32}
                }
            })
        );
    }

    #[test]
    fn ignores_ref_siblings_before_draft_2019_09() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "locked": {"$ref": "#/definitions/Mode", "enum": ["safe"], "description": "mode"},
                "count": {"$ref": "#/definitions/N", "type": "integer"}
            },
            "definitions": {
                "Mode": {"type": "string", "enum": ["safe", "fast"]},
                "N": {"type": "string"}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "locked": {"type": "string", "enum": ["safe", "fast"], "description": "mode"},
                    "count": {"type": "string"}
                }
            })
        );
    }

    #[test]
    fn ignores_const_before_draft_06() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "properties": {"fixed": {"type": "string", "const": "x"}}
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "properties": {"fixed": {"type": "string"}}})
        );
    }

    #[test]
    fn follows_embedded_resource_dialects() {
        let old = "http://json-schema.org/draft-04/schema#";
        let schema = json!({
            "type": "object",
            "properties": {
                "fixed": {"type": "string", "const": "a"},
                "inner": {"$schema": old, "type": "object", "properties": {"fixed": {"type": "string", "const": "b"}}},
                "whole": {"$ref": "#/$defs/Old"},
                "part": {"$ref": "#/$defs/Old/properties/fixed"}
            },
            "$defs": {"Old": {"$schema": old, "type": "object", "properties": {"fixed": {"type": "string", "const": "c"}}}}
        });
        let old_object = json!({"type": "object", "properties": {"fixed": {"type": "string"}}});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "fixed": {"type": "string", "enum": ["a"]},
                    "inner": old_object,
                    "whole": old_object,
                    "part": {"type": "string"}
                }
            })
        );

        let schema = json!({
            "$schema": old,
            "type": "object",
            "properties": {
                "fixed": {"type": "string", "const": "a"},
                "new": {"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string", "const": "b"}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {"fixed": {"type": "string"}, "new": {"type": "string", "enum": ["b"]}}
            })
        );
    }

    #[test]
    fn keeps_type_lists_beside_any_of() {
        let schema = json!({
            "type": "object",
            "properties": {
                "narrowed": {"type": ["string", "integer"], "anyOf": [{"type": "string"}, {"type": "boolean"}]},
                "split": {"type": ["integer", "string"], "oneOf": [{"type": "number", "minimum": 0}, {"minLength": 1}]},
                "enum": {"type": ["integer", "string"], "anyOf": [{"enum": ["a"]}, {"type": "integer"}]},
                "null_dropped": {"type": ["string", "integer"], "anyOf": [{"type": ["string", "null"]}, {"type": "null"}]},
                "null_kept": {"type": ["string", "integer", "null"], "anyOf": [{"type": ["string", "null"]}, {"minimum": 1}]},
                "enum_excludes_null": {"type": ["string", "integer", "null"], "anyOf": [{"enum": ["a"]}, {"type": "integer"}]},
                "enum_lists_null": {"type": ["string", "integer", "null"], "anyOf": [{"enum": ["a", null]}, {"type": "boolean"}]}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "narrowed": {"anyOf": [{"type": "string"}]},
                    "split": {"anyOf": [
                        {"type": "integer", "minimum": 0},
                        {"type": "integer", "minLength": 1},
                        {"type": "string", "minLength": 1}
                    ]},
                    "enum": {"anyOf": [{"type": "string", "enum": ["a"]}, {"type": "integer"}]},
                    "null_dropped": {"anyOf": [{"type": "string"}]},
                    "null_kept": {"anyOf": [
                        {"type": "string", "nullable": true},
                        {"type": "string", "minimum": 1, "nullable": true},
                        {"type": "integer", "minimum": 1, "nullable": true}
                    ]},
                    "enum_excludes_null": {"anyOf": [{"type": "string", "enum": ["a"]}, {"type": "integer"}]},
                    // An enum holding null is dropped (Gemini enums hold strings
                    // only), so its branch splits as untyped and keeps null.
                    "enum_lists_null": {"anyOf": [
                        {"type": "string", "nullable": true},
                        {"type": "integer", "nullable": true}
                    ]}
                }
            })
        );
    }

    #[test_case::test_case(
        json!({"type": ["string", "integer"], "anyOf": [{"type": "boolean"}]}),
        "\"type\" and \"anyOf\" share no type" ; "no shared type"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "integer"], "anyOf": [{"anyOf": [{"type": "string"}]}]}),
        "a type list next to an anyOf with an untyped nested anyOf" ; "nested anyOf"
    )]
    fn rejects_type_lists_beside_any_of_they_cannot_keep(schema: Value, error: &str) {
        let message = sanitize(&schema).unwrap_err().to_string();
        assert!(message.starts_with(error), "{message}");
    }

    #[test_case::test_case(
        json!({"$ref": "#/$defs/Mode", "enum": ["slow"], "$defs": {"Mode": {"type": "string", "enum": ["safe", "fast"]}}}),
        "a $ref and its sibling keywords conflict on \"enum\"" ; "disjoint enums"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Mode", "type": "integer", "$defs": {"Mode": {"type": "string"}}}),
        "a $ref and its sibling keywords conflict on \"type\"" ; "types"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["boolean", "string"], "$defs": {"Id": {"type": ["string", "integer"]}}}),
        "a $ref and its sibling keywords conflict on \"anyOf\"" ; "type lists that share only some types"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Ids", "type": ["integer", "array"], "items": {"type": "integer"},
            "$defs": {"Ids": {"type": ["array", "integer"], "items": {"type": "string"}}}}),
        "a $ref and its sibling keywords conflict on \"anyOf\"" ; "reordered type lists with different items"
    )]
    fn rejects_ref_siblings_that_conflict(schema: Value, error: &str) {
        let message = sanitize(&schema).unwrap_err().to_string();
        assert!(message.starts_with(error), "{message}");
    }

    #[test]
    fn gives_array_branches_of_type_lists_their_items() {
        let schema = json!({
            "type": "object",
            "properties": {
                "one": {"type": ["string", "array"], "items": {"type": "integer", "$comment": "c"}, "minItems": 1},
                "bare": {"type": ["array", "string", "null"]}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "one": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "integer"}, "minItems": 1}]},
                    "bare": {"anyOf": [{"type": "array", "items": {}}, {"type": "string"}], "nullable": true}
                }
            })
        );
    }

    #[test]
    fn keeps_referenced_items_over_filled_sibling_items() {
        let schema = json!({
            "$ref": "#/$defs/List",
            "type": "array",
            "description": "outer",
            "$defs": {"List": {"type": "array", "items": {"type": "string"}, "description": "inner"}}
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "array", "items": {"type": "string"}, "description": "outer"})
        );
    }

    #[test]
    fn converts_keywords_gemini_lacks() {
        let schema = json!({
            "type": "object",
            "properties": {
                "one": {"oneOf": [{"type": "string"}, {"type": "array"}]},
                "both": {"anyOf": [{"type": "string"}], "oneOf": [{"type": "integer"}]},
                "fixed": {"type": "string", "const": "x"},
                "fixed_n": {"type": "integer", "const": 3},
                "neg": {"type": "string", "not": {"enum": ["a"]}},
                "open": {"type": "object", "additionalProperties": {"type": "string"}}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "one": {"anyOf": [{"type": "string"}, {"type": "array", "items": {}}]},
                    "both": {"anyOf": [{"type": "string"}]},
                    "fixed": {"type": "string", "enum": ["x"]},
                    "fixed_n": {"type": "integer"},
                    "neg": {"type": "string"},
                    "open": {"type": "object"}
                }
            })
        );
    }

    #[test]
    fn merges_all_of_entries() {
        let schema = json!({
            "type": "object",
            "description": "outer",
            "allOf": [
                {"$ref": "#/$defs/Base"},
                {"properties": {"b": {"type": "integer", "minimum": 0}, "a": {"description": "a"}}, "required": ["b"]},
                {"type": "object", "description": "ignored"}
            ],
            "$defs": {"Base": {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}}
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "description": "outer",
                "properties": {"a": {"type": "string", "description": "a"}, "b": {"type": "integer", "minimum": 0}},
                "required": ["a", "b"]
            })
        );
    }

    #[test]
    fn intersects_all_of_enums_and_bounds() {
        let schema = json!({"allOf": [
            {"type": "integer", "minimum": 0, "maximum": 10},
            {"minimum": 5, "maximum": 20}
        ]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "integer", "minimum": 5, "maximum": 10})
        );
        let schema = json!({"allOf": [
            {"type": "string", "enum": ["a", "b", "c"]},
            {"enum": ["c", "a"]}
        ]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "string", "enum": ["a", "c"]})
        );
    }

    #[test]
    fn merges_all_of_required_in_first_seen_order() {
        let schema = json!({"allOf": [
            {"type": "object", "required": ["b", "a"]},
            {"required": ["a", "c", "c", "b", "d"]}
        ]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "object", "required": ["b", "a", "c", "d"]})
        );
    }

    #[test]
    fn intersects_reordered_enums_keeping_order_and_repeats() {
        let schema = json!({"allOf": [
            {"type": "string", "enum": ["b", "a", "b", "d", "c", "a"]},
            {"enum": ["e", "a", "c", "b", "c"]}
        ]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "string", "enum": ["b", "a", "b", "c", "a"]})
        );
    }

    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["string", "integer"], "$defs": {"Id": {"type": ["string", "integer", "null"]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "ref allows null, sibling type list does not"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["string", "integer", "null"], "$defs": {"Id": {"type": ["string", "integer"]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "sibling type list allows null, ref does not"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Name", "type": "string", "$defs": {"Name": {"type": ["string", "null"]}}}),
        json!({"type": "string"}) ; "ref allows null, sibling type does not"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Name", "type": ["string", "null"], "$defs": {"Name": {"type": "string"}}}),
        json!({"type": "string"}) ; "sibling allows null, ref type does not"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Name", "enum": ["a"], "$defs": {"Name": {"type": ["string", "null"]}}}),
        json!({"type": "string", "enum": ["a"]}) ; "sibling string enum leaves null out"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Name", "description": "d", "$defs": {"Name": {"type": ["string", "null"]}}}),
        json!({"type": "string", "nullable": true, "description": "d"}) ; "sibling description keeps the ref nullable"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Name", "description": "d", "$defs": {"Name": {"type": "string"}}}),
        json!({"type": "string", "description": "d"}) ; "sibling description keeps the ref non-null"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Open", "type": ["string", "null"], "$defs": {"Open": {}}}),
        json!({"type": "string", "nullable": true}) ; "open ref keeps the sibling nullable"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["string", "integer", "null"], "$defs": {"Id": {"type": ["string", "integer", "null"]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}], "nullable": true}) ; "ref and sibling both allow null"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "integer", "null"]}, {"type": ["string", "integer"]}]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "allOf nullable entry first"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "integer"]}, {"type": ["string", "integer", "null"]}]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "allOf nullable entry last"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "null"], "allOf": [{"type": "string"}]}),
        json!({"type": "string"}) ; "allOf entry narrows a nullable outer type"
    )]
    #[test_case::test_case(
        json!({"type": "string", "allOf": [{"type": ["string", "null"]}]}),
        json!({"type": "string"}) ; "allOf nullable entry under a non-null outer type"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "null"]}, {"description": "d"}]}),
        json!({"type": "string", "nullable": true, "description": "d"}) ; "allOf description after a nullable entry"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"description": "d"}, {"type": ["string", "null"]}]}),
        json!({"type": "string", "nullable": true, "description": "d"}) ; "allOf description before a nullable entry"
    )]
    #[test_case::test_case(
        json!({"allOf": [{}, {"type": ["string", "null"]}]}),
        json!({"type": "string", "nullable": true}) ; "allOf open entry before a nullable entry"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "null"]}, {"type": ["string", "null"]}]}),
        json!({"type": "string", "nullable": true}) ; "allOf entries both allow null"
    )]
    #[test_case::test_case(
        json!({"type": "object", "allOf": [
            {"properties": {"a": {"type": ["string", "null"]}}},
            {"properties": {"a": {"type": "string"}}}
        ]}),
        json!({"type": "object", "properties": {"a": {"type": "string"}}}) ; "allOf property types"
    )]
    fn allows_null_only_where_both_sides_do(schema: Value, expected: Value) {
        assert_eq!(sanitize(&schema).unwrap(), expected);
    }

    #[test_case::test_case(
        json!({"allOf": [{"type": "number"}, {"type": "integer"}]}),
        json!({"type": "integer"}) ; "allOf number then integer"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": "integer"}, {"type": "number"}]}),
        json!({"type": "integer"}) ; "allOf integer then number"
    )]
    #[test_case::test_case(
        json!({"type": "number", "minimum": 0, "allOf": [{"type": "integer", "maximum": 9}]}),
        json!({"type": "integer", "minimum": 0, "maximum": 9}) ; "allOf integer entry under an outer number"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Count", "type": "integer", "$defs": {"Count": {"type": "number"}}}),
        json!({"type": "integer"}) ; "ref to a number with a sibling integer"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Count", "type": "number", "$defs": {"Count": {"type": "integer"}}}),
        json!({"type": "integer"}) ; "ref to an integer with a sibling number"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Count", "type": ["integer", "null"], "$defs": {"Count": {"type": ["number", "null"]}}}),
        json!({"type": "integer", "nullable": true}) ; "nullable ref to a number with a nullable sibling integer"
    )]
    fn narrows_number_beside_integer(schema: Value, expected: Value) {
        assert_eq!(sanitize(&schema).unwrap(), expected);
    }

    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["integer", "string"], "$defs": {"Id": {"type": ["string", "integer"]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "ref sibling type list in another order"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["string", "integer"], "$defs": {"Id": {"type": ["integer", "string"]}}}),
        json!({"anyOf": [{"type": "integer"}, {"type": "string"}]}) ; "ref target type list in another order"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "integer"]}, {"type": ["integer", "string"]}]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "allOf string first"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["integer", "string"]}, {"type": ["string", "integer"]}]}),
        json!({"anyOf": [{"type": "integer"}, {"type": "string"}]}) ; "allOf integer first"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "integer"}}]},
            {"anyOf": [{"type": "array", "items": {"type": "integer"}}, {"type": "string"}]}
        ]}),
        json!({"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "integer"}}]}) ; "explicit anyOf in another order"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]},
            {"anyOf": [{"type": "integer"}, {"type": "string"}, {"type": "string"}]}
        ]}),
        json!({"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]}) ; "same duplicates in another order"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]},
            {"anyOf": [{"type": "integer"}, {"type": "integer"}, {"type": "string"}]}
        ]}),
        json!({"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]}) ; "same branches with different counts"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]},
            {"anyOf": [{"type": "integer"}, {"type": "string"}]}
        ]}),
        json!({"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]}) ; "longer list first"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "integer"}, {"type": "string"}]},
            {"anyOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]}
        ]}),
        json!({"anyOf": [{"type": "integer"}, {"type": "string"}]}) ; "shorter list first"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "anyOf": [{"type": "integer"}, {"type": "string"}], "$defs": {"Id": {"anyOf": [{"type": "string"}, {"type": "integer"}, {"type": "string"}]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}, {"type": "string"}]}) ; "ref target with a repeated branch beside a shorter sibling"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["integer", "string"], "$defs": {"Id": {"type": ["string", "integer", "null"]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "nullable ref target beside a reordered sibling"
    )]
    #[test_case::test_case(
        json!({"$ref": "#/$defs/Id", "type": ["integer", "null", "string"], "$defs": {"Id": {"type": ["string", "integer"]}}}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "nullable reordered sibling beside a ref target"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "integer", "null"]}, {"type": ["integer", "string"]}]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}) ; "allOf nullable entry before a reordered one"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["integer", "string"]}, {"type": ["string", "null", "integer"]}]}),
        json!({"anyOf": [{"type": "integer"}, {"type": "string"}]}) ; "allOf reordered nullable entry last"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "integer", "null"]}, {"type": ["integer", "null", "string"]}]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}], "nullable": true}) ; "allOf reordered entries both allow null"
    )]
    fn matches_any_of_branches_in_any_order(schema: Value, expected: Value) {
        assert_eq!(sanitize(&schema).unwrap(), expected);
    }

    #[test_case::test_case(
        json!({"type": ["string", "null"], "enum": ["a"]}),
        json!({"type": "string", "enum": ["a"]}) ; "single type"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "integer", "null"], "enum": ["a"]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}], "enum": ["a"]}) ; "split type list"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "null"], "const": "a"}),
        json!({"type": "string", "enum": ["a"]}) ; "single type with a string const"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "integer", "null"], "const": "a"}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}], "enum": ["a"]}) ; "split type list with a string const"
    )]
    #[test_case::test_case(
        json!({"type": "string", "nullable": true, "enum": ["a"]}),
        json!({"type": "string", "enum": ["a"]}) ; "nullable beside a string enum"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "null"], "enum": ["a", null]}),
        json!({"type": "string", "nullable": true}) ; "single type with an enum listing null"
    )]
    #[test_case::test_case(
        json!({"type": ["string", "integer", "null"], "enum": ["a", null]}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}], "nullable": true}) ; "split type list with an enum listing null"
    )]
    #[test_case::test_case(
        json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": ["string", "null"], "const": "a"}),
        json!({"type": "string", "nullable": true}) ; "draft-04 ignores const"
    )]
    #[test_case::test_case(
        json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": ["string", "integer", "null"], "const": "a"}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}], "nullable": true}) ; "draft-04 split type list ignores const"
    )]
    fn string_enums_leave_null_out(schema: Value, expected: Value) {
        assert_eq!(sanitize(&schema).unwrap(), expected);
    }

    #[test]
    fn ignores_ref_sibling_nullability_before_draft_2019_09() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "id": {"$ref": "#/definitions/Id", "type": ["string", "integer"]},
                "name": {"$ref": "#/definitions/Name", "type": ["string", "null"], "nullable": true},
                "note": {"$ref": "#/definitions/Note", "type": "string", "description": "d"}
            },
            "definitions": {
                "Id": {"type": ["string", "integer", "null"]},
                "Name": {"type": "string"},
                "Note": {"type": ["string", "null"]}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "id": {"anyOf": [{"type": "string"}, {"type": "integer"}], "nullable": true},
                    "name": {"type": "string"},
                    "note": {"type": "string", "nullable": true, "description": "d"}
                }
            })
        );
    }

    #[test_case::test_case(
        json!({"allOf": [{"type": "string"}, {"type": "integer"}]}),
        "allOf entries conflict on \"type\"" ; "types"
    )]
    #[test_case::test_case(
        json!({"type": "object", "allOf": [
            {"properties": {"a": {"type": "string"}}},
            {"properties": {"a": {"type": "integer"}}}
        ]}),
        "allOf entries conflict on \"type\"" ; "property types"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"anyOf": [{"type": "string"}]}, {"anyOf": [{"type": "integer"}]}]}),
        "allOf entries conflict on \"anyOf\"" ; "two anyOf"
    )]
    #[test_case::test_case(
        json!({"allOf": [{"type": ["string", "integer"]}, {"type": ["boolean", "string"]}]}),
        "allOf entries conflict on \"anyOf\"" ; "type lists that share only some types"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string"}, {"type": "string"}]},
            {"anyOf": [{"type": "string"}, {"type": "integer"}]}
        ]}),
        "allOf entries conflict on \"anyOf\"" ; "duplicate branches before distinct ones"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string"}, {"type": "integer"}]},
            {"anyOf": [{"type": "string"}, {"type": "string"}]}
        ]}),
        "allOf entries conflict on \"anyOf\"" ; "distinct branches before duplicate ones"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"type": ["array", "integer"], "items": {"type": "string"}},
            {"type": ["integer", "array"], "items": {"type": "integer"}}
        ]}),
        "allOf entries conflict on \"anyOf\"" ; "reordered type lists with different items"
    )]
    #[test_case::test_case(
        json!({"allOf": [
            {"anyOf": [{"type": "string", "enum": ["a"]}, {"type": "integer"}]},
            {"anyOf": [{"type": "integer"}, {"type": "string", "enum": ["b"]}]}
        ]}),
        "allOf entries conflict on \"anyOf\"" ; "reordered branches with different enums"
    )]
    fn rejects_all_of_entries_that_conflict(schema: Value, error: &str) {
        let message = sanitize(&schema).unwrap_err().to_string();
        assert!(message.starts_with(error), "{message}");
    }

    #[test]
    fn ignores_ids_beside_refs_before_draft_2019_09() {
        let mode = json!({"type": "string", "enum": ["fast", "slow"]});
        for (dialect, id) in [
            ("http://json-schema.org/draft-07/schema#", "$id"),
            ("http://json-schema.org/draft-04/schema#", "id"),
        ] {
            let schema = json!({
                "$schema": dialect,
                "type": "object",
                "definitions": {"Mode": mode},
                "properties": {
                    "mode": {"$ref": "#/definitions/Mode", id: "ignored.json"},
                    "outer": {"type": "object", "properties": {"x": {id: "inner.json", "$ref": "#/definitions/Mode"}}}
                }
            });
            assert_eq!(
                sanitize(&schema).unwrap(),
                json!({
                    "type": "object",
                    "properties": {
                        "mode": mode,
                        "outer": {"type": "object", "properties": {"x": mode}}
                    }
                }),
                "{dialect}"
            );
        }
    }

    #[test]
    fn skips_unused_resources_beside_a_legacy_root_ref() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "#/definitions/Mode",
            "definitions": {
                "Mode": {"type": "string", "enum": ["fast"]},
                "Unused": {"$id": "unused.json", "type": "object", "properties": {"x": {"$ref": "#/definitions/Mode"}}}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "string", "enum": ["fast"]})
        );
    }

    #[test_case::test_case(
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}, "minItems": 1, "maxItems": 3}),
        json!({"type": "array", "items": {}, "minItems": 1, "maxItems": 3}) ; "2020-12 prefix and tail"
    )]
    #[test_case::test_case(
        json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}}),
        json!({"type": "array", "items": {}}) ; "undeclared prefix and tail"
    )]
    #[test_case::test_case(
        json!({"type": "array", "prefixItems": [{"type": "string"}], "items": false}),
        json!({"type": "array", "items": {}}) ; "closed tuple"
    )]
    #[test_case::test_case(
        json!({"type": "array", "prefixItems": [{"type": "string"}], "minItems": 1}),
        json!({"type": "array", "minItems": 1, "items": {}}) ; "prefix only"
    )]
    #[test_case::test_case(
        json!({"type": "array", "prefixItems": [], "items": {"type": "integer"}}),
        json!({"type": "array", "items": {"type": "integer"}}) ; "empty prefix"
    )]
    #[test_case::test_case(
        json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}}),
        json!({"type": "array", "items": {"type": "integer"}}) ; "draft-07 has no prefix"
    )]
    #[test_case::test_case(
        json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}}),
        json!({"type": "array", "items": {"type": "integer"}}) ; "2019-09 has no prefix"
    )]
    #[test_case::test_case(
        json!({"type": ["array", "string"], "prefixItems": [{"type": "string"}], "items": {"type": "integer"}, "maxItems": 2}),
        json!({"anyOf": [{"type": "array", "items": {}, "maxItems": 2}, {"type": "string"}]}) ; "type list"
    )]
    #[test_case::test_case(
        json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": ["array", "string"], "prefixItems": [{"type": "string"}], "items": {"type": "integer"}}),
        json!({"anyOf": [{"type": "array", "items": {"type": "integer"}}, {"type": "string"}]}) ; "draft-07 type list"
    )]
    #[test_case::test_case(
        json!({"type": "array", "allOf": [{"prefixItems": [{"type": "string"}], "items": {"type": "integer"}}]}),
        json!({"type": "array", "items": {}}) ; "allOf entry with a prefix"
    )]
    fn allows_any_item_after_a_prefix_the_dialect_knows(schema: Value, expected: Value) {
        assert_eq!(sanitize(&schema).unwrap(), expected);
    }

    #[test]
    fn maps_tuple_items_to_any_item() {
        let schema = json!({"type": "array", "items": [{"type": "string"}, {"type": "integer"}]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({"type": "array", "items": {}})
        );
    }

    #[test]
    fn fills_array_items_and_drops_non_string_enums() {
        let schema = json!({
            "type": "object",
            "properties": {
                "any": {"type": "array", "items": true},
                "bare": {"type": "array"},
                "tuple": {"type": "array", "prefixItems": [{"type": "string"}]},
                "mixed": {"enum": ["a", 1]},
                "map": {"type": "object", "additionalProperties": {"type": "string", "$comment": "c"}}
            }
        });
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "any": {"type": "array", "items": {}},
                    "bare": {"type": "array", "items": {}},
                    "tuple": {"type": "array", "items": {}},
                    "mixed": {},
                    "map": {"type": "object"}
                }
            })
        );
    }

    #[test]
    fn rewrites_every_chat_tool() {
        let mut payload = json!({
            "tools": [
                {"type": "function", "function": {"name": "a", "parameters": {"$schema": "s", "type": "object", "properties": {}}}},
                {"type": "function", "function": {"name": "b"}}
            ]
        });
        sanitize_chat_tools(&mut payload).unwrap();
        assert_eq!(
            payload,
            json!({
                "tools": [
                    {"type": "function", "function": {"name": "a", "parameters": {"type": "object", "properties": {}}}},
                    {"type": "function", "function": {"name": "b"}}
                ]
            })
        );
    }

    #[test]
    fn names_the_tool_whose_schema_fails() {
        let mut payload = json!({
            "tools": [
                {"type": "function", "function": {"name": "ok", "parameters": {"type": "object", "properties": {}}}},
                {"type": "function", "function": {"name": "tree", "parameters": {"$ref": "#", "properties": {"child": {"$ref": "#"}}}}}
            ]
        });
        assert_eq!(
            sanitize_chat_tools(&mut payload).unwrap_err().to_string(),
            "tool \"tree\": $ref \"#\" is recursive, which Gemini tool schemas can't express"
        );

        let mut payload = json!({
            "tools": [
                {"type": "function", "function": {"name": "walk", "parameters": {"type": "object", "properties": {"next": {"$dynamicRef": "#node"}}}}}
            ]
        });
        assert_eq!(
            sanitize_chat_tools(&mut payload).unwrap_err().to_string(),
            "tool \"walk\": $dynamicRef \"#node\" has no fixed target, which Gemini tool schemas can't express"
        );
    }
}
