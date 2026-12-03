//! `insum tree` — compact block structure with JSON Pointers.

use std::path::Path;

use serde_json::{Map, Value, json};

use insum_core::model::BlockEntry;
use insum_core::{ErrorCode, Limits, UmError};

use crate::cursor::Cursor;
use crate::support::{NoteView, Revs, SourceReader, render_path};

/// Serialized `attrs` are capped: a hostile document can carry megabytes in
/// attributes, and the response budget must not be broken by one entry
///.
const ATTRS_CAP: usize = 2048;

#[allow(clippy::too_many_arguments)]
pub fn run(
    path: &Path,
    note: &[String],
    depth: Option<usize>,
    text_limit: usize,
    max_bytes: Option<usize>,
    pretty: bool,
    cursor_token: Option<&str>,
    limits: &Limits,
) -> Result<Value, UmError> {
    let rendered = render_path(path);
    let cursor = match cursor_token {
        Some(token) => Some(Cursor::decode(token)?),
        None => None,
    };
    validate_tree_cursor_kind(cursor.as_ref())?;

    // The exposed sequence is NOT narrowed by the cursor — pagination
    // must reach every note. The reader parses payloads lazily, so the
    // lazy-read win (a page only pays for the notes it emits) is preserved.
    let filters = if note.is_empty() { None } else { Some(note) };
    let mut reader = SourceReader::open(path, filters, limits, Revs::Compute)?;

    let start_note = cursor.as_ref().map_or(0, |c| c.note_index);
    let budget = limits.output_bytes(max_bytes);

    if cursor.is_some() && start_note >= reader.len() {
        return Err(stale_cursor(
            "cursor points past the last note of this response",
        ));
    }

    if cursor.as_ref().is_some_and(|c| c.block_index != 0) {
        return Err(stale_cursor(
            "tree cursors can resume only at note boundaries",
        ));
    }

    let mut notes_out = Vec::new();
    let mut compact_notes_size = 0usize;
    let mut pretty_notes_size = 0usize;
    let mut pos = start_note;
    let mut best_cursor: Option<String> = None;
    let mut best_skipped: Option<Value> = None;

    while pos < reader.len() {
        let view = reader.read_at(pos)?;
        if pos == start_note
            && let Some(cursor) = &cursor
        {
            cursor.validate(
                "tree",
                &rendered,
                view.note_id.as_deref(),
                view.note_rev.as_str(),
                depth,
                text_limit,
            )?;
        }
        let full_json = note_full(view, depth, text_limit, limits)?;
        let (note_compact_size, note_pretty_size) = note_serialized_sizes(&full_json);
        if pos + 1 < reader.len() {
            let target = reader.read_at(pos + 1)?;
            let token = Cursor::tree(
                rendered.clone(),
                target.note_id.clone(),
                target.note_rev.clone(),
                pos + 1,
                0,
                depth,
                text_limit,
                None,
            )
            .encode();
            let skipped = skipped_note(target);
            let candidate_size = response_size_with_notes(
                &rendered,
                compact_notes_size + note_compact_size + json_string_size(&token) - 4,
                pretty_notes_size + note_pretty_size + json_string_size(&token) - 4,
                notes_out.len() + 1,
                vec![skipped.clone()],
                true,
                false,
                Some(&token),
                pretty,
            );
            if candidate_size <= budget {
                compact_notes_size += note_compact_size;
                pretty_notes_size += note_pretty_size;
                notes_out.push(full_json);
                best_cursor = Some(token);
                best_skipped = Some(skipped);
                pos += 1;
                continue;
            }
            if let Some(token) = best_cursor {
                let mut notes = notes_out;
                notes.last_mut().expect("accepted page has a note")["next_cursor"] =
                    Value::String(token);
                return Ok(response(
                    &rendered,
                    notes,
                    vec![best_skipped.expect("cursor carries a skipped note")],
                ));
            }
            // Cursor and skipped-note metadata can cost more than the tail
            // itself. If the first paginated shape misses the budget, try the
            // complete final response shape before reporting that one note
            // cannot fit. Retain values only while their serialized response
            // remains within the output budget.
            let mut final_notes = vec![full_json];
            let mut final_compact_size = note_compact_size;
            let mut final_pretty_size = note_pretty_size;
            let mut final_complete = final_notes[0]["complete"] == true;
            let mut final_fits = response_size_with_notes(
                &rendered,
                final_compact_size,
                final_pretty_size,
                1,
                Vec::new(),
                false,
                final_complete,
                None,
                pretty,
            ) <= budget;
            let mut tail = pos + 1;
            while final_fits && tail < reader.len() {
                let tail_view = reader.read_at(tail)?;
                let tail_json = note_full(tail_view, depth, text_limit, limits)?;
                let (compact_size, pretty_size) = note_serialized_sizes(&tail_json);
                let count = final_notes.len() + 1;
                let candidate_complete = final_complete && tail_json["complete"] == true;
                let fits = response_size_with_notes(
                    &rendered,
                    final_compact_size + compact_size,
                    final_pretty_size + pretty_size,
                    count,
                    Vec::new(),
                    false,
                    candidate_complete,
                    None,
                    pretty,
                ) <= budget;
                if !fits {
                    final_fits = false;
                    break;
                }
                final_compact_size += compact_size;
                final_pretty_size += pretty_size;
                final_complete = candidate_complete;
                final_notes.push(tail_json);
                tail += 1;
            }
            if final_fits && tail == reader.len() {
                return Ok(response(&rendered, final_notes, Vec::new()));
            }
            return Err(UmError::new(
                ErrorCode::LimitExceeded,
                format!("the first complete tree note and response envelope exceed the output budget ({budget} bytes)"),
            ).with_hint("Increase --max-bytes; tree cannot paginate without returning a complete note."));
        } else {
            let candidate_size = response_size_with_notes(
                &rendered,
                compact_notes_size + note_compact_size,
                pretty_notes_size + note_pretty_size,
                notes_out.len() + 1,
                Vec::new(),
                false,
                notes_out.iter().all(|n| n["complete"] == true) && full_json["complete"] == true,
                None,
                pretty,
            );
            if candidate_size > budget {
                if let Some(token) = best_cursor {
                    let mut notes = notes_out;
                    notes.last_mut().expect("accepted page has a note")["next_cursor"] =
                        Value::String(token);
                    return Ok(response(
                        &rendered,
                        notes,
                        vec![best_skipped.expect("cursor carries a skipped note")],
                    ));
                }
                return Err(UmError::new(
                    ErrorCode::LimitExceeded,
                    format!("the first complete tree note and response envelope exceed the output budget ({budget} bytes)"),
                ).with_hint("Increase --max-bytes; tree cannot paginate without returning a complete note."));
            }
            notes_out.push(full_json);
            return Ok(response(&rendered, notes_out, Vec::new()));
        }
    }
    let page = response(&rendered, notes_out, Vec::new());
    if response_size(&page, pretty) > budget {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!("tree response envelope exceeds the output budget ({budget} bytes)"),
        )
        .with_hint("Increase --max-bytes; even the empty response envelope does not fit."));
    }
    Ok(page)
}

fn skipped_note(view: &NoteView) -> Value {
    json!({
        "note_id": view.note_id,
        "note_title": view.note_title,
        "note_rev": view.note_rev,
        "reason": "output budget",
    })
}

fn response_size(value: &Value, pretty: bool) -> usize {
    let bytes = if pretty {
        serde_json::to_vec_pretty(value)
    } else {
        serde_json::to_vec(value)
    };
    bytes.map_or(usize::MAX, |bytes| bytes.len() + 1)
}

/// Return each note's compact size and its pretty-printed size inside the
/// response's `notes` array.
fn note_serialized_sizes(note: &Value) -> (usize, usize) {
    let compact = serde_json::to_vec(note).map_or(usize::MAX, |bytes| bytes.len());
    // Measure the note in its exact nesting context. The wrapper's only
    // difference from its empty form is the note plus the array's 8 bytes of
    // pretty indentation/newlines.
    let full =
        serde_json::to_vec_pretty(&json!({"notes":[note]})).map_or(usize::MAX, |bytes| bytes.len());
    let empty =
        serde_json::to_vec_pretty(&json!({"notes":[]})).map_or(usize::MAX, |bytes| bytes.len());
    let embedded_pretty = full.saturating_sub(empty).saturating_sub(8);
    (compact, embedded_pretty)
}

fn json_string_size(value: &str) -> usize {
    // Cursor strings use the base64url alphabet, so JSON escaping adds no
    // bytes beyond the two quotes.
    value.len() + 2
}

/// Exact size of the response after inserting `note_count` note values into
/// an otherwise identical empty response shell. `notes_*_size` sums each
/// note's serialized size; for a non-final page the last note's null cursor
/// has already been replaced by the cursor string.
#[allow(clippy::too_many_arguments)]
fn response_size_with_notes(
    path: &str,
    compact_notes_size: usize,
    pretty_notes_size: usize,
    note_count: usize,
    skipped: Vec<Value>,
    truncated: bool,
    complete: bool,
    next_cursor: Option<&str>,
    pretty: bool,
) -> usize {
    let mut shell = response(path, Vec::new(), skipped);
    shell["truncated"] = Value::Bool(truncated);
    shell["complete"] = Value::Bool(complete);
    if let Some(token) = next_cursor {
        shell["next_cursor"] = Value::String(token.to_owned());
    }
    let base_size = response_size(&shell, pretty);
    let notes_size = if pretty {
        if note_count == 0 {
            0
        } else {
            pretty_notes_size + 8 + 6 * (note_count - 1)
        }
    } else if note_count == 0 {
        0
    } else {
        compact_notes_size + note_count - 1
    };
    base_size.saturating_add(notes_size)
}

fn response(path: &str, notes: Vec<Value>, skipped: Vec<Value>) -> Value {
    let next_cursor = notes
        .iter()
        .rev()
        .find_map(|note| note.get("next_cursor").and_then(Value::as_str));
    let truncated = next_cursor.is_some();
    let notes_complete = notes
        .iter()
        .all(|note| note.get("complete") == Some(&Value::Bool(true)));
    json!({
        "api_version": 1,
        "path": path,
        "notes": notes,
        "truncated": truncated,
        "complete": !truncated && skipped.is_empty() && notes_complete,
        "skipped": skipped,
        "next_cursor": next_cursor,
    })
}

fn stale_cursor(message: &str) -> UmError {
    UmError::new(ErrorCode::CursorStale, message.to_owned())
        .with_hint("Re-run the command without --cursor and paginate from the start.")
}

fn validate_tree_cursor_kind(cursor: Option<&Cursor>) -> Result<(), UmError> {
    if cursor.is_some_and(|c| c.kind != "tree") {
        Err(UmError::usage("cursor belongs to another command"))
    } else {
        Ok(())
    }
}

/// The complete JSON of one note with all blocks (no budget cut).
fn note_full(
    view: &NoteView,
    depth: Option<usize>,
    text_limit: usize,
    limits: &Limits,
) -> Result<Value, UmError> {
    let traversal = insum_core::traverse(&view.doc, depth, limits.max_depth);
    if traversal.depth_exceeded {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!("document deeper than UM_MAX_DEPTH ({})", limits.max_depth),
        ));
    }
    let blocks_out: Vec<Value> = traversal
        .blocks
        .iter()
        .map(|block| block_json(block, text_limit))
        .collect();
    let complete = !traversal.blocks.iter().any(|b| b.children_truncated);
    let mut note_json = json!({
        "note_id": view.note_id,
        "note_title": view.note_title,
        "note_rev": view.note_rev,
        "blocks": blocks_out,
        "complete": complete,
        "next_cursor": Value::Null,
    });
    if traversal.unknown_inline {
        note_json["warnings"] = json!([{
            "code": "UNKNOWN_NODE_TYPE",
            "message": "some blocks contain unknown inline node types; their text is not extracted",
        }]);
    }
    Ok(note_json)
}

fn block_json(block: &BlockEntry, text_limit: usize) -> Value {
    let (attrs, attrs_truncated) = capped_attrs(block);
    let mut entry = json!({
        "pointer": block.pointer,
        "id": block.id,
        "type": block.node_type,
        "parent_pointer": block.parent_pointer,
        "depth": block.depth,
        "index": block.index,
        "attrs": attrs,
    });
    if attrs_truncated {
        entry["attrs_truncated"] = json!(true);
    }
    if let Some(text) = &block.text {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() > text_limit {
            let truncated: String = chars[..text_limit].iter().collect();
            entry["text"] = json!(truncated);
            entry["text_truncated"] = json!(true);
        } else {
            entry["text"] = json!(text);
        }
    }
    if block.text_incomplete {
        entry["text_incomplete"] = json!(true);
    }
    if block.children_truncated {
        entry["children_truncated"] = json!(true);
    }
    entry
}

/// Copy attrs key by key until the serialized size hits the cap; the marker
/// `attrs_truncated` rides on the block entry.
fn capped_attrs(block: &BlockEntry) -> (Value, bool) {
    let Value::Object(attrs) = &block.attrs else {
        return (block.attrs.clone(), false);
    };
    let mut out = Map::new();
    let mut size = 2usize; // "{}"
    for (key, value) in attrs {
        let chunk = serde_json::to_string(&(key, value)).map_or(key.len() + 8, |s| s.len() + 1);
        if size + chunk > ATTRS_CAP {
            return (Value::Object(out), true);
        }
        size += chunk;
        out.insert(key.clone(), value.clone());
    }
    (Value::Object(out), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_cursor_kind_is_usage_error_before_position_checks() {
        let cursor = Cursor::read("path".into(), None, String::new(), 0, 1, None, 0, None);
        let err = validate_tree_cursor_kind(Some(&cursor)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Usage);
    }

    #[test]
    fn incremental_page_size_matches_serde_for_compact_and_pretty() {
        let mut first = json!({
            "note_id": "note-1",
            "note_title": "A title",
            "note_rev": "sha256:abc",
            "blocks": [{"text": "line one\nline two", "complete": true}],
            "complete": true,
            "next_cursor": null,
        });
        let second = json!({
            "note_id": "note-2",
            "note_title": "Another title",
            "note_rev": "sha256:def",
            "blocks": [{"text": "plain", "complete": true}],
            "complete": true,
            "next_cursor": null,
        });
        let skipped = json!({"note_id":"note-3", "reason":"output budget"});
        let token = "eyJrIjoidHJlZSJ9";
        first["next_cursor"] = Value::String(token.to_owned());
        for pretty in [false, true] {
            let (mut compact_size, mut pretty_size) = note_serialized_sizes(&first);
            let (second_compact, second_pretty) = note_serialized_sizes(&second);
            compact_size += second_compact;
            pretty_size += second_pretty;
            let expected = response(
                "some/path",
                vec![first.clone(), second.clone()],
                vec![skipped.clone()],
            );
            assert_eq!(
                response_size_with_notes(
                    "some/path",
                    compact_size,
                    pretty_size,
                    2,
                    vec![skipped.clone()],
                    true,
                    false,
                    Some(token),
                    pretty,
                ),
                response_size(&expected, pretty),
                "pretty={pretty}"
            );
        }
    }
}
