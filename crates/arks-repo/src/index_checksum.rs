//! What the configuration of a repository says of the index that is written.

use crate::{RepoError, Repository};
use arks_config::{ConfigSet, parse_bool};

impl Repository {
    /// Whether an index gets zeros in the place of its checksum. `index.skipHash` says it, and
    /// without it `feature.manyFiles`, which turns it on. A value that is no boolean is an error,
    /// also of a key that does not decide.
    ///
    /// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-indexskipHash>
    pub fn leaves_out_index_checksum(&self) -> Result<bool, RepoError> {
        let config = ConfigSet::load(Some(self.git_dir()));
        let is_set = |key: &str| {
            let Some(value) = config.get(key) else {
                return Ok(None);
            };
            parse_bool(&value).map(Some).ok_or_else(|| {
                RepoError::Fatal(format!("bad boolean config value '{value}' for '{key}'"))
            })
        };
        let many_files = is_set("feature.manyfiles")?;
        Ok(is_set("index.skiphash")?.or(many_files).unwrap_or(false))
    }
}
