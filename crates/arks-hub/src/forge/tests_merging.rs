//! What a merge leaves behind when it does not run to its end (#1556).

use super::*;
use crate::forge::{Req, route};
use arks_object::{ObjectKind, RawObject};
use arks_store::ObjectStore;
use std::fs;

struct Place {
    root: PathBuf,
    st: HubStore,
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Place {
    /// `alice/r` with `main`, and with one branch and one pull request for each of `heads`.
    fn new(name: &str, heads: &[&str]) -> Self {
        let name = format!("arks-merging-{name}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        let mut st = HubStore::open(&root).unwrap();
        st.actor = "alice".into();
        let mut place = Self { root, st };
        place.ask(
            201,
            "POST",
            "/user/repos",
            json!({"name": "r", "auto_init": true}),
        );
        let main = place.tip("main").unwrap();
        for head in heads {
            place.git().set_branch(head, &main).unwrap();
            place.commit(head, &format!("{head}.txt"));
            let pull = json!({"title": head, "head": head, "base": "main"});
            place.ask(201, "POST", "/repos/alice/r/pulls", pull);
        }
        place
    }

    fn git(&self) -> GitRepo {
        GitRepo::open(&self.dir()).unwrap()
    }

    fn dir(&self) -> PathBuf {
        self.st.git_dir("alice", "r").unwrap()
    }

    fn tip(&self, branch: &str) -> Option<Oid> {
        self.git().branch_tip(branch).unwrap()
    }

    fn commit(&self, branch: &str, file: &str) -> Oid {
        let files = [(file.to_string(), b"text\n".to_vec())];
        let mut git = self.git();
        git.commit_files(branch, &files, file, "alice", 1_800_000_000)
            .unwrap()
    }

    fn call(&mut self, method: &str, path: &str, body: Value) -> Result<(u16, Value), String> {
        let body = body.to_string();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let req = Req {
            method,
            path,
            query,
            body: body.as_bytes(),
            accept: "",
            content_type: "application/json",
        };
        route(&mut self.st, &req).map(|answer| answer.expect("a known path"))
    }

    fn ask(&mut self, status: u16, method: &str, path: &str, body: Value) -> Value {
        let (code, answer) = self.call(method, path, body).unwrap();
        assert_eq!(code, status, "{method} {path}: {answer}");
        answer
    }

    fn merge(&mut self, number: u64) -> Result<(u16, Value), String> {
        let path = format!("/repos/alice/r/pulls/{number}/merge");
        self.call("PUT", &path, json!({}))
    }

    fn pull(&mut self, number: u64) -> Value {
        let path = format!("/repos/alice/r/pulls/{number}");
        self.ask(200, "GET", &path, json!({}))
    }

    fn assert_open(&mut self, number: u64) {
        let pull = self.pull(number);
        assert_eq!(pull["state"], "open", "{pull}");
        assert_eq!(pull["merged"], false, "{pull}");
        assert_eq!(pull["merge_commit_sha"], Value::Null, "{pull}");
    }

    /// Take the file of a commit away, and give the way to put it back.
    fn hide(&self, oid: &Oid) -> (PathBuf, PathBuf) {
        let hex = oid.to_hex();
        let file = self.dir().join("objects").join(&hex[..2]).join(&hex[2..]);
        let aside = self.root.join(hex);
        fs::rename(&file, &aside).unwrap();
        (aside, file)
    }
}

#[test]
fn a_merge_is_on_the_base_branch() {
    for method in ["merge", "squash", "rebase"] {
        let mut place = Place::new(&format!("on-base-{method}"), &["topic"]);
        let base = place.tip("main").unwrap();
        let body = json!({"merge_method": method});
        let answer = place.ask(200, "PUT", "/repos/alice/r/pulls/1/merge", body);
        let tip = place.tip("main").unwrap();
        assert_eq!(answer["sha"], json!(tip.to_hex()), "{method}");
        let git = place.git();
        assert!(git.is_ancestor(&base, &tip).unwrap(), "{method}");
        assert!(git.flatten(&tip).unwrap().contains_key("topic.txt"));
        let pull = place.pull(1);
        assert_eq!(pull["merge_commit_sha"], answer["sha"], "{method}");
        assert_eq!(pull["state"], "closed", "{method}");
    }
}

#[test]
fn a_branch_that_is_not_there_is_not_merged() {
    let mut place = Place::new("no-branch", &["topic"]);
    place.git().delete_ref("refs/heads/topic").unwrap();
    let main = place.tip("main");
    let (code, answer) = place.merge(1).unwrap();
    assert_eq!(code, 405, "{answer}");
    assert_eq!(place.tip("main"), main);
    place.assert_open(1);
}

#[test]
fn a_branch_with_a_name_like_orig_head_is_found() {
    let mut place = Place::new("like-head", &["release_HEAD"]);
    let tip = place.tip("release_HEAD").unwrap();
    let body = json!({"default_branch": "release_HEAD"});
    place.ask(200, "PATCH", "/repos/alice/r", body);
    let file = "/repos/alice/r/contents/release_HEAD.txt";
    for path in [file.to_string(), format!("{file}?ref=release_HEAD")] {
        let answer = place.ask(200, "GET", &path, json!({}));
        assert_eq!(answer["name"], "release_HEAD.txt", "{path}");
    }
    assert_eq!(place.git().find("release_HEAD"), Ok(Some(tip)));
    assert_eq!(place.git().find("ORIG_HEAD"), Ok(None));
}

/// A directory where a ref could be is no ref, and nothing lies below a ref.
#[test]
fn a_directory_of_refs_is_not_a_branch() {
    let place = Place::new("directory", &[]);
    let (main, dir) = (place.tip("main").unwrap(), place.dir());
    let next = place.commit("main", "next.txt");
    let heads = dir.join("refs/heads");
    place.git().set_branch("feature/x", &main).unwrap();
    assert_eq!(place.git().find("feature").unwrap(), None);
    assert_eq!(place.git().find("main/x").unwrap(), None);
    place.git().set_branch("refs/tags/feature", &next).unwrap();
    assert_eq!(place.git().find("feature").unwrap(), Some(next));

    fs::remove_file(heads.join("feature/x")).unwrap();
    assert_eq!(fs::read_dir(heads.join("feature")).unwrap().count(), 0);
    let packed = dir.join("packed-refs");
    let line = format!("{main} refs/heads/feature\n");
    fs::write(
        &packed,
        fs::read_to_string(&packed).unwrap_or_default() + &line,
    )
    .unwrap();
    assert_eq!(place.git().find("feature").unwrap(), Some(main));
}

#[test]
fn a_failed_merge_records_nothing_and_can_be_repeated() {
    for branch in ["main", "topic"] {
        let mut place = Place::new(&format!("no-commit-{branch}"), &["topic"]);
        let hidden = place.hide(&place.tip(branch).unwrap());
        assert!(place.merge(1).is_err(), "{branch}");
        assert!(
            place
                .call("GET", "/repos/alice/r/pulls/1/files", json!({}))
                .is_err()
        );
        place.assert_open(1);
        fs::rename(hidden.0, hidden.1).unwrap();
        assert_eq!(place.merge(1).unwrap().0, 200, "{branch}");
    }
}

#[test]
fn a_base_that_moved_since_it_was_read_stays_as_it_is() {
    let mut place = Place::new("moved", &["topic"]);
    let (base, head) = (place.tip("main").unwrap(), place.tip("topic").unwrap());
    let mut git = place.git();
    let moved = place.commit("main", "pushed.txt");
    assert!(!land(&mut place.st, 0, &mut git, &base, &head).unwrap());
    assert_eq!(place.tip("main"), Some(moved));
    place.assert_open(1);

    assert_eq!(place.merge(1).unwrap().0, 200);
    let tip = place.tip("main").unwrap();
    let files = place.git().flatten(&tip).unwrap();
    assert!(files.contains_key("pushed.txt") && files.contains_key("topic.txt"));
}

#[test]
fn a_merge_without_its_record_is_recorded_by_the_next_request() {
    let mut place = Place::new("no-record", &["topic"]);
    let (base, head) = (place.tip("main").unwrap(), place.tip("topic").unwrap());
    announce(&mut place.st, 0, Some(&head)).unwrap();
    place.st = HubStore::open(&place.root).unwrap();
    place.assert_open(1);

    place.git().move_branch("main", &head, Some(&base)).unwrap();
    place.st = HubStore::open(&place.root).unwrap();
    let pull = place.pull(1);
    assert_eq!(pull["merged"], true, "{pull}");
    assert_eq!(pull["merge_commit_sha"], json!(head.to_hex()));
    assert_eq!(pull["merged_by"]["login"], "alice");
    assert_eq!(place.merge(1).unwrap().0, 405);
    assert_eq!(place.tip("main"), Some(head));
}

#[test]
fn a_merge_without_its_record_is_not_lost_by_a_change() {
    for change in [json!({"base": "other"}), json!({"state": "closed"})] {
        let mut place = Place::new("no-record-change", &["topic"]);
        let (base, head) = (place.tip("main").unwrap(), place.tip("topic").unwrap());
        announce(&mut place.st, 0, Some(&head)).unwrap();
        place.git().move_branch("main", &head, Some(&base)).unwrap();
        let hidden = place.hide(&head);
        let path = "/repos/alice/r/pulls/1";
        assert!(place.call("PATCH", path, change.clone()).is_err());
        let pull = &place.st.db.pulls[0];
        assert_eq!((pull.base.as_str(), pull.state.as_str()), ("main", "open"));

        fs::rename(hidden.0, hidden.1).unwrap();
        place.ask(200, "PATCH", path, change);
        let pull = place.pull(1);
        assert_eq!(pull["merged"], true, "{pull}");
        assert_eq!(pull["merge_commit_sha"], json!(head.to_hex()));
    }
}

#[test]
fn nothing_is_stored_by_a_name_whose_commit_is_not_there() {
    let mut place = Place::new("no-target", &[]);
    let main = place.tip("main").unwrap();
    let text = format!("object {}\ntype commit\ntag v0\n\nv0\n", main.to_hex());
    let tag = RawObject::new(ObjectKind::Tag, text.into_bytes());
    let mut repo = arks_repo::Repository::open(place.dir()).unwrap();
    let format = repo.object_format();
    let tag = repo.store_mut().put(format, &tag).unwrap();
    place.git().move_branch("refs/tags/v0", &tag, None).unwrap();
    let hidden = place.hide(&main);
    let success = json!({"state": "success"});
    let posts = [
        ("/repos/alice/r/statuses/main", success.clone()),
        ("/repos/alice/r/statuses/v0", success),
        ("/repos/alice/r/releases", json!({"tag_name": "v1"})),
    ];
    for (path, body) in &posts {
        assert!(place.call("POST", path, body.clone()).is_err(), "{path}");
    }
    assert!(place.st.db.statuses.is_empty() && place.st.db.releases.is_empty());
    assert_eq!(place.git().find("refs/tags/v1"), Ok(None));
    assert_eq!(place.git().find(&main.to_hex()), Ok(None));

    fs::rename(hidden.0, hidden.1).unwrap();
    for (path, body) in &posts {
        place.ask(201, "POST", path, body.clone());
    }
    let shas = place.st.db.statuses.iter().map(|s| s.sha.clone());
    assert_eq!(shas.collect::<Vec<_>>(), [main.to_hex(), main.to_hex()]);
    assert_eq!(place.git().find("refs/tags/v1"), Ok(Some(main)));
}

#[test]
fn a_commit_search_says_when_a_commit_was_left_out() {
    let mut place = Place::new("search", &["topic"]);
    let hidden = place.hide(&place.tip("main").unwrap());
    for left_out in [true, false] {
        let answer = place.ask(200, "GET", "/search/commits?q=topic", json!({}));
        assert_eq!(answer["incomplete_results"], left_out, "{answer}");
        assert_eq!(answer["total_count"], 1, "{answer}");
        if left_out {
            fs::rename(&hidden.0, &hidden.1).unwrap();
        }
    }
}

#[test]
fn an_automatic_merge_that_fails_does_not_stop_the_others() {
    let mut place = Place::new("auto", &["one", "two"]);
    for pull in &mut place.st.db.pulls {
        pull.auto_merge = Some("merge".into());
    }
    let hidden = place.hide(&place.tip("one").unwrap());
    try_auto_merge(&mut place.st, "alice", "r");
    place.assert_open(1);
    assert_eq!(place.pull(2)["merged"], true);

    fs::rename(hidden.0, hidden.1).unwrap();
    try_auto_merge(&mut place.st, "alice", "r");
    assert_eq!(place.pull(1)["merged"], true);
}

#[test]
fn a_new_ref_does_not_replace_one() {
    let mut place = Place::new("new-ref", &["topic"]);
    let (main, topic) = (place.tip("main").unwrap(), place.tip("topic"));
    let body = json!({"ref": "refs/heads/topic", "sha": main.to_hex()});
    place.ask(422, "POST", "/repos/alice/r/git/refs", body);
    assert_eq!(place.tip("topic"), topic);
    let body = json!({"ref": "refs/heads/other", "sha": main.to_hex()});
    place.ask(201, "POST", "/repos/alice/r/git/refs", body);
    assert_eq!(place.tip("other"), Some(main));
}
