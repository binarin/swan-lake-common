//! The tests' gits, and the gits of the swl they run, take no repository
//! from the caller's environment: `cargo test` from a git hook, which
//! exports `GIT_DIR` and the like, neither fails nor changes the hook's
//! repository.

mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use support::{Forge, GIT_REPO_ENV, git_in, stdout};

#[test]
fn git_repo_env_is_the_list_of_gits_repository_variables() {
    let out = Command::new("git")
        .args(["rev-parse", "--local-env-vars"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let git: BTreeSet<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    let ours = GIT_REPO_ENV.iter().map(|v| v.to_string()).collect();
    assert_eq!(git, ours, "update GIT_REPO_ENV to this git's list");
}

/// A workspace started on the disposable forge, with a commit in a
/// checkout: swl's gits and the test's own.
#[test]
fn start_and_commit_in_a_workspace() {
    let f = Forge::new("repo-env");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0001-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let common = work.join("SL-0001-x/swan-lake-common@lib");
    fs::write(common.join("value.txt"), "changed").unwrap();
    f.git(&common, &["commit", "-qam", "change"]);
    assert_eq!(f.git(&common, &["log", "-1", "--format=%s"]), "change");
    let status = stdout(&f.swl(&work.join("SL-0001-x"), &["status", "--no-fetch"]));
    assert!(status.contains("swan-lake-common@lib"), "{status}");
}

/// Every file below `dir` with its contents.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                all.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    all
}

/// As from a git hook: with the caller's repository in `GIT_DIR`,
/// `GIT_WORK_TREE` and `GIT_INDEX_FILE`, [`start_and_commit_in_a_workspace`]
/// passes, and the caller's repository is unchanged.
#[test]
fn the_callers_repository_env_reaches_no_test_git() {
    let other = env::temp_dir().join(format!("swl-repo-env-other-{}", std::process::id()));
    if other.exists() {
        fs::remove_dir_all(&other).unwrap();
    }
    fs::create_dir_all(&other).unwrap();
    git_in(&other, &["init", "-q", "-b", "master"]).unwrap();
    fs::write(other.join("a"), "a").unwrap();
    git_in(&other, &["add", "a"]).unwrap();
    git_in(
        &other,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "commit",
            "-qm",
            "theirs",
        ],
    )
    .unwrap();
    let before = files(&other);
    let out = Command::new(env::current_exe().unwrap())
        .args(["--exact", "start_and_commit_in_a_workspace"])
        .env("GIT_DIR", other.join(".git"))
        .env("GIT_WORK_TREE", &other)
        .env("GIT_INDEX_FILE", other.join(".git/index"))
        .output()
        .unwrap();
    let out_text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(out_text.contains("1 passed"), "{out_text}");
    assert!(files(&other) == before, "the caller's repository changed");
    fs::remove_dir_all(&other).unwrap();
}
