//! `swl ls` on a disposable forge: a line per workspace with its stage and
//! whether `swl ws prune` would remove it, its open MRs below it, and the
//! forge's open MRs that no workspace holds, grouped by ticket ID or branch.
//! Without colour each MR line ends with the MR's URL.

mod support;

use std::fs;

use support::{Forge, link, mr_url, stdout, text, visible_text, workspace_link};

/// The line of workspace `name`, its columns' padding collapsed to two
/// spaces.
fn ws_line(out: &str, name: &str) -> String {
    let want = format!("{name}  ");
    out.lines()
        .map(|l| {
            let mut l = l.trim().to_string();
            while l.contains("   ") {
                l = l.replace("   ", "  ");
            }
            l
        })
        .find(|l| l.starts_with(&want))
        .unwrap_or_else(|| panic!("no line of {name:?} in\n{out}"))
}

/// The MR lines below the line of workspace `name`, trimmed, the padding
/// collapsed.
fn ws_mr_lines(out: &str, name: &str) -> Vec<String> {
    out.lines()
        .skip_while(|l| !l.starts_with(&format!("  {name}  ")))
        .skip(1)
        .take_while(|l| l.starts_with("    "))
        .map(|l| {
            let mut l = l.trim().to_string();
            while l.contains("   ") {
                l = l.replace("   ", "  ");
            }
            l
        })
        .collect()
}

/// `<repo>#<n>  <rest>  <url>`: an MR line of `swl ls` without colour.
fn mr_line(repo: &str, n: u64, rest: &str) -> String {
    format!("{repo}#{n}  {rest}  {}", mr_url(repo, n))
}

/// The forge section: what follows `open on the forge, in no workspace:`.
fn forge_section(out: &str) -> &str {
    out.split_once("open on the forge, in no workspace:\n")
        .unwrap_or_else(|| panic!("no forge section in\n{out}"))
        .1
}

/// The forge section's lines, trimmed, the padding collapsed.
fn forge_lines(out: &str) -> Vec<String> {
    forge_section(out)
        .lines()
        .map(|l| {
            let mut l = l.trim().to_string();
            while l.contains("   ") {
                l = l.replace("   ", "  ");
            }
            l
        })
        .collect()
}

const SHA: &str = "1111111111111111111111111111111111111111";

/// The workspace SL-0010-x: swan-lake at its base, and common on the branch
/// `other-x` with the open MR swan-lake-common#11.
fn workspace_with_a_common_mr(f: &Forge) {
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0010-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let common = work.join("SL-0010-x/swan-lake-common@lib");
    f.git(&common, &["switch", "-qc", "other-x"]);
    fs::write(common.join("value.txt"), "c2").unwrap();
    f.git(&common, &["commit", "-qam", "c2"]);
    f.git(&common, &["push", "-q", "origin", "other-x"]);
    let head = f.git(&common, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/11/head", &head],
    );
    f.api
        .set_pr("swan-lake-common", 11, "open", "other-x", &head, None);
}

#[test]
fn ls_lists_each_workspace_with_its_stage_and_whether_it_is_removable() {
    let f = Forge::new("ls-local");
    // Ignored files do not keep a workspace.
    f.commit_file_on_forge("swan-lake", "master", ".gitignore", "*.log\n");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    for name in [
        "SL-0001-clean",
        "SL-0002-dirty",
        "SL-0003-untracked",
        "SL-0004-unpushed",
        "SL-0005-ignored",
        "SL-0006-pushed",
    ] {
        stdout(&f.swl(&work, &["start", name, "swan-lake", "swan-lake-common@lib"]));
    }
    fs::create_dir(work.join("SL-0007-empty")).unwrap();
    // Two checkouts that override the same input: the workspace cannot be
    // read, the others list.
    for checkout in ["a@lib", "b@lib"] {
        let dir = work.join("SL-0008-broken").join(checkout);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("flake.nix"), "{ outputs = _: { }; }\n").unwrap();
    }
    let consumer = |ws: &str| work.join(ws).join("swan-lake");
    fs::write(consumer("SL-0002-dirty").join("value.txt"), "changed").unwrap();
    fs::write(consumer("SL-0003-untracked").join("new.txt"), "new").unwrap();
    fs::write(consumer("SL-0004-unpushed").join("value.txt"), "c2").unwrap();
    f.git(&consumer("SL-0004-unpushed"), &["commit", "-qam", "c2"]);
    fs::write(consumer("SL-0005-ignored").join("build.log"), "log").unwrap();
    let pushed = consumer("SL-0006-pushed");
    fs::write(pushed.join("value.txt"), "c3").unwrap();
    f.git(&pushed, &["commit", "-qam", "c3"]);
    f.git(&pushed, &["push", "-q", "origin", "sl-0006-pushed"]);
    f.git(&pushed, &["reset", "-q", "--hard", "origin/master"]);

    // swl start's env step wrote the generated .envrc.local, which does not
    // keep a workspace.
    assert!(
        fs::read_to_string(consumer("SL-0001-clean").join(".envrc.local"))
            .unwrap()
            .starts_with("# Generated by `swl env`")
    );
    for (args, unpushed_next) in [
        (&["ls"][..], "swl publish swan-lake"),
        (
            &["ls", "--no-fetch"][..],
            "swl publish swan-lake (unless sl-0004-unpushed's MR merged: --no-fetch does not \
             look it up)",
        ),
    ] {
        let out = stdout(&f.swl(&f.root, args));
        assert!(
            out.starts_with(&format!("workspaces in {}:", work.display())),
            "{out}"
        );
        assert_eq!(
            ws_line(&out, "SL-0001-clean"),
            "SL-0001-clean  removable  no change (HEAD is in origin/master)  waits: nobody  next: -",
            "{out}"
        );
        assert_eq!(
            ws_line(&out, "SL-0004-unpushed"),
            format!("SL-0004-unpushed  local  waits: anyone  next: {unpushed_next}"),
            "{out}"
        );
        let broken = ws_line(&out, "SL-0008-broken");
        assert!(
            broken.starts_with("SL-0008-broken  unknown (two checkouts in ")
                && broken.ends_with(
                    "override the input \"lib\")  waits: nobody  next: rerun swl status"
                ),
            "{out}"
        );
        for kept in [
            "SL-0002-dirty",
            "SL-0003-untracked",
            "SL-0004-unpushed",
            "SL-0006-pushed",
            "SL-0007-empty",
            "SL-0008-broken",
        ] {
            assert!(
                !ws_line(&out, kept).contains("  removable  "),
                "{kept} is kept\n{out}"
            );
        }
        assert!(
            ws_line(&out, "SL-0005-ignored").contains("  removable  "),
            "{out}"
        );
        assert!(
            ws_line(&out, "SL-0007-empty").contains("no change (no checkouts)"),
            "{out}"
        );
    }
    let out = stdout(&f.swl(&f.root, &["ls"]));
    assert!(
        out.ends_with("no open MR on the forge that no workspace holds"),
        "{out}"
    );
}

/// The lines of the workspace `name`'s MRs as printed: their padding and
/// continuation indents kept.
fn raw_ws_mr_lines<'a>(out: &'a str, name: &str) -> Vec<&'a str> {
    out.lines()
        .skip_while(|l| !l.starts_with(&format!("  {name}  ")))
        .skip(1)
        .take_while(|l| l.starts_with("    "))
        .collect()
}

#[test]
fn ls_width_wraps_the_mr_titles_under_their_column() {
    let f = Forge::new("ls-width");
    workspace_with_a_common_mr(&f);
    f.api.set_pr("zwanenzang", 3, "open", "zw-only", SHA, None);
    let title = "Wrap long MR titles under their title column";
    f.api.set_pr_title("swan-lake-common", 11, title);
    f.api.set_pr_title("zwanenzang", 3, title);

    // Piped, without --width: one line per MR, as before.
    let out = stdout(&f.swl(&f.root, &["ls"]));
    assert_eq!(
        ws_mr_lines(&out, "SL-0010-x"),
        [mr_line(
            "swan-lake-common",
            11,
            &format!("open  other-x  {title}")
        )],
        "{out}"
    );
    assert_eq!(
        forge_lines(&out)[1],
        mr_line("zwanenzang", 3, &format!("open  zw-only  {title}")),
        "{out}"
    );

    // --width 60: each title wraps under its column (one column left
    // free), the URL after its last line; each listing's columns as
    // without it. The workspace's title starts at 40, the forge's at 33.
    let out = stdout(&f.swl(&f.root, &["ls", "--width", "60"]));
    assert_eq!(
        raw_ws_mr_lines(&out, "SL-0010-x"),
        [
            "    swan-lake-common#11  open  other-x  Wrap long MR titles".to_string(),
            format!("{}under their title", " ".repeat(40)),
            format!(
                "{}column  {}",
                " ".repeat(40),
                mr_url("swan-lake-common", 11)
            ),
        ],
        "{out}"
    );
    let forge: Vec<&str> = forge_section(&out).lines().collect();
    assert_eq!(
        forge,
        [
            "  zw-only".to_string(),
            "    zwanenzang#3  open  zw-only  Wrap long MR titles under".to_string(),
            format!(
                "{}their title column  {}",
                " ".repeat(33),
                mr_url("zwanenzang", 3)
            ),
            "    only shared-repo MRs: no consumer MR to swl start --from".to_string(),
        ],
        "{out}"
    );
}

#[test]
fn ls_groups_the_open_mrs_no_workspace_holds_by_ticket_or_branch() {
    let f = Forge::new("ls-forge");
    f.api.make_private("swan-lake");
    let keys = f.login().display().to_string();
    // Held: its checkouts are on the branches of swan-lake#4 and
    // swan-lake-common#11.
    workspace_with_a_common_mr(&f);
    let pr = |repo: &str, n: u64, state: &str, branch: &str| {
        let merged = (state == "merged").then_some(SHA);
        f.api.set_pr(repo, n, state, branch, SHA, merged);
    };
    pr("swan-lake", 4, "open", "sl-0010-x");
    pr("swan-lake", 5, "draft", "sl-0042-a");
    pr("swan-lake-common", 7, "open", "SL-42-b");
    pr("swan-lake", 6, "open", "feature-x");
    pr("zwanenzang", 2, "open", "feature-x");
    pr("zwanenzang", 3, "open", "zw-only");
    pr("swan-lake-common", 9, "open", "common-only");
    pr("swan-lake", 12, "merged", "sl-0050-done");
    pr("swan-lake", 13, "closed", "sl-0051-dropped");

    let ls = f.swl_env(&f.root, &["ls"], &[("SWL_FJ_KEYS", &keys)]);
    assert!(!support::text(&ls).contains(support::TOKEN));
    let out = stdout(&ls);
    // The workspace's own: common's MR.
    assert_eq!(
        ws_mr_lines(&out, "SL-0010-x"),
        [mr_line("swan-lake-common", 11, "open  other-x  t")],
        "{out}"
    );
    assert_eq!(
        forge_lines(&out),
        [
            "SL-0042".to_string(),
            mr_line("swan-lake", 5, "open (draft)  sl-0042-a  WIP: t"),
            mr_line("swan-lake-common", 7, "open  SL-42-b  t"),
            "swl start --from swan-lake#5".to_string(),
            "common-only".to_string(),
            mr_line("swan-lake-common", 9, "open  common-only  t"),
            "swl start --from swan-lake-common#9 (only shared-repo MRs: common alone, as the \
             consumer)"
                .to_string(),
            "feature-x".to_string(),
            mr_line("swan-lake", 6, "open  feature-x  t"),
            mr_line("zwanenzang", 2, "open  feature-x  t"),
            "swl start --from swan-lake#6".to_string(),
            "zw-only".to_string(),
            mr_line("zwanenzang", 3, "open  zw-only  t"),
            "only shared-repo MRs: no consumer MR to swl start --from".to_string(),
        ],
        "{out}"
    );
    // The private consumer's MRs need fj's login.
    assert!(
        f.authed_requests("swan-lake")
            .iter()
            .any(|p| p.contains("/pulls?state=open")),
        "{out}"
    );
    let anon = stdout(&f.swl(&f.root, &["ls"]));
    let lines = forge_lines(&anon);
    assert!(
        lines.iter().any(
            |l| l.starts_with("swan-lake: not read (not readable anonymously, and no fj login")
        ),
        "{anon}"
    );
    assert!(!lines.iter().any(|l| l.starts_with("swan-lake#")), "{anon}");

    // A repo that answers another error than a 404: not read, with why; the
    // other repos list.
    f.api.fail_reads("zwanenzang", 500);
    let out = stdout(&f.swl_env(&f.root, &["ls"], &[("SWL_FJ_KEYS", &keys)]));
    let lines = forge_lines(&out);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("zwanenzang: not read (") && l.contains("500")),
        "{out}"
    );
    assert!(!lines.iter().any(|l| l.starts_with("zwanenzang#")), "{out}");
    assert!(
        lines.contains(&mr_line("swan-lake", 6, "open  feature-x  t")),
        "{out}"
    );

    // --no-fetch: the workspaces only, and no request to the forge.
    f.api.requests.lock().unwrap().clear();
    let out = stdout(&f.swl_env(&f.root, &["ls", "--no-fetch"], &[("SWL_FJ_KEYS", &keys)]));
    assert_eq!(
        ws_line(&out, "SL-0010-x"),
        "SL-0010-x  local  waits: anyone  next: swl publish swan-lake",
        "{out}"
    );
    assert!(
        out.ends_with("--no-fetch: the forge is not read: its open MRs are not listed"),
        "{out}"
    );
    assert!(!out.contains("open on the forge"), "{out}");
    let seen: Vec<String> = f
        .api
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.path.clone())
        .collect();
    assert!(seen.is_empty(), "forge requests with --no-fetch: {seen:?}");
}

#[test]
fn ls_lines_of_published_workspaces_online_and_offline() {
    let f = Forge::new("ls-published");
    f.add_consumer("nixos-config");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0020-pushed", "swan-lake"]));
    stdout(&f.swl(&work, &["start", "SL-0021-ci", "swan-lake"]));
    stdout(&f.swl(
        &work,
        &["start", "SL-0022-two", "swan-lake", "nixos-config"],
    ));
    stdout(&f.swl(&work, &["start", "SL-0023-held", "swan-lake"]));
    let commit = |dir: &std::path::Path, value: &str| {
        fs::write(dir.join("value.txt"), value).unwrap();
        f.git(dir, &["commit", "-qam", value]);
        f.git(dir, &["rev-parse", "HEAD"])
    };
    let open_mr = |repo: &str, n: u64, branch: &str, head: &str| {
        f.git(
            &f.forge_repo(repo),
            &["update-ref", &format!("refs/pull/{n}/head"), head],
        );
        f.api.set_pr(repo, n, "open", branch, head, None);
    };

    // Pushed, no MR.
    let pushed = work.join("SL-0020-pushed/swan-lake");
    commit(&pushed, "p2");
    f.git(&pushed, &["push", "-q", "origin", "sl-0020-pushed"]);

    // An MR with CI green.
    let ci = work.join("SL-0021-ci/swan-lake");
    let head = commit(&ci, "ci2");
    f.git(&ci, &["push", "-q", "origin", "sl-0021-ci"]);
    open_mr("swan-lake", 2, "sl-0021-ci", &head);
    f.api.set_status("swan-lake", &head, "success");

    // Two consumers: swan-lake's MR with CI green; nixos-config's MR merged
    // as rebased elsewhere and its branch deleted, while the local branch
    // was rebased onto a newer master.
    let two = work.join("SL-0022-two");
    let head = commit(&two.join("swan-lake"), "two2");
    f.git(
        &two.join("swan-lake"),
        &["push", "-q", "origin", "sl-0022-two"],
    );
    open_mr("swan-lake", 3, "sl-0022-two", &head);
    f.api.set_status("swan-lake", &head, "success");
    let nixos = two.join("nixos-config");
    let head = commit(&nixos, "n2");
    f.git(&nixos, &["push", "-q", "origin", "sl-0022-two"]);
    open_mr("nixos-config", 1, "sl-0022-two", &head);
    f.commit_file_on_forge("nixos-config", "master", "other.txt", "other");
    f.git(&nixos, &["fetch", "-q", "origin"]);
    f.git(&nixos, &["rebase", "-q", "origin/master"]);
    let merged = f.commit_on_forge("nixos-config", "master", "n2 rebased");
    let forge = f.forge_repo("nixos-config");
    f.git(&forge, &["update-ref", "refs/pull/1/head", &merged]);
    f.git(&forge, &["update-ref", "-d", "refs/heads/sl-0022-two"]);
    f.api.set_pr(
        "nixos-config",
        1,
        "merged",
        "refs/pull/1/head",
        &merged,
        Some(&merged),
    );

    // The consumer detached at its base, the workspace's branch MR open
    // elsewhere: the workspace holds it.
    let held = work.join("SL-0023-held/swan-lake");
    f.git(&held, &["switch", "-q", "--detach", "origin/master"]);
    f.api
        .set_pr("swan-lake", 4, "open", "sl-0023-held", SHA, None);

    let out = stdout(&f.swl(&f.root, &["ls"]));
    assert_eq!(
        ws_line(&out, "SL-0020-pushed"),
        "SL-0020-pushed  pushed  waits: anyone  next: swl publish swan-lake",
        "{out}"
    );
    assert_eq!(
        ws_line(&out, "SL-0021-ci"),
        "SL-0021-ci  CI green  waits: owner  next: merge swan-lake#2",
        "{out}"
    );
    // Below each workspace, its open MRs; those that wait for the owner
    // marked so. Not one that is merged.
    assert!(ws_mr_lines(&out, "SL-0020-pushed").is_empty(), "{out}");
    assert_eq!(
        ws_mr_lines(&out, "SL-0021-ci"),
        [mr_line("swan-lake", 2, "open  sl-0021-ci  t  waits: owner")],
        "{out}"
    );
    assert_eq!(
        ws_mr_lines(&out, "SL-0022-two"),
        [mr_line(
            "swan-lake",
            3,
            "open  sl-0022-two  t  waits: owner"
        )],
        "{out}"
    );
    assert_eq!(
        ws_line(&out, "SL-0022-two"),
        "SL-0022-two  CI green  waits: owner  next: merge swan-lake#3 (+ nixos-config: merged)",
        "{out}"
    );
    assert_eq!(
        ws_line(&out, "SL-0023-held"),
        "SL-0023-held  removable  not a change (detached at origin/master)  waits: anyone  next: \
         git -C swan-lake switch sl-0023-held",
        "{out}"
    );
    // The workspace's branch MR is listed under it, not in the forge's
    // section.
    assert_eq!(
        ws_mr_lines(&out, "SL-0023-held"),
        [mr_line("swan-lake", 4, "open  sl-0023-held  t")],
        "{out}"
    );
    assert!(
        out.ends_with("no open MR on the forge that no workspace holds"),
        "{out}"
    );
    let status = stdout(&f.swl(
        &f.root,
        &["status", "--workspace", &two.display().to_string()],
    ));
    assert!(
        status.contains("remove the workspace (nixos-config#1 of sl-0022-two is merged)"),
        "{status}"
    );

    // Offline: what needs the forge is not claimed.
    let out = stdout(&f.swl(&f.root, &["ls", "--no-fetch"]));
    let rerun =
        "pushed  waits: anyone  next: rerun without --no-fetch (it does not look up the MR)";
    assert_eq!(
        ws_line(&out, "SL-0020-pushed"),
        format!("SL-0020-pushed  {rerun}"),
        "{out}"
    );
    assert_eq!(
        ws_line(&out, "SL-0021-ci"),
        format!("SL-0021-ci  {rerun}"),
        "{out}"
    );
    assert_eq!(
        ws_line(&out, "SL-0022-two"),
        "SL-0022-two  local  waits: anyone  next: swl publish nixos-config (unless sl-0022-two's \
         MR merged: --no-fetch does not look it up) (+ swan-lake: pushed)",
        "{out}"
    );
    let status = stdout(&f.swl(
        &f.root,
        &[
            "status",
            "--workspace",
            &two.display().to_string(),
            "--no-fetch",
        ],
    ));
    assert!(
        status.contains(
            "next: swl publish nixos-config (unless sl-0022-two's MR merged: --no-fetch does not \
             look it up)"
        ),
        "{status}"
    );

    // With colour, each workspace's name is a link to its directory, then
    // `[tab]`; the columns stay aligned: each line is as without colour,
    // `[tab]` after each name and the padding the same.
    let names = [
        "SL-0020-pushed",
        "SL-0021-ci",
        "SL-0022-two",
        "SL-0023-held",
    ];
    let always = stdout(&f.swl(&f.root, &["--color", "always", "ls", "--no-fetch"]));
    for name in names {
        assert!(
            always.contains(&workspace_link(&work.join(name), name)),
            "{always:?}"
        );
    }
    let mut visible = visible_text(&always);
    for name in names {
        visible = visible.replace(&format!("  {name} [tab]"), &format!("  {name}"));
    }
    assert_eq!(visible, out);
}

#[test]
fn ls_no_fetch_follow_settles_on_rows_unknown_as_the_forge_is_not_read() {
    let f = Forge::new("ls-no-fetch-follow");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0030-x", "swan-lake", "swan-lake-common@lib"],
    ));
    // Both pushed.
    let ws = work.join("SL-0030-x");
    for checkout in ["swan-lake-common@lib", "swan-lake"] {
        let dir = ws.join(checkout);
        fs::write(dir.join("value.txt"), "x2").unwrap();
        f.git(&dir, &["commit", "-qam", "change"]);
        f.git(&dir, &["push", "-q", "origin", "sl-0030-x"]);
    }
    // `ls --no-fetch` does not look up common's MR: no later look does, so
    // its row waits for anyone, and the run settles at once.
    let out = f.swl(
        &f.root,
        &[
            "ls",
            "--no-fetch",
            "-f",
            "--interval",
            "1",
            "--timeout",
            "10",
        ],
    );
    let log = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(log.contains(", settled:\n"), "{log}");
    assert_eq!(out.status.code(), Some(4), "{}", text(&out));
}

#[test]
fn ls_shows_a_running_experiments_common_mr_as_an_experiment() {
    let f = Forge::new("ls-experiment");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    // A workspace of common alone holds common#1; common#3 and the plain
    // common#4 are in none.
    stdout(&f.swl(&work, &["start", "SL-0108-exp", "swan-lake-common"]));
    let common = work.join("SL-0108-exp/swan-lake-common");
    fs::write(common.join("value.txt"), "c2").unwrap();
    f.git(&common, &["commit", "-qam", "c2"]);
    f.git(&common, &["push", "-q", "origin", "sl-0108-exp"]);
    let c2 = f.git(&common, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &c2],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", "sl-0108-exp", &c2, None);
    f.api
        .set_pr("swan-lake-common", 3, "open", "sl-0109-y", SHA, None);
    f.api
        .set_pr("swan-lake-common", 4, "open", "plain-x", SHA, None);
    f.lock_experiment("swan-lake", "common-next", Some("sl-0108-exp"));
    f.lock_experiment("swan-lake", "common-next-y", Some("sl-0109-y"));

    let out = stdout(&f.swl_env(&f.root, &["ls"], &[("SWL_FJ_KEYS", &keys)]));
    assert_eq!(
        ws_line(&out, "SL-0108-exp"),
        "SL-0108-exp  experiment (common-next of swan-lake)  waits: owner  next: mark it ready \
         and merge it, or swl experiment abandon",
        "{out}"
    );
    // Its MR waits for the owner: marked so without colour.
    assert_eq!(
        ws_mr_lines(&out, "SL-0108-exp"),
        [mr_line(
            "swan-lake-common",
            1,
            "open  sl-0108-exp  t  waits: owner"
        )],
        "{out}"
    );
    let lines = forge_lines(&out);
    assert!(
        lines.contains(&format!(
            "swan-lake-common#3 (experiment common-next-y of swan-lake)  open  sl-0109-y  t  {}",
            mr_url("swan-lake-common", 3)
        )),
        "{out}"
    );
    assert!(
        lines.contains(&mr_line("swan-lake-common", 4, "open  plain-x  t")),
        "{out}"
    );

    // Without colour, piped or --color never: no escape bytes at all.
    let never = f.swl_env(
        &f.root,
        &["--color", "never", "ls"],
        &[("SWL_FJ_KEYS", &keys)],
    );
    assert_eq!(stdout(&never), out);
    for o in [&never.stdout, &never.stderr] {
        assert!(!o.contains(&0x1b), "{}", support::text(&never));
    }
    // With colour: each reference an OSC 8 link to its page, no URL shown,
    // the owner's MR in the owner's colour instead of marked; the columns
    // as wide as without colour.
    let always = stdout(&f.swl_env(
        &f.root,
        &["--color", "always", "ls"],
        &[("SWL_FJ_KEYS", &keys)],
    ));
    let link = |n: u64| link("swan-lake-common", n);
    for n in [1, 3, 4] {
        assert!(always.contains(&link(n)), "{always:?}");
    }
    let visible = visible_text(&always);
    assert!(!visible.contains("https://"), "{visible}");
    assert!(
        visible
            .lines()
            .any(|l| l == "    swan-lake-common#1  open  sl-0108-exp  t"),
        "{visible}"
    );
    let owner_line = always
        .lines()
        .find(|l| l.contains(&link(1)))
        .unwrap_or_default();
    assert!(owner_line.contains("\x1b[1m\x1b[35m"), "{owner_line:?}");
    let plain_columns: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("plain-x") || l.contains("sl-0109-y"))
        .map(|l| l.split("  https://").next().unwrap_or(l))
        .collect();
    let colour_columns: Vec<String> = visible
        .lines()
        .filter(|l| l.contains("plain-x") || l.contains("sl-0109-y"))
        .map(str::to_string)
        .collect();
    assert_eq!(colour_columns, plain_columns, "{always:?}");
}

#[test]
fn ls_says_when_a_consumer_base_locks_common_next_behind_common() {
    let f = Forge::new("ls-next");
    const HEADING: &str = "experiments behind common, at the consumers' bases:";
    let out = stdout(&f.swl(&f.root, &["ls"]));
    assert!(!out.contains(HEADING), "{out}");
    let e1 = f.lock_common_next();
    let c3 = f.bump_common(&["c2", "c3"]);
    let short = |r: &str| r[..7].to_string();
    let line = format!(
        "  swan-lake origin/master: common-next locked {} is behind lib locked {} by 2",
        short(&e1),
        short(&c3)
    );
    let section = format!("\n\n{HEADING}\n{line}\n\n");
    // Not fetched yet: --no-fetch reads the refs already known.
    let out = stdout(&f.swl(&f.root, &["ls", "--no-fetch"]));
    assert!(!out.contains(HEADING), "{out}");
    let out = stdout(&f.swl(&f.root, &["ls"]));
    assert!(out.contains(&section), "{out}");
    assert!(
        out.ends_with("no open MR on the forge that no workspace holds"),
        "{out}"
    );
    let out = stdout(&f.swl(&f.root, &["ls", "--no-fetch"]));
    assert!(out.contains(&section), "{out}");

    // A repo that cannot be read is a line of its own; the others are read.
    let zw = f.source("zwanenzang");
    f.git(&zw, &["update-ref", "-d", "refs/remotes/origin/master"]);
    let out = stdout(&f.swl(&f.root, &["ls", "--no-fetch"]));
    let unknown = format!(
        "  zwanenzang: unknown (origin/master is not known in {})",
        zw.display()
    );
    assert!(
        out.contains(&format!("\n\n{HEADING}\n{line}\n{unknown}\n\n")),
        "{out}"
    );
    // So is one whose base names no remote of its source.
    f.git(&zw, &["remote", "rename", "origin", "elsewhere"]);
    let out = stdout(&f.swl(&f.root, &["ls", "--no-fetch"]));
    let unknown = format!(
        "  zwanenzang: unknown (its base origin/master names no remote of {})",
        zw.display()
    );
    assert!(
        out.contains(&format!("\n\n{HEADING}\n{line}\n{unknown}\n\n")),
        "{out}"
    );
    f.git(&zw, &["remote", "rename", "elsewhere", "origin"]);

    // Common-next merges common and is relocked: silent.
    let next = f.clone_elsewhere("swan-lake-common", "next-merge");
    f.git(&next, &["checkout", "-q", "next"]);
    f.git(
        &next,
        &["merge", "-q", "--no-edit", "-X", "ours", "origin/master"],
    );
    f.git(&next, &["push", "-q", "origin", "next"]);
    let seed = f.clone_elsewhere("swan-lake", "relock-next");
    f.lock(&seed);
    f.git(&seed, &["commit", "-qam", "relock common-next"]);
    f.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
    let out = stdout(&f.swl(&f.root, &["ls"]));
    assert!(!out.contains(HEADING), "{out}");
}

#[test]
fn ls_says_when_a_locked_rev_is_not_in_common_s_source() {
    let f = Forge::new("ls-next-missing");
    let e1 = f.lock_common_next();
    // The forge forgets the experiment before the source fetched it.
    let forge_common = f.forge_repo("swan-lake-common");
    f.git(&forge_common, &["update-ref", "-d", "refs/heads/next"]);
    let lib = f.git(&forge_common, &["rev-parse", "master"]);
    let out = stdout(&f.swl(&f.root, &["ls"]));
    let short = |r: &str| r[..7].to_string();
    let line = format!(
        "  swan-lake origin/master: common-next locked {} against lib locked {}: unknown ({} is \
         not in the local repo)",
        short(&e1),
        short(&lib),
        short(&e1)
    );
    assert!(
        out.contains(&format!(
            "\n\nexperiments behind common, at the consumers' bases:\n{line}\n\n"
        )),
        "{out}"
    );
}

/// The consumer with an experiment input of common by a label,
/// `common-next-disko`, and `common-next-x` that follows it, besides `lib`.
const LABEL_FLAKE: &str = r#"{
  inputs.lib.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=master";
  inputs.common-next-disko.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=next";
  inputs.common-next-x.follows = "common-next-disko";
  outputs = { self, lib, ... }: {
    value = builtins.readFile ./value.txt + "+" + lib.value;
  };
}
"#;

#[test]
fn ls_names_the_labelled_experiment_inputs_of_one_lock_node_together() {
    let f = Forge::new("ls-next-label");
    let e1 = f.lock_common_next_with(LABEL_FLAKE);
    let c2 = f.bump_common(&["c2"]);
    let out = stdout(&f.swl(&f.root, &["ls"]));
    let line = format!(
        "  swan-lake origin/master: common-next-disko, common-next-x locked {} is behind lib \
         locked {} by 1",
        &e1[..7],
        &c2[..7]
    );
    assert!(
        out.contains(&format!(
            "\n\nexperiments behind common, at the consumers' bases:\n{line}\n\n"
        )),
        "{out}"
    );
}

/// Workspaces `SL-003N-ws` with an open MR `swan-lake#N` of their pushed
/// consumer branch, N from 1 to `n`.
fn workspaces_with_open_mrs(f: &Forge, n: u64) -> Vec<String> {
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    (1..=n)
        .map(|i| {
            let name = format!("SL-003{i}-ws");
            stdout(&f.swl(&work, &["start", &name, "swan-lake"]));
            let consumer = work.join(&name).join("swan-lake");
            fs::write(consumer.join("value.txt"), format!("v{i}")).unwrap();
            f.git(&consumer, &["commit", "-qam", "v"]);
            let branch = name.to_lowercase();
            f.git(&consumer, &["push", "-q", "origin", &branch]);
            let head = f.git(&consumer, &["rev-parse", "HEAD"]);
            f.git(
                &f.forge_repo("swan-lake"),
                &["update-ref", &format!("refs/pull/{i}/head"), &head],
            );
            f.api.set_pr("swan-lake", i, "open", &branch, &head, None);
            name
        })
        .collect()
}

#[test]
fn ls_prints_the_workspaces_sorted_whichever_is_read_first() {
    let f = Forge::new("ls-order");
    let names = workspaces_with_open_mrs(&f, 4);
    let quick = f.swl(&f.root, &["ls"]);
    // The first workspace's MR answers slowest, the last's quickest: read
    // side by side, they finish in reverse.
    let delay = |i: u64| std::time::Duration::from_millis(400 * (5 - i));
    for i in 1..=4 {
        f.api
            .delay(&format!("repos/binarin/swan-lake/pulls/{i}"), delay(i));
    }
    let slow = f.swl(&f.root, &["ls"]);
    assert_eq!(stdout(&slow), stdout(&quick));
    assert_eq!(
        String::from_utf8_lossy(&slow.stderr),
        String::from_utf8_lossy(&quick.stderr)
    );
    let out = stdout(&slow);
    let at: Vec<usize> = names
        .iter()
        .map(|n| out.find(&format!("  {n}  ")).expect(n))
        .collect();
    assert!(at.is_sorted(), "{out}");
    assert!(ws_line(&out, "SL-0031-ws").contains("CI pending"), "{out}");
    // Not one after another: a delayed request came while another was
    // being answered.
    let delayed = f.api.delayed.lock().unwrap().clone();
    assert_eq!(delayed.len(), 4, "{delayed:?}");
    let overlap = delayed.iter().any(|(p, came, delay)| {
        delayed
            .iter()
            .any(|(q, other, _)| p != q && came <= other && *other < *came + *delay)
    });
    assert!(overlap, "{delayed:?}");
}

/// A forge API that accepts connections and never answers: its base.
fn silent_api() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://127.0.0.1:{}/api/v1",
        listener.local_addr().unwrap().port()
    );
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });
    base
}

#[test]
fn ls_with_a_forge_that_does_not_answer_lists_every_workspace_soon() {
    let f = Forge::new("ls-silent");
    let names = workspaces_with_open_mrs(&f, 3);
    let api = silent_api();
    let started = std::time::Instant::now();
    let out = f.swl_env(&f.root, &["ls"], &[("SWL_FORGE_API", &api)]);
    let took = started.elapsed();
    let text = support::text(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        took < std::time::Duration::from_secs(15),
        "took {took:?}\n{text}"
    );
    let out_s = stdout(&out);
    for n in &names {
        let line = ws_line(&out_s, n);
        assert!(
            line.contains("unknown (") && line.contains("forge API unreachable"),
            "{line}\n{text}"
        );
    }
    assert!(
        forge_lines(&out_s)
            .iter()
            .any(|l| l.starts_with("swan-lake: not read (forge API unreachable")),
        "{text}"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        err.lines().last(),
        Some("swl ls: forge unreachable: try swl ls --no-fetch"),
        "{text}"
    );
}

#[test]
fn ls_reads_on_from_a_forge_that_answered_when_one_request_stalls() {
    let f = Forge::new("ls-one-stall");
    let names = workspaces_with_open_mrs(&f, 3);
    // Longer than a transfer may stall: curl gives that one up.
    f.api.delay(
        "repos/binarin/swan-lake/pulls/2",
        std::time::Duration::from_secs(8),
    );
    let out = f.swl(&f.root, &["ls"]);
    let text = support::text(&out);
    assert!(out.status.success(), "{text}");
    let out_s = stdout(&out);
    let stalled = ws_line(&out_s, &names[1]);
    assert!(
        stalled.contains("unknown (") && stalled.contains("forge API unreachable"),
        "{text}"
    );
    for n in [&names[0], &names[2]] {
        assert!(ws_line(&out_s, n).contains("CI pending"), "{text}");
    }
    // The forge's open MRs are read too.
    assert!(
        out_s.contains("\nno open MR on the forge that no workspace holds"),
        "{text}"
    );
    assert!(!text.contains("try swl ls --no-fetch"), "{text}");
}

#[test]
fn ls_local_lists_the_checkouts_from_local_git_only() {
    let f = Forge::new("ls-only-local");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0041-clean", "swan-lake"]));
    stdout(&f.swl(
        &work,
        &["start", "SL-0042-work", "swan-lake", "swan-lake-common@lib"],
    ));
    stdout(&f.swl(&work, &["start", "SL-0043-detached", "swan-lake"]));
    stdout(&f.swl(
        &work,
        &["start", "SL-0044-two", "swan-lake", "swan-lake-common@lib"],
    ));
    let consumer = work.join("SL-0042-work/swan-lake");
    fs::write(consumer.join("value.txt"), "c2").unwrap();
    f.git(&consumer, &["commit", "-qam", "c2"]);
    fs::write(consumer.join("value.txt"), "c3").unwrap();
    let shared = work.join("SL-0042-work/swan-lake-common@lib");
    for v in ["l2", "l3"] {
        fs::write(shared.join("value.txt"), v).unwrap();
        f.git(&shared, &["commit", "-qam", v]);
    }
    f.git(
        &work.join("SL-0043-detached/swan-lake"),
        &["switch", "-q", "--detach"],
    );
    f.api.requests.lock().unwrap().clear();

    for flag in ["--local", "-l"] {
        let out = f.swl_env(&f.root, &["ls", flag], &[("SWL_LOG", "debug")]);
        let text = support::text(&out);
        let out_s = stdout(&out);
        assert!(
            out_s.starts_with(&format!("workspaces in {}:\n", work.display())),
            "{text}"
        );
        assert_eq!(
            ws_line(&out_s, "SL-0041-clean"),
            "SL-0041-clean  swan-lake sl-0041-clean",
            "{text}"
        );
        assert_eq!(
            ws_line(&out_s, "SL-0042-work"),
            "SL-0042-work  swan-lake sl-0042-work +1 dirty  swan-lake-common sl-0042-work +2",
            "{text}"
        );
        assert_eq!(
            ws_line(&out_s, "SL-0043-detached"),
            "SL-0043-detached  swan-lake (detached)",
            "{text}"
        );
        // The second checkouts' column is aligned.
        let column = |name: &str| {
            out_s
                .lines()
                .find(|l| l.starts_with(&format!("  {name}  ")))
                .and_then(|l| l.find("  swan-lake-common "))
        };
        assert!(column("SL-0044-two").is_some(), "{text}");
        assert_eq!(column("SL-0044-two"), column("SL-0042-work"), "{text}");
        assert!(!out_s.contains("waits:"), "{text}");
        // No forge, no remote: no curl, no fetch, no ls-remote.
        let err = String::from_utf8_lossy(&out.stderr);
        for remote in ["curl", " fetch ", "ls-remote"] {
            assert!(!err.contains(remote), "{remote}: {err}");
        }
        assert!(f.api.requests.lock().unwrap().is_empty(), "{text}");
    }
    // Without a workspace.
    fs::remove_dir_all(f.root.join("work")).unwrap();
    let out = stdout(&f.swl(&f.root, &["ls", "--local"]));
    assert_eq!(out, format!("no workspaces in {}", work.display()));
}
