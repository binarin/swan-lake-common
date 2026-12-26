//! `swl start` on a disposable forge: a new workspace for a change, rerun
//! and resumed, and joining a published consumer MR (`<consumer>#<MR>`, or
//! `--from`).

mod support;

use std::{fs, path::Path};

use support::{Forge, failed, mention, stdout, text, workspace_link};

#[test]
fn start_creates_a_workspace_and_is_rerunnable() {
    let f = Forge::new("start-new");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let start = [
        "start",
        "SL-0001-Foo",
        "swan-lake",
        "swan-lake-common@lib",
        "zwanenzang@zwanenzang",
    ];
    let ws = work.join("SL-0001-Foo");
    let consumer = ws.join("swan-lake");
    let common = ws.join("swan-lake-common@lib");
    let zw = ws.join("zwanenzang@zwanenzang");

    // Interrupted: zwanenzang's source cannot be fetched, after the first two
    // checkouts are added.
    let zw_source = f.source("zwanenzang");
    let zw_url = f.forge_repo("zwanenzang").display().to_string();
    // Nothing is written to $SWL_CD_FILE.
    let cd_file = f.root.join("cd-file");
    fs::write(&cd_file, "").unwrap();
    let cd_env = [("SWL_CD_FILE", cd_file.to_str().unwrap())];
    f.git(&zw_source, &["remote", "set-url", "origin", "/nonexistent"]);
    failed(&f.swl_env(&work, &start, &cd_env), 2, "pass --no-fetch");
    assert!(consumer.join("flake.nix").is_file() && common.join("flake.nix").is_file());
    assert!(!zw.exists());
    assert!(!consumer.join(".envrc.local").exists());
    assert_eq!(fs::read_to_string(&cd_file).unwrap(), "");

    // Rerun after the fix: the two are kept, the third added, then env and
    // direnv allow. The consumer that the cd hint names is in $SWL_CD_FILE.
    f.git(&zw_source, &["remote", "set-url", "origin", &zw_url]);
    let out = stdout(&f.swl_env(&work, &start, &cd_env));
    assert_eq!(
        fs::read_to_string(&cd_file).unwrap(),
        consumer.display().to_string()
    );
    for dir in [&consumer, &common] {
        assert!(
            out.contains(&format!("{}: kept, on sl-0001-foo", dir.display())),
            "{out}"
        );
    }
    assert!(
        out.contains("new branch sl-0001-foo at origin/master"),
        "{out}"
    );
    for dir in [&consumer, &common, &zw] {
        assert_eq!(
            f.git(dir, &["symbolic-ref", "--short", "HEAD"]),
            "sl-0001-foo"
        );
    }
    let envrc = fs::read_to_string(consumer.join(".envrc.local")).unwrap();
    assert!(envrc.contains("--override-input lib "), "{envrc}");
    assert!(
        envrc.contains("--override-input lib/zwanenzang "),
        "{envrc}"
    );
    assert_eq!(f.direnv_calls(), format!("allow {}\n", consumer.display()));
    assert!(
        out.contains(&format!("workspace {}:", ws.display())),
        "{out}"
    );
    assert!(out.contains(&format!("cd {}", consumer.display())), "{out}");

    // A rerun changes nothing; a checkout on another branch is reported.
    f.git(&common, &["checkout", "-qb", "other"]);
    let heads: Vec<String> = [&consumer, &common, &zw]
        .iter()
        .map(|d| f.git(d, &["rev-parse", "HEAD"]))
        .collect();
    let out = stdout(&f.swl(&work, &start));
    assert!(
        out.contains("kept, on other, not sl-0001-foo; not changed"),
        "{out}"
    );
    assert!(out.contains("swan-lake: lib←swan-lake-common@lib"), "{out}");
    assert!(out.contains("(unchanged)"), "{out}");
    let after: Vec<String> = [&consumer, &common, &zw]
        .iter()
        .map(|d| f.git(d, &["rev-parse", "HEAD"]))
        .collect();
    assert_eq!(heads, after);
    assert_eq!(
        f.git(&common, &["symbolic-ref", "--short", "HEAD"]),
        "other"
    );

    // With colour, the workspace links to its directory.
    let coloured = stdout(&f.swl(&work, &[&["--color", "always"][..], &start].concat()));
    let link = workspace_link(&ws, &ws.display().to_string());
    assert!(
        coloured.contains(&format!("workspace {link}:")),
        "{coloured:?}"
    );

    // Without direnv on PATH: a note instead.
    let out = stdout(&f.swl_path(&work, &start, &f.path_without_direnv(), &[]));
    assert!(
        out.contains("direnv is not on PATH; run `direnv allow`"),
        "{out}"
    );

    // Nothing is added without a consumer, or for an unknown repo.
    let other = ["start", "SL-0002", "swan-lake-common@lib"];
    failed(&f.swl(&work, &other), 2, "at least one consumer");
    let unknown = ["start", "SL-0002", "swan-lake", "unknown@x"];
    failed(&f.swl(&work, &unknown), 2, "not in the swl config");
    assert!(!work.join("SL-0002").exists());

    // An existing directory that is not a worktree of the configured source
    // is not kept.
    let elsewhere = f.clone_elsewhere("swan-lake", "work/SL-0003/swan-lake");
    let start3 = ["start", "SL-0003", "swan-lake"];
    failed(&f.swl(&work, &start3), 2, "is not a worktree of");
    assert!(!elsewhere.join(".envrc.local").exists());
}

fn assert_workspace_record(out: &std::process::Output, workspace: &Path) {
    assert!(out.status.success(), "{}", text(out));
    let mut record = workspace.as_os_str().as_encoded_bytes().to_vec();
    record.push(b'\n');
    assert_eq!(out.stdout, record, "{}", text(out));
}

#[test]
fn start_print_workspace_reserves_stdout_and_keeps_the_consumer_cd_file() {
    let f = Forge::new("start-print-workspace");
    let ws = f.root.join("Custom Space");
    let consumer = ws.join("swan-lake");
    let cd_file = f.root.join("cd-file");
    let cd_env = [("SWL_CD_FILE", cd_file.to_str().unwrap())];
    fs::write(
        f.root.join("fakebin/direnv"),
        "#!/bin/sh\necho direnv-child-stdout\necho direnv-child-stderr >&2\nexit 1\n",
    )
    .unwrap();
    let start = [
        "--color",
        "always",
        "start",
        "--print-workspace",
        "--no-fetch",
        "--workspace",
        "./Custom Space",
        "SL-0001-Foo",
        "swan-lake",
    ];
    for progress in ["new branch sl-0001-foo", "kept, on sl-0001-foo"] {
        let out = f.swl_env(&f.root, &start, &cd_env);
        assert_workspace_record(&out, &ws);
        let err = String::from_utf8_lossy(&out.stderr);
        for expected in [
            progress,
            "direnv-child-stdout",
            "direnv-child-stderr",
            "warning: direnv allow",
        ] {
            assert!(err.contains(expected), "{err}");
        }
        assert_eq!(
            fs::read(&cd_file).unwrap(),
            consumer.as_os_str().as_encoded_bytes()
        );
    }

    // Fail after checkout progress, leaving the hook's file alone.
    fs::remove_file(&cd_file).unwrap();
    fs::write(consumer.join(".envrc.local"), "not made by swl\n").unwrap();
    let out = f.swl_env(&f.root, &start, &cd_env);
    failed(&out, 2, ".envrc.local");
    assert!(out.stdout.is_empty(), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("kept, on sl-0001-foo"));
    assert!(!cd_file.exists());
}

#[test]
fn start_refuses_a_checkout_that_would_override_nothing() {
    let f = Forge::new("start-misnamed");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();

    // swan-lake locks common as lib, at the base it starts from: common
    // beside it as a consumer, or as a shared checkout of another input, is
    // refused before anything is added.
    let out = f.swl(
        &work,
        &["start", "SL-0005", "swan-lake", "swan-lake-common"],
    );
    failed(
        &out,
        2,
        "swl: swan-lake-common would be a consumer, but swan-lake locks swan-lake-common as \
         its input lib, and nothing would override it; name the checkout \
         swan-lake-common@lib\n",
    );
    let out = f.swl(
        &work,
        &["start", "SL-0005", "swan-lake", "swan-lake-common@comon"],
    );
    failed(
        &out,
        2,
        "swl: swan-lake-common@comon would override nothing: no checkout locks \
         swan-lake-common as comon (swan-lake locks it as lib); name the checkout \
         swan-lake-common@lib\n",
    );
    assert!(!work.join("SL-0005").exists());
    for repo in ["swan-lake", "swan-lake-common"] {
        let source = f.source(repo);
        assert!(!f.git(&source, &["worktree", "list"]).contains("SL-0005"));
        assert_eq!(f.git(&source, &["branch", "--list", "sl-0005"]), "");
    }

    // Common alone is a consumer: nothing locks it.
    stdout(&f.swl(&work, &["start", "SL-0006", "swan-lake-common"]));
    assert!(work.join("SL-0006/swan-lake-common/.envrc.local").is_file());
}

#[test]
fn a_hand_made_misnamed_checkout_is_warned_of_and_refused_by_a_rerun() {
    let f = Forge::new("start-hand-made");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let start = ["start", "SL-0007", "swan-lake"];
    stdout(&f.swl(&work, &start));
    let ws = work.join("SL-0007");
    let common = ws.join("swan-lake-common");
    f.git(
        &f.source("swan-lake-common"),
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &common.display().to_string(),
            "origin/master",
        ],
    );
    let text = "swan-lake: input lib is locked to swan-lake-common, which is checked out here \
                as the consumer swan-lake-common, so it is not overridden";
    let fix = format!(
        "Fix: git -C {0} worktree move {0} {0}@lib",
        common.display()
    );

    // env warns, and still writes every file.
    let envrc = ws.join("swan-lake/.envrc.local");
    fs::remove_file(&envrc).unwrap();
    let out = f.swl(&ws, &["env"]);
    assert!(out.status.success(), "{}", support::text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "swl env: warning: {text}. {fix} && swl env, then direnv reload in swan-lake\n"
        )),
        "{stderr}"
    );
    assert!(envrc.is_file());
    assert!(common.join(".envrc.local").is_file());

    // status warns on stderr, and says it on the row whose input is not
    // overridden, without the fix.
    let out = f.swl(&ws, &["status", "--no-fetch"]);
    assert!(out.status.success(), "{}", support::text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("swl: warning: {text}. {fix} && swl env")),
        "{stderr}"
    );
    let status = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = status.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains(text))
        .unwrap_or_else(|| panic!("{status}"));
    assert!(!lines[at].contains("Fix"), "{status}");
    let row = lines[..at]
        .iter()
        .rev()
        .find(|l| l.starts_with("swan-lake"))
        .unwrap_or_else(|| panic!("{status}"));
    assert!(row.starts_with("swan-lake "), "{status}");

    // A rerun of start refuses with the move, adding nothing.
    let rerun = ["start", "SL-0007", "swan-lake", "zwanenzang@zwanenzang"];
    failed(
        &f.swl(&work, &rerun),
        2,
        &format!("swl: {text}. {fix}, then rerun\n"),
    );
    assert!(!ws.join("zwanenzang@zwanenzang").exists());

    // Fixed as the hint says: no warning.
    let common_s = common.display().to_string();
    f.git(
        &common,
        &["worktree", "move", &common_s, &format!("{common_s}@lib")],
    );
    let out = f.swl(&ws, &["env"]);
    assert!(out.status.success(), "{}", support::text(&out));
    assert!(
        !support::text(&out).contains("warning"),
        "{}",
        support::text(&out)
    );
    assert!(
        stdout(&out).contains("swan-lake: lib←swan-lake-common@lib"),
        "{}",
        support::text(&out)
    );
    stdout(&f.swl(&work, &rerun));
}

/// The consumer branch `branch` on the forge with `manifest`, and its MR `n`.
fn publish_consumer(f: &Forge, branch: &str, manifest: &str, n: u64) -> String {
    let dir = f.clone_elsewhere("swan-lake", &format!("consumer-{branch}"));
    f.git(&dir, &["checkout", "-qb", branch]);
    fs::write(dir.join("value.txt"), "consumer-2").unwrap();
    fs::write(dir.join("swl.toml"), manifest).unwrap();
    f.git(&dir, &["add", "value.txt", "swl.toml"]);
    f.git(&dir, &["commit", "-qm", "consumer: use the MRs"]);
    f.git(&dir, &["push", "-q", "origin", branch]);
    let head = f.git(&dir, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", &format!("refs/pull/{n}/head"), &head],
    );
    head
}

#[test]
fn start_print_workspace_joins_and_rejoins_a_published_mr() {
    let f = Forge::new("start-from-print-workspace");
    let feature = f.commit_on_forge("swan-lake-common", "feature", "c2");
    f.api
        .set_pr("swan-lake-common", 1, "open", "feature", &feature, None);
    let head = publish_consumer(
        &f,
        "sl-0004-print",
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
        5,
    );
    let ws = f.root.join("work/sl-0004-print");
    let cd_file = f.root.join("cd-file");
    let cd_env = [("SWL_CD_FILE", cd_file.to_str().unwrap())];
    for mr in [&["swan-lake#5"][..], &["--from", "swan-lake#5"]] {
        let args = [&["start", "--print-workspace"][..], mr].concat();
        let out = f.swl_env(&f.root, &args, &cd_env);
        assert_workspace_record(&out, &ws);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("branch sl-0004-print"), "{err}");
        let consumer = ws.join("swan-lake");
        assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            fs::read(&cd_file).unwrap(),
            consumer.as_os_str().as_encoded_bytes()
        );
        assert_eq!(
            f.git(&ws.join("swan-lake-common@lib"), &["rev-parse", "HEAD"]),
            feature
        );
    }

    let out = f.swl(&f.root, &["start", "--print-workspace", "swan-lake#99"]);
    failed(&out, 2, "no such MR");
    assert!(out.stdout.is_empty(), "{}", text(&out));
}

#[test]
fn start_from_joins_an_open_and_a_merged_mr() {
    let f = Forge::new("start-from");
    // The consumer repo is private: start --from reads it with git only.
    f.api.make_private("swan-lake");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let unrelated = f.root.join("unrelated");
    fs::create_dir_all(&unrelated).unwrap();

    // An open common MR from its branch `feature`.
    let feature = f.commit_on_forge("swan-lake-common", "feature", "c2");
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &feature],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", "feature", &feature, None);
    // A merged zwanenzang MR, in a private repo.
    let merged = f.commit_on_forge("zwanenzang", "master", "z2");
    f.api.set_pr(
        "zwanenzang",
        2,
        "merged",
        "refs/pull/2/head",
        &merged,
        Some(&merged),
    );
    f.api.make_private("zwanenzang");
    let head = publish_consumer(
        &f,
        "sl-0003-join",
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n\n\
         [inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 2\n",
        5,
    );

    // Without an fj login the private zwanenzang MR cannot be read: refused
    // before anything is added.
    let from = ["start", "--from", "swan-lake#5"];
    failed(&f.swl(&work, &from), 2, "no fj login");
    let ws = work.join("sl-0003-join");
    assert!(!ws.exists());

    let keys = f.login();
    let login = [("SWL_FJ_KEYS", keys.to_str().unwrap())];
    let out = stdout(&f.swl_env(&unrelated, &from, &login));
    assert!(!unrelated.join("sl-0003-join").exists());
    assert!(
        out.contains(&format!("{}: branch sl-0003-join", mention("swan-lake", 5))),
        "{out}"
    );
    let consumer = ws.join("swan-lake");
    let common = ws.join("swan-lake-common@lib");
    let zw = ws.join("zwanenzang@zwanenzang");
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        f.git(&consumer, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/sl-0003-join"
    );
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), feature);
    assert_eq!(
        f.git(&common, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/feature"
    );
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), merged);
    assert!(
        out.contains("is merged; detached at its merge commit"),
        "{out}"
    );
    let envrc = fs::read_to_string(consumer.join(".envrc.local")).unwrap();
    assert!(
        envrc.contains("--override-input lib/zwanenzang "),
        "{envrc}"
    );
    assert_eq!(f.direnv_calls(), format!("allow {}\n", consumer.display()));
    // The token went only in the Authorization header.
    let seen = f.api.seen_auth.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(p, a)| p.contains("/zwanenzang/pulls/2") && a.is_some()),
        "{seen:?}"
    );

    // Rerun: all kept, and the consumer is in $SWL_CD_FILE.
    let cd_file = f.root.join("cd-file");
    let out = stdout(&f.swl_env(
        &work,
        &from,
        &[login[0], ("SWL_CD_FILE", cd_file.to_str().unwrap())],
    ));
    assert_eq!(out.matches(": kept,").count(), 3, "{out}");
    assert!(out.contains(&format!("cd {}", consumer.display())), "{out}");
    assert_eq!(
        fs::read_to_string(&cd_file).unwrap(),
        consumer.display().to_string()
    );

    // An explicit destination still cannot duplicate a workspace name.
    let other = work.join("SL-3-JOIN");
    let args = [&from[..], &["--workspace", other.to_str().unwrap()]].concat();
    let collision = f.swl_env(&unrelated, &args, &login);
    failed(&collision, 2, "existing workspace");
    assert!(!other.exists());

    // An MR whose head is no branch's head any more: refused.
    let master = f.git(&f.forge_repo("swan-lake"), &["rev-parse", "master"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/6/head", &format!("{master}~1")],
    );
    failed(
        &f.swl_env(&work, &["start", "--from", "swan-lake#6"], &login),
        2,
        "not the head of any branch",
    );
    // Merged by a fast-forward: its head is master's, not a branch to join.
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/7/head", &master],
    );
    failed(
        &f.swl_env(&work, &["start", "--from", "swan-lake#7"], &login),
        2,
        "is the head of master: the MR is merged",
    );
    assert!(!work.join("master").exists());
    failed(
        &f.swl_env(&work, &["start", "--from", "swan-lake#9"], &login),
        2,
        "no such MR",
    );
}

#[test]
fn implicit_start_from_reuses_one_equivalent_workspace_without_switching_branches() {
    let f = Forge::new("start-from-equivalent");
    let branch = "sl-54-topic";
    let head = publish_consumer(&f, branch, "", 5);
    let work = f.root.join("work");
    let ws = work.join("SL-0054-TOPIC");
    let consumer = ws.join("swan-lake");
    let exact = work.join(branch);
    stdout(&f.swl(
        &f.root,
        &["start", "SL-0054-TOPIC", "swan-lake", "--branch", branch],
    ));
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), head);

    let from = ["start", "--print-workspace", "swan-lake#5"];
    assert_workspace_record(&f.swl(&f.root, &from), &ws);
    assert!(!exact.exists());
    let named = ["start", branch, "swan-lake"];
    failed(&f.swl(&f.root, &named), 2, "equivalent name");
    assert!(!exact.exists());

    f.git(&consumer, &["switch", "-qc", "different-branch"]);
    let out = f.swl(&f.root, &from);
    failed(&out, 2, "on different-branch, not on sl-54-topic");
    assert!(out.stdout.is_empty(), "{}", text(&out));
    assert_eq!(
        f.git(&consumer, &["symbolic-ref", "--short", "HEAD"]),
        "different-branch"
    );
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), head);
    assert!(!exact.exists());
    f.git(&consumer, &["switch", "-q", branch]);

    // The exact spelling does not break a tie among equivalent names.
    fs::create_dir(&exact).unwrap();
    let out = f.swl(&f.root, &from);
    failed(&out, 2, "ambiguous; candidates:");
    let err = String::from_utf8_lossy(&out.stderr);
    for candidate in [&ws, &exact] {
        assert!(
            err.lines()
                .any(|line| line.trim() == candidate.to_str().unwrap()),
            "{err}"
        );
    }
    assert!(out.stdout.is_empty(), "{}", text(&out));
    assert_eq!(fs::read_dir(&exact).unwrap().count(), 0);
}

#[test]
fn start_from_rejoins_a_workspace_removed_by_hand() {
    let f = Forge::new("start-rejoin");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let feature = f.commit_on_forge("swan-lake-common", "feature", "c2");
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &feature],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", "feature", &feature, None);
    let head = publish_consumer(
        &f,
        "sl-0004-rejoin",
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
        5,
    );
    let from = ["start", "--from", "swan-lake#5"];
    stdout(&f.swl(&work, &from));
    let ws = work.join("sl-0004-rejoin");
    let consumer = ws.join("swan-lake");
    let common = ws.join("swan-lake-common@lib");

    let heads = [&consumer, &common].map(|d| f.git(d, &["rev-parse", "HEAD"]));
    // rm -rf: the sources still have the worktrees and the branches.
    fs::remove_dir_all(&ws).unwrap();
    let out = stdout(&f.swl(&work, &from));
    for ((repo, dir, branch), at) in [
        ("swan-lake", &consumer, "sl-0004-rejoin"),
        ("swan-lake-common", &common, "feature"),
    ]
    .into_iter()
    .zip(&heads)
    {
        assert!(
            out.contains(&format!(
                "swl start: pruned the worktree {} (branch {branch} at {at}) of {}, whose \
                 directory is gone (git worktree remove)",
                dir.display(),
                f.source(repo).display()
            )),
            "{out}"
        );
        assert_eq!(
            f.git(dir, &["symbolic-ref", "--short", "HEAD"]),
            branch,
            "{out}"
        );
    }
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), head);
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), feature);
    assert!(consumer.join(".envrc.local").is_file());

    // Removed by hand again, and the MR rebased and force-pushed meanwhile:
    // the stale local branch is reset to the remote's.
    fs::remove_dir_all(&ws).unwrap();
    f.commit_file_on_forge("swan-lake", "master", "other.txt", "consumer-master");
    let elsewhere = f.root.join("consumer-sl-0004-rejoin");
    f.git(&elsewhere, &["fetch", "-q", "origin"]);
    f.git(&elsewhere, &["rebase", "-q", "origin/master"]);
    f.git(
        &elsewhere,
        &["push", "-q", "--force", "origin", "sl-0004-rejoin"],
    );
    let rebased = f.git(&elsewhere, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/5/head", &rebased],
    );
    let out = stdout(&f.swl(&work, &from));
    assert!(
        out.contains(&format!(
            "swl start: reset the branch sl-0004-rejoin of {} from {} to origin/sl-0004-rejoin",
            f.source("swan-lake").display(),
            &head[..12]
        )),
        "{out}"
    );
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), rebased);

    // A branch checked out in a worktree that exists is still refused, with
    // its state and how to free it.
    let elsewhere = work.join("elsewhere");
    let out = f.swl(
        &work,
        &[
            "start",
            "--from",
            "swan-lake#5",
            "--workspace",
            elsewhere.to_str().unwrap(),
        ],
    );
    failed(
        &out,
        2,
        &format!(
            "branch sl-0004-rejoin is already checked out at {}: that worktree is clean, and \
             sl-0004-rejoin is at origin/sl-0004-rejoin\nto free it: git -C {} switch --detach \
             (the branch keeps its commits)\n",
            consumer.display(),
            consumer.display()
        ),
    );
    assert!(!support::text(&out).contains("pruned"));
}

/// The rev that swan-lake's flake.lock at `rev` locks the root input
/// `input` at.
fn locked_rev(f: &Forge, rev: &str, input: &str) -> String {
    let lock = f.git(
        &f.forge_repo("swan-lake"),
        &["show", &format!("{rev}:flake.lock")],
    );
    let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
    let key = lock["nodes"]["root"]["inputs"][input].as_str().unwrap();
    lock["nodes"][key]["locked"]["rev"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Zwanenzang's MR 2, merged, and swan-lake's MR 5 on `branch`, whose
/// swl.toml names it as lib/zwanenzang and nothing for lib; the merge
/// commit.
fn publish_nested_only(f: &Forge, branch: &str) -> String {
    let merged = f.commit_on_forge("zwanenzang", "master", "z2");
    f.api.set_pr(
        "zwanenzang",
        2,
        "merged",
        "refs/pull/2/head",
        &merged,
        Some(&merged),
    );
    publish_consumer(
        f,
        branch,
        "[inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 2\n",
        5,
    );
    merged
}

#[test]
fn start_from_adds_the_parent_checkout_a_nested_entry_passes_through() {
    let f = Forge::new("start-from-through");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let merged = publish_nested_only(&f, "sl-0008-through");
    let consumer_head = f.git(
        &f.forge_repo("swan-lake"),
        &["rev-parse", "sl-0008-through"],
    );
    let locked = locked_rev(&f, &consumer_head, "lib");
    // Common's current moves on past the rev swan-lake locks.
    let current = f.commit_on_forge("swan-lake-common", "current", "c2");
    assert_ne!(locked, current);

    let from = ["start", "--from", "swan-lake#5"];
    let out = stdout(&f.swl(&work, &from));
    let ws = work.join("sl-0008-through");
    let consumer = ws.join("swan-lake");
    let common = ws.join("swan-lake-common@lib");
    let zw = ws.join("zwanenzang@zwanenzang");
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), locked);
    assert!(support::git_in(&common, &["symbolic-ref", "-q", "HEAD"]).is_none());
    assert_eq!(f.git(&zw, &["rev-parse", "HEAD"]), merged);
    let short = &locked[..12];
    assert!(
        out.contains(&format!(
            "{}: detached at {short} ({})\n  added, as the override of lib/zwanenzang passes \
             through lib, for which swan-lake#5 names no MR: detached at {short}, the rev \
             swan-lake locks, as in CI\n",
            common.display(),
            &locked[..7]
        )),
        "{out}"
    );
    assert!(
        out.contains(
            "\nswan-lake: lib←swan-lake-common@lib lib/zwanenzang←zwanenzang@zwanenzang\n"
        ),
        "{out}"
    );
    let envrc = fs::read_to_string(consumer.join(".envrc.local")).unwrap();
    assert!(
        envrc.contains("--override-input lib/zwanenzang "),
        "{envrc}"
    );
    // Recorded as the remote commit it came from, as any detached checkout
    // start adds.
    let git_dir = f.git(&common, &["rev-parse", "--absolute-git-dir"]);
    assert_eq!(
        fs::read_to_string(std::path::Path::new(&git_dir).join("swl-remote")).unwrap(),
        format!("{locked}\n")
    );

    // Status: in the rev swan-lake locks, no MR needed, nothing to publish.
    let status = stdout(&f.swl(&consumer, &["status", "--no-fetch"]));
    assert!(
        status.contains(
            "└─ lib: swan-lake-common@lib                 no MR needed (in the rev swan-lake \
             locks)  waits: nobody  next: -\n"
        ),
        "{status}"
    );
    assert!(!status.contains("publish"), "{status}");
    // ls goes by the consumer; land leaves it alone.
    let ls = stdout(&f.swl(&work, &["ls"]));
    assert!(
        ls.contains("sl-0008-through  pushed  waits: owner  next: swl land\n"),
        "{ls}"
    );
    let land = stdout(&f.swl(&consumer, &["land", "--foreground", "--dry-run"]));
    assert!(!land.contains("swan-lake-common"), "{land}");
    assert!(land.contains("swan-lake: pushed; next: swl land"), "{land}");

    // Moved ahead of the rev swan-lake locks by hand: a rerun keeps it, but
    // says so, as CI uses the locked rev.
    f.git(&common, &["checkout", "-q", "--detach", &current]);
    let out = stdout(&f.swl(&work, &from));
    assert!(
        out.contains(&format!(
            "{}: kept, detached at {}, ahead of {short}, the rev the consumer locks, which CI \
             uses; not changed\n",
            common.display(),
            &current[..12]
        )),
        "{out}"
    );
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), current);
    f.git(&common, &["checkout", "-q", "--detach", &locked]);

    // The consumer's MR moves its lock of lib on: a rerun follows it.
    let elsewhere = f.root.join("consumer-sl-0008-through");
    stdout(&f.nix(&elsewhere, &["flake", "update", "lib"]));
    f.git(&elsewhere, &["commit", "-qam", "lib: bump"]);
    f.git(&elsewhere, &["push", "-q", "origin", "sl-0008-through"]);
    let bumped = f.git(&elsewhere, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/5/head", &bumped],
    );
    assert_eq!(locked_rev(&f, &bumped, "lib"), current);
    let out = stdout(&f.swl(&work, &from));
    assert!(
        out.contains(&format!(
            "{}: moved from {short} to {}, a fast-forward\n",
            common.display(),
            &current[..12]
        )),
        "{out}"
    );
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), current);
    assert!(!out.contains("added, as"), "{out}");

    // ws remove takes it without --force: nothing of its own to keep.
    let out = stdout(&f.swl(
        &work,
        &["ws", "remove", "--workspace", ws.to_str().unwrap()],
    ));
    assert!(
        out.contains(&format!("removed {}\n", common.display())),
        "{out}"
    );
    assert!(!ws.exists());
}

#[test]
fn start_from_refuses_a_nested_entry_whose_parent_repo_is_not_configured() {
    let f = Forge::new("start-from-through-unknown");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    publish_nested_only(&f, "sl-0009-unknown");
    let head = f.git(
        &f.forge_repo("swan-lake"),
        &["rev-parse", "sl-0009-unknown"],
    );
    let locked = locked_rev(&f, &head, "lib");
    unconfigure_common(&f);

    let out = f.swl(&work, &["start", "--from", "swan-lake#5"]);
    failed(
        &out,
        2,
        &format!(
            "swl: zwanenzang@zwanenzang would override nothing: no checkout locks zwanenzang as \
             zwanenzang\nthe override of lib/zwanenzang passes through lib, for which \
             swan-lake#5 names no MR: the workspace needs the checkout swan-lake-common@lib, \
             detached at {}, the rev swan-lake locks, which swl start adds once \
             swan-lake-common is in the swl config (a [repos.swan-lake-common] table)\n",
            &locked[..12]
        ),
    );
    assert!(!work.join("sl-0009-unknown").exists());
}

/// The consumer MR on `branch` (published elsewhere, as `consumer-<branch>`)
/// gets `edit` done, committed with `message` and pushed as its MR 5's
/// head; returns the new head.
fn push_consumer_mr(
    f: &Forge,
    branch: &str,
    message: &str,
    edit: impl Fn(&std::path::Path),
) -> String {
    let elsewhere = f.root.join(format!("consumer-{branch}"));
    edit(&elsewhere);
    f.git(&elsewhere, &["commit", "-qam", message]);
    f.git(&elsewhere, &["push", "-q", "origin", branch]);
    let head = f.git(&elsewhere, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/5/head", &head],
    );
    head
}

/// Swan-lake-common's `[repos.…]` table dropped from the swl config.
fn unconfigure_common(f: &Forge) {
    let config = f.root.join("repos.toml");
    let text = fs::read_to_string(&config).unwrap();
    let common = format!(
        "[repos.swan-lake-common]\nsource = \"{}\"\n",
        f.source("swan-lake-common").display()
    );
    assert!(text.contains(&common));
    fs::write(&config, text.replace(&common, "")).unwrap();
}

#[test]
fn start_from_warns_of_a_parent_it_cannot_add_when_the_layout_passes() {
    let f = Forge::new("start-from-through-warn");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let branch = "sl-0010-warn";
    let merged = publish_nested_only(&f, branch);
    // Swan-lake locks zwanenzang as a root input of its own too: the
    // checkout zwanenzang@zwanenzang overrides that, the layout passes.
    let head = push_consumer_mr(&f, branch, "zwanenzang: an input", |dir| {
        let flake = fs::read_to_string(dir.join("flake.nix")).unwrap();
        let input = format!(
            "  inputs.zwanenzang.url = \"git+file://{}\";\n",
            f.forge_repo("zwanenzang").display()
        );
        fs::write(
            dir.join("flake.nix"),
            flake.replacen("  inputs.lib", &format!("{input}  inputs.lib"), 1),
        )
        .unwrap();
        stdout(&f.nix(dir, &["flake", "lock"]));
    });
    let locked = locked_rev(&f, &head, "lib");
    assert_eq!(locked_rev(&f, &head, "zwanenzang"), merged);
    unconfigure_common(&f);

    let out = stdout(&f.swl(&work, &["start", "--from", "swan-lake#5"]));
    assert!(
        out.contains(&format!(
            "swl start: warning: the override of lib/zwanenzang passes through lib, for which \
             swan-lake#5 names no MR: the workspace needs the checkout swan-lake-common@lib, \
             detached at {}, the rev swan-lake locks, which swl start adds once \
             swan-lake-common is in the swl config (a [repos.swan-lake-common] table)\n",
            &locked[..12]
        )),
        "{out}"
    );
    let ws = work.join(branch);
    assert!(ws.join("zwanenzang@zwanenzang").exists());
    assert!(!ws.join("swan-lake-common@lib").exists());
}

#[test]
fn start_from_says_when_a_rev_to_detach_at_is_not_in_the_source() {
    let f = Forge::new("start-from-through-missing");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let branch = "sl-0011-missing";
    let merged = publish_nested_only(&f, branch);
    // Common's current moves on, and the MR's lock of lib with it.
    let current = f.commit_on_forge("swan-lake-common", "current", "c2");
    let head = push_consumer_mr(&f, branch, "lib: bump", |dir| {
        stdout(&f.nix(dir, &["flake", "update", "lib"]));
    });
    assert_eq!(locked_rev(&f, &head, "lib"), current);
    f.git(&f.source("swan-lake"), &["fetch", "-q", "origin"]);
    let from = ["start", "--no-fetch", "--from", "swan-lake#5"];

    // Without fetching, neither the merge commit nor the locked rev is in
    // its source.
    failed(
        &f.swl(&work, &from),
        2,
        &format!(
            "swl: zwanenzang@zwanenzang: the merge commit {} is not in {} yet; rerun without \
             --no-fetch\n",
            &merged[..12],
            f.source("zwanenzang").display()
        ),
    );
    f.git(&f.source("zwanenzang"), &["fetch", "-q", "origin"]);
    let common_source = f.source("swan-lake-common");
    failed(
        &f.swl(&work, &from),
        2,
        &format!(
            "swl: swan-lake-common@lib: the rev {} that swan-lake locks is not in {} yet; rerun \
             without --no-fetch\n",
            &current[..12],
            common_source.display()
        ),
    );
    // Current is force-pushed back: the rev is on no branch to fetch.
    let forge_common = f.forge_repo("swan-lake-common");
    f.git(
        &forge_common,
        &["update-ref", "refs/heads/current", &format!("{current}~1")],
    );
    failed(
        &f.swl(&work, &["start", "--from", "swan-lake#5"]),
        2,
        &format!(
            "swl: swan-lake-common@lib: the rev {} that swan-lake locks is not in {}, nor on a \
             branch of origin: fetch it there, then rerun; nothing was changed\n",
            &current[..12],
            common_source.display()
        ),
    );
    assert!(!work.join(branch).exists());
}

#[test]
fn start_from_refuses_the_parent_checkout_once_the_mr_names_it() {
    let f = Forge::new("start-from-through-named");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let branch = "sl-0012-named";
    publish_nested_only(&f, branch);
    let head = f.git(&f.forge_repo("swan-lake"), &["rev-parse", branch]);
    let locked = locked_rev(&f, &head, "lib");
    let from = ["start", "--from", "swan-lake#5"];
    stdout(&f.swl(&work, &from));
    let common = work.join(branch).join("swan-lake-common@lib");

    // An open common MR from its branch `feature`, which the consumer's MR
    // names for lib later.
    let feature = f.commit_on_forge("swan-lake-common", "feature", "c2");
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &feature],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", "feature", &feature, None);
    push_consumer_mr(&f, branch, "swl: lib", |dir| {
        let manifest = fs::read_to_string(dir.join("swl.toml")).unwrap();
        fs::write(
            dir.join("swl.toml"),
            format!("[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n{manifest}"),
        )
        .unwrap();
    });
    failed(
        &f.swl(&work, &from),
        2,
        &format!(
            "swl: {0} is detached at {1}, not on feature, the branch of the MR: git -C {0} \
             switch feature, or swl ws remove the workspace, then rerun; nothing was changed\n",
            common.display(),
            &locked[..12]
        ),
    );
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), locked);

    // Switched as it says: the rerun keeps it.
    f.git(&common, &["switch", "-q", "feature"]);
    let out = stdout(&f.swl(&work, &from));
    assert!(
        out.contains(&format!("{}: kept, on feature\n", common.display())),
        "{out}"
    );
}

#[test]
fn ws_prune_drops_the_parent_checkout_start_from_added() {
    let f = Forge::new("start-from-through-prune");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let branch = "sl-0013-prune";
    publish_nested_only(&f, branch);
    stdout(&f.swl(&work, &["start", "--from", "swan-lake#5"]));
    let ws = work.join(branch);
    assert!(ws.join("swan-lake-common@lib").exists());

    // The consumer's MR lands: nothing of the workspace is left to keep.
    let forge_consumer = f.forge_repo("swan-lake");
    let head = f.git(&forge_consumer, &["rev-parse", branch]);
    f.git(&forge_consumer, &["update-ref", "refs/heads/master", &head]);
    let out = stdout(&f.swl(&f.root, &["ws", "prune"]));
    assert!(
        out.contains(&format!("removed {}/swan-lake-common@lib\n", ws.display())),
        "{out}"
    );
    assert!(!ws.exists(), "{out}");
}

#[test]
fn land_from_refuses_a_nested_entry_before_it_starts_a_workspace() {
    let f = Forge::new("start-from-through-land");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let branch = "sl-0014-land";
    publish_nested_only(&f, branch);
    let head = f.git(&f.forge_repo("swan-lake"), &["rev-parse", branch]);
    f.api.set_pr("swan-lake", 5, "open", branch, &head, None);
    let args = [
        "land",
        "--foreground",
        "--from",
        "swan-lake#5",
        "--timeout",
        "0",
    ];
    // A zwanenzang MR is named in common's own swl.toml: the change is
    // refused before its workspace is started.
    failed(
        &f.swl_env(&work, &args, &[("SWL_FJ_KEYS", &keys)]),
        2,
        "swan-lake#5: swl.toml names lib/zwanenzang = zwanenzang#2, a nested entry: name it in \
         the swl.toml of lib's MR instead, as zwanenzang",
    );
    assert!(!work.join(branch).exists());
}

#[test]
fn a_consumer_mr_argument_of_start_and_status_is_taken_as_from() {
    let f = Forge::new("start-mr-argument");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let feature = f.commit_on_forge("swan-lake-common", "feature", "c2");
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &feature],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", "feature", &feature, None);
    let head = publish_consumer(
        &f,
        "sl-0004-arg",
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
        5,
    );
    let ws = work.join("sl-0004-arg");

    // status: the MR read as with --from, without a workspace.
    let flag = stdout(&f.swl(&work, &["status", "--from", "swan-lake#5"]));
    assert_eq!(stdout(&f.swl(&work, &["status", "swan-lake#5"])), flag);
    for args in [
        vec!["status", "swan-lake#5", "--workspace", "sl-4"],
        vec!["status", "swan-lake#5", "--from", "swan-lake#5"],
    ] {
        failed(&f.swl(&work, &args), 2, "cannot be used with");
    }

    // A consumer that is not configured: the error of --from, no workspace
    // lookup.
    for command in [
        vec!["start"],
        vec!["status"],
        vec!["land", "--foreground", "--dry-run", "--timeout", "0"],
    ] {
        let positional = f.swl(&work, &[command.as_slice(), &["nope#5"]].concat());
        let flag = f.swl(&work, &[command.as_slice(), &["--from", "nope#5"]].concat());
        assert_eq!(positional.status.code(), Some(2), "{}", text(&positional));
        assert_eq!(positional.stderr, flag.stderr, "{}", text(&positional));
        assert!(!text(&positional).is_empty());
    }

    // start: refused with checkouts, --branch or --from beside the MR,
    // before anything is added.
    failed(
        &f.swl(&work, &["start", "swan-lake#5", "swan-lake"]),
        2,
        "the checkouts swan-lake cannot be used with the consumer MR swan-lake#5",
    );
    failed(
        &f.swl(&work, &["start", "swan-lake#5", "--branch", "b"]),
        2,
        "--branch cannot be used with the consumer MR swan-lake#5",
    );
    failed(
        &f.swl(&work, &["start", "swan-lake#5", "--from", "swan-lake#5"]),
        2,
        "cannot be used with",
    );
    assert!(!ws.exists());

    // start: joins the MR as --from does.
    let out = stdout(&f.swl(&work, &["start", "swan-lake#5"]));
    assert!(
        out.contains(&format!("{}: branch sl-0004-arg", mention("swan-lake", 5))),
        "{out}"
    );
    assert_eq!(f.git(&ws.join("swan-lake"), &["rev-parse", "HEAD"]), head);
    assert_eq!(
        f.git(&ws.join("swan-lake-common@lib"), &["rev-parse", "HEAD"]),
        feature
    );
    let rerun = stdout(&f.swl(&work, &["start", "--from", "swan-lake#5"]));
    assert_eq!(rerun.matches(": kept,").count(), 2, "{rerun}");

    // A new workspace's name and branch have no #, which names an MR.
    failed(
        &f.swl(&work, &["start", "SL-0005#x", "swan-lake"]),
        2,
        "\"SL-0005#x\" is not a workspace name: # is reserved for <consumer>#<MR>",
    );
    failed(
        &f.swl(
            &work,
            &["start", "SL-0005-x", "swan-lake", "--branch", "a#b"],
        ),
        2,
        "--branch \"a#b\": # is reserved for <consumer>#<MR>",
    );
    assert!(!work.join("SL-0005#x").exists() && !work.join("SL-0005-x").exists());
}

#[test]
fn joining_a_running_experiments_common_mr_gives_its_consumers_and_its_input_checkout() {
    let f = Forge::new("start-experiment");
    f.api.make_private("swan-lake");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    // Common's MR of bump-all, which swan-lake's master locks as
    // common-next, with a merge train's leg at its head.
    let branch = "bump-all";
    let head = f.commit_on_forge("swan-lake-common", branch, "c2");
    let forge_common = f.forge_repo("swan-lake-common");
    f.git(&forge_common, &["update-ref", "refs/pull/1/head", &head]);
    f.git(
        &forge_common,
        &["update-ref", "refs/heads/swl-train-next/bump-all", &head],
    );
    f.api
        .set_pr("swan-lake-common", 1, "draft", branch, &head, None);
    f.lock_experiment("swan-lake", "common-next", Some(branch));
    let master = f.git(&f.forge_repo("swan-lake"), &["rev-parse", "master"]);
    let keys = f.login();
    let login = [("SWL_FJ_KEYS", keys.to_str().unwrap())];

    // A bare branch name is refused, naming the join.
    failed(
        &f.swl_env(&work, &["start", branch], &login),
        2,
        "name at least one consumer checkout (a repo without @, e.g. swan-lake); bump-all is the \
         running experiment common-next of swan-lake: to build or inspect it, swl start \
         swan-lake-common#1",
    );
    assert!(!work.join(branch).exists());

    let out = stdout(&f.swl_env(&work, &["start", "swan-lake-common#1"], &login));
    assert!(
        out.contains(&format!(
            "{} is the running experiment common-next of swan-lake: its consumers, and \
             swan-lake-common@common-next on bump-all",
            mention("swan-lake-common", 1)
        )),
        "{out}"
    );
    let ws = work.join(branch);
    let consumer = ws.join("swan-lake");
    let next = ws.join("swan-lake-common@common-next");
    assert!(!ws.join("swan-lake-common").exists());
    assert_eq!(
        f.git(&consumer, &["rev-parse", "--abbrev-ref", "HEAD"]),
        branch
    );
    assert_eq!(f.git(&consumer, &["rev-parse", "HEAD"]), master);
    assert_eq!(f.git(&next, &["rev-parse", "--abbrev-ref", "HEAD"]), branch);
    assert_eq!(f.git(&next, &["rev-parse", "HEAD"]), head);
    let envrc = fs::read_to_string(consumer.join(".envrc.local")).unwrap();
    assert!(envrc.contains("--override-input common-next "), "{envrc}");
    assert!(out.contains(&format!("cd {}", consumer.display())), "{out}");

    // Rerun: kept.
    let rerun = stdout(&f.swl_env(&work, &["start", "swan-lake-common#1"], &login));
    assert_eq!(rerun.matches(": kept,").count(), 2, "{rerun}");

    // swl status names the join on the experiment's detail line.
    let status = stdout(&f.swl_env(&work, &["status", "swan-lake-common#1"], &login));
    assert!(
        status.contains("; to build or inspect it: swl start swan-lake-common#1"),
        "{status}"
    );

    // A second consumer that locks it as another input: refused.
    f.add_consumer("nixos-config");
    f.lock_experiment("nixos-config", "common-next-x", Some(branch));
    failed(
        &f.swl_env(&work, &["start", "swan-lake-common#1"], &login),
        2,
        "the consumers lock its branch bump-all as different inputs (common-next-x of \
         nixos-config, common-next of swan-lake)",
    );
}
