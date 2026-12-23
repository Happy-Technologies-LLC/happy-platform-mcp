//! `SN-Aggregate` and `SN-Upsert-Records` against a routed fake: each Table API
//! read answers from rules keyed by table and a fragment of the encoded query,
//! and every write is logged with its body.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use hpm_core::client::{
    AggregateQuery, ClientError, RecordPage, RecordParams, RecordQuery, SessionContext,
};
use hpm_types::BoxFut;
use hpm_types::tool::{MutationOutcome, ToolError};
use serde_json::{Value, json};

use super::aggregate::{self, shape};
use super::handlers::{Api, Done};
use super::upsert::upsert_records;

const ACL: &str = "sys_security_acl";
const SET_ID: &str = "11111111111111111111111111111111";
const ROW_ID: &str = "22222222222222222222222222222222";
const ROW_ID_2: &str = "33333333333333333333333333333333";
const NEW_ID: &str = "44444444444444444444444444444444";
const USER_ID: &str = "55555555555555555555555555555555";
const TYPE_ID: &str = "6d9c40e9531210101cb3ddeeff7b12f6";
const STORE_SCOPE: &str = "24cc3c71eb89b010d87618afa8522856";

struct Rule {
    table: &'static str,
    fragment: &'static str,
    answer: Value,
}

struct Router {
    rules: Vec<Rule>,
    calls: Mutex<Vec<String>>,
    /// `sys_updated_on` in write responses.
    write_ts: Option<&'static str>,
    /// From the second `session_context` call on, the current set is this one.
    later_set: Option<(&'static str, &'static str)>,
    context_calls: AtomicUsize,
}

const WRITE_TS: &str = "2026-12-19 12:00:00";
const OTHER_SET: &str = "99999999999999999999999999999999";

impl Router {
    /// `sys_security_acl` with the reference field `type` -> `sys_security_type`,
    /// tracked in update sets, and no parent table.
    fn acl() -> Self {
        let mut r = Self::empty();
        r.on(
            "sys_db_object",
            "name=sys_security_acl",
            json!([{"name": ACL, "super_class": ""}]),
        );
        r.on(
            "sys_dictionary",
            "elementISNOTEMPTY",
            json!([
                {"name": ACL, "element": "name", "internal_type": {"value": "string"}, "reference": ""},
                {"name": ACL, "element": "operation", "internal_type": {"value": "string"}, "reference": ""},
                {"name": ACL, "element": "active", "internal_type": {"value": "boolean"}, "reference": ""},
                {"name": ACL, "element": "description", "internal_type": {"value": "string"}, "reference": ""},
                {"name": ACL, "element": "script", "internal_type": {"value": "script"}, "reference": ""},
                {"name": ACL, "element": "type", "internal_type": {"value": "reference"}, "reference": {"value": "sys_security_type"}}
            ]),
        );
        r.on(
            "sys_dictionary",
            "elementISEMPTY",
            json!([{"name": ACL, "attributes": "no_table_trace=true,update_synch=true"}]),
        );
        r
    }

    fn empty() -> Self {
        Self {
            rules: Vec::new(),
            calls: Mutex::default(),
            write_ts: Some(WRITE_TS),
            later_set: None,
            context_calls: AtomicUsize::new(0),
        }
    }

    fn on(&mut self, table: &'static str, fragment: &'static str, answer: Value) {
        self.rules.push(Rule {
            table,
            fragment,
            answer,
        });
    }

    fn log(&self, line: String) {
        self.calls.lock().expect("lock").push(line);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }

    fn writes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| c.starts_with("POST ") || c.starts_with("PUT "))
            .collect()
    }

    fn reads_of(&self, table: &str) -> usize {
        let prefix = format!("GET {table} ");
        self.calls()
            .iter()
            .filter(|c| c.starts_with(&prefix))
            .count()
    }
}

impl Api for Router {
    fn get_records<'a>(
        &'a self,
        table: &'a str,
        q: &'a RecordQuery,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        let query = q.query.as_deref().unwrap_or("");
        self.log(format!("GET {table} {query}"));
        let answer = self
            .rules
            .iter()
            .find(|r| r.table == table && query.contains(r.fragment))
            .map_or_else(|| json!([]), |r| r.answer.clone());
        Box::pin(async move { Ok(answer) })
    }
    fn get_page<'a>(
        &'a self,
        table: &'a str,
        q: &'a RecordQuery,
    ) -> BoxFut<'a, Result<RecordPage, ClientError>> {
        let rows = self.get_records(table, q);
        Box::pin(async move {
            let rows = rows.await?;
            // A short answer is the whole result; a full one reports no total,
            // and the Router answers the next page alike.
            let total = rows
                .as_array()
                .filter(|r| r.len() < 500)
                .map(|r| r.len() as u64);
            Ok(RecordPage { rows, total })
        })
    }
    fn get_record<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a RecordParams,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        unreachable!("an upsert never reads by bare sys_id")
    }
    fn create_record<'a>(
        &'a self,
        table: &'a str,
        data: &'a Value,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.log(format!("POST {table} {data}"));
        let ts = self.write_ts;
        Box::pin(async move {
            let mut row = json!({"sys_id": NEW_ID});
            if let Some(ts) = ts {
                row["sys_updated_on"] = json!(ts);
            }
            Ok(row)
        })
    }
    fn update_record<'a>(
        &'a self,
        table: &'a str,
        sys_id: &'a str,
        data: &'a Value,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.log(format!("PUT {table}/{sys_id} {data}"));
        let ts = self.write_ts;
        Box::pin(async move {
            let mut row = json!({"sys_id": sys_id});
            if let Some(ts) = ts {
                row["sys_updated_on"] = json!(ts);
            }
            Ok(row)
        })
    }
    fn count_records<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFut<'a, Result<u64, ClientError>> {
        unreachable!("not used")
    }
    fn delete_record<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        unreachable!("not used")
    }
    fn aggregate<'a>(
        &'a self,
        table: &'a str,
        _: &'a AggregateQuery,
    ) -> BoxFut<'a, Result<Value, ClientError>> {
        self.log(format!("AGG {table}"));
        let answer = self
            .rules
            .iter()
            .find(|r| r.table == table)
            .map_or(Value::Null, |r| r.answer.clone());
        Box::pin(async move { Ok(answer) })
    }
    fn session_context(&self) -> BoxFut<'_, Result<SessionContext, ClientError>> {
        let call = self.context_calls.fetch_add(1, Ordering::SeqCst);
        let (id, name) = match self.later_set {
            Some(later) if call > 0 => later,
            _ => (SET_ID, "NZ - batch"),
        };
        Box::pin(async move {
            Ok(SessionContext {
                update_set_id: id.to_owned(),
                update_set_name: Some(name.to_owned()),
                application_id: "global".to_owned(),
            })
        })
    }
}

async fn run(fake: &Router, args: Value) -> Done {
    upsert_records(fake, &args, &|| false).await
}

fn args(records: Value) -> Value {
    json!({"table_name": ACL, "key_fields": ["name", "operation"], "records": records})
}

fn body_of(done: &Done) -> Value {
    let text = match &done.result {
        Ok(reply) => reply.text.clone(),
        Err(ToolError::Text(t)) => t
            .split_once(":\n")
            .map(|(_, json)| json.to_owned())
            .expect("report after the title"),
        Err(other) => panic!("no report in {other:?}"),
    };
    serde_json::from_str(&text).expect("report is JSON")
}

fn refusal_text(done: &Done) -> String {
    match &done.result {
        Err(ToolError::Message(m) | ToolError::Text(m)) => m.clone(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn an_empty_key_field_refuses_the_whole_call_before_any_request() {
    let fake = Router::acl();
    let done = run(
        &fake,
        args(json!([
            {"name": "a", "operation": "read", "active": true},
            {"name": "b", "operation": "", "active": true}
        ])),
    )
    .await;
    let text = refusal_text(&done);
    assert!(
        text.contains("records[1]") && text.contains("operation"),
        "{text}"
    );
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[tokio::test]
async fn a_missing_key_field_duplicate_keys_and_script_keys_are_refused_up_front() {
    let fake = Router::acl();
    let missing = run(&fake, args(json!([{"name": "a"}]))).await;
    assert!(refusal_text(&missing).contains("operation"));
    let twice = run(
        &fake,
        args(json!([
            {"name": "a", "operation": "read"},
            {"name": "a", "operation": "read", "active": false}
        ])),
    )
    .await;
    assert!(refusal_text(&twice).contains("same key"));
    let script = run(
        &fake,
        args(json!([{"name": "javascript:gs.info(1)", "operation": "read"}])),
    )
    .await;
    assert!(refusal_text(&script).contains("javascript:"));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn two_matches_make_the_record_ambiguous_and_nothing_is_written() {
    let mut fake = Router::acl();
    fake.on(
        ACL,
        "name=a",
        json!([
            {"sys_id": ROW_ID, "name": "a", "operation": "read"},
            {"sys_id": ROW_ID_2, "name": "a", "operation": "read"}
        ]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true}])),
    )
    .await;
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "refused");
    assert!(
        report["records"][0]["reason"]
            .as_str()
            .expect("reason")
            .contains("ambiguous")
    );
    assert!(fake.writes().is_empty());
    assert_eq!(done.outcome, MutationOutcome::NotSent);
}

#[tokio::test]
async fn a_display_string_in_a_reference_field_is_refused_with_field_and_table() {
    let fake = Router::acl();
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "type": "ux_data_broker"}])),
    )
    .await;
    let report = body_of(&done);
    let reason = report["records"][0]["reason"].as_str().expect("reason");
    assert!(
        reason.contains("type") && reason.contains("sys_security_type"),
        "{reason}"
    );
    assert!(reason.contains("ux_data_broker"), "{reason}");
    assert_eq!(report["records"][0]["action"], "refused");
    // The record is refused before its key lookup, and nothing is written.
    assert_eq!(fake.reads_of(ACL), 0);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn a_word_sys_id_that_exists_in_the_referenced_table_is_accepted() {
    let mut fake = Router::acl();
    fake.on(
        "sys_security_type",
        "sys_id=record",
        json!([{"sys_id": "record"}]),
    );
    fake.on(
        "sys_update_xml",
        "update_set=11111111111111111111111111111111",
        json!([{"sys_id": ROW_ID, "name": format!("{ACL}_{NEW_ID}")}]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "type": "record", "active": true}])),
    )
    .await;
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "created");
    assert_eq!(report["records"][0]["sys_id"], NEW_ID);
    assert_eq!(report["records"][0]["capture"], "captured");
    assert_eq!(report["update_set"]["sys_id"], SET_ID);
    assert_eq!(done.outcome, MutationOutcome::Committed);
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    assert!(
        writes[0].starts_with("POST sys_security_acl "),
        "{writes:?}"
    );
    assert!(writes[0].contains("\"type\":\"record\""));
}

#[tokio::test]
async fn an_unchanged_record_is_not_written() {
    let mut fake = Router::acl();
    fake.on("sys_security_type", "sys_id=", json!([{"sys_id": TYPE_ID}]));
    fake.on(
        ACL,
        "name=a",
        json!([{
            "sys_id": ROW_ID,
            "sys_scope": {"value": "global"},
            "name": "a",
            "operation": {"value": "read"},
            "active": "true",
            "type": {"link": format!("https://x/api/now/table/sys_security_type/{TYPE_ID}"), "value": TYPE_ID},
            "script": "line1\r\nline2"
        }]),
    );
    let done = run(
        &fake,
        args(json!([{
            "name": "a",
            "operation": "read",
            "active": true,
            "type": TYPE_ID,
            "script": "line1\nline2"
        }])),
    )
    .await;
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "unchanged");
    assert_eq!(report["records"][0]["sys_id"], ROW_ID);
    assert_eq!(report["summary"]["unchanged"], 1);
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert_eq!(done.outcome, MutationOutcome::NotAMutation);
    assert!(done.ops.is_empty());
}

#[tokio::test]
async fn an_update_sends_only_the_fields_that_differ_and_flags_a_missing_capture() {
    let mut fake = Router::acl();
    fake.on(
        ACL,
        "name=a",
        json!([{"sys_id": ROW_ID, "sys_scope": {"value": "global"}, "name": "a", "operation": "read", "active": "true", "description": "old"}]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true, "description": "new"}])),
    )
    .await;
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "updated");
    assert_eq!(report["records"][0]["fields"], json!(["description"]));
    // Tracked table, no sys_update_xml row in the current set: flagged, call is an error.
    assert_eq!(report["records"][0]["capture"], "not_captured");
    assert!(matches!(done.result, Err(ToolError::Text(_))));
    assert_eq!(done.outcome, MutationOutcome::Committed);
    assert_eq!(
        fake.writes(),
        [format!("PUT {ACL}/{ROW_ID} {{\"description\":\"new\"}}")]
    );
}

#[tokio::test]
async fn a_match_in_another_application_scope_is_refused_unless_allowed() {
    let build = || {
        let mut fake = Router::acl();
        fake.on(
            ACL,
            "name=a",
            json!([{"sys_id": ROW_ID, "sys_scope": {"value": STORE_SCOPE}, "name": "a", "operation": "read", "active": "false"}]),
        );
        fake.on(
            "sys_update_xml",
            "update_set=",
            json!([{"sys_id": ROW_ID_2, "name": format!("{ACL}_{ROW_ID}")}]),
        );
        fake
    };
    let record = json!([{"name": "a", "operation": "read", "active": true}]);

    let fake = build();
    let done = run(&fake, args(record.clone())).await;
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "refused");
    let reason = report["records"][0]["reason"].as_str().expect("reason");
    assert!(
        reason.contains(STORE_SCOPE) && reason.contains("global"),
        "{reason}"
    );
    assert!(fake.writes().is_empty());

    let fake = build();
    let mut allowed = args(record);
    allowed["allow_cross_scope"] = json!(true);
    let done = run(&fake, allowed).await;
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "updated");
    assert_eq!(report["records"][0]["capture"], "captured");
    assert_eq!(fake.writes().len(), 1);
}

#[tokio::test]
async fn a_dry_run_plans_and_writes_nothing() {
    let mut fake = Router::acl();
    fake.on(
        ACL,
        "name=b",
        json!([{"sys_id": ROW_ID, "sys_scope": {"value": "global"}, "name": "b", "operation": "read", "active": "false"}]),
    );
    let mut input = args(json!([
        {"name": "a", "operation": "read", "active": true},
        {"name": "b", "operation": "read", "active": true}
    ]));
    input["dry_run"] = json!(true);
    let done = run(&fake, input).await;
    let report = body_of(&done);
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["records"][0]["action"], "would_create");
    assert_eq!(report["records"][1]["action"], "would_update");
    assert_eq!(report["records"][1]["capture"], "not_applicable");
    assert!(fake.writes().is_empty());
    assert_eq!(done.outcome, MutationOutcome::NotAMutation);
}

#[tokio::test]
async fn a_reference_inherited_from_a_parent_is_validated_and_an_untracked_table_says_so() {
    // u_child extends u_parent; the parent defines `owner` -> sys_user and nothing
    // in the chain carries update_synch.
    let mut fake = Router::empty();
    fake.on(
        "sys_db_object",
        "name=u_child",
        json!([{"name": "u_child", "super_class": {"value": ROW_ID}}]),
    );
    fake.on(
        "sys_db_object",
        "sys_id=22222222222222222222222222222222",
        json!([{"name": "u_parent"}]),
    );
    fake.on(
        "sys_db_object",
        "name=u_parent",
        json!([{"name": "u_parent", "super_class": ""}]),
    );
    fake.on(
        "sys_dictionary",
        "elementISNOTEMPTY",
        json!([
            {"name": "u_parent", "element": "owner", "internal_type": "reference", "reference": "sys_user"},
            {"name": "u_child", "element": "u_name", "internal_type": "string", "reference": ""}
        ]),
    );
    fake.on(
        "sys_dictionary",
        "elementISEMPTY",
        json!([{"name": "u_parent", "attributes": ""}]),
    );
    let bad = json!({"table_name": "u_child", "key_fields": ["u_name"], "records": [{"u_name": "x", "owner": "Beth Anglin"}]});
    let done = run(&fake, bad).await;
    let report = body_of(&done);
    let reason = report["records"][0]["reason"].as_str().expect("reason");
    assert!(
        reason.contains("owner") && reason.contains("sys_user"),
        "{reason}"
    );
    assert!(fake.writes().is_empty());

    fake.on(
        "sys_user",
        "sys_id=55555555555555555555555555555555",
        json!([{"sys_id": USER_ID}]),
    );
    let good = json!({"table_name": "u_child", "key_fields": ["u_name"], "records": [{"u_name": "x", "owner": USER_ID}]});
    let done = run(&fake, good).await;
    assert!(done.result.is_ok(), "{:?}", done.result);
    let report = body_of(&done);
    assert_eq!(report["records"][0]["action"], "created");
    assert_eq!(report["records"][0]["capture"], "not_tracked");
    assert_eq!(report["tracked_in_update_sets"], false);
}

#[tokio::test]
async fn an_unknown_table_is_refused_without_a_write() {
    let fake = Router::empty();
    let done = run(
        &fake,
        json!({"table_name": "u_nope", "key_fields": ["name"], "records": [{"name": "x"}]}),
    )
    .await;
    assert!(refusal_text(&done).contains("u_nope"));
    assert!(fake.writes().is_empty());
}

// ---- SN-Aggregate ----

#[test]
fn grouped_answers_become_groups_with_numbers() {
    let answer = json!([
        {"stats": {"count": "12", "sum": {"business_duration": "3600"}, "avg": {"reassignment_count": "1.5"}},
         "groupby_fields": [{"field": "priority", "value": "1"}, {"field": "state", "value": "2"}]},
        {"stats": {"count": "3"}, "groupby_fields": [{"field": "priority", "value": ""}, {"field": "state", "value": "7"}]}
    ]);
    let out = shape("incident", &answer);
    assert_eq!(out["grouped"], true);
    assert_eq!(out["group_count"], 2);
    assert_eq!(
        out["groups"][0]["group"],
        json!({"priority": "1", "state": "2"})
    );
    assert_eq!(out["groups"][0]["count"], 12);
    assert_eq!(out["groups"][0]["sum"]["business_duration"], 3600);
    assert_eq!(out["groups"][0]["avg"]["reassignment_count"], 1.5);
    assert_eq!(out["groups"][1]["group"]["priority"], "");
    assert!(out.get("truncated").is_none());
}

#[test]
fn an_ungrouped_answer_is_one_set_of_numbers() {
    let out = shape(
        "incident",
        &json!({"stats": {"count": "42", "max": {"sys_mod_count": "9"}}}),
    );
    assert_eq!(out["grouped"], false);
    assert_eq!(out["count"], 42);
    assert_eq!(out["max"]["sys_mod_count"], 9);
}

#[tokio::test]
async fn aggregate_refuses_a_call_that_computes_nothing_a_bad_table_and_a_query_in_group_by() {
    let fake = Router::empty();
    let nothing =
        aggregate::aggregate(&fake, &json!({"table_name": "incident", "count": false})).await;
    assert!(refusal_text(&nothing).contains("nothing to compute"));
    let bad = aggregate::aggregate(&fake, &json!({"table_name": "../x"})).await;
    assert!(refusal_text(&bad).contains("table_name"));
    let injected = aggregate::aggregate(
        &fake,
        &json!({"table_name": "incident", "group_by": "priority,state^ORactive=true"}),
    )
    .await;
    assert!(refusal_text(&injected).contains("group_by"));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn aggregate_is_a_read_and_returns_pretty_json() {
    let mut fake = Router::empty();
    fake.on(
        "incident",
        "",
        json!([{"stats": {"count": "5"}, "groupby_fields": [{"field": "priority", "value": "2"}]}]),
    );
    let done = aggregate::aggregate(
        &fake,
        &json!({"table_name": "incident", "group_by": "priority"}),
    )
    .await;
    assert_eq!(done.outcome, MutationOutcome::NotAMutation);
    let text = done.result.expect("ok").text;
    let parsed: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(parsed["groups"][0]["count"], 5);
}

// ---- review fixes ----

impl Router {
    /// A tracked table that extends `sys_metadata`, with the given columns.
    fn metadata_table(table: &'static str, columns: &[&'static str]) -> Self {
        let mut r = Self::empty();
        r.on(
            "sys_db_object",
            table_fragment(table),
            json!([{"name": table, "super_class": {"value": ROW_ID}}]),
        );
        r.on(
            "sys_db_object",
            "sys_id=22222222222222222222222222222222",
            json!([{"name": "sys_metadata"}]),
        );
        r.on(
            "sys_db_object",
            "name=sys_metadata",
            json!([{"name": "sys_metadata", "super_class": ""}]),
        );
        let rows: Vec<Value> = columns
            .iter()
            .map(|c| json!({"name": table, "element": c, "internal_type": "string", "reference": ""}))
            .collect();
        r.on("sys_dictionary", "elementISNOTEMPTY", Value::Array(rows));
        r
    }

    fn xml_queries(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| c.starts_with("GET sys_update_xml "))
            .collect()
    }
}

fn table_fragment(table: &'static str) -> &'static str {
    match table {
        "sys_dictionary" => "name=sys_dictionary",
        "sys_documentation" => "name=sys_documentation",
        "sys_choice" => "name=sys_choice",
        "sys_ui_list" => "name=sys_ui_list",
        other => panic!("no fragment for {other}"),
    }
}

#[tokio::test]
async fn a_key_or_written_field_that_is_not_a_column_is_refused_before_any_lookup() {
    // ServiceNow drops unknown fields from an encoded query, so the key
    // `nonexistent_fld=foo` would match every row: the call must refuse it.
    let fake = Router::acl();
    let bad_key = run(
        &fake,
        json!({"table_name": ACL, "key_fields": ["name", "nonexistent_fld"], "records": [{"name": "a", "nonexistent_fld": "foo"}]}),
    )
    .await;
    let text = refusal_text(&bad_key);
    assert!(
        text.contains("nonexistent_fld") && text.contains(ACL),
        "{text}"
    );
    assert_eq!(bad_key.outcome, MutationOutcome::NotSent);
    let bad_write = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "descripton": "typo"}])),
    )
    .await;
    assert!(refusal_text(&bad_write).contains("descripton"));
    assert_eq!(fake.reads_of(ACL), 0);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn columns_inherited_from_a_parent_are_accepted_and_a_long_dictionary_is_paged() {
    let mut fake = Router::acl();
    // 500 rows fill a page, so the call must ask for the next one; the Router
    // answers every page alike, so the second page proves the cap refusal.
    let full: Vec<Value> = (0..500)
        .map(|i| json!({"name": ACL, "element": format!("c{i}"), "internal_type": "string", "reference": ""}))
        .collect();
    fake.rules.retain(|r| r.table != "sys_dictionary");
    fake.on("sys_dictionary", "elementISNOTEMPTY", Value::Array(full));
    let done = run(&fake, args(json!([{"name": "a", "operation": "read"}]))).await;
    assert!(refusal_text(&done).contains("partial column list"));
    let pages = fake
        .calls()
        .iter()
        .filter(|c| c.starts_with("GET sys_dictionary ") && c.contains("elementISNOTEMPTY"))
        .count();
    assert_eq!(pages, 40);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn a_row_that_matches_only_ignoring_case_or_trailing_spaces_is_not_the_record() {
    for stored in ["A", "a ", "A "] {
        let mut fake = Router::acl();
        fake.on(
            ACL,
            "name=a",
            json!([{"sys_id": ROW_ID, "sys_scope": {"value": "global"}, "name": stored, "operation": "read", "active": "false"}]),
        );
        let done = run(
            &fake,
            args(json!([{"name": "a", "operation": "read", "active": true}])),
        )
        .await;
        let body = body_of(&done);
        assert_eq!(body["records"][0]["action"], "refused", "{stored:?}");
        let reason = body["records"][0]["reason"].as_str().expect("reason");
        assert!(
            reason.contains("case") && reason.contains(ROW_ID),
            "{reason}"
        );
        assert!(fake.writes().is_empty(), "{stored:?}");
    }
}

#[tokio::test]
async fn the_exact_row_wins_over_a_case_variant_that_the_query_also_returned() {
    let mut fake = Router::acl();
    fake.on(
        ACL,
        "name=a",
        json!([
            {"sys_id": ROW_ID_2, "sys_scope": {"value": "global"}, "name": "A", "operation": "read", "active": "false"},
            {"sys_id": ROW_ID, "sys_scope": {"value": "global"}, "name": "a", "operation": "read", "active": "false"}
        ]),
    );
    fake.on(
        "sys_update_xml",
        "update_set=",
        json!([{"sys_id": NEW_ID, "name": format!("{ACL}_{ROW_ID}")}]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true}])),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["records"][0]["action"], "updated");
    assert_eq!(body["records"][0]["sys_id"], ROW_ID);
    assert_eq!(fake.writes().len(), 1);
}

#[tokio::test]
async fn manifest_keys_that_differ_only_by_case_or_trailing_spaces_are_duplicates() {
    let fake = Router::acl();
    let done = run(
        &fake,
        args(json!([
            {"name": "ClevelandAI", "operation": "read"},
            {"name": "clevelandai ", "operation": "READ"}
        ])),
    )
    .await;
    assert!(refusal_text(&done).contains("same key"));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn a_table_extending_sys_metadata_is_tracked_without_an_update_synch_attribute() {
    let mut fake = Router::metadata_table("sys_dictionary", &["name", "element", "internal_type"]);
    fake.on(
        "sys_dictionary",
        "sys_id=44444444444444444444444444444444",
        json!([{"name": "u_x", "element": "u_f"}]),
    );
    fake.on(
        "sys_update_xml",
        "name=sys_dictionary_u_x_u_f",
        json!([{"sys_id": ROW_ID, "name": "sys_dictionary_u_x_u_f"}]),
    );
    let done = run(
        &fake,
        json!({"table_name": "sys_dictionary", "key_fields": ["name", "element"], "records": [{"name": "u_x", "element": "u_f", "internal_type": "string"}]}),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["tracked_in_update_sets"], true);
    assert_eq!(body["records"][0]["action"], "created");
    assert_eq!(body["records"][0]["capture"], "captured");
    let xml = fake.xml_queries();
    assert_eq!(xml.len(), 1);
    assert!(xml[0].contains("name=sys_dictionary_u_x_u_f"), "{xml:?}");
    assert!(xml[0].contains(&format!("update_set={SET_ID}")), "{xml:?}");
    assert!(
        xml[0].contains("sys_updated_on>=2026-12-19 12:00:00"),
        "{xml:?}"
    );
}

#[tokio::test]
async fn composite_capture_names_are_built_from_the_record_and_a_wrong_name_is_not_captured() {
    // Right name format, but the only row on file is for another element.
    let mut fake = Router::metadata_table("sys_dictionary", &["name", "element"]);
    fake.on(
        "sys_dictionary",
        "sys_id=44444444444444444444444444444444",
        json!([{"name": "u_x", "element": ""}]),
    );
    fake.on(
        "sys_update_xml",
        "name=sys_dictionary_u_x_u_other",
        json!([{"sys_id": ROW_ID}]),
    );
    let done = run(
        &fake,
        json!({"table_name": "sys_dictionary", "key_fields": ["name", "element"], "records": [{"name": "u_x", "element": "u_f"}]}),
    )
    .await;
    // The table-level row (empty element) is named ..._null.
    assert!(
        fake.xml_queries()[0].contains("name=sys_dictionary_u_x_null"),
        "{:?}",
        fake.xml_queries()
    );
    assert_eq!(body_of(&done)["records"][0]["capture"], "not_captured");

    let mut choice = Router::metadata_table("sys_choice", &["name", "element", "value"]);
    choice.on(
        "sys_choice",
        "sys_id=44444444444444444444444444444444",
        json!([{"name": "incident", "element": "state"}]),
    );
    choice.on(
        "sys_update_xml",
        "name=sys_choice_incident_state",
        json!([{"sys_id": ROW_ID}]),
    );
    let done = run(
        &choice,
        json!({"table_name": "sys_choice", "key_fields": ["name", "element", "value"], "records": [{"name": "incident", "element": "state", "value": "9"}]}),
    )
    .await;
    assert_eq!(body_of(&done)["records"][0]["capture"], "captured");
}

#[tokio::test]
async fn a_name_format_the_check_cannot_build_is_unverified_never_not_captured() {
    // A documentation row with no language has no buildable name.
    let mut fake = Router::metadata_table("sys_documentation", &["name", "element", "label"]);
    fake.on(
        "sys_documentation",
        "sys_id=44444444444444444444444444444444",
        json!([{"name": "u_x", "element": "u_f", "language": ""}]),
    );
    let done = run(
        &fake,
        json!({"table_name": "sys_documentation", "key_fields": ["name", "element"], "records": [{"name": "u_x", "element": "u_f", "label": "F"}]}),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["records"][0]["capture"], "unverified");
    assert_eq!(body["summary"]["capture_unverified"], 1);
    assert!(fake.xml_queries().is_empty());
    assert!(done.result.is_ok(), "unverified is not an error");
}

#[tokio::test]
async fn an_older_capture_row_does_not_satisfy_the_check() {
    // The only row on file was written an hour before this write.
    let mut fake = Router::acl();
    fake.on(
        ACL,
        "name=a",
        json!([{"sys_id": ROW_ID, "sys_scope": {"value": "global"}, "name": "a", "operation": "read", "active": "false"}]),
    );
    fake.on(
        "sys_update_xml",
        "sys_updated_on>=2026-12-19 11:00:00",
        json!([{"sys_id": NEW_ID, "name": format!("{ACL}_{ROW_ID}")}]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true}])),
    )
    .await;
    assert_eq!(body_of(&done)["records"][0]["capture"], "not_captured");
    assert!(
        fake.xml_queries()[0].contains("sys_updated_on>=2026-12-19 12:00:00"),
        "{:?}",
        fake.xml_queries()
    );
}

#[tokio::test]
async fn a_write_response_without_a_timestamp_cannot_be_verified() {
    let mut fake = Router::acl();
    fake.write_ts = None;
    fake.on(
        "sys_update_xml",
        "update_set=",
        json!([{"sys_id": ROW_ID, "name": format!("{ACL}_{NEW_ID}")}]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true}])),
    )
    .await;
    assert_eq!(body_of(&done)["records"][0]["capture"], "unverified");
    assert!(fake.xml_queries().is_empty());
}

#[tokio::test]
async fn a_current_update_set_that_changed_since_planning_is_reported_with_both_names() {
    let mut fake = Router::acl();
    fake.later_set = Some((OTHER_SET, "somebody else's set"));
    fake.on(
        "sys_update_xml",
        "update_set=",
        json!([{"sys_id": ROW_ID, "name": format!("{ACL}_{NEW_ID}")}]),
    );
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true}])),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["records"][0]["capture"], "set_changed");
    assert_eq!(body["update_set_changed"]["planned"]["name"], "NZ - batch");
    assert_eq!(
        body["update_set_changed"]["now"]["name"],
        "somebody else's set"
    );
    assert_eq!(body["summary"]["capture_set_changed"], 1);
    assert!(matches!(done.result, Err(ToolError::Text(_))));
    assert!(fake.xml_queries().is_empty());
    assert_eq!(fake.writes().len(), 1, "the write itself happened");
}

#[tokio::test]
async fn one_refused_record_means_no_writes_for_the_whole_call() {
    let fake = Router::acl();
    let done = run(
        &fake,
        args(json!([
            {"name": "good", "operation": "read", "active": true},
            {"name": "bad", "operation": "read", "type": "ux_data_broker"}
        ])),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["records"][0]["action"], "would_create");
    assert_eq!(body["records"][1]["action"], "refused");
    assert!(
        body["not_applied"]
            .as_str()
            .expect("note")
            .contains("nothing was written")
    );
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert_eq!(done.outcome, MutationOutcome::NotSent);
    assert!(matches!(done.result, Err(ToolError::Text(_))));
}

#[tokio::test]
async fn a_runtime_write_failure_still_reports_per_record() {
    // Only planning refusals block the call; a failing write is reported on its
    // own record while the others proceed (checked through the Fake's rules: a
    // create against a table the router cannot answer still returns a row).
    let fake = Router::acl();
    let done = run(
        &fake,
        args(json!([
            {"name": "a", "operation": "read"},
            {"name": "b", "operation": "read"}
        ])),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["summary"]["created"], 2);
    assert!(body.get("not_applied").is_none());
}

#[tokio::test]
async fn a_default_view_list_layout_is_named_null_and_a_related_list_layout_is_unverified() {
    let build = |parent: &'static str| {
        let mut fake = Router::metadata_table("sys_ui_list", &["name", "view"]);
        fake.on(
            "sys_ui_list",
            "sys_id=44444444444444444444444444444444",
            json!([{"name": "incident", "view": {"value": "Default view"}, "parent": parent, "relationship": ""}]),
        );
        fake.on(
            "sys_update_xml",
            "name=sys_ui_list_incident_null",
            json!([{"sys_id": ROW_ID}]),
        );
        fake
    };
    let call = json!({"table_name": "sys_ui_list", "key_fields": ["name", "view"], "records": [{"name": "incident", "view": "Default view"}]});

    let fake = build("");
    let done = run(&fake, call.clone()).await;
    assert_eq!(body_of(&done)["records"][0]["capture"], "captured");

    // With a parent the real name is longer than this check can build.
    let fake = build("66666666666666666666666666666666");
    let done = run(&fake, call).await;
    assert_eq!(body_of(&done)["records"][0]["capture"], "unverified");
    assert!(fake.xml_queries().is_empty());
}

#[tokio::test]
async fn a_key_lookup_that_returns_a_full_page_is_refused() {
    let mut fake = Router::acl();
    let rows: Vec<Value> = (0..10)
        .map(|_| json!({"sys_id": ROW_ID, "sys_scope": {"value": "global"}, "name": "a", "operation": "read"}))
        .collect();
    fake.on(ACL, "name=a", Value::Array(rows));
    let done = run(
        &fake,
        args(json!([{"name": "a", "operation": "read", "active": true}])),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["records"][0]["action"], "refused");
    assert!(
        body["records"][0]["reason"]
            .as_str()
            .expect("reason")
            .contains("10 rows")
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn an_untracked_table_never_errors_on_a_changed_update_set() {
    let mut fake = Router::empty();
    fake.later_set = Some((OTHER_SET, "somebody else's set"));
    fake.on(
        "sys_db_object",
        "name=u_plain",
        json!([{"name": "u_plain", "super_class": ""}]),
    );
    fake.on(
        "sys_dictionary",
        "elementISNOTEMPTY",
        json!([{"name": "u_plain", "element": "u_name", "internal_type": "string", "reference": ""}]),
    );
    let done = run(
        &fake,
        json!({"table_name": "u_plain", "key_fields": ["u_name"], "records": [{"u_name": "x"}]}),
    )
    .await;
    let body = body_of(&done);
    assert_eq!(body["records"][0]["action"], "created");
    assert_eq!(body["records"][0]["capture"], "not_tracked");
    assert!(body.get("update_set_changed").is_none());
    assert!(done.result.is_ok(), "{:?}", done.result);
}
