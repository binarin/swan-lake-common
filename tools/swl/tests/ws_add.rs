//! `swl ws add` on a disposable forge: it fetches the source first, joins a
//! published branch, fast-forwards or resets a stale local one, warns about
//! a shared branch behind its base, refuses a branch that another worktree
//! holds with its state and how to free it, and runs `swl env`.

mod support;

use std::fs;

use support::{Forge, failed, stdout};

#[test]
fn ws_add_fetches_the_base_unless_no_fetch() {
    let f = Forge::new("add-fetch");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let new = f.commit_on_forge("swan-lake-common", "master", "c-new");
    let out = stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@lib",
            "--workspace",
            &ws_s,
            "--detached",
        ],
    ));
    assert!(out.contains("detached at origin/master"), "{out}");
    assert!(out.contains("no consumer checkout"), "{out}");
    assert_eq!(
        f.git(&ws.join("swan-lake-common@lib"), &["rev-parse", "HEAD"]),
        new
    );

    // --no-fetch starts from the refs the source already has.
    f.commit_on_forge("swan-lake-common", "master", "c-newer");
    stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@extra",
            "--workspace",
            &ws_s,
            "--no-fetch",
        ],
    ));
    assert_eq!(
        f.git(&ws.join("swan-lake-common@extra"), &["rev-parse", "HEAD"]),
        new
    );

    // A failed fetch is an error, not a stale base.
    let zw = f.source("zwanenzang");
    f.git(
        &zw,
        &["remote", "set-url", "origin", "/nonexistent/zwanenzang"],
    );
    let add_zw = ["ws", "add", "zwanenzang@zwanenzang", "--workspace", &ws_s];
    failed(&f.swl(&f.root, &add_zw), 2, "pass --no-fetch");
    assert!(!ws.join("zwanenzang@zwanenzang").exists());
    let mut offline = add_zw.to_vec();
    offline.push("--no-fetch");
    stdout(&f.swl(&f.root, &offline));
    assert!(ws.join("zwanenzang@zwanenzang/flake.nix").is_file());
}

#[test]
fn ws_add_puts_the_checkout_on_the_workspaces_branch_unless_detached() {
    let f = Forge::new("add-ws-branch");
    let ws = f.root.join("work").join("SL-0007-ws-branch");
    fs::create_dir_all(&ws).unwrap();
    let ws_s = ws.display().to_string();
    let branch = "sl-0007-ws-branch";
    let on = |dir: &std::path::Path| f.git(dir, &["symbolic-ref", "--short", "HEAD"]);
    let upstream = |dir: &std::path::Path| {
        f.git(
            dir,
            &[
                "for-each-ref",
                "--format=%(upstream:short)",
                &format!("refs/heads/{branch}"),
            ],
        )
    };

    // Only the forge has the branch: a local one tracking it. A consumer,
    // added from inside the workspace.
    let published = f.commit_on_forge("swan-lake", branch, "consumer-2");
    let out = stdout(&f.swl(&ws, &["ws", "add", "swan-lake", "--no-env"]));
    assert!(
        out.contains(&format!("new branch {branch} tracking origin/{branch}")),
        "{out}"
    );
    let consumer = ws.join("swan-lake");
    assert_eq!(on(&consumer), branch);
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), published);
    assert_eq!(upstream(&consumer), format!("origin/{branch}"));

    // Neither has it: a new one at the base, without an upstream. A shared
    // checkout, added from elsewhere with --workspace.
    let out = stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@lib",
            "--workspace",
            "sl-7",
            "--no-env",
        ],
    ));
    assert!(
        out.contains(&format!("new branch {branch} at origin/master")),
        "{out}"
    );
    let lib = ws.join("swan-lake-common@lib");
    assert_eq!(on(&lib), branch);
    assert_eq!(
        f.git(&lib, &["rev-parse", "HEAD"]),
        f.git(&lib, &["rev-parse", "origin/master"])
    );
    assert_eq!(upstream(&lib), "");

    // The local branch exists, behind the forge's, and another worktree
    // holds it: refused as for --branch, nothing added; as the branch was
    // not asked for, with the ways to add the checkout off it.
    let zw_source = f.source("zwanenzang");
    f.commit_on_forge("zwanenzang", branch, "z2");
    f.git(&zw_source, &["fetch", "-q", "origin"]);
    f.git(&zw_source, &["branch", branch, &format!("origin/{branch}")]);
    let z3 = f.commit_on_forge("zwanenzang", branch, "z3");
    let elsewhere = f.root.join("elsewhere");
    f.git(
        &zw_source,
        &[
            "worktree",
            "add",
            "-q",
            &elsewhere.display().to_string(),
            branch,
        ],
    );
    let add_zw = [
        "ws",
        "add",
        "zwanenzang@zwanenzang",
        "--workspace",
        &ws_s,
        "--no-env",
    ];
    let out = f.swl(&f.root, &add_zw);
    failed(
        &out,
        2,
        &format!(
            "branch {branch} is already checked out at {}: that worktree is clean",
            elsewhere.display()
        ),
    );
    failed(
        &out,
        2,
        "\nor keep it there: add zwanenzang@zwanenzang detached at the base with --detached, or \
         on another branch with --branch <branch>\n",
    );
    let mut asked = add_zw.to_vec();
    asked.extend(["--branch", branch]);
    let out = f.swl(&f.root, &asked);
    failed(&out, 2, "is already checked out at");
    assert!(!support::text(&out).contains("--detached"), "{out:?}");
    let zw = ws.join("zwanenzang@zwanenzang");
    assert!(!zw.exists());

    // Freed: that local branch, fast-forwarded to the forge's.
    f.git(&elsewhere, &["switch", "-q", "--detach"]);
    let out = stdout(&f.swl(&f.root, &add_zw));
    assert!(
        out.contains(&format!(
            "existing branch {branch}, fast-forwarded to origin/{branch}"
        )),
        "{out}"
    );
    assert_eq!(on(&zw), branch);
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), z3);
    assert_eq!(upstream(&zw), format!("origin/{branch}"));

    // --branch wins, and --detached keeps the checkout detached at the base;
    // the two together are refused.
    let other = f.root.join("work").join("SL-0008-other");
    fs::create_dir_all(&other).unwrap();
    let add_other = |extra: &[&str]| {
        let mut args = vec!["ws", "add", "swan-lake", "--no-env"];
        args.extend(extra);
        f.swl(&other, &args)
    };
    failed(
        &add_other(&["--branch", "feature", "--detached"]),
        2,
        "cannot be used with",
    );
    assert!(!other.join("swan-lake").exists());
    let out = stdout(&add_other(&["--detached"]));
    assert!(out.contains("detached at origin/master"), "{out}");
    f.git(
        &f.source("swan-lake"),
        &[
            "worktree",
            "remove",
            &other.join("swan-lake").display().to_string(),
        ],
    );
    let out = stdout(&add_other(&["--branch", "feature"]));
    assert!(out.contains("new branch feature at origin/master"), "{out}");
    assert_eq!(on(&other.join("swan-lake")), "feature");

    // The other half of the lookups: a consumer on its existing local
    // branch, a shared checkout on one tracking the forge's.
    let more = f.root.join("work").join("SL-0009-more");
    fs::create_dir_all(&more).unwrap();
    let more_branch = "sl-0009-more";
    f.git(
        &f.source("swan-lake"),
        &["branch", "--no-track", more_branch, "origin/master"],
    );
    let out = stdout(&f.swl(&more, &["ws", "add", "swan-lake", "--no-env"]));
    assert!(
        out.contains(&format!("existing branch {more_branch} (")),
        "{out}"
    );
    assert_eq!(on(&more.join("swan-lake")), more_branch);
    let published = f.commit_on_forge("swan-lake-common", more_branch, "c-more");
    let out = stdout(&f.swl(&more, &["ws", "add", "swan-lake-common@lib", "--no-env"]));
    assert!(
        out.contains(&format!(
            "new branch {more_branch} tracking origin/{more_branch}"
        )),
        "{out}"
    );
    let more_lib = more.join("swan-lake-common@lib");
    assert_eq!(on(&more_lib), more_branch);
    assert_eq!(f.git(&more_lib, &["rev-parse", "HEAD"]), published);
    // And a consumer on a new branch at the base.
    let fresh = f.root.join("work").join("SL-0010-fresh");
    fs::create_dir_all(&fresh).unwrap();
    let out = stdout(&f.swl(&fresh, &["ws", "add", "swan-lake", "--no-env"]));
    assert!(
        out.contains("new branch sl-0010-fresh at origin/master"),
        "{out}"
    );
    assert_eq!(on(&fresh.join("swan-lake")), "sl-0010-fresh");

    // The workspace's checkouts are on another branch than its name gives
    // (swl start --branch): that one.
    stdout(&f.swl(
        &f.root,
        &[
            "start",
            "SL-0011-named",
            "swan-lake",
            "--branch",
            "feature-b",
        ],
    ));
    let named = f.root.join("work").join("SL-0011-named");
    let out = stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@lib",
            "--workspace",
            "sl-11",
            "--no-env",
        ],
    ));
    assert!(
        out.contains("new branch feature-b at origin/master"),
        "{out}"
    );
    assert_eq!(on(&named.join("swan-lake-common@lib")), "feature-b");

    // A workspace whose name is no valid branch name: --branch or --detached.
    let bad = f.root.join("bad..ws");
    failed(
        &f.swl(
            &f.root,
            &[
                "ws",
                "add",
                "swan-lake",
                "--workspace",
                &bad.display().to_string(),
                "--no-env",
            ],
        ),
        2,
        &format!(
            "the name of the workspace {} gives no valid branch name; pass --branch <branch>, or \
             --detached",
            bad.display()
        ),
    );
}

#[test]
fn ws_add_joins_a_published_branch_and_fast_forwards_a_stale_one() {
    let f = Forge::new("add-branch");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let checkout = ws.join("swan-lake-common@lib");
    let source = f.source("swan-lake-common");
    let add = [
        "ws",
        "add",
        "swan-lake-common@lib",
        "--workspace",
        &ws_s,
        "--branch",
        "feature",
        "--no-env",
    ];
    let remove = |f: &Forge| {
        f.git(
            &source,
            &["worktree", "remove", &checkout.display().to_string()],
        )
    };

    // Only on the forge: a local branch tracking it.
    let published = f.commit_on_forge("swan-lake-common", "feature", "c2");
    let out = stdout(&f.swl(&f.root, &add));
    assert!(
        out.contains("new branch feature tracking origin/feature"),
        "{out}"
    );
    assert_eq!(f.git(&checkout, &["rev-parse", "HEAD"]), published);
    assert_eq!(
        f.git(&checkout, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/feature"
    );

    // The local branch is behind the forge's: fast-forwarded.
    remove(&f);
    let newer = f.commit_on_forge("swan-lake-common", "feature", "c3");
    let out = stdout(&f.swl(&f.root, &add));
    assert!(out.contains("fast-forwarded to origin/feature"), "{out}");
    assert_eq!(f.git(&checkout, &["rev-parse", "HEAD"]), newer);

    // Diverged, with a commit that is on no remote branch: refused, naming
    // it; nothing is added or reset.
    fs::write(checkout.join("value.txt"), "mine").unwrap();
    f.git(&checkout, &["commit", "-qam", "mine"]);
    let mine = f.git(&checkout, &["rev-parse", "HEAD"]);
    remove(&f);
    let theirs = f.commit_on_forge("swan-lake-common", "feature", "theirs");
    let out = f.swl(&f.root, &add);
    failed(
        &out,
        2,
        &format!(
            "branch feature has diverged from origin/feature, and it has commits that are on no \
             remote branch, which resetting it would lose:\n  {} mine\n",
            &mine[..7]
        ),
    );
    failed(
        &out,
        2,
        &format!("git -C {} branch -D feature", source.display()),
    );
    assert!(!checkout.exists());
    assert_eq!(f.git(&source, &["rev-parse", "feature"]), mine);

    // Dropped by hand: joined afresh.
    f.git(&source, &["branch", "-D", "feature"]);
    let out = stdout(&f.swl(&f.root, &add));
    assert!(
        out.contains("new branch feature tracking origin/feature"),
        "{out}"
    );
    assert_eq!(f.git(&checkout, &["rev-parse", "HEAD"]), theirs);
    let mine = theirs;

    // A branch checked out in another worktree is refused; nothing is added.
    let other = ws.join("swan-lake-common@other");
    let out = f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@other",
            "--workspace",
            &ws_s,
            "--branch",
            "feature",
            "--no-env",
        ],
    );
    failed(
        &out,
        2,
        &format!(
            "branch feature is already checked out at {}",
            checkout.display()
        ),
    );
    assert!(!other.exists());
    assert_eq!(f.git(&checkout, &["rev-parse", "HEAD"]), mine);

    // A branch that is nowhere yet starts at the base, without an upstream.
    let out = stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@extra",
            "--workspace",
            &ws_s,
            "--branch",
            "fresh",
            "--no-env",
        ],
    ));
    assert!(out.contains("new branch fresh at origin/master"), "{out}");
    let fresh = ws.join("swan-lake-common@extra");
    let mut c = std::process::Command::new("git");
    f.env(&mut c, &f.base_path);
    let upstream = c
        .arg("-C")
        .arg(&fresh)
        .args(["rev-parse", "--abbrev-ref", "@{u}"])
        .output()
        .unwrap();
    assert!(!upstream.status.success());
}

#[test]
fn ws_add_refuses_a_branch_held_by_a_live_worktree_with_its_state_and_how_to_free_it() {
    let f = Forge::new("add-held");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let source = f.source("swan-lake-common");
    let lib = ws.join("swan-lake-common@lib");
    let other = ws.join("swan-lake-common@other");
    let add = |name: &str, branch: &str| {
        f.swl(
            &f.root,
            &[
                "ws",
                "add",
                name,
                "--workspace",
                &ws_s,
                "--branch",
                branch,
                "--no-env",
            ],
        )
    };
    let refused = |state: &str, hint: &str| {
        let out = add("swan-lake-common@other", "feature");
        failed(
            &out,
            2,
            &format!(
                "swl: branch feature is already checked out at {}: that worktree {state}\n\
                 to free it: git -C {} switch --detach (the branch keeps its commits{hint})\n",
                lib.display(),
                lib.display()
            ),
        );
        assert!(!other.exists());
        assert_eq!(f.git(&lib, &["symbolic-ref", "--short", "HEAD"]), "feature");
    };
    let dirty_hint = "; uncommitted changes stay in that worktree: commit them first to have \
                      them on feature";
    f.commit_on_forge("swan-lake-common", "feature", "c2");
    stdout(&add("swan-lake-common@lib", "feature"));

    // Clean, at the remote's branch; swl's generated .envrc.local does not
    // count.
    fs::write(
        lib.join(".envrc.local"),
        "# Generated by `swl env` for the workspace x\n",
    )
    .unwrap();
    refused("is clean, and feature is at origin/feature", "");

    // Locked, the same: switch --detach works in a locked worktree.
    let lib_s = lib.display().to_string();
    f.git(&source, &["worktree", "lock", &lib_s]);
    refused("is clean, and feature is at origin/feature", "");
    f.git(&source, &["worktree", "unlock", &lib_s]);

    // Behind, as the refs say after the fetch.
    f.commit_on_forge("swan-lake-common", "feature", "c3");
    refused("is clean, and feature is behind origin/feature by 1", "");

    // Diverged, with an untracked file.
    fs::write(lib.join("value.txt"), "mine").unwrap();
    f.git(&lib, &["commit", "-qam", "mine"]);
    fs::write(lib.join("scratch.txt"), "notes").unwrap();
    refused(
        "has uncommitted or untracked files, and feature has diverged from origin/feature \
         (ahead by 1, behind by 1)",
        dirty_hint,
    );

    // Ahead, with an uncommitted change.
    fs::remove_file(lib.join("scratch.txt")).unwrap();
    f.git(&lib, &["reset", "-q", "--hard", "origin/feature"]);
    fs::write(lib.join("value.txt"), "mine again").unwrap();
    f.git(&lib, &["commit", "-qam", "mine again"]);
    fs::write(lib.join("value.txt"), "uncommitted").unwrap();
    refused(
        "has uncommitted or untracked files, and feature is ahead of origin/feature by 1",
        dirty_hint,
    );

    // Freed as the hint says: joined, the change left in the old worktree.
    f.git(&lib, &["switch", "-q", "--detach"]);
    let out = stdout(&add("swan-lake-common@other", "feature"));
    assert!(out.contains("existing branch feature"), "{out}");
    assert_eq!(
        fs::read_to_string(lib.join("value.txt")).unwrap(),
        "uncommitted"
    );

    // On no remote, at a path the command quotes.
    let spaced = f.root.join("held ws");
    let spaced_s = spaced.display().to_string();
    let add_spaced = |name: &str| {
        f.swl(
            &f.root,
            &[
                "ws",
                "add",
                name,
                "--workspace",
                &spaced_s,
                "--branch",
                "fresh",
                "--no-env",
            ],
        )
    };
    stdout(&add_spaced("swan-lake-common@a"));
    let a = spaced.join("swan-lake-common@a");
    let out = add_spaced("swan-lake-common@b");
    failed(
        &out,
        2,
        &format!(
            "swl: branch fresh is already checked out at {}: that worktree is clean, and fresh \
             is not on origin\nto free it: git -C '{}' switch --detach (the branch keeps its \
             commits)\n",
            a.display(),
            a.display()
        ),
    );
    assert!(!spaced.join("swan-lake-common@b").exists());
    assert!(
        !f.git(&source, &["worktree", "list"])
            .contains("swan-lake-common@b")
    );
}

#[test]
fn ws_add_warns_about_a_shared_branch_behind_its_base() {
    let f = Forge::new("add-behind");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let add = |name: &str, branch: &str| {
        stdout(&f.swl(
            &f.root,
            &[
                "ws",
                "add",
                name,
                "--workspace",
                &ws_s,
                "--branch",
                branch,
                "--no-env",
            ],
        ))
    };
    let warning = "swl ws add: warning: swan-lake-common@";
    f.commit_on_forge("swan-lake-common", "feature", "c2");
    f.commit_on_forge("swan-lake-common", "other", "o2");
    // Not behind: no warning.
    let out = add("swan-lake-common@lib", "feature");
    assert!(!out.contains(warning), "{out}");

    // Master moves on by two commits, the second a change of the lock.
    f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    let lock = fs::read_to_string(ws.join("swan-lake-common@lib/flake.lock")).unwrap();
    f.commit_file_on_forge(
        "swan-lake-common",
        "master",
        "flake.lock",
        &format!("{lock}\n"),
    );
    let out = add("swan-lake-common@other", "other");
    assert!(
        out.contains(
            "swl ws add: warning: swan-lake-common@other: other is behind origin/master by 2; \
             origin/master moved flake.lock since the merge base (a bump or a landing); rebase it onto \
             origin/master (swl refresh does, once its MR is open)"
        ),
        "{out}"
    );
    assert!(ws.join("swan-lake-common@other").is_dir(), "added anyway");

    // A consumer checkout behind its base, or a shared one detached: no
    // warning.
    f.commit_on_forge("swan-lake", "feature", "consumer-2");
    f.commit_file_on_forge("swan-lake", "master", "other.txt", "o");
    let out = add("swan-lake", "feature");
    assert!(!out.contains("warning"), "{out}");
    let out = stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "zwanenzang@zwanenzang",
            "--workspace",
            &ws_s,
            "--no-env",
        ],
    ));
    assert!(!out.contains("warning"), "{out}");
}

#[test]
fn ws_add_runs_env_and_reports_a_refusal() {
    let f = Forge::new("add-env");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let add = |name: &str, extra: &[&str]| {
        let mut args = vec!["ws", "add", name, "--workspace", &ws_s];
        args.extend(extra);
        f.swl(&f.root, &args)
    };
    let out = stdout(&add("swan-lake-common@lib", &[]));
    assert!(out.contains("swl env runs once one is added"), "{out}");
    assert!(!ws.join(".swl/bin/nix").exists());
    let out = stdout(&add("swan-lake", &[]));
    assert!(out.contains("swan-lake: lib←swan-lake-common@lib"), "{out}");
    let envrc = fs::read_to_string(ws.join("swan-lake/.envrc.local")).unwrap();
    assert!(envrc.contains("--override-input lib "), "{envrc}");
    assert!(ws.join(".swl/bin/nix").is_file());

    // A hand-written .envrc.local: the checkout is added, env refuses.
    fs::write(ws.join("swan-lake/.envrc.local"), "# mine\n").unwrap();
    let out = add("zwanenzang@zwanenzang", &[]);
    failed(&out, 2, "added, but swl env failed");
    failed(&out, 2, "swl env --force");
    assert!(ws.join("zwanenzang@zwanenzang/flake.nix").is_file());
    assert_eq!(
        fs::read_to_string(ws.join("swan-lake/.envrc.local")).unwrap(),
        "# mine\n"
    );
    // A shared checkout that would override nothing is refused, also with
    // --no-env; nothing is added. Its repo's input lib is overridden
    // already: no name to give it.
    let out = add("swan-lake-common@extra", &["--no-env"]);
    failed(
        &out,
        2,
        "swl: swan-lake-common@extra would override nothing: no checkout locks \
         swan-lake-common as extra\n",
    );
    assert!(!ws.join("swan-lake-common@extra").exists());
    assert!(
        !f.git(&f.source("swan-lake-common"), &["worktree", "list"])
            .contains("@extra")
    );
}

#[test]
fn ws_add_refuses_a_checkout_that_would_override_nothing() {
    let f = Forge::new("add-misnamed");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let add = |name: &str| f.swl(&f.root, &["ws", "add", name, "--workspace", &ws_s]);

    // With a consumer: a shared checkout for an input it does not lock, and
    // its locked repo as a second consumer, are refused.
    stdout(&add("swan-lake"));
    failed(
        &add("swan-lake-common@extra"),
        2,
        "swl: swan-lake-common@extra would override nothing: no checkout locks \
         swan-lake-common as extra (swan-lake locks it as lib); name the checkout \
         swan-lake-common@lib\n",
    );
    failed(
        &add("swan-lake-common"),
        2,
        "swl: swan-lake-common would be a consumer, but swan-lake locks swan-lake-common as \
         its input lib, and nothing would override it; name the checkout \
         swan-lake-common@lib\n",
    );
    assert!(!ws.join("swan-lake-common@extra").exists());
    assert!(!ws.join("swan-lake-common").exists());

    // Without a consumer it is not judged; the consumer added after it is
    // not refused for it, and env warns, writing its files.
    let other = f.root.join("other");
    let other_s = other.display().to_string();
    let add_other = |name: &str| f.swl(&f.root, &["ws", "add", name, "--workspace", &other_s]);
    let out = stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@extra",
            "--workspace",
            &other_s,
            "--no-env",
        ],
    ));
    assert!(out.contains("run `swl env`"), "{out}");
    let out = add_other("swan-lake");
    let warning = format!(
        "swl env: warning: swan-lake-common@extra overrides nothing: no checkout locks \
         swan-lake-common as extra (swan-lake locks it as lib). Fix: git -C {0}/swan-lake-common@extra \
         worktree move {0}/swan-lake-common@extra {0}/swan-lake-common@lib && swl env, then \
         direnv reload in swan-lake\n",
        other.display()
    );
    assert!(out.status.success(), "{}", support::text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&warning),
        "{}",
        support::text(&out)
    );
    assert!(other.join("swan-lake/.envrc.local").is_file());
    assert!(other.join(".swl/bin/nix").is_file());
    let out = f.swl(&f.root, &["env", "--workspace", &other_s]);
    assert!(out.status.success(), "{}", support::text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&warning),
        "{}",
        support::text(&out)
    );

    // A plain checkout alone is a valid consumer; the consumer added after
    // it, whose lock it would then not override, is refused, with the move.
    let third = f.root.join("third");
    let third_s = third.display().to_string();
    let add_third = |name: &str| f.swl(&f.root, &["ws", "add", name, "--workspace", &third_s]);
    stdout(&add_third("swan-lake-common"));
    failed(
        &add_third("swan-lake"),
        2,
        &format!(
            "swl: swan-lake: input lib is locked to swan-lake-common, which is checked out here \
             as the consumer swan-lake-common, so it is not overridden. Fix: git -C \
             {0}/swan-lake-common worktree move {0}/swan-lake-common {0}/swan-lake-common@lib, \
             then rerun\n",
            third.display()
        ),
    );
    assert!(!third.join("swan-lake").exists());
    assert!(
        !f.git(&f.source("swan-lake"), &["worktree", "list"])
            .contains(&third_s)
    );
}

#[test]
fn ws_add_prunes_worktrees_removed_by_hand_and_refuses_a_locked_one() {
    let f = Forge::new("add-stale");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let source = f.source("swan-lake-common");
    let add = |name: &str, extra: &[&str]| {
        let mut args = vec!["ws", "add", name, "--workspace", &ws_s, "--no-env"];
        args.extend(extra);
        f.swl(&f.root, &args)
    };
    let feature = f.commit_on_forge("swan-lake-common", "feature", "c2");
    let lib = ws.join("swan-lake-common@lib");
    stdout(&add("swan-lake-common@lib", &["--branch", "feature"]));

    // Removed by hand: its registration holds the branch until pruned.
    fs::remove_dir_all(&lib).unwrap();
    let other = ws.join("swan-lake-common@other");
    let out = stdout(&add("swan-lake-common@other", &["--branch", "feature"]));
    assert!(
        out.contains(&format!(
            "swl ws add: pruned the worktree {} (branch feature at {feature}) of {}, whose \
             directory is gone (git worktree remove)",
            lib.display(),
            source.display()
        )),
        "{out}"
    );
    assert!(out.contains("existing branch feature"), "{out}");
    assert_eq!(f.git(&other, &["rev-parse", "HEAD"]), feature);
    let list = f.git(&source, &["worktree", "list"]);
    assert!(!list.contains(&lib.display().to_string()), "{list}");

    // Added again where one was removed by hand, detached: its path is
    // registered until pruned.
    let extra = ws.join("swan-lake-common@extra");
    stdout(&add("swan-lake-common@extra", &["--detached"]));
    let extra_head = f.git(&extra, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&extra).unwrap();
    let out = stdout(&add("swan-lake-common@extra", &["--detached"]));
    assert!(
        out.contains(&format!(
            "swl ws add: pruned the worktree {} (detached at {extra_head}) of {}, whose \
             directory is gone (git worktree remove)\n",
            extra.display(),
            source.display()
        )),
        "{out}"
    );
    assert!(extra.join("flake.nix").is_file());

    // No prune when nothing stands in the way.
    let out = stdout(&add("swan-lake-common@lib", &["--detached"]));
    assert!(!out.contains("pruned"), "{out}");

    // A locked worktree whose directory is gone still refuses.
    f.git(&source, &["worktree", "lock", &other.display().to_string()]);
    fs::remove_dir_all(&other).unwrap();
    let out = add("swan-lake-common@third", &["--branch", "feature"]);
    failed(
        &out,
        2,
        &format!(
            "branch feature is already checked out at {} (locked",
            other.display()
        ),
    );
    assert!(!ws.join("swan-lake-common@third").exists());
    assert!(!support::text(&out).contains("pruned"));
}

#[test]
fn ws_add_prunes_only_the_registration_in_the_way_and_refuses_a_locked_one_at_the_checkout() {
    let f = Forge::new("add-stale-only");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let source = f.source("swan-lake-common");
    let add = |name: &str| {
        f.swl(
            &f.root,
            &[
                "ws",
                "add",
                name,
                "--workspace",
                &ws_s,
                "--no-env",
                "--detached",
            ],
        )
    };
    let a = ws.join("swan-lake-common@a");
    let b = ws.join("swan-lake-common@b");
    stdout(&add("swan-lake-common@a"));
    stdout(&add("swan-lake-common@b"));
    let a_head = f.git(&a, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&a).unwrap();
    fs::remove_dir_all(&b).unwrap();

    // Only a's registration is in the way: b's (moved, or on media not
    // mounted, for all swl knows) stays.
    let out = stdout(&add("swan-lake-common@a"));
    let pruned: Vec<&str> = out.lines().filter(|l| l.contains("pruned")).collect();
    assert_eq!(
        pruned,
        [format!(
            "swl ws add: pruned the worktree {} (detached at {a_head}) of {}, whose directory \
             is gone (git worktree remove)",
            a.display(),
            source.display()
        )],
        "{out}"
    );
    let list = f.git(&source, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(&format!("worktree {}\n", b.display())),
        "{list}"
    );
    assert!(a.join("flake.nix").is_file());

    // A locked registration at the checkout's directory, gone, refuses.
    let c = ws.join("swan-lake-common@c");
    stdout(&add("swan-lake-common@c"));
    f.git(&source, &["worktree", "lock", &c.display().to_string()]);
    fs::remove_dir_all(&c).unwrap();
    let out = add("swan-lake-common@c");
    failed(&out, 2, "is a missing but locked worktree");
    assert!(!c.exists());
    assert!(!support::text(&out).contains("pruned"));
    let list = f.git(&source, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains(&format!("worktree {}\n", c.display())),
        "{list}"
    );
}

#[test]
fn ws_add_keeps_the_unpushed_commits_of_a_detached_worktree_removed_by_hand_on_a_branch() {
    let f = Forge::new("add-stale-detached");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let source = f.source("swan-lake-common");
    let add = || {
        f.swl(
            &f.root,
            &[
                "ws",
                "add",
                "swan-lake-common@d",
                "--workspace",
                &ws_s,
                "--no-env",
                "--detached",
            ],
        )
    };
    let d = ws.join("swan-lake-common@d");
    stdout(&add());
    fs::write(d.join("value.txt"), "d2").unwrap();
    f.git(&d, &["add", "value.txt"]);
    f.git(&d, &["commit", "-qm", "d2 detached"]);
    let d2 = f.git(&d, &["rev-parse", "HEAD"]);
    let d2_short = f.git(&d, &["rev-parse", "--short", "HEAD"]);
    fs::remove_dir_all(&d).unwrap();
    let registered = |f: &Forge| {
        f.git(&source, &["worktree", "list", "--porcelain"])
            .contains(&format!("worktree {}\n", d.display()))
    };

    // The branch to keep them on is taken: refused, nothing pruned.
    let kept = "swl-kept/ws-swan-lake-common@d";
    f.git(&source, &["branch", kept, "origin/master"]);
    let out = add();
    failed(
        &out,
        2,
        &format!(
            "the branch {kept} of {}, to keep the commits of the detached worktree {}, whose \
             directory is gone, exists already",
            source.display(),
            d.display()
        ),
    );
    assert!(!support::text(&out).contains("pruned the worktree"));
    assert!(registered(&f));
    assert!(!d.exists());

    f.git(&source, &["branch", "-D", kept]);
    let out = stdout(&add());
    assert!(
        out.contains(&format!(
            "swl ws add: pruned the worktree {} (detached at {d2}) of {}, whose directory is \
             gone (git worktree remove); its commits on no remote branch are kept on the branch \
             {kept}:\n",
            d.display(),
            source.display()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("\n  {d2_short} d2 detached\n")),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "git -C {} branch -D {kept} drops them",
            source.display()
        )),
        "{out}"
    );
    assert_eq!(
        f.git(&source, &["rev-parse", &format!("refs/heads/{kept}")]),
        d2
    );
    assert!(d.join("flake.nix").is_file());
    assert_ne!(f.git(&d, &["rev-parse", "HEAD"]), d2);

    // A workspace whose name makes no valid branch: refused, nothing pruned.
    let bad = f.root.join("bad..ws");
    let bad_s = bad.display().to_string();
    let add_bad = || {
        f.swl(
            &f.root,
            &[
                "ws",
                "add",
                "swan-lake-common@e",
                "--workspace",
                &bad_s,
                "--no-env",
                "--detached",
            ],
        )
    };
    let e = bad.join("swan-lake-common@e");
    stdout(&add_bad());
    fs::write(e.join("value.txt"), "e2").unwrap();
    f.git(&e, &["add", "value.txt"]);
    f.git(&e, &["commit", "-qm", "e2 detached"]);
    fs::remove_dir_all(&e).unwrap();
    let out = add_bad();
    failed(
        &out,
        2,
        "\"swl-kept/bad..ws-swan-lake-common@e\", the branch to keep the commits of the \
         detached worktree",
    );
    assert!(!support::text(&out).contains("pruned the worktree"));
    assert!(
        f.git(&source, &["worktree", "list", "--porcelain"])
            .contains(&format!("worktree {}\n", e.display()))
    );
}

#[test]
fn ws_add_resets_a_branch_left_behind_by_a_force_push_unless_it_would_lose_work() {
    let f = Forge::new("add-reset");
    let ws = f.root.join("ws");
    let ws_s = ws.display().to_string();
    let checkout = ws.join("swan-lake-common@lib");
    let source = f.source("swan-lake-common");
    let add = [
        "ws",
        "add",
        "swan-lake-common@lib",
        "--workspace",
        &ws_s,
        "--branch",
        "feature",
        "--no-env",
    ];
    let old = f.commit_file_on_forge("swan-lake-common", "feature", "notes.txt", "a change");
    stdout(&f.swl(&f.root, &add));
    // The workspace is removed by hand; elsewhere, the branch is rebased
    // onto a newer master and force-pushed.
    fs::remove_dir_all(&ws).unwrap();
    f.commit_on_forge("swan-lake-common", "master", "c-new");
    let elsewhere = f.clone_elsewhere("swan-lake-common", "rebaser");
    f.git(&elsewhere, &["checkout", "-q", "feature"]);
    f.git(&elsewhere, &["rebase", "-q", "origin/master"]);
    f.git(&elsewhere, &["push", "-q", "--force", "origin", "feature"]);
    let rebased = f.git(&elsewhere, &["rev-parse", "HEAD"]);

    // A branch from before swl recorded the remote commit it came from:
    // only its old commits' changes on the remote branch let it be reset.
    let forget = || f.git(&source, &["config", "--unset", "branch.feature.swlRemote"]);
    forget();

    // Its old commits' changes are on the remote branch: reset to it.
    let out = stdout(&f.swl(&f.root, &add));
    assert!(
        out.contains(&format!(
            "swl ws add: reset the branch feature of {} from {} to origin/feature at {}: it had \
             diverged, and its commits are on remote branches",
            source.display(),
            &old[..12],
            &rebased[..12]
        )),
        "{out}"
    );
    assert!(
        out.contains("existing branch feature, reset to origin/feature"),
        "{out}"
    );
    assert_eq!(f.git(&checkout, &["rev-parse", "HEAD"]), rebased);

    // Amended and force-pushed: the old change is on no remote branch.
    fs::remove_dir_all(&ws).unwrap();
    forget();
    fs::write(elsewhere.join("notes.txt"), "another change").unwrap();
    f.git(
        &elsewhere,
        &["commit", "-q", "-a", "--amend", "-m", "amended"],
    );
    f.git(&elsewhere, &["push", "-q", "--force", "origin", "feature"]);
    let out = f.swl(&f.root, &add);
    failed(
        &out,
        2,
        &format!(
            "on no remote branch, which resetting it would lose:\n  {} swan-lake-common: a change\n",
            &rebased[..7]
        ),
    );
    assert_eq!(f.git(&source, &["rev-parse", "feature"]), rebased);
}
