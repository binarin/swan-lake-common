//! `swl views` on a disposable forge: a view behind its base is
//! fast-forwarded; one with uncommitted changes, one on another branch and
//! one with commits of its own are skipped with a warning and left as they
//! are; a detached view, a missing one, one that is no checkout, and
//! `--no-fetch`; swl's merge driver for `tools/swl/version.nix` set once
//! in each repo's shared config, which a plain `git rebase` then uses.

mod support;

use std::{fs, path::Path};

use support::{Forge, VERSION_ATTRIBUTES, VERSION_FILE, git_in, stdout, text, version_nix};

const REPOS: [&str; 4] = [
    "nixos-config",
    "swan-lake",
    "swan-lake-common",
    "zwanenzang",
];

fn head(f: &Forge, dir: &Path) -> String {
    f.git(dir, &["rev-parse", "HEAD"])
}

fn short(rev: &str) -> &str {
    &rev[..12]
}

/// The step of the first `swl views` that sets the merge driver in the
/// config of `repo`'s source.
fn set_driver(f: &Forge, repo: &str) -> String {
    format!(
        "├─ set the merge driver swl-version in the git config of {}\n",
        f.source(repo).display()
    )
}

#[test]
fn views_fast_forward_only_a_clean_master_behind_its_base() {
    let f = Forge::new("views");
    f.add_consumer("nixos-config");
    let views: Vec<_> = REPOS.iter().map(|r| f.add_view(r)).collect();
    let [ahead, other_branch, dirty, behind] = &views[..] else {
        unreachable!()
    };
    let old = head(&f, behind);
    for repo in REPOS {
        f.commit_on_forge(repo, "master", &format!("{repo}-2"));
    }
    let new = f.git(&f.forge_repo("zwanenzang"), &["rev-parse", "master"]);
    fs::write(dirty.join("value.txt"), "edited").unwrap();
    f.git(other_branch, &["switch", "-q", "-c", "topic"]);
    fs::write(ahead.join("value.txt"), "local").unwrap();
    f.git(ahead, &["commit", "-qam", "local"]);
    let before: Vec<_> = views.iter().map(|v| head(&f, v)).collect();

    let log = stdout(&f.swl(&f.root, &["views"]));
    for want in [
        format!(
            "swl views: nixos-config\n{}└─ skipped {}: master has 1 commit(s) not on \
             origin/master (fast-forward only)\n",
            set_driver(&f, "nixos-config"),
            ahead.display()
        ),
        format!(
            "swl views: swan-lake\n{}└─ skipped {}: it is on the branch topic, not master\n",
            set_driver(&f, "swan-lake"),
            other_branch.display()
        ),
        format!(
            "swl views: swan-lake-common\n{}└─ skipped {}: it has uncommitted changes\n",
            set_driver(&f, "swan-lake-common"),
            dirty.display()
        ),
        format!(
            "swl views: zwanenzang\n{}└─ fast-forwarded {} from {} to {} (origin/master)",
            set_driver(&f, "zwanenzang"),
            behind.display(),
            short(&old),
            short(&new)
        ),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!(head(&f, behind), new);
    for (view, was) in views[..3].iter().zip(&before) {
        assert_eq!(&head(&f, view), was, "{}", view.display());
    }
    assert_eq!(
        fs::read_to_string(dirty.join("value.txt")).unwrap(),
        "edited"
    );
    assert_eq!(
        f.git(other_branch, &["symbolic-ref", "--short", "HEAD"]),
        "topic"
    );
    let log = stdout(&f.swl(&f.root, &["views"]));
    assert!(
        log.contains(&format!(
            "swl views: zwanenzang\n└─ {} is up to date at {}",
            behind.display(),
            short(&new)
        )),
        "{log}"
    );

    // Without a fetch, what the source knows: nothing new.
    f.commit_on_forge("zwanenzang", "master", "zwanenzang-3");
    let log = stdout(&f.swl(&f.root, &["views", "--no-fetch"]));
    assert!(log.contains("is up to date at"), "{log}");
    assert_eq!(head(&f, behind), new);
}

#[test]
fn views_warn_about_a_missing_view_and_one_that_is_no_checkout() {
    let f = Forge::new("views-missing");
    let log = stdout(&f.swl(&f.root, &["views"]));
    assert_eq!(log, "swl views: no repo of the config sets view");

    let missing = f.root.join("umbrella/swan-lake");
    f.set_view("swan-lake", &missing);
    let plain = f.root.join("umbrella/zwanenzang");
    fs::create_dir_all(plain.join("sub")).unwrap();
    f.set_view("zwanenzang", &plain);
    let log = stdout(&f.swl(&f.root, &["views"]));
    assert_eq!(
        log,
        format!(
            "swl views: swan-lake\n{}└─ skipped {}: it does not exist\nswl views: \
             zwanenzang\n{}└─ skipped {}: it is not a git checkout",
            set_driver(&f, "swan-lake"),
            missing.display(),
            set_driver(&f, "zwanenzang"),
            plain.display()
        )
    );

    // A directory inside a checkout is not one.
    let view = f.add_view("swan-lake-common");
    fs::create_dir_all(view.join("sub")).unwrap();
    fs::write(view.join("sub/file"), "x").unwrap();
    f.set_view("zwanenzang", &view.join("sub"));
    let log = stdout(&f.swl(&f.root, &["views"]));
    assert!(
        log.contains(&format!(
            "skipped {}: it is not a git checkout",
            view.join("sub").display()
        )),
        "{log}"
    );

    f.git(&view, &["switch", "-q", "--detach"]);
    let log = stdout(&f.swl(&f.root, &["views"]));
    let at = head(&f, &view);
    assert!(
        log.contains(&format!(
            "swl views: swan-lake-common\n└─ skipped {}: it is detached at {}, not on master",
            view.display(),
            short(&at)
        )),
        "{log}"
    );
}

#[test]
fn views_set_the_merge_driver_in_each_shared_config_once_which_a_plain_rebase_uses() {
    const COMMON: &str = "swan-lake-common";
    let f = Forge::new("views-merge-driver");
    let view = f.add_view(COMMON);
    let source = f.source(COMMON);
    let local = |key: &str| git_in(&source, &["config", "--local", "--get-all", key]);
    assert_eq!(local("merge.swl-version.driver"), None);

    let log = stdout(&f.swl(&f.root, &["views"]));
    let at = head(&f, &view);
    assert_eq!(
        log,
        format!(
            "swl views: {COMMON}\n{}└─ {} is up to date at {}",
            set_driver(&f, COMMON),
            view.display(),
            short(&at)
        )
    );
    // In the source's config, which the view (a worktree of it) reads.
    assert_eq!(
        local("merge.swl-version.driver").as_deref(),
        Some("swl merge-driver version %O %A %B")
    );
    assert_eq!(
        local("merge.swl-version.name").as_deref(),
        Some("swl's tools/swl/version.nix merge driver (interim until SL-493)")
    );
    assert_eq!(
        f.git(&view, &["config", "--get", "merge.swl-version.driver"]),
        "swl merge-driver version %O %A %B"
    );
    // A second run sets nothing: one value each, as before.
    let config = fs::read_to_string(source.join("config")).unwrap();
    let log = stdout(&f.swl(&f.root, &["views"]));
    assert!(!log.contains("set the merge driver"), "{log}");
    assert_eq!(fs::read_to_string(source.join("config")).unwrap(), config);
    // One changed by hand is set back.
    f.git(&source, &["config", "merge.swl-version.driver", "true"]);
    let log = stdout(&f.swl(&f.root, &["views"]));
    assert!(log.contains(&set_driver(&f, COMMON)), "{log}");
    assert_eq!(
        local("merge.swl-version.driver").as_deref(),
        Some("swl merge-driver version %O %A %B")
    );

    // Two branches off master each bump swl's version 17 to 18, the
    // branch later; a plain rebase of the branch, in a worktree of the
    // source, gives 19 at the later time.
    f.commit_file_on_forge(
        COMMON,
        "master",
        VERSION_FILE,
        &version_nix(17, "2026-12-14T18:46:32Z"),
    );
    f.commit_file_on_forge(COMMON, "master", ".gitattributes", VERSION_ATTRIBUTES);
    f.commit_file_on_forge(
        COMMON,
        "sl-1",
        VERSION_FILE,
        &version_nix(18, "2026-12-15T10:30:00Z"),
    );
    f.commit_file_on_forge(
        COMMON,
        "master",
        VERSION_FILE,
        &version_nix(18, "2026-12-15T09:00:00Z"),
    );
    f.git(&source, &["fetch", "-q", "origin"]);
    let wt = f.root.join("work/sl-1");
    let wt_s = wt.display().to_string();
    f.git(
        &source,
        &["worktree", "add", "-q", "-b", "sl-1", &wt_s, "origin/sl-1"],
    );
    let out = f.git_with_swl(&wt, &["rebase", "-q", "origin/master"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        fs::read_to_string(wt.join(VERSION_FILE)).unwrap(),
        version_nix(19, "2026-12-15T10:30:00Z")
    );
    assert_eq!(f.git(&wt, &["status", "--porcelain"]), "");
    // The other way round, master's later bump wins the time.
    f.git(&wt, &["reset", "-q", "--hard", "origin/sl-1"]);
    f.commit_file_on_forge(
        COMMON,
        "master",
        VERSION_FILE,
        &version_nix(20, "2026-12-15T11:00:00Z"),
    );
    f.git(&source, &["fetch", "-q", "origin"]);
    let out = f.git_with_swl(&wt, &["rebase", "-q", "origin/master"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        fs::read_to_string(wt.join(VERSION_FILE)).unwrap(),
        version_nix(21, "2026-12-15T11:00:00Z")
    );
}
