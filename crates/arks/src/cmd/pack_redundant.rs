//! `arks pack-redundant` names the packs that may be deleted.
//!
//! Its output goes to `xargs rm`, so a pack is named only when each of its objects is in a pack
//! that stays, as far as the `.idx` files say. As in git, no `.pack` is read.
//!
//! Cite: <https://git-scm.com/docs/git-pack-redundant>.

use super::pathspec_args::shown;
use crate::error::{CliError, CliResult};
use crate::util::{asked_git_dir, cwd, open_repo};
use arks_oid::Oid;
use arks_repo::Repository;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, ErrorKind, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const USAGE: &str =
    "usage: git pack-redundant [--verbose] [--alt-odb] (--all | <pack-filename>...)";

/// A pack name on the command line has at least the length of a SHA-1 name.
const SHORTEST_NAME: usize = 40;

/// What the user asked for.
#[derive(Default)]
struct Asked {
    all: bool,
    alternates: bool,
    verbose: bool,
    still_used: bool,
    names: Vec<String>,
}

impl Asked {
    /// Whether the packs of the alternates make a difference.
    fn uses_alternates(&self) -> bool {
        self.alternates || self.verbose
    }
}

fn read_arguments(args: &[String]) -> CliResult<Asked> {
    let mut asked = Asked::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--all" => asked.all = true,
            "--alt-odb" => asked.alternates = true,
            "--verbose" => asked.verbose = true,
            "--i-still-use-this" => asked.still_used = true,
            "--" => asked.names.extend(rest.by_ref().cloned()),
            option if option.starts_with('-') => {
                return Err(CliError::Exit(129, USAGE.into()));
            }
            name => asked.names.push(name.into()),
        }
    }
    Ok(asked)
}

/// A pack that is there. Its `.idx` may still be one that cannot be used.
struct Listed {
    /// The file name without its extension.
    name: String,
    dir: PathBuf,
    /// `dir` in messages.
    shown: PathBuf,
    /// When the `.pack` was written, in seconds.
    written: u64,
    /// The size of the `.pack`.
    bytes: u64,
}

/// A pack as its `.idx` describes it.
struct Pack {
    /// The file name without its extension.
    name: String,
    /// Of both files.
    bytes: u64,
    objects: Vec<Oid>,
}

/// The objects in the `.idx` with the content `index`. The error is git's, where `path` is not
/// named yet.
///
/// Cite: <https://git-scm.com/docs/gitformat-pack> (pack-*.idx files).
fn objects_in(index: &[u8], repo: &Repository) -> Result<Vec<Oid>, String> {
    const FANOUT: usize = 256 * 4;
    let hash_len = repo.object_format().digest_len();
    if index.len() < FANOUT + 2 * hash_len {
        return Err("index file {} is too small".into());
    }
    let word = |at: usize| {
        let word = index.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(word))
    };
    let is_new = index.starts_with(b"\xfftOc");
    let version = if is_new { word(4).unwrap_or(0) } else { 1 };
    if is_new && version != 2 {
        return Err(format!(
            "index file {{}} is version {version} and is not supported by this binary (try upgrading GIT to a newer version)"
        ));
    }
    let fanout_at = if is_new { 8 } else { 0 };
    let fanout: Vec<u32> = (0..256).map_while(|n| word(fanout_at + n * 4)).collect();
    if !fanout.is_sorted() {
        return Err("non-monotonic index {}".into());
    }
    let wrong_size = || format!("wrong index v{version} file size in {{}}");
    let count = fanout.get(255).ok_or_else(wrong_size)?;
    let count = usize::try_from(*count).map_err(|_| wrong_size())?;
    let start = fanout_at + FANOUT;
    // Version 1 has rows of an offset and a name. Version 2 has all names first, then a checksum
    // and an offset for each, and up to one large offset for each but the first.
    let row = hash_len + if is_new { 8 } else { 4 };
    let least = count
        .checked_mul(row)
        .map(|rows| start + rows + 2 * hash_len);
    let large = if is_new {
        count.saturating_sub(1).saturating_mul(8)
    } else {
        0
    };
    let least = least.filter(|least| (*least..=least.saturating_add(large)).contains(&index.len()));
    least.ok_or_else(wrong_size)?;
    let name = |n: usize| {
        let at = start + if is_new { n * hash_len } else { n * row + 4 };
        Oid::from_bytes(repo.oid_kind(), index.get(at..at + hash_len)?).ok()
    };
    (0..count).map(|n| name(n).ok_or_else(wrong_size)).collect()
}

/// The packs in the directory `dir` that have both files, the newest first; of the same second in
/// the order of the directory, as measured with git 2.56.1. `shown` is its name in messages.
fn packs_in(dir: &Path, shown: &Path) -> CliResult<Vec<Listed>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut packs = Vec::new();
    for entry in entries {
        let file = entry?.file_name();
        let Some(name) = file.to_str().and_then(|file| file.strip_suffix(".idx")) else {
            continue;
        };
        let pack = fs::metadata(dir.join(format!("{name}.pack")));
        let Some(pack) = pack.ok().filter(fs::Metadata::is_file) else {
            continue;
        };
        let written = pack.modified().ok();
        packs.push(Listed {
            name: name.into(),
            dir: dir.into(),
            shown: shown.into(),
            written: written
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_secs()),
            bytes: pack.len(),
        });
    }
    packs.sort_by_key(|pack| Reverse(pack.written));
    Ok(packs)
}

impl Listed {
    /// As in git, a name on the command line is any part of the path that is long enough.
    fn is_named(&self, name: &str) -> bool {
        let path = format!("{}/{}.pack", self.shown.display(), self.name);
        path.contains(name)
    }

    /// Read the `.idx`. One that cannot be used is reported, and the pack is left out: git does
    /// so only for a pack that it uses.
    fn read(&self, repo: &Repository) -> Option<Pack> {
        let file = format!("{}.idx", self.name);
        let index = fs::read(self.dir.join(&file)).ok()?;
        match objects_in(&index, repo) {
            Err(why) => {
                let path = format!("{}/{file}", self.shown.display());
                eprintln!("error: {}", why.replace("{}", &path));
                None
            }
            Ok(objects) => Some(Pack {
                name: self.name.clone(),
                bytes: self.bytes + index.len() as u64,
                objects,
            }),
        }
    }
}

/// The packs of the alternates, in the order in which these are listed.
fn packs_of_alternates(repo: &Repository) -> CliResult<Vec<Listed>> {
    let mut found = Vec::new();
    let mut seen = HashSet::from([repo.store().objects_dir().to_path_buf()]);
    let mut stores: Vec<_> = repo.store().alternate_stores().iter().rev().collect();
    while let Some(store) = stores.pop() {
        if seen.insert(store.objects_dir().to_path_buf()) {
            let dir = store.objects_dir().join("pack");
            found.extend(packs_in(&dir, &as_git_writes(dir.clone()))?);
            stores.extend(store.alternate_stores().iter().rev());
        }
    }
    Ok(found)
}

/// The packs that the names on the command line stand for, the last name first: those of the
/// `local` ones and, where no local one fits, those of `elsewhere`, which are read only when
/// `asked` needs them.
fn named(
    asked: &Asked,
    local: &[Listed],
    elsewhere: &[Listed],
    repo: &Repository,
) -> CliResult<(Vec<Pack>, Vec<Pack>)> {
    let (mut packs, mut others) = (Vec::new(), Vec::new());
    let (mut seen, mut seen_elsewhere) = (HashSet::new(), HashSet::new());
    for name in &asked.names {
        if name.len() < SHORTEST_NAME {
            return Err(CliError::fatal(format!("Bad pack filename: {name}")));
        }
        if let Some(n) = local.iter().position(|pack| pack.is_named(name)) {
            if !seen.contains(&n)
                && let Some(pack) = local[n].read(repo)
            {
                seen.insert(n);
                packs.push(pack);
            }
        } else if let Some(n) = elsewhere.iter().position(|pack| pack.is_named(name)) {
            if asked.uses_alternates()
                && !seen_elsewhere.contains(&n)
                && let Some(pack) = elsewhere[n].read(repo)
            {
                seen_elsewhere.insert(n);
                others.push(pack);
            }
        } else {
            return Err(CliError::fatal(format!(
                "Filename {name} not found in packed_git"
            )));
        }
    }
    packs.reverse();
    Ok((packs, others))
}

/// The objects on standard input, one at the start of each line: they need not be in a pack.
fn ignored(repo: &Repository) -> CliResult<HashSet<Oid>> {
    let mut found = HashSet::new();
    let input = io::stdin();
    if input.is_terminal() {
        return Ok(found);
    }
    let length = 2 * repo.object_format().digest_len();
    let (mut input, mut line) = (input.lock(), Vec::new());
    while input.read_until(b'\n', &mut line)? > 0 {
        let id = line.get(..length).and_then(|id| str::from_utf8(id).ok());
        let Some(id) = id.and_then(|id| Oid::from_hex(id).ok()) else {
            let line = String::from_utf8_lossy(&line);
            return Err(CliError::fatal(format!("Bad object ID on stdin: {line}")));
        };
        found.insert(id);
        line.clear();
    }
    Ok(found)
}

/// Which packs stay.
struct Choice {
    /// For each pack, in their order.
    stays: Vec<bool>,
    /// The numbers of those that stay, as they were chosen.
    chosen: Vec<usize>,
    /// How many objects had to be in one of them.
    considered: usize,
}

/// Choose the packs that stay, so that each object is in one of them but the `ignored` ones.
///
/// A pack with an object that no other pack has stays. Then the pack is added that has the most
/// of what is still missing, until nothing is. Of several it is the one with the most objects,
/// then the one that came first in the round before, and at the start the last of `packs`:
/// measured with git 2.43.0 and 2.56.1.
///
/// The objects `elsewhere`, in packs of alternates, are ignored too when `asked` says so. With
/// `--verbose` alone git ignores them only where they are all that is missing.
fn choose(
    packs: &[Pack],
    ignored: &HashSet<Oid>,
    elsewhere: &HashSet<Oid>,
    asked: &Asked,
) -> Choice {
    let is_needed =
        |oid: &&Oid| !ignored.contains(oid) && !(asked.alternates && elsewhere.contains(oid));
    let mut copies: HashMap<Oid, usize> = HashMap::new();
    for oid in packs
        .iter()
        .flat_map(|pack| &pack.objects)
        .filter(is_needed)
    {
        *copies.entry(*oid).or_default() += 1;
    }
    let only_here = |oid: &Oid| copies.get(oid) == Some(&1);
    let mut stays: Vec<bool> = packs
        .iter()
        .map(|pack| packs.len() > 1 && pack.objects.iter().any(only_here))
        .collect();

    let mut missing: HashSet<Oid> = copies.keys().copied().collect();
    if asked.verbose {
        missing.retain(|oid| !elsewhere.contains(oid));
    }
    let considered = missing.len();
    let of_required = packs.iter().zip(&stays).filter(|(_, stays)| **stays);
    for oid in of_required.flat_map(|(pack, _)| &pack.objects) {
        missing.remove(oid);
    }
    if !missing.is_empty() && asked.verbose {
        missing.extend(copies.keys().filter(|oid| elsewhere.contains(oid)));
    }

    let mut chosen: Vec<usize> = (0..packs.len()).filter(|n| stays[*n]).collect();
    let mut left: Vec<usize> = (0..packs.len()).rev().filter(|n| !stays[*n]).collect();
    left.sort_by_key(|n| Reverse(packs[*n].objects.len()));
    while !missing.is_empty() {
        left.sort_by_cached_key(|n| {
            let objects = &packs[*n].objects;
            let of_it = objects.iter().filter(|oid| missing.contains(oid));
            Reverse((of_it.count(), objects.len()))
        });
        if left.is_empty() {
            break;
        }
        let best = left.remove(0);
        let before = missing.len();
        for oid in &packs[best].objects {
            missing.remove(oid);
        }
        if missing.len() == before {
            break;
        }
        stays[best] = true;
        chosen.push(best);
    }
    Choice {
        stays,
        chosen,
        considered,
    }
}

/// `dir` as Git for Windows writes it, `C:/r`; elsewhere as it is, byte by byte.
fn as_git_writes(dir: PathBuf) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(shown(&dir))
    } else {
        dir
    }
}

/// The directory of the local packs as git shows it: from the top of the work tree or from the
/// directory that is named or used as the repository, else the whole path.
fn shown_pack_dir(repo: &Repository) -> CliResult<PathBuf> {
    let (common, here) = (repo.common_dir(), cwd()?);
    // On Windows a directory has several absolute names, and only this one is the same for all.
    let real = |dir: &Path| fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let is_common = |dir: &Path| real(dir) == real(common);
    let named = asked_git_dir().filter(|dir| !dir.as_os_str().is_empty());
    let git_dir = if let Some(named) = named {
        is_common(&here.join(&named)).then_some(named)
    } else if is_common(&here) {
        Some(PathBuf::from("."))
    } else {
        let below = real(&here).starts_with(real(common));
        let top = repo.work_tree().filter(|_| !below);
        top.filter(|top| is_common(&top.join(".git")))
            .map(|_| PathBuf::from(".git"))
    };
    let objects = git_dir.map(|dir| dir.join("objects"));
    let objects = objects.unwrap_or_else(|| repo.store().objects_dir().to_path_buf());
    Ok(as_git_writes(objects.join("pack")))
}

/// The statistics of `--verbose`, with the pack that was chosen last first, as in git.
fn report(packs: &[Pack], choice: &Choice, elsewhere: usize, shown: &Path) {
    let mut copies: HashMap<Oid, u64> = HashMap::new();
    let mut kept = 0;
    eprintln!("There are {elsewhere} packs available in alt-odbs.");
    eprintln!("The smallest (bytewise) set of packs is:");
    for pack in choice.chosen.iter().rev().map(|n| &packs[*n]) {
        kept += pack.bytes;
        for oid in &pack.objects {
            *copies.entry(*oid).or_default() += 1;
        }
        eprintln!("\t{}/{}.pack", shown.display(), pack.name);
    }
    let redundant = packs.iter().map(|pack| pack.bytes).sum::<u64>() - kept;
    // Each two packs that have an object in common count once for it.
    let twice: u64 = copies.values().map(|n| n * (n - 1) / 2).sum();
    eprintln!(
        "containing {twice} duplicate objects with a total size of {}kb.",
        kept / 1024
    );
    eprintln!(
        "A total of {} unique objects were considered.",
        choice.considered
    );
    eprintln!("Redundant packs (with indexes):");
    eprintln!("{}MB of redundant packs in total.", redundant / (1 << 20));
}

/// The command as Git has it: without `--i-still-use-this` it refuses to run.
pub fn cmd_pack_redundant(args: &[String]) -> CliResult<()> {
    if args == ["-h"] {
        println!("{USAGE}");
        return Ok(());
    }
    let repo = open_repo()?;
    let asked = read_arguments(args)?;
    if !asked.still_used {
        return Err(CliError::fatal(
            "refusing to run without --i-still-use-this",
        ));
    }
    let shown = shown_pack_dir(&repo)?;
    let local = packs_in(&repo.store().objects_dir().join("pack"), &shown)?;
    let elsewhere = packs_of_alternates(&repo)?;
    let (packs, elsewhere) = if asked.all {
        // The oldest is printed first.
        let read = |listed: &[Listed]| -> Vec<Pack> {
            listed.iter().filter_map(|pack| pack.read(&repo)).collect()
        };
        let mut packs = read(&local);
        packs.reverse();
        let used = if asked.uses_alternates() {
            &elsewhere[..]
        } else {
            &[]
        };
        (packs, read(used))
    } else {
        named(&asked, &local, &elsewhere, &repo)?
    };
    if packs.is_empty() {
        return Err(CliError::fatal("Zero packs found!"));
    }

    let ignored = ignored(&repo)?;
    let others = elsewhere.iter().flat_map(|pack| &pack.objects);
    let choice = choose(&packs, &ignored, &others.copied().collect(), &asked);
    if asked.verbose {
        report(&packs, &choice, elsewhere.len(), &shown);
    }

    let mut output = Vec::new();
    for (pack, _) in packs
        .iter()
        .zip(&choice.stays)
        .filter(|(_, stays)| !**stays)
    {
        for extension in ["idx", "pack"] {
            output.extend(shown.as_os_str().as_encoded_bytes());
            output.extend(format!("/{}.{extension}\n", pack.name).bytes());
        }
    }
    io::stdout().write_all(&output)?;
    Ok(())
}
