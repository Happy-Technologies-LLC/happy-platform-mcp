//! Intentional 7.0 deviations from the immutable 6.2.0 goldens.
//!
//! Each entry names one golden step where 7.0 deliberately behaves differently
//! (an owner rule, not a porting gap). The golden file stays unchanged; the
//! harness compares that step against [`Expected`] instead of the recorded
//! response and outbound requests. Every other step of the golden, and every
//! other golden, is compared exactly.

use serde_json::Value;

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
];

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
                let read_back = format!(
                    "{pref}/{}",
                    super::stub_sn::sys_id("sys_user_preference", 1)
                );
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
