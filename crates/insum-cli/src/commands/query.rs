//! Exact state queries over property rows and table cells.
use std::collections::HashSet;
use std::path::PathBuf;

use crate::support::{
    Revs, after_discovery_error, collect_files, error_value, read_notes, render_path,
};
use insum_core::{ColumnLookup, ErrorCode, Limits, UmError, collect_properties, tables};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, PartialEq, Eq)]
enum Predicate {
    Property(String, String),
    Table(String, String),
}

pub struct QueryOptions<'a> {
    pub predicates: &'a [String],
    pub paths: &'a [PathBuf],
    pub hidden: bool,
    pub limit: usize,
    pub max_bytes: Option<usize>,
    pub cursor: Option<&'a str>,
    pub format: &'a str,
    pub pretty: bool,
}

pub fn run(options: &QueryOptions<'_>, limits: &Limits) -> Result<Value, UmError> {
    let mut predicates = Vec::new();
    for spec in options.predicates {
        let predicate = parse(spec)?;
        if !predicates.contains(&predicate) {
            predicates.push(predicate);
        }
    }
    if predicates.is_empty() {
        return Err(UmError::usage(
            "query requires at least one --where predicate",
        ));
    }
    if options.limit == 0 {
        return Err(UmError::usage("query --limit must be greater than zero"));
    }
    let paths = if options.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        options.paths.to_vec()
    };
    let (files, walk) = collect_files(&paths, options.hidden)?;
    // A symlink and its target may each be discovered as distinct paths.
    // Deduplicate by resolved identity, while keeping the first path spelling
    // for output and cursor snapshots.
    let mut identities = HashSet::new();
    let files: Vec<_> = files
        .into_iter()
        .filter(|path| {
            identities.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        })
        .collect();
    let budget = limits.output_bytes(options.max_bytes);
    let cap = options.limit.min(limits.max_search_matches);
    if cap == 0 {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            "query has no effective match capacity because UM_MAX_SEARCH_MATCHES is zero",
        ));
    }
    let query_key = options.predicates.join("\0");
    let path_key = paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\0");
    let mut expected_snapshot = None;
    let offset = match options.cursor {
        Some(token) => {
            let raw = crate::cursor::base64url_decode(token)
                .and_then(|v| String::from_utf8(v).ok())
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .ok_or_else(|| UmError::usage("cursor token is not a valid query cursor"))?;
            if raw.get("k").and_then(Value::as_str) != Some("query")
                || raw.get("q").and_then(Value::as_str) != Some(query_key.as_str())
                || raw.get("paths").and_then(Value::as_str) != Some(path_key.as_str())
            {
                return Err(UmError::new(
                    ErrorCode::CursorStale,
                    "query cursor belongs to different predicates or paths",
                ));
            }
            expected_snapshot = Some(
                raw.get("s")
                    .and_then(Value::as_str)
                    .ok_or_else(|| UmError::usage("query cursor is missing its source snapshot"))?
                    .to_owned(),
            );
            parse_cursor_offset(&raw)?
        }
        None => 0,
    };
    let mut matches = Vec::new();
    let mut skipped: Vec<Value> = walk
        .iter()
        .map(|e| json!({"path":e.path,"error":{"code":"IO_ERROR","message":e.message}}))
        .collect();
    let mut warnings: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut stop_adding = false;
    let mut matched_index = 0usize;
    let mut snapshot = Sha256::new();
    for error in &walk {
        snapshot.update(error.path.as_bytes());
        snapshot.update(error.message.as_bytes());
    }
    for file in files {
        let source = match read_notes(&file, None, limits, Revs::Compute) {
            Ok(s) => s,
            Err(e) => {
                let e = after_discovery_error(&file, e);
                snapshot.update(render_path(&file).as_bytes());
                snapshot.update(e.code.as_str().as_bytes());
                skipped.push(json!({"path":render_path(&file),"error":error_value(&e)}));
                continue;
            }
        };
        for view in source.views {
            snapshot.update(render_path(&file).as_bytes());
            snapshot.update(view.note_id.as_deref().unwrap_or("").as_bytes());
            snapshot.update(view.note_rev.as_bytes());
            let props = collect_properties(&view.doc, limits.max_depth);
            let ts = tables::collect_tables(&view.doc, limits.max_depth);
            if props.depth_exceeded || ts.depth_exceeded {
                skipped.push(json!({"path":render_path(&file),"note_id":view.note_id,"error":{"code":"LIMIT_EXCEEDED","message":"document exceeds maximum depth"}}));
                continue;
            }
            if predicates
                .iter()
                .any(|p| matches!(p, Predicate::Property(_, _)))
            {
                for row in &props.rows {
                    for warning in &row.shape_warnings {
                        warnings.push(json!({"path":render_path(&file),"note_id":view.note_id,"code":"PROPERTY_ROW_SHAPE","pointer":row.pointer,"message":warning}));
                    }
                }
                if props.unknown_inline {
                    warnings.push(json!({"path":render_path(&file),"note_id":view.note_id,"code":"UNKNOWN_NODE_TYPE","message":"property names or values contain unknown inline nodes; some values cannot be matched"}));
                }
            }
            let mut prop_hits = Vec::new();
            let mut table_hits = Vec::new();
            let mut all = true;
            for predicate in &predicates {
                match predicate {
                    Predicate::Property(name, value) => {
                        let hits: Vec<Value> = props.rows.iter().filter(|r| r.name.as_ref().and_then(|n|n.text.as_deref())==Some(name)).flat_map(|r| r.values.iter().filter(move |v|v.text.as_deref()==Some(value.as_str())).map(move |v|json!({"name":name,"value":v.text,"pointer":v.pointer,"property_pointer":r.pointer}))).collect();
                        if hits.is_empty() {
                            all = false;
                        } else {
                            prop_hits.extend(hits);
                        }
                    }
                    Predicate::Table(_, _) => {}
                }
            }
            let table_predicates: Vec<(&str, &str)> = predicates
                .iter()
                .filter_map(|p| match p {
                    Predicate::Table(column, value) => Some((column.as_str(), value.as_str())),
                    _ => None,
                })
                .collect();
            if !table_predicates.is_empty() {
                let mut found_any = false;
                for t in &ts.entries {
                    for diagnostic in &t.diagnostics {
                        if !matches!(
                            diagnostic.code,
                            "TABLE_HEADER_DUPLICATE" | "TABLE_ROW_RAGGED"
                        ) {
                            warnings.push(json!({"path":render_path(&file),"note_id":view.note_id,"table_pointer":t.pointer,"code":diagnostic.code,"message":diagnostic.message,"details":diagnostic.details}));
                        }
                    }
                    let dup = t.duplicate_column_names();
                    if !dup.is_empty() {
                        return Err(UmError::new(ErrorCode::NoteDocInvalid, format!("table at {} has duplicate column names: {}", t.pointer, dup.join(", ")))
                            .with_details(json!({"code":"TABLE_HEADER_DUPLICATE","pointer":t.pointer,"columns":dup})));
                    }
                    for row in t.rows.iter().skip(1) {
                        if row.cells.len() != t.columns().len() {
                            return Err(UmError::new(ErrorCode::NoteDocInvalid, format!("ragged row at {} in table {}", row.pointer, t.pointer))
                                .with_details(json!({"code":"TABLE_ROW_RAGGED","table_pointer":t.pointer,"row_pointer":row.pointer,"expected_cells":t.columns().len(),"actual_cells":row.cells.len()})));
                        }
                    }
                    let indices: Option<Vec<usize>> = table_predicates
                        .iter()
                        .map(|(column, _)| match t.lookup_column(column) {
                            ColumnLookup::Found(index) => Some(index),
                            ColumnLookup::NotFound => None,
                            ColumnLookup::Ambiguous(_) => None,
                        })
                        .collect();
                    let Some(indices) = indices else { continue };
                    for row in t.rows.iter().skip(1) {
                        if indices
                            .iter()
                            .zip(&table_predicates)
                            .all(|(index, (_, value))| {
                                row.cells.get(*index).and_then(|c| c.text.as_deref())
                                    == Some(*value)
                            })
                        {
                            found_any = true;
                            table_hits.push(json!({
                                "table_pointer":t.pointer,
                                "table_id":t.id,
                                "row_pointer":row.pointer,
                                "row_id":row.id,
                                "matched": indices.iter().zip(&table_predicates).map(|(index, (column, value))| json!({"column":column,"value":value,"pointer":row.cells[*index].pointer})).collect::<Vec<_>>(),
                                "cells":row.cells.iter().map(|c|json!({"text":c.text,"pointer":c.pointer})).collect::<Vec<_>>()
                            }));
                        }
                    }
                }
                if !found_any {
                    all = false;
                }
            }
            if all {
                let current = matched_index;
                matched_index += 1;
                if current < offset {
                    continue;
                }
                if stop_adding || matches.len() >= cap {
                    truncated = true;
                    stop_adding = true;
                    continue;
                }
                let item = json!({"path":render_path(&file),"note_id":view.note_id,"title":view.note_title,"note_rev":view.note_rev,"properties":prop_hits,"tables":table_hits});
                matches.push(item);
            }
        }
    }
    let snapshot = format!("{:x}", snapshot.finalize());
    if expected_snapshot
        .as_deref()
        .is_some_and(|expected| expected != snapshot)
    {
        return Err(UmError::new(
            ErrorCode::CursorStale,
            "query sources changed since the cursor was issued",
        ));
    }
    if options.cursor.is_some() {
        validate_cursor_offset(offset, matched_index)?;
    }
    let cursor_at = |position: usize| {
        let payload = json!({"k":"query","q":query_key,"paths":path_key,"o":position,"s":snapshot});
        crate::cursor::base64url_encode(payload.to_string().as_bytes())
    };
    let mut response = json!({"api_version":1,"matches":matches,"truncated":truncated,"complete":!truncated&&skipped.is_empty()&&warnings.is_empty(),"skipped":skipped,"warnings":warnings,"next_cursor":if truncated { Value::String(cursor_at(offset + matches.len())) } else { Value::Null }});
    let mut skipped_omitted = 0usize;
    let mut warnings_omitted = 0usize;
    loop {
        if skipped_omitted > 0 {
            response["skipped_omitted"] = json!(skipped_omitted);
        }
        if warnings_omitted > 0 {
            response["warnings_omitted"] = json!(warnings_omitted);
        }
        let output_size = if options.format == "text" {
            render_text(&response).len()
        } else if options.pretty {
            serde_json::to_string_pretty(&response).map_or(usize::MAX, |text| text.len() + 1)
        } else {
            serde_json::to_vec(&response).map_or(usize::MAX, |bytes| bytes.len() + 1)
        };
        if output_size <= budget {
            return Ok(response);
        }
        if response["skipped"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            response["skipped"]
                .as_array_mut()
                .expect("checked array")
                .pop();
            skipped_omitted += 1;
            response["complete"] = Value::Bool(false);
            continue;
        }
        if response["warnings"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            response["warnings"]
                .as_array_mut()
                .expect("checked array")
                .pop();
            warnings_omitted += 1;
            response["complete"] = Value::Bool(false);
            continue;
        }
        if response["matches"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            response["matches"]
                .as_array_mut()
                .expect("checked array")
                .pop();
            response["truncated"] = Value::Bool(true);
            response["complete"] = Value::Bool(false);
            if response["matches"].as_array().is_some_and(Vec::is_empty) {
                return Err(UmError::new(ErrorCode::LimitExceeded, format!("a matching result does not fit the output budget ({budget} bytes)"))
                    .with_hint("Increase --max-bytes; the query cannot make pagination progress with this budget."));
            }
            response["next_cursor"] = Value::String(cursor_at(
                offset + response["matches"].as_array().unwrap().len(),
            ));
            continue;
        }
        return Err(UmError::new(ErrorCode::LimitExceeded, format!("query response envelope exceeds output budget ({budget} bytes)"))
            .with_hint("Increase --max-bytes; no results were returned because even the response envelope and cursor do not fit."));
    }
}

fn parse_cursor_offset(raw: &Value) -> Result<usize, UmError> {
    let offset = raw.get("o").and_then(Value::as_u64).ok_or_else(|| {
        UmError::usage("query cursor is missing a valid integer offset field `o`")
    })?;
    if offset == 0 {
        return Err(UmError::usage(
            "query cursor offset `o` must be greater than zero",
        ));
    }
    usize::try_from(offset)
        .map_err(|_| UmError::usage("query cursor offset exceeds this platform's range"))
}

fn validate_cursor_offset(offset: usize, match_count: usize) -> Result<(), UmError> {
    if offset >= match_count {
        Err(UmError::new(
            ErrorCode::CursorStale,
            "query cursor points past the end of the current match set",
        ))
    } else {
        Ok(())
    }
}

fn parse(s: &str) -> Result<Predicate, UmError> {
    let (prefix, body) = s.split_once(':').ok_or_else(|| {
        UmError::usage(format!(
            "invalid --where {s:?}; expected property:NAME=VALUE or table:COLUMN=VALUE"
        ))
    })?;
    let (name, value) = body
        .split_once('=')
        .ok_or_else(|| UmError::usage(format!("invalid --where {s:?}; expected NAME=VALUE")))?;
    if name.is_empty() {
        return Err(UmError::usage("--where name must not be empty"));
    }
    match prefix {
        "property" => Ok(Predicate::Property(name.into(), value.into())),
        "table" => Ok(Predicate::Table(name.into(), value.into())),
        _ => Err(UmError::usage(format!(
            "unknown --where prefix {prefix:?}; expected property or table"
        ))),
    }
}

/// Render query results for terminal use while keeping the same page,
/// matched-value, revision and completeness information as JSON.
pub fn render_text(value: &Value) -> String {
    let mut out = String::new();
    if let Some(matches) = value.get("matches").and_then(Value::as_array) {
        for item in matches {
            let path = item.get("path").and_then(Value::as_str).unwrap_or("?");
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("(untitled)");
            let id = item
                .get("note_id")
                .and_then(Value::as_str)
                .unwrap_or(".note");
            let rev = item.get("note_rev").and_then(Value::as_str).unwrap_or("?");
            out.push_str(&format!(
                "{} — {} [{}]\n  note_rev: {}\n",
                escape_text(path),
                escape_text(title),
                escape_text(id),
                escape_text(rev)
            ));
            for hit in item
                .get("properties")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                out.push_str(&format!(
                    "  property {} = {} ({})\n",
                    escape_text(hit["name"].as_str().unwrap_or("?")),
                    escape_text(hit["value"].as_str().unwrap_or("")),
                    escape_text(hit["pointer"].as_str().unwrap_or("?"))
                ));
            }
            for hit in item
                .get("tables")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let matched = hit
                    .get("matched")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|m| {
                        format!(
                            "{} = {}",
                            escape_text(m["column"].as_str().unwrap_or("?")),
                            escape_text(m["value"].as_str().unwrap_or(""))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let row_values = hit
                    .get("cells")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|cell| escape_text(cell.get("text").and_then(Value::as_str).unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join(" | ");
                out.push_str(&format!(
                    "  table row {} ({matched}): {row_values}\n",
                    escape_text(hit["row_pointer"].as_str().unwrap_or("?"))
                ));
            }
        }
    }
    if let Some(skipped) = value.get("skipped").and_then(Value::as_array) {
        for item in skipped {
            out.push_str(&format!(
                "skipped {}: {}\n",
                escape_text(item["path"].as_str().unwrap_or("?")),
                escape_text(item["error"]["message"].as_str().unwrap_or("read error"))
            ));
        }
    }
    if let Some(warnings) = value.get("warnings").and_then(Value::as_array) {
        for warning in warnings {
            out.push_str(&format!(
                "warning {}: {}\n",
                escape_text(warning["code"].as_str().unwrap_or("UNKNOWN")),
                escape_text(
                    warning["message"]
                        .as_str()
                        .unwrap_or("projection incomplete")
                )
            ));
        }
    }
    if let Some(count) = value.get("skipped_omitted").and_then(Value::as_u64) {
        out.push_str(&format!("skipped entries omitted: {count}\n"));
    }
    if let Some(count) = value.get("warnings_omitted").and_then(Value::as_u64) {
        out.push_str(&format!("warning entries omitted: {count}\n"));
    }
    if value["truncated"] == true {
        out.push_str("truncated: true\n");
        if let Some(cursor) = value["next_cursor"].as_str() {
            out.push_str(&format!("next_cursor: {cursor}\n"));
        }
    } else {
        out.push_str("truncated: false\n");
    }
    out.push_str(&format!(
        "complete: {}\n",
        value["complete"].as_bool().unwrap_or(false)
    ));
    out
}

/// Keep terminal output on its intended lines and prevent control-sequence
/// injection from document content or filesystem names.
fn escape_text(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_control() || ch == '\\' || matches!(ch, '\u{2028}' | '\u{2029}') {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_property_and_table_predicates() {
        assert!(
            matches!(parse("property:Status=In Progress").unwrap(), Predicate::Property(n,v) if n == "Status" && v == "In Progress")
        );
        assert!(
            matches!(parse("table:Issue=MR=42").unwrap(), Predicate::Table(n,v) if n == "Issue" && v == "MR=42")
        );
        assert!(
            matches!(parse("property:Empty=").unwrap(), Predicate::Property(n,v) if n == "Empty" && v.is_empty())
        );
    }

    #[test]
    fn rejects_unknown_prefix_and_empty_name() {
        assert!(parse("props:Status=open").is_err());
        assert!(parse("table:=open").is_err());
    }

    #[test]
    fn cursor_requires_integer_offset_and_cannot_point_past_matches() {
        assert!(parse_cursor_offset(&json!({"k":"query","s":"snapshot"})).is_err());
        assert!(parse_cursor_offset(&json!({"o":"2"})).is_err());
        assert!(parse_cursor_offset(&json!({"o":-1})).is_err());
        assert!(parse_cursor_offset(&json!({"o":0})).is_err());
        let offset = parse_cursor_offset(&json!({"o":2})).unwrap();
        assert!(validate_cursor_offset(offset, 2).is_err());
        assert!(validate_cursor_offset(offset, 3).is_ok());
    }

    #[test]
    fn skipped_disappeared_file_keeps_torn_hint_and_cause() {
        let err = after_discovery_error(
            std::path::Path::new("gone.um"),
            UmError::new(ErrorCode::FileNotFound, "file not found"),
        );
        let rendered = error_value(&err);
        assert_eq!(rendered["code"], "READ_TORN");
        assert!(rendered["hint"].is_string());
        assert_eq!(rendered["details"]["cause"], "absent");
    }

    #[test]
    fn text_output_escapes_control_characters_in_all_data_fields() {
        let value = json!({
            "matches": [{
                "path": "dir/evil\n\u{1b}[31m.um",
                "title": "Задача\rforged",
                "note_id": "id\tforged",
                "note_rev": "rev\u{7f}",
                "properties": [{"name":"name\nforged","value":"value\u{1b}x","pointer":"/a\rb"}],
                "tables": [{"row_pointer":"/rows\n1", "matched":[{"column":"col\tumn","value":"val\nue"}], "cells":[{"text":"cell\u{1b}[2J"}]}]
            }],
            "skipped": [{"path":"bad\npath", "error":{"message":"oops\u{1b}c"}}],
            "warnings": [{"code":"WARN\nforged", "message":"bad\rnews"}],
            "truncated": false,
            "complete": true
        });
        let rendered = render_text(&value);
        assert!(!rendered.chars().any(|ch| ch.is_control() && ch != '\n'));
        assert!(rendered.contains(r"dir/evil\n\u{1b}[31m.um"));
        assert!(rendered.contains(r"value\u{1b}x"));
        assert!(rendered.contains(r"bad\rnews"));
        assert!(rendered.contains("Задача"));
        // Only the renderer's own record separators remain actual newlines.
        assert_eq!(rendered.lines().count(), 8);
    }
}
