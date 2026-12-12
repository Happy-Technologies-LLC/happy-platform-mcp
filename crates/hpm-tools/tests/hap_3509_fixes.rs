//! HAP-3509 (GitHub #100, #103): tool behavior the 6.2.0 goldens could not
//! pin because 6.2.0 got it wrong, end to end through the tool against the stub
//! ServiceNow instance.

#[allow(dead_code, reason = "support is shared with the golden tests")]
mod support;

use serde_json::{Value, json};
use support::harness::{self, World};
use support::scenarios::Scenario;
use support::stub_sn::sys_id;

async fn call(id: &str, sc: Scenario, tool: &str, args: Value) -> harness::CallResult {
    let world = World::start().await;
    harness::call_tool(&world, id, sc, tool, args)
        .await
        .expect("call")
}

fn text_of(r: &harness::CallResult) -> String {
    r.response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

/// #100: SN-Create-Workflow returned `Cannot read properties of undefined`
/// after creating everything. It now reports the sys_ids it created.
#[tokio::test]
async fn create_workflow_reports_the_created_sys_ids() {
    let r = call(
        "hap3509/create-workflow",
        Scenario::default(),
        "SN-Create-Workflow",
        json!({
            "name": "Triage", "table": "incident", "publish": true, "progress": false,
            "activities": [
                {"id": "start", "name": "Start"},
                {"id": "finish", "name": "Finish"}
            ],
            "transitions": [{"from": "start", "to": "finish"}]
        }),
    )
    .await;
    let text = text_of(&r);
    assert_ne!(r.response["result"]["isError"], json!(true), "{text}");
    // The stub numbers its created rows 1.. in request order: workflow,
    // version, two activities, one transition.
    let created = |table: &str, n: u32| sys_id(&format!("created:{table}"), n);
    let workflow = created("wf_workflow", 1);
    let version = created("wf_workflow_version", 2);
    let start = created("wf_activity", 3);
    let finish = created("wf_activity", 4);
    let transition = created("wf_transition", 5);
    assert!(
        text.contains(&format!("Workflow sys_id: {workflow}")),
        "{text}"
    );
    assert!(
        text.contains(&format!("Version sys_id: {version}")),
        "{text}"
    );
    assert!(text.contains("Status: Published"), "{text}");
    let json_start = text.find("Full result:\n").expect("full result") + "Full result:\n".len();
    let full: Value = serde_json::from_str(&text[json_start..]).expect("result json");
    assert_eq!(
        full,
        json!({
            "workflow_sys_id": workflow,
            "version_sys_id": version,
            "activity_sys_ids": {"start": start, "finish": finish},
            "transition_sys_ids": [transition],
            "published": true,
            "start_activity": start
        })
    );
}
