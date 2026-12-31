//! insum-core — core library of the `insum` CLI.
//!
//! Owns everything that is not command-line plumbing: reading `.um` ZIP
//! containers and `.note` documents, the manifest model, JSON traversal,
//! JSON Pointers, note/file revisions, limits, and the error registry
//! (see docs/insum-spec.md). CLI commands must not duplicate this logic.
//!
//! The public behavior contract is summarized in `docs/insum-spec.md`.

pub mod apply;
mod budget;
pub mod canon;
pub mod commit;
pub mod container;
pub mod create;
pub mod error;
pub mod export_versions;
pub mod history;
pub mod limits;
pub mod lock;
pub mod migrate;
pub mod model;
pub mod page;
pub mod page_rename;
pub mod pmschema;
pub mod pointer;
pub mod projection;
pub mod props;
pub mod schema;
pub mod tables;
pub mod validate;

pub use container::{NoteFile, UmContainer};
pub use error::{ErrorCode, UmError};
pub use limits::Limits;
pub use model::{BlockEntry, Doc, Manifest, NoteDescriptor, NoteDoc, traverse};
pub use pointer::{encode_token, resolve, split};
pub use projection::{Projection, escape_comment_value};
pub use props::{
    NoteProperties, PropertyName, PropertyRow, PropertyValue, collect as collect_properties,
};
pub use tables::{ColumnLookup, TableEntry, Tables};
pub use validate::{Diag, NoteValidation, validate_note_doc, validate_note_doc_with_schema};
