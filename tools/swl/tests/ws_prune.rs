//! `swl ws prune` on a disposable forge: every workspace whose checkouts
//! hold nothing that is not in their bases goes, with its merged branches;
//! the others are kept, each with why. `swl ls` marks the same ones
//! `removable`.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use support::{Forge, stdout};

const COMMON: &str = "swan-lake-common";

struct Work {
    f: Forge,
    work: PathBuf,
}

impl Work {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        let work = f.root.join("work");
        fs::create_dir_all(&work).unwrap();
        Self { f, work }
    }

    /// `swl start <name> swan-lake swan-lake-common@lib`.
    fn start(&self, name: &str) -> PathBuf {
        stdout(&self.f.swl(
            &self.work,
            &["start", name, "swan-lake", "swan-lake-common@lib"],
        ));
        self.work.join(name)
    }

    fn prune(&self, args: &[&str]) -> String {
        let mut all = vec!["ws", "prune"];
        all.extend(args);
        stdout(&self.f.swl(&self.f.root, &all))
    }

    /// The source's local branches named `branch`.
    fn branches(&self, repo: &str, branch: &str) -> String {
        self.f
            .git(&self.f.source(repo), &["branch", "--list", branch])
    }

    fn worktrees(&self, repo: &str) -> String {
        self.f.git(&self.f.source(repo), &["worktree", "list"])
    }

    /// A commit of `value.txt` in the checkout at `dir`; its sha.
    fn commit(&self, dir: &Path, value: &str) -> String {
        fs::write(dir.join("value.txt"), value).unwrap();
        self.f.git(dir, &["commit", "-qam", value]);
        self.f.git(dir, &["rev-parse", "HEAD"])
    }
}

fn short(sha: &str) -> &str {
    &sha[..12]
}

#[test]
fn ws_prune_removes_landed_workspaces_and_keeps_the_others_with_why() {
    let t = Work::new("prune");
    let landed = t.start("SL-0001-landed");
    for name in [
        "SL-0002-dirty",
        "SL-0003-untracked",
        "SL-0004-unmerged",
        "SL-0005-unpushed",
        "SL-0006-other-files",
    ] {
        t.start(name);
    }
    let common = |ws: &str| t.work.join(ws).join("swan-lake-common@lib");
    let consumer = |ws: &str| t.work.join(ws).join("swan-lake");

    // Landed: common's commit is on master, the consumer's branch at the
    // base. Ignored files do not keep it: they go, named but routine ones.
    t.commit(&common("SL-0001-landed"), "c2");
    t.f.git(
        &common("SL-0001-landed"),
        &["push", "-q", "origin", "HEAD:master"],
    );
    let exclude = t.f.source(COMMON).join("info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, "build/\n.direnv/\n").unwrap();
    fs::create_dir_all(common("SL-0001-landed").join("build")).unwrap();
    fs::write(common("SL-0001-landed").join("build/out"), "x").unwrap();
    fs::create_dir_all(common("SL-0001-landed").join(".direnv")).unwrap();
    assert!(consumer("SL-0001-landed").join(".envrc.local").is_file());

    fs::write(consumer("SL-0002-dirty").join("value.txt"), "changed").unwrap();
    fs::write(consumer("SL-0003-untracked").join("new.txt"), "new").unwrap();
    let unmerged = t.commit(&common("SL-0004-unmerged"), "c4");
    t.f.git(
        &common("SL-0004-unmerged"),
        &["push", "-q", "origin", "sl-0004-unmerged"],
    );
    let unpushed = t.commit(&consumer("SL-0005-unpushed"), "c5");
    let other = t.work.join("SL-0006-other-files");
    fs::write(other.join("notes.md"), "mine").unwrap();
    fs::create_dir(t.work.join("SL-0007-empty")).unwrap();

    let kept = [
        "swl ws prune: keeping SL-0002-dirty: swan-lake: uncommitted or untracked files:  M \
         value.txt"
            .to_string(),
        "swl ws prune: keeping SL-0003-untracked: swan-lake: uncommitted or untracked files: ?? \
         new.txt"
            .to_string(),
        format!(
            "swl ws prune: keeping SL-0004-unmerged: swan-lake-common@lib: HEAD {} is not in \
             origin/master",
            short(&unmerged)
        ),
        format!(
            "swl ws prune: keeping SL-0005-unpushed: swan-lake: HEAD {} is not in \
             origin/master, and swan-lake has no MR of sl-0005-unpushed (",
            short(&unpushed)
        ),
        "swl ws prune: keeping SL-0007-empty: no checkouts".to_string(),
    ];

    // `swl ls` marks the workspaces that prune removes.
    let ls = stdout(&t.f.swl(&t.f.root, &["ls"]));
    for l in ls.lines().filter(|l| l.starts_with("  SL-")) {
        let removable = l.contains("removable");
        let expected = l.contains("SL-0001-landed") || l.contains("SL-0006-other-files");
        assert_eq!(removable, expected, "{l}\n{ls}");
    }

    // A dry run says what it would do, and writes nothing.
    let out = t.prune(&["--dry-run"]);
    let ws = landed.display();
    assert!(
        out.contains(&format!(
            "swl ws prune: workspace {ws}\n├─ would remove {ws}/swan-lake and its branch \
             sl-0001-landed\n"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "├─ would remove {ws}/swan-lake-common@lib and its branch sl-0001-landed\n├─ would \
             delete the ignored files of swan-lake-common@lib: build/\n└─ would remove {ws}\n"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "└─ would keep {}, which has other files: notes.md\n",
            other.display()
        )),
        "{out}"
    );
    for k in &kept {
        assert!(out.contains(k.as_str()), "{k}\n{out}");
    }
    assert!(
        out.ends_with(
            "swl ws prune: dry run, nothing was written: would remove 1 workspace, keep 6"
        ),
        "{out}"
    );
    assert!(common("SL-0001-landed").join("build/out").is_file());
    assert!(consumer("SL-0001-landed").join(".envrc.local").is_file());
    assert!(consumer("SL-0006-other-files").exists());
    for repo in ["swan-lake", COMMON] {
        assert!(!t.branches(repo, "sl-0001-landed").is_empty());
        assert!(t.worktrees(repo).contains("SL-0001-landed"));
    }

    // Pruned: the landed workspace goes with its merged branches; the one
    // with other files keeps its directory.
    let out = t.prune(&[]);
    for (repo, dir) in [
        ("swan-lake", consumer("SL-0001-landed")),
        (COMMON, common("SL-0001-landed")),
    ] {
        assert!(
            out.contains(&format!(
                "├─ deleted the merged branch sl-0001-landed of {repo}\n"
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!("├─ removed {}\n", dir.display())),
            "{out}"
        );
        assert!(t.branches(repo, "sl-0001-landed").is_empty(), "{out}");
        assert!(!t.worktrees(repo).contains("SL-0001-landed"), "{out}");
        assert!(!t.worktrees(repo).contains("SL-0006-other-files"), "{out}");
    }
    assert!(
        out.contains("├─ deleting the ignored files of swan-lake-common@lib: build/\n"),
        "{out}"
    );
    assert!(out.contains(&format!("└─ removed {ws}\n")), "{out}");
    assert!(!landed.exists(), "{out}");
    assert!(
        out.contains(&format!(
            "└─ kept {}, which has other files: notes.md\n",
            other.display()
        )),
        "{out}"
    );
    assert_eq!(fs::read_to_string(other.join("notes.md")).unwrap(), "mine");
    assert!(!consumer("SL-0006-other-files").exists());
    for k in &kept {
        assert!(out.contains(k.as_str()), "{k}\n{out}");
    }
    assert!(
        out.ends_with("swl ws prune: removed 1 workspace, kept 6"),
        "{out}"
    );
    for ws in [
        "SL-0002-dirty",
        "SL-0003-untracked",
        "SL-0004-unmerged",
        "SL-0005-unpushed",
    ] {
        assert!(consumer(ws).exists() && common(ws).exists(), "{ws}");
    }
    assert!(consumer("SL-0003-untracked").join("new.txt").is_file());
}

#[test]
fn ws_prune_removes_a_workspace_whose_branch_merged_rebased() {
    let t = Work::new("prune-rebased");
    let rebased = t.start("SL-0010-rebased");
    let extra = t.start("SL-0011-extra");
    let common = |ws: &PathBuf| ws.join("swan-lake-common@lib");
    // Each common branch is pushed with a commit of its own file, then
    // master moves on, and the branch lands rebased onto it: master has its
    // change, not its commit, and the forge deleted the branch.
    t.f.commit_file_on_forge(COMMON, "master", "other.txt", "o");
    for (n, ws) in [(3, &rebased), (4, &extra)] {
        let branch = ws.file_name().unwrap().to_string_lossy().to_lowercase();
        let dir = common(ws);
        fs::write(dir.join(format!("{branch}.txt")), "x").unwrap();
        t.f.git(&dir, &["add", "."]);
        t.f.git(&dir, &["commit", "-qm", &branch]);
        let head = t.f.git(&dir, &["rev-parse", "HEAD"]);
        t.f.git(&dir, &["push", "-q", "origin", &branch]);
        let elsewhere = t.f.clone_elsewhere(COMMON, &format!("rebaser-{n}"));
        t.f.git(&elsewhere, &["switch", "-q", &branch]);
        t.f.git(&elsewhere, &["rebase", "-q", "origin/master"]);
        let merged = t.f.git(&elsewhere, &["rev-parse", "HEAD"]);
        assert_ne!(merged, head);
        t.f.git(&elsewhere, &["push", "-q", "origin", "HEAD:master"]);
        t.f.git(&elsewhere, &["push", "-q", "origin", "--delete", &branch]);
        t.f.api
            .set_pr(COMMON, n, "merged", &branch, &merged, Some(&merged));
    }
    // The other one has a commit more, which nothing on master matches.
    t.commit(&common(&extra), "c3");

    // Fetched, without the forge, or with a forge that cannot be read,
    // both are kept.
    t.f.git(&t.f.source(COMMON), &["fetch", "-q", "--prune", "origin"]);
    let out = t.prune(&["--no-fetch", "--dry-run"]);
    assert!(
        out.contains("swl ws prune: keeping SL-0010-rebased: swan-lake-common@lib: HEAD ")
            && out.contains(
                "is not in origin/master, and the MR of sl-0010-rebased cannot be looked up: \
             --no-fetch: the forge is not read"
            ),
        "{out}"
    );
    t.f.api.fail_reads(COMMON, 500);
    let out = t.prune(&["--dry-run"]);
    assert!(
        out.contains("and the MR of sl-0010-rebased cannot be looked up:"),
        "{out}"
    );
    assert!(out.ends_with("would remove 0 workspaces, keep 2"), "{out}");
    t.f.api.failing.lock().unwrap().clear();

    let ls = stdout(&t.f.swl(&t.f.root, &["ls"]));
    for l in ls.lines().filter(|l| l.starts_with("  SL-")) {
        assert_eq!(
            l.contains("removable"),
            l.contains("SL-0010-rebased"),
            "{ls}"
        );
    }
    let out = t.prune(&[]);
    assert!(
        out.contains(
            "├─ deleted the branch sl-0010-rebased of swan-lake-common (git branch -D: \
             swan-lake-common#3 merged it rebased)\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(&format!("└─ removed {}\n", rebased.display())),
        "{out}"
    );
    assert!(!rebased.exists());
    assert!(t.branches(COMMON, "sl-0010-rebased").is_empty());
    assert!(
        out.contains(
            "swl ws prune: keeping SL-0011-extra: swan-lake-common@lib: MR swan-lake-common#4 \
             merged but 1 local commit not in origin/master"
        ),
        "{out}"
    );
    assert!(common(&extra).exists());
    assert!(!t.branches(COMMON, "sl-0011-extra").is_empty());
    assert!(out.ends_with("removed 1 workspace, kept 1"), "{out}");
}
