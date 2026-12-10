//! AST definitions for Kinetic Revsets and Filesets.

/// Parsed and optimizable Revset abstract syntax tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevsetExpr {
    /// Working-copy draft revision `@`.
    WorkingCopy,
    /// Bare or quoted revision symbol (branch/bookmark, tag, OID prefix, ChangeUid prefix).
    Symbol(String),
    /// All visible revisions (`all()`).
    All,
    /// Empty set (`none()`).
    None,
    /// Primary trunk anchor (`trunk()`).
    Trunk,
    /// Mutable revisions (`mutable()` = not ancestors of `trunk()` and not Public).
    Mutable,
    /// Immutable revisions (`immutable()` = ancestors of `trunk()` or Public).
    Immutable,
    /// Direct parents (`x-`).
    Parents(Box<RevsetExpr>),
    /// Direct children (`x+`).
    Children(Box<RevsetExpr>),
    /// Ancestors inclusive (`::x`).
    Ancestors(Box<RevsetExpr>),
    /// Descendants inclusive (`x::`).
    Descendants(Box<RevsetExpr>),
    /// Range `x..y` (`::y & ~::x`).
    Range(Box<RevsetExpr>, Box<RevsetExpr>),
    /// DAG range `x::y` (`x:: & ::y`).
    DagRange(Box<RevsetExpr>, Box<RevsetExpr>),
    /// Union (`x | y`).
    Union(Box<RevsetExpr>, Box<RevsetExpr>),
    /// Intersection (`x & y`).
    Intersection(Box<RevsetExpr>, Box<RevsetExpr>),
    /// Complement (`~x` = `all() & ~x`).
    Not(Box<RevsetExpr>),
    /// Difference (`x ~ y` = `x & ~y`).
    Difference(Box<RevsetExpr>, Box<RevsetExpr>),
    /// `heads([x])` — maximal elements with no children in `x`.
    Heads(Box<RevsetExpr>),
    /// `roots([x])` — minimal elements with no parents in `x`.
    Roots(Box<RevsetExpr>),
    /// `conflicts()` — revisions with unresolved algebraic conflict manifests.
    Conflicts,
    /// `divergent()` — revisions whose `ChangeUid` maps to >1 active visible commits.
    Divergent,
    /// `mine()` — revisions authored by the configured local user.
    Mine,
    /// `author(pat)` — substring/glob match on commit author name or email.
    Author(String),
    /// `description(pat)` — substring/glob match on commit message.
    Description(String),
    /// `file(fileset)` — revisions touching at least one path matching `fileset`.
    File(FilesetExpr),
    /// `bookmark([pat])` — revisions pointed to by bookmarks/branches matching optional glob.
    Bookmark(Option<String>),
    /// `lane(name)` — head commit of the named virtual lane; `lanes()` — heads of all lanes.
    Lane(Option<String>),
    /// `change(uid)` — revisions matching a `ChangeUid` prefix or exact Crockford Base32 ID.
    Change(String),
    /// `agent(id)` — revisions with agent provenance matching `id` glob (e.g. `"*"`, `"codex"`).
    Agent(String),
    /// `verified()` — revisions carrying at least one passing verified attestation.
    Verified,
    /// `unverified()` — revisions without a passing verified attestation.
    Unverified,
    /// `leased()` — revisions currently covered by an active `arks-lease v2` intent lease.
    Leased,
}

/// Parsed Fileset boolean pattern AST (`src/** & ~**/*.generated.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesetExpr {
    All,
    None,
    /// Exact repo-relative prefix (`root:src/auth`).
    RootPrefix(String),
    /// Path glob (`src/**/*.rs`).
    Glob(String),
    Union(Box<FilesetExpr>, Box<FilesetExpr>),
    Intersection(Box<FilesetExpr>, Box<FilesetExpr>),
    Not(Box<FilesetExpr>),
    Difference(Box<FilesetExpr>, Box<FilesetExpr>),
}
