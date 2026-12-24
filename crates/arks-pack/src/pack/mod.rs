//! Pack version 2 decode and undeltified encode.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>

mod decode;
mod encode;
mod end;
pub(crate) mod entry;
pub(crate) mod header;
mod reader;
mod reuse;

pub use decode::{DecodedPack, ResolvedObject};
pub use encode::EncodedPack;
pub use end::PackEnd;
pub use reader::PackReader;
pub use reuse::{
    ReusableFileEntry, ReusablePackEntry, ReusableRepr, scan_reusable_entries,
    scan_reusable_entries_file,
};
