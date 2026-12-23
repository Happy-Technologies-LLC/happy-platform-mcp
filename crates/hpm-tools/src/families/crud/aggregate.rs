//! `SN-Aggregate` (after 7.3): counts, sums, averages, minimums and maximums over a
//! ServiceNow table, optionally grouped, through the Aggregate API
//! (`GET /api/now/stats/{table}`), so a model does not write a `GlideAggregate`
//! background script for a number.
//!
//! The API answers an object (`result.stats`) without `group_by` and an array
//! of `{stats, groupby_fields}` with it. Both become one JSON shape: numbers
//! for counts and aggregates, a `group` object per group.

use hpm_core::client::AggregateQuery;
use hpm_types::tool::ToolError;
use serde_json::{Map, Value, json};

use super::handlers::{Api, Done, message};
use super::json::pretty;
use crate::logic::bulk_limits::MAX_TABLE_NAME_LENGTH;

/// Groups one answer lists; the rest are counted, not shown.
pub const MAX_GROUPS_SHOWN: usize = 1000;
/// Longest `having` / `order_by` text.
const MAX_CLAUSE_LENGTH: usize = 1000;

const AGGREGATES: [&str; 4] = ["sum", "avg", "min", "max"];

fn invalid(message: String) -> Done {
    Done::read(Err(ToolError::Message(message)))
}

/// A comma-separated field list (`dot.walk` allowed); `None` when absent or empty.
fn field_list(args: &Value, key: &str) -> Result<Option<String>, String> {
    let Some(value) = args.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(text) = value.as_str() else {
        return Err(format!(
            "{key} must be a comma-separated string of field names"
        ));
    };
    let mut names = Vec::new();
    for name in text.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
        {
            return Err(format!(
                "{key} entry {name:?} is not a field name (letters, digits, '_' and '.')"
            ));
        }
        names.push(name);
    }
    Ok((!names.is_empty()).then(|| names.join(",")))
}

fn clause(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= MAX_CLAUSE_LENGTH => {
            Ok((!s.trim().is_empty()).then(|| s.trim().to_owned()))
        }
        Some(_) => Err(format!(
            "{key} must be a string of at most {MAX_CLAUSE_LENGTH} characters"
        )),
    }
}

fn display_value(args: &Value) -> Result<Option<String>, String> {
    match args.get("display_value") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(b.to_string())),
        Some(Value::String(s)) if matches!(s.as_str(), "true" | "false" | "all") => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err("display_value must be true, false or \"all\"".to_owned()),
    }
}

/// The request, refused before it is sent when it computes nothing.
fn parse(args: &Value) -> Result<(String, AggregateQuery), String> {
    let table = args
        .get("table_name")
        .and_then(Value::as_str)
        .filter(|t| {
            (1..=MAX_TABLE_NAME_LENGTH).contains(&t.len())
                && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .ok_or_else(|| {
            format!(
                "table_name must be a table name of 1-{MAX_TABLE_NAME_LENGTH} letters, digits or underscores"
            )
        })?;
    let count = match args.get("count") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("count must be a boolean".to_owned()),
    };
    let query = AggregateQuery {
        query: clause(args, "query")?,
        count,
        group_by: field_list(args, "group_by")?,
        sum_fields: field_list(args, "sum_fields")?,
        avg_fields: field_list(args, "avg_fields")?,
        min_fields: field_list(args, "min_fields")?,
        max_fields: field_list(args, "max_fields")?,
        having: clause(args, "having")?,
        display_value: display_value(args)?,
        order_by: clause(args, "order_by")?,
    };
    if !query.count
        && query.sum_fields.is_none()
        && query.avg_fields.is_none()
        && query.min_fields.is_none()
        && query.max_fields.is_none()
    {
        return Err(
            "nothing to compute: count is false and no sum_fields, avg_fields, min_fields or max_fields were given"
                .to_owned(),
        );
    }
    Ok((table.to_owned(), query))
}

/// A number where the API's decimal string is one; the text otherwise.
fn number(value: &Value) -> Value {
    match value {
        Value::String(s) => {
            let t = s.trim();
            if let Ok(i) = t.parse::<i64>() {
                json!(i)
            } else if let Some(f) = t.parse::<f64>().ok().filter(|f| f.is_finite()) {
                json!(f)
            } else {
                Value::String(s.clone())
            }
        }
        other => other.clone(),
    }
}

/// `{count, sum: {field: n}, ...}` of one `stats` object.
fn stats_of(stats: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(stats) = stats.as_object() else {
        return out;
    };
    if let Some(count) = stats.get("count") {
        out.insert("count".into(), number(count));
    }
    for kind in AGGREGATES {
        if let Some(fields) = stats.get(kind).and_then(Value::as_object) {
            let values = fields.iter().map(|(f, v)| (f.clone(), number(v))).collect();
            out.insert(kind.into(), Value::Object(values));
        }
    }
    out
}

/// `{field: value}` of one group's `groupby_fields`, in the order given.
fn group_of(fields: Option<&Value>) -> Map<String, Value> {
    let mut group = Map::new();
    for entry in fields.and_then(Value::as_array).into_iter().flatten() {
        if let Some(field) = entry.get("field").and_then(Value::as_str) {
            group.insert(
                field.to_owned(),
                entry.get("value").cloned().unwrap_or(Value::Null),
            );
        }
    }
    group
}

/// The tool's JSON for an Aggregate API `result`.
pub fn shape(table: &str, result: &Value) -> Value {
    let mut out = Map::new();
    out.insert("table".into(), json!(table));
    match result {
        Value::Array(groups) => {
            out.insert("grouped".into(), json!(true));
            out.insert("group_count".into(), json!(groups.len()));
            let shown: Vec<Value> = groups
                .iter()
                .take(MAX_GROUPS_SHOWN)
                .map(|g| {
                    let mut entry = Map::new();
                    entry.insert(
                        "group".into(),
                        Value::Object(group_of(g.get("groupby_fields"))),
                    );
                    entry.extend(stats_of(g.get("stats").unwrap_or(&Value::Null)));
                    Value::Object(entry)
                })
                .collect();
            if groups.len() > shown.len() {
                out.insert("truncated".into(), json!(true));
                out.insert("groups_shown".into(), json!(shown.len()));
            }
            out.insert("groups".into(), Value::Array(shown));
        }
        other => {
            out.insert("grouped".into(), json!(false));
            out.extend(stats_of(other.get("stats").unwrap_or(&Value::Null)));
        }
    }
    Value::Object(out)
}

pub async fn aggregate(api: &dyn Api, args: &Value) -> Done {
    let (table, query) = match parse(args) {
        Ok(parsed) => parsed,
        Err(message) => return invalid(message),
    };
    match api.aggregate(&table, &query).await {
        Ok(result) => Done::read(Ok(pretty(&shape(&table, &result)))),
        Err(e) => Done::read(Err(ToolError::Message(message(&e)))),
    }
}
