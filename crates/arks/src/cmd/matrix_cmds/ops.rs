//! Operational, merge, credential, hook, diagnostic, archive, and shell commands
//! (`credential-store`, `merge-file`, `merge-tree`, `hook`, `for-each-repo`,
//! `get-tar-commit-id`, `bugreport`, `diagnose`, `shell`, `upload-archive`).

use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags, work_tree};
use arks_object::{ObjectKind, RawObject};
use arks_store::ObjectStore;
use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

/// `arks credential-store [--file=<path>] (get|store|erase)` — the stock
/// `~/.git-credentials` file format (`<proto>://<user>:<pass>@<host>[/path]`),
/// natively. Cite: https://git-scm.com/docs/git-credential-store
pub fn cmd_credential_store(args: &[String]) -> CliResult<()> {
    let mut file: Option<String> = None;
    let mut op: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if let Some(v) = a.strip_prefix("--file=") {
            file = Some(v.to_string());
        } else if a == "--file" {
            file = args.get(i).cloned();
            i += 1;
        } else if a == "--no-file" {
            file = None;
        } else if a.starts_with('-') {
            return Err(CliError::Exit(
                129,
                format!(
                    "error: unknown option `{}'\nusage: git credential-store [<options>] <action>",
                    a.trim_start_matches('-')
                ),
            ));
        } else if op.is_none() {
            op = Some(a);
        }
    }
    let op = op.ok_or_else(|| {
        CliError::Exit(
            129,
            "usage: git credential-store [<options>] <action>".into(),
        )
    })?;
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let desc = arks_remote::Credential::parse_attributes(&input);
    let home = std::env::var("HOME").unwrap_or_default();
    let paths: Vec<PathBuf> = match &file {
        Some(f) => vec![PathBuf::from(crate::cmd::plumbing_ext::expand_home(f))],
        None => {
            let xdg = std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| format!("{home}/.config"));
            vec![
                PathBuf::from(format!("{home}/.git-credentials")),
                PathBuf::from(format!("{xdg}/git/credentials")),
            ]
        }
    };
    crate::cmd::plumbing_ext::credential_store(op, &desc, &paths)
}

/// `arks merge-file` — three-way line merge of `<base> <ours> <theirs>` files.
pub fn cmd_merge_file(args: &[String]) -> CliResult<()> {
    use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
    use crate::cmd::plumbing_ext::{MergeFavor, MergeStyle};
    const SPEC: &[OptDef] = &[
        o("stdout", 'p', No, true),
        o("object-id", ' ', No, true),
        o("diff3", ' ', No, true),
        o("zdiff3", ' ', No, true),
        o("ours", ' ', No, true),
        o("theirs", ' ', No, true),
        o("union", ' ', No, true),
        o("marker-size", ' ', Req, true),
        o("quiet", 'q', No, true),
        o("-L", 'L', Req, false),
    ];
    let usage = || {
        CliError::Exit(
            129,
            "usage: git merge-file [<options>] [-L <name1> [-L <orig> [-L <name2>]]] <file1> <orig-file> <file2>".into(),
        )
    };
    let items = opt_parse::parse("merge-file", args, SPEC, opt_parse::Mode::default())?;
    let mut style = MergeStyle::Merge;
    let mut favor = MergeFavor::None;
    let mut labels: Vec<String> = Vec::new();
    for (key, value, neg) in items.opts() {
        match (key, neg) {
            ("diff3", false) => style = MergeStyle::Diff3,
            ("zdiff3", false) => style = MergeStyle::Zdiff3,
            ("diff3" | "zdiff3", true) => style = MergeStyle::Merge,
            ("ours", false) => favor = MergeFavor::Ours,
            ("theirs", false) => favor = MergeFavor::Theirs,
            ("union", false) => favor = MergeFavor::Union,
            ("ours" | "theirs" | "union", true) => favor = MergeFavor::None,
            ("-L", _) => {
                if labels.len() == 3 {
                    return Err(CliError::Exit(
                        129,
                        "error: too many labels on the command line".into(),
                    ));
                }
                labels.push(value.unwrap_or_default().to_string());
            }
            _ => {}
        }
    }
    let to_stdout = items.on("stdout");
    let object_id = items.on("object-id");
    let marker = match items.value("marker-size") {
        Some(v) => v.parse::<usize>().map_err(|_| {
            CliError::Exit(
                129,
                "error: option `marker-size' expects a numerical value".into(),
            )
        })?,
        None => 7,
    };
    let names = items.operands();
    if names.len() != 3 {
        return Err(usage());
    }
    let mut repo = if object_id { Some(open_repo()?) } else { None };
    let mut data: Vec<Vec<u8>> = Vec::new();
    for n in &names {
        match repo.as_ref() {
            Some(r) => {
                let oid = resolve_rev(r, n)
                    .map_err(|_| CliError::fatal(format!("object '{n}' does not exist")))?;
                data.push(r.get_object(&oid)?.payload.to_vec());
            }
            None => match fs::read(n) {
                Ok(b) => data.push(b),
                Err(e) => {
                    return Err(CliError::Exit(
                        255,
                        format!(
                            "error: Could not stat {n}: {}",
                            if e.kind() == io::ErrorKind::NotFound {
                                "No such file or directory".to_string()
                            } else {
                                e.to_string()
                            }
                        ),
                    ));
                }
            },
        }
    }
    let label = |i: usize| labels.get(i).cloned().unwrap_or_else(|| names[i].clone());
    let (l0, l1, l2) = (label(0), label(1), label(2));
    let (merged, conflicts) = crate::cmd::plumbing_ext::merge_three(
        &data[1],
        &data[0],
        &data[2],
        [&l0, &l1, &l2],
        style,
        favor,
        marker,
    );
    if to_stdout {
        use std::io::Write;
        io::stdout().write_all(&merged)?;
    } else if let Some(r) = repo.as_mut() {
        let format = r.object_format();
        let oid = r
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, merged))?;
        println!("{}", oid.to_hex());
    } else {
        fs::write(&names[0], &merged)?;
    }
    if conflicts > 0 {
        return Err(CliError::silent(conflicts.min(127) as u8));
    }
    Ok(())
}

/// `merge-tree`: see [`crate::cmd::merge_tree`].
pub fn cmd_merge_tree(args: &[String]) -> CliResult<()> {
    crate::cmd::merge_tree::cmd_merge_tree(args)
}

/// `arks hook run [--ignore-missing] [--to-stdin=<path>] <hook-name> [-- <hook-args>]`.
/// Cite: https://git-scm.com/docs/git-hook
pub fn cmd_hook(args: &[String]) -> CliResult<()> {
    let usage = || {
        CliError::Exit(
            129,
            "usage: git hook run [--ignore-missing] [--to-stdin=<path>] <hook-name> [-- <hook-args>]"
                .into(),
        )
    };
    let Some(sub) = args.first() else {
        return Err(usage());
    };
    if sub != "run" {
        return Err(CliError::Exit(
            129,
            format!(
                "error: unknown subcommand: `{sub}'\nusage: git hook run [--ignore-missing] [--to-stdin=<path>] <hook-name> [-- <hook-args>]"
            ),
        ));
    }
    let mut ignore_missing = false;
    let mut to_stdin: Option<String> = None;
    let mut name: Option<String> = None;
    let mut hook_args: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if name.is_some() {
            if a == "--" && hook_args.is_empty() {
                hook_args.extend(args[i..].iter().cloned());
                break;
            }
            return Err(usage());
        }
        match a.as_str() {
            "--ignore-missing" => ignore_missing = true,
            "--no-ignore-missing" => ignore_missing = false,
            "--to-stdin" => {
                to_stdin = args.get(i).cloned();
                i += 1;
            }
            "--no-to-stdin" => to_stdin = None,
            _ if a.starts_with("--to-stdin=") => {
                to_stdin = Some(a["--to-stdin=".len()..].to_string())
            }
            _ if a.starts_with('-') => return Err(usage()),
            _ => name = Some(a.clone()),
        }
    }
    let name = name.ok_or_else(usage)?;
    let repo = open_repo()?;
    let path = repo.git_dir().join("hooks").join(&name);
    let runnable = path.is_file() && {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&path)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            true
        }
    };
    if !runnable {
        if ignore_missing {
            return Ok(());
        }
        return Err(CliError::Exit(
            1,
            format!("error: cannot find a hook named {name}"),
        ));
    }
    let mut cmd = std::process::Command::new(&path);
    cmd.args(&hook_args).env("GIT_DIR", repo.git_dir());
    if let Ok(wt) = work_tree(&repo) {
        cmd.current_dir(wt);
    }
    match &to_stdin {
        Some(p) => {
            cmd.stdin(fs::File::open(p).map_err(|e| CliError::fatal(format!("{p}: {e}")))?);
        }
        None => {
            cmd.stdin(std::process::Stdio::null());
        }
    }
    // Hook stdout goes to stderr like run_hooks_opt (stdout_to_stderr).
    let out = cmd
        .stdout(std::process::Stdio::piped())
        .output()
        .map_err(|e| CliError::fatal(format!("cannot exec '{}': {e}", path.display())))?;
    io::Write::write_all(&mut io::stderr(), &out.stdout)?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(c) => Err(CliError::silent(c.clamp(1, 255) as u8)),
        None => Err(CliError::silent(1)),
    }
}

/// `arks for-each-repo --config=<key> [--] <arguments>` — run the command in
/// every repository listed under the multi-valued config `<key>`.
/// Cite: https://git-scm.com/docs/git-for-each-repo
pub fn cmd_for_each_repo(args: &[String]) -> CliResult<()> {
    let mut key: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(v) = a.strip_prefix("--config=") {
            key = Some(v.to_string());
        } else if a == "--config" {
            i += 1;
            key = args.get(i).cloned();
        } else if a == "--no-config" {
            key = None;
        } else if a == "--" {
            i += 1;
            break;
        } else if a.starts_with('-') {
            return Err(CliError::Exit(
                129,
                format!(
                    "error: unknown option `{}'\nusage: git for-each-repo --config=<config> [--] <arguments>",
                    a.trim_start_matches('-')
                ),
            ));
        } else {
            break;
        }
        i += 1;
    }
    let key = key.ok_or_else(|| CliError::fatal("missing --config=<config>"))?;
    let cmd_args = &args[i.min(args.len())..];
    let cwd = crate::util::cwd()?;
    let cfg = arks_config::ConfigSet::load_discovered(&cwd);
    let paths = cfg.get_all(&key);
    let exe = std::env::current_exe().map_err(|e| CliError::Msg(e.to_string()))?;
    for p in paths {
        let dir = crate::cmd::plumbing_ext::expand_home(&p);
        let status = std::process::Command::new(&exe)
            .arg("-C")
            .arg(&dir)
            .args(cmd_args)
            .status()
            .map_err(|e| CliError::Msg(e.to_string()))?;
        if !status.success() {
            // The first failing repository's status ends the loop.
            return Err(CliError::silent(
                status.code().unwrap_or(1).clamp(1, 255) as u8
            ));
        }
    }
    Ok(())
}

/// `arks get-tar-commit-id` — print the commit id stored in a `git archive`
/// tar's pax global header (`comment=`); exit 1 when absent.
/// Cite: https://git-scm.com/docs/git-get-tar-commit-id
pub fn cmd_get_tar_commit_id(args: &[String]) -> CliResult<()> {
    if !args.is_empty() {
        return Err(CliError::Exit(129, "usage: git get-tar-commit-id".into()));
    }
    let mut buf = vec![0u8; 1024];
    let mut got = 0;
    let mut stdin = io::stdin().lock();
    while got < 1024 {
        let n = stdin.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    if got < 1024 {
        return Err(CliError::fatal(
            "git get-tar-commit-id: EOF before reading tar header: Success",
        ));
    }
    // Header block: typeflag 'g' at 156, ustar magic at 257; record at 512.
    if buf[156] != b'g' || &buf[257..262] != b"ustar" {
        return Err(CliError::silent(1));
    }
    let rec = &buf[512..1024];
    let text = String::from_utf8_lossy(rec);
    let Some(rest) = text
        .strip_prefix("52 comment=")
        .or_else(|| text.strip_prefix("76 comment="))
    else {
        return Err(CliError::silent(1));
    };
    let oid: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    if oid.len() != 40 && oid.len() != 64 {
        return Err(CliError::silent(1));
    }
    println!("{oid}");
    Ok(())
}

/// `arks bugreport [-o <dir>] [-s <format>] [--diagnose[=<mode>]]` — write a
/// `git-bugreport-<suffix>.txt` system report (no network, no git spawn).
/// Cite: https://git-scm.com/docs/git-bugreport
pub fn cmd_bugreport(args: &[String]) -> CliResult<()> {
    let o = crate::cmd::plumbing_ext::ReportOpts::parse(args, "bugreport", true)?;
    let path = o.target("git-bugreport", "txt")?;
    let mut text = String::new();
    text.push_str("Thank you for filling out a Git bug report!\nPlease answer the following questions to help us understand your issue.\n\n");
    text.push_str("What did you do before the bug happened? (Steps to reproduce your issue)\n\n");
    text.push_str("What did you expect to happen? (Expected behavior)\n\n");
    text.push_str("What happened instead? (Actual behavior)\n\n");
    text.push_str("What's different between what you expected and what actually happened?\n\n");
    text.push_str("Anything else you want to add:\n\n");
    text.push_str("Please review the rest of the bug report below.\nYou can delete any lines you don't wish to share.\n\n\n");
    text.push_str("[System Info]\n");
    text.push_str(&format!(
        "arks version:\narks version {}\n",
        env!("CARGO_PKG_VERSION")
    ));
    text.push_str(&format!(
        "uname: {} {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    text.push_str(&format!(
        "$SHELL (typically, interactive shell): {}\n\n\n",
        std::env::var("SHELL").unwrap_or_default()
    ));
    text.push_str("[Enabled Hooks]\n");
    if let Ok(repo) = open_repo() {
        if let Ok(rd) = fs::read_dir(repo.git_dir().join("hooks")) {
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.ends_with(".sample"))
                .collect();
            names.sort();
            for n in names {
                text.push_str(&n);
                text.push('\n');
            }
        }
    }
    fs::write(&path, text)?;
    eprintln!("Created new report at '{}'.", path.display());
    if let Some(mode) = &o.diagnose {
        let zip = o.target("git-diagnostics", "zip")?;
        crate::cmd::plumbing_ext::write_diagnostics(&zip, mode)?;
        eprintln!("Created new diagnostics archive at '{}'.", zip.display());
    }
    Ok(())
}

/// `arks diagnose [-o <dir>] [-s <format>] [--mode=stats|all]` — write a
/// `git-diagnostics-<suffix>.zip` archive of repository diagnostics.
/// Cite: https://git-scm.com/docs/git-diagnose
pub fn cmd_diagnose(args: &[String]) -> CliResult<()> {
    let o = crate::cmd::plumbing_ext::ReportOpts::parse(args, "diagnose", false)?;
    let zip = o.target("git-diagnostics", "zip")?;
    let mode = o.diagnose.clone().unwrap_or_else(|| "stats".into());
    crate::cmd::plumbing_ext::write_diagnostics(&zip, &mode)?;
    eprintln!(
        "Diagnostics complete.\nAll of the gathered info is captured in '{}'",
        zip.display()
    );
    Ok(())
}

/// `arks shell` — restricted command shell (git-shell peer subset).
pub fn cmd_shell(args: &[String]) -> CliResult<()> {
    if let Err(e) = refuse_unknown_flags(args, &["-c"]) {
        return Err(CliError::fatal(e.to_string()));
    }
    let mut cmd_line: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-c" {
            i += 1;
            cmd_line = Some(
                args.get(i)
                    .ok_or_else(|| CliError::Usage("shell -c <command>".into()))?
                    .clone(),
            );
        } else if !args[i].starts_with('-') && cmd_line.is_none() {
            cmd_line = Some(args[i].clone());
        }
        i += 1;
    }
    let Some(line) = cmd_line else {
        return Err(CliError::Usage(
            "shell -c 'git-upload-pack|git-receive-pack|git-upload-archive <dir>'".into(),
        ));
    };
    let line = line.trim();
    let (prog, rest) = line
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((line, ""));
    let prog = prog.trim_matches('\'').trim_matches('"');
    // git-shell allows only these; map to arks in-process dispatch (no git spawn).
    let arks_cmd = match prog {
        "git-upload-pack" | "upload-pack" => "upload-pack",
        "git-receive-pack" | "receive-pack" => "receive-pack",
        "git-upload-archive" | "upload-archive" => "upload-archive",
        other => {
            return Err(CliError::Msg(format!(
                "shell: unrecognized command '{other}' (allowed: git-upload-pack|git-receive-pack|git-upload-archive)"
            )));
        }
    };
    let dir = rest.trim().trim_matches('\'').trim_matches('"');
    if dir.is_empty() {
        return Err(CliError::Usage(format!("shell -c '{prog} <directory>'")));
    }
    match arks_cmd {
        "upload-pack" => crate::cmd::cmd_upload_pack(&[dir.to_string()]),
        "receive-pack" => crate::cmd::cmd_receive_pack(&[dir.to_string()]),
        "upload-archive" => cmd_upload_archive(&[dir.to_string()]),
        _ => unreachable!(),
    }
}

/// `arks upload-archive <directory>`: the server half of `archive --remote`.
/// Reads `argument <arg>` pkt-lines up to a flush, answers `ACK` + flush,
/// then streams the archive on side-band 1 (errors on bands 2 and 3).
/// Cite: <https://git-scm.com/docs/git-upload-archive>,
/// <https://git-scm.com/docs/gitprotocol-common> (pkt-line, side-band).
pub fn cmd_upload_archive(args: &[String]) -> CliResult<()> {
    use std::io::{Read, Write};
    let usage = || CliError::Exit(129, "usage: git upload-archive <repository>".into());
    if args.iter().any(|a| a == "-h") {
        return Err(usage());
    }
    let [dir] = args else {
        return Err(usage());
    };
    let repo = arks_repo::Repository::open(dir)
        .or_else(|_| arks_repo::Repository::open(std::path::Path::new(dir).join(".git")))
        .map_err(|_| CliError::fatal(format!("'{dir}' does not appear to be a git repository")))?;
    let mut input = std::io::stdin().lock();
    let mut argv: Vec<String> = Vec::new();
    let mut complete = false;
    loop {
        let mut len = [0u8; 4];
        if input.read_exact(&mut len).is_err() {
            break;
        }
        let Some(n) = std::str::from_utf8(&len)
            .ok()
            .and_then(|h| usize::from_str_radix(h, 16).ok())
        else {
            break;
        };
        if n == 0 {
            complete = true;
            break;
        }
        if n < 4 {
            break;
        }
        let mut buf = vec![0u8; n - 4];
        if input.read_exact(&mut buf).is_err() {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.strip_suffix('\n').unwrap_or(&line);
        match line.strip_prefix("argument ") {
            Some(a) => argv.push(a.to_string()),
            None => break,
        }
    }
    let pkt = |band: Option<u8>, data: &[u8]| -> Vec<u8> {
        let extra = usize::from(band.is_some());
        let mut v = format!("{:04x}", data.len() + 4 + extra).into_bytes();
        v.extend(band);
        v.extend_from_slice(data);
        v
    };
    let mut out = std::io::stdout().lock();
    out.write_all(&pkt(None, b"ACK\n"))?;
    out.write_all(b"0000")?;
    let result = if complete {
        crate::cmd::archive::archive_bytes_for_args(&repo, &argv)
    } else {
        Err(CliError::fatal("the remote end hung up unexpectedly"))
    };
    match result {
        Ok(bytes) => {
            for chunk in bytes.chunks(65515) {
                out.write_all(&pkt(Some(1), chunk))?;
            }
            out.write_all(b"0000")?;
            out.flush()?;
            Ok(())
        }
        Err(e) => {
            let msg = e.to_string();
            let msg = msg.trim_end();
            let msg = if msg.starts_with("fatal: ") || msg.starts_with("error: ") {
                msg.to_string()
            } else {
                format!("fatal: {msg}")
            };
            out.write_all(&pkt(Some(2), format!("{msg}\n").as_bytes()))?;
            let died = "git upload-archive: archiver died with error";
            out.write_all(&pkt(Some(3), died.as_bytes()))?;
            out.flush()?;
            Err(CliError::fatal(format!("sent error to the client: {died}")))
        }
    }
}
