//! `SN-Bulk-Update` / `SN-Bulk-Delete` (7.3): change or delete every record a
//! ServiceNow encoded query matches, without a background script.
//!
//! Two steps. A dry run (the default) counts the matches and shows a sample,
//! writing nothing. A real run (`dry_run: false`) must pass the dry run's
//! `expected_count`: the server recounts and refuses on any difference, then
//! collects every matching sys_id BEFORE the first write (an update can change
//! which records the query matches, which would break pagination mid-run) and
//! refuses again if that set is not exactly `expected_count` records. Pages are
//! sorted by sys_id (after the query's own order, if it has one), and a short or
//! empty page does not end the read, because ACLs hide rows after a page is cut.
//! Writes then
//! run one request at a time, so cancellation and `stop_on_error` end the run
//! between requests and the result names what already changed. Neither tool
//! touches more than [`MAX_BULK_RECORDS`] records per call and neither rolls back.

use std::collections::HashSet;
use std::time::Instant;

use hpm_core::client::{ClientError, RecordQuery};
use hpm_types::tool::{MutationOutcome, OpCompletion, ToolError};
use serde_json::{Map, Value, json};

use super::handlers::{
    Api, Done, Progress, Reply, aggregate, elapsed_ms, facts, message, percentage, should_report,
};
use super::json::pretty;
use crate::families::common::failed_outcome;
use crate::logic::bulk_limits::{
    BULK_PAGE_SIZE, BULK_SAMPLE_SIZE, MAX_BULK_RECORDS, is_sys_id, validate_bulk_input,
};
use crate::logic::encoded_query::stable_order;

/// Most pages one call reads while collecting sys_ids, rows hidden by ACLs
/// included; a longer result is refused rather than read short.
const MAX_BULK_PAGES: usize = 200;

/// Fields a dry run reads for its sample; ServiceNow omits the ones a table lacks.
const SAMPLE_FIELDS: [&str; 4] = ["sys_id", "number", "name", "short_description"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Update,
    Delete,
}

impl Kind {
    fn tool(self) -> &'static str {
        match self {
            Kind::Update => "SN-Bulk-Update",
            Kind::Delete => "SN-Bulk-Delete",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Kind::Update => "Bulk update",
            Kind::Delete => "Bulk delete",
        }
    }
    /// Infinitive: "update" / "delete".
    fn verb(self) -> &'static str {
        match self {
            Kind::Update => "update",
            Kind::Delete => "delete",
        }
    }
    fn past(self) -> &'static str {
        match self {
            Kind::Update => "updated",
            Kind::Delete => "deleted",
        }
    }
    fn gerund(self) -> &'static str {
        match self {
            Kind::Update => "Updating",
            Kind::Delete => "Deleting",
        }
    }
}

pub async fn bulk_update(
    api: &dyn Api,
    args: &Value,
    progress: &mut Progress<'_>,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Done {
    run(Kind::Update, api, args, progress, cancelled).await
}

pub async fn bulk_delete(
    api: &dyn Api,
    args: &Value,
    progress: &mut Progress<'_>,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Done {
    run(Kind::Delete, api, args, progress, cancelled).await
}

/// The call ended without a write request: nothing was changed.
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

fn refusal(text: String) -> Done {
    refused(Err(ToolError::Message(text)))
}

fn plain_reply(text: String) -> Reply {
    Reply {
        text,
        explicit_false: false,
    }
}

/// Outcome of the writes that ran, `total` being the records the call set out to
/// change (the whole call is one operation).
fn written(done: &[MutationOutcome], total: usize, result: Result<Reply, ToolError>) -> Done {
    let outcome = aggregate(&facts(done, total));
    Done {
        outcome,
        ops: vec![OpCompletion {
            op_index: 0,
            outcome,
        }],
        result,
    }
}

fn str_of<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or_default()
}

async fn run(
    kind: Kind,
    api: &dyn Api,
    args: &Value,
    progress: &mut Progress<'_>,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Done {
    let input = match validate_bulk_input(args, kind == Kind::Update) {
        Ok(input) => input,
        Err(e) => return refusal(e.message),
    };
    let table = str_of(args, "table");
    let query = str_of(args, "query");
    let tool = kind.tool();
    let verb = kind.verb();

    let count = match api.count_records(table, query).await {
        Ok(n) => usize::try_from(n).unwrap_or(usize::MAX),
        Err(e) => return refused(Err(e.into())),
    };
    if count > MAX_BULK_RECORDS {
        return refusal(format!(
            "{tool} matches {count} records in {table}, more than the {MAX_BULK_RECORDS} one call may {verb}. Narrow the query (for example add a date range or another condition) and run a dry run again. Nothing was changed."
        ));
    }
    if input.dry_run {
        return dry_run(kind, api, table, query, count).await;
    }
    let expected = input.expected_count.unwrap_or_default();
    if count != expected {
        return refusal(format!(
            "Refusing to {verb}: the query now matches {count} records in {table} but expected_count is {expected}. Nothing was changed. Run a dry run again to review the matches."
        ));
    }
    if count == 0 {
        return Done {
            outcome: MutationOutcome::NotAMutation,
            ops: Vec::new(),
            result: Ok(plain_reply(format!(
                "{} not needed: no records in {table} match the query. Nothing was changed.",
                kind.title()
            ))),
        };
    }
    let ids = match collect_ids(api, table, query, expected, cancelled).await {
        Ok(ids) => ids,
        Err(Some(e)) => return refused(Err(e.into())),
        Err(None) => return refused(Err(ToolError::Cancelled)),
    };
    if ids.len() != expected {
        return refusal(format!(
            "Refusing to {verb}: reading the matching records returned {} sys_ids but expected_count is {expected} (the data changed while the query was being read, or access controls hide some matching records). Nothing was changed. Run a dry run again to review the matches.",
            ids.len()
        ));
    }
    apply(kind, api, args, &ids, progress, cancelled).await
}

/// Count, sample and the exact next call; writes nothing.
async fn dry_run(kind: Kind, api: &dyn Api, table: &str, query: &str, count: usize) -> Done {
    let read = |result| Done {
        outcome: MutationOutcome::NotAMutation,
        ops: Vec::new(),
        result,
    };
    let tool = kind.tool();
    let verb = kind.verb();
    let warning = "ServiceNow ignores unknown fields in an encoded query, so a mistyped field name can match the whole table: check that the count is what you expect.";
    if count == 0 {
        return read(Ok(plain_reply(format!(
            "Dry run: no records in {table} match the query, so there is nothing to {verb}. Nothing was changed.\n{warning}"
        ))));
    }
    let sample = RecordQuery {
        query: Some(stable_order(query)),
        limit: Some(BULK_SAMPLE_SIZE.to_string()),
        fields: Some(SAMPLE_FIELDS.join(",")),
        ..RecordQuery::default()
    };
    let rows = match api.get_records(table, &sample).await {
        Ok(rows) => rows,
        Err(e) => return read(Err(e.into())),
    };
    let shown: Vec<Value> = rows
        .as_array()
        .into_iter()
        .flatten()
        .take(BULK_SAMPLE_SIZE)
        .map(|row| {
            let mut m = Map::new();
            for field in SAMPLE_FIELDS {
                match row.get(field) {
                    Some(Value::String(s)) if !s.is_empty() => {
                        m.insert(field.to_owned(), Value::String(s.clone()));
                    }
                    Some(v @ (Value::Number(_) | Value::Bool(_))) => {
                        m.insert(field.to_owned(), v.clone());
                    }
                    _ => {}
                }
            }
            Value::Object(m)
        })
        .collect();
    let next = json!({"dry_run": false, "expected_count": count});
    read(Ok(plain_reply(format!(
        "Dry run: {count} record{} in {table} match the query. Nothing was changed.\nSample ({} of {count}):\n{}\n{warning}\nTo {verb} all {count}, call {tool} again with the same arguments plus {next}. The server recounts first and refuses without writing if the count differs.",
        if count == 1 { "" } else { "s" },
        shown.len(),
        pretty(&Value::Array(shown)),
    ))))
}

/// Every sys_id the query matches, read before any write. `Err(None)`: cancelled.
async fn collect_ids(
    api: &dyn Api,
    table: &str,
    query: &str,
    expected: usize,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Vec<String>, Option<ClientError>> {
    let mut ids: Vec<String> = Vec::with_capacity(expected);
    let mut seen: HashSet<String> = HashSet::with_capacity(expected);
    let query = stable_order(query);
    for page in 0..MAX_BULK_PAGES {
        if cancelled() {
            return Err(None);
        }
        let offset = page * BULK_PAGE_SIZE;
        let request = RecordQuery {
            query: Some(query.clone()),
            limit: Some(BULK_PAGE_SIZE.to_string()),
            fields: Some("sys_id".to_owned()),
            offset: Some(offset.to_string()),
            ..RecordQuery::default()
        };
        let got = api.get_page(table, &request).await.map_err(Some)?;
        for row in got.rows.as_array().into_iter().flatten() {
            if let Some(id) = row.get("sys_id").and_then(Value::as_str)
                && is_sys_id(id)
                && seen.insert(id.to_owned())
            {
                ids.push(id.to_owned());
            }
        }
        // More ids than expected already refuses the call: stop reading.
        if got.is_last(offset, BULK_PAGE_SIZE) || ids.len() > expected {
            return Ok(ids);
        }
    }
    Err(Some(ClientError::plain(format!(
        "Refusing to continue: the query spans more than {} rows of {table}, counting rows hidden by access controls. Narrow the query. Nothing was changed.",
        MAX_BULK_PAGES * BULK_PAGE_SIZE
    ))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ended {
    Completed,
    StopOnError,
    Cancelled,
}

/// The writes: one request per sys_id, in order, checking cancellation first.
async fn apply(
    kind: Kind,
    api: &dyn Api,
    args: &Value,
    ids: &[String],
    progress: &mut Progress<'_>,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Done {
    let table = str_of(args, "table");
    let stop_on_error = args
        .get("stop_on_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let report = args
        .get("progress")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let null = Value::Null;
    let data = args.get("data").unwrap_or(&null);
    let total = ids.len();
    let start = Instant::now();
    let mut done: Vec<MutationOutcome> = Vec::with_capacity(total);
    let mut changed: Vec<&str> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut ended = Ended::Completed;

    for (i, id) in ids.iter().enumerate() {
        if cancelled() {
            ended = Ended::Cancelled;
            break;
        }
        let result = match kind {
            Kind::Update => api.update_record(table, id, data).await,
            Kind::Delete => api.delete_record(table, id).await,
        };
        match result {
            Ok(_) => {
                done.push(MutationOutcome::Committed);
                changed.push(id);
                if should_report(report, i, total) {
                    progress
                        .notify(
                            format!(
                                "{} record {}/{total} ({}%): {table}",
                                kind.gerund(),
                                i + 1,
                                percentage(i + 1, total)
                            ),
                            Some(i + 1),
                            Some(total),
                        )
                        .await;
                }
            }
            Err(e) => {
                let outcome = failed_outcome(&e);
                done.push(outcome);
                let msg = message(&e);
                let mut entry = Map::new();
                entry.insert("sys_id".into(), json!(id));
                entry.insert("error".into(), json!(msg));
                if outcome == MutationOutcome::Unknown {
                    entry.insert("outcome".into(), json!("unknown"));
                }
                failed.push(Value::Object(entry));
                if report {
                    progress
                        .notify(
                            format!("Failed {}/{total}: {table} {id} - {msg}", i + 1),
                            Some(i + 1),
                            Some(total),
                        )
                        .await;
                }
                if cancelled() {
                    ended = Ended::Cancelled;
                    break;
                }
                if stop_on_error {
                    ended = Ended::StopOnError;
                    break;
                }
            }
        }
    }

    let past = kind.past();
    let n_changed = changed.len();
    let not_attempted = total - done.len();
    if report {
        let summary = match (ended, failed.is_empty()) {
            (Ended::Completed, true) => {
                format!("Complete: all {total} records {past} successfully")
            }
            (Ended::Completed, false) => format!(
                "Complete: {n_changed}/{total} records {past} ({} failed)",
                failed.len()
            ),
            (Ended::StopOnError, _) => format!(
                "Stopped on error: {n_changed}/{total} records {past}, {not_attempted} not attempted"
            ),
            (Ended::Cancelled, _) => format!(
                "Cancelled: {n_changed}/{total} records {past}, {not_attempted} not attempted"
            ),
        };
        progress.notify(summary, None, None).await;
    }
    if ended == Ended::Cancelled && done.is_empty() {
        return written(&done, total, Err(ToolError::Cancelled));
    }

    let mut body = Map::new();
    body.insert(
        "success".into(),
        json!(ended == Ended::Completed && failed.is_empty()),
    );
    body.insert(format!("{past}_count"), json!(n_changed));
    body.insert("failed_count".into(), json!(failed.len()));
    body.insert("not_attempted_count".into(), json!(not_attempted));
    body.insert("failed".into(), Value::Array(failed.clone()));
    if ended != Ended::Completed {
        body.insert(format!("{past}_sys_ids"), json!(changed));
    }
    body.insert("execution_time_ms".into(), json!(elapsed_ms(start)));
    let body = pretty(&Value::Object(body));
    let title = kind.title();
    let rerun = format!(
        "The {past} records stay {past} (nothing is rolled back). Do not re-run this call blindly: run a dry run again first to see what still matches."
    );
    let result = match ended {
        Ended::Completed if failed.is_empty() => {
            Ok(plain_reply(format!("{title} completed:\n{body}")))
        }
        Ended::Completed => Err(ToolError::Text(format!(
            "{title} completed with errors:\n{body}\nRecords not listed under failed were {past}. {rerun}"
        ))),
        Ended::StopOnError => Err(ToolError::Text(format!(
            "{title} stopped at the first error (stop_on_error); {not_attempted} records were not attempted:\n{body}\n{rerun}"
        ))),
        Ended::Cancelled => Err(ToolError::Text(format!(
            "{title} was cancelled after {} of {total} records; {not_attempted} were not attempted:\n{body}\n{rerun}",
            done.len()
        ))),
    };
    written(&done, total, result)
}
