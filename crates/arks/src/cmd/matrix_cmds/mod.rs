//! High-traffic Missing pin commands (matrix fill toward [[sot:root/cli-git-help-matrix]]).
//!
//! Cite: pin git 2.39.5 man pages; survey [[research:root/20261111034805]].

use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags, work_tree};
use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

include!("metadata.rs");
include!("objects.rs");
include!("ops.rs");

