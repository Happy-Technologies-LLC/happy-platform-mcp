//! Handler branches the goldens do not cover (most lane A tools have one or two
//! goldens): error texts, batch and bulk partial outcomes, progress, schema fallbacks.

use std::sync::Mutex;

use hpm_core::client::{
    AggregateQuery, ClientError, RecordPage, RecordParams, RecordQuery, SessionContext,
};
use hpm_types::BoxFut;
use hpm_types::tool::{MutationOutcome, ToolError};
use serde_json::{Value, json};

use super::handlers::{self, Api, Done, Progress};

/// Scripted fake: each call pops the next answer and records `method table`.
#[derive(Default)]
struct Fake {
    answers: Mutex<Vec<Result<Value, ClientError>>>,
    calls: Mutex<Vec<String>>,
    /// Every delete is sent and never answered.
    hang_deletes: bool,
}

impl Fake {
    fn new(answers: Vec<Result<Value, ClientError>>) -> Self {
        let mut answers = answers;
        answers.reverse();
        Self {
            answers: Mutex::new(answers),
            calls: Mutex::default(),
            hang_deletes: false,
        }
    }
    fn next(&self, call: String) -> BoxFut<'_, Result<Value, ClientError>> {
        self.calls.lock().expect("lock").push(call);
        let answer = self
            .answers
            .lock()
            .expect("lock")
            .pop()
            .unwrap_or_else(|| Ok(json!([])));
        Box::pin(async move { answer })
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
}

impl Api for Fake {
    fn get_records<'a>(
        &'a self,
        table: &'a str,
        q: &'a RecordQuery,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.next(format!(
            "GET {table} q={} l={} f={} o={} ob={}",
            q.query.as_deref().unwrap_or("-"),
            q.limit.as_deref().unwrap_or("-"),
            q.fields.as_deref().unwrap_or("-"),
            q.offset.as_deref().unwrap_or("-"),
            q.order_by.as_deref().unwrap_or("-"),
        ))
    }
    fn get_page<'a>(
        &'a self,
        table: &'a str,
        q: &'a RecordQuery,
    ) -> BoxFut<'a, Result<RecordPage, ClientError>> {
        let rows = self.get_records(table, q);
        Box::pin(async move {
            Ok(RecordPage {
                rows: rows.await?,
                total: None,
            })
        })
    }
    fn get_record<'a>(
        &'a self,
        table: &'a str,
        sys_id: &'a str,
        _: &'a RecordParams,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.next(format!("GET {table}/{sys_id}"))
    }
    fn create_record<'a>(
        &'a self,
        table: &'a str,
        data: &'a Value,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.next(format!("POST {table} {data}"))
    }
    fn update_record<'a>(
        &'a self,
        table: &'a str,
        sys_id: &'a str,
        _: &'a Value,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.next(format!("PUT {table}/{sys_id}"))
    }
    fn count_records<'a>(
        &'a self,
        table: &'a str,
        query: &'a str,
    ) -> BoxFut<'a, Result<u64, ClientError>> {
        let answer = self.next(format!("COUNT {table} q={query}"));
        Box::pin(async move {
            answer
                .await
                .map(|v| v.as_u64().expect("scripted count is a number"))
        })
    }
    fn delete_record<'a>(
        &'a self,
        table: &'a str,
        sys_id: &'a str,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        let answer = self.next(format!("DELETE {table}/{sys_id}"));
        if self.hang_deletes {
            return Box::pin(std::future::pending());
        }
        answer
    }
    fn aggregate<'a>(
        &'a self,
        table: &'a str,
        query: &'a AggregateQuery,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.next(format!(
            "AGG {table} q={} g={}",
            query.query.as_deref().unwrap_or("-"),
            query.group_by.as_deref().unwrap_or("-")
        ))
    }
    fn session_context(&self) -> BoxFut<'_, Result<SessionContext, ClientError>> {
        Box::pin(async {
            Ok(SessionContext {
                update_set_id: "a".repeat(32),
                update_set_name: Some("Current".to_owned()),
                application_id: "global".to_owned(),
            })
        })
    }
}

fn http(status: u16, message: &str) -> ClientError {
    ClientError::plain(message).with_status(Some(status))
}

fn ok_text(done: &Done) -> &str {
    &done.result.as_ref().expect("ok").text
}

fn err_text(done: &Done) -> String {
    match done.result.as_ref().expect_err("err") {
        ToolError::Message(m) => format!("Error: {m}"),
        ToolError::Upstream { message, .. } => format!("Error: {message}"),
        ToolError::Text(t) => t.clone(),
        other => format!("{other:?}"),
    }
}

const ID1: &str = "0123456789abcdef0123456789abcdef";
const ID2: &str = "fedcba9876543210fedcba9876543210";

type Emitted = Mutex<Vec<(f64, Option<f64>, String)>>;

/// Runs `batch_create` (`create`) or `batch_update`, recording progress.
async fn batch(
    create: bool,
    fake: &Fake,
    args: &Value,
    cancelled: bool,
) -> (Done, Vec<(f64, Option<f64>, String)>) {
    let seen: Emitted = Mutex::default();
    let emit = |p: f64, t: Option<f64>, m: String| -> BoxFut<'_, ()> {
        seen.lock().expect("lock").push((p, t, m));
        Box::pin(async {})
    };
    let mut progress = Progress::new(&emit);
    let is_cancelled = move || cancelled;
    let done = if create {
        handlers::batch_create(fake, args, &mut progress, &is_cancelled, &|| false).await
    } else {
        handlers::batch_update(fake, args, &mut progress, &is_cancelled).await
    };
    let seen = seen.lock().expect("lock").clone();
    (done, seen)
}

#[tokio::test]
async fn query_table_sends_only_truthy_params_and_counts_results() {
    let fake = Fake::new(vec![Ok(json!([{"a": "1"}]))]);
    let done = handlers::query_table(
        &fake,
        &json!({"table_name": "incident", "offset": 0, "limit": 2.5}),
    )
    .await;
    assert_eq!(fake.calls(), ["GET incident q=- l=2.5 f=- o=- ob=-"]);
    assert_eq!(
        ok_text(&done),
        "Found 1 records in incident:\n[\n  {\n    \"a\": \"1\"\n  }\n]"
    );
    assert_eq!(done.outcome, MutationOutcome::NotAMutation);
}

#[tokio::test]
async fn upstream_errors_keep_the_6_2_0_text() {
    let fake = Fake::new(vec![Err(http(
        403,
        "403 User Not Authorized ACL exception",
    ))]);
    let done = handlers::query_table(&fake, &json!({"table_name": "incident"})).await;
    assert_eq!(
        err_text(&done),
        "Error: 403 User Not Authorized ACL exception"
    );
}

#[tokio::test]
async fn create_and_update_name_the_record_by_key_field() {
    let fake = Fake::new(vec![Ok(json!({"sys_id": "s1", "number": "INC1"}))]);
    let done = handlers::create_record(&fake, &json!({"table_name": "incident", "data": {}})).await;
    assert!(ok_text(&done).starts_with("Created Incident successfully: INC1\n"));
    assert_eq!(done.outcome, MutationOutcome::Committed);

    let fake = Fake::new(vec![Ok(json!({"sys_id": "s1"}))]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert!(ok_text(&done).starts_with("Created u_x successfully: s1\n"));

    let fake = Fake::new(vec![Ok(json!({}))]);
    let done = handlers::update_record(
        &fake,
        &json!({"table_name": "u_x", "sys_id": "abc", "data": {}}),
    )
    .await;
    assert_eq!(ok_text(&done), "Updated u_x abc successfully\n{}");

    let fake = Fake::new(vec![Err(http(400, "400 bad"))]);
    let done = handlers::update_record(
        &fake,
        &json!({"table_name": "u_x", "sys_id": "abc", "data": {}}),
    )
    .await;
    assert_eq!(done.outcome, MutationOutcome::Failed);
    assert_eq!(err_text(&done), "Error: 400 bad");

    let fake = Fake::new(vec![Err(ClientError::plain("socket hang up"))]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert_eq!(done.outcome, MutationOutcome::Unknown);
    let fake = Fake::new(vec![Err(ClientError::stale())]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert_eq!(
        err_text(&done),
        "Error: Instance changed during credential resolution"
    );
    let fake = Fake::new(vec![Err(ClientError::stale_after_send())]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert_eq!(done.outcome, MutationOutcome::Unknown);
    let fake = Fake::new(vec![Err(http(503, "503 unavailable"))]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert_eq!(done.outcome, MutationOutcome::Unknown);
    // C7: a cancel while the write was in flight is recorded Unknown; one
    // before it left is NotSent.
    let fake = Fake::new(vec![Err(ClientError::cancelled_after_send())]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert_eq!(done.outcome, MutationOutcome::Unknown);
    let fake = Fake::new(vec![Err(ClientError::cancelled())]);
    let done = handlers::create_record(&fake, &json!({"table_name": "u_x", "data": {}})).await;
    assert_eq!(done.outcome, MutationOutcome::NotSent);
}

#[tokio::test]
async fn get_table_schema_falls_back_to_the_api_then_to_guidance() {
    let fake = Fake::new(vec![
        Ok(json!([{"label": "X"}])),
        Ok(json!([{"element": "u_a", "internal_type": {"value": "string"}}])),
    ]);
    let done = handlers::get_table_schema(&fake, &json!({"table_name": "u_x"})).await;
    let text = ok_text(&done);
    assert!(text.starts_with("Schema for u_x (fetched from ServiceNow API):\n{\n  \"table_name\": \"u_x\",\n  \"label\": \"X\""));
    assert!(text.contains("\"source\": \"live_api\""));

    let fake = Fake::new(vec![Err(http(403, "403 denied"))]);
    let done = handlers::get_table_schema(&fake, &json!({"table_name": "u_x"})).await;
    let reply = done.result.as_ref().expect("guidance is not an error");
    assert!(reply.explicit_false);
    assert_eq!(
        reply.text,
        "No schema metadata found for table \"u_x\" in local cache, and API lookup failed: Failed to discover schema for u_x: 403 denied. The table may not exist or you may not have permissions. Use SN-Query-Table to attempt to query it."
    );

    let fake = Fake::new(vec![]);
    let done = handlers::get_table_schema(&fake, &json!({"table_name": "incident"})).await;
    assert!(ok_text(&done).contains("\"source\": \"local_cache\""));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn list_available_tables_filters_known_categories_only() {
    let all = handlers::list_available_tables(&json!({}));
    assert!(ok_text(&all).starts_with("Available ServiceNow tables (94 total):\n"));
    let unknown = handlers::list_available_tables(&json!({"category": "nope"}));
    assert_eq!(ok_text(&unknown), ok_text(&all));
    let cmdb = handlers::list_available_tables(&json!({"category": "cmdb"}));
    assert!(!ok_text(&cmdb).contains("\"incident\""));
}

#[tokio::test]
async fn discover_and_explain_wrap_errors() {
    let fake = Fake::new(vec![Ok(json!([])), Err(http(500, "500 boom"))]);
    let done = handlers::discover_table_schema(&fake, &json!({"table_name": "t"})).await;
    assert_eq!(
        err_text(&done),
        "Error: Failed to discover schema for t: 500 boom"
    );

    let fake = Fake::new(vec![Ok(json!([]))]);
    let done = handlers::explain_field(&fake, &json!({"table": "t", "field": "f"})).await;
    assert_eq!(
        err_text(&done),
        "Error: Failed to explain field: Field f not found in table t"
    );
}

#[tokio::test]
async fn discover_builds_type_codes_relationships_and_constraints() {
    let fake = Fake::new(vec![
        Ok(json!([{"label": "T", "super_class": {"value": "task"}}])),
        Ok(json!([
            {"element": "type", "column_label": "Type", "internal_type": "integer", "mandatory": "true", "default_value": "1"},
            {"element": "ref", "internal_type": {"value": "reference"}, "reference": {"value": "sys_user"}}
        ])),
        Ok(json!([{"value": "2", "label": "B"}, {"value": "1", "label": "A"}])),
    ]);
    let args = json!({"table_name": "t", "include_type_codes": true, "include_relationships": true, "include_field_constraints": true, "include_choice_tables": true});
    let done = handlers::discover_table_schema(&fake, &args).await;
    let text = ok_text(&done);
    let body: Value = serde_json::from_str(text.split_once('\n').expect("nl").1).expect("json");
    assert_eq!(body["super_class"], "task");
    assert_eq!(body["fields"][0]["type_codes"], json!({"1": "A", "2": "B"}));
    assert_eq!(body["fields"][0]["default_value"], "1");
    assert_eq!(body["fields"][0]["mandatory"], true);
    assert_eq!(
        body["relationships"]["ref"],
        json!({"type": "reference", "table": "sys_user"})
    );
    // JS key order: integer-like keys first, ascending.
    assert!(text.contains("\"type_codes\": {\n        \"1\": \"A\",\n        \"2\": \"B\""));
    let keys: Vec<&String> = body.as_object().expect("obj").keys().collect();
    assert_eq!(
        keys,
        [
            "table",
            "label",
            "fields",
            "super_class",
            "choice_tables",
            "relationships"
        ]
    );
}

#[tokio::test]
async fn explain_field_reports_known_issues() {
    let fake = Fake::new(vec![Ok(
        json!([{"column_label": "Var", "internal_type": "string"}]),
    )]);
    let args = json!({"table": "catalog_ui_policy_action", "field": "catalog_variable", "include_examples": false});
    let done = handlers::explain_field(&fake, &args).await;
    let text = ok_text(&done);
    assert!(text.contains("Must include IO: prefix"));
    assert!(text.contains("\"special_format\": \"IO:<variable_sys_id>\""));
    assert!(!text.contains("\"example\""));
}

#[tokio::test]
async fn natural_language_search_reports_parse_failures_and_input_errors() {
    let fake = Fake::new(vec![]);
    let done =
        handlers::natural_language_search(&fake, &json!({"query": "zzz", "show_patterns": false}))
            .await;
    assert!(ok_text(&done).starts_with("❌ Unable to parse query: \"zzz\"\n\n"));
    assert!(ok_text(&done).ends_with("Unmatched text: \"zzz\"\n\n"));
    assert!(fake.calls().is_empty());

    let done = handlers::natural_language_search(&fake, &json!({"query": "x".repeat(2049)})).await;
    assert_eq!(
        err_text(&done),
        "Error: Natural language query must be at most 2048 characters (received 2049)"
    );

    let fake = Fake::new(vec![Ok(json!([]))]);
    let done = handlers::natural_language_search(
        &fake,
        &json!({"query": "P1 incidents", "table": "problem"}),
    )
    .await;
    assert!(ok_text(&done).contains("**Target Table:** problem"));
    assert!(ok_text(&done).ends_with("## No records found matching the query.\n\nTry adjusting your search criteria or use SN-Query-Table for more control."));
    assert_eq!(fake.calls(), ["GET problem q=priority=1 l=25 f=- o=- ob=-"]);
}

#[tokio::test]
async fn batch_create_resolves_refs_and_reports_progress() {
    let fake = Fake::new(vec![Ok(json!({"sys_id": ID1})), Ok(json!({"sys_id": ID2}))]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"a": "x"}, "save_as": "p"},
        {"table": "incident", "data": {"parent": "${p}"}}
    ]});
    let (done, seen) = batch(true, &fake, &args, false).await;
    assert_eq!(done.outcome, MutationOutcome::Committed);
    let reply = done.result.as_ref().expect("ok");
    assert!(reply.explicit_false);
    assert!(reply.text.contains(&format!(
        "\"p\": \"{ID1}\",\n    \"operation_1\": \"{ID2}\""
    )));
    let messages: Vec<&str> = seen.iter().map(|s| s.2.as_str()).collect();
    assert_eq!(
        messages,
        [
            "Creating record 1/2 (50%): incident",
            "Creating record 2/2 (100%): incident",
            "Complete: All 2 records created successfully"
        ]
    );
    assert_eq!(seen[2].0, 3.0);
    assert_eq!(seen[2].1, None);
}

/// The JSON report after the rollback heading of a failed transactional batch.
fn rollback_report(text: &str) -> Value {
    let (_, json) = text
        .split_once(handlers::ROLLBACK_HEADING)
        .expect("rollback heading");
    serde_json::from_str(json).expect("report is JSON")
}

#[tokio::test]
async fn batch_create_transaction_rolls_back_in_reverse_order() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 Insert Operation Failed: ACL")),
        Ok(json!({})),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}}, {"table": "problem", "data": {}}, {"table": "task", "data": {}},
        {"table": "task", "data": {}}
    ], "progress": false});
    let (done, seen) = batch(true, &fake, &args, false).await;
    assert!(seen.is_empty());
    assert_eq!(
        fake.calls()[3..],
        [
            format!("DELETE problem/{ID2}"),
            format!("DELETE incident/{ID1}")
        ]
    );
    // Everything created was deleted, so nothing is left committed.
    assert_eq!(done.outcome, MutationOutcome::Failed);
    let text = err_text(&done);
    assert!(
        text.starts_with(
            "Error: Batch create failed at operation 2: 403 Insert Operation Failed: ACL\n"
        ),
        "{text}"
    );
    assert!(!text.contains("transactional") && !text.contains("all-or-nothing"));
    let report = rollback_report(&text);
    assert_eq!(report["failed_operation"]["operation_index"], 2);
    assert_eq!(report["failed_operation"]["table"], "task");
    let sys_ids: Vec<_> = report["rolled_back"]
        .as_array()
        .expect("array")
        .iter()
        .map(|e| e["sys_id"].as_str().expect("sys_id"))
        .collect();
    assert_eq!(sys_ids, [ID2, ID1]);
    assert_eq!(report["rollback_failed"], json!([]));
}

#[tokio::test]
async fn batch_create_rollback_reports_records_it_could_not_delete() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
        Err(http(403, "403 delete denied")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}}, {"table": "problem", "data": {}}, {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    // The DELETE of ID2 failed, so that record stays: partly committed.
    assert_eq!(done.outcome, MutationOutcome::PartiallyCommitted);
    let outcomes: Vec<_> = done.ops.iter().map(|o| o.outcome).collect();
    assert_eq!(
        outcomes,
        [
            MutationOutcome::Failed,
            MutationOutcome::Committed,
            MutationOutcome::Failed
        ]
    );
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"][0]["sys_id"], ID1);
    assert_eq!(report["rolled_back"].as_array().expect("array").len(), 1);
    assert_eq!(report["rollback_failed"][0]["sys_id"], ID2);
    assert_eq!(report["rollback_failed"][0]["table"], "problem");
    assert!(
        report["rollback_failed"][0]["error"]
            .as_str()
            .expect("error")
            .contains("delete denied")
    );
}

#[tokio::test]
async fn batch_create_failed_op_with_unknown_outcome_is_marked_may_exist() {
    // A 503 on the insert does not say whether the record exists.
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Err(http(503, "503 unavailable")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}}, {"table": "problem", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["failed_operation"]["outcome"], "unknown");
    assert!(
        report["failed_operation"]["note"]
            .as_str()
            .expect("note")
            .contains("may exist")
    );
    // A definite failure (403) carries no such marker.
    let fake = Fake::new(vec![Err(http(403, "403 ACL"))]);
    let args = json!({"operations": [{"table": "incident", "data": {}}], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    let report = rollback_report(&err_text(&done));
    assert!(report["failed_operation"].get("outcome").is_none());
}

#[tokio::test]
async fn batch_create_failure_with_nothing_created_deletes_nothing() {
    let fake = Fake::new(vec![Err(http(403, "403 ACL"))]);
    let args = json!({"operations": [{"table": "incident", "data": {}}], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(done.outcome, MutationOutcome::Failed);
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"], json!([]));
    assert_eq!(report["rollback_failed"], json!([]));
}

fn delete_calls(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter(|c| c.starts_with("DELETE"))
        .collect()
}

/// #104: a record the caller named by `sys_id` may already exist, so the
/// rollback never deletes it, and says why.
#[tokio::test]
async fn batch_create_rollback_never_deletes_a_caller_supplied_sys_id() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"sys_id": ID1, "short_description": "x"}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(delete_calls(&fake), [format!("DELETE problem/{ID2}")]);
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"][0]["sys_id"], ID2);
    assert_eq!(
        report["not_rolled_back"].as_array().expect("array").len(),
        1
    );
    assert_eq!(report["not_rolled_back"][0]["sys_id"], ID1);
    assert_eq!(
        report["not_rolled_back"][0]["reason"],
        "caller-supplied sys_id"
    );
    // The untouched record is still committed.
    assert_eq!(done.outcome, MutationOutcome::PartiallyCommitted);
}

/// #104: a `sys_id` that arrives through a `${ref}` counts as supplied too. The
/// record whose generated sys_id it equals may have existed before the call, so
/// neither record is deleted.
#[tokio::test]
async fn batch_create_rollback_never_deletes_a_sys_id_supplied_through_a_ref() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}, "save_as": "a"},
        {"table": "problem", "data": {"sys_id": "${a}"}},
        {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert!(delete_calls(&fake).is_empty(), "{:?}", fake.calls());
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"], json!([]));
    let skipped: Vec<_> = report["not_rolled_back"]
        .as_array()
        .expect("array")
        .iter()
        .map(|e| e["operation_index"].as_u64().expect("index"))
        .collect();
    assert_eq!(skipped, [1, 0]);
}

/// #104: a record whose generated sys_id equals one a later operation supplied
/// itself (literally) is not deleted either.
#[tokio::test]
async fn batch_create_rollback_never_deletes_a_record_whose_id_another_op_supplied() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {"sys_id": ID1}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    // The failed operation's own supplied sys_id counts: ID1 stays, ID2 goes.
    assert_eq!(delete_calls(&fake), [format!("DELETE problem/{ID2}")]);
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["not_rolled_back"][0]["sys_id"], ID1);
    assert_eq!(report["rolled_back"][0]["sys_id"], ID2);
}

/// #104: ServiceNow matches sys_ids case-insensitively, so a generated id that
/// differs from a supplied one only in case is still treated as that record.
#[tokio::test]
async fn batch_create_rollback_compares_supplied_ids_case_insensitively() {
    let upper = ID1.to_ascii_uppercase();
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {"sys_id": upper}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(delete_calls(&fake), [format!("DELETE problem/{ID2}")]);
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["not_rolled_back"][0]["sys_id"], ID1);
}

/// #104: the other direction: the instance returns the id in upper case and the
/// batch supplied it in lower case. It is the same record, so it is reported as
/// left alone, not as a malformed id.
#[tokio::test]
async fn batch_create_rollback_matches_an_upper_case_generated_id() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1.to_ascii_uppercase()})),
        Err(http(403, "403 ACL")),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}},
        {"table": "task", "data": {"sys_id": ID1}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert!(delete_calls(&fake).is_empty(), "{:?}", fake.calls());
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["not_rolled_back"][0]["operation_index"], 0);
    assert_eq!(report["rollback_failed"], json!([]));
}

/// #104 follow-up: op 0 supplies a sys_id and the server answers with a
/// different one; a plain op 1 is answered with that same id. The id belongs to
/// the caller-supplied op, so op 1's record is not deleted either.
#[tokio::test]
async fn batch_create_rollback_protects_the_response_id_of_a_supplied_sys_id_op() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID2})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"sys_id": ID1}},
        {"table": "incident", "data": {}},
        {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert!(delete_calls(&fake).is_empty(), "{:?}", fake.calls());
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"], json!([]));
    let skipped: Vec<_> = report["not_rolled_back"]
        .as_array()
        .expect("array")
        .iter()
        .map(|e| e["operation_index"].as_u64().expect("index"))
        .collect();
    assert_eq!(skipped, [1, 0]);
}

/// #104 follow-up: Node counts a key spelled `SYS_ID` (any case) as supplied.
#[tokio::test]
async fn batch_create_rollback_treats_a_differently_cased_sys_id_key_as_supplied() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {"SYS_ID": ID1}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(delete_calls(&fake), [format!("DELETE problem/{ID2}")]);
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["not_rolled_back"][0]["sys_id"], ID1);
}

/// A supplying op (`Sys_Id`) whose response id is not a valid sys_id, then a
/// plain op that returns the supplied id: that record is not deleted, and the
/// supplying op itself is left alone.
#[tokio::test]
async fn batch_create_rollback_protects_a_supplied_id_when_the_supplying_response_is_invalid() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": "not-a-sys-id"})),
        Ok(json!({"sys_id": ID1})),
        Err(http(403, "403 ACL")),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"Sys_Id": ID1}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert!(delete_calls(&fake).is_empty(), "{:?}", fake.calls());
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"], json!([]));
    let skipped: Vec<_> = report["not_rolled_back"]
        .as_array()
        .expect("array")
        .iter()
        .map(|e| e["operation_index"].as_u64().expect("index"))
        .collect();
    assert_eq!(skipped, [1, 0]);
}

/// A supplying op whose response `sys_id` is an object (`{"value": T}`) protects
/// T too: a plain op that returns T is not deleted.
#[tokio::test]
async fn batch_create_rollback_protects_an_object_form_response_id_of_a_supplied_op() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": {"value": ID2}})),
        Ok(json!({"sys_id": ID2})),
        Err(http(403, "403 ACL")),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"sys_id": ID1}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert!(delete_calls(&fake).is_empty(), "{:?}", fake.calls());
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["not_rolled_back"][0]["operation_index"], 1);
}

/// #104 follow-up (C7): op 0 generates G, op 1 fails, and op 2, which never
/// runs, supplies G. The supplied ids are collected before the first request, so
/// G is not deleted.
#[tokio::test]
async fn batch_create_rollback_protects_an_id_supplied_by_an_op_that_never_ran() {
    let fake = Fake::new(vec![Ok(json!({"sys_id": ID1})), Err(http(403, "403 ACL"))]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}},
        {"table": "problem", "data": {}},
        {"table": "task", "data": {"sys_id": ID1}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert!(delete_calls(&fake).is_empty(), "{:?}", fake.calls());
    assert_eq!(fake.calls().len(), 2, "op 2 never runs");
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"], json!([]));
    assert_eq!(report["not_rolled_back"][0]["operation_index"], 0);
}

/// #104: a supplied `sys_id` can be an object (`{"value": ...}`, with a display
/// value); a generated id equal to any string in it is not deleted.
#[tokio::test]
async fn batch_create_rollback_honors_object_forms_of_a_supplied_sys_id() {
    for supplied in [
        json!({"value": ID1}),
        json!({"value": "x", "display_value": ID1}),
        json!({"value": ID1.to_ascii_uppercase(), "link": "https://x/api/now/table/incident"}),
    ] {
        let fake = Fake::new(vec![
            Ok(json!({"sys_id": ID1})),
            Ok(json!({"sys_id": ID2})),
            Err(http(403, "403 ACL")),
            Ok(json!({})),
        ]);
        let args = json!({"operations": [
            {"table": "incident", "data": {}},
            {"table": "problem", "data": {}},
            {"table": "task", "data": {"sys_id": supplied}}
        ], "progress": false});
        let (done, _) = batch(true, &fake, &args, false).await;
        assert_eq!(
            delete_calls(&fake),
            [format!("DELETE problem/{ID2}")],
            "{supplied}"
        );
        let report = rollback_report(&err_text(&done));
        assert_eq!(report["not_rolled_back"][0]["sys_id"], ID1, "{supplied}");
    }
}

/// #104: a record the server returned twice is deleted once.
#[tokio::test]
async fn batch_create_rollback_deletes_a_duplicate_sys_id_once() {
    let fake = Fake::new(vec![
        Ok(json!({"sys_id": ID1})),
        Ok(json!({"sys_id": ID1})),
        Err(http(403, "403 ACL")),
        Ok(json!({})),
    ]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}}, {"table": "incident", "data": {}}, {"table": "task", "data": {}}
    ], "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(delete_calls(&fake), [format!("DELETE incident/{ID1}")]);
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"].as_array().expect("array").len(), 2);
    assert_eq!(report["rollback_failed"], json!([]));
    assert_eq!(done.outcome, MutationOutcome::Failed);
}

/// #104: a sys_id that is not 32 lowercase hex characters is never put into a
/// DELETE path.
#[tokio::test]
async fn batch_create_rollback_never_puts_a_malformed_sys_id_in_a_delete_path() {
    for bad in [
        "../../sys_user/x",
        "ABCDEF0123456789ABCDEF0123456789",
        "abc",
    ] {
        let fake = Fake::new(vec![
            Ok(json!({"sys_id": bad})),
            Ok(json!({"sys_id": ID2})),
            Err(http(403, "403 ACL")),
            Ok(json!({})),
        ]);
        let args = json!({"operations": [
            {"table": "incident", "data": {}}, {"table": "problem", "data": {}}, {"table": "task", "data": {}}
        ], "progress": false});
        let (done, _) = batch(true, &fake, &args, false).await;
        assert_eq!(
            delete_calls(&fake),
            [format!("DELETE problem/{ID2}")],
            "{bad}"
        );
        let report = rollback_report(&err_text(&done));
        assert_eq!(report["rollback_failed"][0]["sys_id"], bad);
        assert!(
            report["rollback_failed"][0]["error"]
                .as_str()
                .expect("error")
                .contains("not 32 lowercase hex")
        );
    }
}

#[tokio::test]
async fn batch_create_refuses_a_ref_to_a_failed_operation() {
    let fake = Fake::new(vec![Err(http(400, "400 nope")), Ok(json!({"sys_id": ID1}))]);
    let args = json!({"operations": [
        {"table": "incident", "data": {}, "save_as": "p"},
        {"table": "incident", "data": {"parent": "${p}"}}
    ], "transaction": false, "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(fake.calls().len(), 1, "the unresolved ref is never sent");
    let outcomes: Vec<_> = done.ops.iter().map(|o| o.outcome).collect();
    assert_eq!(
        outcomes,
        [MutationOutcome::Failed, MutationOutcome::NotSent]
    );
    assert!(err_text(&done).contains("Reference ${p} did not resolve to a sys_id"));
}

#[tokio::test]
async fn metadata_tools_refuse_non_identifier_names() {
    for (f, args) in [
        (
            0,
            json!({"table": "incident", "field": "x^ORelement=javascript:gs.log(1)"}),
        ),
        (1, json!({"table_name": "incident^NQname=javascript:x"})),
        (2, json!({"table_name": "incident^ORname=sys_user"})),
    ] {
        let fake = Fake::new(vec![]);
        let done = match f {
            0 => handlers::explain_field(&fake, &args).await,
            1 => handlers::discover_table_schema(&fake, &args).await,
            _ => handlers::get_table_schema(&fake, &args).await,
        };
        assert!(fake.calls().is_empty());
        assert!(err_text(&done).contains("must contain only letters, digits"));
    }
}

#[tokio::test]
async fn batch_create_without_transaction_reports_failed_body() {
    let fake = Fake::new(vec![Err(http(400, "400 nope")), Ok(json!({"sys_id": ID1}))]);
    let args = json!({"operations": [{"table": "a", "data": {}}, {"table": "b", "data": {}}], "transaction": false, "progress": false});
    let (done, _) = batch(true, &fake, &args, false).await;
    let text = err_text(&done);
    assert!(
        text.starts_with("Batch create failed:\n{\n  \"success\": false,\n  \"created_count\": 1,")
    );
    assert!(text.contains(
        "\"operation_index\": 0,\n      \"table\": \"a\",\n      \"error\": \"400 nope\""
    ));
    assert_eq!(done.outcome, MutationOutcome::PartiallyCommitted);
}

#[tokio::test]
async fn batch_validation_errors_send_nothing() {
    let fake = Fake::new(vec![]);
    let args = json!({"operations": [{"table": "bad table", "data": {}}]});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert!(err_text(&done).starts_with("Error: operations[0].table must be a table name"));

    let fake = Fake::new(vec![]);
    let args = json!({"updates": [{"table": "bad table", "sys_id": ID1, "data": {}}]});
    let (done, _) = batch(false, &fake, &args, false).await;
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert!(err_text(&done).starts_with("Error: updates[0].table must be a table name"));
}

#[tokio::test]
async fn batch_update_continues_or_stops_on_error() {
    let updates = json!([
        {"table": "incident", "sys_id": ID1, "data": {"state": "2"}},
        {"table": "incident", "sys_id": ID2, "data": {"state": "3"}},
        {"table": "incident", "sys_id": ID1, "data": {"state": "4"}}
    ]);
    let answers = || {
        vec![
            Ok(json!({})),
            Err(http(404, "404 No Record found")),
            Ok(json!({})),
        ]
    };

    let fake = Fake::new(answers());
    let args = json!({"updates": updates, "stop_on_error": true});
    let (done, seen) = batch(false, &fake, &args, false).await;
    assert_eq!(done.outcome, MutationOutcome::PartiallyCommitted);
    assert!(err_text(&done).starts_with(
        "Batch update completed with errors:\n{\n  \"success\": false,\n  \"updated_count\": 1,"
    ));
    let messages: Vec<&str> = seen.iter().map(|s| s.2.as_str()).collect();
    assert_eq!(
        messages,
        [
            "Updating record 1/3 (33%): incident",
            "Failed 2/3: incident - 404 No Record found",
            "Complete: 1/3 records updated (1 failed)"
        ]
    );

    let fake = Fake::new(answers());
    let args = json!({"updates": updates});
    let (done, _) = batch(false, &fake, &args, false).await;
    assert!(err_text(&done).contains("\"updated_count\": 2,"));
    let outcomes: Vec<_> = done.ops.iter().map(|o| o.outcome).collect();
    assert_eq!(
        outcomes,
        [
            MutationOutcome::Committed,
            MutationOutcome::Failed,
            MutationOutcome::Committed
        ]
    );
}

#[tokio::test]
async fn batch_stops_before_the_next_write_once_cancelled() {
    let fake = Fake::new(vec![Ok(json!({}))]);
    let args = json!({"updates": [{"table": "incident", "sys_id": ID1, "data": {}}]});
    let (done, _) = batch(false, &fake, &args, true).await;
    assert!(matches!(done.result, Err(ToolError::Cancelled)));
    assert_eq!(done.outcome, MutationOutcome::NotSent);
}

#[tokio::test]
async fn batch_create_cancelled_between_operations_rolls_back_and_lists_the_records() {
    let fake = Fake::new(vec![Ok(json!({"sys_id": ID1})), Ok(json!({}))]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"short_description": "a"}, "save_as": "first"},
        {"table": "incident", "data": {"short_description": "b"}}
    ]});
    let emit = |_: f64, _: Option<f64>, _: String| -> BoxFut<'_, ()> { Box::pin(async {}) };
    let mut progress = Progress::new(&emit);
    let cancelled = || !fake.calls().is_empty();
    let done = handlers::batch_create(&fake, &args, &mut progress, &cancelled, &|| false).await;
    assert_eq!(
        fake.calls()[1..],
        [format!("DELETE incident/{ID1}")],
        "the second create is never sent"
    );
    let text = err_text(&done);
    assert!(
        text.starts_with("Error: Batch create was cancelled after 1 of 2 operations"),
        "{text}"
    );
    let report = rollback_report(&text);
    assert_eq!(report["rolled_back"][0]["sys_id"], ID1, "{text}");
    assert_eq!(done.outcome, MutationOutcome::Failed);
}

#[tokio::test]
async fn batch_create_past_the_deadline_rolls_back_without_calling_it_a_cancel() {
    let fake = Fake::new(vec![Ok(json!({"sys_id": ID1})), Ok(json!({}))]);
    let args = json!({"operations": [
        {"table": "incident", "data": {"short_description": "a"}},
        {"table": "incident", "data": {"short_description": "b"}}
    ]});
    let emit = |_: f64, _: Option<f64>, _: String| -> BoxFut<'_, ()> { Box::pin(async {}) };
    let mut progress = Progress::new(&emit);
    let expired = || !fake.calls().is_empty();
    let done = handlers::batch_create(&fake, &args, &mut progress, &|| false, &expired).await;
    assert_eq!(fake.calls()[1..], [format!("DELETE incident/{ID1}")]);
    let text = err_text(&done);
    assert!(
        text.starts_with("Error: Batch create reached the call time limit after 1 of 2"),
        "{text}"
    );
    assert!(!text.contains("cancel"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn a_rollback_gives_up_after_its_time_limit_and_lists_what_it_did_not_delete() {
    let fake = Fake {
        hang_deletes: true,
        ..Fake::new(vec![
            Ok(json!({"sys_id": ID1})),
            Ok(json!({"sys_id": ID2})),
            Err(http(403, "403 ACL exception")),
        ])
    };
    let op = json!({"table": "incident", "data": {"a": "x"}});
    let args = json!({"operations": [op, op, op]});
    let (done, _) = batch(true, &fake, &args, false).await;
    assert_eq!(
        fake.calls()[3..],
        [format!("DELETE incident/{ID2}")],
        "no delete is sent once the limit has passed"
    );
    let report = rollback_report(&err_text(&done));
    assert_eq!(report["rolled_back"], json!([]));
    let failed: Vec<_> = report["rollback_failed"]
        .as_array()
        .expect("rollback_failed")
        .iter()
        .map(|f| f["sys_id"].clone())
        .collect();
    assert_eq!(failed, [json!(ID2), json!(ID1)]);
}

#[test]
fn every_lane_a_tool_registers_with_its_d05_class() {
    use std::sync::Arc;

    use hpm_core::client::ClientDeps;
    use hpm_core::config::ConfigManager;
    use hpm_core::credential::provider::InstanceClients;
    use hpm_core::keychain::LazySecretStore;

    use crate::families::FamilyDeps;
    use crate::registration::ToolRegistry;

    let config = Arc::new(ConfigManager::from_process_env());
    let deps = ClientDeps::production(Arc::new(LazySecretStore::os())).expect("client deps");
    let store = deps.credential_store.clone();
    let clients = Arc::new(InstanceClients::from_config(config.clone(), deps));
    let family = FamilyDeps::new(clients, config, store);
    let mut registry = ToolRegistry::new().expect("registry");
    super::register(&mut registry, &family).expect("register");
    assert_eq!(registry.tools().len(), 15);
    assert!(registry.tools().iter().all(|t| t.needs_instance));
}

// ---- SN-Bulk-Update / SN-Bulk-Delete ----

fn hex_id(n: usize) -> String {
    format!("{n:032x}")
}

fn id_rows(ids: &[String]) -> Value {
    Value::Array(ids.iter().map(|id| json!({"sys_id": id})).collect())
}

async fn bulk(
    delete: bool,
    fake: &Fake,
    args: &Value,
    cancelled: bool,
) -> (Done, Vec<(f64, Option<f64>, String)>) {
    let seen: Emitted = Mutex::default();
    let emit = |p: f64, t: Option<f64>, m: String| -> BoxFut<'_, ()> {
        seen.lock().expect("lock").push((p, t, m));
        Box::pin(async {})
    };
    let mut progress = Progress::new(&emit);
    let is_cancelled = move || cancelled;
    let done = if delete {
        super::bulk::bulk_delete(fake, args, &mut progress, &is_cancelled).await
    } else {
        super::bulk::bulk_update(fake, args, &mut progress, &is_cancelled).await
    };
    let seen = seen.lock().expect("lock").clone();
    (done, seen)
}

fn update_args(extra: Value) -> Value {
    let mut args = json!({"table": "incident", "query": "active=true", "data": {"state": "7"}});
    args.as_object_mut()
        .expect("object")
        .extend(extra.as_object().expect("object").clone());
    args
}

fn writes(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter(|c| c.starts_with("PUT ") || c.starts_with("DELETE ") || c.starts_with("POST "))
        .collect()
}

#[tokio::test]
async fn bulk_dry_run_reports_count_and_sample_without_writing() {
    let fake = Fake::new(vec![
        Ok(json!(3)),
        Ok(json!([
            {"sys_id": ID1, "number": "INC1", "short_description": "a", "name": ""},
            {"sys_id": ID2, "number": "INC2"}
        ])),
    ]);
    let (done, _) = bulk(false, &fake, &update_args(json!({})), false).await;
    let text = ok_text(&done);
    assert!(
        text.starts_with("Dry run: 3 records in incident match the query."),
        "{text}"
    );
    assert!(text.contains("INC1") && text.contains(ID2), "{text}");
    assert!(
        text.contains(r#"{"dry_run":false,"expected_count":3}"#),
        "{text}"
    );
    assert!(text.contains("ignores unknown fields"), "{text}");
    assert_eq!(done.outcome, MutationOutcome::NotAMutation);
    assert!(writes(&fake).is_empty());
    assert_eq!(
        fake.calls(),
        [
            "COUNT incident q=active=true",
            "GET incident q=active=true^ORDERBYsys_id l=5 f=sys_id,number,name,short_description o=- ob=-"
        ]
    );
}

#[tokio::test]
async fn bulk_real_run_without_expected_count_is_refused_before_any_request() {
    let fake = Fake::new(vec![]);
    for delete in [false, true] {
        let (done, _) = bulk(
            delete,
            &fake,
            &update_args(json!({"dry_run": false})),
            false,
        )
        .await;
        assert!(
            err_text(&done).contains("expected_count is required"),
            "{}",
            err_text(&done)
        );
        assert_eq!(done.outcome, MutationOutcome::NotSent);
    }
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn bulk_count_mismatch_is_refused_with_zero_writes() {
    let fake = Fake::new(vec![Ok(json!(4))]);
    let args = update_args(json!({"dry_run": false, "expected_count": 3}));
    let (done, _) = bulk(false, &fake, &args, false).await;
    let text = err_text(&done);
    assert!(
        text.contains("matches 4 records") || text.contains("now matches 4"),
        "{text}"
    );
    assert!(
        text.contains("expected_count is 3") && text.contains("Nothing was changed"),
        "{text}"
    );
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert_eq!(fake.calls(), ["COUNT incident q=active=true"]);
}

#[tokio::test]
async fn bulk_collected_set_that_differs_from_expected_count_is_refused() {
    let fake = Fake::new(vec![Ok(json!(2)), Ok(id_rows(&[hex_id(1)]))]);
    let args = update_args(json!({"dry_run": false, "expected_count": 2}));
    let (done, _) = bulk(false, &fake, &args, false).await;
    let text = err_text(&done);
    assert!(
        text.contains("returned 1 sys_ids but expected_count is 2"),
        "{text}"
    );
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert!(writes(&fake).is_empty());
}

#[tokio::test]
async fn bulk_over_the_cap_is_refused_in_dry_run_and_real_run() {
    for extra in [json!({}), json!({"dry_run": false, "expected_count": 1000})] {
        let fake = Fake::new(vec![Ok(json!(1001))]);
        let (done, _) = bulk(true, &fake, &update_args(extra), false).await;
        let text = err_text(&done);
        assert!(
            text.contains("matches 1001 records") && text.contains("Narrow the query"),
            "{text}"
        );
        assert_eq!(done.outcome, MutationOutcome::NotSent);
        assert_eq!(fake.calls().len(), 1);
    }
}

#[tokio::test]
async fn bulk_rejects_blank_query_and_sys_id_or_empty_data_before_any_request() {
    let fake = Fake::new(vec![]);
    for (delete, args, needle) in [
        (
            false,
            update_args(json!({"query": "  \t"})),
            "query must be",
        ),
        (true, update_args(json!({"query": ""})), "query must be"),
        (
            false,
            update_args(json!({"data": {"sys_id": ID1, "state": "7"}})),
            "must not contain sys_id",
        ),
        (
            false,
            update_args(json!({"data": {}})),
            "at least one field",
        ),
        (
            false,
            update_args(json!({"expected_count": 1001})),
            "expected_count must be",
        ),
        (false, update_args(json!({"table": "bad table"})), "table"),
    ] {
        let (done, _) = bulk(delete, &fake, &args, false).await;
        let text = err_text(&done);
        assert!(text.contains(needle), "{args}: {text}");
        assert_eq!(done.outcome, MutationOutcome::NotSent);
    }
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn bulk_delete_deletes_exactly_the_collected_ids_in_order() {
    let ids: Vec<String> = (1..=3).map(hex_id).collect();
    let fake = Fake::new(vec![
        Ok(json!(3)),
        Ok(id_rows(&ids)),
        Ok(json!([])),
        Ok(json!({})),
        Ok(json!({})),
        Ok(json!({})),
    ]);
    let args = json!({"table": "incident", "query": "active=false", "dry_run": false, "expected_count": 3});
    let (done, seen) = bulk(true, &fake, &args, false).await;
    assert_eq!(
        writes(&fake),
        ids.iter()
            .map(|id| format!("DELETE incident/{id}"))
            .collect::<Vec<_>>()
    );
    let text = ok_text(&done);
    assert!(
        text.starts_with("Bulk delete completed:") && text.contains("\"deleted_count\": 3"),
        "{text}"
    );
    assert_eq!(done.outcome, MutationOutcome::Committed);
    assert_eq!(done.ops.len(), 1);
    assert!(
        seen.iter()
            .any(|(_, _, m)| m.starts_with("Complete: all 3 records deleted"))
    );
}

#[tokio::test]
async fn bulk_collects_every_page_before_the_first_write() {
    let ids: Vec<String> = (1..=501).map(hex_id).collect();
    let mut answers = vec![
        Ok(json!(501)),
        Ok(id_rows(&ids[..500])),
        Ok(id_rows(&ids[500..])),
        Ok(json!([])),
    ];
    answers.extend((0..501).map(|_| Ok(json!({}))));
    let fake = Fake::new(answers);
    let args = update_args(json!({"dry_run": false, "expected_count": 501, "progress": false}));
    let (done, _) = bulk(false, &fake, &args, false).await;
    let calls = fake.calls();
    assert_eq!(calls[0], "COUNT incident q=active=true");
    for (call, offset) in [(1, 0), (2, 500), (3, 1000)] {
        assert_eq!(
            calls[call],
            format!("GET incident q=active=true^ORDERBYsys_id l=500 f=sys_id o={offset} ob=-")
        );
    }
    assert!(calls[4..].iter().all(|c| c.starts_with("PUT incident/")));
    assert_eq!(calls.len(), 4 + 501);
    assert_eq!(calls[4], format!("PUT incident/{}", ids[0]));
    assert_eq!(calls[504], format!("PUT incident/{}", ids[500]));
    assert!(ok_text(&done).contains("\"updated_count\": 501"));
}

#[tokio::test]
async fn bulk_stop_on_error_reports_what_already_changed() {
    let ids: Vec<String> = (1..=3).map(hex_id).collect();
    let fake = Fake::new(vec![
        Ok(json!(3)),
        Ok(id_rows(&ids)),
        Ok(json!([])),
        Ok(json!({})),
        Err(http(403, "403 ACL exception")),
    ]);
    let args = update_args(json!({"dry_run": false, "expected_count": 3, "stop_on_error": true}));
    let (done, _) = bulk(false, &fake, &args, false).await;
    assert_eq!(writes(&fake).len(), 2);
    let text = err_text(&done);
    assert!(
        text.contains("stopped at the first error")
            && text.contains("1 records were not attempted"),
        "{text}"
    );
    assert!(
        text.contains(&format!("\"updated_sys_ids\": [\n    \"{}\"", ids[0])),
        "{text}"
    );
    assert!(
        text.contains(&ids[1]) && text.contains("403 ACL exception"),
        "{text}"
    );
    assert!(text.contains("Do not re-run this call blindly"), "{text}");
    assert_eq!(done.outcome, MutationOutcome::PartiallyCommitted);
}

#[tokio::test]
async fn bulk_continues_past_failures_by_default_and_lists_them() {
    let ids: Vec<String> = (1..=3).map(hex_id).collect();
    let fake = Fake::new(vec![
        Ok(json!(3)),
        Ok(id_rows(&ids)),
        Ok(json!([])),
        Err(http(404, "404 gone")),
        Ok(json!({})),
        Ok(json!({})),
    ]);
    let args = json!({"table": "incident", "query": "active=false", "dry_run": false, "expected_count": 3});
    let (done, _) = bulk(true, &fake, &args, false).await;
    assert_eq!(writes(&fake).len(), 3);
    let text = err_text(&done);
    assert!(
        text.contains("completed with errors")
            && text.contains("\"deleted_count\": 2")
            && text.contains("404 gone"),
        "{text}"
    );
    assert_eq!(done.outcome, MutationOutcome::PartiallyCommitted);
}

#[tokio::test]
async fn bulk_cancellation_before_any_write_is_a_clean_cancel() {
    let ids: Vec<String> = (1..=2).map(hex_id).collect();
    let fake = Fake::new(vec![Ok(json!(2))]);
    let args = update_args(json!({"dry_run": false, "expected_count": 2}));
    let (done, _) = bulk(false, &fake, &args, true).await;
    assert!(matches!(done.result, Err(ToolError::Cancelled)));
    assert!(writes(&fake).is_empty());
    drop(ids);
}
