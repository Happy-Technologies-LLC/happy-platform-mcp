//! Incident / change / problem convenience operations (6.2.0
//! `mcp-server-consolidated.js` 2815-3272): look the record up by number, then
//! one write. Success is reported only when the record the write returns shows
//! the change ([`verify`](super::verify)).

use hpm_core::client::path_segment;
use hpm_types::operation::{Action, Operation};
use hpm_types::tool::NormalizeInput;
use serde_json::{Map, Value, json};

use super::js_out::{or, prop, tpl, truthy};
use super::verify::{EMPTY_ENTRY, Miss, NAMES_NO_RECORD, NO_STATE_CHOICE, labelled, missed, value};
use super::{Call, Fail, Kind, Sn, first, is_sys_id, iso_now, query, read, write};

struct Target {
    table: &'static str,
    /// Subject of the not-found error.
    missing: &'static str,
    /// Heading in the result text.
    label: &'static str,
    /// Noun in the closing sentence.
    noun: &'static str,
    number_arg: &'static str,
}

const INCIDENT: Target = Target {
    table: "incident",
    missing: "Incident",
    label: "Incident",
    noun: "incident",
    number_arg: "incident_number",
};
const CHANGE: Target = Target {
    table: "change_request",
    missing: "Change request",
    label: "Change Request",
    noun: "change request",
    number_arg: "change_number",
};
const PROBLEM: Target = Target {
    table: "problem",
    missing: "Problem",
    label: "Problem",
    noun: "problem",
    number_arg: "problem_number",
};

fn target(kind: Kind) -> &'static Target {
    match kind {
        Kind::AddChangeComment | Kind::AssignChange | Kind::ApproveChange => &CHANGE,
        Kind::AddProblemComment | Kind::CloseProblem => &PROBLEM,
        _ => &INCIDENT,
    }
}

fn lookup_query(number: &str) -> String {
    format!("number={number}")
}

fn user_query(user: &str) -> String {
    format!("name={user}^ORuser_name={user}")
}

fn group_query(group: &str) -> String {
    format!("name={group}")
}

/// Assignment arguments that need a lookup (not already a sys_id).
fn needs_user(args: &Value) -> Option<String> {
    let user = tpl(args.get("assigned_to"));
    (!is_sys_id(&user)).then_some(user)
}

fn needs_group(args: &Value) -> Option<String> {
    let group = args.get("assignment_group");
    let text = tpl(group);
    (truthy(group) && !is_sys_id(&text)).then_some(text)
}

/// The update body, given resolved assignment ids where they apply.
fn update_data(kind: Kind, args: &Value, assigned: Option<&Value>, group: Option<&Value>) -> Value {
    let mut m = Map::new();
    let mut put = |k: &str, v: Option<&Value>| {
        if let Some(v) = v {
            m.insert(k.to_owned(), v.clone());
        }
    };
    let a = |k: &str| args.get(k);
    match kind {
        Kind::AddComment | Kind::AddChangeComment | Kind::AddProblemComment => {
            put("comments", a("comment"));
        }
        Kind::AddWorkNotes => put("work_notes", a("work_notes")),
        Kind::AssignIncident | Kind::AssignChange => {
            put("assigned_to", assigned);
            if truthy(group) {
                put("assignment_group", group);
            }
        }
        Kind::ResolveIncident | Kind::CloseIncident => {
            let (state, notes, code) = if kind == Kind::ResolveIncident {
                (6, "resolution_notes", "resolution_code")
            } else {
                (7, "close_notes", "close_code")
            };
            put("state", Some(&json!(state)));
            put("close_notes", a(notes));
            if truthy(a(code)) {
                put("close_code", a(code));
            }
        }
        // The caller's own approval record, through the Change Management API.
        Kind::ApproveChange => {
            put("state", Some(&json!("approved")));
            if truthy(a("approval_comments")) {
                put("comments", a("approval_comments"));
            }
        }
        // `problem` has no resolution_notes field. 107 is Closed.
        _ => {
            put("state", Some(&json!(107)));
            put("fix_notes", a("resolution_notes"));
            put("close_notes", a("resolution_notes"));
            for field in ["cause_notes", "resolution_code"] {
                if truthy(a(field)) {
                    put(field, a(field));
                }
            }
        }
    }
    Value::Object(m)
}

pub(super) fn normalize(kind: Kind, args: &Value, input: &NormalizeInput<'_>) -> Vec<Operation> {
    let t = target(kind);
    let number = tpl(args.get(t.number_arg));
    let mut ops = vec![read(
        kind,
        t.table,
        &[&lookup_query(&number)],
        vec!["sys_id".into()],
        input,
    )];
    let assigns = matches!(kind, Kind::AssignIncident | Kind::AssignChange);
    if assigns {
        if let Some(user) = needs_user(args) {
            ops.push(read(
                kind,
                "sys_user",
                &[&user_query(&user)],
                vec!["sys_id".into()],
                input,
            ));
        }
        if let Some(group) = needs_group(args) {
            ops.push(read(
                kind,
                "sys_user_group",
                &[&group_query(&group)],
                vec!["sys_id".into()],
                input,
            ));
        }
    }
    // Field names only: assignment values are resolved sys_ids at run time.
    let resolved = Value::String("sys_id".to_owned());
    let group = truthy(args.get("assignment_group")).then_some(&resolved);
    let data = update_data(kind, args, Some(&resolved), group);
    if kind == Kind::ApproveChange {
        ops.push(
            write(
                kind,
                Action::Update,
                Some("sysapproval_approver"),
                &data,
                input,
            )
            .at(""),
        );
        // The platform recalculates the change's approval from that record.
        let derived = json!({"approval": "approved"});
        ops.push(write(kind, Action::Update, Some(t.table), &derived, input).at(""));
    } else {
        ops.push(write(kind, Action::Update, Some(t.table), &data, input).at(""));
    }
    ops
}

/// Approves the caller's requested approval(s) of the change, including those
/// delegated to the caller. The API refuses the call when there is none.
async fn approve<S: Sn>(
    call: &mut Call<'_, S>,
    number: &str,
    record: &Value,
    sys_id: &str,
    body: &Value,
) -> Result<String, Fail> {
    let path = match path_segment(sys_id, "sys_id") {
        Ok(id) => format!("/api/sn_chg_rest/change/{id}/approvals"),
        Err(e) => return Err(call.not_sent(e)),
    };
    let response = match call.mutate(call.sn.patch(&path, body)).await {
        Ok(v) => v,
        Err(Fail::Client(mut e)) => {
            match e.status {
                Some(400) => e.message.push_str(&format!(
                    "\n{number} was not approved. This tool approves only an approval in state \"requested\" that belongs to the authenticated user (or is delegated to that user); it never changes another user's approval or writes change_request.approval. Before the call the change had approval {} and state {}.",
                    labelled(record, "approval"),
                    labelled(record, "state")
                )),
                Some(404) => e.message.push_str(&format!(
                    "\n{number} was not approved. This tool needs the Change Management REST API (sn_chg_rest) on the instance."
                )),
                _ => {}
            }
            return Err(Fail::Client(e));
        }
        Err(e) => return Err(e),
    };
    // The API documentation shows `result` as a list, live instances as the record.
    let change = match prop(Some(&response), "result") {
        Some(Value::Array(list)) => list.first(),
        other => other,
    }
    .unwrap_or(&Value::Null);
    if value(change, "approval").is_none() {
        return Err(Fail::NotApplied(format!(
            "❌ Approval of {number} not confirmed: ServiceNow answered without the change record. Check your approval record before retrying."
        )));
    }
    let pending = if value(change, "approval").is_some_and(|a| a != "approved") {
        " The change request itself is not approved yet."
    } else {
        ""
    };
    let comments = body
        .get("comments")
        .map(|c| format!("Comments: {}", tpl(Some(c))))
        .unwrap_or_default();
    Ok(format!(
        "✅ Your approval of {number} was recorded\n\nChange Request: {number}\nsys_id: {sys_id}\nChange Approval: {}\nState: {}\n{comments}\nUpdated: {}\n\nThis call approved only your own requested approval (or one delegated to you). ServiceNow's approval rules may update other approvers' records, for example to Not Required.{pending}",
        labelled(change, "approval"),
        labelled(change, "state"),
        iso_now()
    ))
}

/// The error of a write ServiceNow accepted but did not (fully) apply.
fn not_applied(
    kind: Kind,
    number: &str,
    sys_id: &str,
    data: &Value,
    record: &Value,
    misses: &[Miss],
) -> String {
    let t = target(kind);
    let state_miss = misses.iter().find(|m| m.field == "state");
    let unconfirmed =
        misses.iter().all(|m| m.unconfirmed) || state_miss.is_some_and(|m| m.unconfirmed);
    let done = if kind == Kind::ResolveIncident {
        "resolved"
    } else {
        "closed"
    };
    let headline = match kind {
        _ if unconfirmed => format!("{number}: result not confirmed"),
        Kind::AddComment | Kind::AddChangeComment | Kind::AddProblemComment => {
            format!("Comment not confirmed on {number}")
        }
        Kind::AddWorkNotes => format!("Work notes not confirmed on {number}"),
        Kind::AssignIncident | Kind::AssignChange => {
            format!("{number} was not assigned as requested")
        }
        _ if state_miss.is_some() => format!("{number} was not {done}"),
        _ => format!("{number} was {done}, but not every field was applied"),
    };
    let mut out = format!(
        "❌ {headline}: ServiceNow accepted the request, but the record it returned does not show:\n"
    );
    for m in misses {
        out.push_str(&format!("- {}: {}\n", m.field, m.why));
    }
    let saved: Vec<&str> = data
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k.as_str())
        .filter(|k| misses.iter().all(|m| m.field != *k))
        .collect();
    if !saved.is_empty() {
        out.push_str(&format!("Saved: {}\n", saved.join(", ")));
    }
    out.push_str(&format!("\n{}: {number}\nsys_id: {sys_id}", t.label));
    if data.get("state").is_some() && value(record, "state").is_some() {
        out.push_str(&format!("\nCurrent state: {}", labelled(record, "state")));
    }
    out.push_str(match kind {
        _ if misses.iter().all(|m| m.why == EMPTY_ENTRY) => "",
        _ if misses.iter().all(|m| m.why.ends_with(NAMES_NO_RECORD)) => {
            "\nServiceNow stores a sys_id that points at nothing; assign an existing user or group to correct it."
        }
        _ if unconfirmed => {
            "\nYou may not be able to read these fields; check the record before retrying."
        }
        _ if misses.iter().any(|m| m.why.ends_with(NO_STATE_CHOICE)) => {
            "\nThe state number was written, but the instance has no state with it; check the record and correct its state there."
        }
        Kind::AddComment
        | Kind::AddWorkNotes
        | Kind::AddChangeComment
        | Kind::AddProblemComment => {
            "\nThe entry was dropped, or you cannot read the journal. Check the record's activity before retrying, so the text is not added twice."
        }
        Kind::CloseProblem => {
            "\nServiceNow drops a write to a read-only or protected field without an error. On a default instance the Table API cannot write problem.state or problem.resolution_code: move the problem with its form actions on the instance (Assess, Confirm, Fix, Resolve, Complete)."
        }
        _ => {
            "\nA read-only field, field access control or business rule kept ServiceNow from applying it."
        }
    });
    if kind == Kind::CloseProblem {
        let empty: Vec<&str> = ["assigned_to", "resolution_code", "cause_notes", "fix_notes"]
            .into_iter()
            .filter(|f| value(record, f).is_some_and(|v| v.is_empty()))
            .collect();
        if !empty.is_empty() {
            out.push_str(&format!("\nEmpty on the record: {}", empty.join(", ")));
        }
    }
    out
}

pub(super) async fn run<S: Sn>(
    kind: Kind,
    call: &mut Call<'_, S>,
    args: &Value,
) -> Result<String, Fail> {
    let t = target(kind);
    let number_v = args.get(t.number_arg);
    let number = tpl(number_v);
    let list = call
        .records(t.table, query(lookup_query(&number), "1"))
        .await?;
    let record = first(&list, || format!("{} {number} not found", t.missing))?;
    let sys_id = tpl(prop(Some(&record), "sys_id"));
    // Problem states 101-107 replaced 1-4; a record below them would take 107
    // as a state its instance may not have.
    if kind == Kind::CloseProblem
        && let Some(state) = value(&record, "state")
        && state.parse::<u32>().is_ok_and(|n| n < 100)
    {
        return Err(Fail::Js(format!(
            "Nothing was written: {number} is in state {state}, which is not one of the problem states 101-107. Close it on the instance."
        )));
    }

    let mut assigned: Option<Value> = None;
    let mut group: Option<Value> = None;
    if matches!(kind, Kind::AssignIncident | Kind::AssignChange) {
        assigned = args.get("assigned_to").cloned();
        if let Some(user) = needs_user(args) {
            let users = call
                .records("sys_user", query(user_query(&user), "1"))
                .await?;
            let u = first(&users, || format!("User \"{user}\" not found"))?;
            assigned = prop(Some(&u), "sys_id").cloned();
        }
        group = args.get("assignment_group").cloned();
        if let Some(name) = needs_group(args) {
            let groups = call
                .records("sys_user_group", query(group_query(&name), "1"))
                .await?;
            let g = first(&groups, || format!("Group \"{name}\" not found"))?;
            group = prop(Some(&g), "sys_id").cloned();
        }
    }

    let data = update_data(kind, args, assigned.as_ref(), group.as_ref());
    if kind == Kind::ApproveChange {
        return approve(call, &number, &record, &sys_id, &data).await;
    }
    // A path that cannot be built is refused before anything is sent.
    if let Err(e) = hpm_core::client::table_path(t.table, Some(&sys_id)) {
        return Err(call.not_sent(e));
    }
    let result = call.mutate(call.sn.update(t.table, &sys_id, &data)).await?;
    let misses = missed(&data, &record, &result);
    if !misses.is_empty() {
        return Err(Fail::NotApplied(not_applied(
            kind, &number, &sys_id, &data, &result, &misses,
        )));
    }
    let now = iso_now();
    let a = |k: &str| tpl(args.get(k));
    let opt = |label: &str, k: &str| {
        if truthy(args.get(k)) {
            format!("{label}: {}", a(k))
        } else {
            String::new()
        }
    };
    let head = format!("{}: {number}\nsys_id: {sys_id}", t.label);
    Ok(match kind {
        Kind::AddComment | Kind::AddChangeComment | Kind::AddProblemComment => format!(
            "✅ Comment added to {number}\n\n{head}\nComment: {}\nUpdated: {now}\n\nThe comment has been successfully added to the {}.",
            a("comment"),
            t.noun
        ),
        Kind::AddWorkNotes => format!(
            "✅ Work notes added to {number}\n\n{head}\nWork Notes: {}\nUpdated: {now}\n\nThe work notes have been successfully added to the incident.",
            a("work_notes")
        ),
        Kind::AssignIncident | Kind::AssignChange => {
            let shown = |field: &str, id: Option<&Value>| {
                tpl(or(prop(prop(Some(&result), field), "display_value"), id))
            };
            let group_line = if truthy(group.as_ref()) {
                format!(
                    "Assignment Group: {}",
                    shown("assignment_group", group.as_ref())
                )
            } else {
                String::new()
            };
            format!(
                "✅ {number} assigned successfully\n\n{head}\nAssigned To: {}\n{group_line}\nUpdated: {now}\n\nThe {} has been assigned successfully.",
                shown("assigned_to", assigned.as_ref()),
                t.noun
            )
        }
        Kind::ResolveIncident => format!(
            "✅ {number} resolved successfully\n\n{head}\nState: {}\nResolution Notes: {}\n{}\nUpdated: {now}\n\nThe incident has been resolved successfully.",
            labelled(&result, "state"),
            a("resolution_notes"),
            opt("Resolution Code", "resolution_code")
        ),
        Kind::CloseIncident => format!(
            "✅ {number} closed successfully\n\n{head}\nState: {}\nClose Notes: {}\n{}\nUpdated: {now}\n\nThe incident has been closed successfully.",
            labelled(&result, "state"),
            a("close_notes"),
            opt("Close Code", "close_code")
        ),
        _ => {
            let cause = opt("Cause Notes", "cause_notes");
            let cause_break = if cause.is_empty() { "" } else { "\n" };
            format!(
                "✅ {number} closed successfully\n\n{head}\nState: {}\nResolution Notes: {}\n{cause}{cause_break}{}\nUpdated: {now}\n\nThe problem has been closed successfully.",
                labelled(&result, "state"),
                a("resolution_notes"),
                opt("Resolution Code", "resolution_code")
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use hpm_types::tool::{MutationOutcome, ResultBody, ToolError};
    use serde_json::json;

    use super::super::fake::Fake;
    use super::super::run as run_tool;
    use super::*;

    const INC: &str = "2fc8aa1ec6d67779a3ab923ac2cc7238";
    const USER: &str = "8d1cba9bbb9a19d3a8ab22c62b5c2df1";

    fn text(done: &hpm_types::tool::HandlerCompletion) -> String {
        match &done.result {
            Ok(ResultBody::ToolResult { text, .. }) => text.clone(),
            other => panic!("not a tool result: {other:?}"),
        }
    }

    fn error(done: &hpm_types::tool::HandlerCompletion) -> String {
        match &done.result {
            Err(ToolError::Message(m)) => format!("Error: {m}"),
            Err(ToolError::Upstream { message, .. }) => format!("Error: {message}"),
            other => panic!("not an error: {other:?}"),
        }
    }

    /// Blanks the `Updated:` timestamp.
    fn stable(t: &str) -> String {
        t.lines()
            .map(|l| {
                if l.starts_with("Updated: ") {
                    "Updated: T"
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn add_comment_looks_up_by_number_then_updates() {
        let comment = "Test with \"quotes\" and \\backslash & ampersand";
        let sn = Fake::new()
            .ok(json!([{"sys_id": INC, "sys_mod_count": "0"}]))
            .ok(json!({
                "comments": {"value": "", "display_value": format!("2026 - A (Comments)\n{comment}\n\n")},
                "sys_mod_count": {"value": "1", "display_value": "1"}
            }));
        let done = run_tool(
            Kind::AddComment,
            &sn,
            &json!({"incident_number": "INC0010001", "comment": comment}),
        )
        .await;
        assert_eq!(
            sn.calls(),
            [
                "GET incident query=number=INC0010001 limit=1".to_owned(),
                format!(
                    r#"PUT incident/{INC} {{"comments":"Test with \"quotes\" and \\backslash & ampersand"}}"#
                ),
            ]
        );
        assert_eq!(done.outcome, MutationOutcome::Committed);
        assert_eq!(
            stable(&text(&done)),
            format!(
                "✅ Comment added to INC0010001\n\nIncident: INC0010001\nsys_id: {INC}\nComment: {comment}\nUpdated: T\n\nThe comment has been successfully added to the incident."
            )
        );
    }

    #[tokio::test]
    async fn not_found_errors_per_table_and_no_mutation() {
        for (kind, args, want) in [
            (
                Kind::AddComment,
                json!({"incident_number": "INC9999999", "comment": "c"}),
                "Error: Incident INC9999999 not found",
            ),
            (
                Kind::AddWorkNotes,
                json!({"incident_number": "INC1", "work_notes": "w"}),
                "Error: Incident INC1 not found",
            ),
            (
                Kind::ApproveChange,
                json!({"change_number": "CHG1"}),
                "Error: Change request CHG1 not found",
            ),
            (
                Kind::CloseProblem,
                json!({"problem_number": "PRB1", "resolution_notes": "n"}),
                "Error: Problem PRB1 not found",
            ),
        ] {
            let sn = Fake::new().ok(json!([]));
            let done = run_tool(kind, &sn, &args).await;
            assert_eq!(error(&done), want);
            assert_eq!(done.outcome, MutationOutcome::Failed);
            assert_eq!(sn.calls().len(), 1);
        }
    }

    #[tokio::test]
    async fn assign_resolves_user_by_name_and_skips_lookup_for_sys_id() {
        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .ok(json!([{"sys_id": USER}]))
            .ok(json!({"assigned_to": {"value": USER, "display_value": "John Doe"}}));
        let done = run_tool(
            Kind::AssignIncident,
            &sn,
            &json!({"incident_number": "INC1", "assigned_to": "john.doe"}),
        )
        .await;
        assert_eq!(
            sn.calls()[1],
            "GET sys_user query=name=john.doe^ORuser_name=john.doe limit=1"
        );
        assert_eq!(
            sn.calls()[2],
            format!(r#"PUT incident/{INC} {{"assigned_to":"{USER}"}}"#)
        );
        assert_eq!(
            stable(&text(&done)),
            format!(
                "✅ INC1 assigned successfully\n\nIncident: INC1\nsys_id: {INC}\nAssigned To: John Doe\n\nUpdated: T\n\nThe incident has been assigned successfully."
            )
        );

        let upper = USER.to_ascii_uppercase();
        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!({}));
        run_tool(
            Kind::AssignChange,
            &sn,
            &json!({"change_number": "CHG1", "assigned_to": upper}),
        )
        .await;
        assert_eq!(sn.calls().len(), 2, "a sys_id (any case) needs no lookup");
    }

    #[tokio::test]
    async fn assign_user_or_group_not_found() {
        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!([]));
        let done = run_tool(
            Kind::AssignIncident,
            &sn,
            &json!({"incident_number": "INC1", "assigned_to": "nobody"}),
        )
        .await;
        assert_eq!(error(&done), "Error: User \"nobody\" not found");

        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!([]));
        let done = run_tool(
            Kind::AssignChange,
            &sn,
            &json!({"change_number": "CHG1", "assigned_to": USER, "assignment_group": "Ghosts"}),
        )
        .await;
        assert_eq!(error(&done), "Error: Group \"Ghosts\" not found");
        assert_eq!(done.outcome, MutationOutcome::Failed);
    }

    #[tokio::test]
    async fn resolve_and_close_bodies_and_optional_code_lines() {
        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!({
            "state": {"value": "6", "display_value": "Resolved"},
            "close_notes": "Fixed", "close_code": "Solved (Work Around)"
        }));
        let done = run_tool(
            Kind::ResolveIncident,
            &sn,
            &json!({"incident_number": "INC1", "resolution_notes": "Fixed", "resolution_code": "Solved (Work Around)"}),
        )
        .await;
        assert_eq!(
            sn.calls()[1],
            format!(
                r#"PUT incident/{INC} {{"state":6,"close_notes":"Fixed","close_code":"Solved (Work Around)"}}"#
            )
        );
        assert!(text(&done).contains(
            "State: Resolved (6)\nResolution Notes: Fixed\nResolution Code: Solved (Work Around)\n"
        ));

        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .ok(json!({"state": {"value": "7", "display_value": "Closed"}, "close_notes": "Done"}));
        let done = run_tool(
            Kind::CloseIncident,
            &sn,
            &json!({"incident_number": "INC1", "close_notes": "Done"}),
        )
        .await;
        assert_eq!(
            sn.calls()[1],
            format!(r#"PUT incident/{INC} {{"state":7,"close_notes":"Done"}}"#)
        );
        assert!(text(&done).contains("State: Closed (7)\nClose Notes: Done\n\nUpdated: "));
    }

    /// The handler text of a write ServiceNow answered 200 to but did not apply.
    fn not_done(done: &hpm_types::tool::HandlerCompletion) -> String {
        assert_eq!(done.outcome, MutationOutcome::Committed);
        match &done.result {
            Err(ToolError::Text(t)) => t.clone(),
            other => panic!("not reported as not done: {other:?}"),
        }
    }

    #[tokio::test]
    async fn problem_close_reports_a_dropped_state_with_what_is_missing() {
        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!({
            "state": {"value": "101", "display_value": "New"},
            "resolution_code": {"value": "", "display_value": ""},
            "fix_notes": "n", "close_notes": "n", "assigned_to": "", "cause_notes": ""
        }));
        let done = run_tool(
            Kind::CloseProblem,
            &sn,
            &json!({"problem_number": "PRB1", "resolution_notes": "n", "resolution_code": "fix_applied"}),
        )
        .await;
        assert_eq!(
            sn.calls()[1],
            format!(
                r#"PUT problem/{INC} {{"state":107,"fix_notes":"n","close_notes":"n","resolution_code":"fix_applied"}}"#
            )
        );
        let t = not_done(&done);
        assert!(t.starts_with("\u{274c} PRB1 was not closed:"), "{t}");
        assert!(t.contains("- state: requested \"107\", the record has New (101)\n"));
        assert!(
            t.contains("- resolution_code: requested \"fix_applied\", the record has (empty)\n")
        );
        assert!(t.contains("Saved: fix_notes, close_notes\n"));
        assert!(t.contains("Current state: New (101)"));
        assert!(t.ends_with("Empty on the record: assigned_to, resolution_code, cause_notes"));
        assert!(!t.contains("successfully"));
    }

    #[tokio::test]
    async fn problem_close_succeeds_only_on_a_closed_record() {
        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!({
            "state": {"value": "107", "display_value": "Closed"},
            "fix_notes": "n", "close_notes": "n", "cause_notes": "c"
        }));
        let done = run_tool(
            Kind::CloseProblem,
            &sn,
            &json!({"problem_number": "PRB1", "resolution_notes": "n", "cause_notes": "c"}),
        )
        .await;
        assert_eq!(done.outcome, MutationOutcome::Committed);
        assert!(
            text(&done)
                .contains("State: Closed (107)\nResolution Notes: n\nCause Notes: c\n\nUpdated: ")
        );
    }

    #[tokio::test]
    async fn problem_close_writes_nothing_on_the_older_problem_states() {
        let sn = Fake::new().ok(json!([{"sys_id": INC, "state": "1"}]));
        let done = run_tool(
            Kind::CloseProblem,
            &sn,
            &json!({"problem_number": "PRB1", "resolution_notes": "n"}),
        )
        .await;
        assert_eq!(done.outcome, MutationOutcome::Failed);
        assert!(
            error(&done).contains(
                "Nothing was written: PRB1 is in state 1, which is not one of the problem states 101-107."
            ),
            "{}",
            error(&done)
        );
        assert_eq!(sn.calls().len(), 1);
    }

    #[tokio::test]
    async fn a_state_number_without_a_choice_is_not_a_closed_record() {
        let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(json!({
            "state": {"value": "107", "display_value": "107"},
            "fix_notes": "n", "close_notes": "n"
        }));
        let done = run_tool(
            Kind::CloseProblem,
            &sn,
            &json!({"problem_number": "PRB1", "resolution_notes": "n"}),
        )
        .await;
        let t = not_done(&done);
        assert!(t.starts_with("\u{274c} PRB1 was not closed:"), "{t}");
        assert!(t.contains("has no state choice on this instance"), "{t}");
        assert!(!t.contains("successfully"), "{t}");
    }

    #[tokio::test]
    async fn fields_the_record_does_not_carry_are_unconfirmed_not_unwritten() {
        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .ok(json!({"number": "INC1"}));
        let done = run_tool(
            Kind::ResolveIncident,
            &sn,
            &json!({"incident_number": "INC1", "resolution_notes": "n"}),
        )
        .await;
        let t = not_done(&done);
        assert!(t.starts_with("\u{274c} INC1: result not confirmed:"), "{t}");
        assert!(
            t.contains("You may not be able to read these fields"),
            "{t}"
        );
        assert!(
            !t.contains("(empty)") && !t.contains("Current state"),
            "{t}"
        );
    }

    #[tokio::test]
    async fn approval_is_confirmed_only_by_a_returned_change_record() {
        let change = json!({"approval": "approved", "state": "-2"});
        for response in [
            json!("<html>Instance Hibernating</html>"),
            Value::Null,
            json!({}),
            json!({"result": {}}),
            json!({"result": []}),
        ] {
            let sn = Fake::new()
                .ok(json!([{"sys_id": INC}]))
                .ok(response.clone());
            let done = run_tool(Kind::ApproveChange, &sn, &json!({"change_number": "CHG1"})).await;
            let t = not_done(&done);
            assert!(
                t.contains("Approval of CHG1 not confirmed"),
                "{response}: {t}"
            );
        }
        // The documented list form.
        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .ok(json!({"result": [change]}));
        let done = run_tool(Kind::ApproveChange, &sn, &json!({"change_number": "CHG1"})).await;
        assert!(
            text(&done).contains("Change Approval: approved\n"),
            "{}",
            text(&done)
        );
    }

    #[tokio::test]
    async fn dropped_values_are_never_reported_as_done() {
        for (kind, args, after, headline) in [
            (
                Kind::ResolveIncident,
                json!({"incident_number": "INC1", "resolution_notes": "n"}),
                json!({"state": "2", "close_notes": "n"}),
                "INC1 was not resolved",
            ),
            (
                Kind::CloseIncident,
                json!({"incident_number": "INC1", "close_notes": "n", "close_code": "x"}),
                json!({"state": "7", "close_notes": "n", "close_code": ""}),
                "INC1 was closed, but not every field was applied",
            ),
            (
                Kind::AssignChange,
                json!({"change_number": "CHG1", "assigned_to": USER}),
                json!({"assigned_to": ""}),
                "CHG1 was not assigned as requested",
            ),
            (
                Kind::AddWorkNotes,
                json!({"incident_number": "INC1", "work_notes": "w"}),
                json!({"work_notes": ""}),
                "Work notes not confirmed on INC1",
            ),
            (
                Kind::AddProblemComment,
                json!({"problem_number": "PRB1", "comment": ""}),
                json!({"comments": ""}),
                "Comment not confirmed on PRB1",
            ),
        ] {
            let sn = Fake::new().ok(json!([{"sys_id": INC}])).ok(after);
            let t = not_done(&run_tool(kind, &sn, &args).await);
            assert!(t.starts_with(&format!("\u{274c} {headline}:")), "{t}");
        }
    }

    #[tokio::test]
    async fn approve_uses_the_callers_approval_and_reports_the_change() {
        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .ok(json!({"result": {
                "approval": {"value": "requested", "display_value": "Requested"},
                "state": {"value": "-3", "display_value": "Authorize"}
            }}));
        let done = run_tool(
            Kind::ApproveChange,
            &sn,
            &json!({"change_number": "CHG1", "approval_comments": "ok"}),
        )
        .await;
        assert_eq!(
            sn.calls()[1],
            format!(
                r#"PATCH /api/sn_chg_rest/change/{INC}/approvals {{"state":"approved","comments":"ok"}}"#
            )
        );
        let t = text(&done);
        assert!(
            t.starts_with("\u{2705} Your approval of CHG1 was recorded\n"),
            "{t}"
        );
        assert!(
            t.contains("Change Approval: requested\nState: Authorize (-3)\nComments: ok\n"),
            "{t}"
        );
        assert!(t.ends_with("The change request itself is not approved yet."));

        let sn = Fake::new()
            .ok(json!([{"sys_id": INC, "approval": "not requested", "state": "-5"}]))
            .http(400, "400 Change Request approval could not be processed.");
        let done = run_tool(Kind::ApproveChange, &sn, &json!({"change_number": "CHG1"})).await;
        assert_eq!(done.outcome, MutationOutcome::Failed);
        let e = error(&done);
        assert!(e.contains("CHG1 was not approved."), "{e}");
        assert!(e.ends_with("approval not requested and state -5."), "{e}");
        assert_eq!(sn.calls().len(), 2, "no other write is tried");
    }

    #[tokio::test]
    async fn api_errors_render_client_text_and_set_outcome() {
        let sn = Fake::new().http(403, "403 User Not Authorized ACL exception");
        let done = run_tool(
            Kind::AddComment,
            &sn,
            &json!({"incident_number": "INC1", "comment": "c"}),
        )
        .await;
        assert_eq!(error(&done), "Error: 403 User Not Authorized ACL exception");
        assert_eq!(done.outcome, MutationOutcome::Failed);

        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .http(500, "500 boom");
        let done = run_tool(
            Kind::CloseProblem,
            &sn,
            &json!({"problem_number": "P", "resolution_notes": "n"}),
        )
        .await;
        // A 500 can follow a partial business-rule commit (review W3 M2).
        assert_eq!(done.outcome, MutationOutcome::Unknown);

        let sn = Fake::new()
            .ok(json!([{"sys_id": INC}]))
            .transport("socket hang up");
        let done = run_tool(
            Kind::CloseProblem,
            &sn,
            &json!({"problem_number": "P", "resolution_notes": "n"}),
        )
        .await;
        assert_eq!(done.outcome, MutationOutcome::Unknown);
    }

    #[tokio::test]
    async fn cancelled_call_sends_nothing() {
        let sn = Fake::new().cancelled();
        let done = run_tool(
            Kind::AddComment,
            &sn,
            &json!({"incident_number": "INC1", "comment": "c"}),
        )
        .await;
        assert!(matches!(done.result, Err(ToolError::Cancelled)));
        assert_eq!(done.outcome, MutationOutcome::NotSent);
        assert!(sn.calls().is_empty());
    }

    #[test]
    fn normalizer_covers_lookups_and_update() {
        let snap = Default::default();
        let input = NormalizeInput::new(None, &snap);
        let ops = normalize(
            Kind::AssignIncident,
            &json!({"incident_number": "INC1", "assigned_to": "javascript:gs.setProperty()", "assignment_group": "G"}),
            &input,
        );
        let tables: Vec<_> = ops
            .iter()
            .map(|o| o.table.clone().unwrap_or_default())
            .collect();
        assert_eq!(
            tables,
            ["incident", "sys_user", "sys_user_group", "incident"]
        );
        let approve = normalize(
            Kind::ApproveChange,
            &json!({"change_number": "CHG1", "approval_comments": "ok"}),
            &input,
        );
        assert_eq!(
            approve[1..]
                .iter()
                .map(|o| (
                    o.table.as_deref().unwrap_or_default(),
                    o.written_fields.clone()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "sysapproval_approver",
                    vec!["state".to_owned(), "comments".to_owned()]
                ),
                ("change_request", vec!["approval".to_owned()]),
            ]
        );
        let close = normalize(
            Kind::CloseProblem,
            &json!({"problem_number": "P", "resolution_notes": "n", "resolution_code": "fix_applied", "cause_notes": "c"}),
            &input,
        );
        let mut written = close[1].written_fields.clone();
        written.sort();
        assert_eq!(
            written,
            [
                "cause_notes",
                "close_notes",
                "fix_notes",
                "resolution_code",
                "state"
            ]
        );
        assert_eq!(
            ops[1].query_script_operands,
            ["gs.setProperty()", "gs.setProperty()"]
        );
        assert!(ops[3].action.is_mutation());
        assert_eq!(ops[3].written_fields, ["assigned_to", "assignment_group"]);
    }
}

#[cfg(test)]
mod pre_send_tests {
    use super::super::fake::Fake;
    use super::super::{Kind, run};
    use hpm_core::client::ClientError;
    use hpm_types::tool::{MutationOutcome, ToolError};
    use serde_json::json;

    fn message(done: &hpm_types::tool::HandlerCompletion) -> String {
        match &done.result {
            Err(ToolError::Message(m)) => m.clone(),
            Err(ToolError::Upstream { message, .. }) => message.clone(),
            other => panic!("not an error: {other:?}"),
        }
    }

    const ARGS: &str = r#"{"incident_number":"INC1","comment":"c"}"#;

    #[tokio::test]
    async fn credential_and_stale_errors_on_the_write_are_not_sent_and_keep_their_text() {
        let args: serde_json::Value = serde_json::from_str(ARGS).expect("json");
        for (e, text) in [
            (
                ClientError::credential("CREDENTIAL_NOT_FOUND"),
                "Credential not found",
            ),
            (
                ClientError::stale(),
                "Instance changed during credential resolution",
            ),
        ] {
            let sn = Fake::new().ok(json!([{"sys_id": "abc"}])).err(e);
            let done = run(Kind::AddComment, &sn, &args).await;
            assert_eq!(message(&done), text);
            assert_eq!(done.outcome, MutationOutcome::NotSent);
        }
    }

    #[tokio::test]
    async fn unbuildable_write_path_sends_nothing() {
        let args: serde_json::Value = serde_json::from_str(ARGS).expect("json");
        let sn = Fake::new().ok(json!([{"sys_id": ""}]));
        let done = run(Kind::AddComment, &sn, &args).await;
        assert_eq!(message(&done), "sys_id is not a valid path segment");
        assert_eq!(done.outcome, MutationOutcome::NotSent);
        assert_eq!(sn.calls().len(), 1, "only the lookup GET");
    }

    #[tokio::test]
    async fn null_first_record_throws_like_v8() {
        let args: serde_json::Value = serde_json::from_str(ARGS).expect("json");
        let sn = Fake::new().ok(json!([null]));
        let done = run(Kind::AddComment, &sn, &args).await;
        assert_eq!(
            message(&done),
            "Cannot read properties of null (reading 'sys_id')"
        );
        assert_eq!(sn.calls().len(), 1);
    }
}
