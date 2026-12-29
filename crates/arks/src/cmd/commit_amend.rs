//! What `commit --amend` compares with: the commit that it replaces does not count, its
//! first parent does (git-commit(1), "--amend").

use crate::cmd::commit_staged::is_at_head;
use crate::cmd::log_format::read_commit;
use crate::error::{CliError, CliResult};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;

const WOULD_BE_EMPTY: &str = "\
You asked to amend the most recent commit, but doing so would make
it empty. You can repeat your command with --allow-empty, or you can
remove the commit entirely with \"git reset HEAD^\".";

/// The commit that a status compares the index with; `None` stands for no files.
pub(crate) fn status_base(repo: &Repository, amend: bool) -> CliResult<Option<Oid>> {
    let head = repo.head_oid().ok();
    match head.filter(|_| amend) {
        Some(head) => Ok(read_commit(repo, &head)?.parents.first().copied()),
        None if head.is_some_and(|head| repo.get_object(&head).is_err()) => {
            Err(CliError::fatal("bad object HEAD"))
        }
        None => Ok(head),
    }
}

/// Would a commit of `tree` change nothing? With `amended` it takes the place of that
/// commit; a merge may stay without a change. `no_file`: there is no file in `tree`.
pub(super) fn leaves_nothing(
    repo: &Repository,
    amended: Option<Oid>,
    tree: Oid,
    no_file: bool,
) -> CliResult<bool> {
    let Some(amended) = amended else {
        return is_at_head(repo, tree, no_file);
    };
    match read_commit(repo, &amended)?.parents[..] {
        [] => Ok(no_file),
        [parent] => Ok(read_commit(repo, &parent)?.tree == tree),
        _ => Ok(false),
    }
}

/// The status in place of the commit that would change nothing.
pub(super) fn show_nothing(amend: bool) -> CliResult<()> {
    if !amend {
        return crate::cmd::core::cmd_status(&[]);
    }
    eprintln!("{WOULD_BE_EMPTY}");
    crate::cmd::core::amend_status(&["--long".into()])
}

/// The file of the current branch cannot be read, or `head` in it is no commit that is there.
/// The new commit would have no parent, or a parent that is missing.
pub(super) fn refuse_damaged_head(repo: &Repository, head: Option<&Oid>) -> CliResult<()> {
    if let Some(head) = head {
        let is_commit = |object: RawObject| object.kind == ObjectKind::Commit;
        return match repo.get_object(head).is_ok_and(is_commit) {
            true => Ok(()),
            false => Err(CliError::fatal("could not parse HEAD")),
        };
    }
    match repo.head_target() {
        Ok(RefTarget::Symbolic(name)) if !crate::cmd::reset_head::on_unborn_branch(repo)? => {
            Err(CliError::fatal(format!(
                "cannot lock ref 'HEAD': unable to resolve reference '{name}': reference broken"
            )))
        }
        _ => Ok(()),
    }
}
