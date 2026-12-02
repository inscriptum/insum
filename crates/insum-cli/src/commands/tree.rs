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
    let mut pos = start_note;
    let mut best_page: Option<Value> = None;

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
        notes_out.push(full_json);
        let candidate = if pos + 1 < reader.len() {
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
            let mut page_notes = notes_out.clone();
            page_notes.last_mut().expect("note just appended")["next_cursor"] =
                Value::String(token);
            response(&rendered, page_notes, vec![skipped_note(target)])
        } else {
            response(&rendered, notes_out.clone(), Vec::new())
        };
        if response_size(&candidate, pretty) <= budget {
            if pos + 1 == reader.len() {
                return Ok(candidate);
            }
            best_page = Some(candidate);
            pos += 1;
            continue;
        }

        if let Some(page) = best_page {
            return Ok(page);
        }
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!("the first complete tree note and response envelope exceed the output budget ({budget} bytes)"),
        ).with_hint("Increase --max-bytes; tree cannot paginate without returning a complete note."));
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
