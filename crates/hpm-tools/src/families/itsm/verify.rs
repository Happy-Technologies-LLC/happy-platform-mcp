//! What a write actually did, read from the record the Table API returns for it
//! (asked for with `sysparm_display_value=all`). ServiceNow answers 200 and
//! silently drops a read-only or protected field, so a status code proves nothing.

use serde_json::Value;

use super::js_out::{prop, tpl};

/// The stored value of `field` (`{value, display_value}` or a plain value);
/// `None` when the record has no such field.
pub(super) fn value(record: &Value, field: &str) -> Option<String> {
    let v = prop(Some(record), field)?;
    Some(match v {
        Value::Null => String::new(),
        Value::Object(m) => tpl(m.get("value")),
        v => tpl(Some(v)),
    })
}

/// The display value of `field`, when the record carries one.
pub(super) fn display<'a>(record: &'a Value, field: &str) -> Option<&'a str> {
    prop(prop(Some(record), field), "display_value").and_then(Value::as_str)
}

/// `Closed (107)`, or the stored value alone without a display value.
pub(super) fn labelled(record: &Value, field: &str) -> String {
    let stored = value(record, field).unwrap_or_default();
    match display(record, field) {
        _ if stored.is_empty() => "(empty)".to_owned(),
        Some(d) if !d.is_empty() && !d.eq_ignore_ascii_case(&stored) => format!("{d} ({stored})"),
        _ => stored,
    }
}

fn text(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_owned()
}

/// A requested field the returned record does not show as requested.
pub(super) struct Miss {
    pub field: String,
    pub why: String,
}

/// A reference that was stored but points at nothing.
pub(super) const NAMES_NO_RECORD: &str = "names no record you can read";
/// An empty comment or work note: nothing could have been added.
pub(super) const EMPTY_ENTRY: &str = "the text is empty, so there is no entry to add";

/// Why `field` of `after` does not prove that `requested` was written; `None`
/// when it does. `before` is the record as read before the write.
fn why_not(field: &str, requested: &str, before: &Value, after: &Value) -> Option<String> {
    match field {
        // A journal field's value is always empty; the entries are its display
        // value. An entry that was already there proves nothing, so the record
        // must also have changed.
        "comments" | "work_notes" => {
            let entries = display(after, field)
                .map(str::to_owned)
                .or_else(|| value(after, field))
                .unwrap_or_default();
            let requested = text(requested);
            let unchanged = value(after, "sys_mod_count")
                .is_some_and(|n| value(before, "sys_mod_count") == Some(n));
            if requested.is_empty() {
                return Some(EMPTY_ENTRY.to_owned());
            }
            (unchanged || !text(&entries).contains(&requested))
                .then(|| "no new entry in the returned record".to_owned())
        }
        _ => {
            let Some(stored) = value(after, field) else {
                return Some("the returned record does not have this field".to_owned());
            };
            let applied = match field {
                "close_notes" | "fix_notes" | "cause_notes" => {
                    text(&stored).contains(&text(requested))
                }
                // A sys_id in either letter case.
                "assigned_to" | "assignment_group" => stored.eq_ignore_ascii_case(requested),
                _ => stored == requested,
            };
            if !applied {
                return Some(format!(
                    "requested {requested:?}, the record has {}",
                    labelled(after, field)
                ));
            }
            (matches!(field, "assigned_to" | "assignment_group")
                && !stored.is_empty()
                && display(after, field) == Some(""))
            .then(|| format!("{stored} is stored, but it {NAMES_NO_RECORD}"))
        }
    }
}

/// The fields of the update body `data` that `after` does not show as written.
pub(super) fn missed(data: &Value, before: &Value, after: &Value) -> Vec<Miss> {
    data.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(field, requested)| {
            why_not(field, &tpl(Some(requested)), before, after).map(|why| Miss {
                field: field.clone(),
                why,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fields(data: Value, before: Value, after: Value) -> Vec<String> {
        missed(&data, &before, &after)
            .into_iter()
            .map(|m| m.field)
            .collect()
    }

    #[test]
    fn journal_needs_the_entry_and_a_changed_record() {
        let data = json!({"comments": "line one\r\nline two"});
        let entry =
            json!({"value": "", "display_value": "2026 - A (Comments)\nline one\nline two\n\n"});
        let count = |n: &str| json!({"value": n, "display_value": n});
        let before = json!({"sys_mod_count": "1"});
        let after = |c: &Value, n: &str| json!({"comments": c, "sys_mod_count": count(n)});
        assert!(fields(data.clone(), before.clone(), after(&entry, "2")).is_empty());
        // The same text was there already and nothing changed: dropped.
        assert_eq!(
            fields(data.clone(), before.clone(), after(&entry, "1")),
            ["comments"]
        );
        let empty = json!({"value": "", "display_value": ""});
        assert_eq!(fields(data, before, after(&empty, "2")), ["comments"]);
    }

    #[test]
    fn values_must_match_and_a_dangling_reference_is_reported() {
        let data = json!({"state": 6, "assigned_to": "ab", "close_notes": "n"});
        let after = json!({
            "state": {"value": "6", "display_value": "Resolved"},
            "assigned_to": {"value": "AB", "display_value": ""},
            "close_notes": "n"
        });
        assert_eq!(fields(data.clone(), json!({}), after), ["assigned_to"]);
        assert_eq!(
            fields(data, json!({}), json!({"state": "2", "assigned_to": "ab"})),
            ["state", "close_notes"]
        );
    }
}
