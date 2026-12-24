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
    let Some(stored) = value(record, field) else {
        return "(not returned)".to_owned();
    };
    match display(record, field) {
        _ if stored.is_empty() => "(empty)".to_owned(),
        Some(d) if !d.is_empty() && !d.eq_ignore_ascii_case(&stored) => format!("{d} ({stored})"),
        _ => stored,
    }
}

fn text(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_owned()
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Element names that count as markup. Anything else in angle brackets
/// (`<hostname>`) is part of the text.
const HTML_ELEMENTS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "blockquote",
    "body",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "details",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "font",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "link",
    "main",
    "mark",
    "meta",
    "nav",
    "ol",
    "p",
    "pre",
    "q",
    "s",
    "samp",
    "script",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "u",
    "ul",
    "var",
    "wbr",
];

/// Whether `tag`, the text after a `<`, opens or closes a known element or a
/// comment.
fn is_markup(tag: &str) -> bool {
    if tag.starts_with('!') {
        return true;
    }
    let tag = tag.strip_prefix('/').unwrap_or(tag);
    let end = tag
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(tag.len());
    let (name, rest) = tag.split_at(end);
    rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        && HTML_ELEMENTS.iter().any(|e| e.eq_ignore_ascii_case(name))
}

/// `s` without its HTML tags.
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        match rest.find('>').filter(|_| is_markup(&rest[1..])) {
            Some(close) => rest = &rest[close + 1..],
            None => {
                out.push('<');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The character a reference (`amp`, `#64`, `#x40`) stands for.
fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => {
            let digits = name.strip_prefix('#')?;
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            };
            char::from_u32(code)?
        }
    })
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        match rest
            .find(';')
            .and_then(|end| entity(&rest[..end]).map(|c| (c, end)))
        {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    out
}

/// Whether a note field holds `requested`. Text around it counts only when this
/// write `changed` the field; an unchanged value must equal it, or it may be old
/// text that merely contains the request. An `html` field is also compared with
/// tags, character references and white space set aside (ServiceNow may store
/// `@` as `&#64;`).
fn note_holds(stored: &str, requested: &str, html: bool, changed: bool) -> bool {
    let holds = |stored: &str, want: &str| {
        if changed {
            stored.contains(want)
        } else {
            stored == want
        }
    };
    if holds(&text(stored), &text(requested)) {
        return true;
    }
    if !html {
        return false;
    }
    let plain = |s: &str| squash(&decode_entities(&strip_tags(s)));
    let stored = plain(stored);
    [plain(requested), squash(requested)]
        .iter()
        .any(|want| !want.is_empty() && holds(&stored, want))
}

/// A requested field the returned record does not show as requested.
pub(super) struct Miss {
    pub field: String,
    pub why: String,
    /// The returned record does not hold the field (e.g. no read access), so
    /// whether it was written is unknown.
    pub unconfirmed: bool,
}

/// A reference that was stored but points at nothing.
pub(super) const NAMES_NO_RECORD: &str = "names no record you can read";
/// An empty comment or work note: nothing could have been added.
pub(super) const EMPTY_ENTRY: &str = "the text is empty, so there is no entry to add";
/// A state number that was stored but is not one of the instance's choices.
pub(super) const NO_STATE_CHOICE: &str = "has no state choice on this instance";
const ABSENT: &str = "the returned record does not have this field";

/// Why `field` of `after` does not prove that `requested` was written; `None`
/// when it does. `before` is the record as read before the write.
fn why_not(field: &str, requested: &str, before: &Value, after: &Value) -> Option<String> {
    match field {
        // A journal field's value is always empty; the entries are its display
        // value. An entry that was already there proves nothing, so the record
        // must also have changed.
        "comments" | "work_notes" => {
            let requested = text(requested);
            if requested.is_empty() {
                return Some(EMPTY_ENTRY.to_owned());
            }
            let Some(entries) = display(after, field)
                .map(str::to_owned)
                .or_else(|| value(after, field))
            else {
                return Some(ABSENT.to_owned());
            };
            let unchanged = value(after, "sys_mod_count")
                .is_some_and(|n| value(before, "sys_mod_count") == Some(n));
            (unchanged || !text(&entries).contains(&requested))
                .then(|| "no new entry in the returned record".to_owned())
        }
        _ => {
            let Some(stored) = value(after, field) else {
                return Some(ABSENT.to_owned());
            };
            let applied = match field {
                "close_notes" | "fix_notes" | "cause_notes" => {
                    let changed = value(before, field).is_none_or(|b| text(&b) != text(&stored));
                    note_holds(&stored, requested, field != "close_notes", changed)
                }
                // A sys_id in either letter case.
                "assigned_to" | "assignment_group" => stored.eq_ignore_ascii_case(requested),
                _ => stored == requested,
            };
            if !applied {
                return Some(format!(
                    "requested \"{requested}\", the record has {}",
                    labelled(after, field)
                ));
            }
            // A choice value without a label is displayed as itself.
            if field == "state" && !stored.is_empty() && display(after, field) == Some(&stored) {
                return Some(format!("{stored} is stored, but it {NO_STATE_CHOICE}"));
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
                unconfirmed: why == ABSENT,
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
    fn html_notes_match_their_encoded_form() {
        let data =
            json!({"fix_notes": "R&D's fix: ops@example.com\nif a < b！", "cause_notes": "a<b>c"});
        let after = json!({
            "fix_notes": "<p>R&amp;D&#39;s fix: ops&#64;example.com<br/>if a &lt; b&#xFF01;</p>",
            "cause_notes": "a&lt;b&gt;c"
        });
        assert!(fields(data.clone(), json!({}), after).is_empty());
        let other = json!({"fix_notes": "<p>R&amp;D</p>", "cause_notes": ""});
        assert_eq!(fields(data, json!({}), other), ["fix_notes", "cause_notes"]);
    }

    #[test]
    fn a_placeholder_the_sanitizer_dropped_is_a_miss() {
        let data = json!({"fix_notes": "restart <hostname> now"});
        let lost = json!({"fix_notes": "<p>restart  now</p>"});
        assert_eq!(fields(data.clone(), json!({}), lost), ["fix_notes"]);
        for kept in [
            "<p>restart &lt;hostname&gt; now</p>",
            "<div class=\"x\">restart <hostname><br/>now</div>",
        ] {
            let after = json!({ "fix_notes": kept });
            assert!(fields(data.clone(), json!({}), after).is_empty(), "{kept}");
        }
    }

    #[test]
    fn old_notes_that_contain_the_request_are_not_a_write() {
        let data = json!({"close_notes": "Fixed", "fix_notes": "Fixed"});
        let old = json!({"close_notes": "Not Fixed", "fix_notes": "<p>Not Fixed</p>"});
        assert_eq!(
            fields(data.clone(), old.clone(), old),
            ["close_notes", "fix_notes"]
        );
        // Run again with the same notes: unchanged, and equal.
        let same = json!({"close_notes": "Fixed", "fix_notes": "<p>Fixed</p>"});
        assert!(fields(data.clone(), same.clone(), same).is_empty());
        // A change may add text around the request.
        let before = json!({"close_notes": "", "fix_notes": ""});
        let added = json!({"close_notes": "Fixed (auto)", "fix_notes": "<p>Fixed (auto)</p>"});
        assert!(fields(data, before, added).is_empty());
    }

    #[test]
    fn an_absent_field_is_unconfirmed_and_an_unlabelled_state_is_missed() {
        let data = json!({"state": 107, "comments": "c"});
        let misses = missed(&data, &json!({}), &json!({}));
        assert!(misses.iter().all(|m| m.unconfirmed) && misses.len() == 2);
        let after = json!({
            "state": {"value": "107", "display_value": "107"},
            "comments": {"value": "", "display_value": "c"}
        });
        let misses = missed(&data, &json!({}), &after);
        assert_eq!(misses.len(), 1);
        assert!(!misses[0].unconfirmed && misses[0].why.ends_with(NO_STATE_CHOICE));
        assert_eq!(labelled(&json!({}), "state"), "(not returned)");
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
