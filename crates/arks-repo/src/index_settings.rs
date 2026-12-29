//! What the configuration of a repository says of the index that is written.

use crate::{RepoError, Repository};
use arks_config::{ConfigSet, config_number, parse_bool};

/// `index.skipHash`, `index.version` and `feature.manyFiles`, which stands in for both.
///
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-indexskipHash>
/// and <https://git-scm.com/docs/git-config#Documentation/git-config.txt-indexversion>.
#[derive(Clone, Copy, Debug)]
pub struct IndexSettings {
    leaves_out_checksum: bool,
    version: Option<i32>,
    has_many_files: bool,
}

const OLDEST: u32 = 2;
const NEWEST: u32 = 4;

impl Repository {
    /// A value that git does not accept is an error, also where the key does not decide.
    pub fn index_settings(&self) -> Result<IndexSettings, RepoError> {
        let config = ConfigSet::load(Some(self.git_dir()));
        let has_many_files = is_set(&config, "feature.manyfiles")?;
        let leaves_out_checksum = is_set(&config, "index.skiphash")?.or(has_many_files);
        Ok(IndexSettings {
            leaves_out_checksum: leaves_out_checksum.unwrap_or(false),
            version: version_in(&config)?,
            has_many_files: has_many_files.unwrap_or(false),
        })
    }
}

impl IndexSettings {
    /// Whether an index gets zeros in the place of its checksum.
    pub fn leaves_out_checksum(self) -> bool {
        self.leaves_out_checksum
    }

    /// The version of an index that is made anew. `GIT_INDEX_VERSION` goes before the
    /// configuration. A number that is no version counts as 2, with a warning.
    pub fn new_version(self) -> u32 {
        let (version, name) = match std::env::var("GIT_INDEX_VERSION") {
            Ok(text) => (config_number(text.as_bytes()).ok(), "GIT_INDEX_VERSION"),
            Err(_) => match self.version {
                Some(version) => (Some(version.into()), "index.version"),
                None if self.has_many_files => return NEWEST,
                None => return OLDEST,
            },
        };
        let version = version.and_then(|version| u32::try_from(version).ok());
        match version.filter(|version| (OLDEST..=NEWEST).contains(version)) {
            Some(version) => version,
            None => {
                eprintln!("warning: {name} set, but the value is invalid.\nUsing version 3");
                OLDEST
            }
        }
    }
}

fn is_set(config: &ConfigSet, key: &str) -> Result<Option<bool>, RepoError> {
    let Some(value) = config.get(key) else {
        return Ok(None);
    };
    parse_bool(&value)
        .map(Some)
        .ok_or_else(|| RepoError::Fatal(format!("bad boolean config value '{value}' for '{key}'")))
}

/// `index.version`; -1 is the same as no value at all.
fn version_in(config: &ConfigSet) -> Result<Option<i32>, RepoError> {
    let key = "index.version";
    let Some(entry) = config.entries().iter().rfind(|entry| entry.key == key) else {
        return Ok(None);
    };
    let value = entry.value.as_deref().unwrap_or_default();
    let version = config_number(value.as_bytes())
        .and_then(|number| i32::try_from(number).map_err(|_| "out of range"))
        .map_err(|why| {
            let file = entry.shown.as_ref();
            let place = file.map_or(String::new(), |file| format!(" in file {file}"));
            let named = format!("bad numeric config value '{value}' for '{key}'{place}");
            RepoError::Fatal(format!("{named}: {why}"))
        })?;
    Ok(Some(version).filter(|version| *version != -1))
}
