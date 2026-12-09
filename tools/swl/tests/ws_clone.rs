//! `swl ws clone` on a disposable forge: a missing bare source and its view
//! made from the config, a missing source that is its own view cloned as a
//! checkout, both with `master` tracking the base, and a second run that
//! changes nothing; a source without the fetch refspec, or without the
//! configured git config, stops `start`, `ws add` and `bump` with the fix,
//! which `ws clone` then makes.

mod support;

use std::{fs, path::Path};

use support::{Forge, failed, stdout};

const REFSPEC: &str = "+refs/heads/*:refs/remotes/origin/*";

/// Replaces the line `source = "<old source of repo>"` of the config with
/// `lines`.
fn set_repo_lines(f: &Forge, repo: &str, lines: &str) {
    let config = f.root.join("repos.toml");
    let source = format!("source = \"{}\"", f.source(repo).display());
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains(&source), "no {source:?} in\n{text}");
    fs::write(&config, text.replacen(&source, lines, 1)).unwrap();
}

/// Appends `text` to the config.
fn append_config(f: &Forge, text: &str) {
    let config = f.root.join("repos.toml");
    let mut all = fs::read_to_string(&config).unwrap();
    all.push_str(text);
    fs::write(&config, all).unwrap();
}

/// What a run could change in the source at `dir`: its refs, its config
/// and its worktrees.
fn snapshot(f: &Forge, dir: &Path) -> String {
    let refs = f.git(dir, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let config = f.git(dir, &["config", "--local", "--list"]);
    let worktrees = f.git(dir, &["worktree", "list", "--porcelain"]);
    format!("{refs}\n{config}\n{worktrees}")
}

#[test]
fn ws_clone_makes_missing_sources_and_views_then_changes_nothing() {
    let f = Forge::new("ws-clone-new");
    let topic = f.commit_on_forge("swan-lake", "topic", "topic-1");
    let sl_url = f.forge_repo("swan-lake").display().to_string();
    let zw_url = f.forge_repo("zwanenzang").display().to_string();
    let source = f.root.join("fresh/swan-lake.git");
    let view = f.root.join("umbrella/swan-lake");
    let zw = f.root.join("umbrella/zwanenzang");
    set_repo_lines(
        &f,
        "swan-lake",
        &format!(
            "source = \"{}\"\nremote_url = \"{sl_url}\"\nview = \"{}\"",
            source.display(),
            view.display()
        ),
    );
    set_repo_lines(
        &f,
        "zwanenzang",
        &format!(
            "source = \"{z}\"\nremote_url = \"{zw_url}\"\nview = \"{z}\"",
            z = zw.display()
        ),
    );
    append_config(
        &f,
        "[repos.swan-lake.git_config]\nuser.name = \"Swan Lake\"\n\"user.email\" = \"sl@example.org\"\n",
    );

    let out = stdout(&f.swl(&f.root, &["ws", "clone"]));
    for want in [
        format!(
            "swl ws clone: swan-lake\n\
             ├─ cloned {sl_url} into {s}\n\
             ├─ set remote.origin.fetch {REFSPEC}\n\
             ├─ fetched origin\n\
             ├─ kept master as the only local branch, dropped 1 other(s)\n\
             ├─ set origin/HEAD to origin's default branch\n\
             ├─ set git config user.email \"sl@example.org\"\n\
             ├─ set git config user.name \"Swan Lake\"\n\
             ├─ made the view {v}, a worktree of the source on master\n\
             ├─ set the upstream of master to origin/master\n\
             └─ set up {s}\n",
            s = source.display(),
            v = view.display()
        ),
        format!(
            "swl ws clone: swan-lake-common\n└─ {} is set up already\n",
            f.source("swan-lake-common").display()
        ),
        format!(
            "swl ws clone: zwanenzang\n\
             ├─ cloned {zw_url} into {z}\n\
             ├─ fetched origin\n\
             ├─ set origin/HEAD to origin's default branch\n\
             └─ set up {z}",
            z = zw.display()
        ),
    ] {
        assert!(out.contains(&want), "{want}\nin\n{out}");
    }

    // A bare source fetching into remote-tracking branches, master its only
    // local branch, with the git config, which the view shares.
    assert_eq!(
        f.git(&source, &["rev-parse", "--is-bare-repository"]),
        "true"
    );
    assert_eq!(
        f.git(&source, &["config", "--get-all", "remote.origin.fetch"]),
        REFSPEC
    );
    assert_eq!(
        f.git(
            &source,
            &["for-each-ref", "--format=%(refname)", "refs/heads"]
        ),
        "refs/heads/master"
    );
    assert_eq!(f.git(&source, &["rev-parse", "origin/topic"]), topic);
    assert_eq!(
        f.git(&source, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        "refs/remotes/origin/master"
    );
    assert_eq!(f.git(&view, &["symbolic-ref", "--short", "HEAD"]), "master");
    assert_eq!(
        f.git(&view, &["rev-parse", "HEAD"]),
        f.git(&source, &["rev-parse", "origin/master"])
    );
    assert_eq!(f.git(&view, &["config", "user.email"]), "sl@example.org");
    assert_eq!(f.git(&view, &["config", "user.name"]), "Swan Lake");
    assert_eq!(
        f.git(
            &view,
            &["rev-parse", "--symbolic-full-name", "master@{upstream}"]
        ),
        "refs/remotes/origin/master"
    );
    // Zwanenzang, its own view: a checkout on master.
    assert_eq!(f.git(&zw, &["rev-parse", "--is-bare-repository"]), "false");
    assert_eq!(f.git(&zw, &["symbolic-ref", "--short", "HEAD"]), "master");
    assert_eq!(
        f.git(&zw, &["config", "--get-all", "remote.origin.fetch"]),
        REFSPEC
    );
    assert_eq!(
        f.git(
            &zw,
            &["rev-parse", "--symbolic-full-name", "master@{upstream}"]
        ),
        "refs/remotes/origin/master"
    );

    // An existing source whose master tracks nothing gets the upstream.
    let s = source.display();
    f.git(&source, &["config", "--remove-section", "branch.master"]);
    let out = stdout(&f.swl(&f.root, &["ws", "clone", "swan-lake"]));
    assert_eq!(
        out,
        format!(
            "swl ws clone: swan-lake\n\
             ├─ set the upstream of master to origin/master\n\
             └─ set up {s}"
        )
    );
    assert_eq!(
        f.git(&source, &["config", "branch.master.remote"]),
        "origin"
    );
    assert_eq!(
        f.git(&source, &["config", "branch.master.merge"]),
        "refs/heads/master"
    );

    // Again: every source is set up already, and nothing changes.
    let sources = [source.clone(), zw.clone(), f.source("swan-lake-common")];
    let before: Vec<String> = sources.iter().map(|s| snapshot(&f, s)).collect();
    let out = stdout(&f.swl(&f.root, &["ws", "clone"]));
    for s in &sources {
        let want = format!("└─ {} is set up already", s.display());
        assert!(out.contains(&want), "{want}\nin\n{out}");
    }
    assert!(!out.contains("├─"), "{out}");
    let after: Vec<String> = sources.iter().map(|s| snapshot(&f, s)).collect();
    assert_eq!(before, after);
    // So `views` finds the views up to date.
    let out = stdout(&f.swl(&f.root, &["views"]));
    assert!(
        out.contains(&format!("└─ {} is up to date", view.display())),
        "{out}"
    );
    // And a plain `git pull` in the views follows the forge.
    let sl_next = f.commit_on_forge("swan-lake", "master", "pulled");
    f.git(&view, &["pull", "-q"]);
    assert_eq!(f.git(&view, &["rev-parse", "HEAD"]), sl_next);
    let zw_next = f.commit_on_forge("zwanenzang", "master", "pulled");
    f.git(&zw, &["pull", "-q"]);
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), zw_next);

    // Without remote_url, a missing source is an error, after the others.
    let gone = f.root.join("fresh/gone.git");
    append_config(
        &f,
        &format!("[repos.gone]\nsource = \"{}\"\n", gone.display()),
    );
    let out = f.swl(&f.root, &["ws", "clone"]);
    failed(
        &out,
        2,
        &format!(
            "swl ws clone: error: gone: {} does not exist, and [repos.gone] of the swl config \
             sets no remote_url to clone it from",
            gone.display()
        ),
    );
    let done = String::from_utf8_lossy(&out.stdout);
    assert!(
        done.contains(&format!("└─ {} is set up already", source.display())),
        "{done}"
    );
    failed(
        &f.swl(&f.root, &["ws", "clone", "other"]),
        2,
        "repo \"other\" is not in the swl config",
    );
}

#[test]
fn a_source_without_the_fetch_refspec_or_git_config_stops_commands_until_ws_clone() {
    let f = Forge::new("ws-clone-check");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let source = f.source("swan-lake");
    let s = source.display();
    // As `git clone --bare` leaves it: no fetch refspec.
    f.git(&source, &["config", "--unset-all", "remote.origin.fetch"]);
    let no_refspec = format!(
        "swan-lake: its source {s} does not fetch origin's branches into remote-tracking \
         branches (remote.origin.fetch has no {REFSPEC}), so its base origin/master does not \
         follow origin; fix: swl ws clone swan-lake"
    );
    let start = ["start", "SL-0001-x", "swan-lake"];
    failed(&f.swl(&work, &start), 2, &no_refspec);
    assert!(!work.join("SL-0001-x").exists());
    let bump = ["bump", "--dry-run", "--timeout", "0", "--interval", "1"];
    failed(&f.swl(&f.root, &bump), 2, &no_refspec);
    let config = f.git(&source, &["config", "--local", "--list"]);
    assert!(!config.contains("remote.origin.fetch"), "{config}");

    // A configured git config that the source lacks stops them too.
    append_config(
        &f,
        "[repos.swan-lake.git_config]\nuser.email = \"sl@example.org\"\n",
    );
    let no_email = format!(
        "swan-lake: git config user.email of its source {s} is not set, not \"sl@example.org\" \
         as configured; fix: swl ws clone swan-lake (or git -C {s} config user.email \
         sl@example.org)"
    );
    let out = f.swl(&work, &start);
    failed(&out, 2, &no_refspec);
    failed(&out, 2, &no_email);

    // ws clone repairs both, leaving the source's branches.
    let out = stdout(&f.swl(&f.root, &["ws", "clone", "swan-lake"]));
    assert_eq!(
        out,
        format!(
            "swl ws clone: swan-lake\n\
             ├─ set remote.origin.fetch {REFSPEC}\n\
             ├─ fetched origin\n\
             ├─ set origin/HEAD to origin's default branch\n\
             ├─ set git config user.email \"sl@example.org\"\n\
             └─ set up {s}"
        )
    );
    stdout(&f.swl(&work, &start));
    let checkout = work.join("SL-0001-x/swan-lake");
    assert_eq!(
        f.git(&checkout, &["config", "user.email"]),
        "sl@example.org"
    );

    // A config value changed by hand stops start; ws add checks the
    // source of the checkout it adds.
    f.git(&source, &["config", "user.email", "other@example.org"]);
    failed(
        &f.swl(&work, &start),
        2,
        &format!(
            "swan-lake: git config user.email of its source {s} is \"other@example.org\", not \
             \"sl@example.org\" as configured"
        ),
    );
    let common = f.source("swan-lake-common");
    f.git(&common, &["config", "--unset-all", "remote.origin.fetch"]);
    failed(
        &f.swl(
            &work.join("SL-0001-x"),
            &["ws", "add", "swan-lake-common@lib"],
        ),
        2,
        &format!(
            "swan-lake-common: its source {} does not fetch origin's branches into \
             remote-tracking branches",
            common.display()
        ),
    );
    assert!(!work.join("SL-0001-x/swan-lake-common@lib").exists());
}
