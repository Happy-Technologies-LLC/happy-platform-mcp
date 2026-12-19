//! `SN-Upsert-Records` (after 7.3): create-or-update a JSON manifest of records by key
//! fields, without a hand-written background script.
//!
//! The call is planned in full before the first write:
//!
//! 1. The input is validated as a whole (every record carries every key field).
//! 2. The table's inheritance chain (`sys_db_object.super_class`) and its
//!    reference fields (`sys_dictionary`, including inherited ones) are read.
//! 3. Per record: every value aimed at a reference field must be a sys_id that
//!    exists in the referenced table; the record is matched on ALL key fields
//!    (0 rows: create, 1: update the fields that differ, 2+: refused as
//!    ambiguous, never a bare get or a name-only match); a match owned by
//!    another application scope is refused unless `allow_cross_scope`.
//! 4. A dry run stops here and returns the plan.
//!
//! Writes then run one request at a time (cancellation ends the run between
//! requests). Afterwards each written record is checked for update-set capture:
//! a `sys_update_xml` row named `<table>_<sys_id>` in the session user's current
//! update set (what a REST write lands in). That row is what a promoted update
//! set carries, whereas `sys_update_version` is written for any change in any
//! set and so cannot say whether the record is in THIS set. Tables that do not
//! track updates report `not_tracked`; a failed lookup reports `unverified`.

use std::collections::HashMap;

use hpm_core::client::{ClientError, RecordQuery, SessionContext};
use hpm_types::tool::{MutationOutcome, OpCompletion, ToolError};
use serde_json::{Map, Value, json};

use super::handlers::{Api, Done, Reply, aggregate, facts, message};
use super::json::pretty;
use crate::families::common::failed_outcome;
use crate::logic::bulk_limits::{UpsertInput, is_sys_id, validate_upsert_input};

/// Longest super-class chain walked (ServiceNow's deepest is a handful).
const MAX_CHAIN: usize = 16;
/// Rows read from `sys_dictionary` for one table chain.
const DICTIONARY_LIMIT: &str = "5000";
const ERROR_TITLE: &str = "SN-Upsert-Records completed with errors";

fn refused(result: Result<Reply, ToolError>) -> Done {
    Done {
        outcome: MutationOutcome::NotSent,
        ops: vec![OpCompletion {
            op_index: 0,
            outcome: MutationOutcome::NotSent,
        }],
        result,
    }
}

/// An encoded-query value: `^` ends a condition, so it is doubled.
fn query_value(text: &str) -> String {
    text.replace('^', "^^")
}

fn rows(value: Value) -> Vec<Value> {
    match value {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    }
}

async fn read_rows(
    api: &dyn Api,
    table: &str,
    query: String,
    fields: &str,
    limit: &str,
) -> Result<Vec<Value>, ClientError> {
    let q = RecordQuery {
        query: Some(query),
        limit: Some(limit.to_owned()),
        fields: Some(fields.to_owned()),
        ..RecordQuery::default()
    };
    api.get_records(table, &q).await.map(rows)
}

/// A field's value as plain text: a reference's `value`, `""` for null.
fn text_of(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Object(o) => o.get("value").map(text_of).unwrap_or_default(),
        Value::Array(_) => value.to_string(),
    }
}

fn same(existing: &Value, desired: &Value) -> bool {
    let normalize = |s: String| s.replace("\r\n", "\n");
    let desired = match desired {
        Value::Object(_) | Value::Array(_) => return false,
        other => text_of(other),
    };
    normalize(text_of(existing)) == normalize(desired)
}

/// What the call knows about the table before it plans a record.
struct Schema {
    /// field -> table it references (the nearest definition in the chain wins).
    references: HashMap<String, String>,
    /// The table or an ancestor records its changes in update sets.
    tracked: bool,
}

async fn table_chain(api: &dyn Api, table: &str) -> Result<Vec<String>, ClientError> {
    let mut chain = vec![table.to_owned()];
    let mut query = format!("name={table}");
    for _ in 0..MAX_CHAIN {
        let found = read_rows(api, "sys_db_object", query, "name,super_class", "1").await?;
        let Some(row) = found.first() else {
            if chain.len() == 1 {
                return Err(ClientError::plain(format!(
                    "Table {table} was not found in sys_db_object: check the table name"
                )));
            }
            break;
        };
        let parent = row.get("super_class").map(text_of).unwrap_or_default();
        if !is_sys_id(&parent) {
            break;
        }
        let up = read_rows(
            api,
            "sys_db_object",
            format!("sys_id={parent}"),
            "name",
            "1",
        )
        .await?;
        let Some(name) = up
            .first()
            .and_then(|r| r.get("name"))
            .map(text_of)
            .filter(|n| !n.is_empty())
        else {
            break;
        };
        if chain.contains(&name) {
            break;
        }
        query = format!("name={name}");
        chain.push(name);
    }
    Ok(chain)
}

async fn load_schema(api: &dyn Api, table: &str) -> Result<Schema, ClientError> {
    let chain = table_chain(api, table).await?;
    let names = chain.join(",");
    let fields = read_rows(
        api,
        "sys_dictionary",
        format!("nameIN{names}^internal_type=reference^elementISNOTEMPTY"),
        "name,element,reference",
        DICTIONARY_LIMIT,
    )
    .await?;
    let mut references = HashMap::new();
    for owner in &chain {
        for row in &fields {
            let (Some(name), Some(element), Some(target)) = (
                row.get("name").map(text_of),
                row.get("element").map(text_of),
                row.get("reference").map(text_of),
            ) else {
                continue;
            };
            if &name == owner && !target.is_empty() {
                references.entry(element).or_insert(target);
            }
        }
    }
    let attributes = read_rows(
        api,
        "sys_dictionary",
        format!("nameIN{names}^elementISEMPTY"),
        "name,attributes",
        "50",
    )
    .await?;
    let tracked = attributes.iter().any(|row| {
        row.get("attributes")
            .map(text_of)
            .is_some_and(|a| a.split(',').any(|kv| kv.trim() == "update_synch=true"))
    });
    Ok(Schema {
        references,
        tracked,
    })
}

/// A reference value that can be looked up without altering the query.
fn lookup_safe(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Refuses a value aimed at a reference field unless the referenced table has a
/// row with that sys_id. A display string is not a sys_id, and a value that
/// merely looks like one still has to exist (some tables use words as sys_ids).
async fn check_references(
    api: &dyn Api,
    schema: &Schema,
    record: &Map<String, Value>,
    cache: &mut HashMap<(String, String), Result<bool, String>>,
) -> Result<(), String> {
    for (field, value) in record {
        let Some(target) = schema.references.get(field) else {
            continue;
        };
        let wanted = match value {
            Value::Null => continue,
            Value::String(s) if s.is_empty() => continue,
            Value::String(s) => s.as_str(),
            _ => {
                return Err(format!(
                    "{field} is a reference to {target}: the value must be the sys_id of a {target} record, not a number, boolean, array or object"
                ));
            }
        };
        let hint = || {
            format!(
                "{field} is a reference to {target}: {wanted:?} is not the sys_id of an existing {target} record. Pass the record's sys_id (look it up with SN-Query-Table), not its name or display value"
            )
        };
        if !lookup_safe(wanted) {
            return Err(hint());
        }
        let key = (target.clone(), wanted.to_owned());
        if !cache.contains_key(&key) {
            let found = read_rows(api, target, format!("sys_id={wanted}"), "sys_id", "1")
                .await
                .map(|r| !r.is_empty())
                .map_err(|e| format!("could not verify {field} against {target}: {}", message(&e)));
            cache.insert(key.clone(), found);
        }
        match &cache[&key] {
            Ok(true) => {}
            Ok(false) => return Err(hint()),
            Err(e) => return Err(e.clone()),
        }
    }
    Ok(())
}

enum Plan {
    Create(Map<String, Value>),
    Update {
        sys_id: String,
        diff: Map<String, Value>,
    },
    Unchanged {
        sys_id: String,
    },
    Refused(String),
}

struct Planned {
    key: Map<String, Value>,
    plan: Plan,
}

fn key_of(record: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|k| record.get(*k).map(|v| ((*k).to_owned(), v.clone())))
        .collect()
}

/// The record's match: its sys_id, or why it cannot be written.
fn plan_match(
    record: &Map<String, Value>,
    keys: &[&str],
    found: &[Value],
    scope: Result<&SessionContext, &str>,
    allow_cross_scope: bool,
) -> Plan {
    let table_scope = |row: &Value| row.get("sys_scope").map(text_of).unwrap_or_default();
    match found {
        [] => Plan::Create(record.clone()),
        [row] => {
            let sys_id = row.get("sys_id").map(text_of).unwrap_or_default();
            if !is_sys_id(&sys_id) {
                return Plan::Refused(
                    "the matching row came back without a usable sys_id".to_owned(),
                );
            }
            let owner = table_scope(row);
            if !allow_cross_scope && !owner.is_empty() {
                match scope {
                    Ok(ctx) if ctx.application_id == owner => {}
                    Ok(ctx) => {
                        return Plan::Refused(format!(
                            "the matching record {sys_id} belongs to application scope {owner} but the current application is {}: writing it would change another application's record (and capture it in the wrong scope). Switch application with SN-Set-Current-Application, or pass allow_cross_scope true if this is intended",
                            ctx.application_id
                        ));
                    }
                    Err(why) => {
                        return Plan::Refused(format!(
                            "the matching record {sys_id} belongs to application scope {owner} and the current application scope could not be read ({why}); pass allow_cross_scope true to write it anyway"
                        ));
                    }
                }
            }
            let diff: Map<String, Value> = record
                .iter()
                .filter(|(field, _)| !keys.contains(&field.as_str()))
                .filter(|(field, want)| {
                    row.get(field.as_str()).is_none_or(|have| !same(have, want))
                })
                .map(|(f, v)| (f.clone(), v.clone()))
                .collect();
            if diff.is_empty() {
                Plan::Unchanged { sys_id }
            } else {
                Plan::Update { sys_id, diff }
            }
        }
        many => {
            let ids: Vec<String> = many
                .iter()
                .filter_map(|r| r.get("sys_id").map(text_of))
                .collect();
            Plan::Refused(format!(
                "ambiguous: {} records match the key ({}); matching sys_ids start {}. Add a key field that makes the match unique",
                many.len(),
                keys.join(", "),
                ids.join(", ")
            ))
        }
    }
}

async fn plan_record(
    api: &dyn Api,
    input: &UpsertInput<'_>,
    schema: &Schema,
    scope: Result<&SessionContext, &str>,
    cache: &mut HashMap<(String, String), Result<bool, String>>,
    record: &Map<String, Value>,
) -> Planned {
    let key = key_of(record, &input.key_fields);
    let refuse = |why: String| Planned {
        key: key.clone(),
        plan: Plan::Refused(why),
    };
    if let Err(why) = check_references(api, schema, record, cache).await {
        return refuse(why);
    }
    let query = input
        .key_fields
        .iter()
        .map(|k| format!("{k}={}", query_value(&text_of(&record[*k]))))
        .collect::<Vec<_>>()
        .join("^");
    let mut fields: Vec<&str> = vec!["sys_id", "sys_scope"];
    fields.extend(record.keys().map(String::as_str));
    fields.sort_unstable();
    fields.dedup();
    let found = match read_rows(api, input.table, query, &fields.join(","), "2").await {
        Ok(found) => found,
        Err(e) => return refuse(format!("the key lookup failed: {}", message(&e))),
    };
    let plan = plan_match(
        record,
        &input.key_fields,
        &found,
        scope,
        input.allow_cross_scope,
    );
    Planned {
        key: key.clone(),
        plan,
    }
}

/// `captured` / `not_captured` / `not_tracked` / `unverified` for one written record.
async fn capture_of(
    api: &dyn Api,
    table: &str,
    schema: &Schema,
    ctx: Option<&SessionContext>,
    sys_id: &str,
) -> &'static str {
    if !schema.tracked {
        return "not_tracked";
    }
    let Some(ctx) = ctx else {
        return "unverified";
    };
    let query = format!("nameENDSWITH_{sys_id}^update_set={}", ctx.update_set_id);
    match read_rows(api, "sys_update_xml", query, "sys_id,name", "1").await {
        Ok(found) if found.is_empty() => "not_captured",
        Ok(found) => {
            let expected = format!("{table}_{sys_id}");
            let named = found.iter().any(|r| {
                r.get("name")
                    .map(text_of)
                    .is_some_and(|n| n.ends_with(&format!("_{sys_id}")) || n == expected)
            });
            if named { "captured" } else { "unverified" }
        }
        Err(_) => "unverified",
    }
}

struct Entry {
    action: &'static str,
    sys_id: Option<String>,
    changed: Vec<String>,
    capture: &'static str,
    reason: Option<String>,
}

pub async fn upsert_records(
    api: &dyn Api,
    args: &Value,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Done {
    let input = match validate_upsert_input(args) {
        Ok(input) => input,
        Err(e) => return refused(Err(ToolError::Message(e.message))),
    };
    let table = input.table;
    let schema = match load_schema(api, table).await {
        Ok(schema) => schema,
        Err(e) => return refused(Err(ToolError::Message(message(&e)))),
    };
    let context = api.session_context().await.map_err(|e| message(&e));
    let scope = context.as_ref().map_err(String::as_str);
    let mut cache = HashMap::new();
    let mut planned = Vec::with_capacity(input.records.len());
    for record in &input.records {
        if cancelled() {
            return refused(Err(ToolError::Cancelled));
        }
        planned.push(plan_record(api, &input, &schema, scope, &mut cache, record).await);
    }

    let writes = planned
        .iter()
        .filter(|p| matches!(p.plan, Plan::Create(_) | Plan::Update { .. }))
        .count();
    let mut entries: Vec<Entry> = Vec::with_capacity(planned.len());
    let mut outcomes: Vec<MutationOutcome> = Vec::with_capacity(writes);
    let mut ended_early = false;
    for item in &planned {
        let mut entry = Entry {
            action: "",
            sys_id: None,
            changed: Vec::new(),
            capture: "not_applicable",
            reason: None,
        };
        match &item.plan {
            Plan::Refused(why) => {
                entry.action = "refused";
                entry.reason = Some(why.clone());
            }
            Plan::Unchanged { sys_id } => {
                entry.action = "unchanged";
                entry.sys_id = Some(sys_id.clone());
            }
            Plan::Create(record) => {
                entry.changed = record.keys().cloned().collect();
                if input.dry_run {
                    entry.action = "would_create";
                } else if ended_early || cancelled() {
                    ended_early = true;
                    entry.action = "not_attempted";
                } else {
                    match api
                        .create_record(table, &Value::Object(record.clone()))
                        .await
                    {
                        Ok(created) => {
                            outcomes.push(MutationOutcome::Committed);
                            entry.action = "created";
                            entry.sys_id = created.get("sys_id").map(text_of);
                        }
                        Err(e) => {
                            outcomes.push(failed_outcome(&e));
                            entry.action = "failed";
                            entry.reason = Some(message(&e));
                        }
                    }
                }
            }
            Plan::Update { sys_id, diff } => {
                entry.sys_id = Some(sys_id.clone());
                entry.changed = diff.keys().cloned().collect();
                if input.dry_run {
                    entry.action = "would_update";
                } else if ended_early || cancelled() {
                    ended_early = true;
                    entry.action = "not_attempted";
                } else {
                    match api
                        .update_record(table, sys_id, &Value::Object(diff.clone()))
                        .await
                    {
                        Ok(_) => {
                            outcomes.push(MutationOutcome::Committed);
                            entry.action = "updated";
                        }
                        Err(e) => {
                            outcomes.push(failed_outcome(&e));
                            entry.action = "failed";
                            entry.reason = Some(message(&e));
                        }
                    }
                }
            }
        }
        entries.push(entry);
    }

    for entry in &mut entries {
        if matches!(entry.action, "created" | "updated") {
            entry.capture = match entry.sys_id.as_deref() {
                Some(id) => capture_of(api, table, &schema, context.as_ref().ok(), id).await,
                None => "unverified",
            };
        }
    }

    let count = |action: &str| entries.iter().filter(|e| e.action == action).count();
    let not_captured = entries
        .iter()
        .filter(|e| e.capture == "not_captured")
        .count();
    let unverified = entries.iter().filter(|e| e.capture == "unverified").count();
    let problems = count("refused") + count("failed") + count("not_attempted") + not_captured;
    let records: Vec<Value> = planned
        .iter()
        .zip(&entries)
        .enumerate()
        .map(|(index, (item, e))| {
            let mut o = Map::new();
            o.insert("index".into(), json!(index));
            o.insert("action".into(), json!(e.action));
            o.insert("key".into(), Value::Object(item.key.clone()));
            if let Some(id) = &e.sys_id {
                o.insert("sys_id".into(), json!(id));
            }
            if !e.changed.is_empty() {
                o.insert("fields".into(), json!(e.changed));
            }
            o.insert("capture".into(), json!(e.capture));
            if let Some(why) = &e.reason {
                o.insert("reason".into(), json!(why));
            }
            Value::Object(o)
        })
        .collect();
    let mut summary = Map::new();
    for name in [
        "created",
        "updated",
        "unchanged",
        "would_create",
        "would_update",
        "refused",
        "failed",
        "not_attempted",
    ] {
        let n = count(name);
        if n > 0 {
            summary.insert(name.into(), json!(n));
        }
    }
    if not_captured > 0 {
        summary.insert("not_captured".into(), json!(not_captured));
    }
    if unverified > 0 {
        summary.insert("capture_unverified".into(), json!(unverified));
    }
    let mut report = Map::new();
    report.insert("table".into(), json!(table));
    report.insert("key_fields".into(), json!(input.key_fields));
    report.insert("dry_run".into(), json!(input.dry_run));
    match &context {
        Ok(ctx) => {
            report.insert(
                "update_set".into(),
                json!({"sys_id": ctx.update_set_id, "name": ctx.update_set_name}),
            );
            report.insert("application".into(), json!(ctx.application_id));
        }
        Err(why) => {
            report.insert("session_context_error".into(), json!(why));
        }
    }
    report.insert("tracked_in_update_sets".into(), json!(schema.tracked));
    report.insert("summary".into(), Value::Object(summary));
    report.insert("records".into(), Value::Array(records));
    let text = pretty(&Value::Object(report));

    let result = if problems == 0 {
        Ok(Reply {
            text,
            explicit_false: false,
        })
    } else {
        Err(ToolError::Text(format!("{ERROR_TITLE}:\n{text}")))
    };
    let (outcome, ops) = if input.dry_run || (writes == 0 && count("refused") == 0) {
        (MutationOutcome::NotAMutation, Vec::new())
    } else if writes == 0 {
        (
            MutationOutcome::NotSent,
            vec![OpCompletion {
                op_index: 0,
                outcome: MutationOutcome::NotSent,
            }],
        )
    } else {
        let outcome = aggregate(&facts(&outcomes, writes));
        (
            outcome,
            vec![OpCompletion {
                op_index: 0,
                outcome,
            }],
        )
    };
    Done {
        outcome,
        ops,
        result,
    }
}
