//! Pure normalizers for the lane A tools: every table the call reads or writes,
//! with written fields, written script values (D-05 rule 5, escalated centrally),
//! encoded-query predicate/ordering fields and `javascript:` query operands
//! (rejected centrally unless allowlisted, RFC §3.2).
//!
//! Writes go through [`Operation::on_table`], so a write to an execute-class,
//! admin or unknown table escalates (table rule) before policy sees it.

use hpm_types::operation::{Action, Operation, OperationSet, Subject, is_script_value};
use hpm_types::tool::{NormalizeInput, ToolError};
use serde_json::Value;

use crate::logic::bulk_limits::{
    MAX_TABLE_NAME_LENGTH, assert_sys_id, assert_table_name, resolve_batch_placeholders,
    validate_batch_create_operations, validate_batch_updates,
};
use crate::logic::encoded_query::{add_order_by_fields, analyze_query};
use crate::logic::nl::parse_natural_language_value;

fn csv(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_str)
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn contains_script(value: &Value) -> bool {
    match value {
        Value::String(s) => is_script_value(s),
        Value::Array(items) => items.iter().any(contains_script),
        Value::Object(map) => map.values().any(contains_script),
        _ => false,
    }
}

fn written(data: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let Some(map) = data.and_then(Value::as_object) else {
        return (Vec::new(), Vec::new());
    };
    let fields = map.keys().cloned().collect();
    let scripts = map
        .iter()
        .filter(|(_, v)| contains_script(v))
        .map(|(k, _)| k.clone())
        .collect();
    (fields, scripts)
}

/// TF-1: the 6.2.0 `TABLE_NAME_PATTERN` (`^[A-Za-z0-9_]{1,80}$`), so
/// classification only ever sees a plain table name. Fixed text naming the key.
fn table_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    let value = string_arg(args, key)?;
    if assert_table_name(args.get(key), key).is_err() {
        return Err(ToolError::InvalidParams(format!(
            "{key} must be a table name of 1-{MAX_TABLE_NAME_LENGTH} letters, digits or underscores"
        )));
    }
    Ok(value)
}

/// A string argument (metadata tools check identifiers separately).
fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidParams(format!("{key} must be a string")))
}

/// TF-1: Get and Update address one record; `sys_id` must be a sys_id.
fn sys_id_arg(args: &Value) -> Result<(), ToolError> {
    assert_sys_id(args.get("sys_id"), "sys_id").map_err(|_| {
        ToolError::InvalidParams(
            "sys_id must be a 32-character lowercase hexadecimal sys_id".into(),
        )
    })
}

/// Table and field names the metadata tools interpolate into encoded queries:
/// anything else could add `^OR`/`^NQ` predicates or a `javascript:` operand.
fn is_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$'))
}

/// The 7.0 error for a metadata identifier argument that is not a plain name
/// (checked by the normalizer and again by the handler).
pub fn identifier_error(args: &Value, key: &str) -> Option<String> {
    let ok = args
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(is_identifier);
    (!ok).then(|| format!("{key} must contain only letters, digits, '_', '.' or '$'"))
}

fn base(tool: &'static str, action: Action, input: &NormalizeInput<'_>) -> Operation {
    Operation::new(Subject::Tool(tool), action)
        .instance_id(input.instance.map(|i| i.instance_id.clone()))
}

fn one(op: Operation) -> Result<OperationSet, ToolError> {
    Ok(OperationSet(vec![op]))
}

fn read_query(
    tool: &'static str,
    table: &str,
    query: Option<&str>,
    fields: Option<&Value>,
    order_by: Option<&Value>,
    input: &NormalizeInput<'_>,
) -> Result<Operation, ToolError> {
    let info = query.map(analyze_query).unwrap_or_default();
    let mut ordering = info.ordering_fields;
    add_order_by_fields(&mut ordering, order_by)?;
    Ok(base(tool, Action::Read, input)
        .on_table(table, input.classification)
        .returned_fields(csv(fields))
        .predicate_fields(info.predicate_fields)
        .ordering_fields(ordering)
        .query_script_operands(info.script_operands))
}

pub fn query_table(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    let table = table_arg(args, "table_name")?;
    one(read_query(
        "SN-Query-Table",
        table,
        args.get("query").and_then(Value::as_str),
        args.get("fields"),
        args.get("order_by"),
        input,
    )?)
}

pub fn natural_language_search(
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    // TF-1 (review-final L-4): `table` is classified like `table_name`.
    let table = match args.get("table") {
        None => "incident",
        Some(_) => table_arg(args, "table")?,
    };
    let encoded = parse_natural_language_value(args.get("query"), Some(table))
        .ok()
        .map(|r| r.encoded_query)
        .filter(|q| !q.is_empty());
    one(read_query(
        "SN-Natural-Language-Search",
        table,
        encoded.as_deref(),
        args.get("fields"),
        args.get("order_by"),
        input,
    )?)
}

pub fn get_record(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    let table = table_arg(args, "table_name")?;
    sys_id_arg(args)?;
    one(base("SN-Get-Record", Action::Read, input)
        .on_table(table, input.classification)
        .returned_fields(csv(args.get("fields"))))
}

fn write_one(
    tool: &'static str,
    action: Action,
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    let table = table_arg(args, "table_name")?;
    let (fields, scripts) = written(args.get("data"));
    one(base(tool, action, input)
        .on_table(table, input.classification)
        .written_fields(fields)
        .written_script_fields(scripts))
}

pub fn create_record(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    write_one("SN-Create-Record", Action::Create, args, input)
}

pub fn update_record(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    sys_id_arg(args)?;
    write_one("SN-Update-Record", Action::Update, args, input)
}

fn metadata(
    tool: &'static str,
    key: &str,
    keys: &[&str],
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    let table = string_arg(args, key)?;
    for k in keys {
        if let Some(e) = identifier_error(args, k) {
            return Err(ToolError::InvalidParams(e));
        }
    }
    one(base(tool, Action::Metadata, input).on_table(table, input.classification))
}

pub fn get_table_schema(
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    metadata(
        "SN-Get-Table-Schema",
        "table_name",
        &["table_name"],
        args,
        input,
    )
}

pub fn discover_table_schema(
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    metadata(
        "SN-Discover-Table-Schema",
        "table_name",
        &["table_name"],
        args,
        input,
    )
}

pub fn explain_field(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    metadata(
        "SN-Explain-Field",
        "table",
        &["table", "field"],
        args,
        input,
    )
}

pub fn list_available_tables(
    _args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    one(base("SN-List-Available-Tables", Action::Metadata, input))
}

/// One op per element at `/<key>/<i>`. An input the bulk validator rejects gets
/// one table-less placeholder mutation instead: the handler re-validates and
/// answers the 6.2.0 validation text before any request, so nothing is written.
fn batch(
    tool: &'static str,
    key: &str,
    action: Action,
    data: Option<Vec<Value>>,
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    let items = args.get(key).and_then(Value::as_array);
    let (Some(items), Some(data)) = (items, data) else {
        return one(base(tool, action, input));
    };
    let mut ops = Vec::with_capacity(items.len());
    for (i, (item, data)) in items.iter().zip(&data).enumerate() {
        let table = item
            .get("table")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (fields, scripts) = written(Some(data));
        ops.push(
            base(tool, action, input)
                .on_table(table, input.classification)
                .at(format!("/{key}/{i}"))
                .written_fields(fields)
                .written_script_fields(scripts),
        );
    }
    Ok(OperationSet(ops))
}

/// A stand-in sys_id for a placeholder ref: what the wire carries instead.
const REF_STAND_IN: &str = "00000000000000000000000000000000";

/// Data of each operation with every well-formed `${name}` ref to an earlier
/// operation replaced as the handler would, so refs are not script values.
fn batch_create_data(args: &Value) -> Option<Vec<Value>> {
    let serialized = validate_batch_create_operations(args.get("operations")).ok()?;
    let ops = args.get("operations")?.as_array()?;
    let mut earlier = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(ops.len());
    for (i, (op, s)) in ops.iter().zip(&serialized).enumerate() {
        out.push(serde_json::from_str(&resolve_batch_placeholders(s, &earlier)).ok()?);
        earlier.insert(batch_ref_name(op, i), REF_STAND_IN.to_owned());
    }
    Some(out)
}

/// The name an operation's sys_id is saved under (`save_as` or `operation_<i>`).
pub fn batch_ref_name(op: &Value, i: usize) -> String {
    match op.get("save_as") {
        Some(v) if crate::families::crud::json::truthy(Some(v)) => {
            crate::logic::js::to_js_string(v)
        }
        _ => format!("operation_{i}"),
    }
}

pub fn batch_create(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    let data = batch_create_data(args);
    batch(
        "SN-Batch-Create",
        "operations",
        Action::Create,
        data,
        args,
        input,
    )
}

pub fn batch_update(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    let data = validate_batch_updates(args.get("updates"))
        .ok()
        .and_then(|()| {
            let items = args.get("updates")?.as_array()?;
            Some(
                items
                    .iter()
                    .map(|u| u.get("data").cloned().unwrap_or(Value::Null))
                    .collect(),
            )
        });
    batch(
        "SN-Batch-Update",
        "updates",
        Action::Update,
        data,
        args,
        input,
    )
}

/// One operation for the whole call: the table, the query's predicate/ordering
/// fields and `javascript:` operands (so the guard sees the query that selects
/// the records), the fields a bulk update writes, and the fields a dry run reads
/// back for its sample.
fn bulk(
    tool: &'static str,
    action: Action,
    args: &Value,
    input: &NormalizeInput<'_>,
) -> Result<OperationSet, ToolError> {
    let table = table_arg(args, "table")?;
    let info = args
        .get("query")
        .and_then(Value::as_str)
        .map(analyze_query)
        .unwrap_or_default();
    let mut op = base(tool, action, input)
        .on_table(table, input.classification)
        .returned_fields(
            ["sys_id", "number", "name", "short_description"]
                .map(str::to_owned)
                .to_vec(),
        )
        .predicate_fields(info.predicate_fields)
        .ordering_fields({
            let mut ordering = info.ordering_fields;
            if !ordering.iter().any(|f| f == "sys_id") {
                ordering.push("sys_id".to_owned());
            }
            ordering
        })
        .query_script_operands(info.script_operands);
    if action == Action::Update {
        let (fields, scripts) = written(args.get("data"));
        op = op.written_fields(fields).written_script_fields(scripts);
    }
    one(op)
}

pub fn bulk_update(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    bulk("SN-Bulk-Update", Action::Update, args, input)
}

pub fn bulk_delete(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    bulk("SN-Bulk-Delete", Action::Delete, args, input)
}

pub fn aggregate(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    let table = table_arg(args, "table_name")?;
    let info = args
        .get("query")
        .and_then(Value::as_str)
        .map(analyze_query)
        .unwrap_or_default();
    let mut returned = csv(args.get("group_by"));
    for key in ["sum_fields", "avg_fields", "min_fields", "max_fields"] {
        returned.extend(csv(args.get(key)));
    }
    let mut predicates = info.predicate_fields;
    let mut ordering = info.ordering_fields;
    let mut scripts = info.script_operands;
    if let Some(having) = args.get("having").and_then(Value::as_str) {
        for field in having_fields(having) {
            if !predicates.contains(&field) {
                predicates.push(field);
            }
        }
        scripts.extend(analyze_query(having).script_operands);
    }
    if let Some(order_by) = args.get("order_by").and_then(Value::as_str) {
        for field in order_by_fields(order_by) {
            if !ordering.contains(&field) {
                ordering.push(field);
            }
        }
    }
    one(base("SN-Aggregate", Action::Read, input)
        .on_table(table, input.classification)
        .returned_fields(returned)
        .predicate_fields(predicates)
        .ordering_fields(ordering)
        .query_script_operands(scripts))
}

/// The fields a `having` clause (`count^priority^>^3,avg^field^<^2`) filters
/// groups on: the second `^` part of each comma-separated condition. A
/// condition that does not read that way is reported as the all-fields wildcard.
fn having_fields(having: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for condition in having.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let parts: Vec<&str> = condition.split('^').collect();
        let field = match parts.as_slice() {
            [_, field, _, ..] if field_like(field) => (*field).to_owned(),
            _ => "*".to_owned(),
        };
        if !out.contains(&field) {
            out.push(field);
        }
    }
    out
}

/// The fields an `order_by` (`priority^DESC,COUNT^DESC,avg(field)`) sorts on.
/// `COUNT` is not a field; `agg(field)` names its field; anything else that is
/// not a field name is the all-fields wildcard.
fn order_by_fields(order_by: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in order_by.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let head = entry.split('^').next().unwrap_or_default().trim();
        let field = if head.eq_ignore_ascii_case("count") {
            continue;
        } else if let Some(inner) = head
            .split_once('(')
            .and_then(|(_, rest)| rest.strip_suffix(')'))
        {
            inner.trim()
        } else {
            head
        };
        let field = if field_like(field) { field } else { "*" };
        if !out.iter().any(|f| f == field) {
            out.push(field.to_owned());
        }
    }
    out
}

fn field_like(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
}

/// One operation for the whole call: the table, the key fields the lookups
/// filter on, and the union of fields the manifest writes (with the ones that
/// carry script values flagged).
pub fn upsert_records(args: &Value, input: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    let table = table_arg(args, "table_name")?;
    let keys: Vec<String> = args
        .get("key_fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_owned))
        .collect();
    let mut fields: Vec<String> = Vec::new();
    let mut scripts: Vec<String> = Vec::new();
    for record in args
        .get("records")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (names, flagged) = written(Some(record));
        for name in names {
            if !fields.contains(&name) {
                fields.push(name);
            }
        }
        for name in flagged {
            if !scripts.contains(&name) {
                scripts.push(name);
            }
        }
    }
    let mut returned = vec!["sys_id".to_owned(), "sys_scope".to_owned()];
    returned.extend(fields.iter().cloned());
    one(base("SN-Upsert-Records", Action::Update, input)
        .on_table(table, input.classification)
        .returned_fields(returned)
        .predicate_fields(keys)
        .written_fields(fields)
        .written_script_fields(scripts))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use hpm_types::operation::{ClassificationSnapshot, TableClass};
    use serde_json::json;

    use super::*;

    fn snapshot() -> ClassificationSnapshot {
        let mut s = ClassificationSnapshot::default();
        s.known_tables = ["incident", "problem", "sys_script_include", "sys_user"]
            .iter()
            .map(|t| (*t).to_owned())
            .collect::<HashSet<_>>();
        s.complete = true;
        s
    }

    fn run(
        f: fn(&Value, &NormalizeInput<'_>) -> Result<OperationSet, ToolError>,
        args: Value,
    ) -> OperationSet {
        let snap = snapshot();
        f(&args, &NormalizeInput::new(None, &snap)).expect("normalizes")
    }

    #[test]
    fn query_table_carries_operands_for_the_central_guard() {
        let set = run(
            query_table,
            json!({"table_name": "incident", "query": "short_description=javascript:gs.setProperty('a','b')", "order_by": "-priority", "fields": "number, state"}),
        );
        let op = &set.0[0];
        assert_eq!(op.action, Action::Read);
        assert_eq!(op.query_script_operands, ["gs.setProperty('a','b')"]);
        assert_eq!(op.ordering_fields, ["priority"]);
        assert_eq!(op.returned_fields, ["number", "state"]);
    }

    #[test]
    fn order_by_reports_every_sort_key_and_refuses_injected_conditions() {
        let set = run(
            query_table,
            json!({"table_name": "incident", "query": "ORDERBYpriority", "order_by": "-caller_id.name, priority,number"}),
        );
        assert_eq!(
            set.0[0].ordering_fields,
            ["priority", "caller_id.name", "number"]
        );
        let snap = snapshot();
        let input = NormalizeInput::new(None, &snap);
        for (tool, args) in [
            (
                query_table as fn(&Value, &NormalizeInput<'_>) -> _,
                json!({"table_name": "incident", "order_by": "number^active=true"}),
            ),
            (
                natural_language_search,
                json!({"query": "P1 incidents", "order_by": "DESCnumber"}),
            ),
        ] {
            assert!(
                matches!(tool(&args, &input), Err(ToolError::InvalidParams(m)) if m.starts_with("order_by")),
                "{args}"
            );
        }
    }

    #[test]
    fn aggregate_reports_having_and_order_by_fields_and_screens_having_scripts() {
        let set = run(
            aggregate,
            json!({
                "table_name": "incident",
                "query": "active=true",
                "group_by": "priority",
                "having": "count^caller_id.u_secret^>^3,avg^reassignment_count^<^JavaScript:gs.getUserID()",
                "order_by": "u_rank^DESC,COUNT^DESC,sum(business_duration)"
            }),
        );
        let op = &set.0[0];
        assert_eq!(op.action, Action::Read);
        assert_eq!(
            op.predicate_fields,
            ["active", "caller_id.u_secret", "reassignment_count"]
        );
        assert_eq!(op.ordering_fields, ["u_rank", "business_duration"]);
        assert_eq!(op.query_script_operands, ["gs.getUserID()"]);
        let odd = run(
            aggregate,
            json!({"table_name": "incident", "having": "count^>^3", "order_by": "(x)^DESC"}),
        );
        assert_eq!(odd.0[0].predicate_fields, ["*"]);
        assert_eq!(odd.0[0].ordering_fields, ["x"]);
    }

    #[test]
    fn natural_language_operands_come_from_the_parsed_query() {
        let set = run(
            natural_language_search,
            json!({"query": "incidents assigned to me"}),
        );
        assert_eq!(set.0[0].table.as_deref(), Some("incident"));
        assert_eq!(set.0[0].query_script_operands, ["gs.getUserID()"]);
    }

    #[test]
    fn writes_escalate_by_table_and_flag_script_values() {
        let set = run(
            create_record,
            json!({"table_name": "sys_script_include", "data": {"script": "x"}}),
        );
        assert_eq!(set.0[0].action, Action::Execute);
        let set = run(
            update_record,
            json!({"table_name": "sys_user", "sys_id": "0123456789abcdef0123456789abcdef", "data": {"roles": "admin"}}),
        );
        assert_eq!(set.0[0].action, Action::AdminWrite);
        let set = run(
            update_record,
            json!({"table_name": "u_unknown", "sys_id": "0123456789abcdef0123456789abcdef", "data": {}}),
        );
        assert_eq!(
            (set.0[0].action, set.0[0].class),
            (Action::Execute, TableClass::Unknown)
        );
        let mut set = run(
            create_record,
            json!({"table_name": "incident", "data": {"short_description": "ok", "u_q": {"x": "javascript:gs.log(1)"}}}),
        );
        assert_eq!(set.0[0].written_script_fields, ["u_q"]);
        set.escalate_written_scripts();
        assert_eq!(set.0[0].action, Action::Execute);
    }

    #[test]
    fn batches_classify_every_element_at_its_location() {
        let set = run(
            batch_create,
            json!({"operations": [
                {"table": "incident", "data": {"a": "1"}},
                {"table": "sys_user", "data": {"b": "${x}"}}
            ]}),
        );
        assert_eq!(set.0.len(), 2);
        assert_eq!(set.0[1].arg_location, "/operations/1");
        assert_eq!(set.0[1].action, Action::AdminWrite);
        let set = run(
            batch_update,
            json!({"updates": [{"table": "problem", "sys_id": "0123456789abcdef0123456789abcdef", "data": {"state": "2"}}]}),
        );
        assert_eq!(set.0[0].action, Action::Update);
        assert_eq!(set.0[0].arg_location, "/updates/0");
    }

    #[test]
    fn invalid_batches_get_one_placeholder_mutation() {
        let set = run(
            batch_create,
            json!({"operations": [{"table": "bad table"}]}),
        );
        assert_eq!(set.0.len(), 1);
        assert!(set.0[0].action.is_mutation());
        assert!(set.0[0].table.is_none());
    }

    #[test]
    fn record_tools_need_a_table_name_and_a_sys_id() {
        let snap = snapshot();
        let input = NormalizeInput::new(None, &snap);
        let id = "0123456789abcdef0123456789abcdef";
        type Norm = fn(&Value, &NormalizeInput<'_>) -> Result<OperationSet, ToolError>;
        let table_msg = "table_name must be a table name of 1-80 letters, digits or underscores";
        let sys_id_msg = "sys_id must be a 32-character lowercase hexadecimal sys_id";
        let long = "a".repeat(81);
        let cases: [(Norm, Value, &str); 7] = [
            (query_table, json!({"table_name": "bad table!"}), table_msg),
            (query_table, json!({"table_name": long}), table_msg),
            (
                create_record,
                json!({"table_name": "incident.x", "data": {}}),
                table_msg,
            ),
            (
                get_record,
                json!({"table_name": "", "sys_id": id}),
                table_msg,
            ),
            (
                get_record,
                json!({"table_name": "incident", "sys_id": "../x"}),
                sys_id_msg,
            ),
            (
                update_record,
                json!({"table_name": "incident", "data": {}}),
                sys_id_msg,
            ),
            (
                update_record,
                json!({"table_name": "incident", "sys_id": id.to_uppercase(), "data": {}}),
                sys_id_msg,
            ),
        ];
        for (f, args, msg) in cases {
            assert!(
                matches!(f(&args, &input), Err(ToolError::InvalidParams(m)) if m == msg),
                "{args}"
            );
        }
        run(
            get_record,
            json!({"table_name": "u_Custom_1", "sys_id": id}),
        );
    }

    /// Review-final L-4 (TF-1): SN-Natural-Language-Search's `table` must be a
    /// plain table name too; absent still means `incident`.
    #[test]
    fn natural_language_search_table_is_a_table_name() {
        let snap = snapshot();
        let input = NormalizeInput::new(None, &snap);
        let msg = "table must be a table name of 1-80 letters, digits or underscores";
        for table in [
            json!("incident^ORactive=true"),
            json!(""),
            json!("a".repeat(81)),
        ] {
            let args = json!({"query": "high priority", "table": table});
            assert!(
                matches!(natural_language_search(&args, &input), Err(ToolError::InvalidParams(m)) if m == msg),
                "{args}"
            );
        }
        assert!(matches!(
            natural_language_search(&json!({"query": "x", "table": 5}), &input),
            Err(ToolError::InvalidParams(m)) if m == "table must be a string"
        ));
        run(
            natural_language_search,
            json!({"query": "high priority", "table": "u_Custom_1"}),
        );
        run(natural_language_search, json!({"query": "high priority"}));
    }

    #[test]
    fn metadata_names_must_be_identifiers() {
        let snap = snapshot();
        let input = NormalizeInput::new(None, &snap);
        type Norm = fn(&Value, &NormalizeInput<'_>) -> Result<OperationSet, ToolError>;
        let cases: [(Norm, Value); 4] = [
            (
                explain_field,
                json!({"table": "incident", "field": "x^ORelement=javascript:gs.log(1)"}),
            ),
            (
                explain_field,
                json!({"table": "incident^NQname=sys_user", "field": "state"}),
            ),
            (
                discover_table_schema,
                json!({"table_name": "incident^NQname=javascript:x"}),
            ),
            (get_table_schema, json!({"table_name": "incident^ORname=x"})),
        ];
        for (f, args) in cases {
            assert!(matches!(f(&args, &input), Err(ToolError::InvalidParams(_))));
        }
        let ok = run(
            explain_field,
            json!({"table": "u_x$1", "field": "caller_id.name"}),
        );
        assert_eq!(ok.0.len(), 1);
    }

    #[test]
    fn batch_refs_to_earlier_operations_are_not_script_values() {
        let set = run(
            batch_create,
            json!({"operations": [
                {"table": "incident", "data": {}, "save_as": "p"},
                {"table": "incident", "data": {"parent": "${p}"}},
                {"table": "incident", "data": {"x": "${operation_1}"}},
                {"table": "incident", "data": {"y": "${later}"}}
            ]}),
        );
        assert!(set.0[1].written_script_fields.is_empty());
        assert!(set.0[2].written_script_fields.is_empty());
        assert_eq!(set.0[3].written_script_fields, ["y"]);
    }

    #[test]
    fn bulk_tools_are_one_operation_carrying_the_query_and_written_fields() {
        let set = run(
            bulk_update,
            json!({"table": "incident", "query": "active=true^priority=javascript:gs.log(1)", "data": {"state": "7"}}),
        );
        let op = &set.0[0];
        assert_eq!((set.0.len(), op.action), (1, Action::Update));
        assert_eq!(op.written_fields, ["state"]);
        assert_eq!(op.query_script_operands, ["gs.log(1)"]);
        assert!(op.predicate_fields.contains(&"active".to_owned()));
        let set = run(
            bulk_delete,
            json!({"table": "sys_script_include", "query": "active=false"}),
        );
        assert_eq!(set.0[0].action, Action::Execute);
        let snap = snapshot();
        assert!(
            bulk_delete(
                &json!({"table": "bad table", "query": "a=b"}),
                &NormalizeInput::new(None, &snap)
            )
            .is_err()
        );
    }
}
