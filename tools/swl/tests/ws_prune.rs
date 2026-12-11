//! `swl ws prune` on a disposable forge: every workspace whose checkouts
//! hold nothing that is not in their bases goes, with its merged branches;
//! the others are kept, each with why. `swl ls` marks the same ones
//! `removable`.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use support::{Forge, mention, stdout, visible_text, workspace_link};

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
    let c2 = t.commit(&common("SL-0001-landed"), "c2");
    let at_base = t.f.git(&consumer("SL-0001-landed"), &["rev-parse", "HEAD"]);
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
            "└─ would remove its checkouts, but keep {}, which has other files: notes.md\n",
            other.display()
        )),
        "{out}"
    );
    for k in &kept {
        assert!(out.contains(k.as_str()), "{k}\n{out}");
    }
    // With colour, the workspaces it names link to their directories, each
    // with `[tab]` after it; otherwise the text is the same.
    let always = t.prune(&["--dry-run", "--color", "always"]);
    let landed_link = workspace_link(&landed, &ws.to_string());
    assert!(
        always.contains(&format!("workspace {landed_link}\x1b[0m\n"))
            && always.contains(&format!("would remove {landed_link}\x1b[0m\n")),
        "{always:?}"
    );
    assert!(
        always.contains(&format!(
            "but keep {}, which has other files",
            workspace_link(&other, &other.display().to_string())
        )),
        "{always:?}"
    );
    assert!(
        always.contains(&format!(
            "keeping {}: no checkouts",
            workspace_link(&t.work.join("SL-0007-empty"), "SL-0007-empty")
        )),
        "{always:?}"
    );
    assert_eq!(visible_text(&always).replace(" [tab]", ""), out);
    assert!(
        out.ends_with(
            "swl ws prune: dry run, nothing was removed: would remove 1 workspace, the checkouts \
             of 1 workspace (other files keep the directory), keep 5"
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
    for (repo, dir, head) in [
        ("swan-lake", consumer("SL-0001-landed"), &at_base),
        (COMMON, common("SL-0001-landed"), &c2),
    ] {
        assert!(
            out.contains(&format!(
                "├─ deleted the merged branch sl-0001-landed of {repo} (was {})\n",
                short(head)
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
            "└─ removed its checkouts, kept {}, which has other files: notes.md\n",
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
        out.ends_with(
            "swl ws prune: removed 1 workspace, the checkouts of 1 workspace (other files keep \
             the directory), kept 5"
        ),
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
    let open = t.start("SL-0012-open");
    let closed = t.start("SL-0013-closed");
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
    let heads: Vec<String> = [&rebased, &extra]
        .map(|ws| t.f.git(&common(ws), &["rev-parse", "HEAD"]))
        .into();
    // The other one has a commit more, which nothing on master matches.
    t.commit(&common(&extra), "c3");
    // Branches pushed nowhere whose MRs are open, or closed without
    // merging: their commits are not in the base.
    let mut unmerged = Vec::new();
    for (n, state, ws) in [(5, "open", &open), (6, "closed", &closed)] {
        let branch = ws.file_name().unwrap().to_string_lossy().to_lowercase();
        let head = t.commit(&common(ws), &branch);
        t.f.api.set_pr(COMMON, n, state, &branch, &head, None);
        unmerged.push(format!(
            "swl ws prune: keeping {}: swan-lake-common@lib: HEAD {} is not in origin/master, \
             and its MR {} is {}",
            ws.file_name().unwrap().to_string_lossy(),
            short(&head),
            mention(COMMON, n),
            if state == "open" {
                "open"
            } else {
                "closed without merging"
            }
        ));
    }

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
    assert!(out.ends_with("would remove 0 workspaces, keep 4"), "{out}");
    t.f.api.failing.lock().unwrap().clear();

    let ls = stdout(&t.f.swl(&t.f.root, &["ls"]));
    for l in ls.lines().filter(|l| l.starts_with("  SL-")) {
        assert_eq!(
            l.contains("removable"),
            l.contains("SL-0010-rebased"),
            "{ls}"
        );
    }
    // Run from inside the workspace it removes: it says so, and the
    // workspaces directory is in $SWL_CD_FILE for the shell function.
    let cd_file = t.f.root.join("cd-file");
    fs::write(&cd_file, "").unwrap();
    let out = stdout(&t.f.swl_env(
        &rebased.join("swan-lake"),
        &["ws", "prune"],
        &[("SWL_CD_FILE", cd_file.to_str().unwrap())],
    ));
    // Its worktree goes first, then its branch, from the head judged.
    assert!(
        out.contains(&format!(
            "├─ removed {}\n├─ deleted the branch sl-0010-rebased of swan-lake-common (was {}): \
             {} merged it rebased\n",
            common(&rebased).display(),
            short(&heads[0]),
            mention(COMMON, 3)
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("└─ removed {}\n", rebased.display())),
        "{out}"
    );
    assert!(!rebased.exists());
    assert!(t.branches(COMMON, "sl-0010-rebased").is_empty());
    assert!(
        out.contains(&format!(
            "swl ws prune: keeping SL-0011-extra: swan-lake-common@lib: MR {} merged but 1 local \
             commit not in origin/master",
            mention(COMMON, 4)
        )),
        "{out}"
    );
    assert!(common(&extra).exists());
    assert!(!t.branches(COMMON, "sl-0011-extra").is_empty());
    for u in &unmerged {
        assert!(out.contains(u.as_str()), "{u}\n{out}");
    }
    assert!(
        out.ends_with(&format!(
            "removed 1 workspace, kept 3\nswl ws prune: the current directory {} was removed; cd \
             out of it",
            rebased.join("swan-lake").display()
        )),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(&cd_file).unwrap(),
        t.work.display().to_string()
    );
}

#[test]
fn ws_prune_keeps_what_it_cannot_remove_safely_as_ls_does() {
    let t = Work::new("prune-unsafe");
    // A locked worktree.
    let locked = t.start("SL-0020-locked");
    let locked_common = locked.join("swan-lake-common@lib");
    let source = t.f.source(COMMON);
    t.f.git(
        &source,
        &["worktree", "lock", &locked_common.display().to_string()],
    );
    // A checkout of a repo that the config does not have.
    stdout(&t.f.swl(&t.work, &["start", "SL-0021-unknown", "swan-lake"]));
    let stray = t.work.join("SL-0021-unknown/nixpkgs");
    fs::create_dir_all(&stray).unwrap();
    fs::write(stray.join("flake.nix"), "{ outputs = _: { }; }\n").unwrap();
    // A link to a clean workspace elsewhere.
    let outside = t.f.root.join("outside/SL-0022-x");
    stdout(&t.f.swl(
        &t.f.root,
        &[
            "start",
            "SL-0022-x",
            "swan-lake",
            "--workspace",
            &outside.display().to_string(),
        ],
    ));
    let link = t.work.join("SL-0022-link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    let ls = stdout(&t.f.swl(&t.f.root, &["ls"]));
    for l in ls.lines().filter(|l| l.starts_with("  SL-")) {
        assert!(!l.contains("removable"), "{l}\n{ls}");
    }
    let out = t.prune(&[]);
    for why in [
        format!(
            "swl ws prune: keeping SL-0020-locked: swan-lake-common@lib: {} is locked (git -C {} \
             worktree unlock {0})",
            locked_common.display(),
            source.display()
        ),
        "swl ws prune: keeping SL-0021-unknown: nixpkgs: repo \"nixpkgs\" is not in the swl \
         config"
            .to_string(),
        format!(
            "swl ws prune: keeping SL-0022-link: a symbolic link to {}, which is not followed",
            outside.display()
        ),
    ] {
        assert!(out.contains(why.as_str()), "{why}\n{out}");
    }
    assert!(out.ends_with("removed 0 workspaces, kept 3"), "{out}");
    assert!(locked_common.exists() && outside.join("swan-lake").exists());
    assert!(t.work.join("SL-0021-unknown/swan-lake").exists());
}

#[test]
fn ws_prune_reattaches_moved_workspaces_and_keeps_the_commits_of_gone_worktrees() {
    let t = Work::new("prune-stale");
    // A workspace moved by hand, below the workspaces directory.
    let moved = t.start("SL-0030-moved");
    let renamed = t.work.join("SL-0030-renamed");
    fs::rename(&moved, &renamed).unwrap();
    // Detached worktrees of common whose directories are gone, with a
    // commit pushed nowhere; the branch to keep one's commits is taken.
    let source = t.f.source(COMMON);
    let mut gone = Vec::new();
    for name in ["SL-0031-gone", "SL-0032-taken"] {
        let dir = t.f.root.join(name).join("swan-lake-common@lib");
        t.f.git(
            &source,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &dir.display().to_string(),
                "origin/master",
            ],
        );
        let head = t.commit(&dir, name);
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        gone.push((dir, head));
    }
    let taken = "swl-kept/SL-0032-taken-swan-lake-common@lib";
    t.f.git(&source, &["branch", taken, "origin/master"]);

    let out = t.prune(&[]);
    // Not registered there when it was judged: kept this time.
    assert!(
        out.contains(&format!(
            "swl ws prune: keeping SL-0030-renamed: swan-lake: {}/swan-lake is not a worktree of",
            renamed.display()
        )),
        "{out}"
    );
    for repo in ["swan-lake", COMMON] {
        let checkout = if repo == COMMON {
            "swan-lake-common@lib"
        } else {
            "swan-lake"
        };
        assert!(
            out.contains(&format!(
                "swl ws prune: reattached the worktree {}/{checkout} to {}, which had it \
                 elsewhere (git worktree repair)",
                renamed.display(),
                t.f.source(repo).display()
            )),
            "{out}"
        );
        assert!(t.worktrees(repo).contains("SL-0030-renamed"), "{out}");
        t.f.git(&renamed.join(checkout), &["status", "--porcelain"]);
    }
    let (dir, head) = &gone[0];
    assert!(
        out.contains(&format!(
            "swl ws prune: pruned the worktree {} (detached at {head}) of {}, whose directory is \
             gone (git worktree remove); its commits on no remote branch are kept on the branch \
             swl-kept/SL-0031-gone-swan-lake-common@lib:",
            dir.display(),
            source.display()
        )),
        "{out}"
    );
    assert_eq!(
        t.f.git(
            &source,
            &["rev-parse", "swl-kept/SL-0031-gone-swan-lake-common@lib"]
        ),
        *head
    );
    let (dir, _) = &gone[1];
    assert!(
        out.contains(&format!(
            "swl ws prune: warning: kept the worktree registration {} of {}, whose directory is \
             gone: the branch {taken} of",
            dir.display(),
            source.display()
        )),
        "{out}"
    );
    let worktrees = t.worktrees(COMMON);
    assert!(!worktrees.contains("SL-0031-gone"), "{worktrees}");
    assert!(worktrees.contains("SL-0032-taken"), "{worktrees}");

    // Reattached, the moved workspace goes on the next run.
    let out = t.prune(&[]);
    assert!(
        out.contains(&format!("└─ removed {}\n", renamed.display())),
        "{out}"
    );
    assert!(!renamed.exists());
}
