//! Packfile, pack index, multi-pack-index, and reachability bitmap codec.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>,
//! <https://git-scm.com/docs/gitformat-chunk>,
//! <https://git-scm.com/docs/git-pack-objects>
//! Cite: `.spec/sot/arks-pack.sot.md`,
//! `.spec/research/20261108071913-git-objects-pack.research.md`
//!
//! No `gix`. No product-path `git`.

#![forbid(unsafe_code)]

mod bitmap;
mod bundle;
mod checksum;
mod delta;
mod error;
mod idx;
mod midx;
mod name_hash;
mod pack;
mod writer;

pub use bitmap::{
    BITMAP_OPT_FULL_DAG, BITMAP_OPT_HASH_CACHE, BITMAP_OPT_LOOKUP_TABLE, BITMAP_OPT_PSEUDO_MERGES,
    BitSet, BitmapIndex, MAX_XOR_CHAIN, PackBitmap, RevIndexView, decode_ewah_at,
};
pub use bundle::{BundleFile, encode_bundle, parse_bundle};
pub use delta::DeltaIndex;
pub use error::PackError;
pub use idx::{PackIndex, PackIndexEntry, PackIndexView};
pub use midx::MultiPackIndex;
pub use name_hash::{
    NameHashVersion, pack_name_hash, pack_name_hash_v1_extend, pack_name_hash_v2_combine,
    pack_name_hash_v2_dir_extend,
};
pub use pack::{
    DecodedPack, EncodedPack, PackEnd, PackReader, ResolvedObject, ReusableFileEntry,
    ReusablePackEntry, ReusableRepr, scan_reusable_entries, scan_reusable_entries_file,
};
pub use writer::{
    PackCompressor, PackWriter, StreamedPack, StreamingPackWriter, WrittenPack, create_delta,
    encode_idx_v1, encode_mtimes, encode_rev, trailer,
};

#[cfg(test)]
mod tests;
