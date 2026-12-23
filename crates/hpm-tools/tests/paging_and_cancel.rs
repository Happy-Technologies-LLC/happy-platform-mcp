//! Offset paging under ACLs, the outcome of an upsert whose write timed out, and
//! a cancelled transactional batch, end to end through the tool against the stub
//! ServiceNow instance.

#[allow(dead_code, reason = "support is shared with the golden tests")]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use support::harness::{self, World};
use support::http::Described;
use support::scenarios::Scenario;
use support::stub_sn::{Answer, Body, json_answer, sys_id};

const COUNT_PATH: &str = "/api/now/stats/incident";
const TABLE_PATH: &str = "/api/now/table/incident";

fn page(rows: &[String], total: usize) -> Answer {
    let rows: Vec<Value> = rows.iter().map(|id| json!({"sys_id": id})).collect();
    Answer {
        status: 200,
        body: Body::Json(json!({"result": rows})),
        headers: vec![("x-total-count".into(), total.to_string())],
    }
}

fn counted(count: usize) -> Answer {
    json_answer(
        200,
        json!({"result": {"stats": {"count": count.to_string()}}}),
    )
}

async fn call(sc: Scenario, tool: &str, args: Value) -> (String, bool, Vec<Described>) {
    let world = World::start().await;
    let r = harness::call_tool(&world, "paging/call", sc, tool, args)
        .await
        .expect("call");
    let result = &r.response["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    (text, result["isError"] == true, r.outbound)
}

fn table_reads(outbound: &[Described]) -> Vec<&Described> {
    outbound
        .iter()
        .filter(|r| r.method == "GET" && r.path == TABLE_PATH)
        .collect()
}

#[tokio::test]
async fn bulk_reads_past_a_short_middle_page() {
    let ids: Vec<String> = (1..=3).map(|n| sys_id("page", n)).collect();
    let served = ids.clone();
    let sc = Scenario {
        stub: Some(Arc::new(move |req, _| {
            if req.method == "GET" && req.path == COUNT_PATH {
                return Some(counted(3));
            }
            if req.method != "GET" || req.path != TABLE_PATH {
                return None;
            }
            // ACLs hid all but two rows of the first 500-row page.
            Some(match req.query_value("sysparm_offset") {
                Some("0") => page(&served[..2], 501),
                Some("500") => page(&served[2..], 501),
                _ => page(&[], 501),
            })
        })),
        ..Scenario::default()
    };
    let (text, is_error, outbound) = call(
        sc,
        "SN-Bulk-Update",
        json!({"table": "incident", "query": "active=true", "data": {"state": "2"},
               "dry_run": false, "expected_count": 3, "progress": false}),
    )
    .await;
    assert!(!is_error, "{text}");
    assert!(text.contains("\"updated_count\": 3"), "{text}");
    let offsets: Vec<_> = table_reads(&outbound)
        .iter()
        .map(|r| r.query_value("sysparm_offset"))
        .collect();
    assert_eq!(offsets, [Some("0"), Some("500")]);
}

#[tokio::test]
async fn moving_records_by_time_range_reads_past_a_short_page() {
    let ids: Vec<String> = (1..=2).map(|n| sys_id("page", n)).collect();
    let served = ids.clone();
    let sc = Scenario {
        stub: Some(Arc::new(move |req, _| {
            if req.method != "GET" || req.path != "/api/now/table/sys_update_xml" {
                return None;
            }
            // Keyset pages: the total counts what is left after the cursor.
            let query = req.query_value("sysparm_query").unwrap_or("");
            Some(if query.contains(&format!("^sys_id>{}", served[0])) {
                page(&served[1..], 1)
            } else {
                page(&served[..1], 1001)
            })
        })),
        ..Scenario::default()
    };
    let (text, is_error, outbound) = call(
        sc,
        "SN-Move-Records-To-Update-Set",
        json!({"update_set_id": sys_id("sys_update_set", 1), "progress": false,
               "time_range": {"start": "2026-01-01 00:00:00", "end": "2026-01-02 00:00:00"}}),
    )
    .await;
    assert!(!is_error, "{text}");
    for id in &ids {
        let target = format!("/api/now/table/sys_update_xml/{id}");
        assert!(
            outbound
                .iter()
                .any(|r| r.method != "GET" && r.path == target),
            "{id} was not moved: {text}"
        );
    }
}

#[tokio::test]
async fn bulk_keeps_the_querys_own_order_and_adds_sys_id_order_otherwise() {
    for (query, sent) in [
        ("active=true^ORDERBYnumber", "active=true^ORDERBYnumber"),
        ("active=true", "active=true^ORDERBYsys_id"),
    ] {
        let sc = Scenario {
            stub: Some(Arc::new(|req, _| {
                (req.path == COUNT_PATH).then(|| counted(1))
            })),
            ..Scenario::default()
        };
        let (text, is_error, outbound) = call(
            sc,
            "SN-Bulk-Delete",
            json!({"table": "incident", "query": query}),
        )
        .await;
        assert!(!is_error, "{text}");
        let reads = table_reads(&outbound);
        assert_eq!(reads.len(), 1, "{text}");
        assert_eq!(reads[0].query_value("sysparm_query"), Some(sent));
        assert_eq!(reads[0].query_value("sysparm_order_by"), None);
    }
}

#[tokio::test]
async fn upsert_reports_a_gateway_timeout_on_a_write_as_unknown() {
    let sc = Scenario {
        stub: Some(Arc::new(|req, _| {
            let rows = |rows: Value| {
                let total = rows.as_array().map_or(0, Vec::len);
                let mut answer = json_answer(200, json!({"result": rows}));
                answer
                    .headers
                    .push(("x-total-count".into(), total.to_string()));
                Some(answer)
            };
            let query = req.query_value("sysparm_query").unwrap_or("");
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/api/now/table/sys_db_object") => {
                    rows(json!([{"name": "incident", "super_class": ""}]))
                }
                ("GET", "/api/now/table/sys_dictionary") if query.contains("elementISEMPTY") => {
                    rows(json!([{"name": "incident", "attributes": ""}]))
                }
                ("GET", "/api/now/table/sys_dictionary") => rows(json!([
                    {"name": "incident", "element": "short_description",
                     "internal_type": "string", "reference": ""}
                ])),
                ("GET", TABLE_PATH) => rows(json!([])),
                ("POST", TABLE_PATH) => Some(json_answer(
                    504,
                    json!({"error": {"message": "Gateway Timeout"}}),
                )),
                _ => None,
            }
        })),
        ..Scenario::default()
    };
    let (text, _, outbound) = call(
        sc,
        "SN-Upsert-Records",
        json!({"table_name": "incident", "key_fields": ["short_description"],
               "records": [{"short_description": "a"}]}),
    )
    .await;
    assert!(
        outbound
            .iter()
            .any(|r| r.method == "POST" && r.path == TABLE_PATH),
        "{text}"
    );
    assert!(text.contains("\"outcome\": \"unknown\""), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_transactional_batch_deletes_what_it_created() {
    let (cancel, cancel_when) = tokio::sync::mpsc::unbounded_channel();
    let posts = AtomicUsize::new(0);
    let sc = Scenario {
        stub: Some(Arc::new(move |req, _| {
            if req.method == "POST" && posts.fetch_add(1, Ordering::SeqCst) == 1 {
                // Cancel while the second create is in flight, and answer it
                // only after the server has had time to see the cancel.
                let _ = cancel.send(());
                std::thread::sleep(Duration::from_millis(500));
            }
            None
        })),
        ..Scenario::default()
    };
    let world = World::start().await;
    let op = |text: &str| json!({"table": "incident", "data": {"short_description": text}});
    let outbound = harness::cancel_tool(
        &world,
        "paging/cancel",
        sc,
        "SN-Batch-Create",
        json!({"operations": [op("a"), op("b"), op("c")], "progress": false}),
        cancel_when,
        4,
    )
    .await
    .expect("call");
    let methods: Vec<&str> = outbound.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["POST", "POST", "DELETE", "DELETE"]);
}
