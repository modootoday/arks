//! The pack that `index-pack` reads.

use super::Opts;
use crate::error::{CliError, CliResult};
use crate::util::FORMAT;
use arks_hash::ObjectFormat;
use arks_object::RawObject;
use arks_oid::Oid;
use arks_pack::{DecodedPack, PackEnd, PackError, PackWriter};
use arks_repo::Repository;
use std::fs;
use std::io::{Read, Write};

/// The signature, the version and the count of objects.
const HEADER: usize = 12;

pub(super) struct Input {
    pub(super) bytes: Vec<u8>,
    pub(super) pack: DecodedPack,
    /// What came after the pack.
    pub(super) rest: Vec<u8>,
}

/// Read the whole pack and resolve its deltas. `new` is the file that a pack from standard input
/// goes to; what was read stays there when the pack is refused.
pub(super) fn input(
    o: &Opts,
    repo: Option<&Repository>,
    new: Option<fs::File>,
) -> CliResult<Input> {
    let format = o.format.or(repo.map(Repository::object_format));
    let format = format.unwrap_or(FORMAT);
    let mut bytes = bytes(o)?;
    if let Some(mut new) = new {
        new.write_all(&bytes)?;
    }
    if bytes.len() < HEADER {
        return Err(CliError::fatal("early EOF"));
    }
    let mut missing = Vec::new();
    let mut taken: Vec<(Oid, RawObject)> = Vec::new();
    let mut base = |oid: &Oid| {
        let found = repo.filter(|_| o.fix_thin);
        let found = found.and_then(|repo| repo.get_object(oid).ok());
        match &found {
            Some(object) => taken.push((*oid, object.clone())),
            None => missing.push(*oid),
        }
        found
    };
    let mut rest = Vec::new();
    let mut read = DecodedPack::decode_with_external_base(&bytes, format, &mut base);
    if let Err(error) = &read
        && !matches!(error, PackError::DeltaBaseMissing)
    {
        match PackEnd::new(format).find(&bytes) {
            Ok(None) => return Err(CliError::fatal("early EOF")),
            Ok(Some(end)) if end < bytes.len() => {
                if !o.stdin {
                    return Err(CliError::fatal("pack has junk at the end"));
                }
                rest = bytes.split_off(end);
                read = DecodedPack::decode_with_external_base(&bytes, format, &mut base);
            }
            Ok(Some(_)) => {}
            Err(error) => return Err(refused(&error, 0)),
        }
    }
    let mut pack = read.map_err(|error| refused(&error, missing.len()))?;
    if !taken.is_empty() {
        bytes = completed(&bytes, &pack, &taken, level(repo)?)?;
        pack = DecodedPack::decode(&bytes, format)?;
    }
    Ok(Input { bytes, pack, rest })
}

fn bytes(o: &Opts) -> CliResult<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some((version, count)) = o.header {
        bytes.extend_from_slice(b"PACK");
        bytes.extend_from_slice(&version.to_be_bytes());
        bytes.extend_from_slice(&count.to_be_bytes());
    }
    let limit = match o.max_size {
        0 => u64::MAX,
        size => size.saturating_add(1),
    };
    match &o.pack {
        Some(pack) if !o.stdin || o.verify => {
            let file = fs::File::open(pack).map_err(|e| {
                let text = e.to_string();
                let reason = text.split(" (os error").next().unwrap_or(&text);
                CliError::fatal(format!("could not open '{pack}' for reading: {reason}"))
            })?;
            file.take(limit).read_to_end(&mut bytes)?;
        }
        _ => {
            std::io::stdin().take(limit).read_to_end(&mut bytes)?;
        }
    }
    if o.max_size > 0 && bytes.len() as u64 > o.max_size {
        return Err(CliError::fatal(format!(
            "pack exceeds maximum allowed size ({})",
            size(o.max_size)
        )));
    }
    Ok(bytes)
}

fn size(bytes: u64) -> String {
    const UNITS: [(&str, u32); 3] = [("GiB", 30), ("MiB", 20), ("KiB", 10)];
    let unit = UNITS.iter().find(|(_, shift)| bytes > 1u64 << *shift);
    match unit {
        Some((unit, shift)) => {
            // Two digits after the point, and the last one is rounded.
            let hundredths = (u128::from(bytes) * 100 + (1u128 << (*shift - 1))) >> *shift;
            format!("{}.{:02} {unit}", hundredths / 100, hundredths % 100)
        }
        None if bytes == 1 => "1 byte".to_string(),
        None => format!("{bytes} bytes"),
    }
}

/// How hard the objects are packed that complete a pack: as those outside of packs. `None` is the
/// usual level of zlib.
fn level(repo: Option<&Repository>) -> CliResult<Option<u32>> {
    let config = arks_config::ConfigSet::load(repo.map(Repository::git_dir));
    let keys = ["core.loosecompression", "core.compression"];
    let Some(value) = keys.iter().find_map(|key| config.get(key)) else {
        return Ok(Some(1));
    };
    match crate::cmd::config::parse_int(&value) {
        Some(-1) => Ok(None),
        Some(level @ 0..=9) => Ok(Some(level as u32)),
        Some(level) => Err(CliError::fatal(format!(
            "bad zlib compression level {level}"
        ))),
        None => Ok(Some(1)),
    }
}

/// A pack with the objects behind it that it has deltas against.
fn completed(
    bytes: &[u8],
    pack: &DecodedPack,
    taken: &[(Oid, RawObject)],
    level: Option<u32>,
) -> CliResult<Vec<u8>> {
    let format: ObjectFormat = pack.format;
    let mut more = PackWriter::new(format, 0, level);
    for (oid, object) in taken {
        more.add_full(*oid, object.kind, &object.payload)?;
    }
    let more = more.finish().pack;
    let digest = format.digest_len();
    let body = &bytes[..bytes.len() - digest];
    let mut whole = Vec::with_capacity(bytes.len() + more.len());
    whole.extend_from_slice(body);
    whole.extend_from_slice(&more[12..more.len() - digest]);
    let count = u32::try_from(pack.objects.len() + taken.len());
    let count = count.map_err(|_| CliError::from(PackError::CountOverflow))?;
    whole[8..12].copy_from_slice(&count.to_be_bytes());
    arks_pack::trailer(&mut whole, format);
    Ok(whole)
}

fn refused(error: &PackError, missing: usize) -> CliError {
    CliError::fatal(match error {
        PackError::Truncated => "early EOF".to_string(),
        PackError::BadPackMagic => "pack signature mismatch".to_string(),
        PackError::UnsupportedPackVersion(version) => format!("pack version {version} unsupported"),
        PackError::PackChecksum => "pack is corrupted (SHA1 mismatch)".to_string(),
        PackError::DeltaBaseMissing => {
            let end = if missing == 1 { "" } else { "s" };
            format!("pack has {missing} unresolved delta{end}")
        }
        other => format!("pack has bad object: {other}"),
    })
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn sizes_as_git_shows_them() {
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(1024), "1024 bytes");
        assert_eq!(size(1100), "1.07 KiB");
        assert_eq!(size(1244), "1.21 KiB");
    }
}
