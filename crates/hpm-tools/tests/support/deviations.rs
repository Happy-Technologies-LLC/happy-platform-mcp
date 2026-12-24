//! Intentional 7.0 deviations from the immutable 6.2.0 goldens.
//!
//! Each entry names one golden step where 7.0 deliberately behaves differently
//! (an owner rule, not a porting gap). The golden file stays unchanged; the
//! harness compares that step against [`Expected`] instead of the recorded
//! response and outbound requests. Every other step of the golden, and every
//! other golden, is compared exactly.

use serde_json::{Value, json};

use super::stub_sn::sys_id;

/// What 7.0 must do instead of the recorded 6.2.0 behavior.
#[derive(Debug, Clone, Copy)]
pub enum Expected {
    /// JSON-RPC `-32602` (invalid params) before any ServiceNow request, with an
    /// error message that names `arg`, the deviating argument (CO-2: an
    /// unrelated `-32602` must not satisfy the entry).
    InvalidParamsNoOutbound { arg: &'static str },
    /// The recorded outbound requests, then one `DELETE` per created record in
    /// reverse order (#104), and the recorded single error text followed by the
    /// rollback report: the failed operation, the `created` rolled-back records
    /// (reverse order) and nothing that could not be deleted.
    RecordedTextThenRolledBack { created: usize },
    /// The recorded outbound requests, then the user-preference write of #103:
    /// `GET /api/now/ui/user/current_user`, a `GET` of the `apps.current_app`
    /// row (newest first), a `POST` that creates it with the app's sys_id as
    /// value, and a `GET` of the created row by its sys_id as the read-back; and a successful result that says the scope was saved as that
    /// preference.
    RecordedThenPreferenceWrite,
    /// The recorded response and requests, except that the recorded
    /// `sysparm_order_by` (which the Table API ignores) is sent as the `order`
    /// condition at the end of `sysparm_query`.
    RecordedWithOrderInQuery { order: &'static str },
    /// Exactly the first `requests` recorded outbound requests (the golden must
    /// record more than `requests`), then only cookie-session `GET` requests to
    /// the `then` paths (in order), no written files, then an `isError: true`
    /// single text that contains `contains`.
    OutboundPrefixThenErrorText {
        requests: usize,
        then: &'static [&'static str],
        contains: &'static str,
    },
    /// The recorded step with two documented edits: `outbound` turns the
    /// recorded requests into the ones 7.4 sends, and `text` turns the recorded
    /// result text into the one it answers. Everything else (`isError`, files,
    /// notifications) is compared as recorded.
    Rewritten {
        outbound: fn(Vec<Value>) -> Vec<Value>,
        text: fn(&str) -> String,
    },
}

#[derive(Debug)]
pub struct Deviation {
    /// Golden `id` (as recorded in the file).
    pub golden: &'static str,
    pub step: usize,
    pub expected: Expected,
    pub reason: &'static str,
}

pub const DEVIATIONS: &[Deviation] = &[
    Deviation {
        golden: "SN-Create-Workflow/two-activities",
        step: 0,
        expected: Expected::InvalidParamsNoOutbound { arg: "transitions" },
        reason: "6.2.0 accepted numbers for string fields, sent 7 writes, then crashed \
                 (`Cannot read properties of undefined`); owner rule: 7.0 rejects the \
                 schema-invalid input up front with -32602 and sends nothing. The crash \
                 itself is fixed (#100): a valid call reports the created sys_ids \
                 (`tests/hap_3509_fixes.rs`)",
    },
    Deviation {
        golden: "SN-Set-Current-Application/global",
        step: 0,
        expected: Expected::RecordedThenPreferenceWrite,
        reason: "6.2.0 only moved the picker, which lasts for the session (#103); 7.x also \
                 writes the user preference apps.current_app and reads it back",
    },
    Deviation {
        golden: "SN-Set-Current-Application/verified",
        step: 0,
        expected: Expected::RecordedThenPreferenceWrite,
        reason: "6.2.0 only moved the picker, which lasts for the session (#103); 7.x also \
                 writes the user preference apps.current_app and reads it back",
    },
    Deviation {
        golden: "SN-Batch-Create/failure-rollback",
        step: 0,
        expected: Expected::RecordedTextThenRolledBack { created: 1 },
        reason: "6.2.0 left operation 0 created although the call asked for a \
                 transaction and never said so; #104: 7.0 deletes what the call \
                 created (reverse order, best effort) and reports the failed \
                 operation, the rolled-back sys_ids and any it could not delete",
    },
    Deviation {
        golden: "SN-Query-Table/invalid-table-arg",
        step: 0,
        expected: Expected::InvalidParamsNoOutbound { arg: "table_name" },
        reason: "hardening (TF-1, review lane A L2): 6.2.0 sent `bad table!` to \
                 ServiceNow; 7.0 applies the 6.2.0 table-name pattern before \
                 classification and rejects it with -32602, sending nothing",
    },
    Deviation {
        golden: "SN-Execute-Background-Script/processor-unauthorized-trigger-fallback",
        step: 0,
        expected: Expected::OutboundPrefixThenErrorText {
            requests: 4,
            then: &["/logout.do"],
            contains: "allow_trigger_fallback: true",
        },
        reason: "owner decision P4-2: the sys_trigger fallback (runs the script \
                 outside record_for_rollback, in the Default update set) is opt-in in \
                 7.0; without consent the call stops after /sys.scripts.do refused, \
                 ends the cookie session it opened, and names the opt-in instead of \
                 inserting a sys_trigger",
    },
    Deviation {
        golden: "SN-Query-Table/basic",
        step: 0,
        expected: Expected::RecordedWithOrderInQuery {
            order: "ORDERBYDESCsys_created_on",
        },
        reason: "the Table API has no sysparm_order_by, so 6.2.0's `order_by` did not sort; \
                 7.4 sends it as ORDERBY in sysparm_query",
    },
    Deviation {
        golden: "SN-List-Incidents/filters",
        step: 0,
        expected: Expected::RecordedWithOrderInQuery {
            order: "ORDERBYDESCsys_updated_on",
        },
        reason: "the Table API has no sysparm_order_by, so 6.2.0's `order_by` did not sort; \
                 7.4 sends it as ORDERBY in sysparm_query",
    },
    Deviation {
        golden: "SN-Add-Change-Comment/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Add-Comment/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Add-Problem-Comment/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Add-Work-Notes/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Assign-Change/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Assign-Incident/user-and-group",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Close-Incident/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Resolve-Incident/basic",
        step: 0,
        expected: DISPLAY_VALUE_WRITE,
        reason: DISPLAY_VALUE_REASON,
    },
    Deviation {
        golden: "SN-Close-Problem/basic",
        step: 0,
        expected: Expected::Rewritten {
            outbound: closes_the_problem,
            text: |t| t.replace("State: Resolved/Closed (3)", "State: Closed (107)"),
        },
        reason: "6.2.0 sent state 3 and resolution_notes, which `problem` does not have: \
                 the problem stayed open while the text said closed; 7.4 sends 107 \
                 (Closed) with fix_notes and close_notes and reads the result",
    },
    Deviation {
        golden: "SN-Approve-Change/basic",
        step: 0,
        expected: Expected::Rewritten {
            outbound: approves_own_record,
            text: |_| APPROVED_TEXT.to_owned(),
        },
        reason: "6.2.0 wrote change_request.approval and no approval record; 7.4 \
                 approves the caller's own requested approval through the Change \
                 Management API",
    },
    Deviation {
        golden: "SN-Catalog-Get-Item/basic",
        step: 0,
        expected: Expected::Rewritten {
            outbound: reads_variable_sets,
            text: notes_unreadable_sets,
        },
        reason: "7.4 lists variable-set variables in form order with their set's \
                 type (or a note that it cannot be read, as for the stub's rows), and \
                 filters UI policy actions with `ui_policyIN` (`ui_policy=IN` is an \
                 equality test)",
    },
    Deviation {
        golden: "SN-Catalog-Submit/basic",
        step: 0,
        expected: Expected::Rewritten {
            outbound: orders_for_the_requester,
            text: |t| {
                let lines = format!(
                    "REQ0010001\nRequested For: Golden User ({})\n",
                    sys_id("arg", 31)
                );
                t.replacen("REQ0010001\n", &lines, 1)
            },
        },
        reason: "6.2.0 sent requested_for, which order_now ignores (the order was the \
                 caller's); 7.4 reads the item type, sends sysparm_requested_for and \
                 reads the request back",
    },
    Deviation {
        golden: "SN-Catalog-Submit/http-400",
        step: 0,
        expected: Expected::Rewritten {
            outbound: reads_the_item_first,
            text: str::to_owned,
        },
        reason: "7.4 reads the item type first: a record producer must not be sent to \
                 order_now",
    },
];

const DISPLAY_VALUE_WRITE: Expected = Expected::Rewritten {
    outbound: asks_for_display_values,
    text: str::to_owned,
};
const DISPLAY_VALUE_REASON: &str = "7.4: a write is judged by the record ServiceNow returns for it, so it asks \
     for display values (`sysparm_display_value=all`); 200 alone never means applied";

/// The last recorded request (the write) with `sysparm_display_value=all`.
fn asks_for_display_values(mut out: Vec<Value>) -> Vec<Value> {
    if let Some(write) = out.last_mut() {
        write["query"] = json!([["sysparm_display_value", "all"]]);
        write["rawQuery"] = json!("sysparm_display_value=all");
    }
    out
}

fn closes_the_problem(out: Vec<Value>) -> Vec<Value> {
    let mut out = asks_for_display_values(out);
    if let Some(write) = out.last_mut() {
        write["body"] = json!({"state": 107, "resolution_code": "Fix applied",
            "fix_notes": "golden problem resolution", "close_notes": "golden problem resolution"});
    }
    out
}

fn approves_own_record(mut out: Vec<Value>) -> Vec<Value> {
    if let Some(write) = out.last_mut() {
        let path = write["path"]
            .as_str()
            .unwrap_or_default()
            .replace("/api/now/table/change_request/", "/api/sn_chg_rest/change/");
        write["method"] = json!("PATCH");
        write["path"] = json!(format!("{path}/approvals"));
        write["body"] = json!({"state": "approved", "comments": write["body"]["comments"]});
    }
    out
}

const APPROVED_TEXT: &str = "\u{2705} Your approval of CHG0030001 was recorded\n\n\
     Change Request: CHG0030001\nsys_id: e0624e2745e0f5aaaa1fa36d29956fc2\n\
     Change Approval: approved\nState: Scheduled (-2)\nComments: golden approval\n\
     Updated: {{ISO_TIMESTAMP}}\n\nThis call approved only your own requested approval \
     (or one delegated to you). ServiceNow's approval rules may update other approvers' \
     records, for example to Not Required.";

fn notes_unreadable_sets(text: &str) -> String {
    const NOTED: &str = "{\n      \"note\": \"type not readable; may be a multi-row set\"\n    }";
    text.replacen(
        "\"variable_sets\": [\n    {},\n    {},\n    {}\n  ]",
        &format!("\"variable_sets\": [\n    {NOTED},\n    {NOTED},\n    {NOTED}\n  ]"),
        1,
    )
}

fn reads_variable_sets(mut out: Vec<Value>) -> Vec<Value> {
    const ADDED: [&str; 3] = ["order", "variable_set.type", "variable_set.internal_name"];
    for request in &mut out {
        if request["path"] == "/api/now/table/catalog_ui_policy_action" {
            let raw = request["rawQuery"].as_str().unwrap_or_default();
            request["rawQuery"] = json!(raw.replacen("ui_policy%3DIN", "ui_policyIN", 1));
            for pair in request["query"].as_array_mut().into_iter().flatten() {
                if pair[0] == "sysparm_query" {
                    let q = pair[1].as_str().unwrap_or_default();
                    pair[1] = json!(q.replacen("ui_policy=IN", "ui_policyIN", 1));
                }
            }
        }
        if request["path"] != "/api/now/table/io_set_item" {
            continue;
        }
        let raw = request["rawQuery"].as_str().unwrap_or_default();
        request["rawQuery"] = json!(format!("{raw}%2C{}", ADDED.join("%2C")));
        for pair in request["query"].as_array_mut().into_iter().flatten() {
            if pair[0] == "sysparm_fields" {
                let fields = pair[1].as_str().unwrap_or_default();
                pair[1] = json!(format!("{fields},{}", ADDED.join(",")));
            }
        }
    }
    out
}

/// A `GET` with the credentials of `like`; `query` values hold only `=`, `^`
/// and `,` among the characters that are percent-encoded.
fn get(like: &Value, path: &str, query: &[(&str, String)]) -> Value {
    let encode = |v: &str| {
        v.replace('=', "%3D")
            .replace('^', "%5E")
            .replace(',', "%2C")
    };
    let raw: Vec<String> = query
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect();
    let pairs: Vec<Value> = query.iter().map(|(k, v)| json!([k, v])).collect();
    json!({"target": like["target"], "method": "GET", "path": path, "body": null,
        "rawQuery": raw.join("&"), "query": pairs, "credentials": like["credentials"]})
}

/// `GET` of the catalog item whose `order_now` is `order`.
fn item_read(order: &Value) -> Value {
    let path = order["path"].as_str().unwrap_or_default();
    get(order, path.trim_end_matches("/order_now"), &[])
}

fn reads_the_item_first(mut out: Vec<Value>) -> Vec<Value> {
    if let Some(order) = out.first() {
        out.insert(0, item_read(order));
    }
    out
}

fn orders_for_the_requester(out: Vec<Value>) -> Vec<Value> {
    let Some(mut order) = out.into_iter().next() else {
        return Vec::new();
    };
    let user = order["body"]["requested_for"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if let Some(body) = order["body"].as_object_mut() {
        body.remove("requested_for");
        body.insert("sysparm_requested_for".to_owned(), json!(user));
    }
    let lookup = get(
        &order,
        "/api/now/table/sys_user",
        &[
            ("sysparm_query", format!("user_name={user}^ORsys_id={user}")),
            ("sysparm_limit", "1".to_owned()),
            ("sysparm_fields", "sys_id,name,user_name".to_owned()),
        ],
    );
    let read_back = get(
        &order,
        &format!("/api/now/table/sc_request/{}", sys_id("request", 1)),
        &[
            ("sysparm_fields", "requested_for".to_owned()),
            ("sysparm_display_value", "all".to_owned()),
        ],
    );
    vec![item_read(&order), lookup, order, read_back]
}

pub fn lookup(golden: &str, step: usize) -> Option<&'static Deviation> {
    DEVIATIONS
        .iter()
        .find(|d| d.golden == golden && d.step == step)
}

/// A recorded Table API request as 7.4 sends it: no `sysparm_order_by`, and
/// `order` as the last condition of `sysparm_query`.
fn order_in_query(mut request: Value, order: &str) -> Value {
    if let Some(pairs) = request["query"].as_array_mut() {
        pairs.retain(|p| p[0] != "sysparm_order_by");
        for p in pairs.iter_mut().filter(|p| p[0] == "sysparm_query") {
            p[1] = format!("{}^{order}", p[1].as_str().unwrap_or_default()).into();
        }
    }
    let raw = request["rawQuery"].as_str().unwrap_or_default();
    let raw: Vec<String> = raw
        .split('&')
        .filter(|p| !p.starts_with("sysparm_order_by="))
        .map(|p| {
            if p.starts_with("sysparm_query=") {
                format!("{p}%5E{order}")
            } else {
                p.to_owned()
            }
        })
        .collect();
    request["rawQuery"] = raw.join("&").into();
    request
}

/// What `batch_create` writes between the recorded sentence and its JSON report.
const ROLLBACK_HEADING: &str = "\nBest-effort rollback of the records this call created (deleted in reverse order; ServiceNow has no multi-record transaction):\n";

fn single_text(response: &Value) -> Option<&str> {
    match response["result"]["content"].as_array()?.as_slice() {
        [only] if only["type"] == "text" => only["text"].as_str(),
        _ => None,
    }
}

/// `message` names `arg` as a whole word (so `to` does not match `total`).
fn names_arg(message: &str, arg: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    message.match_indices(arg).any(|(i, _)| {
        !message[..i].chars().next_back().is_some_and(word)
            && !message[i + arg.len()..].chars().next().is_some_and(word)
    })
}

impl Expected {
    /// Problems with `got` (one replayed step) against this expectation;
    /// `want` is the recorded 6.2.0 step.
    pub fn check(
        self,
        got: &Value,
        outbound: &[Value],
        want: &Value,
        want_outbound: &[Value],
    ) -> Vec<String> {
        let mut problems = Vec::new();
        match self {
            Self::InvalidParamsNoOutbound { arg } => {
                let error = &got["response"]["error"];
                if error["code"] != -32602 {
                    problems.push(format!("expected -32602, got {}", got["response"]));
                } else if !error["message"].as_str().is_some_and(|m| names_arg(m, arg)) {
                    problems.push(format!(
                        "expected a -32602 message naming argument {arg:?}, got {}",
                        error["message"]
                    ));
                }
                if !outbound.is_empty() {
                    problems.push(format!(
                        "expected no outbound requests, got {}",
                        outbound.len()
                    ));
                }
            }
            Self::RecordedTextThenRolledBack { created } => {
                let recorded = single_text(&want["response"]).unwrap_or_default();
                let sent = want_outbound.len();
                let deletes_ok = outbound.get(..sent) == Some(want_outbound)
                    && outbound.len() == sent + created
                    && outbound[sent..].iter().all(|r| {
                        r["method"] == "DELETE"
                            && r["path"]
                                .as_str()
                                .is_some_and(|p| p.starts_with("/api/now/table/incident/"))
                    });
                if !deletes_ok {
                    problems.push(format!(
                        "expected the {sent} recorded requests then {created} DELETE(s), got {outbound:?}"
                    ));
                }
                if got["response"]["result"]["isError"] != true {
                    problems.push(format!("expected isError: true, got {}", got["response"]));
                }
                let Some(text) = single_text(&got["response"]) else {
                    problems.push(format!("expected one text item, got {}", got["response"]));
                    return problems;
                };
                let report = text
                    .strip_prefix(recorded)
                    .and_then(|rest| rest.strip_prefix(ROLLBACK_HEADING))
                    .and_then(|json| serde_json::from_str::<Value>(json).ok());
                let report_ok = report.as_ref().is_some_and(|r| {
                    r["failed_operation"]["operation_index"] == 1
                        && r["rolled_back"].as_array().is_some_and(|a| {
                            a.len() == created
                                && a.iter()
                                    .all(|e| e["sys_id"].as_str().is_some_and(|s| !s.is_empty()))
                        })
                        && r["rollback_failed"] == serde_json::json!([])
                });
                if !report_ok {
                    problems.push(format!(
                        "expected {recorded:?} + the rollback heading + a report naming operation 1 and {created} rolled-back record(s), got {text:?}"
                    ));
                }
            }
            Self::RecordedThenPreferenceWrite => {
                let sent = want_outbound.len();
                // The cookie session's closing `GET /logout.do` is the known 7.0
                // difference (`without_final_ui_logout`), not part of this check.
                let outbound = match outbound.split_last() {
                    Some((last, rest))
                        if last["method"] == "GET" && last["path"] == "/logout.do" =>
                    {
                        rest
                    }
                    _ => outbound,
                };
                let tail: Vec<(&str, &str)> = outbound
                    .get(sent..)
                    .unwrap_or_default()
                    .iter()
                    .map(|r| {
                        (
                            r["method"].as_str().unwrap_or_default(),
                            r["path"].as_str().unwrap_or_default(),
                        )
                    })
                    .collect();
                let pref = "/api/now/table/sys_user_preference";
                let read_back = format!("{pref}/{}", sys_id("sys_user_preference", 1));
                if outbound.get(..sent) != Some(want_outbound)
                    || tail
                        != [
                            ("GET", "/api/now/ui/user/current_user"),
                            ("GET", pref),
                            ("POST", pref),
                            ("GET", &read_back),
                        ]
                {
                    problems.push(format!(
                        "expected the {sent} recorded requests then the apps.current_app preference write, got {outbound:?}"
                    ));
                } else {
                    let body = &outbound[sent + 2]["body"];
                    if body["name"] != "apps.current_app"
                        || body["value"].as_str().is_none_or(str::is_empty)
                    {
                        problems.push(format!("preference insert body is {body}"));
                    }
                }
                let text = single_text(&got["response"]).unwrap_or_default();
                if got["response"]["result"]["isError"] == true
                    || !text.starts_with("\u{2705} Application set to current:")
                    || !text.contains("apps.current_app")
                {
                    problems.push(format!(
                        "expected a success text naming the saved apps.current_app preference, got {}",
                        got["response"]
                    ));
                }
            }
            Self::RecordedWithOrderInQuery { order } => {
                let expected: Vec<Value> = want_outbound
                    .iter()
                    .map(|r| order_in_query(r.clone(), order))
                    .collect();
                if outbound != expected {
                    problems.push(format!(
                        "outbound differs: got {outbound:?}, want {expected:?}"
                    ));
                }
                for field in ["response", "notifications", "files"] {
                    if got[field] != want[field] {
                        problems.push(format!("{field} differs: got {}", got[field]));
                    }
                }
            }
            Self::Rewritten {
                outbound: rewrite,
                text,
            } => {
                let expected = rewrite(want_outbound.to_vec());
                if outbound != expected {
                    problems.push(format!(
                        "outbound differs: got {outbound:?}, want {expected:?}"
                    ));
                }
                let mut response = want["response"].clone();
                if let Some(recorded) = single_text(&want["response"]) {
                    response["result"]["content"][0]["text"] = json!(text(recorded));
                }
                for (field, expected) in [
                    ("response", &response),
                    ("files", &want["files"]),
                    ("notifications", &want["notifications"]),
                ] {
                    if &got[field] != expected {
                        problems.push(format!("{field}: got {}, want {expected}", got[field]));
                    }
                }
            }
            Self::OutboundPrefixThenErrorText {
                requests,
                then,
                contains,
            } => {
                if want_outbound.len() <= requests {
                    problems.push(format!(
                        "the golden records {} outbound requests; the deviation keeps {requests}, so it is not a strict prefix",
                        want_outbound.len()
                    ));
                    return problems;
                }
                let prefix = &want_outbound[..requests];
                let tail_ok = outbound.get(..requests) == Some(prefix)
                    && outbound.len() == requests + then.len()
                    && outbound[requests..].iter().zip(then).all(|(r, path)| {
                        r["method"] == "GET"
                            && r["path"] == *path
                            && r["credentials"]["sessionCookie"] == true
                    });
                if !tail_ok {
                    problems.push(format!(
                        "outbound differs: got {outbound:?}, want the first {requests} recorded {prefix:?} then cookie-session GET {then:?}"
                    ));
                }
                if got["files"] != serde_json::json!({}) {
                    problems.push(format!("expected no written files, got {}", got["files"]));
                }
                if got["response"]["result"]["isError"] != true {
                    problems.push(format!("expected isError: true, got {}", got["response"]));
                }
                if !single_text(&got["response"]).is_some_and(|t| t.contains(contains)) {
                    problems.push(format!(
                        "expected one text item containing {contains:?}, got {}",
                        got["response"]
                    ));
                }
            }
        }
        problems
    }
}
