//! A checkout joined from the forge whose MR is then rebased and
//! force-pushed from elsewhere, on a disposable forge: its commits came from
//! the remote, as the record of the remote commit it came from tells, so
//! `ws remove`, `ws add`, `start --from`, `ws prune` and `status` treat it as
//! stale rather than as work pushed nowhere. Each with both shapes of a
//! rebase that `git cherry` does not match: a commit redone with other
//! content (as a version bump was), and a commit whose patch changed. A commit of its own on
//! top is still held.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use support::{Forge, failed, mention, stdout, text};

const COMMON: &str = "swan-lake-common";
const CONSUMER_BRANCH: &str = "sl-0001-x";

/// How the MR's commits change when it is rebased elsewhere.
#[derive(Debug, Clone, Copy)]
enum Shape {
    /// A change, then a version bump; rebased, the change is the same patch
    /// but the bump is redone with another version.
    VersionBump,
    /// One change, whose patch the rebase changed.
    PatchChanged,
}

const SHAPES: [Shape; 2] = [Shape::VersionBump, Shape::PatchChanged];

impl Shape {
    fn name(self) -> &'static str {
        match self {
            Shape::VersionBump => "bump",
            Shape::PatchChanged => "patch",
        }
    }

    /// The commits of the MR on a branch at `dir`: `rebased` for the ones
    /// made by the rebase elsewhere.
    fn commit(self, f: &Forge, dir: &Path, rebased: bool) {
        let commit = |file: &str, value: &str, subject: &str| {
            fs::write(dir.join(file), value).unwrap();
            f.git(dir, &["add", file]);
            f.git(dir, &["commit", "-qm", subject]);
        };
        match (self, rebased) {
            (Shape::VersionBump, false) => {
                commit("notes.txt", "a change", "a change");
                commit("version.txt", "0.15.1", "version 0.15.1");
            }
            (Shape::VersionBump, true) => {
                commit("notes.txt", "a change", "a change");
                commit("version.txt", "0.16.2", "version 0.16.2");
            }
            (Shape::PatchChanged, false) => commit("notes.txt", "a change", "a change"),
            (Shape::PatchChanged, true) => commit("notes.txt", "a change, reworked", "a change"),
        }
    }

    /// The subjects of the old commits that no patch on the rebased MR
    /// matches.
    fn unmatched(self) -> &'static str {
        match self {
            Shape::VersionBump => "version 0.15.1",
            Shape::PatchChanged => "a change",
        }
    }
}

fn short(sha: &str) -> &str {
    &sha[..12]
}

struct Joined {
    f: Forge,
    shape: Shape,
    work: PathBuf,
    ws: PathBuf,
    consumer: PathBuf,
    common: PathBuf,
    /// The common MR's head when it was joined.
    old: String,
}

/// Common's MR 1 from its branch `feature`, with the commits of `shape`,
/// and swan-lake's MR 5, which names it, joined with `swl start --from
/// swan-lake#5` in `<work>/sl-0001-x`.
fn joined(name: &str, shape: Shape) -> Joined {
    let f = Forge::new(&format!("{name}-{}", shape.name()));
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let dir = f.clone_elsewhere(COMMON, "mr-author");
    f.git(&dir, &["switch", "-qc", "feature"]);
    shape.commit(&f, &dir, false);
    f.git(&dir, &["push", "-q", "origin", "feature"]);
    let old = f.git(&dir, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&dir).unwrap();
    set_mr_head(&f, COMMON, 1, &old);
    f.api.set_pr(COMMON, 1, "open", "feature", &old, None);

    let dir = f.clone_elsewhere("swan-lake", "consumer-author");
    f.git(&dir, &["switch", "-qc", CONSUMER_BRANCH]);
    fs::write(
        dir.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    f.git(&dir, &["add", "swl.toml"]);
    f.git(&dir, &["commit", "-qm", "consumer: use the MR"]);
    f.git(&dir, &["push", "-q", "origin", CONSUMER_BRANCH]);
    let head = f.git(&dir, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&dir).unwrap();
    set_mr_head(&f, "swan-lake", 5, &head);

    stdout(&f.swl(&work, &["start", "--from", "swan-lake#5"]));
    let ws = work.join(CONSUMER_BRANCH);
    let j = Joined {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        work,
        shape,
        old,
        f,
    };
    assert_eq!(j.f.git(&j.common, &["rev-parse", "HEAD"]), j.old);
    j
}

fn set_mr_head(f: &Forge, repo: &str, n: u64, head: &str) {
    f.git(
        &f.forge_repo(repo),
        &["update-ref", &format!("refs/pull/{n}/head"), head],
    );
}

impl Joined {
    /// Elsewhere, common's master moves on, and the MR is rebased onto it
    /// (by its shape) and force-pushed. Returns its new head.
    fn force_push(&self) -> String {
        let f = &self.f;
        f.commit_file_on_forge(COMMON, "master", "other.txt", "o");
        let dir = f.clone_elsewhere(COMMON, "rebaser");
        f.git(&dir, &["switch", "-qc", "feature", "origin/master"]);
        self.shape.commit(f, &dir, true);
        f.git(&dir, &["push", "-q", "--force", "origin", "feature"]);
        let new = f.git(&dir, &["rev-parse", "HEAD"]);
        fs::remove_dir_all(&dir).unwrap();
        set_mr_head(f, COMMON, 1, &new);
        f.api.set_pr(COMMON, 1, "open", "feature", &new, None);
        // The old commits that git cherry does not match are on no remote
        // branch any more.
        let source = f.source(COMMON);
        f.git(&source, &["fetch", "-q", "--prune", "origin"]);
        let unmatched = f.git(
            &source,
            &["log", "--format=%s", &self.old, "--not", "--remotes=origin"],
        );
        assert!(unmatched.contains(self.shape.unmatched()), "{unmatched}");
        let cherry = f.git(&source, &["cherry", "origin/feature", &self.old]);
        assert!(cherry.lines().any(|l| l.starts_with("+ ")), "{cherry}");
        new
    }

    /// A commit of its own in the common checkout; its `<short sha>
    /// <subject>`.
    fn commit_local(&self) -> String {
        fs::write(self.common.join("local.txt"), "mine").unwrap();
        self.f.git(&self.common, &["add", "local.txt"]);
        self.f.git(&self.common, &["commit", "-qm", "local work"]);
        self.f.git(&self.common, &["log", "-1", "--format=%h %s"])
    }

    fn record(&self) -> String {
        self.f.git(
            &self.f.source(COMMON),
            &["config", "--get", "branch.feature.swlRemote"],
        )
    }

    fn common_branch(&self) -> String {
        self.f
            .git(&self.f.source(COMMON), &["branch", "--list", "feature"])
    }

    fn ws_s(&self) -> String {
        self.ws.display().to_string()
    }
}

#[test]
fn ws_remove_neither_holds_nor_keeps_a_branch_whose_mr_was_force_pushed() {
    for shape in SHAPES {
        let j = joined("fp-remove", shape);
        assert_eq!(j.record(), j.old);
        j.force_push();
        let out = stdout(&j.f.swl(&j.work, &["ws", "remove", "--workspace", &j.ws_s()]));
        assert!(
            out.contains(&format!(
                "deleted the branch feature of {COMMON}: its commits are on remote branches"
            )),
            "{shape:?}: {out}"
        );
        assert!(!out.contains("keeping"), "{shape:?}: {out}");
        assert!(!j.ws.exists());
        assert!(j.common_branch().is_empty(), "{shape:?}");
        // The record went with the branch.
        assert!(
            support::git_in(
                &j.f.source(COMMON),
                &["config", "--get", "branch.feature.swlRemote"]
            )
            .is_none()
        );
    }
}

#[test]
fn ws_add_resets_a_kept_branch_whose_mr_was_force_pushed_and_ws_remove_force_deletes_it() {
    for shape in SHAPES {
        let j = joined("fp-add", shape);
        // The workspace removed by hand: the branch is kept in the source.
        fs::remove_dir_all(&j.ws).unwrap();
        let new = j.force_push();
        let add = [
            "ws",
            "add",
            "swan-lake-common@lib",
            "--workspace",
            &j.ws_s(),
            "--branch",
            "feature",
            "--no-env",
        ];
        let out = stdout(&j.f.swl(&j.work, &add));
        assert!(
            out.contains(&format!(
                "swl ws add: reset the branch feature of {} from {} to origin/feature at {}: it \
                 had diverged, and its MR was force-pushed from elsewhere, and its commits came \
                 from the remote",
                j.f.source(COMMON).display(),
                short(&j.old),
                short(&new)
            )),
            "{shape:?}: {out}"
        );
        assert_eq!(j.f.git(&j.common, &["rev-parse", "HEAD"]), new);
        assert_eq!(j.record(), new);

        // Force-pushed once more: --force deletes the branch too.
        let dir = j.f.clone_elsewhere(COMMON, "amender");
        j.f.git(&dir, &["switch", "-q", "feature"]);
        j.f.git(&dir, &["commit", "-q", "--amend", "-m", "amended"]);
        j.f.git(&dir, &["push", "-q", "--force", "origin", "feature"]);
        let out = stdout(&j.f.swl(
            &j.work,
            &["ws", "remove", "--force", "--workspace", &j.ws_s()],
        ));
        assert!(
            out.contains(&format!("deleted the branch feature of {COMMON}")),
            "{shape:?}: {out}"
        );
        assert!(!out.contains("anyway"), "{shape:?}: {out}");
        assert!(j.common_branch().is_empty(), "{shape:?}");
    }
}

#[test]
fn start_from_moves_a_kept_checkout_to_the_mr_head() {
    for shape in SHAPES {
        let j = joined("fp-start", shape);
        let from = ["start", "--from", "swan-lake#5"];
        let new = j.force_push();
        let out = stdout(&j.f.swl(&j.work, &from));
        assert!(
            out.contains(&format!(
                "{}: moved from {} to {}: the MR was force-pushed",
                j.common.display(),
                short(&j.old),
                short(&new)
            )),
            "{shape:?}: {out}"
        );
        assert!(
            out.contains(&format!(
                "{}: kept, on {CONSUMER_BRANCH}",
                j.consumer.display()
            )),
            "{out}"
        );
        assert_eq!(j.f.git(&j.common, &["rev-parse", "HEAD"]), new);
        assert_eq!(
            j.f.git(&j.common, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(j.record(), new);

        // Only behind the MR: a fast-forward.
        let ahead =
            j.f.commit_file_on_forge(COMMON, "feature", "more.txt", "more");
        set_mr_head(&j.f, COMMON, 1, &ahead);
        j.f.api.set_pr(COMMON, 1, "open", "feature", &ahead, None);
        let out = stdout(&j.f.swl(&j.work, &from));
        assert!(
            out.contains(&format!(
                "{}: moved from {} to {}, a fast-forward",
                j.common.display(),
                short(&new),
                short(&ahead)
            )),
            "{out}"
        );
        assert_eq!(j.f.git(&j.common, &["rev-parse", "HEAD"]), ahead);
    }
}

#[test]
fn start_from_stops_at_a_joined_checkout_on_another_branch_and_start_keeps_it() {
    let j = joined("fp-other", Shape::PatchChanged);
    j.f.git(&j.common, &["switch", "-qc", "other"]);
    let out = j.f.swl(&j.work, &["start", "--from", "swan-lake#5"]);
    failed(
        &out,
        2,
        &format!(
            "{0} is on other, not on feature, the branch of the MR: git -C {0} switch feature, \
             or swl ws remove the workspace, then rerun; nothing was changed",
            j.common.display()
        ),
    );
    j.f.git(&j.common, &["switch", "-q", "--detach"]);
    let out = j.f.swl(&j.work, &["start", "--from", "swan-lake#5"]);
    failed(
        &out,
        2,
        &format!(
            "{} is detached at {}, not on feature, the branch of the MR",
            j.common.display(),
            short(&j.old)
        ),
    );
    // Plain start keeps a checkout on another branch, as it is.
    j.f.git(&j.common, &["switch", "-q", "other"]);
    let out = stdout(&j.f.swl(
        &j.work,
        &[
            "start",
            CONSUMER_BRANCH,
            "swan-lake",
            "swan-lake-common@lib",
            "--branch",
            "feature",
        ],
    ));
    assert!(
        out.contains(&format!(
            "{}: kept, on other, not feature; not changed",
            j.common.display()
        )),
        "{out}"
    );
    assert_eq!(
        j.f.git(&j.common, &["symbolic-ref", "--short", "HEAD"]),
        "other"
    );
}

#[test]
fn ws_prune_removes_a_joined_checkout_once_its_force_pushed_mr_merged() {
    for shape in SHAPES {
        let j = joined("fp-prune", shape);
        let new = j.force_push();
        // The rebased MR lands, and the forge deletes its branch; so does
        // the consumer's.
        let forge = j.f.forge_repo(COMMON);
        j.f.git(&forge, &["update-ref", "refs/heads/master", &new]);
        j.f.git(&forge, &["update-ref", "-d", "refs/heads/feature"]);
        j.f.api
            .set_pr(COMMON, 1, "merged", "feature", &new, Some(&new));
        let consumer_forge = j.f.forge_repo("swan-lake");
        let consumer_head = j.f.git(&j.consumer, &["rev-parse", "HEAD"]);
        j.f.git(
            &consumer_forge,
            &["update-ref", "refs/heads/master", &consumer_head],
        );
        j.f.git(
            &consumer_forge,
            &["update-ref", "-d", &format!("refs/heads/{CONSUMER_BRANCH}")],
        );
        let out = stdout(&j.f.swl(&j.f.root, &["ws", "prune"]));
        assert!(
            out.contains(&format!(
                "├─ removed {}\n├─ deleted the branch feature of {COMMON} (was {}): \
                 {} merged it rebased\n",
                j.common.display(),
                short(&j.old),
                mention(COMMON, 1)
            )),
            "{shape:?}: {out}"
        );
        assert!(out.ends_with("removed 1 workspace, kept 0"), "{out}");
        assert!(!j.ws.exists());
        assert!(j.common_branch().is_empty());
        assert!(
            support::git_in(
                &j.f.source(COMMON),
                &["config", "--get", "branch.feature.swlRemote"]
            )
            .is_none()
        );
    }
}

#[test]
fn status_says_the_mr_was_force_pushed_elsewhere_and_writes_no_record() {
    for shape in SHAPES {
        let j = joined("fp-status", shape);
        j.force_push();
        let out = stdout(&j.f.swl(&j.consumer, &["status"]));
        let line = out
            .lines()
            .find(|l| l.contains("swan-lake-common@lib  "))
            .unwrap_or_else(|| panic!("{out}"));
        assert!(
            line.contains("MR force-pushed elsewhere; superseded"),
            "{shape:?}: {out}"
        );
        assert!(
            line.contains("next: git -C swan-lake-common@lib reset --keep origin/feature"),
            "{out}"
        );
        assert!(!line.contains("needs publish"), "{out}");
        assert_eq!(j.record(), j.old);
        let ls = stdout(&j.f.swl(&j.f.root, &["ls"]));
        assert!(!ls.contains("needs publish"), "{ls}");
    }
}

#[test]
fn a_commit_of_its_own_on_a_force_pushed_branch_is_held_and_named_alone() {
    for shape in SHAPES {
        let j = joined("fp-local", shape);
        let local = j.commit_local();
        let local_sha = j.f.git(&j.common, &["rev-parse", "HEAD"]);
        j.force_push();
        let source = j.f.source(COMMON);
        let remedy = format!(
            "to keep them: git -C {} rebase --onto origin/feature {} feature, then swl publish; \
             to drop them: swl ws remove --force, then git -C {} branch -D feature",
            j.common.display(),
            short(&j.old),
            source.display()
        );
        let message = format!(
            "its MR was force-pushed from elsewhere (origin/feature does not have {}, which \
             feature came from), and feature has commits of its own, on no remote branch:\n  \
             {local}\n{remedy}",
            short(&j.old)
        );

        // ws remove holds it, naming only the local commit.
        let out =
            j.f.swl(&j.work, &["ws", "remove", "--workspace", &j.ws_s()]);
        failed(&out, 2, "holds work that is not committed or pushed");
        let all = text(&out);
        assert!(
            all.contains("keeping swan-lake-common@lib: branch feature: its MR was force-pushed"),
            "{shape:?}: {all}"
        );
        // Its lines, under the tree's glyphs.
        for l in message.lines() {
            assert!(all.contains(l.trim_start()), "{l}\n{all}");
        }
        assert!(!all.contains(shape.unmatched()), "{shape:?}: {all}");
        assert!(j.common.exists());

        // start --from stops with it, and changes nothing.
        let out = j.f.swl(&j.work, &["start", "--from", "swan-lake#5"]);
        failed(&out, 2, &message);
        assert!(
            text(&out).contains("not moved to the MR head"),
            "{}",
            text(&out)
        );
        assert_eq!(j.f.git(&j.common, &["rev-parse", "HEAD"]), local_sha);

        // status says how to keep them, not a bare publish.
        let out = stdout(&j.f.swl(&j.consumer, &["status"]));
        let line = out
            .lines()
            .find(|l| l.contains("swan-lake-common@lib  "))
            .unwrap_or_else(|| panic!("{out}"));
        assert!(
            line.contains(&format!(
                "needs publish  waits: anyone  next: its MR was force-pushed elsewhere: git -C \
                 swan-lake-common@lib rebase --onto origin/feature {} feature, then swl publish \
                 swan-lake",
                short(&j.old)
            )),
            "{out}"
        );

        // The remedy keeps the commit, on the MR head.
        j.f.git(
            &j.common,
            &[
                "rebase",
                "-q",
                "--onto",
                "origin/feature",
                &j.old,
                "feature",
            ],
        );
        assert_eq!(
            j.f.git(&j.common, &["log", "--format=%s", "origin/feature..HEAD"]),
            "local work"
        );
        j.f.git(&j.common, &["reset", "-q", "--hard", &local_sha]);

        // Removed by hand, ws add refuses to reset the kept branch.
        fs::remove_dir_all(&j.ws).unwrap();
        let out = j.f.swl(
            &j.work,
            &[
                "ws",
                "add",
                "swan-lake-common@lib",
                "--workspace",
                &j.ws_s(),
                "--branch",
                "feature",
                "--no-env",
            ],
        );
        failed(
            &out,
            2,
            &format!(
                "branch feature has diverged from origin/feature: its MR was force-pushed from \
                 elsewhere (origin/feature does not have {}, which feature came from), and \
                 feature has commits of its own, on no remote branch:\n  {local}\nto keep them: \
                 git rebase --onto origin/feature {0} feature in a checkout of feature, then swl \
                 publish; to drop them: git -C {} branch -D feature\nthen rerun to join afresh",
                short(&j.old),
                source.display()
            ),
        );
        assert_eq!(j.f.git(&source, &["rev-parse", "feature"]), local_sha);
    }
}

/// Zwanenzang's MR 2, merged by a fast-forward of master, joined detached at
/// its head through swan-lake's MR 5, beside common's MR 3 merged at its
/// master, through which lib/zwanenzang is overridden; then zwanenzang's
/// master is rewritten elsewhere (by the shape) and force-pushed, so that
/// the joined rev is on no remote branch.
fn detached(name: &str, shape: Shape) -> (Forge, PathBuf, PathBuf, String) {
    let f = Forge::new(&format!("{name}-{}", shape.name()));
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let dir = f.clone_elsewhere("zwanenzang", "zw-author");
    let base = f.git(&dir, &["rev-parse", "HEAD"]);
    shape.commit(&f, &dir, false);
    f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
    let merged = f.git(&dir, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&dir).unwrap();
    f.api.set_pr(
        "zwanenzang",
        2,
        "merged",
        "refs/pull/2/head",
        &merged,
        Some(&merged),
    );
    let common_master = f.git(&f.forge_repo(COMMON), &["rev-parse", "master"]);
    f.api.set_pr(
        COMMON,
        3,
        "merged",
        "refs/pull/3/head",
        &common_master,
        Some(&common_master),
    );
    let dir = f.clone_elsewhere("swan-lake", "consumer-author");
    f.git(&dir, &["switch", "-qc", CONSUMER_BRANCH]);
    fs::write(
        dir.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 3\n\n\
         [inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 2\n",
    )
    .unwrap();
    f.git(&dir, &["add", "swl.toml"]);
    f.git(&dir, &["commit", "-qm", "consumer: use the MR"]);
    f.git(&dir, &["push", "-q", "origin", CONSUMER_BRANCH]);
    let head = f.git(&dir, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&dir).unwrap();
    set_mr_head(&f, "swan-lake", 5, &head);
    stdout(&f.swl(&work, &["start", "--from", "swan-lake#5"]));
    let ws = work.join(CONSUMER_BRANCH);
    let zw = ws.join("zwanenzang@zwanenzang");
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), merged);

    let dir = f.clone_elsewhere("zwanenzang", "zw-rewriter");
    f.git(&dir, &["reset", "-q", "--hard", &base]);
    fs::write(dir.join("other.txt"), "o").unwrap();
    f.git(&dir, &["add", "other.txt"]);
    f.git(&dir, &["commit", "-qm", "other"]);
    shape.commit(&f, &dir, true);
    f.git(&dir, &["push", "-q", "--force", "origin", "HEAD:master"]);
    fs::remove_dir_all(&dir).unwrap();
    let source = f.source("zwanenzang");
    f.git(&source, &["fetch", "-q", "--prune", "origin"]);
    assert!(
        !f.git(
            &source,
            &["log", "--format=%s", &merged, "--not", "--remotes=origin"]
        )
        .is_empty()
    );
    (f, ws, zw, merged)
}

fn kept_branches(f: &Forge) -> String {
    f.git(&f.source("zwanenzang"), &["branch", "--list", "swl-kept/*"])
}

#[test]
fn a_detached_shared_checkout_whose_rev_was_force_pushed_away_goes_without_a_kept_branch() {
    for shape in SHAPES {
        // ws remove: not held, no swl-kept branch, with --force too.
        let (f, ws, zw, _) = detached("fp-detached-remove", shape);
        let out = stdout(&f.swl(
            &f.root,
            &[
                "ws",
                "remove",
                "--force",
                "--workspace",
                &ws.display().to_string(),
            ],
        ));
        assert!(!out.contains("anyway"), "{shape:?}: {out}");
        assert!(!out.contains("swl-kept"), "{shape:?}: {out}");
        assert!(out.contains(&format!("removed {}", zw.display())), "{out}");
        assert!(kept_branches(&f).is_empty(), "{shape:?}");

        // Removed by hand: ws add prunes its registration without one.
        let (f, ws, zw, merged) = detached("fp-detached-gone", shape);
        fs::remove_dir_all(&zw).unwrap();
        let out = stdout(&f.swl(
            &f.root,
            &[
                "ws",
                "add",
                "zwanenzang@zwanenzang",
                "--workspace",
                &ws.display().to_string(),
                "--no-env",
            ],
        ));
        assert!(
            out.contains(&format!(
                "pruned the worktree {} (detached at {merged}) of {}, whose directory is gone \
                 (git worktree remove)\n",
                zw.display(),
                f.source("zwanenzang").display()
            )),
            "{shape:?}: {out}"
        );
        assert!(!out.contains("swl-kept"), "{shape:?}: {out}");
        assert!(kept_branches(&f).is_empty(), "{shape:?}");
    }
}

/// The consumer's branch lands on the forge's master, and the forge deletes
/// it.
fn land_consumer(f: &Forge, consumer: &Path) {
    let forge = f.forge_repo("swan-lake");
    let head = f.git(consumer, &["rev-parse", "HEAD"]);
    f.git(&forge, &["update-ref", "refs/heads/master", &head]);
    f.git(
        &forge,
        &["update-ref", "-d", &format!("refs/heads/{CONSUMER_BRANCH}")],
    );
}

#[test]
fn ws_prune_removes_a_detached_shared_checkout_whose_rev_was_force_pushed_away() {
    for shape in SHAPES {
        let (f, ws, zw, _) = detached("fp-detached-prune", shape);
        land_consumer(&f, &ws.join("swan-lake"));
        let out = stdout(&f.swl(&f.root, &["ws", "prune"]));
        assert!(
            out.contains(&format!("removed {}\n", zw.display())),
            "{shape:?}: {out}"
        );
        assert!(out.ends_with("removed 1 workspace, kept 0"), "{out}");
        assert!(!ws.exists());
        assert!(kept_branches(&f).is_empty(), "{shape:?}");
    }
}

/// A commit of its own in the checkout at `dir`; its full sha.
fn commit_own(f: &Forge, dir: &Path) -> String {
    fs::write(dir.join("local.txt"), "mine").unwrap();
    f.git(dir, &["add", "local.txt"]);
    f.git(dir, &["commit", "-qm", "local work"]);
    f.git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn a_commit_of_its_own_on_a_recorded_detached_checkout_is_kept_on_a_branch() {
    let kept = format!("swl-kept/{CONSUMER_BRANCH}-zwanenzang@zwanenzang");
    for shape in SHAPES {
        // ws remove --force keeps it on swl-kept/…, alone.
        let (f, ws, zw, _) = detached("fp-detached-own", shape);
        let local = commit_own(&f, &zw);
        let out = stdout(&f.swl(
            &f.root,
            &[
                "ws",
                "remove",
                "--force",
                "--workspace",
                &ws.display().to_string(),
            ],
        ));
        assert!(
            out.contains(&format!(
                "kept the commits of zwanenzang@zwanenzang, detached at {local}, on the branch \
                 {kept} of zwanenzang:"
            )),
            "{shape:?}: {out}"
        );
        assert!(out.contains("local work"), "{out}");
        assert!(!out.contains(shape.unmatched()), "{shape:?}: {out}");
        assert_eq!(f.git(&f.source("zwanenzang"), &["rev-parse", &kept]), local);

        // Removed by hand: ws add keeps it on swl-kept/… too.
        let (f, ws, zw, _) = detached("fp-detached-own-gone", shape);
        let local = commit_own(&f, &zw);
        fs::remove_dir_all(&zw).unwrap();
        let out = stdout(&f.swl(
            &f.root,
            &[
                "ws",
                "add",
                "zwanenzang@zwanenzang",
                "--workspace",
                &ws.display().to_string(),
                "--no-env",
            ],
        ));
        assert!(
            out.contains(&format!(
                "its commits on no remote branch are kept on the branch {kept}:\n"
            )),
            "{shape:?}: {out}"
        );
        assert!(!out.contains(shape.unmatched()), "{shape:?}: {out}");
        assert_eq!(f.git(&f.source("zwanenzang"), &["rev-parse", &kept]), local);
    }
}

#[test]
fn start_from_moves_a_detached_checkout_to_a_new_merge_commit_but_not_back() {
    let (f, _, zw, merged) = detached("fp-detached-move", Shape::PatchChanged);
    let source = f.source("zwanenzang");
    let master = f.git(&source, &["rev-parse", "origin/master"]);
    f.api.set_pr(
        "zwanenzang",
        2,
        "merged",
        "refs/pull/2/head",
        &master,
        Some(&master),
    );
    let from = ["start", "--from", "swan-lake#5"];
    let out = stdout(&f.swl(&f.root, &from));
    assert!(
        out.contains(&format!(
            "{}: moved from {} to {}, the MR's merge commit",
            zw.display(),
            short(&merged),
            short(&master)
        )),
        "{out}"
    );
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), master);
    // A commit of its own, the merge commit elsewhere: stopped, with how
    // to keep or drop it.
    let newer = f.commit_on_forge("zwanenzang", "master", "z-newer");
    f.git(&source, &["fetch", "-q", "origin"]);
    commit_own(&f, &zw);
    f.api.set_pr(
        "zwanenzang",
        2,
        "merged",
        "refs/pull/2/head",
        &newer,
        Some(&newer),
    );
    failed(
        &f.swl(&f.root, &from),
        2,
        &format!(
            "to keep them: git -C {0} switch -c <branch>; to drop them: swl ws remove --force, \
             then git -C {1} branch -D swl-kept/{CONSUMER_BRANCH}-zwanenzang@zwanenzang; not \
             moved to the MR head {2}",
            zw.display(),
            source.display(),
            short(&newer)
        ),
    );
    // Ahead of the merge commit: kept as it is.
    f.api.set_pr(
        "zwanenzang",
        2,
        "merged",
        "refs/pull/2/head",
        &master,
        Some(&master),
    );
    f.git(&zw, &["switch", "-q", "--detach", &newer]);
    let out = stdout(&f.swl(&f.root, &from));
    assert!(
        out.contains(&format!(
            "{}: kept, detached at {}",
            zw.display(),
            short(&newer)
        )),
        "{out}"
    );
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), newer);
}

#[test]
fn start_from_stops_at_a_dirty_joined_checkout_and_at_own_commits_behind_the_mr() {
    // Dirty, its MR force-pushed: stopped, nothing changed.
    let j = joined("fp-dirty", Shape::PatchChanged);
    j.force_push();
    fs::write(j.common.join("scratch.txt"), "x").unwrap();
    let out = j.f.swl(&j.work, &["start", "--from", "swan-lake#5"]);
    failed(
        &out,
        2,
        &format!(
            "{} (on feature at {}) is not at the MR head ",
            j.common.display(),
            short(&j.old)
        ),
    );
    let all = text(&out);
    assert!(
        all.contains(
            "it has uncommitted or untracked files, which stay as they are: ?? scratch.txt"
        ),
        "{all}"
    );
    assert!(
        all.contains("stash or remove them, then rerun to move it"),
        "{all}"
    );
    assert_eq!(j.f.git(&j.common, &["rev-parse", "HEAD"]), j.old);

    // A commit of its own, the MR moved on without a force-push: stopped,
    // with a plain rebase onto it.
    let j = joined("fp-own-behind", Shape::PatchChanged);
    let local = j.commit_local();
    let ahead =
        j.f.commit_file_on_forge(COMMON, "feature", "more.txt", "more");
    set_mr_head(&j.f, COMMON, 1, &ahead);
    let out = j.f.swl(&j.work, &["start", "--from", "swan-lake#5"]);
    failed(
        &out,
        2,
        &format!(
            "is not at the MR head {}, and has commits on no remote branch:\n  {local}\nto keep \
             them: git -C {} rebase origin/feature, then swl publish; to drop them: swl ws \
             remove --force, then git -C {} branch -D feature",
            short(&ahead),
            j.common.display(),
            j.f.source(COMMON).display()
        ),
    );
}
