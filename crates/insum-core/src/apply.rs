//! `apply` engine (§8, stage D): addressed block writes by ID with a
//! revision CAS. One package mutates one note; the commit inherits the
//! transactional pipeline (`commit.rs`, `lock.rs`): lock → revision recheck
//! with bounded re-apply → raw-copy container rebuild → staged validation →
//! atomic replace. Dry-run shares the plan phase and never touches the
//! file (plan == commit).
//!
//! Wire format (§8.2): the CLI owns IDs. Input nodes must not carry
//! `attrs.<id_key>`; an ID that belongs to another block is `ID_CONFLICT`,
//! any other input ID is `BLOCK_ID_IMMUTABLE`. `replace` keeps the
//! target's ID; descendants of `replace`/`replace_content` may preserve
//! their IDs only when they belonged to the replaced subtree. New
//! addressable blocks receive generator IDs after the whole package has
//! been applied (document order).

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::commit::{
    StagedFile, after_source_check, ensure_writable_source, payload_bytes,
    pre_replace_verification, revision_mismatch, rewrite_um_entries,
};
use crate::container::{NoteFile, UmContainer, note_rev_for_file_bytes};
use crate::error::{ErrorCode, UmError};
use crate::limits::Limits;
use crate::lock::{LockConfig, acquire_write_lock, check_sidecar_name_fits};
use crate::migrate::{IdGenerator, IdRules};
use crate::pmschema::PmSchema;
use crate::schema::{SchemaSource, addressable_types, resolve};
use crate::validate::{Diag, validate_note_doc_with_schema};

// ---------------------------------------------------------------------------
// Package model (§8.1)
// ---------------------------------------------------------------------------

/// One operation of the package. Shapes are validated at parse time; ID
/// rules are checked against the document state during application (§8.3).
#[derive(Debug)]
enum Operation {
    Replace {
        id: String,
        node: Value,
    },
    Delete {
        id: String,
    },
    InsertBefore {
        id: String,
        nodes: Vec<Value>,
    },
    InsertAfter {
        id: String,
        nodes: Vec<Value>,
    },
    AppendChild {
        parent_id: Option<String>,
        nodes: Vec<Value>,
    },
    SetAttrs {
        id: String,
        set: Map<String, Value>,
        unset: Vec<String>,
    },
    ReplaceContent {
        id: String,
        content: Vec<Value>,
    },
    /// Upsert a `noteProperty` row of the TITLE page by name: replace the
    /// value when a row with this name exists (duplicates refuse), create
    /// the row next to the other property rows otherwise. `value` is
    /// text-only in v1.
    SetProperty {
        name: String,
        value: String,
    },
    /// Write the text of one table cell (text-only v1): the table by block
    /// ID, the row by ID or key columns, the column by header cell ID or
    /// name. A missing cell (ragged row) refuses — cell creation belongs to
    /// `upsert_table_row`.
    SetTableCell {
        table: String,
        row: RowSelector,
        column: ColumnSelector,
        value: String,
    },
    /// Insert or update a table row addressed by key columns: a matching
    /// row gets its mentioned cells rewritten (missing cells are created),
    /// a miss inserts a fresh row (`position`: top = right after the header
    /// row, bottom = after the last row, default bottom).
    UpsertTableRow {
        table: String,
        match_keys: Vec<(String, String)>,
        row: Vec<(String, String)>,
        position: RowPosition,
    },
}

/// How `set_table_cell` addresses one row of the table.
#[derive(Debug)]
enum RowSelector {
    /// A `tableRow` child of the table carrying this block ID.
    Id(String),
    /// Key columns over the DATA rows (the header row is never matched):
    /// every key must match the cell text exactly; the match must be
    /// unique.
    Keys(Vec<(String, String)>),
}

/// How `set_table_cell` addresses one column of the table.
#[derive(Debug)]
enum ColumnSelector {
    /// A header-row cell carrying this block ID.
    Id(String),
    /// Exact text of the header cell.
    Name(String),
}

/// Where `upsert_table_row` inserts a row when no key matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowPosition {
    Top,
    Bottom,
}

/// The parsed operations package: one note, one base revision, N operations.
#[derive(Debug)]
struct Package {
    note_id: Option<String>,
    base_note_rev: String,
    if_match: Option<String>,
    operations: Vec<Operation>,
}

/// The canonical UM_MAX_OPS_BYTES verdict for a freshly read package (§5.5).
/// The CLI reader and the engine re-check share this one construction so the
/// limit cannot be reported with two different texts or codes.
pub fn check_ops_package_size(bytes: &[u8], limits: &Limits) -> Result<(), UmError> {
    if bytes.len() > limits.max_ops_bytes {
        return Err(limit_exceeded(format!(
            "operations package exceeds UM_MAX_OPS_BYTES ({} bytes)",
            limits.max_ops_bytes
        )));
    }
    Ok(())
}

/// Parse and shape-check the package (§8.1). Package-envelope violations
/// (non-UTF-8 bytes, api_version, base_note_rev, note_id presence) are
/// `USAGE`; malformed operation entries are `INVALID_OPERATION`; malformed
/// node JSON inside an operation is `INVALID_NODE`. Limits bound the package
/// size and the operation count (§5.5).
fn parse_package(
    bytes: &[u8],
    limits: &Limits,
    require_note_id: bool,
    if_match: Option<&str>,
) -> Result<Package, UmError> {
    check_ops_package_size(bytes, limits)?;
    let text =
        std::str::from_utf8(bytes).map_err(|_| usage("the operations package is not UTF-8"))?;
    let value =
        crate::container::parse_json_limited(text, limits.max_depth, ErrorCode::InvalidOperation)
            .map_err(|err| {
            // WHY: parse_json_limited owns the depth verdict — a depth over
            // UM_MAX_DEPTH must stay LIMIT_EXCEEDED (exit 5), only a genuine
            // parse failure is package-envelope USAGE
            if err.code == ErrorCode::LimitExceeded {
                err
            } else {
                usage(format!(
                    "the operations package does not parse: {}",
                    err.message
                ))
            }
        })?;
    let object = value
        .as_object()
        .ok_or_else(|| usage("the operations package is not a JSON object"))?;
    let api_version = object
        .get("api_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| usage("package is missing integer `api_version`"))?;
    if api_version != 1 {
        return Err(usage(format!(
            "unsupported package api_version {api_version} (this CLI speaks 1)"
        )));
    }
    let note_id = match object.get("note_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => {
            return Err(usage(
                "package `note_id` must be a non-empty string or null",
            ));
        }
    };
    if require_note_id && note_id.is_none() {
        return Err(usage(
            "package is missing `note_id` (required for a .um container)",
        ));
    }
    if !require_note_id && note_id.is_some() {
        return Err(usage(
            "package `note_id` must be absent or null for a .note file (it holds a single document)",
        ));
    }
    let base_note_rev = object
        .get("base_note_rev")
        .and_then(Value::as_str)
        .ok_or_else(|| usage("package is missing string `base_note_rev`"))?;
    if !is_full_rev(base_note_rev) {
        return Err(usage(
            "package `base_note_rev` must be a full revision (\"sha256:\" + 64 hex characters) — take it from `insum tree`, `insum read`, `insum block get` or `insum search`",
        ));
    }
    let if_match = match if_match {
        None => None,
        Some(prefix) => {
            let prefix = normalized_prefix(prefix)?;
            if !base_note_rev.to_ascii_lowercase().starts_with(&prefix) {
                return Err(usage(format!(
                    "--if-match {prefix:?} is not a prefix of the package `base_note_rev`; the two must agree"
                )));
            }
            Some(prefix)
        }
    };
    let ops_value = object
        .get("operations")
        .and_then(Value::as_array)
        .ok_or_else(|| usage("package is missing array `operations`"))?;
    if ops_value.len() > limits.max_apply_ops {
        return Err(limit_exceeded(format!(
            "package holds {} operations, UM_MAX_APPLY_OPS is {}",
            ops_value.len(),
            limits.max_apply_ops
        )));
    }
    let mut operations = Vec::with_capacity(ops_value.len());
    for (index, op_value) in ops_value.iter().enumerate() {
        operations
            .push(parse_operation(op_value).map_err(|err| annotate_failed_operation(err, index))?);
    }
    Ok(Package {
        note_id,
        base_note_rev: base_note_rev.to_owned(),
        if_match,
        operations,
    })
}

fn parse_operation(value: &Value) -> Result<Operation, UmError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid_operation("an operation entry is not a JSON object"))?;
    let op = object
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_operation("an operation entry is missing string `op`"))?;
    let id = |field: &str| -> Result<String, UmError> {
        match object.get(field) {
            Some(Value::String(id)) if !id.is_empty() => Ok(id.clone()),
            Some(_) => Err(invalid_operation(format!(
                "operation {op:?} needs a non-empty string `{field}`"
            ))),
            None => Err(invalid_operation(format!(
                "operation {op:?} is missing `{field}`"
            ))),
        }
    };
    let nodes = |field: &str| -> Result<Vec<Value>, UmError> {
        let array = object
            .get(field)
            .and_then(Value::as_array)
            .filter(|array| !array.is_empty())
            .ok_or_else(|| {
                invalid_operation(format!(
                    "operation {op:?} needs a non-empty array `{field}`"
                ))
            })?;
        for (index, node) in array.iter().enumerate() {
            if !node.is_object() {
                return Err(invalid_node(format!(
                    "operation {op:?} carries a node that is not a JSON object"
                )));
            }
            reject_bare_text(node, &format!("/{field}/{index}"), value)?;
        }
        Ok(array.clone())
    };
    match op {
        "replace" => {
            let node = object
                .get("node")
                .ok_or_else(|| invalid_operation("operation \"replace\" is missing `node`"))?;
            if !node.is_object() {
                return Err(invalid_node(
                    "operation \"replace\" carries a node that is not a JSON object",
                ));
            }
            reject_bare_text(node, "/node", value)?;
            Ok(Operation::Replace {
                id: id("id")?,
                node: node.clone(),
            })
        }
        "delete" => Ok(Operation::Delete { id: id("id")? }),
        "insert_before" => Ok(Operation::InsertBefore {
            id: id("id")?,
            nodes: nodes("nodes")?,
        }),
        "insert_after" => Ok(Operation::InsertAfter {
            id: id("id")?,
            nodes: nodes("nodes")?,
        }),
        "append_child" => {
            if object.contains_key("id") {
                return Err(invalid_operation("`append_child` takes the `parent_id` selector")
                    .with_hint("Use `parent_id` for the target container, or `parent_id: null` for the document root.")
                    .with_details(json!({ "target_container": input_target(value) })));
            }
            let parent_id = match object.get("parent_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"append_child\" needs string `parent_id` or null (the document root)",
                    ));
                }
            };
            Ok(Operation::AppendChild {
                parent_id,
                nodes: nodes("nodes")?,
            })
        }
        "set_attrs" => {
            let set = match object.get("set") {
                None => Map::new(),
                Some(Value::Object(map)) => map.clone(),
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"set_attrs\" needs object `set`",
                    ));
                }
            };
            let unset = match object.get("unset") {
                None => Vec::new(),
                Some(Value::Array(names)) => {
                    let mut out = Vec::with_capacity(names.len());
                    for name in names {
                        match name.as_str() {
                            Some(name) if !name.is_empty() => out.push(name.to_owned()),
                            _ => {
                                return Err(invalid_operation(
                                    "operation \"set_attrs\" carries a non-string entry in `unset`",
                                ));
                            }
                        }
                    }
                    out
                }
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"set_attrs\" needs array `unset`",
                    ));
                }
            };
            if set.is_empty() && unset.is_empty() {
                return Err(invalid_operation(
                    "operation \"set_attrs\" must carry `set`, `unset` or both",
                ));
            }
            Ok(Operation::SetAttrs {
                id: id("id")?,
                set,
                unset,
            })
        }
        "replace_content" => {
            let content = object
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    invalid_operation("operation \"replace_content\" needs array `content`")
                })?;
            for (index, node) in content.iter().enumerate() {
                if !node.is_object() {
                    return Err(invalid_node(
                        "operation \"replace_content\" carries a content node that is not a JSON object",
                    ));
                }
                reject_bare_text(node, &format!("/content/{index}"), value)?;
            }
            Ok(Operation::ReplaceContent {
                id: id("id")?,
                content: content.clone(),
            })
        }
        "set_property" => {
            let name = match object.get("name") {
                Some(Value::String(name)) if !name.is_empty() => name.clone(),
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"set_property\" needs a non-empty string `name`",
                    ));
                }
                None => {
                    return Err(invalid_operation(
                        "operation \"set_property\" is missing `name`",
                    ));
                }
            };
            let value = match object.get("value") {
                Some(Value::String(value)) => value.clone(),
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"set_property\" needs a string `value` (text-only in v1; marks are not expressible)",
                    ));
                }
                None => {
                    return Err(invalid_operation(
                        "operation \"set_property\" is missing `value`",
                    ));
                }
            };
            Ok(Operation::SetProperty { name, value })
        }
        "set_table_cell" => {
            let row = parse_row_selector(op, object)?;
            let column = match object.get("column") {
                Some(Value::Object(column)) => {
                    let id = column.get("id").and_then(Value::as_str);
                    let name = column.get("name").and_then(Value::as_str);
                    match (id, name) {
                        (Some(id), _) if !id.is_empty() => ColumnSelector::Id(id.to_owned()),
                        (_, Some(name)) if !name.is_empty() => {
                            ColumnSelector::Name(name.to_owned())
                        }
                        _ => {
                            return Err(invalid_operation(
                                "operation \"set_table_cell\" needs `column` as {\"id\": \"<header cell id>\"} or {\"name\": \"<header text>\"}",
                            ));
                        }
                    }
                }
                _ => {
                    return Err(invalid_operation(
                        "operation \"set_table_cell\" is missing object `column` ({\"id\": …} or {\"name\": …})",
                    ));
                }
            };
            let value = match object.get("value") {
                Some(Value::String(value)) => value.clone(),
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"set_table_cell\" needs a string `value` (text-only in v1; marks are not expressible)",
                    ));
                }
                None => {
                    return Err(invalid_operation(
                        "operation \"set_table_cell\" is missing `value`",
                    ));
                }
            };
            Ok(Operation::SetTableCell {
                table: id("id")?,
                row,
                column,
                value,
            })
        }
        "upsert_table_row" => {
            // `match` is optional: a package without it always inserts
            let match_keys = match object.get("match") {
                None | Some(Value::Null) => Vec::new(),
                Some(_) => string_pairs(op, object.get("match"), "`match`")?,
            };
            let row = string_pairs(op, object.get("row"), "`row`")?;
            if row.is_empty() {
                return Err(invalid_operation(
                    "operation \"upsert_table_row\" needs a non-empty `row` map (column name → cell text)",
                ));
            }
            let position = match object.get("position") {
                None | Some(Value::Null) => RowPosition::Bottom,
                Some(Value::String(value)) if value == "top" => RowPosition::Top,
                Some(Value::String(value)) if value == "bottom" => RowPosition::Bottom,
                Some(_) => {
                    return Err(invalid_operation(
                        "operation \"upsert_table_row\" needs `position` \"top\" or \"bottom\" (default \"bottom\")",
                    ));
                }
            };
            Ok(Operation::UpsertTableRow {
                table: id("id")?,
                match_keys,
                row,
                position,
            })
        }
        other => Err(invalid_operation(format!(
            "unknown operation {other:?} (supported: replace, delete, insert_before, insert_after, append_child, set_attrs, replace_content, set_property, set_table_cell, upsert_table_row; set_text and move are not in v1)"
        ))),
    }
}

/// `text` is valid only on ProseMirror text nodes. A string field on a
/// block node is commonly a mistaken shorthand for `content` and would be
/// silently dropped by the markdown projection.
fn reject_bare_text(node: &Value, pointer: &str, operation: &Value) -> Result<(), UmError> {
    if node.get("type").and_then(Value::as_str) != Some("text")
        && node.get("text").is_some_and(Value::is_string)
    {
        return Err(invalid_node(format!(
            "non-text node at {pointer} carries a string `text`"
        ))
        .with_hint("Put the text in `content: [{\"type\":\"text\",\"text\":\"…\"}]`.")
        .with_details(
            json!({ "node_pointer": pointer, "target_container": input_target(operation) }),
        ));
    }
    if let Some(children) = node.get("content").and_then(Value::as_array) {
        for (index, child) in children.iter().enumerate() {
            reject_bare_text(child, &format!("{pointer}/content/{index}"), operation)?;
        }
    }
    Ok(())
}

fn input_target(operation: &Value) -> Value {
    if operation["op"] == "append_child" {
        match operation.get("parent_id").or_else(|| operation.get("id")) {
            None | Some(Value::Null) => json!({ "id": null, "pointer": "" }),
            Some(id) => json!({ "id": id }),
        }
    } else {
        json!({ "id": operation["id"] })
    }
}

/// The `row` selector of `set_table_cell`: `{"id": "<row block id>"}` or
/// `{"where": {"<column>": "<text>"}}` — exactly one of the two forms.
fn parse_row_selector(op: &str, object: &Map<String, Value>) -> Result<RowSelector, UmError> {
    let row = object
        .get("row")
        .ok_or_else(|| invalid_operation(format!("operation {op:?} is missing object `row`")))?
        .as_object()
        .ok_or_else(|| {
            invalid_operation(format!(
                "operation {op:?} needs `row` as {{\"id\": \"<row id>\"}} or {{\"where\": {{…}}}}"
            ))
        })?;
    let id = row.get("id").and_then(Value::as_str);
    let where_keys = row.get("where");
    match (id, where_keys) {
        (Some(id), None) if !id.is_empty() => Ok(RowSelector::Id(id.to_owned())),
        (Some(_), _) => Err(invalid_operation(format!(
            "operation {op:?} takes `row.id` or `row.where`, not both"
        ))),
        (None, Some(Value::Object(_))) => Ok(RowSelector::Keys(string_pairs(
            op,
            row.get("where"),
            "`row.where`",
        )?)),
        (None, Some(_)) => Err(invalid_operation(format!(
            "operation {op:?} needs `row.where` as an object of column name → cell text"
        ))),
        (None, None) => Err(invalid_operation(format!(
            "operation {op:?} needs `row` with `id` or `where`"
        ))),
    }
}

/// A JSON object of column name → cell text, kept as an ordered pair list
/// (every value must be a string — the writes are text-only in v1).
fn string_pairs(
    op: &str,
    value: Option<&Value>,
    field: &str,
) -> Result<Vec<(String, String)>, UmError> {
    let Some(Value::Object(map)) = value else {
        return Err(invalid_operation(format!(
            "operation {op:?} needs object {field} (column name → cell text)"
        )));
    };
    let mut pairs = Vec::with_capacity(map.len());
    for (key, value) in map {
        let Some(text) = value.as_str() else {
            return Err(invalid_operation(format!(
                "operation {op:?} carries a non-string cell text for column {key:?} in {field} (text-only in v1)"
            )));
        };
        if key.is_empty() {
            return Err(invalid_operation(format!(
                "operation {op:?} carries an empty column name in {field}"
            )));
        }
        pairs.push((key.clone(), text.to_owned()));
    }
    Ok(pairs)
}

// ---------------------------------------------------------------------------
// ID helpers (§4.4, §8.2)
// ---------------------------------------------------------------------------

/// Every `attrs.<id_key>` of the subtree, in document order.
fn collect_ids(node: &Value, attrs_key: &str, out: &mut Vec<String>) {
    if let Some(id) = node
        .get("attrs")
        .and_then(|attrs| attrs.get(attrs_key))
        .and_then(Value::as_str)
    {
        out.push(id.to_owned());
    }
    if let Some(children) = node.get("content").and_then(Value::as_array) {
        for child in children {
            collect_ids(child, attrs_key, out);
        }
    }
}

/// The JSON content-index path of the node carrying `id`, if any.
fn find_path(doc: &Value, attrs_key: &str, id: &str) -> Option<Vec<usize>> {
    fn walk(node: &Value, attrs_key: &str, id: &str, path: &mut Vec<usize>) -> Option<()> {
        let children = node.get("content").and_then(Value::as_array)?;
        for (index, child) in children.iter().enumerate() {
            path.push(index);
            if child
                .get("attrs")
                .and_then(|attrs| attrs.get(attrs_key))
                .and_then(Value::as_str)
                == Some(id)
            {
                return Some(());
            }
            if walk(child, attrs_key, id, path).is_some() {
                return Some(());
            }
            path.pop();
        }
        None
    }
    let mut path = Vec::new();
    walk(doc, attrs_key, id, &mut path)?;
    Some(path)
}

/// The node at a content-index path (paths come from `find_path` on the
/// same document, so the descent is always well-formed).
fn node_at<'a>(doc: &'a Value, path: &[usize]) -> &'a Value {
    let mut current = doc;
    for &index in path {
        current = &current["content"][index];
    }
    current
}

fn node_at_mut<'a>(doc: &'a mut Value, path: &[usize]) -> &'a mut Value {
    let mut current = doc;
    for &index in path {
        current = &mut current["content"][index];
    }
    current
}

fn child_count(node: &Value) -> usize {
    node.get("content")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

/// Occurrence counts of every `attrs.<id_key>` in the document: the
/// incremental form of the live-ID set (SEC-4/PRF-1). A count map, not a
/// set, so that a source carrying a duplicate ID loses exactly one
/// occurrence per deleted/replaced block — verdicts stay identical to a
/// fresh full scan even for hand-written documents.
fn counts_of(ids: impl IntoIterator<Item = String>) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for id in ids {
        register_id(&mut counts, id);
    }
    counts
}

/// Drop one occurrence of `id` from the counts (subtree removed from the
/// working copy).
fn release_id(live_ids: &mut HashMap<String, usize>, id: &str) {
    if let Some(count) = live_ids.get_mut(id) {
        *count -= 1;
        if *count == 0 {
            live_ids.remove(id);
        }
    }
}

/// Register one occurrence of `id` in the counts (subtree written into the
/// working copy).
fn register_id(live_ids: &mut HashMap<String, usize>, id: String) {
    *live_ids.entry(id).or_insert(0) += 1;
}

/// Every input ID of the node is checked against the state (§8.2): an ID
/// that belongs to a block outside the allowed set is `ID_CONFLICT`, any
/// other input ID is `BLOCK_ID_IMMUTABLE` (the CLI assigns IDs).
fn check_input_ids(
    node: &Value,
    attrs_key: &str,
    allowed: &BTreeSet<String>,
    live_ids: &HashMap<String, usize>,
) -> Result<(), UmError> {
    let mut passed = Vec::new();
    collect_ids(node, attrs_key, &mut passed);
    for id in passed {
        if allowed.contains(&id) {
            continue;
        }
        if live_ids.contains_key(&id) {
            return Err(UmError::new(
                ErrorCode::IdConflict,
                format!(
                    "input id {id:?} belongs to another block of the note; IDs are managed by the CLI"
                ),
            )
            .with_hint(
                "Pass nodes without attrs.id — a replaced subtree may restate its own descendant IDs, everything new is assigned by the CLI.",
            ));
        }
        return Err(UmError::new(
            ErrorCode::BlockIdImmutable,
            format!(
                "input nodes must not carry attrs.{attrs_key} ({id:?}); IDs are managed by the CLI"
            ),
        )
        .with_hint(
            "Drop attrs.id from the input node — new addressable blocks receive an ID at commit.",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Engine (§8.3, §8.4): sequential application to the working copy
// ---------------------------------------------------------------------------

struct ContentTrace<'a> {
    schema: &'a PmSchema,
    title_loss: bool,
    operation_index: usize,
    edits: Vec<ContentEdit>,
}

struct ContentEdit {
    operation_index: usize,
    parent: Vec<usize>,
    removed: Range<usize>,
    inserted: usize,
    introduced_mismatch: bool,
}

impl ContentTrace<'_> {
    fn invalid(&self, node: &Value, path: &[usize]) -> bool {
        if self.title_loss {
            path.is_empty() && first_root_child_type(node) != Some("noteTitle")
        } else {
            self.schema.content_mismatch(node)
        }
    }

    // TRAP: later splices can move the rejected container. Follow its path
    // backwards until it was inserted or its own content became invalid.
    fn origin(&self, mut path: Vec<usize>) -> Option<usize> {
        for edit in self.edits.iter().rev() {
            let Some(relative) = path.strip_prefix(edit.parent.as_slice()) else {
                continue;
            };
            match relative.first().copied() {
                None if edit.introduced_mismatch => return Some(edit.operation_index),
                Some(index) if index >= edit.removed.start => {
                    let inserted_end = edit.removed.start + edit.inserted;
                    if index < inserted_end {
                        return Some(edit.operation_index);
                    }
                    path[edit.parent.len()] = index - edit.inserted + edit.removed.len();
                }
                _ => {}
            }
        }
        None
    }
}

struct Engine<'a> {
    attrs_key: &'a str,
    addressable: &'a BTreeSet<String>,
    /// Live `attrs.<id_key>` occurrence counts of the working copy,
    /// maintained incrementally (SEC-4/PRF-1): one full walk at init, then
    /// every operation adjusts only its own subtree — no per-operation
    /// full scan of the document. Counts, not a set, keep the verdicts
    /// identical to a fresh scan even for a source that carries a
    /// duplicate ID.
    live_ids: HashMap<String, usize>,
    /// insert_after cursors per anchor id: how many nodes earlier
    /// operations of this package have already inserted directly after
    /// the anchor (§8.4 — groups must not reverse).
    after_cursor: HashMap<String, usize>,
    /// UM_MAX_DEPTH — the read projections the state operations reuse
    /// (`props::collect`, `tables::collect_tables`) enforce it.
    max_json_depth: usize,
    /// IDs of existing blocks the operations rewrote in place (property
    /// value nodes, table cells, upsert-written cells, rows whose child
    /// list changed). Duplicates possible (two operations may touch one
    /// block); `build_generation` dedupes, filters and resolves the final
    /// pointers (§8.5 `changed_ids`).
    changed: Vec<String>,
    content_trace: Option<ContentTrace<'a>>,
}

impl<'a> Engine<'a> {
    fn new(
        attrs_key: &'a str,
        addressable: &'a BTreeSet<String>,
        live_ids: HashMap<String, usize>,
        max_json_depth: usize,
    ) -> Self {
        Self {
            attrs_key,
            addressable,
            live_ids,
            after_cursor: HashMap::new(),
            max_json_depth,
            changed: Vec::new(),
            content_trace: None,
        }
    }

    /// The live ID counts and the changed-ID journal after the last applied
    /// operation — the counts are the same set a fresh full walk would
    /// produce over the document at that point (before `assign_missing_ids`
    /// adds the generated IDs).
    fn finish(self) -> (HashMap<String, usize>, Vec<String>) {
        (self.live_ids, self.changed)
    }

    /// Record one existing block as changed by the current operation (§8.5
    /// `changed_ids`). The node carries an ID by construction here: the
    /// writes go through the read projections that expose it.
    fn note_changed(&mut self, id: &str) {
        self.changed.push(id.to_owned());
    }

    fn resolve(&self, doc: &Value, id: &str) -> Result<Vec<usize>, UmError> {
        find_path(doc, self.attrs_key, id).ok_or_else(|| {
            UmError::new(
                ErrorCode::BlockNotFound,
                format!("block {id:?} is not in the note at the time of this operation"),
            )
            .with_hint(
                "IDs resolve against the current state of the working copy — re-run `insum block get` and rebuild the package. A deleted block fails every later operation on its ID.",
            )
            .with_details(json!({ "id": id }))
        })
    }

    fn apply(&mut self, doc: &mut Value, ops: &[Operation]) -> Result<(), UmError> {
        for (index, op) in ops.iter().enumerate() {
            if let Some(trace) = &mut self.content_trace {
                trace.operation_index = index;
            }
            self.apply_one(doc, op)
                .map_err(|err| annotate_failed_operation(err, index))?;
        }
        Ok(())
    }

    fn splice_children(
        &mut self,
        doc: &mut Value,
        path: &[usize],
        range: Range<usize>,
        children: impl ExactSizeIterator<Item = Value>,
    ) {
        let node = node_at_mut(doc, path);
        let was_invalid = self
            .content_trace
            .as_ref()
            .is_some_and(|trace| trace.invalid(node, path));
        let inserted = children.len();
        if !node.get("content").is_some_and(Value::is_array) {
            node["content"] = Value::Array(Vec::new());
        }
        node["content"]
            .as_array_mut()
            .expect("content is an array")
            .splice(range.clone(), children);
        if let Some(trace) = &mut self.content_trace {
            trace.edits.push(ContentEdit {
                operation_index: trace.operation_index,
                parent: path.to_vec(),
                removed: range,
                inserted,
                introduced_mismatch: !was_invalid && trace.invalid(node, path),
            });
        }
    }

    fn remove_children(&mut self, doc: &mut Value, path: &[usize], removed: &[usize]) {
        let node = node_at_mut(doc, path);
        let was_invalid = self
            .content_trace
            .as_ref()
            .is_some_and(|trace| trace.invalid(node, path));
        let mut removed_iter = removed.iter().copied().peekable();
        let mut index = 0;
        node["content"]
            .as_array_mut()
            .expect("a projected property row carries a content array")
            .retain(|_| {
                let retain = removed_iter.next_if_eq(&index).is_none();
                index += 1;
                retain
            });
        if let Some(trace) = &mut self.content_trace {
            let introduced_mismatch = !was_invalid && trace.invalid(node, path);
            trace
                .edits
                .extend(removed.iter().rev().map(|&at| ContentEdit {
                    operation_index: trace.operation_index,
                    parent: path.to_vec(),
                    removed: at..at + 1,
                    inserted: 0,
                    introduced_mismatch,
                }));
        }
    }

    fn apply_one(&mut self, doc: &mut Value, op: &Operation) -> Result<(), UmError> {
        match op {
            Operation::Replace { id, node } => {
                let path = self.resolve(doc, id)?;
                // the old target subtree defines which descendant IDs may be
                // passed (§8.3 replace: IDs from the same subtree only)
                let mut old_ids = Vec::new();
                collect_ids(node_at(doc, &path), self.attrs_key, &mut old_ids);
                let allowed: BTreeSet<String> = old_ids.iter().cloned().collect();
                // the input root may restate the target's ID, never change it
                if let Some(passed) = node
                    .get("attrs")
                    .and_then(|attrs| attrs.get(self.attrs_key))
                    .and_then(Value::as_str)
                    && passed != id
                {
                    return Err(UmError::new(
                        ErrorCode::BlockIdImmutable,
                        format!(
                            "replace must keep the target block ID {id:?}; the input node carries {passed:?}"
                        ),
                    )
                    .with_hint(
                        "Drop attrs.id from the input node — replace preserves the target's ID itself.",
                    ));
                }
                // checks run BEFORE any mutation, so live_ids still counts
                // the old subtree — exactly the set a fresh scan would see
                check_input_ids(node, self.attrs_key, &allowed, &self.live_ids)?;
                // rebuild the root: input attrs minus any passed ID, plus the
                // target's ID when the new type stays addressable (§8.3)
                let new_type = node
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let mut new_node = node.clone();
                {
                    let object = new_node.as_object_mut().expect("replace node is an object");
                    let mut attrs = match object.get("attrs") {
                        Some(Value::Object(map)) => map.clone(),
                        Some(_) => {
                            return Err(invalid_node(
                                "the replace input node carries a non-object attrs",
                            ));
                        }
                        None => Map::new(),
                    };
                    attrs.remove(self.attrs_key);
                    if self.addressable.contains(&new_type) {
                        attrs.insert(self.attrs_key.to_owned(), Value::String(id.clone()));
                    }
                    object.insert("attrs".to_owned(), Value::Object(attrs));
                }
                // live_ids: old subtree out, rebuilt subtree in (a non-
                // addressable new root drops the target's ID)
                let mut new_ids = Vec::new();
                collect_ids(&new_node, self.attrs_key, &mut new_ids);
                for old in &old_ids {
                    release_id(&mut self.live_ids, old);
                }
                for new in new_ids {
                    register_id(&mut self.live_ids, new);
                }
                let index = *path.last().expect("path is non-empty");
                self.splice_children(
                    doc,
                    &path[..path.len() - 1],
                    index..index + 1,
                    std::iter::once(new_node),
                );
                if self.addressable.contains(&new_type) {
                    self.note_changed(id);
                }
                Ok(())
            }
            Operation::Delete { id } => {
                let path = self.resolve(doc, id)?;
                let mut subtree_ids = Vec::new();
                collect_ids(node_at(doc, &path), self.attrs_key, &mut subtree_ids);
                let index = *path.last().expect("path is non-empty");
                self.splice_children(
                    doc,
                    &path[..path.len() - 1],
                    index..index + 1,
                    std::iter::empty(),
                );
                self.after_cursor.remove(id);
                for removed in subtree_ids {
                    release_id(&mut self.live_ids, &removed);
                }
                Ok(())
            }
            Operation::InsertBefore { id, nodes } => {
                let path = self.resolve(doc, id)?;
                let empty = BTreeSet::new();
                for node in nodes {
                    check_input_ids(node, self.attrs_key, &empty, &self.live_ids)?;
                }
                let index = *path.last().expect("path is non-empty");
                self.splice_children(
                    doc,
                    &path[..path.len() - 1],
                    index..index,
                    nodes.iter().cloned(),
                );
                Ok(())
            }
            Operation::InsertAfter { id, nodes } => {
                let path = self.resolve(doc, id)?;
                let empty = BTreeSet::new();
                for node in nodes {
                    check_input_ids(node, self.attrs_key, &empty, &self.live_ids)?;
                }
                let index = *path.last().expect("path is non-empty");
                let offset = self.after_cursor.entry(id.clone()).or_insert(0);
                let parent = &path[..path.len() - 1];
                let position = (index + 1 + *offset).min(child_count(node_at(doc, parent)));
                *offset += nodes.len();
                self.splice_children(doc, parent, position..position, nodes.iter().cloned());
                Ok(())
            }
            Operation::AppendChild { parent_id, nodes } => {
                let empty = BTreeSet::new();
                for node in nodes {
                    check_input_ids(node, self.attrs_key, &empty, &self.live_ids)?;
                }
                let path = parent_id
                    .as_deref()
                    .map(|parent| self.resolve(doc, parent))
                    .transpose()?
                    .unwrap_or_default();
                let at = child_count(node_at(doc, &path));
                self.splice_children(doc, &path, at..at, nodes.iter().cloned());
                Ok(())
            }
            Operation::SetAttrs { id, set, unset } => {
                if set.contains_key(self.attrs_key) || unset.iter().any(|k| k == self.attrs_key) {
                    return Err(UmError::new(
                        ErrorCode::BlockIdImmutable,
                        format!(
                            "set_attrs must not touch attrs.{} — IDs are managed by the CLI",
                            self.attrs_key
                        ),
                    )
                    .with_hint(
                        "Change other attributes; the block ID is preserved automatically.",
                    ));
                }
                for key in set.keys() {
                    if unset.contains(key) {
                        return Err(invalid_operation(format!(
                            "attribute {key:?} cannot be set and unset by one operation"
                        )));
                    }
                }
                let path = self.resolve(doc, id)?;
                let node = node_at_mut(doc, &path);
                let object = node
                    .as_object_mut()
                    .ok_or_else(|| invalid_node("the set_attrs target is not a JSON object"))?;
                let attrs = match object.get_mut("attrs") {
                    Some(Value::Object(map)) => map,
                    Some(_) => {
                        return Err(invalid_node(
                            "the set_attrs target carries a non-object attrs",
                        ));
                    }
                    None => {
                        object.insert("attrs".to_owned(), Value::Object(Map::new()));
                        match object.get_mut("attrs") {
                            Some(Value::Object(map)) => map,
                            _ => unreachable!("just inserted an object"),
                        }
                    }
                };
                for (key, value) in set {
                    attrs.insert(key.clone(), value.clone());
                }
                for key in unset {
                    attrs.remove(key);
                }
                Ok(())
            }
            Operation::ReplaceContent { id, content } => {
                let path = self.resolve(doc, id)?;
                // the target's CURRENT content subtree defines the
                // preservable IDs (§8.3 replace_content); collected over a
                // borrow — the deep clone bought nothing but a redundant
                // walk (PRF-2), and the borrow ends before the mutation
                let mut subtree_ids = Vec::new();
                {
                    let empty: Vec<Value> = Vec::new();
                    let current = node_at(doc, &path)
                        .get("content")
                        .and_then(Value::as_array)
                        .unwrap_or(&empty);
                    for element in current {
                        collect_ids(element, self.attrs_key, &mut subtree_ids);
                    }
                }
                let allowed: BTreeSet<String> = subtree_ids.iter().cloned().collect();
                for element in content {
                    check_input_ids(element, self.attrs_key, &allowed, &self.live_ids)?;
                }
                // live_ids: current content out, new content in (the new
                // elements may restate IDs from the replaced content)
                let mut new_ids = Vec::new();
                for element in content {
                    collect_ids(element, self.attrs_key, &mut new_ids);
                }
                for removed in &subtree_ids {
                    release_id(&mut self.live_ids, removed);
                }
                for new in new_ids {
                    register_id(&mut self.live_ids, new);
                }
                let count = child_count(node_at(doc, &path));
                self.splice_children(doc, &path, 0..count, content.iter().cloned());
                Ok(())
            }
            Operation::SetProperty { name, value } => self.set_property(doc, name, value),
            Operation::SetTableCell {
                table,
                row,
                column,
                value,
            } => self.set_table_cell(doc, table, row, column, value),
            Operation::UpsertTableRow {
                table,
                match_keys,
                row,
                position,
            } => self.upsert_table_row(doc, table, match_keys, row, *position),
        }
    }

    // -- set_property (§8.3, state-write-ops) --------------------------------

    /// Upsert a `noteProperty` row of the title page by name. The read
    /// projection (`props::collect`) drives the name matching so the write
    /// sees exactly what `insum props` reports; a row's name must be
    /// readable (no unknown inline node inside it) or the match cannot be
    /// proven unambiguous.
    fn set_property(&mut self, doc: &mut Value, name: &str, value: &str) -> Result<(), UmError> {
        // noteProperty rows live on the title page: the operation refuses a
        // plain page instead of building a document the artifact's root
        // rule (noteTitle noteProperty* block*) would reject anyway
        if first_root_child_type(doc) != Some("noteTitle") {
            return Err(invalid_operation(
                "set_property targets the title page of the note: the document does not start with a noteTitle block, so it has no property area",
            )
            .with_hint(
                "noteProperty rows live on the title page only; address a plain page with the block operations instead.",
            ));
        }
        let collected = crate::props::collect(doc, self.max_json_depth);
        if collected.depth_exceeded {
            return Err(limit_exceeded(format!(
                "the note document exceeds UM_MAX_DEPTH ({})",
                self.max_json_depth
            )));
        }
        // a name the read side cannot extract cannot be matched honestly —
        // no silent "probably not a match"
        for row in &collected.rows {
            if row.name.as_ref().is_none_or(|n| n.text.is_none()) {
                return Err(invalid_operation(format!(
                    "set_property cannot verify the property names: a noteProperty row at {} carries no readable name (unknown inline node type)",
                    row.pointer
                ))
                .with_hint(
                    "Read the page with `insum props` to see which rows are readable; the operation refuses rather than guess.",
                ));
            }
        }
        let matches: Vec<&crate::props::PropertyRow> = collected
            .rows
            .iter()
            .filter(|row| {
                row.name
                    .as_ref()
                    .and_then(|n| n.text.as_deref())
                    .is_some_and(|text| text == name)
            })
            .collect();
        match matches.len() {
            0 => self.create_property_row(doc, name, value),
            1 => self.replace_property_value(doc, matches[0], value),
            _ => {
                let pointers: Vec<&str> = matches.iter().map(|row| row.pointer.as_str()).collect();
                Err(UmError::new(
                    ErrorCode::BlockNotFound,
                    format!(
                        "property name {name:?} is ambiguous: {} noteProperty rows match (pointers: {})",
                        matches.len(),
                        pointers.join(", ")
                    ),
                )
                .with_hint(
                    "The note holds several rows with this name; rename one of them (or drop one) before upserting the value.",
                )
                .with_details(json!({ "ambiguous": true, "pointers": pointers })))
            }
        }
    }

    /// One readable row carries the name: keep the row node, its attrs and
    /// the name node untouched, rewrite the FIRST value node's inline
    /// content with the text-only value (its ID survives — `changed_ids`),
    /// drop any further value nodes (a list-typed row collapses to the one
    /// text value; their IDs leave the note via `deleted_ids`).
    fn replace_property_value(
        &mut self,
        doc: &mut Value,
        row: &crate::props::PropertyRow,
        value: &str,
    ) -> Result<(), UmError> {
        let row_path = pointer_path(&row.pointer).ok_or_else(|| {
            UmError::internal(format!(
                "property row pointer {} does not parse as a content path",
                row.pointer
            ))
        })?;
        // CONTRACT: a matched row must sit on the title page (a top-level
        // child right after the noteTitle). Rows nested deeper are read
        // but not written — they are not part of the property area.
        if row_path.len() != 1 {
            return Err(invalid_operation(format!(
                "the noteProperty row matching the name lives at {}, not on the title page",
                row.pointer
            ))
            .with_hint(
                "noteProperty rows live on the title page only; the nested row was found by the name scan and is not writable by set_property.",
            ));
        }
        let row_node = node_at(doc, &row_path);
        let row_id = node_id_of(row_node);
        let children = row_node
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                UmError::internal("a collected noteProperty row carries a content array")
            })?;
        let value_indexes: Vec<usize> = children
            .iter()
            .enumerate()
            .filter(|(_, child)| {
                child.get("type").and_then(Value::as_str) == Some("notePropertyValue")
            })
            .map(|(index, _)| index)
            .collect();
        if value_indexes.is_empty() {
            // a zero-value row gains its first value node — the row's child
            // list changes, the row itself is reported changed
            let at = children.len();
            let new_value = json!({
                "type": "notePropertyValue",
                "attrs": {},
                "content": value_inline_content(value),
            });
            self.splice_children(doc, &row_path, at..at, std::iter::once(new_value));
            if let Some(id) = &row_id {
                self.note_changed(id);
            }
            return Ok(());
        }
        // extra value nodes leave the row (the row's child list changes —
        // report the row too); their IDs are released so a later operation
        // of the package sees the same live set a fresh scan would
        let row_child_list_changed = value_indexes.len() > 1;
        if row_child_list_changed {
            let mut removed_ids = Vec::new();
            for &index in &value_indexes[1..] {
                collect_ids(&children[index], self.attrs_key, &mut removed_ids);
            }
            for id in &removed_ids {
                release_id(&mut self.live_ids, id);
            }
        }
        // first value node keeps its identity, its inline content is
        // replaced (unknown inline nodes of the old value disappear — the
        // boundary of the text-only v1 write)
        let first = value_indexes[0];
        if let Some(id) = node_id_of(&children[first]) {
            self.note_changed(&id);
        }
        let child_count = child_count(&children[first]);
        self.splice_children(
            doc,
            &[row_path[0], first],
            0..child_count,
            value_inline_content(value).into_iter(),
        );
        if row_child_list_changed {
            if let Some(id) = &row_id {
                self.note_changed(id);
            }
            self.remove_children(doc, &row_path, &value_indexes[1..]);
        }
        Ok(())
    }

    /// No row carries the name: create one at the end of the property run
    /// that follows the noteTitle (keeps the artifact root rule
    /// `noteTitle noteProperty* block*` intact). The new row, name and
    /// value nodes are id-less — the CLI assigns their IDs at commit, so
    /// they land in `created_ids`.
    fn create_property_row(
        &mut self,
        doc: &mut Value,
        name: &str,
        value: &str,
    ) -> Result<(), UmError> {
        let root = doc
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| UmError::internal("the document root carries a content array"))?;
        // insertion index: after the contiguous run of top-level property
        // rows that follows the title (the title itself is root child 0 —
        // the title-family gate above already proved it)
        let mut insert_at = 1;
        while root
            .get(insert_at)
            .and_then(|child| child.get("type"))
            .and_then(Value::as_str)
            == Some("noteProperty")
        {
            insert_at += 1;
        }
        let row = json!({
            "type": "noteProperty",
            "attrs": {"type": "text"},
            "content": [
                {
                    "type": "notePropertyName",
                    "attrs": {},
                    "content": [{"type": "text", "text": name}],
                },
                {
                    "type": "notePropertyValue",
                    "attrs": {},
                    "content": value_inline_content(value),
                },
            ],
        });
        self.splice_children(doc, &[], insert_at..insert_at, std::iter::once(row));
        Ok(())
    }

    // -- table state writes (§8.3, state-write-ops) --------------------------

    /// Resolve the table block and rebuild its read projection from the
    /// CURRENT working copy: the projection (headers, cell texts, spans,
    /// ragged diagnostics) is exactly what `insum table get` reports, so
    /// addressing by name/keys agrees with the read side.
    fn table_view(
        &self,
        doc: &Value,
        table_id: &str,
    ) -> Result<(crate::tables::TableEntry, Vec<usize>), UmError> {
        let path = self.resolve(doc, table_id)?;
        let node = node_at(doc, &path);
        let node_type = node.get("type").and_then(Value::as_str).unwrap_or("");
        if node_type != "table" {
            return Err(invalid_operation(format!(
                "block {table_id:?} is a {node_type:?}, not a table"
            ))
            .with_hint(
                "set_table_cell and upsert_table_row address the table block by its ID — take the ID from `insum table get`.",
            ));
        }
        let collected = crate::tables::collect_tables(doc, self.max_json_depth);
        if collected.depth_exceeded {
            return Err(limit_exceeded(format!(
                "the note document exceeds UM_MAX_DEPTH ({})",
                self.max_json_depth
            )));
        }
        let pointer = path_to_pointer(&path);
        let Some(entry) = collected
            .entries
            .iter()
            .find(|entry| entry.pointer == pointer)
        else {
            // the block exists and is a table, but the read projection has
            // no entry for it — the only such case is a table nested inside
            // a cell of another table (the projection excludes it)
            return Err(invalid_operation(format!(
                "table {table_id:?} is nested inside a cell of another table; the state operations address top-level tables only"
            )));
        };
        // a table with spanning cells is not a plain grid: the positional
        // column mapping is unreliable, so both state operations refuse
        let spanning: Vec<&str> = entry
            .rows
            .iter()
            .flat_map(|row| row.cells.iter())
            .filter(|cell| cell.colspan > 1 || cell.rowspan > 1)
            .map(|cell| cell.pointer.as_str())
            .collect();
        if !spanning.is_empty() {
            return Err(invalid_operation(format!(
                "table {table_id:?} carries colspan/rowspan cells ({}); set_table_cell and upsert_table_row v1 address a plain grid only",
                spanning.len()
            ))
            .with_details(json!({ "pointers": spanning })));
        }
        Ok((entry.clone(), path))
    }

    /// Resolve the column selector against the table's header row (the
    /// first row, the same GFM convention the read projection uses).
    fn resolve_column(
        &self,
        entry: &crate::tables::TableEntry,
        column: &ColumnSelector,
    ) -> Result<usize, UmError> {
        match column {
            ColumnSelector::Name(name) => match entry.lookup_column(name) {
                crate::tables::ColumnLookup::Found(index) => Ok(index),
                crate::tables::ColumnLookup::Ambiguous(indices) => {
                    let pointers: Vec<&str> = indices
                        .iter()
                        .map(|&i| entry.columns()[i].pointer.as_str())
                        .collect();
                    Err(UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "column {name:?} is ambiguous: {} columns of the table at {} share this name",
                            indices.len(),
                            entry.pointer
                        ),
                    )
                    .with_hint("Rename one of the columns, or address it by the header cell ID.")
                    .with_details(json!({ "ambiguous": true, "pointers": pointers })))
                }
                crate::tables::ColumnLookup::NotFound => {
                    let names: Vec<String> = entry
                        .columns()
                        .iter()
                        .filter_map(|cell| cell.text.clone())
                        .collect();
                    Err(UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "column {name:?} is not a column of the table at {}",
                            entry.pointer
                        ),
                    )
                    .with_hint(format!(
                        "Columns of this table: {}.",
                        if names.is_empty() {
                            "(none)".to_owned()
                        } else {
                            names.join(", ")
                        }
                    )))
                }
            },
            ColumnSelector::Id(id) => entry
                .columns()
                .iter()
                .position(|cell| cell.id.as_deref() == Some(id.as_str()))
                .ok_or_else(|| {
                    UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "no header cell {id:?} in the header row of the table at {}",
                            entry.pointer
                        ),
                    )
                    .with_hint(
                        "The column ID must belong to a cell of the table's first (header) row — take one from `insum table get`.",
                    )
                }),
        }
    }

    /// Resolve the row selector against the table: by ID (any row of the
    /// table, the header included) or by key columns (the DATA rows only —
    /// the read-side convention). The match must be unique.
    fn resolve_row(
        &self,
        entry: &crate::tables::TableEntry,
        row: &RowSelector,
    ) -> Result<usize, UmError> {
        match row {
            RowSelector::Id(id) => entry
                .rows
                .iter()
                .position(|row| row.id.as_deref() == Some(id.as_str()))
                .ok_or_else(|| {
                    UmError::new(
                        ErrorCode::BlockNotFound,
                        format!("no row {id:?} in the table at {}", entry.pointer),
                    )
                    .with_hint(
                        "The row ID must belong to a tableRow of this table — take one from `insum table get`.",
                    )
                }),
            RowSelector::Keys(keys) => {
                // every key column must resolve first (the same strict
                // discipline as `table get --where`: a duplicated header
                // name refuses even when the queried name is unique)
                let mut key_columns = Vec::with_capacity(keys.len());
                for (column, _) in keys {
                    match entry.lookup_column(column) {
                        crate::tables::ColumnLookup::Found(index) => key_columns.push(index),
                        crate::tables::ColumnLookup::Ambiguous(indices) => {
                            let pointers: Vec<&str> = indices
                                .iter()
                                .map(|&i| entry.columns()[i].pointer.as_str())
                                .collect();
                            return Err(UmError::new(
                                ErrorCode::BlockNotFound,
                                format!(
                                    "column {column:?} is ambiguous: {} columns of the table at {} share this name",
                                    indices.len(),
                                    entry.pointer
                                ),
                            )
                            .with_details(json!({ "ambiguous": true, "pointers": pointers })));
                        }
                        crate::tables::ColumnLookup::NotFound => {
                            return Err(UmError::new(
                                ErrorCode::BlockNotFound,
                                format!(
                                    "column {column:?} is not a column of the table at {}",
                                    entry.pointer
                                ),
                            ));
                        }
                    }
                }
                let matches: Vec<usize> = (1..entry.rows.len())
                    .filter(|row_index| {
                        keys.iter().zip(&key_columns).all(|((_, text), &column)| {
                            entry.rows[*row_index]
                                .cells
                                .get(column)
                                .and_then(|cell| cell.text.clone())
                                .as_deref()
                                == Some(text.as_str())
                        })
                    })
                    .collect();
                match matches.len() {
                    1 => Ok(matches[0]),
                    0 => Err(UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "no data row of the table at {} matches the key columns",
                            entry.pointer
                        ),
                    )
                    .with_hint(
                        "Key columns match the cell text exactly over the DATA rows (the header row is never matched); check the texts with `insum table get`.",
                    ),
                    ),
                    _ => {
                        let pointers: Vec<String> = matches
                            .iter()
                            .map(|&index| entry.rows[index].pointer.clone())
                            .collect();
                        Err(UmError::new(
                            ErrorCode::BlockNotFound,
                            format!(
                                "the key columns match {} rows of the table at {} (pointers: {})",
                                matches.len(),
                                entry.pointer,
                                pointers.join(", ")
                            ),
                        )
                        .with_hint("The row address must be unique; make the key columns selective or address the row by its ID.")
                        .with_details(json!({ "ambiguous": true, "pointers": pointers })))
                    }
                }
            }
        }
    }

    fn set_table_cell(
        &mut self,
        doc: &mut Value,
        table_id: &str,
        row: &RowSelector,
        column: &ColumnSelector,
        value: &str,
    ) -> Result<(), UmError> {
        let (entry, _) = self.table_view(doc, table_id)?;
        let column_index = self.resolve_column(&entry, column)?;
        let row_index = self.resolve_row(&entry, row)?;
        let Some(row_entry) = entry.rows.get(row_index) else {
            return Err(UmError::internal("the resolved row left the projection"));
        };
        let Some(cell) = row_entry.cells.get(column_index) else {
            // ragged row: the row holds fewer cells than the header defines
            // columns — set_table_cell never creates cells
            return Err(UmError::new(
                ErrorCode::BlockNotFound,
                format!(
                    "the row at {} has no cell at column {} ({} cell(s), the header defines {}); set_table_cell does not create cells",
                    row_entry.pointer,
                    column_index,
                    row_entry.cells.len(),
                    entry.columns().len()
                ),
            )
            .with_hint(
                "Use upsert_table_row to rewrite the row — it creates missing cells.",
            ));
        };
        let cell_path = pointer_path(&cell.pointer).ok_or_else(|| {
            UmError::internal(format!("cell pointer {} does not parse", cell.pointer))
        })?;
        self.write_cell_text(doc, &cell_path, value);
        Ok(())
    }

    fn upsert_table_row(
        &mut self,
        doc: &mut Value,
        table_id: &str,
        match_keys: &[(String, String)],
        row: &[(String, String)],
        position: RowPosition,
    ) -> Result<(), UmError> {
        let (entry, table_path) = self.table_view(doc, table_id)?;
        if entry.rows.is_empty() {
            return Err(invalid_operation(format!(
                "table {table_id:?} has no rows; there is no header row to define the columns"
            )));
        }
        // The first row defines column widths; omit absent or invalid widths.
        let column_widths: Vec<Option<Value>> = entry.rows[0]
            .cells
            .iter()
            .map(|cell| {
                pointer_path(&cell.pointer)
                    .and_then(|path| node_at(doc, &path).pointer("/attrs/colwidth").cloned())
                    .filter(|width| {
                        width
                            .as_array()
                            .is_some_and(|a| a.len() == 1 && a[0].as_u64().is_some_and(|n| n > 0))
                    })
            })
            .collect();
        // the maps key columns by NAME: the header names must be unique for
        // the address to be unambiguous (the same strict rule as
        // `table get --where`)
        let duplicates = entry.duplicate_column_names();
        if !duplicates.is_empty() {
            return Err(UmError::new(
                ErrorCode::BlockNotFound,
                format!(
                    "the table at {} has duplicate column names ({}); upsert_table_row addresses columns by name",
                    entry.pointer,
                    duplicates.join(", ")
                ),
            )
            .with_hint("Rename one of the columns, or address cells with set_table_cell by ID."));
        }
        // every mentioned column must exist; remember name → column index
        let mut row_columns = Vec::with_capacity(row.len());
        for (column, _) in row {
            let index = match entry.lookup_column(column) {
                crate::tables::ColumnLookup::Found(index) => index,
                crate::tables::ColumnLookup::Ambiguous(_) => {
                    return Err(UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "column {column:?} is ambiguous in the table at {}",
                            entry.pointer
                        ),
                    )
                    .with_details(json!({ "ambiguous": true })));
                }
                crate::tables::ColumnLookup::NotFound => {
                    return Err(UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "column {column:?} is not a column of the table at {}",
                            entry.pointer
                        ),
                    ));
                }
            };
            row_columns.push(index);
        }
        // match phase: the key columns select at most one DATA row
        let matched = if match_keys.is_empty() {
            None
        } else {
            let mut key_columns = Vec::with_capacity(match_keys.len());
            for (column, _) in match_keys {
                match entry.lookup_column(column) {
                    crate::tables::ColumnLookup::Found(index) => key_columns.push(index),
                    crate::tables::ColumnLookup::Ambiguous(_) => {
                        return Err(UmError::new(
                            ErrorCode::BlockNotFound,
                            format!(
                                "column {column:?} is ambiguous in the table at {}",
                                entry.pointer
                            ),
                        )
                        .with_details(json!({ "ambiguous": true })));
                    }
                    crate::tables::ColumnLookup::NotFound => {
                        return Err(UmError::new(
                            ErrorCode::BlockNotFound,
                            format!(
                                "column {column:?} is not a column of the table at {}",
                                entry.pointer
                            ),
                        ));
                    }
                }
            }
            let matches: Vec<usize> = (1..entry.rows.len())
                .filter(|row_index| {
                    match_keys
                        .iter()
                        .zip(&key_columns)
                        .all(|((_, text), &column)| {
                            entry.rows[*row_index]
                                .cells
                                .get(column)
                                .and_then(|cell| cell.text.clone())
                                .as_deref()
                                == Some(text.as_str())
                        })
                })
                .collect();
            match matches.len() {
                1 => Some(matches[0]),
                0 => None,
                _ => {
                    let pointers: Vec<String> = matches
                        .iter()
                        .map(|&index| entry.rows[index].pointer.clone())
                        .collect();
                    return Err(UmError::new(
                        ErrorCode::BlockNotFound,
                        format!(
                            "the key columns match {} rows of the table at {} (pointers: {})",
                            matches.len(),
                            entry.pointer,
                            pointers.join(", ")
                        ),
                    )
                    .with_details(json!({ "ambiguous": true, "pointers": pointers })));
                }
            }
        };
        match matched {
            Some(row_index) => {
                let row_entry = entry.rows[row_index].clone();
                let row_path = pointer_path(&row_entry.pointer).ok_or_else(|| {
                    UmError::internal(format!("row pointer {} does not parse", row_entry.pointer))
                })?;
                // CONTRACT (review MAJOR-1): the payload map reaches the
                // engine as a BTreeMap (alphabetical), so the pair order
                // carries NO positional meaning — sort by column index and
                // let the HEADER ROW define where every cell lives. Appending
                // created cells in pair order could place a value under a
                // wrong column and grow a ragged row beyond the header width.
                let mut writes: Vec<(usize, &str)> = row
                    .iter()
                    .zip(&row_columns)
                    .map(|(pair, &index)| (index, pair.1.as_str()))
                    .collect();
                writes.sort_by_key(|&(index, _)| index);

                let mut row_children_changed = false;
                // CONTRACT (review DELTA-1): pad-then-write. When the
                // payload mentions a column beyond the row's cell run, the
                // row is padded ONCE — empty cells APPENDED up to the header
                // width (a regular grid: the run of cells is a prefix, so
                // the appended cells occupy exactly the missing header
                // positions) — and every mentioned column is then written
                // by its column index. No positional inserts, no clamping:
                // an insert at a position past the row's length clamps to
                // the prefix and stacks the far columns on top of each
                // other (the round-1 descending-insert fix failed exactly
                // there).
                let existing_cells = row_entry.cells.len();
                let width = entry.columns().len();
                let padded_base = if writes
                    .last()
                    .is_some_and(|&(index, _)| index >= existing_cells)
                {
                    let row_node = node_at(doc, &row_path);
                    let children = row_node
                        .get("content")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            UmError::internal("a projected row carries a content array")
                        })?;
                    let base = children.len();
                    self.splice_children(
                        doc,
                        &row_path,
                        base..base,
                        (existing_cells..width).map(|index| {
                            new_table_cell("", column_widths.get(index).and_then(Option::as_ref))
                        }),
                    );
                    row_children_changed = true;
                    Some(base)
                } else {
                    None
                };
                // write the payload by column index (ascending): existing
                // cells through their projection pointers, padded cells
                // through their array index — the append above moves no
                // existing child, so both addressing forms stay valid at
                // the same time
                for &(column_index, text) in &writes {
                    let cell_path = match row_entry.cells.get(column_index) {
                        Some(cell) => pointer_path(&cell.pointer).ok_or_else(|| {
                            UmError::internal(format!(
                                "cell pointer {} does not parse",
                                cell.pointer
                            ))
                        })?,
                        None => {
                            let base = padded_base.expect("padding ran for an out-of-run column");
                            let at = base + (column_index - existing_cells);
                            let mut path = row_path.clone();
                            path.push(at);
                            path
                        }
                    };
                    self.write_cell_text(doc, &cell_path, text);
                }
                if row_children_changed && let Some(id) = row_entry.id.clone() {
                    self.note_changed(&id);
                }
                Ok(())
            }
            None => {
                // insert a fresh row: one cell per header column, the
                // mentioned columns carry the payload text, the rest stay
                // empty — the whole row is new (created_ids)
                let width = entry.columns().len();
                let mut cells = Vec::with_capacity(width);
                for column_index in 0..width {
                    let text = row_columns
                        .iter()
                        .position(|&index| index == column_index)
                        .map(|position| row[position].1.clone())
                        .unwrap_or_default();
                    cells.push(new_table_cell(
                        &text,
                        column_widths.get(column_index).and_then(Option::as_ref),
                    ));
                }
                let new_row = json!({
                    "type": "tableRow",
                    "attrs": {},
                    "content": cells,
                });
                // insertion point: right after the header row (top) or
                // after the last row (bottom) — the projection pointers
                // carry the true content-array indexes even when the table
                // holds non-row children
                let last_row_index = entry
                    .rows
                    .last()
                    .and_then(|row| pointer_path(&row.pointer))
                    .and_then(|path| path.last().copied())
                    .ok_or_else(|| UmError::internal("the projected rows vanished"))?;
                let insert_at = match position {
                    RowPosition::Top => entry
                        .rows
                        .first()
                        .and_then(|row| pointer_path(&row.pointer))
                        .and_then(|path| path.last().copied())
                        .map(|index| index + 1)
                        .unwrap_or(last_row_index + 1),
                    RowPosition::Bottom => last_row_index + 1,
                };
                let table_node = node_at(doc, &table_path);
                let children = table_node
                    .get("content")
                    .and_then(Value::as_array)
                    .ok_or_else(|| UmError::internal("the table carries a content array"))?;
                let at = insert_at.min(children.len());
                self.splice_children(doc, &table_path, at..at, std::iter::once(new_row));
                Ok(())
            }
        }
    }

    /// The text-only cell write (§8.3): the first block keeps its identity
    /// when it is a paragraph (its inline content is replaced — unknown
    /// inline nodes of the old text disappear with it), everything after
    /// the first block is removed, and a cell that does not start with a
    /// paragraph is rebuilt as one fresh paragraph. The cell node, its
    /// attrs and its ID survive — the cell lands in `changed_ids`.
    fn write_cell_text(&mut self, doc: &mut Value, cell_path: &[usize], value: &str) {
        let cell_node = node_at(doc, cell_path);
        let cell_id = node_id_of(cell_node);
        let children = cell_node
            .get("content")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let first_is_paragraph = children
            .first()
            .and_then(|block| block.get("type"))
            .and_then(Value::as_str)
            == Some("paragraph");
        let keep = usize::from(first_is_paragraph);
        // release the IDs of every removed block (the kept paragraph, when
        // kept, stays registered)
        for block in &children[keep..] {
            let mut subtree_ids = Vec::new();
            collect_ids(block, self.attrs_key, &mut subtree_ids);
            for id in subtree_ids {
                release_id(&mut self.live_ids, &id);
            }
        }
        let child_total = children.len();
        let text = value_inline_content(value);
        if first_is_paragraph {
            let text_count = child_count(&children[0]);
            let mut paragraph_path = cell_path.to_vec();
            paragraph_path.push(0);
            self.splice_children(doc, &paragraph_path, 0..text_count, text.into_iter());
            self.splice_children(doc, cell_path, 1..child_total, std::iter::empty());
        } else {
            let paragraph = json!({
                "type": "paragraph",
                "attrs": {},
                "content": text,
            });
            self.splice_children(doc, cell_path, 0..child_total, std::iter::once(paragraph));
        }
        if let Some(id) = cell_id {
            self.note_changed(&id);
        }
    }
}

/// The inline content of a text-only value: an empty string mirrors the
/// plugin's own empty-value shape (`content: []`), anything else is one
/// text node — marks are not expressible in v1.
fn value_inline_content(value: &str) -> Vec<Value> {
    if value.is_empty() {
        Vec::new()
    } else {
        vec![json!({ "type": "text", "text": value })]
    }
}

/// A fresh data cell (`tableCell`) with one paragraph carrying `text`.
fn new_table_cell(text: &str, width: Option<&Value>) -> Value {
    let attrs = width.map_or_else(|| json!({}), |width| json!({ "colwidth": width }));
    json!({
        "type": "tableCell",
        "attrs": attrs,
        "content": [{
            "type": "paragraph",
            "attrs": {},
            "content": value_inline_content(text),
        }],
    })
}

/// The content-index path behind a projection pointer (`/content/a/…` —
/// the pointers the props/tables projections emit).
fn pointer_path(pointer: &str) -> Option<Vec<usize>> {
    let tokens = crate::pointer::split(pointer).ok()?;
    let mut path = Vec::with_capacity(tokens.len() / 2);
    let mut tokens = tokens.into_iter();
    while let Some(token) = tokens.next() {
        if token != "content" {
            return None;
        }
        let index = tokens.next()?;
        path.push(index.parse().ok()?);
    }
    Some(path)
}

/// The projection pointer of a content-index path (the inverse of
/// [`pointer_path`]).
fn path_to_pointer(path: &[usize]) -> String {
    path.iter()
        .map(|index| format!("/content/{index}"))
        .collect()
}

fn node_id_of(node: &Value) -> Option<String> {
    node.get("attrs")
        .and_then(|attrs| attrs.get(crate::model::ID_ATTR))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Point a failed operation back at its position in the package: the message
/// names the index and details carry it, so the agent can locate the failing
/// entry without counting JSON members by hand.
fn annotate_failed_operation(mut err: UmError, index: usize) -> UmError {
    err.message = format!("operation {index}: {}", err.message);
    let mut details = err.details.take().unwrap_or_else(|| json!({}));
    details["operation_index"] = json!(index);
    err.details = Some(details);
    err
}

/// One addressable block created by the package: ID, pointer in the final
/// document, node type (§8.5).
#[derive(Debug, Clone)]
struct CreatedBlock {
    id: String,
    pointer: String,
    node_type: String,
}

/// The result of applying a package to one document generation: the final
/// document, the created/changed/deleted ID bookkeeping and the validation
/// verdict.
#[derive(Debug)]
struct Generation {
    doc: Value,
    operations_applied: usize,
    created: Vec<CreatedBlock>,
    changed: Vec<CreatedBlock>,
    deleted_ids: Vec<String>,
    warnings: Vec<Value>,
}

/// Apply the package to a copy of `doc_source` and validate the result:
/// assign IDs to the new addressable blocks (document order, §4.4), diff
/// the ID sets into created/deleted, then run the full applicable check
/// (structural + IDs + ProseMirror parity — §8.6 step 3, §10).
#[allow(clippy::too_many_arguments)]
fn build_generation(
    doc_source: &Value,
    package: &Package,
    rules: &IdRules,
    generator: &IdGenerator,
    addressable: &BTreeSet<String>,
    pm: &PmSchema,
    limits: &Limits,
) -> Result<Generation, UmError> {
    let attrs_key = rules.attrs_key();
    let mut doc = doc_source.clone();
    // one full walk for the initial ID snapshot: the before-set of the
    // created/deleted diff and the engine's incremental live counts
    // (SEC-4/PRF-1 — no per-operation full scans follow)
    let mut initial_ids = Vec::new();
    collect_ids(&doc, attrs_key, &mut initial_ids);
    let ids_before: BTreeSet<String> = initial_ids.iter().cloned().collect();

    let mut engine = Engine::new(
        attrs_key,
        addressable,
        counts_of(initial_ids),
        limits.max_depth,
    );
    engine.apply(&mut doc, &package.operations)?;
    let operations_applied = package.operations.len();
    if let Err(err) = refuse_title_family_loss(doc_source, &doc) {
        return Err(describe_content_failure(
            err,
            &doc,
            vec![],
            &ids_before,
            || trace_content_failure(doc_source, package, rules, addressable, pm, limits, true),
            attrs_key,
        ));
    }

    // deleted = IDs present before the package and gone after it
    // (delete ops, replaced subtrees, dropped replace_content content);
    // the after-set comes from the engine's incremental counts
    let (live_after, changed_raw) = engine.finish();
    let ids_after_ops: BTreeSet<String> = live_after.into_keys().collect();
    let deleted_ids: Vec<String> = ids_before.difference(&ids_after_ops).cloned().collect();

    // changed (§8.5): existing blocks the operations rewrote in place. A
    // block the package itself created (created by an earlier operation,
    // written by a later one) is new, not changed — only IDs of the
    // before-set qualify; blocks a later operation deleted are reported as
    // deleted, not changed.
    let changed_wanted: BTreeSet<String> = changed_raw
        .into_iter()
        .filter(|id| ids_before.contains(id))
        .collect();

    // assign IDs to the new addressable blocks, document order; a deleted
    // ID never comes back (§4.4: no intentional reuse)
    let mut used = ids_after_ops;
    used.extend(deleted_ids.iter().cloned());
    let mut created = Vec::new();
    let mut changed = Vec::new();
    assign_missing_ids(
        &mut doc,
        "",
        attrs_key,
        addressable,
        generator,
        &mut used,
        &mut created,
        &changed_wanted,
        &mut changed,
    )?;

    // full applicable validation of the RESULT (§8.6 step 3, §10): parity
    // errors map onto the operation-level registry codes
    let validation =
        validate_note_doc_with_schema(&doc, true, limits, Some(pm), Some(addressable))?;
    if !validation.valid() {
        let err = validation_refusal(&validation.errors);
        if err.code == ErrorCode::ContentNotAllowed
            && let Some(path) = pm.first_content_mismatch(&doc)
        {
            return Err(describe_content_failure(
                err,
                &doc,
                path,
                &ids_before,
                || {
                    trace_content_failure(
                        doc_source,
                        package,
                        rules,
                        addressable,
                        pm,
                        limits,
                        false,
                    )
                },
                attrs_key,
            ));
        }
        return Err(err);
    }
    let warnings = validation
        .warnings
        .iter()
        .map(diag_to_warning)
        .collect::<Vec<_>>();

    Ok(Generation {
        doc,
        operations_applied,
        created,
        changed,
        deleted_ids,
        warnings,
    })
}

fn trace_content_failure<'a>(
    doc_source: &Value,
    package: &Package,
    rules: &'a IdRules,
    addressable: &'a BTreeSet<String>,
    schema: &'a PmSchema,
    limits: &Limits,
    title_loss: bool,
) -> Option<ContentTrace<'a>> {
    let mut doc = doc_source.clone();
    let attrs_key = rules.attrs_key();
    let mut ids = Vec::new();
    collect_ids(&doc, attrs_key, &mut ids);
    let mut engine = Engine::new(attrs_key, addressable, counts_of(ids), limits.max_depth);
    engine.content_trace = Some(ContentTrace {
        schema,
        title_loss,
        operation_index: 0,
        edits: Vec::new(),
    });
    engine.apply(&mut doc, &package.operations).ok()?;
    engine.content_trace
}

fn describe_content_failure<'a>(
    mut err: UmError,
    doc: &Value,
    path: Vec<usize>,
    ids_before: &BTreeSet<String>,
    trace: impl FnOnce() -> Option<ContentTrace<'a>>,
    attrs_key: &str,
) -> UmError {
    let target = node_at(doc, &path);
    let pointer = path_to_pointer(&path);
    let node_type = target["type"].as_str().unwrap_or_default();
    let id = target["attrs"][attrs_key]
        .as_str()
        .filter(|id| ids_before.contains(*id));
    let address = match (id, path.is_empty()) {
        (Some(id), _) => format!("{node_type} block {id:?} at {pointer}"),
        (None, true) => format!("{node_type} document root"),
        (None, false) => format!("{node_type} at {pointer}"),
    };
    err.message = format!("{} (container: {address})", err.message);
    let details = err.details.get_or_insert_with(|| json!({}));
    details["target_container"] = json!({"id": id, "type": node_type, "pointer": pointer});
    if let Some(index) = trace().and_then(|trace| trace.origin(path)) {
        err = annotate_failed_operation(err, index);
    }
    err
}

/// Walk in document order; every addressable block without an ID receives
/// a generated one and joins the created list with its final pointer.
/// Nodes whose ID is in `changed_wanted` join the `changed` list with the
/// same pointer discipline (§8.5: `changed_ids` pointers live in the final
/// document) — the walk sees every node exactly once, so both lists come
/// out in document order.
#[allow(clippy::too_many_arguments)]
fn assign_missing_ids(
    node: &mut Value,
    pointer: &str,
    attrs_key: &str,
    addressable: &BTreeSet<String>,
    generator: &IdGenerator,
    used: &mut BTreeSet<String>,
    created: &mut Vec<CreatedBlock>,
    changed_wanted: &BTreeSet<String>,
    changed: &mut Vec<CreatedBlock>,
) -> Result<(), UmError> {
    if let Some(object) = node.as_object_mut() {
        let node_type = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let existing_id = object
            .get("attrs")
            .and_then(|attrs| attrs.get(attrs_key))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if addressable.contains(&node_type) && existing_id.is_none() {
            let id = generator.generate(used)?;
            match object.get_mut("attrs") {
                Some(Value::Object(_)) => {}
                Some(_) => {
                    return Err(UmError::new(
                        ErrorCode::NoteDocInvalid,
                        format!(
                            "node at {pointer} has a non-object attrs; fix the data before writing"
                        ),
                    ));
                }
                None => {
                    object.insert("attrs".to_owned(), Value::Object(Map::new()));
                }
            }
            if let Some(Value::Object(attrs)) = object.get_mut("attrs") {
                attrs.insert(attrs_key.to_owned(), Value::String(id.clone()));
            }
            created.push(CreatedBlock {
                id,
                pointer: pointer.to_owned(),
                node_type,
            });
        } else if addressable.contains(&node_type)
            && let Some(id) = existing_id
            && changed_wanted.contains(&id)
        {
            changed.push(CreatedBlock {
                id: id.clone(),
                pointer: pointer.to_owned(),
                node_type,
            });
        }
    }
    if let Some(children) = node.get_mut("content").and_then(Value::as_array_mut) {
        for (index, child) in children.iter_mut().enumerate() {
            let child_pointer = format!("{pointer}/content/{index}");
            assign_missing_ids(
                child,
                &child_pointer,
                attrs_key,
                addressable,
                generator,
                used,
                created,
                changed_wanted,
                changed,
            )?;
        }
    }
    Ok(())
}

/// The source document was title-family (first root child `noteTitle`) and
/// the result is not: the artifact's `noteTitle block*` root rule rejects
/// such a document, but pmschema only WARNS on it
/// (`root_outside_artifact_scope` → SCHEMA_FAMILY_UNCOVERED), so without
/// this gate a delete/replace of the title (or an insert_before ahead of
/// it) would commit a document the artifact refuses. Sources that are not
/// title-family keep the legacy plain-page verdict (warning only).
/// The type of the first root child, or None when the content is empty.
fn first_root_child_type(doc: &Value) -> Option<&str> {
    doc.get("content")
        .and_then(Value::as_array)
        .and_then(|children| children.first())
        .and_then(|child| child.get("type"))
        .and_then(Value::as_str)
}

fn refuse_title_family_loss(doc_source: &Value, doc: &Value) -> Result<(), UmError> {
    if first_root_child_type(doc_source) != Some("noteTitle")
        || first_root_child_type(doc) == Some("noteTitle")
    {
        return Ok(());
    }
    Err(validation_refusal(&[Diag {
        code: "CONTENT_MISMATCH",
        message:
            "the package removes the leading noteTitle: the noteDoc content rule of this artifact requires the title block first"
                .to_owned(),
    }]))
}

/// Map a parity-validation refusal onto the operation-level registry codes
/// (§10.2, §11): content shape → `CONTENT_NOT_ALLOWED`, unknown types →
/// `UNSUPPORTED_NODE_TYPE`, node shapes → `INVALID_NODE`, the rest → the
/// structural code itself. The full diagnostic list travels in `details`.
pub(crate) fn validation_refusal(diagnostics: &[Diag]) -> UmError {
    let first = diagnostics.first();
    let code = match first.map(|diag| diag.code) {
        Some("CONTENT_MISMATCH") => ErrorCode::ContentNotAllowed,
        Some("UNKNOWN_NODE_TYPE") | Some("UNKNOWN_MARK_TYPE") => ErrorCode::UnsupportedNodeType,
        Some("ATTR_REQUIRED") | Some("MARK_NOT_ALLOWED") | Some("MARK_DUPLICATE") => {
            ErrorCode::InvalidNode
        }
        Some("BLOCK_ID_MISSING") => ErrorCode::BlockIdMissing,
        Some("BLOCK_ID_DUPLICATE") => ErrorCode::BlockIdDuplicate,
        Some("BLOCK_ID_INVALID") => ErrorCode::BlockIdInvalid,
        _ => ErrorCode::NoteDocInvalid,
    };
    let diagnostics_json: Vec<Value> = diagnostics.iter().map(diag_to_warning).collect();
    UmError::new(
        code,
        format!(
            "the resulting document does not satisfy the applicable schema: {}",
            first.map(|diag| diag.message.as_str()).unwrap_or_default()
        ),
    )
    .with_hint(
        "Fix the operation package so the final document matches the schema; the source file was not modified.",
    )
    .with_details(json!({ "diagnostics": diagnostics_json }))
}

fn diag_to_warning(diag: &Diag) -> Value {
    json!({ "code": diag.code, "message": diag.message })
}

// ---------------------------------------------------------------------------
// Schema applicability for writes (§4.7 — the schema-cli policy)
// ---------------------------------------------------------------------------

/// Resolve the artifact a write runs against: explicit `--schema` or the
/// plugin runtime artifact of the target's vault. The bundled fallback is
/// never evidence that writing is allowed; a failed hash check refuses too.
pub(crate) fn resolve_schema_for_write(
    path: &Path,
    schema: Option<&Path>,
    limits: &Limits,
) -> Result<crate::schema::ResolvedSchema, UmError> {
    let start = path.parent().unwrap_or_else(|| Path::new("."));
    let resolved = resolve(schema, start, limits)?;
    if resolved.source == SchemaSource::BundledFallback {
        return Err(UmError::new(
            ErrorCode::SchemaUnavailable,
            "only the bundled fallback schema is applicable here; writing requires the plugin runtime artifact",
        )
        .with_hint(
            "Run inside the vault (the plugin runtime artifact is found next to the plugin), or pass the artifact explicitly with --schema.",
        ));
    }
    if !resolved.hash_verified {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "the schema artifact failed the hash check; writing requires a verified artifact",
        )
        .with_hint(
            "Re-open the document in Obsidian so the plugin regenerates the runtime artifact, or pass a trusted artifact explicitly with --schema.",
        ));
    }
    Ok(resolved)
}

/// Write by ID requires the guarantee only the `features.block_ids` marker
/// carries (§4.6).
fn block_ids_not_enabled(where_: &str) -> UmError {
    UmError::new(
        ErrorCode::BlockIdsNotEnabled,
        format!(
            "{where_} does not carry the features.block_ids marker; IDs are not guaranteed there"
        ),
    )
    .with_hint(
        "Run `insum migrate-ids` on the file first — it verifies and assigns IDs, then stamps the marker.",
    )
}

/// Revision guards (§8.1): the package base must equal the current
/// revision, and an `--if-match` prefix must still match it.
fn ensure_revision_match(package: &Package, current: &str, what: &str) -> Result<(), UmError> {
    if current != package.base_note_rev {
        return Err(revision_mismatch(&package.base_note_rev, current, what));
    }
    if let Some(prefix) = &package.if_match
        && !current.starts_with(prefix.as_str())
    {
        return Err(revision_mismatch(prefix, current, what));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// .um pipeline (§8.6)
// ---------------------------------------------------------------------------

/// `insum apply` on a `.um` container (§8.1, §8.6): plan (CAS + apply +
/// validate) shared by dry-run and commit; the commit takes the lock and
/// re-applies onto a changed generation while the target note itself is
/// unchanged (bounded by UM_MAX_COMMIT_RETRIES, then `WRITE_CONFLICT`).
pub fn apply_um(
    path: &Path,
    package_bytes: &[u8],
    if_match: Option<&str>,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    // §9.3: a symlink or non-regular source is refused before any work —
    // dry-run and commit refuse alike (plan == commit)
    ensure_writable_source(path)?;
    let resolved = resolve_schema_for_write(path, schema, limits)?;
    let pm = PmSchema::build(&resolved.artifact)?;
    let addressable = addressable_types(&resolved.artifact);
    let rules = IdRules::from_artifact(&resolved.artifact)?;
    let generator = IdGenerator::new(rules.clone());
    let package = parse_package(package_bytes, limits, true, if_match)?;
    let note_id = package
        .note_id
        .clone()
        .expect("parse_package required it for .um");

    // plan phase (pre-lock): open, CAS, apply, validate
    let mut container = after_source_check(path, UmContainer::open(path, limits))?;
    let file_rev_plan = container.file_rev()?;
    let descriptor = container.find_note(&note_id)?.clone();
    if !descriptor.block_ids_enabled() {
        return Err(block_ids_not_enabled(&format!("note {note_id:?}")));
    }
    let parsed = container.read_note_with_rev(&descriptor, limits)?;
    ensure_revision_match(&package, &parsed.note_rev, &format!("note {note_id:?}"))?;
    let plan = build_generation(
        &parsed.note.doc,
        &package,
        &rules,
        &generator,
        &addressable,
        &pm,
        limits,
    )?;

    // plan == commit (R3COR-1): the lock sidecar is named after the target,
    // so a run that would take the lock refuses here with the error the
    // lock phase would produce
    check_sidecar_name_fits(path)?;

    if dry_run {
        return Ok(dry_run_response(
            path,
            Some(note_id.as_str()),
            &plan,
            limits,
        ));
    }

    let lock = acquire_write_lock(path, "apply", &LockConfig::defaults())?;
    let outcome = commit_um_locked(
        path,
        &descriptor,
        &package,
        &plan,
        file_rev_plan,
        &rules,
        &generator,
        &addressable,
        &pm,
        limits,
    );
    match outcome {
        Ok(value) => {
            // best-effort: a release failure must not turn the already
            // successful write into an IO_ERROR; stale recovery covers a
            // leftover sidecar
            let _ = lock.release();
            Ok(value)
        }
        Err(err) => {
            let _ = lock.release();
            Err(err)
        }
    }
}

/// Lock-held commit of a `.um` apply: revision recheck with bounded
/// re-application (§8.6 steps 5–8), raw-copy rebuild, staged validation,
/// pre-replace verification, atomic rename (§9.3).
#[allow(clippy::too_many_arguments)]
fn commit_um_locked(
    path: &Path,
    descriptor: &crate::model::NoteDescriptor,
    package: &Package,
    plan: &Generation,
    file_rev_plan: String,
    rules: &IdRules,
    generator: &IdGenerator,
    addressable: &BTreeSet<String>,
    pm: &PmSchema,
    limits: &Limits,
) -> Result<Value, UmError> {
    let mut attempts: usize = 0;
    let mut file_rev_snapshot = file_rev_plan;
    let mut owned: Option<Generation> = None;
    loop {
        // fresh generation under the lock (M-1 discipline: everything below
        // reads from THIS open)
        let mut container = after_source_check(path, UmContainer::open(path, limits))?;
        let file_rev_now = container.file_rev()?;
        if file_rev_now != file_rev_snapshot {
            // §8.6 steps 7–8: the file moved on — re-apply onto the fresh
            // generation only while the TARGET note is unchanged; otherwise
            // the package base is stale and the CAS must fail
            attempts += 1;
            if attempts > limits.max_commit_retries {
                // WHY: `attempts` counts observed changes; the last one never
                // produced a re-apply, so the report must not overstate by one
                let re_applications = attempts.saturating_sub(1);
                return Err(UmError::new(
                    ErrorCode::WriteConflict,
                    format!(
                        "the file kept changing under the commit ({} re-applications, UM_MAX_COMMIT_RETRIES={})",
                        re_applications, limits.max_commit_retries
                    ),
                )
                .with_hint(
                    "Retry once the concurrent writer has finished; the package base_note_rev is still valid if the note itself did not change.",
                )
                .with_details(json!({
                    "expected_file_rev": file_rev_snapshot,
                    "actual_file_rev": file_rev_now,
                    "re_applications": re_applications,
                })));
            }
            let fresh_descriptor = match container.find_note_by_path(&descriptor.path) {
                Ok(fresh) => fresh.clone(),
                // WHY: a note missing from the fresh manifest is a competitor's
                // move/delete of the TARGET — a stale package base (§8.6 step 7,
                // exit 7), not a lookup failure; genuine IO/torn errors from the
                // open/read calls above stay transparent
                Err(err) if err.code == ErrorCode::Internal => {
                    return Err(revision_mismatch(
                        &package.base_note_rev,
                        "<absent>",
                        "the target note",
                    ));
                }
                Err(err) => return Err(err),
            };
            let fresh = container.read_note_with_rev(&fresh_descriptor, limits)?;
            if fresh.note_rev != package.base_note_rev {
                return Err(revision_mismatch(
                    &package.base_note_rev,
                    &fresh.note_rev,
                    &format!("note {:?}", descriptor.id),
                ));
            }
            let rebuilt = build_generation(
                &fresh.note.doc,
                package,
                rules,
                generator,
                addressable,
                pm,
                limits,
            )?;
            owned = Some(rebuilt);
            file_rev_snapshot = file_rev_now;
            continue;
        }
        let current: &Generation = owned.as_ref().unwrap_or(plan);

        // the generation matches the plan: rebuild + stage + validate + replace
        let mut replacements = HashMap::new();
        replacements.insert(descriptor.path.clone(), payload_bytes(&current.doc)?);
        let (staged, file) = StagedFile::create(path)?;
        // the whole-file revision arrives from the tee-hash of the streaming
        // write (PRF-3) — no second full pass over the staged file
        let new_file_rev = rewrite_um_entries(&mut container, &replacements, file)?;

        // §12: the result passes validation BEFORE the rename — over the
        // exact staged bytes; they also yield the post-write note revision
        let new_note_rev = validate_staged_um(
            staged.path(),
            descriptor.path.as_str(),
            rules.attrs_key(),
            current,
            addressable,
            pm,
            limits,
        )?;
        let mode = match pre_replace_verification(path, &file_rev_snapshot, "the file") {
            // §8.6 steps 7–8 in the commit window: the file moved on AFTER the
            // loop-top recheck, but the TARGET note may be unchanged — re-enter
            // the CAS loop (the attempt counter bounds it; exhaustion reports
            // WRITE_CONFLICT). A .note never takes this path: any file change
            // there IS a target change (commit_note_locked keeps the mismatch).
            Err(err) if err.code == ErrorCode::NoteRevisionMismatch => continue,
            result => result?,
        };
        staged.commit_to(path, mode)?;

        return Ok(commit_response(
            path,
            Some(descriptor.id.as_str()),
            current,
            &package.base_note_rev,
            &new_note_rev,
            &file_rev_snapshot,
            &new_file_rev,
            limits,
        ));
    }
}

/// Validate the staged container (§12): the target payload passes the full
/// applicable check, and every created ID resolves at its planned pointer
/// with its planned type (the working copy and the staged bytes are the
/// same document). Returns the post-write `note_rev` of the staged note.
fn validate_staged_um(
    staged_path: &Path,
    payload_path: &str,
    attrs_key: &str,
    plan: &Generation,
    addressable: &BTreeSet<String>,
    pm: &PmSchema,
    limits: &Limits,
) -> Result<String, UmError> {
    let mut container = UmContainer::open(staged_path, limits)?;
    let staged_descriptor = container.find_note_by_path(payload_path)?.clone();
    let parsed = container.read_note_with_rev(&staged_descriptor, limits)?;
    let validation =
        validate_note_doc_with_schema(&parsed.note.doc, true, limits, Some(pm), Some(addressable))?;
    if !validation.valid() {
        return Err(validation_refusal(&validation.errors));
    }
    for created in &plan.created {
        let node = crate::pointer::resolve(&parsed.note.doc, &created.pointer)
            .ok()
            .cloned();
        let Some(node) = node else {
            return Err(UmError::internal(format!(
                "created block {} is missing at {} in the staged document",
                created.id, created.pointer
            )));
        };
        let staged_id = node
            .get("attrs")
            .and_then(|attrs| attrs.get(attrs_key))
            .and_then(Value::as_str);
        let staged_type = node.get("type").and_then(Value::as_str).unwrap_or("");
        if staged_id != Some(created.id.as_str()) || staged_type != created.node_type {
            return Err(UmError::internal(format!(
                "created block mismatch at {}: staged {:?}/{staged_type} != planned {}/{}",
                created.pointer,
                staged_id.unwrap_or("<none>"),
                created.id,
                created.node_type
            )));
        }
    }
    Ok(parsed.note_rev)
}

// ---------------------------------------------------------------------------
// .note pipeline
// ---------------------------------------------------------------------------

/// `insum apply` on a `.note` document. For `.note` the note revision and
/// the file revision are the same digest (the whole file), so the CAS and
/// the commit recheck collapse into one guard: any change of the file after
/// the plan is a target change (`NOTE_REVISION_MISMATCH`).
pub fn apply_note_file(
    path: &Path,
    package_bytes: &[u8],
    if_match: Option<&str>,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    ensure_writable_source(path)?;
    let resolved = resolve_schema_for_write(path, schema, limits)?;
    let pm = PmSchema::build(&resolved.artifact)?;
    let addressable = addressable_types(&resolved.artifact);
    let rules = IdRules::from_artifact(&resolved.artifact)?;
    let generator = IdGenerator::new(rules.clone());
    let package = parse_package(package_bytes, limits, false, if_match)?;

    // plan phase (pre-lock): open, CAS, apply, validate
    let (note_file, raw) = after_source_check(path, NoteFile::open_with_raw(path, limits, true))?;
    let marked = note_file
        .note
        .features
        .as_ref()
        .and_then(|f| f.get("block_ids"))
        .and_then(Value::as_u64)
        == Some(1);
    if !marked {
        return Err(block_ids_not_enabled("the .note file"));
    }
    ensure_revision_match(&package, &note_file.note_rev, "the .note file")?;
    let plan = build_generation(
        &note_file.note.doc,
        &package,
        &rules,
        &generator,
        &addressable,
        &pm,
        limits,
    )?;
    // plan == commit (D-4 discipline of migrate): the envelope is built and
    // shape-checked exactly as the commit builds it (unknown fields
    // preserved, `features`/`schema` object shape refused with the same
    // code), and — D-SEC-1 — its serialized size IS the staged size the
    // commit produces, so an oversized result refuses HERE: before the
    // dry-run answers green and before the lock is taken. The commit-only
    // refusal after the staged write was a plan != commit hole (SEC-2 side
    // effect). WHY the second bounded parse of the same bytes: an estimate
    // over the preserved unknown fields can only under-count; the CAS gate
    // makes this raw the bytes the commit re-reads, so the measurement is
    // exact.
    let committed =
        committed_note_envelope(&raw, note_file.note.envelope, plan.doc.clone(), limits)?;
    let committed_bytes = serde_json::to_vec(&committed)
        .map_err(|err| UmError::internal(format!("envelope does not serialize: {err}")))?;
    if committed_bytes.len() > limits.max_entry_bytes {
        // the same verdict the commit's staged re-read produces
        // (`container::read_bounded`), now on the plan
        return Err(limit_exceeded(format!(
            "{} exceeds UM_MAX_ENTRY_BYTES ({} bytes)",
            path.display(),
            limits.max_entry_bytes
        )));
    }

    check_sidecar_name_fits(path)?;

    if dry_run {
        return Ok(dry_run_response(path, None, &plan, limits));
    }

    let lock = acquire_write_lock(path, "apply", &LockConfig::defaults())?;
    let outcome = commit_note_locked(
        path,
        &note_file.note_rev,
        note_file.note.envelope,
        &plan,
        limits,
    );
    match outcome {
        Ok(value) => {
            let _ = lock.release();
            Ok(value)
        }
        Err(err) => {
            let _ = lock.release();
            Err(err)
        }
    }
}

/// The committed `.note` envelope: the fresh raw payload is parsed and its
/// unknown top-level fields are preserved as values (§12 — anything that
/// cannot be preserved must abort the write, not be dropped silently), the
/// known fields are re-stamped and `document` is swapped for `doc`.
/// Shared by the commit and the plan-phase size gate (D-SEC-1) so the two
/// cannot drift: the plan measures exactly the bytes the commit writes —
/// the CAS gate makes the plan-phase and commit-phase raw payloads
/// byte-identical, so both calls build the same value.
fn committed_note_envelope(
    raw: &[u8],
    already_envelope: bool,
    doc: Value,
    limits: &Limits,
) -> Result<Value, UmError> {
    let mut envelope: Value = if already_envelope {
        let text = String::from_utf8(raw.to_vec())
            .map_err(|err| UmError::internal(format!("envelope is not UTF-8: {err}")))?;
        crate::container::parse_json_limited(&text, limits.max_depth, ErrorCode::NoteJsonInvalid)?
    } else {
        json!({})
    };
    {
        let map = envelope
            .as_object_mut()
            .ok_or_else(|| UmError::internal("envelope root must be an object"))?;
        map.insert("format".to_owned(), json!("inscriptum-note"));
        map.insert("version".to_owned(), json!(1));
        match map.get_mut("features") {
            Some(Value::Object(features)) => {
                features.insert("block_ids".to_owned(), json!(1));
            }
            _ => return Err(envelope_field_shape_error("features")),
        }
        match map.get_mut("schema") {
            Some(Value::Object(_)) => {}
            _ => return Err(envelope_field_shape_error("schema")),
        }
        map.insert("document".to_owned(), doc);
    }
    Ok(envelope)
}

/// Lock-held commit of a `.note` apply: the fresh read must match the plan
/// generation (same digest — for `.note` any file change is a target
/// change), the envelope is rebuilt from the fresh raw bytes with unknown
/// fields preserved (§12), staged, atomically replaced.
fn commit_note_locked(
    path: &Path,
    expected_rev: &str,
    already_envelope: bool,
    plan: &Generation,
    limits: &Limits,
) -> Result<Value, UmError> {
    // PRF-4: the fresh bytes are read and hashed without a NoteFile parse.
    // The CAS gate below makes any byte change a refusal, so bytes that
    // pass it are exactly the planned generation the plan phase already
    // validated through NoteFile — one bounded parse of them (below) is
    // enough, the second full parse of the same bytes is gone.
    let (fresh_raw, fresh_rev) = NoteFile::read_raw_with_rev(path, limits)?;
    if fresh_rev != expected_rev {
        return Err(revision_mismatch(
            expected_rev,
            &fresh_rev,
            "the .note file",
        ));
    }
    let envelope = committed_note_envelope(&fresh_raw, already_envelope, plan.doc.clone(), limits)?;
    let new_bytes = serde_json::to_vec(&envelope)
        .map_err(|err| UmError::internal(format!("envelope does not serialize: {err}")))?;

    let (staged, mut file) = StagedFile::create(path)?;
    std::io::Write::write_all(&mut file, &new_bytes).map_err(|err| {
        UmError::new(
            ErrorCode::IoError,
            format!("cannot write the staged file: {err}"),
        )
    })?;
    file.sync_all().map_err(|err| {
        UmError::new(
            ErrorCode::IoError,
            format!("cannot sync the staged file: {err}"),
        )
    })?;
    drop(file);

    // CONTRACT (§12): the result passes validation BEFORE the replace — the
    // staged bytes are re-read through the bounded reader so an oversized or
    // unparseable serialized result refuses before it can become the target
    // (parity with validate_staged_um on the .um path)
    NoteFile::open(staged.path(), limits, false)?;
    let mode = pre_replace_verification(path, expected_rev, "the .note file")?;
    staged.commit_to(path, mode)?;

    // for a .note the whole file IS the note: the post-write note revision
    // is the hash of the final bytes
    let new_rev = note_rev_for_file_bytes(&new_bytes);
    Ok(commit_response(
        path,
        None,
        plan,
        expected_rev,
        &new_rev,
        expected_rev,
        &new_rev,
        limits,
    ))
}

fn envelope_field_shape_error(field: &str) -> UmError {
    UmError::new(
        ErrorCode::NoteDocInvalid,
        format!("the envelope {field} field is not an object; fix the data before writing"),
    )
    // D-CON-9: without a route out of the envelope-shape refusal, the agent
    // has nothing to do with the verdict — the plugin owns the envelope.
    .with_hint(
        "Re-open the document in the editor so the plugin re-stamps the envelope, or fix the file by hand; nothing was written.",
    )
}

// ---------------------------------------------------------------------------
// Response shapes (§8.5) with the output budget (§5.5, §6.5)
// ---------------------------------------------------------------------------

/// Dry-run response: the package validated against the current state, no
/// file effect, no promised final IDs (§8.5). `would_change_count` counts
/// the existing blocks the state operations would rewrite in place — their
/// IDs already exist, but the enumeration belongs to the commit answer.
fn dry_run_response(
    path: &Path,
    note_id: Option<&str>,
    plan: &Generation,
    limits: &Limits,
) -> Value {
    let response = json!({
        "api_version": 1,
        "applied": false,
        "dry_run": true,
        "path": path.display().to_string(),
        "note_id": note_id.map(|id| Value::String(id.to_owned())).unwrap_or(Value::Null),
        "operations_validated": plan.operations_applied,
        "would_create_count": plan.created.len(),
        "would_change_count": plan.changed.len(),
        "would_delete_ids": plan
            .deleted_ids
            .iter()
            .map(|id| Value::String(id.clone()))
            .collect::<Vec<_>>(),
        "warnings": plan.warnings,
    });
    budget_response(response, plan, limits, true)
}

/// Commit response (§8.5): revisions before/after, applied count, the full
/// created/changed/deleted bookkeeping and the parity warnings.
#[allow(clippy::too_many_arguments)]
fn commit_response(
    path: &Path,
    note_id: Option<&str>,
    plan: &Generation,
    old_note_rev: &str,
    new_note_rev: &str,
    old_file_rev: &str,
    new_file_rev: &str,
    limits: &Limits,
) -> Value {
    let response = json!({
        "api_version": 1,
        "applied": true,
        "dry_run": false,
        "path": path.display().to_string(),
        "note_id": note_id.map(|id| Value::String(id.to_owned())).unwrap_or(Value::Null),
        "old_note_rev": old_note_rev,
        "new_note_rev": new_note_rev,
        "old_file_rev": old_file_rev,
        "new_file_rev": new_file_rev,
        "operations_applied": plan.operations_applied,
        "created_ids": plan
            .created
            .iter()
            .map(|block| {
                json!({
                    "id": block.id,
                    "pointer": block.pointer,
                    "type": block.node_type,
                })
            })
            .collect::<Vec<_>>(),
        "changed_ids": plan
            .changed
            .iter()
            .map(|block| {
                json!({
                    "id": block.id,
                    "pointer": block.pointer,
                    "type": block.node_type,
                })
            })
            .collect::<Vec<_>>(),
        "deleted_ids": plan
            .deleted_ids
            .iter()
            .map(|id| Value::String(id.clone()))
            .collect::<Vec<_>>(),
        "warnings": plan.warnings,
    });
    budget_response(response, plan, limits, false)
}

/// The OUTPUT_BUDGET warning of a truncated ID list. One source for the
/// real warning and for the envelope skeleton the budget measures over —
/// the two cannot drift apart (D-1, same discipline as migrate's).
/// Mode-aware (D-COR-2, migrate's D-2): on a dry-run nothing was applied,
/// so the committed "the operation itself covered every operation" clause
/// would be a lie — the dry-run names the plan instead. A dry-run also
/// never enumerates created blocks (§8.5: final IDs are not promised, only
/// `would_create_count`/`would_change_count` are sent), so its text carries
/// the created/changed COUNTS — kept/total pairs would read as if created
/// or changed lists had been truncated.
fn id_list_budget_warning(
    created_returned: usize,
    created_total: usize,
    changed_returned: usize,
    changed_total: usize,
    deleted_returned: usize,
    deleted_total: usize,
    dry_run: bool,
) -> Value {
    let message = if dry_run {
        format!(
            "the plan holds {created_total} created blocks, {changed_total} changed blocks (counted, not enumerated) and {deleted_returned}/{deleted_total} deleted ids to fit the output budget; the dry-run applied nothing — re-run without --dry-run to cover every operation, or raise UM_MAX_OUTPUT_BYTES to enumerate the plan"
        )
    } else {
        format!(
            "the id lists hold {created_returned}/{created_total} created, {changed_returned}/{changed_total} changed and {deleted_returned}/{deleted_total} deleted entries to fit the output budget; the operation itself covered every operation — re-read the note with `insum tree` to enumerate the final IDs"
        )
    };
    json!({
        "code": "OUTPUT_BUDGET",
        "message": message,
    })
}

/// The OUTPUT_BUDGET warning of a truncated warnings list (COR-4). One
/// source for the real warning and for the envelope skeleton (D-1).
/// Mode-aware (D-COR-2): the dry-run variant never claims coverage.
fn warnings_budget_warning(
    warnings_returned: usize,
    warnings_total: usize,
    dry_run: bool,
) -> Value {
    let route = if dry_run {
        "the dry-run applied nothing — re-run without --dry-run or run `insum validate` to enumerate the remaining diagnostics"
    } else {
        "the operation itself covered every operation — run `insum validate` on the note to enumerate the remaining diagnostics"
    };
    json!({
        "code": "OUTPUT_BUDGET",
        "message": format!(
            "the warnings hold {warnings_returned}/{warnings_total} entries to fit the output budget; {route}",
        ),
    })
}

/// Fit the response into the output budget (§5.5, §6.5): the ID lists and
/// the parity warnings are truncated with explicit totals and OUTPUT_BUDGET
/// warnings — never silently. The write itself always covered every
/// operation.
fn budget_response(
    mut response: Value,
    plan: &Generation,
    limits: &Limits,
    dry_run: bool,
) -> Value {
    let mut budget = crate::budget::OutputBudget::new(
        limits.output_bytes(None),
        envelope_overhead(
            Path::new(response["path"].as_str().unwrap_or(".")),
            response.get("note_id").and_then(Value::as_str),
        ),
    );

    let created_json: Vec<Value> = plan
        .created
        .iter()
        .map(|block| {
            json!({
                "id": block.id,
                "pointer": block.pointer,
                "type": block.node_type,
            })
        })
        .collect();
    let changed_json: Vec<Value> = plan
        .changed
        .iter()
        .map(|block| {
            json!({
                "id": block.id,
                "pointer": block.pointer,
                "type": block.node_type,
            })
        })
        .collect();
    let deleted_json: Vec<Value> = plan
        .deleted_ids
        .iter()
        .map(|id| Value::String(id.clone()))
        .collect();

    let created_dropped: usize = if dry_run {
        // a dry-run carries only the count (§8.5: final IDs are not promised)
        0
    } else {
        let (kept, dropped) = budget.fit(&created_json);
        response["created_ids"] = Value::Array(kept);
        dropped
    };
    let changed_dropped: usize = if dry_run {
        // a dry-run carries only the count — same discipline as created
        0
    } else {
        let (kept, dropped) = budget.fit(&changed_json);
        response["changed_ids"] = Value::Array(kept);
        dropped
    };
    let deleted_dropped = {
        let list_name = if dry_run {
            "would_delete_ids"
        } else {
            "deleted_ids"
        };
        let (kept, dropped) = budget.fit(&deleted_json);
        response[list_name] = Value::Array(kept);
        dropped
    };

    // COR-4: the parity warnings share the budget — one SCHEMA_ATTR_UNKNOWN
    // per node can carry hundreds of entries, and a warnings array inserted
    // whole would overflow UM_MAX_OUTPUT_BYTES without any marker. They fit
    // into what the ID lists left, under the ID lists' own discipline:
    // explicit `warnings_total` + an OUTPUT_BUDGET warning (§6.5).
    let warnings_json = response
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let (kept_warnings, warnings_dropped) = budget.fit(&warnings_json);
    response["warnings"] = Value::Array(kept_warnings);

    let truncated =
        created_dropped > 0 || changed_dropped > 0 || deleted_dropped > 0 || warnings_dropped > 0;
    if truncated {
        response["truncated"] = json!(true);
        if created_dropped > 0 {
            response["created_ids_total"] = json!(plan.created.len());
        }
        if changed_dropped > 0 {
            response["changed_ids_total"] = json!(plan.changed.len());
        }
        if deleted_dropped > 0 {
            response["deleted_ids_total"] = json!(plan.deleted_ids.len());
        }
        if warnings_dropped > 0 {
            response["warnings_total"] = json!(warnings_json.len());
        }
        if created_dropped > 0 || changed_dropped > 0 || deleted_dropped > 0 {
            crate::budget::push_warning(
                &mut response,
                id_list_budget_warning(
                    created_json.len() - created_dropped,
                    created_json.len(),
                    changed_json.len() - changed_dropped,
                    changed_json.len(),
                    deleted_json.len() - deleted_dropped,
                    deleted_json.len(),
                    dry_run,
                ),
            );
        }
        if warnings_dropped > 0 {
            crate::budget::push_warning(
                &mut response,
                warnings_budget_warning(
                    warnings_json.len() - warnings_dropped,
                    warnings_json.len(),
                    dry_run,
                ),
            );
        }
    }
    response
}

/// Response envelope overhead measured over the union of both response
/// shapes (committed + dry-run fields, truncated, both ID-list totals, the
/// warnings total and BOTH OUTPUT_BUDGET texts) — the budget must hold for
/// whichever shape is finally emitted (§6.5, same discipline as migrate's
/// D-1). The warning texts embedded here are the committed variants: they
/// are the single source the real texts of both modes measure against. The
/// slack below covers what the skeleton itself cannot: the delta of the
/// longer dry-run id-list wording (D-COR-2), the digit-width growth of the
/// real counts (D-SEC-2), and the oversized-first-entry allowance of the
/// fitted warnings — when the parity warnings truncate, `budget::fit` keeps
/// their first entry even above the cap so the response names what it did.
fn envelope_overhead(path: &Path, note_id: Option<&str>) -> usize {
    let skeleton = json!({
        "api_version": 1,
        "applied": true,
        "dry_run": false,
        "path": path.display().to_string(),
        "note_id": note_id.map(|id| Value::String(id.to_owned())).unwrap_or(Value::Null),
        "old_note_rev": format!("sha256:{}", "0".repeat(64)),
        "new_note_rev": format!("sha256:{}", "0".repeat(64)),
        "old_file_rev": format!("sha256:{}", "0".repeat(64)),
        "new_file_rev": format!("sha256:{}", "0".repeat(64)),
        "operations_applied": 0,
        "created_ids": [],
        "created_ids_total": 0,
        "changed_ids": [],
        "changed_ids_total": 0,
        "deleted_ids": [],
        "deleted_ids_total": 0,
        "operations_validated": 0,
        "would_create_count": 0,
        "would_change_count": 0,
        "would_delete_ids": [],
        "truncated": true,
        "warnings_total": 0,
        "warnings": [
            id_list_budget_warning(0, 0, 0, 0, 0, 0, false),
            warnings_budget_warning(0, 0, false),
        ],
    });
    // TRAP (D-SEC-2): the slack must cover the digit-width growth of the
    // real counts against the skeleton's zeros. Six-digit totals widen the
    // three `*_total` fields AND the kept/total pairs inside BOTH warning
    // texts — together ~48-64 bytes when the returned counts are six-digit
    // too; the former 16-byte slack did not hold that and let such a
    // response exceed UM_MAX_OUTPUT_BYTES by a few bytes. The production-
    // width revision test (sha256 + 64 hex, the width measured here) then
    // exposed a second term the skeleton cannot model: when the parity
    // warnings truncate, their FIRST entry is kept even above the cap
    // (budget::fit's documented oversized-first-entry exception), landing
    // the ledger up to one warning (~200B) over. 96 covered only the growth
    // term and ran ~66 bytes short in that corner; 192 holds both terms.
    serde_json::to_string(&skeleton).map_or(1024, |s| s.len() + 192)
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn usage(message: impl Into<String>) -> UmError {
    UmError::new(ErrorCode::Usage, message)
        .with_hint("Run `insum apply --help` for the package format.")
}

fn invalid_operation(message: impl Into<String>) -> UmError {
    UmError::new(ErrorCode::InvalidOperation, message).with_hint(
        "Check the operation against the package format (`insum apply --help`): replace, delete, insert_before, insert_after, append_child, set_attrs, replace_content.",
    )
}

fn invalid_node(message: impl Into<String>) -> UmError {
    UmError::new(ErrorCode::InvalidNode, message).with_hint(
        "Copy the node shape from `insum schema --type <node>` or a neighboring block of the same type; the source file was not modified.",
    )
}

fn limit_exceeded(message: String) -> UmError {
    UmError::new(ErrorCode::LimitExceeded, message)
}

fn is_full_rev(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Normalize `--if-match`: "sha256:" + at least 16 hex characters,
/// lowercased (revisions are emitted lowercase; the prefix match is
/// case-insensitive for the agent's convenience and deterministic).
fn normalized_prefix(value: &str) -> Result<String, UmError> {
    let Some(hex) = value.strip_prefix("sha256:") else {
        return Err(usage(
            "--if-match must look like sha256:<hex> with at least 16 hex characters",
        ));
    };
    if hex.len() < 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(usage(
            "--if-match must carry at least 16 hex characters after sha256:",
        ));
    }
    Ok(format!("sha256:{}", hex.to_ascii_lowercase()))
}

// ---------------------------------------------------------------------------
// Race-style criteria (38–40) as in-process tests: the black-box CLI cannot
// mutate the file between the plan and the commit.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::LazyLock;

    #[test]
    fn append_child_rejects_id_instead_of_silently_targeting_root() {
        let err = parse_operation(&json!({"op":"append_child", "id":"list000001", "nodes":[]}))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidOperation);
        assert!(err.hint.unwrap().contains("parent_id"));
    }

    #[test]
    fn replaced_subtree_rejects_nested_bare_text_field() {
        let err = parse_operation(&json!({
            "op":"replace", "id":"list000001", "node": {
                "type":"bulletList", "content": [{"type":"listItem", "content":[
                    {"type":"paragraph", "text":"lost"}
                ]}]
            }
        }))
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidNode);
        assert_eq!(
            err.details.unwrap()["node_pointer"],
            "/node/content/0/content/0"
        );
    }

    /// Live-ID occurrence counts for [`Engine::new`], from one walk over
    /// the working copy.
    fn id_counts(doc: &Value, attrs_key: &str) -> HashMap<String, usize> {
        let mut ids = Vec::new();
        collect_ids(doc, attrs_key, &mut ids);
        counts_of(ids)
    }

    /// Self-hashed test artifact (same vocabulary as the CLI contract tests).
    static TEST_ARTIFACT: LazyLock<Value> = LazyLock::new(|| {
        let mut raw = serde_json::json!({
            "schema_id": "inscriptum",
            "schema_version": 1,
            "schema_hash": "",
            "top_node": "noteDoc",
            "validation_capability": "partial",
            "id_rules": {
                "attrs_key": "id",
                "pattern": "^[a-z0-9]{8,12}$",
                "recommended_length": 10
            },
            "nodes": {
                "noteDoc": {"content": "noteTitle block*", "groups": [], "attrs": {},
                            "marks": [], "addressable": false, "inline_content": false,
                            "searchable": false},
                "noteTitle": {"content": "inline*", "groups": ["block"],
                              "attrs": {"id": {"default": null}}, "marks": [],
                              "addressable": true, "inline_content": true, "searchable": true},
                "paragraph": {"content": "inline*", "groups": ["block"],
                              "attrs": {"id": {"default": null}}, "marks": [],
                              "addressable": true, "inline_content": true, "searchable": true},
                "heading": {"content": "inline*", "groups": ["block"],
                            "attrs": {"id": {"default": null}, "level": {"default": 2}},
                            "marks": [], "addressable": true, "inline_content": true,
                            "searchable": true},
                "blockquote": {"content": "hardBreak+", "groups": ["block"],
                                "attrs": {"id": {"default": null}}, "marks": [],
                                "addressable": true, "inline_content": false,
                                "searchable": false},
                "hardBreak": {"content": null, "groups": ["inline"], "attrs": {},
                               "marks": [], "addressable": false,
                               "inline_content": true, "searchable": false},
                "text": {"content": null, "groups": ["inline"], "attrs": {},
                         "marks": [], "addressable": false, "inline_content": true,
                         "searchable": false}
            },
            "marks": {}
        });
        raw["schema_hash"] = json!(crate::schema::compute_hash(&raw));
        raw
    });

    struct Harness {
        /// holds the temp directory alive for `path`
        _dir: tempfile::TempDir,
        path: PathBuf,
        note1: String,
        note2: String,
        pm: PmSchema,
        addressable: BTreeSet<String>,
        rules: IdRules,
        generator: IdGenerator,
    }

    impl Harness {
        fn new() -> Self {
            let artifact = crate::schema::SchemaArtifact::parse(TEST_ARTIFACT.clone()).unwrap();
            let pm = PmSchema::build(&artifact).unwrap();
            let addressable = addressable_types(&artifact);
            let rules = IdRules::from_artifact(&artifact).unwrap();
            let generator = IdGenerator::new(rules.clone());
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("race.um");
            let doc1 = serde_json::json!({
                "type": "noteDoc",
                "content": [
                    {"type": "noteTitle", "attrs": {"id": "t1tl2e3h4e"}, "content": [{"type": "text", "text": "Alpha"}]},
                    {"type": "paragraph", "attrs": {"id": "para1a2b3c"}, "content": [{"type": "text", "text": "one"}]},
                    {"type": "paragraph", "attrs": {"id": "para4d5e6f"}, "content": [{"type": "text", "text": "two"}]}
                ]
            });
            let doc2 = serde_json::json!({
                "type": "noteDoc",
                "content": [
                    {"type": "paragraph", "attrs": {"id": "other9para"}, "content": [{"type": "text", "text": "other"}]}
                ]
            });
            insum_test_utils::write_um(
                &path,
                &[
                    insum_test_utils::FixtureNote::title_page(
                        "01RACENOTE000000000000000A",
                        "Alpha",
                        "first",
                        &doc1["content"].as_array().unwrap()[1..],
                    ),
                    insum_test_utils::FixtureNote::plain_page(
                        "01RACENOTE000000000000000B",
                        "Beta",
                        &[doc2["content"][0].clone()],
                    ),
                ],
            )
            .unwrap();
            Self {
                _dir: dir,
                path,
                note1: "01RACENOTE000000000000000A".to_owned(),
                note2: "01RACENOTE000000000000000B".to_owned(),
                pm,
                addressable,
                rules,
                generator,
            }
        }

        fn limits(&self) -> Limits {
            Limits::defaults()
        }

        /// Plan an append onto note1 from the CURRENT file state; returns the
        /// package, the plan and the pre-lock file revision.
        fn plan_append(&self, limits: &Limits) -> (Package, Generation, String) {
            let mut container = UmContainer::open(&self.path, limits).unwrap();
            let file_rev = container.file_rev().unwrap();
            let descriptor = container.find_note(&self.note1).unwrap().clone();
            let parsed = container.read_note_with_rev(&descriptor, limits).unwrap();
            let package = Package {
                note_id: Some(self.note1.clone()),
                base_note_rev: parsed.note_rev.clone(),
                if_match: None,
                operations: vec![Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {},
                        "content": [{"type": "text", "text": "raced in"}]
                    })],
                }],
            };
            let plan = build_generation(
                &parsed.note.doc,
                &package,
                &self.rules,
                &self.generator,
                &self.addressable,
                &self.pm,
                limits,
            )
            .unwrap();
            (package, plan, file_rev)
        }

        /// Overwrite note2's payload in the archive (a non-cooperative
        /// concurrent writer touching ANOTHER note).
        fn mutate_other_note(&self) {
            let limits = self.limits();
            let mut container = UmContainer::open(&self.path, &limits).unwrap();
            let descriptor = container.find_note(&self.note2).unwrap().clone();
            let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
            let mut doc = parsed.note.doc;
            doc["content"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "type": "paragraph",
                    "attrs": {"id": "racedinote"},
                    "content": [{"type": "text", "text": "concurrent"}]
                }));
            let bytes = serde_json::to_vec(&doc).unwrap();
            self.patch_entry(&descriptor.path, &bytes);
        }

        fn mutate_target_note(&self) {
            let limits = self.limits();
            let mut container = UmContainer::open(&self.path, &limits).unwrap();
            let descriptor = container.find_note(&self.note1).unwrap().clone();
            let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
            let mut doc = parsed.note.doc;
            doc["content"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "type": "paragraph",
                    "attrs": {"id": "racedinp01"},
                    "content": [{"type": "text", "text": "target raced"}]
                }));
            let bytes = serde_json::to_vec(&doc).unwrap();
            self.patch_entry(&descriptor.path, &bytes);
        }

        fn patch_entry(&self, name: &str, bytes: &[u8]) {
            let mut archive = zip::ZipArchive::new(fs::File::open(&self.path).unwrap()).unwrap();
            let buffer = std::io::Cursor::new(Vec::new());
            let mut writer = zip::ZipWriter::new(buffer);
            for index in 0..archive.len() {
                let raw = archive.by_index_raw(index).unwrap();
                let entry_name = raw.name().unwrap().into_owned();
                if entry_name == name {
                    let last_modified = raw.last_modified().unwrap_or_default();
                    drop(raw);
                    writer
                        .start_file(
                            entry_name.as_str(),
                            zip::write::SimpleFileOptions::default()
                                .last_modified_time(last_modified),
                        )
                        .unwrap();
                    std::io::Write::write_all(&mut writer, bytes).unwrap();
                } else {
                    writer.raw_copy_file(raw).unwrap();
                }
            }
            let buffer = writer.finish().unwrap();
            fs::write(&self.path, buffer.into_inner()).unwrap();
        }

        /// Remove a note from the container entirely (a non-cooperative
        /// concurrent writer DELETING the target): rewrite the archive
        /// without the payload entry and without the manifest entry.
        fn remove_note(&self, note: &str) {
            let manifest = {
                let mut archive =
                    zip::ZipArchive::new(fs::File::open(&self.path).unwrap()).unwrap();
                let mut entry = archive.by_name("manifest.json").unwrap();
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut bytes).unwrap();
                let mut manifest: Value = serde_json::from_slice(&bytes).unwrap();
                manifest["notes"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|entry| entry["id"].as_str() != Some(note));
                serde_json::to_vec(&manifest).unwrap()
            };
            let skip = format!("notes/{note}.json");
            let mut archive = zip::ZipArchive::new(fs::File::open(&self.path).unwrap()).unwrap();
            let buffer = std::io::Cursor::new(Vec::new());
            let mut writer = zip::ZipWriter::new(buffer);
            for index in 0..archive.len() {
                let raw = archive.by_index_raw(index).unwrap();
                let entry_name = raw.name().unwrap().into_owned();
                if entry_name == skip {
                    drop(raw);
                    continue;
                }
                if entry_name == "manifest.json" {
                    let last_modified = raw.last_modified().unwrap_or_default();
                    drop(raw);
                    writer
                        .start_file(
                            entry_name.as_str(),
                            zip::write::SimpleFileOptions::default()
                                .last_modified_time(last_modified),
                        )
                        .unwrap();
                    std::io::Write::write_all(&mut writer, &manifest).unwrap();
                } else {
                    writer.raw_copy_file(raw).unwrap();
                }
            }
            let buffer = writer.finish().unwrap();
            fs::write(&self.path, buffer.into_inner()).unwrap();
        }

        fn read_note_payload(&self, note: &str) -> Value {
            let limits = self.limits();
            let mut container = UmContainer::open(&self.path, &limits).unwrap();
            let descriptor = container.find_note(note).unwrap().clone();
            let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
            parsed.note.doc
        }

        /// A plan whose result carries `warnings` parity diagnostics: one
        /// appended paragraph with `warnings` unknown attribute keys — one
        /// SCHEMA_ATTR_UNKNOWN per key, the bulk-warning shape of COR-4.
        fn plan_with_unknown_attr_warnings(&self, warnings: usize) -> Generation {
            let limits = self.limits();
            let mut container = UmContainer::open(&self.path, &limits).unwrap();
            let descriptor = container.find_note(&self.note1).unwrap().clone();
            let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
            let mut attrs = Map::new();
            for index in 0..warnings {
                attrs.insert(format!("zz{index:04}"), json!(index));
            }
            let package = Package {
                note_id: Some(self.note1.clone()),
                base_note_rev: parsed.note_rev.clone(),
                if_match: None,
                operations: vec![Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![json!({
                        "type": "paragraph",
                        "attrs": Value::Object(attrs),
                        "content": [{"type": "text", "text": "noisy"}],
                    })],
                }],
            };
            build_generation(
                &parsed.note.doc,
                &package,
                &self.rules,
                &self.generator,
                &self.addressable,
                &self.pm,
                &limits,
            )
            .unwrap()
        }

        /// A plan with six-figure bookkeeping for the budget shapes (D-SEC-2,
        /// D-COR-2): `created` id-less paragraphs appended by one operation,
        /// `deleted` existing id-ed paragraphs removed by one delete op each,
        /// and `warnings` unknown-attr parity diagnostics. The harness container
        /// is too small, so the helper writes its own plain-page container
        /// (no noteTitle — no created/noise beyond the parameters).
        fn bulk_plan(
            &self,
            created: usize,
            deleted: usize,
            warnings: usize,
        ) -> (PathBuf, Generation) {
            let limits = self.limits();
            let note_id = insum_test_utils::ulid_seq(11);
            let path = self._dir.path().join("bulk.um");
            let doomed: Vec<Value> = (0..deleted)
                .map(|index| {
                    json!({
                        "type": "paragraph",
                        "attrs": {"id": format!("d{index:09}")},
                        "content": [{"type": "text", "text": "doomed"}]
                    })
                })
                .collect();
            insum_test_utils::write_um(
                &path,
                &[insum_test_utils::FixtureNote::plain_page(
                    &note_id, "Bulk", &doomed,
                )],
            )
            .unwrap();

            let mut container = UmContainer::open(&path, &limits).unwrap();
            let descriptor = container.find_note(&note_id).unwrap().clone();
            let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();

            // deletes run first, on the small document; the bulk append lands
            // after them so its created blocks occupy /content/0..
            let mut operations: Vec<Operation> = (0..deleted)
                .map(|index| Operation::Delete {
                    id: format!("d{index:09}"),
                })
                .collect();
            let mut attrs = Map::new();
            for index in 0..warnings {
                attrs.insert(format!("zz{index:04}"), json!(index));
            }
            let mut nodes = vec![json!({
                "type": "paragraph",
                "attrs": Value::Object(attrs),
                "content": [{"type": "text", "text": "noisy"}],
            })];
            for _ in 0..created.saturating_sub(1) {
                nodes.push(json!({
                    "type": "paragraph",
                    "attrs": {},
                    "content": [{"type": "text", "text": "bulk"}],
                }));
            }
            operations.push(Operation::AppendChild {
                parent_id: None,
                nodes,
            });

            let package = Package {
                note_id: Some(note_id.clone()),
                base_note_rev: parsed.note_rev.clone(),
                if_match: None,
                operations,
            };
            let plan = build_generation(
                &parsed.note.doc,
                &package,
                &self.rules,
                &self.generator,
                &self.addressable,
                &self.pm,
                &limits,
            )
            .unwrap();
            (path, plan)
        }
    }

    use std::path::PathBuf;

    /// Criterion 38: a change of ANOTHER note rebuilds the container under
    /// the lock without a false NOTE_REVISION_MISMATCH; the other note's
    /// concurrent change survives the rewrite.
    #[test]
    fn other_note_change_triggers_rebuild_not_mismatch() {
        let h = Harness::new();
        let limits = h.limits();
        let (package, plan, file_rev_plan) = h.plan_append(&limits);
        let descriptor = {
            let container = UmContainer::open(&h.path, &limits).unwrap();
            container.find_note(&h.note1).unwrap().clone()
        };
        // the concurrent writer lands AFTER the plan
        h.mutate_other_note();
        let other_before = h.read_note_payload(&h.note2);

        let lock =
            crate::lock::acquire_write_lock(&h.path, "apply", &LockConfig::defaults()).unwrap();
        let outcome = commit_um_locked(
            &h.path,
            &descriptor,
            &package,
            &plan,
            file_rev_plan,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        );
        let _ = lock.release();
        let response = outcome.expect("the commit re-applies onto the fresh generation");
        assert_eq!(response["applied"], true);
        // the target got the appended block
        let target = h.read_note_payload(&h.note1);
        let last = &target["content"].as_array().unwrap().last().unwrap();
        assert_eq!(last["content"][0]["text"], "raced in");
        // the other note kept its concurrent change
        let other = h.read_note_payload(&h.note2);
        assert_eq!(
            other["content"].as_array().unwrap().len(),
            other_before["content"].as_array().unwrap().len(),
            "the concurrent change of the other note survived"
        );
    }

    /// Criterion 39: a change of the TARGET note under the lock refuses with
    /// NOTE_REVISION_MISMATCH and leaves the (concurrently changed) file
    /// untouched.
    #[test]
    fn target_note_change_under_the_lock_refuses() {
        let h = Harness::new();
        let limits = h.limits();
        let (package, plan, file_rev_plan) = h.plan_append(&limits);
        let descriptor = {
            let container = UmContainer::open(&h.path, &limits).unwrap();
            container.find_note(&h.note1).unwrap().clone()
        };
        h.mutate_target_note();
        let mutated = fs::read(&h.path).unwrap();

        let lock =
            crate::lock::acquire_write_lock(&h.path, "apply", &LockConfig::defaults()).unwrap();
        let outcome = commit_um_locked(
            &h.path,
            &descriptor,
            &package,
            &plan,
            file_rev_plan,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        );
        let _ = lock.release();
        let err = outcome.expect_err("the stale target base refuses");
        assert_eq!(err.code, ErrorCode::NoteRevisionMismatch, "code: {err:?}");
        assert_eq!(
            fs::read(&h.path).unwrap(),
            mutated,
            "the refusal touched nothing"
        );
    }

    /// Criterion 40: the race window bounded by UM_MAX_COMMIT_RETRIES —
    /// with zero retries a changed file is WRITE_CONFLICT, never a silent
    /// overwrite.
    #[test]
    fn exhausted_retries_report_write_conflict() {
        let h = Harness::new();
        let mut limits = h.limits();
        limits.max_commit_retries = 0;
        let (package, plan, file_rev_plan) = h.plan_append(&limits);
        let descriptor = {
            let container = UmContainer::open(&h.path, &limits).unwrap();
            container.find_note(&h.note1).unwrap().clone()
        };
        h.mutate_other_note();
        let mutated = fs::read(&h.path).unwrap();

        let lock =
            crate::lock::acquire_write_lock(&h.path, "apply", &LockConfig::defaults()).unwrap();
        let outcome = commit_um_locked(
            &h.path,
            &descriptor,
            &package,
            &plan,
            file_rev_plan,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        );
        let _ = lock.release();
        let err = outcome.expect_err("zero retries must conflict");
        assert_eq!(err.code, ErrorCode::WriteConflict, "code: {err:?}");
        // zero retries means zero re-applications were performed — the
        // report must not count the observed-but-never-re-applied change
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|details| details.get("re_applications"))
                .and_then(Value::as_u64),
            Some(0),
            "details: {err:?}"
        );
        assert!(
            err.message.contains("0 re-applications"),
            "message: {}",
            err.message
        );
        assert_eq!(fs::read(&h.path).unwrap(), mutated, "no silent overwrite");
    }

    /// The target note vanished from the fresh generation (a competitor
    /// deleted it): the recheck refuses with NOTE_REVISION_MISMATCH (exit 7,
    /// re-read-and-rebuild advice), not a lookup/internal error.
    #[test]
    fn target_note_removed_under_the_lock_is_revision_mismatch() {
        let h = Harness::new();
        let limits = h.limits();
        let (package, plan, file_rev_plan) = h.plan_append(&limits);
        let descriptor = {
            let container = UmContainer::open(&h.path, &limits).unwrap();
            container.find_note(&h.note1).unwrap().clone()
        };
        h.remove_note(&h.note1);

        let lock =
            crate::lock::acquire_write_lock(&h.path, "apply", &LockConfig::defaults()).unwrap();
        let outcome = commit_um_locked(
            &h.path,
            &descriptor,
            &package,
            &plan,
            file_rev_plan,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        );
        let _ = lock.release();
        let err = outcome.expect_err("the removed target refuses");
        assert_eq!(err.code, ErrorCode::NoteRevisionMismatch, "code: {err:?}");
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|details| details.get("actual"))
                .and_then(Value::as_str),
            Some("<absent>"),
            "details: {err:?}"
        );
    }

    /// Engine-level: two insert_after groups on one anchor keep the
    /// operation order (§8.4, criterion 33) at the engine layer.
    #[test]
    fn insert_after_cursors_keep_the_group_order() {
        let h = Harness::new();
        let limits = h.limits();
        let mut container = UmContainer::open(&h.path, &limits).unwrap();
        let descriptor = container.find_note(&h.note1).unwrap().clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let mut doc = parsed.note.doc.clone();
        let mut engine = Engine::new(
            h.rules.attrs_key(),
            &h.addressable,
            id_counts(&doc, h.rules.attrs_key()),
            Limits::defaults().max_depth,
        );
        engine
            .apply(
                &mut doc,
                &[
                    Operation::InsertAfter {
                        id: "para1a2b3c".to_owned(),
                        nodes: vec![
                            serde_json::json!({"type": "paragraph", "attrs": {}, "content": [{"type": "text", "text": "a1"}]}),
                            serde_json::json!({"type": "paragraph", "attrs": {}, "content": [{"type": "text", "text": "a2"}]}),
                        ],
                    },
                    Operation::InsertAfter {
                        id: "para1a2b3c".to_owned(),
                        nodes: vec![
                            serde_json::json!({"type": "paragraph", "attrs": {}, "content": [{"type": "text", "text": "b1"}]}),
                        ],
                    },
                ],
            )
            .unwrap();
        let texts: Vec<String> = doc["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| {
                block["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        let ia1 = texts.iter().position(|t| t == "a1").unwrap();
        let ia2 = texts.iter().position(|t| t == "a2").unwrap();
        let ib1 = texts.iter().position(|t| t == "b1").unwrap();
        assert!(ia1 < ia2 && ia2 < ib1, "group order kept: {texts:?}");
    }

    /// D-COR-4: duplicate IDs in the SOURCE keep the engine's incremental
    /// live counts equivalent to a fresh scan (the SEC-4 counts discipline).
    /// The same attrs.id on two blocks: deleting one occurrence must still
    /// count the second as live — restating the ID then conflicts
    /// (ID_CONFLICT), it must NOT degrade to BLOCK_ID_IMMUTABLE, which is
    /// the verdict a fresh scan produces only over a single-occurrence
    /// source. When the corrected package removes both occurrences, the ID
    /// lands in deleted_ids exactly once.
    #[test]
    fn duplicate_ids_in_the_source_stay_count_equivalent_to_a_fresh_scan() {
        let h = Harness::new();
        let limits = h.limits();
        let doc = serde_json::json!({
            "type": "noteDoc",
            "content": [
                {"type": "noteTitle", "attrs": {"id": "t1tl2e3h4e"},
                 "content": [{"type": "text", "text": "Alpha"}]},
                {"type": "paragraph", "attrs": {"id": "dup0000001"},
                 "content": [{"type": "text", "text": "first"}]},
                {"type": "paragraph", "attrs": {"id": "dup0000001"},
                 "content": [{"type": "text", "text": "second"}]}
            ]
        });
        let package = |operations| Package {
            note_id: Some(h.note1.clone()),
            base_note_rev: format!("sha256:{}", "0".repeat(64)),
            if_match: None,
            operations,
        };

        // delete one occurrence, then restate the deleted ID onto the
        // surviving title's content: the second occurrence is still live,
        // so the restate is ID_CONFLICT
        let restate = || {
            vec![
                Operation::Delete {
                    id: "dup0000001".to_owned(),
                },
                Operation::ReplaceContent {
                    id: "t1tl2e3h4e".to_owned(),
                    content: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "dup0000001"},
                        "content": [{"type": "text", "text": "restated"}]
                    })],
                },
            ]
        };
        let err = build_generation(
            &doc,
            &package(restate()),
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        )
        .expect_err("the restate conflicts with the surviving occurrence");
        assert_eq!(err.code, ErrorCode::IdConflict, "code: {err:?}");
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|details| details.get("operation_index"))
                .and_then(Value::as_u64),
            Some(1),
            "details: {err:?}"
        );

        // the fresh-scan contrast: over a source with ONE occurrence the
        // same restate after the delete is BLOCK_ID_IMMUTABLE — the counts
        // track a fresh scan on both source shapes
        let single = serde_json::json!({
            "type": "noteDoc",
            "content": [
                {"type": "noteTitle", "attrs": {"id": "t1tl2e3h4e"},
                 "content": [{"type": "text", "text": "Alpha"}]},
                {"type": "paragraph", "attrs": {"id": "dup0000001"},
                 "content": [{"type": "text", "text": "only"}]}
            ]
        });
        let err = build_generation(
            &single,
            &package(restate()),
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        )
        .expect_err("a fresh ID after the delete is CLI-managed");
        assert_eq!(err.code, ErrorCode::BlockIdImmutable, "code: {err:?}");

        // the corrected package: the ID dies only when BOTH occurrences are
        // removed (a replace keeps its target's ID), and the fresh block
        // receives a generated ID — the deleted ID is reported exactly once
        let generation = build_generation(
            &doc,
            &package(vec![
                Operation::Delete {
                    id: "dup0000001".to_owned(),
                },
                Operation::Delete {
                    id: "dup0000001".to_owned(),
                },
                Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {},
                        "content": [{"type": "text", "text": "fresh"}]
                    })],
                },
            ]),
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        )
        .expect("both occurrences removed");
        assert_eq!(
            generation.deleted_ids,
            vec!["dup0000001".to_owned()],
            "the duplicate is named exactly once: {:?}",
            generation.deleted_ids
        );
        assert_eq!(generation.created.len(), 1, "{:?}", generation.created);
        assert_ne!(
            generation.created[0].id, "dup0000001",
            "a deleted ID is never reused"
        );
        let mut leftover = Vec::new();
        collect_ids(&generation.doc, h.rules.attrs_key(), &mut leftover);
        assert!(
            !leftover.contains(&"dup0000001".to_owned()),
            "no occurrence survives: {leftover:?}"
        );
    }

    /// The wire rule (§8.2): a replace whose input re-states the target id
    /// is accepted; a different id is BLOCK_ID_IMMUTABLE.
    #[test]
    fn replace_input_id_rules() {
        let h = Harness::new();
        let limits = h.limits();
        let mut container = UmContainer::open(&h.path, &limits).unwrap();
        let descriptor = container.find_note(&h.note1).unwrap().clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let mut doc = parsed.note.doc.clone();
        let mut engine = Engine::new(
            h.rules.attrs_key(),
            &h.addressable,
            id_counts(&doc, h.rules.attrs_key()),
            Limits::defaults().max_depth,
        );

        // restate the id: fine
        engine
            .apply_one(
                &mut doc,
                &Operation::Replace {
                    id: "para1a2b3c".to_owned(),
                    node: serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "para1a2b3c"},
                        "content": [{"type": "text", "text": "replaced"}]
                    }),
                },
            )
            .unwrap();
        // the target sits after noteTitle + noteSummary in the fixture
        let position = doc["content"]
            .as_array()
            .unwrap()
            .iter()
            .position(|block| {
                block
                    .get("attrs")
                    .and_then(|attrs| attrs.get("id"))
                    .and_then(Value::as_str)
                    == Some("para1a2b3c")
            })
            .expect("the target stays in the document");
        let node = doc["content"][position].clone();
        assert_eq!(node["attrs"]["id"], "para1a2b3c");
        assert_eq!(node["content"][0]["text"], "replaced");

        // a different id: refused
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::Replace {
                    id: "para1a2b3c".to_owned(),
                    node: serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "other000000"},
                        "content": [{"type": "text", "text": "hijack"}]
                    }),
                },
            )
            .expect_err("a foreign root id refuses");
        assert_eq!(err.code, ErrorCode::BlockIdImmutable, "code: {err:?}");
    }

    /// A failed operation names its position in the package (message and
    /// `operation_index` detail) — here op 1 targets an ID op 0 deleted.
    #[test]
    fn engine_failure_names_the_operation_index() {
        let h = Harness::new();
        let limits = h.limits();
        let mut container = UmContainer::open(&h.path, &limits).unwrap();
        let descriptor = container.find_note(&h.note1).unwrap().clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let mut doc = parsed.note.doc.clone();
        let mut engine = Engine::new(
            h.rules.attrs_key(),
            &h.addressable,
            id_counts(&doc, h.rules.attrs_key()),
            Limits::defaults().max_depth,
        );
        let err = engine
            .apply(
                &mut doc,
                &[
                    Operation::Delete {
                        id: "para1a2b3c".to_owned(),
                    },
                    Operation::Delete {
                        id: "para1a2b3c".to_owned(),
                    },
                ],
            )
            .expect_err("the second op hits a deleted ID");
        assert_eq!(err.code, ErrorCode::BlockNotFound, "code: {err:?}");
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|details| details.get("operation_index"))
                .and_then(Value::as_u64),
            Some(1),
            "details: {err:?}"
        );
        assert!(
            err.message.contains("operation 1"),
            "message: {}",
            err.message
        );
    }

    /// SEC-4: the incremental live-ID set tracks deletes — the removed ID
    /// fails later resolution (BLOCK_NOT_FOUND) and its restatement on
    /// later input is BLOCK_ID_IMMUTABLE (a foreign ID), while surviving
    /// IDs keep resolving across the shifted sibling indexes and still
    /// conflict on restatement.
    #[test]
    fn delete_updates_the_incremental_live_ids() {
        let h = Harness::new();
        let limits = h.limits();
        let mut container = UmContainer::open(&h.path, &limits).unwrap();
        let descriptor = container.find_note(&h.note1).unwrap().clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let mut doc = parsed.note.doc.clone();
        let mut engine = Engine::new(
            h.rules.attrs_key(),
            &h.addressable,
            id_counts(&doc, h.rules.attrs_key()),
            Limits::defaults().max_depth,
        );

        // a later operation on the deleted ID fails with BLOCK_NOT_FOUND
        let err = engine
            .apply(
                &mut doc,
                &[
                    Operation::Delete {
                        id: "para1a2b3c".to_owned(),
                    },
                    Operation::SetAttrs {
                        id: "para1a2b3c".to_owned(),
                        set: [("data".to_owned(), json!("x"))].into_iter().collect(),
                        unset: Vec::new(),
                    },
                ],
            )
            .expect_err("the deleted ID no longer resolves");
        assert_eq!(err.code, ErrorCode::BlockNotFound, "code: {err:?}");

        // a surviving block stays addressable after the sibling-index shift
        engine
            .apply_one(
                &mut doc,
                &Operation::SetAttrs {
                    id: "para4d5e6f".to_owned(),
                    set: [("data".to_owned(), json!("y"))].into_iter().collect(),
                    unset: Vec::new(),
                },
            )
            .expect("surviving IDs keep resolving after the delete");

        // the deleted ID left the live set: restating it is a foreign ID
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "para1a2b3c"},
                        "content": [{"type": "text", "text": "reborn"}]
                    })],
                },
            )
            .expect_err("the deleted ID is not a note ID anymore");
        assert_eq!(err.code, ErrorCode::BlockIdImmutable, "code: {err:?}");

        // a surviving ID still conflicts on restatement
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "para4d5e6f"},
                        "content": [{"type": "text", "text": "hijack"}]
                    })],
                },
            )
            .expect_err("a surviving ID stays in the live set");
        assert_eq!(err.code, ErrorCode::IdConflict, "code: {err:?}");
    }

    /// SEC-4: insertions shift sibling indexes, yet later operations on
    /// other IDs keep resolving, and the live-ID checks stay exact:
    /// restating a surviving ID conflicts, a fresh ID stays immutable.
    #[test]
    fn inserts_keep_later_operations_and_live_ids_valid() {
        let h = Harness::new();
        let limits = h.limits();
        let mut container = UmContainer::open(&h.path, &limits).unwrap();
        let descriptor = container.find_note(&h.note1).unwrap().clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let mut doc = parsed.note.doc.clone();
        let mut engine = Engine::new(
            h.rules.attrs_key(),
            &h.addressable,
            id_counts(&doc, h.rules.attrs_key()),
            Limits::defaults().max_depth,
        );

        engine
            .apply(
                &mut doc,
                &[
                    Operation::InsertBefore {
                        id: "para4d5e6f".to_owned(),
                        nodes: vec![serde_json::json!({
                            "type": "paragraph",
                            "attrs": {},
                            "content": [{"type": "text", "text": "before"}]
                        })],
                    },
                    Operation::InsertAfter {
                        id: "para1a2b3c".to_owned(),
                        nodes: vec![serde_json::json!({
                            "type": "paragraph",
                            "attrs": {},
                            "content": [{"type": "text", "text": "after"}]
                        })],
                    },
                ],
            )
            .expect("the inserts apply");

        // later operations on other IDs still resolve across the shifts
        engine
            .apply_one(
                &mut doc,
                &Operation::SetAttrs {
                    id: "para4d5e6f".to_owned(),
                    set: [("data".to_owned(), json!("z"))].into_iter().collect(),
                    unset: Vec::new(),
                },
            )
            .expect("post-insert paths stay valid");

        // replace restating its own ID is accepted
        engine
            .apply_one(
                &mut doc,
                &Operation::Replace {
                    id: "para1a2b3c".to_owned(),
                    node: serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "para1a2b3c"},
                        "content": [{"type": "text", "text": "replaced"}]
                    }),
                },
            )
            .expect("replace keeps restating its own ID");

        // restating another live ID conflicts
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "para4d5e6f"},
                        "content": [{"type": "text", "text": "hijack"}]
                    })],
                },
            )
            .expect_err("a surviving ID stays in the live set");
        assert_eq!(err.code, ErrorCode::IdConflict, "code: {err:?}");

        // a fresh ID stays immutable
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::AppendChild {
                    parent_id: None,
                    nodes: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "freshid0001"},
                        "content": [{"type": "text", "text": "new"}]
                    })],
                },
            )
            .expect_err("new IDs are assigned by the CLI");
        assert_eq!(err.code, ErrorCode::BlockIdImmutable, "code: {err:?}");
    }

    /// PRF-2: replace_content collects the preservable IDs over a borrow of
    /// the current content — restating an ID from elsewhere in the note is
    /// ID_CONFLICT, a fresh ID is BLOCK_ID_IMMUTABLE, ID-less content
    /// applies and lands in the working copy.
    #[test]
    fn replace_content_borrowed_subtree_id_rules() {
        let h = Harness::new();
        let limits = h.limits();
        let mut container = UmContainer::open(&h.path, &limits).unwrap();
        let descriptor = container.find_note(&h.note1).unwrap().clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let mut doc = parsed.note.doc.clone();
        let mut engine = Engine::new(
            h.rules.attrs_key(),
            &h.addressable,
            id_counts(&doc, h.rules.attrs_key()),
            Limits::defaults().max_depth,
        );

        // restating a live ID from outside the target's current content
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::ReplaceContent {
                    id: "para4d5e6f".to_owned(),
                    content: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "para1a2b3c"},
                        "content": [{"type": "text", "text": "stolen"}]
                    })],
                },
            )
            .expect_err("an ID from another block conflicts");
        assert_eq!(err.code, ErrorCode::IdConflict, "code: {err:?}");

        // a fresh ID is not acceptable either
        let err = engine
            .apply_one(
                &mut doc,
                &Operation::ReplaceContent {
                    id: "para4d5e6f".to_owned(),
                    content: vec![serde_json::json!({
                        "type": "paragraph",
                        "attrs": {"id": "freshid0001"},
                        "content": [{"type": "text", "text": "new"}]
                    })],
                },
            )
            .expect_err("new IDs are assigned by the CLI");
        assert_eq!(err.code, ErrorCode::BlockIdImmutable, "code: {err:?}");

        // ID-less content applies over the borrowed collection
        engine
            .apply_one(
                &mut doc,
                &Operation::ReplaceContent {
                    id: "para4d5e6f".to_owned(),
                    content: vec![
                        serde_json::json!({
                            "type": "paragraph",
                            "attrs": {},
                            "content": [{"type": "text", "text": "new content"}]
                        }),
                        serde_json::json!({
                            "type": "paragraph",
                            "attrs": {},
                            "content": [{"type": "text", "text": "second"}]
                        }),
                    ],
                },
            )
            .expect("ID-less content applies");
        let target = doc["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block["attrs"]["id"] == "para4d5e6f")
            .expect("the target survives");
        assert_eq!(target["content"].as_array().unwrap().len(), 2);
    }

    /// A minimal title-family document over the test artifact's vocabulary
    /// (leading noteTitle with an ID, then one addressable block).
    fn titled_doc() -> Value {
        serde_json::json!({
            "type": "noteDoc",
            "content": [
                {"type": "noteTitle", "attrs": {"id": "t1tl2e3h4e"},
                 "content": [{"type": "text", "text": "Alpha"}]},
                {"type": "paragraph", "attrs": {"id": "para1a2b3c"},
                 "content": [{"type": "text", "text": "one"}]}
            ]
        })
    }

    /// Run `operations` against [`titled_doc`] through the plan pipeline.
    fn build_titled(
        h: &Harness,
        limits: &Limits,
        operations: Vec<Operation>,
    ) -> Result<Generation, UmError> {
        let package = Package {
            note_id: Some(h.note1.clone()),
            base_note_rev: format!("sha256:{}", "0".repeat(64)),
            if_match: None,
            operations,
        };
        build_generation(
            &titled_doc(),
            &package,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            limits,
        )
    }

    /// A title-family source must not lose its leading noteTitle: a delete
    /// of the title (the artifact root rule `noteTitle block*` would reject
    /// the result) refuses as CONTENT_NOT_ALLOWED.
    #[test]
    fn deleting_the_title_refuses_as_content_not_allowed() {
        let h = Harness::new();
        let limits = h.limits();
        let err = build_titled(
            &h,
            &limits,
            vec![Operation::Delete {
                id: "t1tl2e3h4e".to_owned(),
            }],
        )
        .expect_err("removing the leading noteTitle refuses");
        assert_eq!(err.code, ErrorCode::ContentNotAllowed, "code: {err:?}");
        let details = err.details.unwrap();
        assert_eq!(details["operation_index"], 0);
        assert_eq!(
            details["target_container"],
            json!({"id":null,"type":"noteDoc","pointer":""})
        );
    }

    #[test]
    fn replace_of_an_existing_block_is_reported_changed_unless_later_deleted() {
        let h = Harness::new();
        let limits = h.limits();
        let replacement = || Operation::Replace {
            id: "para1a2b3c".to_owned(),
            node: serde_json::json!({
                "type": "heading", "attrs": {"level": 2},
                "content": [{"type": "text", "text": "replaced"}]
            }),
        };

        let generation = build_titled(&h, &limits, vec![replacement()]).unwrap();
        assert_eq!(generation.changed.len(), 1);
        assert_eq!(generation.changed[0].id, "para1a2b3c");
        assert_eq!(generation.changed[0].pointer, "/content/1");
        assert_eq!(generation.changed[0].node_type, "heading");
        assert!(generation.created.is_empty());
        assert!(generation.deleted_ids.is_empty());

        // A later delete wins the response classification: the old ID is
        // reported as deleted, never simultaneously as changed.
        let generation = build_titled(
            &h,
            &limits,
            vec![
                replacement(),
                Operation::Delete {
                    id: "para1a2b3c".to_owned(),
                },
            ],
        )
        .unwrap();
        assert!(generation.changed.is_empty());
        assert_eq!(generation.deleted_ids, vec!["para1a2b3c"]);
    }

    #[test]
    fn changed_ids_omit_a_preserved_id_on_a_non_addressable_final_node() {
        let h = Harness::new();
        let limits = h.limits();
        let source = serde_json::json!({
            "type":"noteDoc", "content":[
                {"type":"noteTitle", "attrs":{"id":"t1tl2e3h4e"},
                 "content":[{"type":"text", "text":"Alpha"}]},
                {"type":"blockquote", "attrs":{"id":"blockq0001"},
                 "content":[{"type":"paragraph", "attrs":{"id":"para1a2b3c"},
                             "content":[{"type":"text", "text":"old"}]}]}
            ]
        });
        let package = Package {
            note_id: Some(h.note1.clone()),
            base_note_rev: format!("sha256:{}", "0".repeat(64)),
            if_match: None,
            operations: vec![
                Operation::Replace {
                    id: "para1a2b3c".to_owned(),
                    node: serde_json::json!({"type":"paragraph", "attrs":{},
                        "content":[{"type":"text", "text":"changed"}]}),
                },
                Operation::Replace {
                    id: "blockq0001".to_owned(),
                    node: serde_json::json!({"type":"blockquote", "attrs":{}, "content":[
                        {"type":"hardBreak", "attrs":{"id":"para1a2b3c"}}
                    ]}),
                },
            ],
        };
        let generation = build_generation(
            &source,
            &package,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &limits,
        )
        .unwrap();
        assert_eq!(generation.changed.len(), 1);
        assert_eq!(generation.changed[0].id, "blockq0001");
        assert_eq!(generation.changed[0].node_type, "blockquote");
        assert!(generation.deleted_ids.is_empty());
    }

    /// insert_before ahead of the title displaces it from the root head —
    /// the same title-family loss, the same refusal.
    #[test]
    fn inserting_before_the_title_refuses_as_content_not_allowed() {
        let h = Harness::new();
        let limits = h.limits();
        let err = build_titled(
            &h,
            &limits,
            vec![Operation::InsertBefore {
                id: "t1tl2e3h4e".to_owned(),
                nodes: vec![serde_json::json!({
                    "type": "paragraph",
                    "attrs": {},
                    "content": [{"type": "text", "text": "ahead of the title"}]
                })],
            }],
        )
        .expect_err("displacing the leading noteTitle refuses");
        assert_eq!(err.code, ErrorCode::ContentNotAllowed, "code: {err:?}");
    }

    #[test]
    fn preexisting_content_mismatch_names_the_container_without_blaming_an_operation() {
        let h = Harness::new();
        let mut source = titled_doc();
        source["content"][1]["content"] = json!([{"type":"paragraph", "content": []}]);
        let package = Package {
            note_id: Some(h.note1.clone()),
            base_note_rev: format!("sha256:{}", "0".repeat(64)),
            if_match: None,
            operations: vec![Operation::InsertBefore {
                id: "para1a2b3c".to_owned(),
                nodes: vec![json!({"type":"paragraph", "content": []})],
            }],
        };
        let err = build_generation(
            &source,
            &package,
            &h.rules,
            &h.generator,
            &h.addressable,
            &h.pm,
            &h.limits(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ContentNotAllowed);
        let details = err.details.unwrap();
        assert!(details.get("operation_index").is_none());
        assert_eq!(
            details["target_container"],
            json!({"id":"para1a2b3c","type":"paragraph","pointer":"/content/2"})
        );
    }

    /// Appending AFTER the title keeps the family: the gate is not a blanket
    /// content veto on title-family documents.
    #[test]
    fn appending_after_the_title_stays_allowed() {
        let h = Harness::new();
        let limits = h.limits();
        let generation = build_titled(
            &h,
            &limits,
            vec![Operation::AppendChild {
                parent_id: None,
                nodes: vec![serde_json::json!({
                    "type": "paragraph",
                    "attrs": {},
                    "content": [{"type": "text", "text": "appended"}]
                })],
            }],
        )
        .expect("the title stays first");
        let content = generation.doc["content"].as_array().unwrap();
        assert_eq!(content.first().unwrap()["type"], "noteTitle");
        assert_eq!(content.last().unwrap()["content"][0]["text"], "appended");
    }

    /// A package nested deeper than UM_MAX_DEPTH keeps the container-level
    /// LIMIT_EXCEEDED verdict (exit 5) — not a package-envelope USAGE.
    #[test]
    fn package_over_depth_limit_is_limit_exceeded() {
        let limits = Limits::defaults();
        let depth = limits.max_depth + 10;
        let bytes = format!("{}1{}", "[".repeat(depth), "]".repeat(depth)).into_bytes();
        let err = parse_package(&bytes, &limits, true, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::LimitExceeded, "code: {err:?}");
    }

    /// Non-UTF-8 package bytes are an envelope violation: USAGE (exit 2),
    /// not INVALID_OPERATION.
    #[test]
    fn non_utf8_package_is_usage() {
        let limits = Limits::defaults();
        let bytes = vec![0x7B, 0xFF, 0x7D];
        let err = parse_package(&bytes, &limits, true, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::Usage, "code: {err:?}");
    }

    /// plan == commit for an already-envelope .note whose `schema` key is
    /// missing: the dry-run refuses with the same code the commit produces
    /// (NOTE_DOC_INVALID) and the file is left untouched.
    #[test]
    fn envelope_without_schema_key_refuses_on_plan_like_commit() {
        let dir = tempfile::TempDir::new().unwrap();
        let artifact = dir.path().join("artifact.json");
        std::fs::write(&artifact, serde_json::to_vec(&*TEST_ARTIFACT).unwrap()).unwrap();
        let path = dir.path().join("doc.note");
        let envelope = serde_json::json!({
            "format": "inscriptum-note",
            "version": 1,
            "features": {"block_ids": 1},
            "document": {
                "type": "noteDoc",
                "content": [
                    {"type": "noteTitle", "attrs": {"id": "t1tl2e3h4e"},
                     "content": [{"type": "text", "text": "Alpha"}]},
                    {"type": "paragraph", "attrs": {"id": "para1a2b3c"},
                     "content": [{"type": "text", "text": "one"}]}
                ]
            }
        });
        std::fs::write(&path, envelope.to_string()).unwrap();
        let before = fs::read(&path).unwrap();
        let package = serde_json::json!({
            "api_version": 1,
            "note_id": Value::Null,
            "base_note_rev": note_rev_for_file_bytes(&before),
            "operations": [{
                "op": "append_child",
                "parent_id": null,
                "nodes": [{"type": "paragraph", "attrs": {},
                           "content": [{"type": "text", "text": "appended"}]}]
            }],
        });
        let bytes = serde_json::to_vec(&package).unwrap();
        let limits = Limits::defaults();

        let dry = apply_note_file(&path, &bytes, None, Some(&artifact), true, &limits)
            .expect_err("the plan refuses the schema-less envelope");
        assert_eq!(dry.code, ErrorCode::NoteDocInvalid, "code: {dry:?}");
        let commit = apply_note_file(&path, &bytes, None, Some(&artifact), false, &limits)
            .expect_err("the commit refuses with the same code");
        assert_eq!(commit.code, ErrorCode::NoteDocInvalid, "code: {commit:?}");
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "the refusal touched nothing"
        );
    }

    /// COR-4: the parity warnings are budgeted like every other response
    /// list. A document whose validation yields one SCHEMA_ATTR_UNKNOWN per
    /// unknown attribute can carry hundreds of them; a warnings array
    /// inserted whole would push the response past UM_MAX_OUTPUT_BYTES
    /// without any marker (§6.5 — silent overflow is forbidden). The
    /// overflow is explicit: `truncated`, an honest `warnings_total`, and
    /// an OUTPUT_BUDGET warning that names the kept/total counts — and the
    /// budget holds for the serialized bytes.
    #[test]
    fn warnings_overshoot_the_budget_explicitly() {
        let harness = Harness::new();
        // the fixture document carries its own parity warnings (the
        // noteSummary block) — the baseline every plan below adds to
        let baseline = harness.plan_with_unknown_attr_warnings(0).warnings.len();
        let plan = harness.plan_with_unknown_attr_warnings(60);
        let total = plan.warnings.len();
        assert_eq!(
            total,
            baseline + 60,
            "the fixture yields one warning per unknown attribute"
        );

        let mut limits = harness.limits();
        limits.max_output_bytes = 3000;

        let response = dry_run_response(&harness.path, Some(&harness.note1), &plan, &limits);
        let bytes = serde_json::to_string(&response).unwrap();
        assert!(
            bytes.len() <= limits.max_output_bytes,
            "the response ({} bytes) fits the budget of {}",
            bytes.len(),
            limits.max_output_bytes
        );
        assert_eq!(response["truncated"], true);
        assert_eq!(response["warnings_total"], total, "the total stays honest");
        let warnings = response["warnings"].as_array().unwrap();
        let kept = warnings.len() - 1; // the OUTPUT_BUDGET warning is appended after the fit
        assert!(
            kept >= 1 && kept < total,
            "the first warning is kept whole (documented exception) and the rest is cut: {kept} kept"
        );
        let budget_warning = warnings.last().unwrap();
        assert_eq!(budget_warning["code"], "OUTPUT_BUDGET");
        let message = budget_warning["message"].as_str().unwrap();
        let expected_counts = format!("the warnings hold {kept}/{total} entries");
        assert!(
            message.contains(&expected_counts),
            "the warning names the honest counts: {message}"
        );
        assert!(
            message.contains("insum validate"),
            "the warning names the route to the remainder: {message}"
        );
        // D-COR-2: the dry-run shape never claims the write covered anything
        assert!(
            message.contains("the dry-run applied nothing"),
            "the dry-run variant of the warning: {message}"
        );

        // the commit response shares the same discipline: the warnings fit
        // into what the created/deleted lists left over, the lists stay
        // whole (they are budgeted first), the bytes stay inside the budget
        let response = commit_response(
            &harness.path,
            Some(&harness.note1),
            &plan,
            "old",
            "new",
            "old",
            "new",
            &limits,
        );
        let bytes = serde_json::to_string(&response).unwrap();
        assert!(
            bytes.len() <= limits.max_output_bytes,
            "the committed response ({} bytes) fits the budget of {}",
            bytes.len(),
            limits.max_output_bytes
        );
        assert_eq!(response["truncated"], true);
        assert_eq!(response["warnings_total"], total);
        assert_eq!(
            response["created_ids"].as_array().unwrap().len(),
            plan.created.len(),
            "the created list stays whole (it is budgeted first)"
        );
        let warnings = response["warnings"].as_array().unwrap();
        assert_eq!(warnings.last().unwrap()["code"], "OUTPUT_BUDGET");
        assert!(
            warnings.last().unwrap()["message"]
                .as_str()
                .unwrap()
                .contains(&format!(
                    "the warnings hold {}/{total} entries",
                    warnings.len() - 1
                )),
            "the committed warning names the honest counts"
        );
        assert!(
            warnings.last().unwrap()["message"]
                .as_str()
                .unwrap()
                .contains("the operation itself covered every operation"),
            "the committed variant keeps the coverage clause (D-COR-2)"
        );
    }

    /// The response shape is stable when nothing is truncated (COR-4): a
    /// small response gains none of the budget bookkeeping fields — no
    /// `truncated`, no `*_total` — and carries the warnings and ID lists
    /// whole, exactly as before the warnings were budgeted.
    #[test]
    fn small_responses_keep_their_shape() {
        let harness = Harness::new();
        let plan = harness.plan_with_unknown_attr_warnings(2);
        let limits = harness.limits();

        let response = dry_run_response(&harness.path, Some(&harness.note1), &plan, &limits);
        assert!(response.get("truncated").is_none(), "dry-run: {response}");
        assert!(response.get("warnings_total").is_none());
        assert!(response.get("created_ids_total").is_none());
        assert!(response.get("deleted_ids_total").is_none());
        assert_eq!(
            response["warnings"].as_array().unwrap().len(),
            plan.warnings.len(),
            "the warnings are carried whole"
        );
        assert_eq!(response["would_create_count"], plan.created.len());

        let response = commit_response(
            &harness.path,
            Some(&harness.note1),
            &plan,
            "old",
            "new",
            "old",
            "new",
            &limits,
        );
        assert!(response.get("truncated").is_none(), "commit: {response}");
        assert!(response.get("warnings_total").is_none());
        assert!(response.get("created_ids_total").is_none());
        assert!(response.get("deleted_ids_total").is_none());
        assert_eq!(
            response["warnings"].as_array().unwrap().len(),
            plan.warnings.len()
        );
        assert_eq!(
            response["created_ids"].as_array().unwrap().len(),
            plan.created.len()
        );
        assert_eq!(
            response["deleted_ids"].as_array().unwrap().len(),
            plan.deleted_ids.len()
        );
    }

    /// D-SEC-1: an oversized `.note` RESULT refuses on the PLAN with the
    /// code the commit's staged re-read produces (`container::read_bounded`,
    /// LIMIT_EXCEEDED) — dry-run and commit refuse alike and the file is
    /// untouched. The commit-only refusal after the staged write was a
    /// plan != commit hole (SEC-2 side effect): a green dry-run promised a
    /// red commit. The gate is proportional: the same package over the
    /// default limit commits.
    #[test]
    fn oversized_note_result_refuses_on_plan_like_commit() {
        let dir = tempfile::TempDir::new().unwrap();
        let artifact = dir.path().join("artifact.json");
        std::fs::write(&artifact, serde_json::to_vec(&*TEST_ARTIFACT).unwrap()).unwrap();
        let path = dir.path().join("doc.note");
        let envelope = serde_json::json!({
            "format": "inscriptum-note",
            "version": 1,
            "features": {"block_ids": 1},
            "schema": {"id": "inscriptum"},
            "document": {
                "type": "noteDoc",
                "content": [
                    {"type": "noteTitle", "attrs": {"id": "t1tl2e3h4e"},
                     "content": [{"type": "text", "text": "Alpha"}]},
                    {"type": "paragraph", "attrs": {"id": "para1a2b3c"},
                     "content": [{"type": "text", "text": "one"}]}
                ]
            }
        });
        std::fs::write(&path, envelope.to_string()).unwrap();
        let before = fs::read(&path).unwrap();
        let package = serde_json::json!({
            "api_version": 1,
            "note_id": Value::Null,
            "base_note_rev": note_rev_for_file_bytes(&before),
            "operations": [{
                "op": "append_child",
                "parent_id": null,
                "nodes": [{"type": "paragraph", "attrs": {},
                           "content": [{"type": "text", "text": "x".repeat(4096)}]}]
            }],
        });
        let bytes = serde_json::to_vec(&package).unwrap();

        // tight enough that the RESULT (~5KB) exceeds it while the source
        // (~800B) passes the read cap
        let mut limits = Limits::defaults();
        limits.max_entry_bytes = 2048;

        let dry = apply_note_file(&path, &bytes, None, Some(&artifact), true, &limits)
            .expect_err("the plan refuses the oversized result");
        assert_eq!(dry.code, ErrorCode::LimitExceeded, "code: {dry:?}");
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "the dry-run touched nothing"
        );

        let commit = apply_note_file(&path, &bytes, None, Some(&artifact), false, &limits)
            .expect_err("the commit refuses with the same code");
        assert_eq!(commit.code, ErrorCode::LimitExceeded, "code: {commit:?}");
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "the refusal touched nothing"
        );

        let limits = Limits::defaults();
        apply_note_file(&path, &bytes, None, Some(&artifact), false, &limits)
            .expect("the same package fits the default limit and commits");
    }

    /// D-SEC-2: the envelope skeleton's slack covers the digit-width growth
    /// of the real counts AND the oversized-first-entry allowance of the
    /// fitted warnings. The revisions carry the production width (sha256
    /// plus 64 hex, the width the skeleton measures) — short revisions
    /// would sit ~272 bytes under the skeleton and a too-small slack would
    /// pass unguarded. Six-digit totals over a small budget truncate all
    /// three lists; the first kept parity warning lands above the cap
    /// (budget::fit's documented exception) and the totals and BOTH warning
    /// texts widen against the skeleton together — the serialized response
    /// must still stay inside UM_MAX_OUTPUT_BYTES.
    #[test]
    fn six_digit_totals_stay_inside_the_output_budget() {
        let h = Harness::new();
        let (path, plan) = h.bulk_plan(100_000, 300, 40);
        let mut limits = h.limits();
        limits.max_output_bytes = 16384;

        let rev = format!("sha256:{}", "a".repeat(64));
        let response = commit_response(
            &path,
            Some(&h.note1),
            &plan,
            &rev,
            &rev,
            &rev,
            &rev,
            &limits,
        );
        let bytes = serde_json::to_string(&response).unwrap();
        let warnings_total = plan.warnings.len();
        assert_eq!(response["truncated"], true, "all three lists are cut");
        assert_eq!(response["created_ids_total"], 100_000, "six-digit total");
        assert_eq!(response["deleted_ids_total"], 300);
        assert_eq!(response["warnings_total"], warnings_total);
        let created = response["created_ids"].as_array().unwrap();
        assert!(
            created.len() > 50 && created.len() < 100_000,
            "hundreds of entries are kept, the rest cut: {}",
            created.len()
        );
        assert!(
            bytes.len() <= limits.max_output_bytes,
            "the response ({} bytes) exceeds the budget {}",
            bytes.len(),
            limits.max_output_bytes
        );
        let id_message = id_warning_message(&response);
        assert!(
            id_message.contains("the operation itself covered every operation"),
            "{id_message}"
        );

        // the dry-run shape of the same plan: the mode-aware text (D-COR-2)
        // and the budget bound
        let mut small = h.limits();
        small.max_output_bytes = 3000;
        let response = dry_run_response(&path, Some(&h.note1), &plan, &small);
        let bytes = serde_json::to_string(&response).unwrap();
        assert!(
            bytes.len() <= small.max_output_bytes,
            "the dry-run response ({} bytes) exceeds the budget {}",
            bytes.len(),
            small.max_output_bytes
        );
        assert_eq!(response["truncated"], true);
        let message = id_warning_message(&response);
        assert!(message.contains("the plan holds"), "{message}");
        assert!(message.contains("the dry-run applied nothing"), "{message}");
    }

    /// The OUTPUT_BUDGET warning of the truncated ID lists (both lists share
    /// one warning; the warnings-list warning reads differently). The
    /// mode-aware wordings differ, but both name the deleted ids — the one
    /// marker the warnings-list text never carries.
    fn id_warning_message(response: &Value) -> String {
        response["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|warning| {
                warning["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("deleted"))
            })
            .expect("the truncated ID lists carry their warning")["message"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// D-COR-2: the OUTPUT_BUDGET texts are mode-aware. A truncated dry-run
    /// must not claim "the operation itself covered every operation" —
    /// nothing was applied; it names the plan and the way out instead. The
    /// committed variant keeps the coverage clause (migrate's D-2 split).
    #[test]
    fn id_list_budget_warning_is_mode_aware() {
        let h = Harness::new();
        let (path, plan) = h.bulk_plan(1, 300, 0);
        let mut limits = h.limits();
        limits.max_output_bytes = 2500;

        let dry = dry_run_response(&path, Some(&h.note1), &plan, &limits);
        assert_eq!(dry["truncated"], true);
        let message = id_warning_message(&dry);
        assert!(message.contains("the plan holds"), "{message}");
        assert!(
            message.contains("changed blocks (counted, not enumerated)"),
            "the dry-run counts the created/changed blocks instead of a kept/total pair: {message}"
        );
        assert!(
            !message.contains(" created and"),
            "the dry-run never enumerates created ids, so no created pair: {message}"
        );
        assert!(message.contains("the dry-run applied nothing"), "{message}");
        assert!(
            !message.contains("the operation itself covered"),
            "the dry-run never claims coverage: {message}"
        );
        assert!(
            serde_json::to_string(&dry).unwrap().len() <= limits.max_output_bytes,
            "the dry-run response fits the budget"
        );

        let commit = commit_response(
            &path,
            Some(&h.note1),
            &plan,
            "old",
            "new",
            "old",
            "new",
            &limits,
        );
        assert_eq!(commit["truncated"], true);
        let message = id_warning_message(&commit);
        assert!(message.contains("the id lists hold"), "{message}");
        assert!(
            message.contains("the operation itself covered every operation"),
            "{message}"
        );
        assert!(
            !message.contains("the dry-run applied nothing"),
            "{message}"
        );
    }
}
