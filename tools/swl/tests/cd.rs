//! `swl cd`: selecting a workspace or checkout, where the result goes, and
//! the fzf picker, driven by a fake `fzf`.

mod support;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use support::{Forge, failed, find_on_path, stdout, text};

/// A forge with two workspaces: `SL-0001-alpha` with swan-lake (on its
/// branch) and swan-lake-common@lib (detached), and `SL-0002-beta`
/// with swan-lake. Returns the workspaces directory.
fn two_workspaces(f: &Forge) -> PathBuf {
    stdout(&f.swl(
        &f.root,
        &[
            "start",
            "SL-0001-alpha",
            "swan-lake",
            "swan-lake-common@lib",
        ],
    ));
    let common = f.root.join("work/SL-0001-alpha/swan-lake-common@lib");
    f.git(&common, &["checkout", "-q", "--detach"]);
    stdout(&f.swl(&f.root, &["start", "SL-0002-beta", "swan-lake"]));
    f.root.join("work")
}

/// `swl cd ARGS` in `dir`, with `SWL_CD_FILE` set to a fresh file when
/// `cd_file`: its stdout, untrimmed, and the file's content.
fn cd(f: &Forge, dir: &Path, args: &[&str], cd_file: bool) -> (String, Option<String>) {
    let file = f.root.join("cd-file");
    fs::write(&file, "").unwrap();
    let mut all = vec!["cd"];
    all.extend_from_slice(args);
    let env: Vec<(&str, &str)> = if cd_file {
        vec![("SWL_CD_FILE", file.to_str().unwrap())]
    } else {
        Vec::new()
    };
    let out = f.swl_env(dir, &all, &env);
    assert!(out.status.success(), "{}", text(&out));
    let out = String::from_utf8(out.stdout).unwrap();
    (out, cd_file.then(|| fs::read_to_string(&file).unwrap()))
}

#[test]
fn cd_selects_workspaces_and_checkouts_from_anywhere() {
    let f = Forge::new("cd-select");
    let work = two_workspaces(&f);
    let alpha = work.join("SL-0001-alpha");
    let elsewhere = f.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    for dir in [
        &elsewhere,
        &alpha.join("swan-lake"),
        &work.join("SL-0002-beta"),
    ] {
        for selector in ["sl-1", "SL-0001-alpha", alpha.to_str().unwrap()] {
            let (out, _) = cd(&f, dir, &[selector], false);
            assert_eq!(out, format!("{}\n", alpha.display()));
        }
        // An exact name, and a unique prefix of one.
        let (out, _) = cd(&f, dir, &["sl-1", "swan-lake"], false);
        assert_eq!(out, format!("{}\n", alpha.join("swan-lake").display()));
        let (out, _) = cd(&f, dir, &["sl-1", "swan-lake-common"], false);
        assert_eq!(
            out,
            format!("{}\n", alpha.join("swan-lake-common@lib").display())
        );
    }
}

#[test]
fn cd_writes_the_cd_file_when_set_and_stdout_otherwise() {
    let f = Forge::new("cd-file");
    let work = two_workspaces(&f);
    let target = work.join("SL-0002-beta/swan-lake");
    let (out, file) = cd(&f, &f.root, &["sl-2", "swan"], true);
    assert_eq!(out, "");
    assert_eq!(file.as_deref(), Some(target.to_str().unwrap()));
    let (out, _) = cd(&f, &f.root, &["sl-2", "swan"], false);
    assert_eq!(out, format!("{}\n", target.display()));
}

#[test]
fn cd_refuses_unknown_and_ambiguous_selectors() {
    let f = Forge::new("cd-refuse");
    let work = two_workspaces(&f);
    let out = f.swl(&f.root, &["cd", "sl-9"]);
    failed(&out, 2, "no workspace \"sl-9\"");
    // Two workspaces of one ticket.
    fs::create_dir(work.join("SL-0001-other")).unwrap();
    let out = f.swl(&f.root, &["cd", "sl-1"]);
    failed(&out, 2, "ambiguous");
    assert!(
        text(&out).contains("SL-0001-alpha") && text(&out).contains("SL-0001-other"),
        "{}",
        text(&out)
    );
    // `swan-lake` is exact; `swan` is a prefix of both checkouts.
    let out = f.swl(&f.root, &["cd", "SL-0001-alpha", "swan"]);
    failed(&out, 2, "checkout \"swan\" is ambiguous");
    assert!(
        text(&out).contains("  swan-lake\n") && text(&out).contains("  swan-lake-common@lib"),
        "{}",
        text(&out)
    );
    let out = f.swl(&f.root, &["cd", "SL-0001-alpha", "nixos"]);
    failed(&out, 2, "no checkout \"nixos\"");
    assert!(out.stdout.is_empty());
}

/// A PATH with a fake `fzf` that saves its stdin to `fzf-input` and then
/// runs `body`, before the forge's fakebin and the base PATH.
fn fake_fzf(f: &Forge, body: &str) -> String {
    let bin = f.root.join("fzfbin");
    fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\ncat > \"{}\"\n{body}\n",
        f.root.join("fzf-input").display()
    );
    fs::write(bin.join("fzf"), script).unwrap();
    fs::set_permissions(bin.join("fzf"), fs::Permissions::from_mode(0o755)).unwrap();
    format!(
        "{}:{}:{}",
        bin.display(),
        f.root.join("fakebin").display(),
        f.base_path
    )
}

#[test]
fn cd_without_arguments_picks_with_fzf() {
    let f = Forge::new("cd-pick");
    let work = two_workspaces(&f);
    let file = f.root.join("cd-file");
    let env = [("SWL_CD_FILE", file.to_str().unwrap())];
    let pick_line = |n: u32| {
        fake_fzf(
            &f,
            &format!("sed -n {n}p \"{}\"", f.root.join("fzf-input").display()),
        )
    };

    let path = pick_line(3);
    fs::write(&file, "").unwrap();
    let out = f.swl_path(&f.root, &["cd"], &path, &env);
    assert_eq!(stdout(&out), "");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        work.join("SL-0001-alpha/swan-lake-common@lib")
            .to_str()
            .unwrap()
    );
    assert_eq!(
        fs::read_to_string(f.root.join("fzf-input")).unwrap(),
        "SL-0001-alpha\n\
         SL-0001-alpha/swan-lake\tsl-0001-alpha\n\
         SL-0001-alpha/swan-lake-common@lib\tdetached\n\
         SL-0002-beta\n\
         SL-0002-beta/swan-lake\tsl-0002-beta\n"
    );
    // A workspace's own line; without SWL_CD_FILE, on stdout.
    let path = pick_line(4);
    let out = f.swl_path(&f.root, &["cd"], &path, &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}\n", work.join("SL-0002-beta").display())
    );

    // Cancelled: Esc (130), or no match (1, nothing printed).
    for body in ["exit 130", "exit 1"] {
        let path = fake_fzf(&f, body);
        fs::write(&file, "").unwrap();
        let out = f.swl_path(&f.root, &["cd"], &path, &env);
        assert_eq!(out.status.code(), Some(130), "{}", text(&out));
        assert!(
            out.stdout.is_empty() && out.stderr.is_empty(),
            "{}",
            text(&out)
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
    }
}

#[test]
fn cd_without_fzf_names_it() {
    let f = Forge::new("cd-no-fzf");
    two_workspaces(&f);
    // Only git on PATH, which the picker needs for the branches.
    let bin = f.root.join("gitonly");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(find_on_path(&f.base_path, "git"), bin.join("git")).unwrap();
    let out = f.swl_path(&f.root, &["cd"], bin.to_str().unwrap(), &[]);
    failed(&out, 2, "swl: fzf is not on PATH");
    assert!(out.stdout.is_empty());
}
