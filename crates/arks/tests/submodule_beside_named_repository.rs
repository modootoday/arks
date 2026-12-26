//! `submodule` works on the submodule when `GIT_DIR` names the repository around it, by hand
//! or in a hook: the same branches, commits, index and files in every repository as stock git.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Run `program` in `cwd`. A hook finds it as `$PROGRAM`.
fn run(program: &str, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(cwd)
        .env("PROGRAM", program.replace('\\', "/"))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env("GIT_CONFIG_KEY_1", "core.autocrlf")
        .env("GIT_CONFIG_VALUE_1", "false")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", cwd, args, &[]);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn commit(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", text]);
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// `repo` with the submodule `site`, which is the branch `docs` of the same project and has the
/// submodule `deep`, which has the submodule `end`. `site` is one commit behind the one that
/// `repo` records. `linked` is a work tree of `repo` with `site` in it.
fn project(root: &Path) {
    let [end, deep, origin, repo] = ["end", "deep", "origin", "repo"].map(|name| root.join(name));
    for new in [&end, &deep, &origin] {
        std::fs::create_dir_all(new).unwrap();
        git(new, &["init", "-q", "-b", "main"]);
    }
    commit(&end, "file", "end");
    commit(&deep, "file", "deep");
    git(&deep, &["submodule", "--quiet", "add", "../end", "end"]);
    git(&deep, &["commit", "-qm", "with end"]);
    commit(&origin, "a", "one");
    commit(&origin, "b", "one");
    git(&origin, &["checkout", "-q", "-b", "docs"]);
    git(&origin, &["submodule", "--quiet", "add", "../deep", "deep"]);
    commit(&origin, "page", "one");
    commit(&origin, "page", "two");
    git(&origin, &["submodule", "deinit", "-q", "-f", "--all"]);
    git(&origin, &["checkout", "-q", "main"]);
    git(root, &["clone", "-q", "origin", "repo"]);
    let add = ["submodule", "--quiet", "add", "-b", "docs"];
    git(&repo, &[&add[..], &["../origin", "site"]].concat());
    git(&repo, &["commit", "-qm", "with site"]);
    git(&repo, &["worktree", "add", "-q", "../linked"]);
    let linked = root.join("linked");
    git(&linked, &["submodule", "--quiet", "update", "--init"]);
    git(&linked.join("site"), &["checkout", "-q", "docs"]);
    for tree in [&repo, &linked] {
        git(&tree.join("site"), &["reset", "-q", "--hard", "HEAD^"]);
    }
}

fn files(dir: &Path, below: &str, into: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let shown = format!("{below}{name}");
        if name == ".git" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            files(&entry.path(), &format!("{shown}/"), into);
        } else {
            let text = std::fs::read(entry.path()).unwrap();
            into.push(format!("{shown}: {}", String::from_utf8_lossy(&text)));
        }
    }
}

/// `HEAD`, the refs, the index and the state of every repository below `root`, and all files.
fn state(root: &Path) -> Vec<String> {
    let mut shown = Vec::new();
    for tree in ["repo", "linked"] {
        for path in ["", "site", "site/deep", "site/deep/end"] {
            let dir = root.join(tree).join(path);
            if !dir.join(".git").exists() {
                continue;
            }
            let git_dir = PathBuf::from(git(&dir, &["rev-parse", "--absolute-git-dir"]).trim());
            let head = std::fs::read_to_string(git_dir.join("HEAD")).unwrap();
            shown.push(format!("{tree}/{path} HEAD {head}"));
            for args in [
                &["for-each-ref"][..],
                &["ls-files", "-s"],
                &["status", "--porcelain"],
            ] {
                shown.push(format!("{tree}/{path} {args:?}\n{}", git(&dir, args)));
            }
        }
    }
    files(root, "", &mut shown);
    shown
}

#[derive(Clone, Copy, Debug)]
enum Named {
    Nothing,
    Relative,
    Absolute,
    WithWorkTree,
}

/// Run `args` with arks and with git in a copy of `before` each, in the work tree `tree` with
/// two edited files, and compare all that is left behind.
fn same_as_git(before: &Path, tree: &str, hook: Option<(&str, &str)>, named: Named, args: &[&str]) {
    // The same path for both, since the submodules record it.
    let root = before.with_file_name("work");
    let left = [ARKS, "git"].map(|program| {
        let _ = std::fs::remove_dir_all(&root);
        copy(before, &root);
        let dir = root.join(tree);
        if let Some((name, script)) = hook {
            write_hook(&root.join("repo/.git/hooks").join(name), script);
        }
        std::fs::write(dir.join("a"), "mine").unwrap();
        std::fs::write(dir.join("b"), "mine").unwrap();
        let git_dir = match named {
            Named::Nothing => None,
            Named::Relative if tree == "repo" => Some(".git".to_owned()),
            Named::Relative => Some("../repo/.git/worktrees/linked".to_owned()),
            Named::Absolute | Named::WithWorkTree => {
                let shown = git(&dir, &["rev-parse", "--absolute-git-dir"]);
                Some(shown.trim().to_owned())
            }
        };
        let mut env: Vec<_> = git_dir.iter().map(|dir| ("GIT_DIR", &**dir)).collect();
        if matches!(named, Named::WithWorkTree) {
            env.push(("GIT_WORK_TREE", dir.to_str().unwrap()));
        }
        let (code, text) = run(program, &dir, args, &env);
        (code, state(&root), text)
    });
    let [arks, git] = &left;
    let what = format!("{tree}, {hook:?}, {named:?}, {args:?}");
    assert_eq!(arks.0, git.0, "{what}\narks: {}\ngit: {}", arks.2, git.2);
    for (arks_line, git_line) in arks.1.iter().zip(&git.1) {
        assert_eq!(arks_line, git_line, "{what}\narks: {}", arks.2);
    }
    assert_eq!(arks.1.len(), git.1.len(), "{what}");
}

fn write_hook(path: &Path, script: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// The [`project`], moved from where its repositories say they are: [`same_as_git`] copies it
/// back there.
fn before(temp: &TempDir) -> PathBuf {
    let work = temp.path().join("work");
    project(&work);
    let before = work.with_file_name("before");
    std::fs::rename(&work, &before).unwrap();
    before
}

#[test]
fn foreach_in_a_hook_leaves_the_superproject_alone() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    for tree in ["repo", "linked"] {
        for script in [
            r#""$PROGRAM" submodule foreach -q '"$PROGRAM" checkout -q -f'"#,
            r#""$PROGRAM" submodule foreach -q '"$PROGRAM" checkout -q -B main origin/docs'"#,
            r#""$PROGRAM" submodule foreach -q '"$PROGRAM" reset -q --hard origin/docs'"#,
        ] {
            let hook = Some(("post-commit", script));
            let args = ["commit", "-q", "-m", "edit", "a"];
            same_as_git(&before, tree, hook, Named::Nothing, &args);
        }
    }
}

#[test]
fn recursive_update_in_a_hook_ends() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    for tree in ["repo", "linked"] {
        let script = r#""$PROGRAM" submodule update -q --init --recursive"#;
        let hook = Some(("post-checkout", script));
        let args = ["checkout", "-q", "-b", "other"];
        same_as_git(&before, tree, hook, Named::Nothing, &args);
    }
}

#[test]
fn a_named_repository_is_not_the_one_of_the_submodule() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    for tree in ["repo", "linked"] {
        for named in [Named::Absolute, Named::Relative, Named::WithWorkTree] {
            for args in [
                &["update"][..],
                &["update", "--force"],
                &["update", "--merge"],
                &["update", "--rebase"],
                &["update", "--remote"],
                &["update", "--remote", "--rebase"],
                &["update", "--init", "--recursive"],
                &["sync", "--recursive"],
                &["status", "--recursive"],
                &[
                    "foreach",
                    "--recursive",
                    r#""$PROGRAM" checkout -q --detach"#,
                ],
                &["foreach", r#""$PROGRAM" checkout -q -B main origin/docs"#],
            ] {
                let args = [&["submodule", "--quiet"], args].concat();
                same_as_git(&before, tree, None, named, &args);
            }
        }
    }
}

#[test]
fn settings_of_the_command_line_count_in_the_submodule() {
    let temp = TempDir::new().unwrap();
    let work = temp.path().join("work");
    project(&work);
    let repo = work.join("repo");
    let git_dir = repo.join(".git");
    let env = [("GIT_DIR", git_dir.to_str().unwrap())];
    let script = r#"echo $GIT_CONFIG_COUNT; "$PROGRAM" config my.own"#;
    let args = ["-c", "my.own=a value", "submodule", "foreach", "-q", script];
    let arks = run(ARKS, &repo, &args, &env);
    assert_eq!(arks, (Some(0), "2\na value\n".to_owned()));
    assert_eq!(arks, run("git", &repo, &args, &env));
}

#[test]
fn a_bundle_goes_into_the_new_repository() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for name in ["source", "other"] {
        let dir = root.join(name);
        std::fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        commit(&dir, "file", name);
    }
    git(
        &root.join("source"),
        &["bundle", "create", "-q", "../b", "main"],
    );
    let objects = |dir: &str| {
        let all = [
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ];
        git(&root.join(dir), &all)
    };
    let (source, other) = (objects("source"), objects("other"));
    let git_dir = root.join("other/.git");
    let bundle = format!("--bundle-uri={}", root.join("b").display());
    for (program, new) in [(ARKS, "by-arks"), ("git", "by-git")] {
        let env = [("GIT_DIR", git_dir.to_str().unwrap())];
        let (code, text) = run(
            program,
            root,
            &["clone", "-q", &bundle, "source", new],
            &env,
        );
        assert_eq!(code, Some(0), "{program}: {text}");
        assert_eq!(objects(new), source, "{program}");
        assert_eq!(objects("other"), other, "{program}");
    }
}

/// git 2.43 stays in the repository of an absolute `GIT_DIR`, git 2.56 does not.
#[test]
fn for_each_repo_goes_to_each_repository() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for name in ["named", "one", "two"] {
        let dir = root.join(name);
        std::fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        commit(&dir, "file", name);
    }
    let named = root.join("named");
    for name in ["one", "two"] {
        let path = root.join(name);
        git(
            &named,
            &["config", "--add", "my.repo", path.to_str().unwrap()],
        );
    }
    let git_dir = named.join(".git");
    let env = [("GIT_DIR", git_dir.to_str().unwrap())];
    let all = ["-c", "my.own=new", "for-each-repo", "--config=my.repo"];
    let text = run(
        ARKS,
        &named,
        &[&all[..], &["config", "my.own"]].concat(),
        &env,
    );
    assert_eq!(text, (Some(0), "new\nnew\n".to_owned()));
    let made = run(ARKS, &named, &[&all[..], &["branch", "new"]].concat(), &env);
    assert_eq!(made, (Some(0), String::new()));
    let branches = |name: &str| git(&root.join(name), &["branch", "--format=%(refname:short)"]);
    assert_eq!(branches("named"), "main\n");
    assert_eq!(
        (branches("one"), branches("two")),
        ("main\nnew\n".to_owned(), "main\nnew\n".to_owned())
    );
}

/// What `program` ends with and prints to standard output, line by line without its errors,
/// after `lose` was run in the submodule `site`.
fn without_the_repository(
    program: &str,
    before: &Path,
    lose: &str,
    args: &[&str],
) -> (Option<i32>, Vec<String>) {
    let root = before.with_file_name("work");
    let _ = std::fs::remove_dir_all(&root);
    copy(before, &root);
    let repo = root.join("repo");
    let site = repo.join("site");
    let (code, text) = run("sh", &site, &["-c", lose], &[]);
    assert_eq!(code, Some(0), "{lose}: {text}");
    let (code, text) = run(program, &repo, args, &[]);
    let said = |line: &&str| !line.starts_with("fatal: ") && !line.starts_with("error: ");
    let lines = text.lines().filter(said).map(str::to_owned).collect();
    (code, lines)
}

#[test]
fn a_command_does_not_go_on_in_the_superproject() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    for lose in ["rm .git", "echo 'gitdir: ../none' >.git"] {
        let each = format!("echo $sm_path; if [ $sm_path = site ]; then {lose}; fi");
        for args in [&["foreach", "--recursive", &each][..], &["foreach", &each]] {
            let args = [&["submodule"], args].concat();
            let [arks, git] = [ARKS, "git"]
                .map(|program| without_the_repository(program, &before, "true", &args));
            assert_eq!(arks, git, "{args:?}");
        }
        for args in [
            &["status", "--recursive"][..],
            &["sync", "--recursive"],
            &["foreach", "--recursive", "echo $sm_path"],
            &["update", "--recursive"],
            &["update", "--recursive", "--force"],
        ] {
            let args = [&["submodule"], args].concat();
            let [arks, git] =
                [ARKS, "git"].map(|program| without_the_repository(program, &before, lose, &args));
            assert_eq!(arks, git, "{lose}, {args:?}");
        }
    }
}

#[test]
fn a_named_common_directory_is_not_the_one_of_the_submodule() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    let root = before.with_file_name("work");
    for args in [
        &["sync", "--recursive"][..],
        &["update", "--merge"],
        &["status"],
    ] {
        let [arks, stock] = [ARKS, "git"].map(|program| {
            let _ = std::fs::remove_dir_all(&root);
            copy(&before, &root);
            let repo = root.join("repo");
            git(&repo, &["config", "remote.origin.url", "/of-the-project"]);
            let git_dir = repo.join(".git");
            let env = ["GIT_DIR", "GIT_COMMON_DIR"].map(|name| (name, git_dir.to_str().unwrap()));
            let args = [&["submodule", "--quiet"], args].concat();
            let (code, text) = run(program, &repo, &args, &env);
            let settings = [&repo, &repo.join("site")]
                .map(|dir| git(dir, &["config", "--local", "--get-regexp", "url$"]));
            ((code, settings, state(&root)), text)
        });
        assert_eq!(arks.0, stock.0, "{args:?}: {}", arks.1);
    }
}

#[test]
fn foreach_names_the_repository_of_the_submodule() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    let args = ["submodule", "foreach", "--recursive", "echo $GIT_DIR"];
    let [arks, git] =
        [ARKS, "git"].map(|program| without_the_repository(program, &before, "true", &args));
    assert_eq!(arks, git);
}

/// Lose the repository of the submodule `site` with `lose`, or change something in it, run
/// `args` with both programs, and compare the result, the settings and all files.
fn compare_after(before: &Path, lose: &str, args: &[&str]) {
    let root = before.with_file_name("work");
    let [arks, stock] = [ARKS, "git"].map(|program| {
        let (code, _) = without_the_repository(program, before, lose, args);
        let mut found = Vec::new();
        files(&root.join("repo"), "", &mut found);
        let settings = ["config", "--local", "--get-regexp", "^submodule"];
        (code, run("git", &root.join("repo"), &settings, &[]), found)
    });
    assert_eq!(arks, stock, "{lose}, {args:?}");
}

#[test]
fn deinit_keeps_files_that_are_in_no_repository() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    let update = r#"cd ..; git submodule --quiet update; cd site"#;
    for lose in [
        "rm .git",
        "rm .git; echo mine >new",
        "echo 'gitdir: ../none' >.git",
        "echo 'gitdir: ../none' >.git; echo mine >new",
        "rm -r .git a b deep page .gitmodules; echo mine >new",
        "cd ..; git submodule --quiet deinit -f site; echo mine >site/new",
        "git submodule --quiet deinit -f --all; echo mine >a; git add a",
    ] {
        let lose = format!("{update}; {lose}");
        for args in [&["site"][..], &["--all"], &["-f", "site"]] {
            compare_after(&before, &lose, &[&["submodule", "deinit"], args].concat());
        }
    }
}

/// `deinit` clears a submodule for which `status` has nothing to say, and no other one.
#[test]
fn deinit_clears_what_status_calls_clean() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    // The commit that is checked out holds what is not compared byte by byte.
    let prepare = r#"cd ..; git submodule --quiet update --init --recursive; cd site
        echo '*.o' >.gitignore; echo 'lines text eol=crlf' >.gitattributes
        printf 'one\r\ntwo\r\n' >lines; git add .; git commit -qm lines
        git add -f .; git -C .. add site; git -C .. commit -qm site"#;
    for lose in [
        ":",
        "echo built >new.o",
        "mkdir -p empty/directory",
        "echo built >deep/new; echo new >>$(git -C deep rev-parse --git-path info/exclude)",
        "echo 'gitdir: ../none' >deep/.git",
        "printf 'one\r\n2\r\n' >lines",
        "echo mine >new",
        "echo mine >new; git config status.showUntrackedFiles no",
        "echo mine >new; git -C .. config submodule.site.ignore all",
        "echo mine >deep/new",
        "echo mine >deep/new; git config submodule.deep.ignore all",
        "git -C deep commit -q --allow-empty -m more",
        "git commit -q --allow-empty -m more",
        "git commit -q --allow-empty -m more; git -C .. add site",
        "git commit -q --allow-empty -m more; git -C .. add site; echo mine >new",
    ] {
        let lose = format!("{prepare}; {lose}");
        compare_after(&before, &lose, &["submodule", "deinit", "site"]);
    }
    // git moves such a directory to the others first, arks refuses.
    let lose = "rm deep/.git; git init -q deep; git -C deep add .; git -C deep commit -qm mine
        git add deep; git commit -qm mine; git -C .. commit -qam mine";
    let lose = format!("{prepare}; {lose}");
    let (code, _) = without_the_repository(ARKS, &before, &lose, &["submodule", "deinit", "site"]);
    assert_ne!(code, Some(0));
    let kept = before
        .with_file_name("work")
        .join("repo/site/deep/.git/HEAD");
    assert!(kept.is_file(), "{kept:?}");
    #[cfg(unix)]
    for lose in [
        "ln -s lines link; git add .; git commit -qm link; git -C .. commit -qam link",
        "chmod +x lines",
        "chmod +x lines; git config core.fileMode false",
    ] {
        let lose = format!("{prepare}; {lose}");
        compare_after(&before, &lose, &["submodule", "deinit", "site"]);
    }
}

#[test]
fn update_goes_on_after_a_submodule_that_cannot_be_checked_out() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    // An edit in the first of the two submodules of `site` stops its checkout.
    let lose = r#"cd ../../deep; echo more >file; git commit -qam more
        old=$(git rev-parse HEAD~1); new=$(git rev-parse HEAD); cd ../repo/site
        git submodule --quiet update --init
        git submodule --quiet add ../deep zone
        git -C deep fetch -q
        git update-index --cacheinfo 160000,$new,deep
        git update-index --cacheinfo 160000,$old,zone
        git commit -qm both; git -C .. add site
        echo mine >deep/file"#;
    for args in [&["--recursive"][..], &["--recursive", "--force"], &[]] {
        compare_after(&before, lose, &[&["submodule", "update"], args].concat());
    }
}

#[test]
fn a_missing_gitmodules_file_is_read_from_the_index_or_the_commit() {
    let temp = TempDir::new().unwrap();
    let before = before(&temp);
    for lose in [
        "rm ../.gitmodules",
        "cd ..; git rm -q --cached .gitmodules; rm .gitmodules",
    ] {
        for args in [
            &["status"][..],
            &["foreach", "echo $sm_path $name"],
            &["sync", "--recursive"],
            &["update", "--recursive"],
            &["deinit", "-f", "site"],
        ] {
            compare_after(&before, lose, &[&["submodule"], args].concat());
            let args = [&["submodule"], args].concat();
            let [arks, stock] =
                [ARKS, "git"].map(|program| without_the_repository(program, &before, lose, &args));
            assert_eq!(arks, stock, "{lose}, {args:?}");
        }
    }
}
