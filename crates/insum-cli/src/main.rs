//! `insum` — CLI for reading and writing Inscriptum knowledge bases.
//!
//! Global conventions: Every command outputs exactly one JSON
//! document on stdout (terminated by a newline); on failure stdout stays
//! empty and a single JSON error object goes to stderr with the exit code
//! from the registry. The stage A read API commands live in `commands/`.

mod commands;
mod cursor;
mod support;

use std::io::{self, Write};
use std::path::PathBuf;

use clap::{CommandFactory, Parser};
use insum_core::UmError;

use crate::support::Output;

/// Versions reported by `insum --version`.
const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");
const API_VERSION: u32 = 1;
/// Supported UM Document Container Format versions.
const UM_VERSIONS: [u32; 1] = [1];

#[derive(Parser, Debug)]
#[command(
    name = "insum",
    about = "Read and write Inscriptum knowledge bases (.um / .note files)",
    disable_version_flag = true
)]
struct Cli {
    /// Print version information as JSON and exit.
    #[arg(long)]
    version: bool,

    /// Format JSON output with a two-space indent.
    #[arg(long, global = true)]
    pretty: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Install separately distributed components.
    Install {
        #[command(subcommand)]
        action: InstallAction,
    },
    /// Export a .um notebook.
    Export {
        #[command(subcommand)]
        action: ExportAction,
    },
    /// List files and notes.
    Ls {
        /// Include hidden files.
        #[arg(long)]
        hidden: bool,
        /// Add a per-note property summary (name/value pairs). File
        /// listing: on the note descriptors; directory listing: a
        /// note_details array for notebooks, on the entry for `.note`
        /// files. Reads and decompresses every note payload — much
        /// slower than the default listing, which never opens payloads.
        #[arg(long)]
        with_properties: bool,
        /// Add `note_rev` (payload + manifest descriptor per the
        /// revision rule). File listing: on the note descriptors;
        /// directory listing: a note_details array for notebooks, on the
        /// entry for `.note` files. Also reads every payload.
        #[arg(long)]
        with_rev: bool,
        /// Directory or file; defaults to `.`.
        path: Option<String>,
    },
    /// Read-only properties of one note page (`noteProperty` rows).
    Props {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Note by id (ULID) or exact title; default: the title note of a
        /// .um container (the first note in manifest order) or the single
        /// document of a .note file.
        #[arg(long)]
        note: Option<String>,
        /// Return only the property with this exact name; a name held by
        /// one row returns all its value entries (a list-typed row yields
        /// several), a miss is PROPERTY_NOT_FOUND, a name held by several
        /// rows is an ambiguity error.
        #[arg(long)]
        get: Option<String>,
        /// Output format; only `json` is supported.
        #[arg(long, default_value = "json")]
        format: String,
    },
    /// Compact block structure with JSON Pointers.
    Tree {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Restrict to notes by id (repeatable, .um only).
        #[arg(long)]
        note: Vec<String>,
        /// Show only the first `n` levels.
        #[arg(long)]
        depth: Option<usize>,
        /// Max characters of `text` per block (default 120).
        #[arg(long, default_value_t = 120)]
        text_limit: usize,
        /// Output budget in bytes (default UM_MAX_OUTPUT_BYTES).
        /// Responses report `truncated`, `complete`, `skipped` and `next_cursor`;
        /// resume with `--cursor`. Notes are emitted whole; a first note that
        /// cannot fit is an explicit LIMIT_EXCEEDED error.
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Resume from a next_cursor token of the previous response.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Full subtree of one block.
    Block {
        #[command(subcommand)]
        action: BlockAction,
    },
    /// Structured read of one table.
    Table {
        #[command(subcommand)]
        action: TableAction,
    },
    /// Full-text search over inline content.
    Search {
        /// Literal search instead of a Rust `regex` pattern.
        #[arg(short = 'F')]
        fixed_strings: bool,
        /// Case-insensitive matching.
        #[arg(short = 'i')]
        ignore_case: bool,
        /// Maximum number of matches (default 50, cap UM_MAX_SEARCH_MATCHES).
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Include hidden files.
        #[arg(long)]
        hidden: bool,
        /// Restrict to one note id.
        #[arg(long)]
        note: Option<String>,
        /// Neighboring structural blocks per match, 0..5.
        #[arg(long, default_value_t = 0)]
        context: usize,
        /// Output budget in bytes.
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Query: regex or literal (with -F).
        query: String,
        /// Files or directories to search; defaults to `.`.
        paths: Vec<PathBuf>,
    },
    /// Query pages by exact property values and table cells.
    Query {
        /// Exact predicate: property:NAME=VALUE or table:COLUMN=VALUE (repeatable).
        #[arg(long = "where", required = true)]
        predicates: Vec<String>,
        /// Include hidden files.
        #[arg(long)]
        hidden: bool,
        /// Maximum matching pages (default 50).
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Output budget in bytes.
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Resume from next_cursor in a previous query response.
        #[arg(long)]
        cursor: Option<String>,
        /// Output format: json or text.
        #[arg(long, default_value = "json")]
        format: String,
        /// Files or directories; defaults to `.`.
        paths: Vec<PathBuf>,
    },
    /// Read whole notes: JSON envelope or markdown projection (annotated / compact).
    Read {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Note id for .um.
        #[arg(long)]
        note: Option<String>,
        /// `json` (default), `annotated` (projection with anchors) or `compact` (anchor-free projection; document text cannot forge the `[um:` markers — it is neutralized to `[ um:`). In annotated output, a table cell beginning with a list omits the redundant base list marker.
        #[arg(long, default_value = "json")]
        format: String,
        /// Add the annotated anchor comments to the compact projection.
        #[arg(long)]
        with_anchors: bool,
        /// Output budget in bytes.
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Resume an annotated or compact projection from a cursor.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Read-only validation; reports the schema source and validation level.
    Validate {
        /// Explicit schema artifact.
        #[arg(long, value_name = "PATH")]
        schema: Option<PathBuf>,
        /// Turn warnings into errors.
        #[arg(long)]
        strict: bool,
        /// Include hidden files.
        #[arg(long)]
        hidden: bool,
        /// Files or directories to validate.
        paths: Vec<PathBuf>,
    },
    /// Show the applicable schema artifact, its source and fingerprint.
    Schema {
        /// Explicit schema artifact.
        #[arg(long, value_name = "PATH")]
        schema: Option<PathBuf>,
        /// Describe one node type from the artifact.
        #[arg(long, value_name = "NODE")]
        r#type: Option<String>,
    },
    /// Assign guaranteed block IDs and stamp the `features.block_ids`
    /// marker on existing pages (stage C).
    MigrateIds {
        /// Explicit schema artifact.
        #[arg(long, value_name = "PATH")]
        schema: Option<PathBuf>,
        /// A .um container or a .note file.
        file: PathBuf,
        /// Migrate only these notes (ULID or exact title, repeatable);
        /// default: every note that needs migration.
        #[arg(long)]
        note: Vec<String>,
        /// Plan without writing; preview IDs may differ from commit IDs.
        #[arg(long)]
        dry_run: bool,
    },
    /// Create a new .um notebook.
    Create {
        /// Destination .um file, which must not already exist.
        file: PathBuf,
        /// Title of the notebook.
        #[arg(long)]
        title: String,
        /// JSON object of title-page property names and string values.
        #[arg(long, default_value = "{}")]
        props: String,
        /// Explicit plugin schema artifact.
        #[arg(long)]
        schema: Option<PathBuf>,
        /// Validate without creating a file.
        #[arg(long)]
        dry_run: bool,
    },
    /// Manage pages in a .um container.
    Page {
        #[command(subcommand)]
        action: PageAction,
    },
    /// Addressed write of blocks by ID with a revision CAS (stage D; §8).
    ///
    /// The JSON package has `api_version: 1`, `base_note_rev` (a full
    /// `sha256:` revision), `operations`, and `note_id` for a .um container
    /// (absent or null for a .note file):
    /// ```json
    /// {"api_version":1,"note_id":"<ULID>","base_note_rev":"sha256:<64-hex>","operations":[
    ///   {"op":"replace","id":"<block-id>","node":{"type":"paragraph","attrs":{},"content":[]}},
    ///   {"op":"delete","id":"<block-id>"},
    ///   {"op":"insert_before","id":"<block-id>","nodes":[{"type":"paragraph","attrs":{},"content":[]}]},
    ///   {"op":"insert_after","id":"<block-id>","nodes":[{"type":"paragraph","attrs":{},"content":[]}]},
    ///   {"op":"append_child","parent_id":null,"nodes":[{"type":"paragraph","attrs":{},"content":[]}]},
    ///   {"op":"set_attrs","id":"<block-id>","set":{"level":3},"unset":[]},
    ///   {"op":"replace_content","id":"<block-id>","content":[{"type":"text","text":"Hello"}]},
    ///   {"op":"set_property","name":"state","value":"done"},
    ///   {"op":"set_table_cell","id":"<table-id>","row":{"id":"<row-id>"},"column":{"name":"Status"},"value":"done"},
    ///   {"op":"upsert_table_row","id":"<table-id>","match":{"Name":"task"},"row":{"Status":"done"},"position":"bottom"}
    /// ]}
    /// ```
    /// `append_child` may use a block `parent_id` or null/the omitted field
    /// for the document root. `set_table_cell` row is `{"id":"<row-id>"}`
    /// or `{"where":{"<column>":"<text>"}}`; column is
    /// `{"id":"<header-cell-id>"}` or `{"name":"<header text>"}`.
    /// `upsert_table_row.match` is optional (without it, always insert);
    /// `position` is `top` or `bottom` and defaults to `bottom`. State values
    /// are text-only in v1. `set_text` and `move` are not supported. IDs are
    /// managed by the CLI: new addressable blocks receive IDs at commit
    /// (`created_ids`); rewritten existing blocks retain IDs (`changed_ids`).
    ///
    /// For append_child, use `parent_id` for a container block or
    /// `parent_id: null` for the document root. To insert beside an
    /// existing block, including a table row, use insert_before or
    /// insert_after with that block's `id`.
    ///
    /// Put block text in `content: [{"type":"text","text":"…"}]`.
    /// Errors can report the zero-based `details.operation_index` and
    /// `details.target_container`.
    Apply {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Explicit schema artifact.
        #[arg(long, value_name = "PATH")]
        schema: Option<PathBuf>,
        /// Operations package: JSON file path, or `-` to read stdin.
        #[arg(long, value_name = "FILE")]
        ops: String,
        /// Validate the package against the current state without writing.
        #[arg(long)]
        dry_run: bool,
        /// Require the current note_rev to start with this prefix (at least
        /// 16 hex characters after `sha256:`); must agree with the package
        /// `base_note_rev` when both are given.
        #[arg(long, value_name = "PREFIX")]
        if_match: Option<String>,
    },
    /// Readable change history of a file from git (read-only).
    History {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Only changes of this note (id or exact title).
        #[arg(long)]
        note: Option<String>,
        /// Last `n` revisions (default 20, cap 200).
        #[arg(long)]
        limit: Option<usize>,
        /// `json` (default) or `annotated`.
        #[arg(long, default_value = "json")]
        format: String,
        /// Output budget in bytes.
        #[arg(long)]
        max_bytes: Option<usize>,
    },
}

#[derive(clap::Subcommand, Debug)]
enum InstallAction {
    /// Install a verified renderer kit; defaults to the version pinned by this CLI.
    RenderKit { version: Option<String> },
}

#[derive(clap::Subcommand, Debug)]
enum ExportAction {
    /// Export a .um notebook as a local HTML site.
    Html {
        /// Input .um notebook.
        file: PathBuf,
        /// New destination directory (must not already exist).
        output: PathBuf,
    },
}

#[derive(clap::Subcommand, Debug)]
enum PageAction {
    /// Rename a plain page, preserving its page and block IDs.
    Rename {
        /// Existing .um container.
        file: PathBuf,
        /// Page ID or exact existing title.
        #[arg(long)]
        note: String,
        /// New page title.
        #[arg(long)]
        title: String,
        /// Full note revision from insum read or ls --with-rev.
        #[arg(long)]
        base_note_rev: String,
        /// Explicit schema artifact.
        #[arg(long)]
        schema: Option<PathBuf>,
        /// Validate without changing the container.
        #[arg(long)]
        dry_run: bool,
    },
    /// Append a plain page from ProseMirror JSON.
    Add {
        /// An existing .um container.
        file: PathBuf,
        /// Explicit schema artifact.
        #[arg(long, value_name = "PATH")]
        schema: Option<PathBuf>,
        /// ProseMirror noteDoc JSON file, or `-` to read stdin.
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Validate and report how many blocks would receive IDs.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(clap::Subcommand, Debug)]
enum BlockAction {
    /// Get the full subtree of one block.
    Get {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Note id — required for .um, forbidden for .note.
        #[arg(long)]
        note: Option<String>,
        /// JSON Pointer of the block (stage A addressing).
        #[arg(long)]
        pointer: Option<String>,
        /// Block ID — resolves when the ID is present in the note; without
        /// the features.block_ids marker the answer carries a warning
        #[arg(long)]
        id: Option<String>,
        /// Return the original node JSON with `attrs.id` kept.
        #[arg(long)]
        raw: bool,
    },
}

#[derive(clap::Subcommand, Debug)]
enum TableAction {
    /// Structured read of one table of a note (read-only; the response
    /// contract is this help text).
    ///
    /// Address the table with exactly one of: --index N (0-based, document
    /// order), --id <block-id>, --after-heading <text> (the exact text of
    /// the nearest preceding heading; several tables under same-text
    /// headings are an error).
    ///
    /// JSON response fields (fixed set; emitted in lexicographic order):
    /// `api_version`, `path`, `note_id`, `note_rev`, `table` with `pointer`,
    /// `id`, `index`, `table_count`, `heading`, `columns` (each `name`,
    /// `id`, `pointer`; the header row is the table's first row), `rows`
    /// (each `id`, `pointer`, `cells` with `id`, `pointer`, `text`, and
    /// `values` — column name to cell text, `null` when names are
    /// duplicated or withheld), `rows_source`, `rows_matched`, plus
    /// `warnings`, `complete`, `truncated`.
    ///
    /// `--where COL=VALUE` keeps only the rows whose cell in column COL
    /// equals VALUE byte-for-byte: a miss is an empty row list, an unknown
    /// column is an error, any duplicated column name refuses the filter.
    /// `--format markdown` prints a GFM table (first row is the header,
    /// pipes escaped as `\|`, newlines become `<br>`, no anchors);
    /// diagnostics ride as `<!-- um:warning code=... -->` comments after
    /// the table. The output budget (`--max-bytes`, default
    /// UM_MAX_OUTPUT_BYTES) truncates whole rows with `truncated: true`,
    /// `complete: false` and an OUTPUT_BUDGET warning — never silently.
    Get {
        /// A .um container or a .note file.
        file: PathBuf,
        /// Note id — required for .um, forbidden for .note.
        #[arg(long)]
        note: Option<String>,
        /// Document-order index of the table, 0-based.
        #[arg(long, value_name = "N")]
        index: Option<usize>,
        /// Block ID of the table node — resolves when the ID is present in
        /// the note; without the features.block_ids marker the answer
        /// carries a warning.
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// Exact text of the nearest heading preceding the table.
        #[arg(long, value_name = "TEXT")]
        after_heading: Option<String>,
        /// Keep only rows whose cell in COL equals VALUE exactly.
        #[arg(long, value_name = "COL=VALUE")]
        r#where: Option<String>,
        /// `json` (default) or `markdown` (GFM projection).
        #[arg(long, default_value = "json")]
        format: String,
        /// Output budget in bytes.
        #[arg(long)]
        max_bytes: Option<usize>,
    },
}

fn main() {
    let cli = match Cli::try_parse_from(normalize_schema_args(std::env::args_os())) {
        Ok(cli) => cli,
        Err(err) => exit_with_clap_error(err),
    };

    if cli.version {
        print_json(&version_json(), cli.pretty);
        std::process::exit(0);
    }

    let limits = insum_core::Limits::from_env();
    let result: Result<Output, UmError> = match &cli.command {
        None => {
            let mut help = Cli::command();
            let mut bytes = Vec::new();
            help.write_long_help(&mut bytes)
                .expect("writing clap help to memory cannot fail");
            write_stdout(&bytes);
            std::process::exit(0);
        }
        Some(Command::Install {
            action: InstallAction::RenderKit { version },
        }) => commands::install_render_kit::run(version.as_deref()).map(Output::Json),
        Some(Command::Export {
            action: ExportAction::Html { file, output },
        }) => commands::export_html::run(file, output, &limits).map(Output::Json),
        Some(Command::Ls {
            path,
            hidden,
            with_properties,
            with_rev,
        }) => commands::ls::run(path.clone(), *hidden, *with_properties, *with_rev, &limits)
            .map(Output::Json),
        Some(Command::Props {
            file,
            note,
            get,
            format,
        }) => commands::props::run(file, note.as_deref(), get.as_deref(), format, &limits)
            .map(Output::Json),
        Some(Command::Tree {
            file,
            note,
            depth,
            text_limit,
            max_bytes,
            cursor,
        }) => commands::tree::run(
            file,
            note,
            *depth,
            *text_limit,
            *max_bytes,
            cli.pretty,
            cursor.as_deref(),
            &limits,
        )
        .map(Output::Json),
        Some(Command::Block {
            action:
                BlockAction::Get {
                    file,
                    note,
                    pointer,
                    id,
                    raw,
                },
        }) => commands::block::run(
            file,
            note.as_deref(),
            pointer.as_deref(),
            id.as_deref(),
            *raw,
            &limits,
        )
        .map(Output::Json),
        Some(Command::Table {
            action:
                TableAction::Get {
                    file,
                    note,
                    index,
                    id,
                    after_heading,
                    r#where,
                    format,
                    max_bytes,
                },
        }) => commands::table::run(
            &commands::table::TableGet {
                path: file,
                note: note.as_deref(),
                index: *index,
                id: id.as_deref(),
                after_heading: after_heading.as_deref(),
                where_filter: r#where.as_deref(),
                format,
                max_bytes: *max_bytes,
            },
            &limits,
        ),
        Some(Command::Search {
            fixed_strings,
            ignore_case,
            limit,
            hidden,
            note,
            context,
            max_bytes,
            query,
            paths,
        }) => commands::search::run(
            query,
            &commands::search::SearchOptions {
                fixed_strings: *fixed_strings,
                ignore_case: *ignore_case,
                limit: *limit,
                hidden: *hidden,
                note: note.as_deref(),
                context: *context,
                max_bytes: *max_bytes,
                paths,
            },
            &limits,
        )
        .map(Output::Json),
        Some(Command::Query {
            predicates,
            hidden,
            limit,
            max_bytes,
            cursor,
            format,
            paths,
        }) => {
            if !matches!(format.as_str(), "json" | "text") {
                Err(UmError::usage("query --format must be `json` or `text`"))
            } else {
                commands::query::run(
                    &commands::query::QueryOptions {
                        predicates,
                        paths,
                        hidden: *hidden,
                        limit: *limit,
                        max_bytes: *max_bytes,
                        cursor: cursor.as_deref(),
                        format,
                        pretty: cli.pretty,
                    },
                    &limits,
                )
                .map(|value| {
                    if format == "text" {
                        Output::Text(commands::query::render_text(&value))
                    } else {
                        Output::Json(value)
                    }
                })
            }
        }
        Some(Command::Read {
            file,
            note,
            format,
            with_anchors,
            max_bytes,
            cursor,
        }) => commands::read::run(
            file,
            note.as_deref(),
            format,
            *with_anchors,
            *max_bytes,
            cursor.as_deref(),
            &limits,
        ),
        Some(Command::Validate {
            schema,
            strict,
            hidden,
            paths,
        }) => commands::validate::run(paths, *strict, schema.as_deref(), *hidden, &limits)
            .map(Output::Json),
        Some(Command::Schema { schema, r#type }) => {
            commands::schema::run(schema.as_deref(), r#type.as_deref(), &limits).map(Output::Json)
        }
        Some(Command::MigrateIds {
            schema,
            file,
            note,
            dry_run,
        }) => {
            let filters = if note.is_empty() {
                None
            } else {
                Some(note.clone())
            };
            match file.extension().and_then(|e| e.to_str()) {
                Some(ext) if ext.eq_ignore_ascii_case("um") => commands::migrate_ids::run_um(
                    file,
                    filters.as_deref(),
                    schema.as_deref(),
                    *dry_run,
                    &limits,
                )
                .map(Output::Json),
                Some(ext) if ext.eq_ignore_ascii_case("note") => {
                    if filters.is_some() {
                        Err(UmError::usage(
                            "--note is not allowed for a .note file (it holds a single document)",
                        ))
                    } else {
                        commands::migrate_ids::run_note(file, schema.as_deref(), *dry_run, &limits)
                            .map(Output::Json)
                    }
                }
                _ => Err(UmError::new(
                    insum_core::ErrorCode::PathNotFound,
                    format!("no .um or .note document at {}", file.display()),
                )),
            }
        }
        Some(Command::Create {
            file,
            title,
            props,
            schema,
            dry_run,
        }) => {
            insum_core::create::create_um(file, title, props, schema.as_deref(), *dry_run, &limits)
                .map(Output::Json)
        }
        Some(Command::Page {
            action:
                PageAction::Rename {
                    file,
                    note,
                    title,
                    base_note_rev,
                    schema,
                    dry_run,
                },
        }) => insum_core::page_rename::rename(
            file,
            note,
            title,
            base_note_rev,
            schema.as_deref(),
            *dry_run,
            &limits,
        )
        .map(Output::Json),
        Some(Command::Page {
            action:
                PageAction::Add {
                    file,
                    input,
                    schema,
                    dry_run,
                },
        }) => {
            commands::page::add(file, input, schema.as_deref(), *dry_run, &limits).map(Output::Json)
        }
        Some(Command::Apply {
            file,
            schema,
            ops,
            dry_run,
            if_match,
        }) => commands::apply::read_ops(ops, &limits).and_then(|package| {
            match file.extension().and_then(|e| e.to_str()) {
                Some(ext) if ext.eq_ignore_ascii_case("um") => commands::apply::run_um(
                    file,
                    &package,
                    if_match.as_deref(),
                    schema.as_deref(),
                    *dry_run,
                    &limits,
                )
                .map(Output::Json),
                Some(ext) if ext.eq_ignore_ascii_case("note") => commands::apply::run_note(
                    file,
                    &package,
                    if_match.as_deref(),
                    schema.as_deref(),
                    *dry_run,
                    &limits,
                )
                .map(Output::Json),
                _ => Err(UmError::new(
                    insum_core::ErrorCode::PathNotFound,
                    format!("no .um or .note document at {}", file.display()),
                )),
            }
        }),
        Some(Command::History {
            file,
            note,
            limit,
            format,
            max_bytes,
        }) => commands::history::run(file, note.as_deref(), *limit, format, *max_bytes, &limits),
    };

    match result {
        Ok(Output::Json(value)) => print_json(&value, cli.pretty),
        Ok(Output::Text(text)) => write_stdout(text.as_bytes()),
        Err(err) => fail(&err, cli.pretty),
    }
}

/// Preserve the historical `insum --schema PATH COMMAND` spelling while
/// keeping the option scoped to schema-aware subcommands in clap's help.
fn normalize_schema_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;

    let args: Vec<OsString> = args.into_iter().collect();
    let root_commands = [
        "export",
        "ls",
        "props",
        "tree",
        "block",
        "table",
        "search",
        "query",
        "read",
        "validate",
        "schema",
        "migrate-ids",
        "page",
        "create",
        "apply",
        "history",
    ];
    let mut schema_args = Vec::new();
    let mut removed = vec![false; args.len()];
    let mut i = 1;
    let mut command_index = None;
    while i < args.len() {
        let Some(token) = args[i].to_str() else { break };
        if token == "--" {
            break;
        }
        if token == "--schema" {
            if let Some(value) = args.get(i + 1) {
                schema_args.extend([args[i].clone(), value.clone()]);
                removed[i] = true;
                removed[i + 1] = true;
                i += 2;
            } else {
                break;
            }
            continue;
        }
        if token.starts_with("--schema=") {
            schema_args.push(args[i].clone());
            removed[i] = true;
            i += 1;
            continue;
        }
        if token.starts_with('-') {
            // These global switches take no value. Other options before a
            // subcommand are invalid anyway, so skip a following token as
            // their potential value instead of mistaking it for a command.
            let takes_value = !matches!(token, "--pretty" | "--version" | "--help" | "-h");
            i += 1 + usize::from(takes_value && !token.contains('='));
            continue;
        }
        if root_commands.contains(&token) {
            command_index = Some(i);
        }
        break;
    }
    let Some(command_index) = command_index else {
        return args;
    };
    let command = args[command_index].to_string_lossy().into_owned();
    let schema_supported = matches!(
        command.as_str(),
        "schema" | "validate" | "migrate-ids" | "page" | "create" | "apply"
    );
    if !schema_supported || schema_args.is_empty() {
        return args;
    }
    let mut action_index = command_index + 1;
    if command == "page" {
        while args.get(action_index).is_some_and(|arg| arg == "--pretty") {
            action_index += 1;
        }
    }
    let insertion_index = if command == "page"
        && args
            .get(action_index)
            .is_some_and(|arg| arg == "add" || arg == "rename")
    {
        action_index + 1
    } else {
        command_index + 1
    };

    let mut normalized = Vec::with_capacity(args.len());
    for (index, arg) in args.into_iter().enumerate() {
        if index == insertion_index {
            normalized.append(&mut schema_args);
        }
        if removed[index] {
            continue;
        }
        normalized.push(arg);
    }
    if insertion_index >= removed.len() {
        normalized.append(&mut schema_args);
    }
    normalized
}

/// The `--version` payload: `cli_version`, supported `api_versions`, UM
/// versions. `api_version` is included per
fn version_json() -> serde_json::Value {
    serde_json::json!({
        "api_version": API_VERSION,
        "cli_version": CLI_VERSION,
        "api_versions": [API_VERSION],
        "um_versions": UM_VERSIONS,
    })
}

/// Print exactly one JSON document plus a newline to stdout.
fn print_json(value: &serde_json::Value, pretty: bool) {
    let result = if pretty {
        writeln!(io::stdout().lock(), "{value:#}")
    } else {
        writeln!(io::stdout().lock(), "{value}")
    };
    handle_stdout_result(result);
}

fn write_stdout(bytes: &[u8]) {
    handle_stdout_result(write_bytes(&mut io::stdout().lock(), bytes));
}

fn handle_stdout_result(result: io::Result<()>) {
    if let Err(err) = result {
        if err.kind() != io::ErrorKind::BrokenPipe {
            let diagnostic = format!("insum: failed to write stdout: {err}\n");
            let _ = write_bytes(&mut io::stderr().lock(), diagnostic.as_bytes());
        }
        std::process::exit(write_error_exit_code(&err));
    }
}

fn write_stderr(bytes: &[u8], success_exit_code: i32) -> ! {
    match write_bytes(&mut io::stderr().lock(), bytes) {
        Ok(()) => std::process::exit(success_exit_code),
        Err(err) => std::process::exit(write_error_exit_code(&err)),
    }
}

fn write_error_exit_code(err: &io::Error) -> i32 {
    if err.kind() == io::ErrorKind::BrokenPipe {
        #[cfg(unix)]
        return 128 + 13;
    }
    1
}

fn write_bytes(writer: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    writer.write_all(bytes)
}

/// Print the error envelope to stderr, stdout stays empty, exit per
fn fail(err: &UmError, pretty: bool) -> ! {
    let envelope = err.envelope();
    let rendered = if pretty {
        serde_json::to_string_pretty(&envelope).expect("error envelope serializes")
    } else {
        serde_json::to_string(&envelope).expect("error envelope serializes")
    };
    write_stderr(format!("{rendered}\n").as_bytes(), err.code.exit_code());
}

/// clap-level failures: help goes to stdout (exit 0), argument errors become
/// JSON USAGE errors on stderr (exit 2,/).
fn exit_with_clap_error(err: clap::Error) -> ! {
    use clap::error::ErrorKind::*;

    match err.kind() {
        DisplayHelp | DisplayHelpOnMissingArgumentOrSubcommand => {
            let mut bytes = err.to_string().into_bytes();
            bytes.push(b'\n');
            write_stdout(&bytes);
            std::process::exit(0);
        }
        DisplayVersion => {
            let mut bytes = err.to_string().into_bytes();
            bytes.push(b'\n');
            write_stdout(&bytes);
            std::process::exit(0);
        }
        _ => {
            // Honor --pretty even on a failed parse (it only
            // changes formatting).
            let pretty = std::env::args_os().any(|arg| arg == "--pretty");
            let usage = UmError::usage(err.to_string().trim_end());
            fail(&usage, pretty);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_json_has_contract_fields() {
        let v = version_json();
        assert_eq!(v["api_version"], 1);
        assert_eq!(v["cli_version"], CLI_VERSION);
        assert_eq!(v["api_versions"], serde_json::json!([1]));
        assert_eq!(v["um_versions"], serde_json::json!([1]));
    }

    #[test]
    fn output_write_errors_remain_distinguishable() {
        struct FailingWriter(io::ErrorKind);
        impl Write for FailingWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(self.0, "injected"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let broken_pipe =
            write_bytes(&mut FailingWriter(io::ErrorKind::BrokenPipe), b"output").unwrap_err();
        assert_eq!(broken_pipe.kind(), io::ErrorKind::BrokenPipe);
        let disk_error = write_bytes(
            &mut FailingWriter(io::ErrorKind::PermissionDenied),
            b"output",
        )
        .unwrap_err();
        assert_eq!(disk_error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(write_error_exit_code(&disk_error), 1);
        #[cfg(unix)]
        assert_eq!(write_error_exit_code(&broken_pipe), 141);
        #[cfg(not(unix))]
        assert_eq!(write_error_exit_code(&broken_pipe), 1);
    }

    #[test]
    fn schema_argument_normalization_skips_option_values_and_preserves_delimiter() {
        use std::ffi::OsString;

        let normalize = |args: &[&str]| {
            normalize_schema_args(args.iter().map(OsString::from))
                .into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            normalize(&["insum", "--schema", "schema", "validate", "--help"]),
            ["insum", "validate", "--schema", "schema", "--help"]
        );
        assert_eq!(
            normalize(&["insum", "--schema=custom.json", "page", "add", "x.um"]),
            ["insum", "page", "add", "--schema=custom.json", "x.um"]
        );
        assert_eq!(
            normalize(&[
                "insum",
                "--schema",
                "schema.json",
                "page",
                "--pretty",
                "add",
                "x.um"
            ]),
            [
                "insum",
                "page",
                "--pretty",
                "add",
                "--schema",
                "schema.json",
                "x.um"
            ]
        );
        assert_eq!(
            normalize(&["insum", "--", "validate", "--help"]),
            ["insum", "--", "validate", "--help"]
        );
    }
}
