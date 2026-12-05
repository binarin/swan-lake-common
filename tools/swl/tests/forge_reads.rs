//! The forge reads of `swl ls` and `swl status` on a disposable forge: each
//! URL asked at most once per run, with fj's token first when there is a
//! login, and anonymously for the rest of the run, after one warning, once
//! the forge rejects it.

mod support;

use std::{collections::BTreeMap, fs, path::PathBuf};

use support::{Forge, Seen, TOKEN, stdout, text};

/// The workspace `SL-0050-x`: the private consumer swan-lake with its MR
/// swan-lake#2, whose `swl.toml` names common's MR swan-lake-common#1 of
/// the checkout of common as `lib`; both pushed and open, CI green. And
/// `SL-0051-merged`, whose consumer's MR merged rebased.
fn published(f: &Forge) -> PathBuf {
    f.api.make_private("swan-lake");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0050-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0050-x");
    for (checkout, repo, n) in [
        ("swan-lake-common@lib", "swan-lake-common", 1),
        ("swan-lake", "swan-lake", 2),
    ] {
        let dir = ws.join(checkout);
        fs::write(dir.join("value.txt"), format!("{repo}-2")).unwrap();
        if repo == "swan-lake" {
            fs::write(
                dir.join("swl.toml"),
                "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
            )
            .unwrap();
            f.git(&dir, &["add", "swl.toml"]);
        }
        f.git(&dir, &["commit", "-qam", "change"]);
        f.git(&dir, &["push", "-q", "origin", "sl-0050-x"]);
        let head = f.git(&dir, &["rev-parse", "HEAD"]);
        f.git(
            &f.forge_repo(repo),
            &["update-ref", &format!("refs/pull/{n}/head"), &head],
        );
        f.api.set_pr(repo, n, "open", "sl-0050-x", &head, None);
        f.api.set_status(repo, &head, "success");
    }
    // SL-0051-merged: its MR swan-lake#3 merged rebased, its branch gone on
    // the forge; what `status` and `ws prune` both look up.
    stdout(&f.swl(&work, &["start", "SL-0051-merged", "swan-lake"]));
    let merged = work.join("SL-0051-merged/swan-lake");
    fs::write(merged.join("value.txt"), "m2").unwrap();
    f.git(&merged, &["commit", "-qam", "m2"]);
    f.git(&merged, &["push", "-q", "origin", "sl-0051-merged"]);
    let head = f.git(&merged, &["rev-parse", "HEAD"]);
    f.api
        .set_pr("swan-lake", 3, "open", "sl-0051-merged", &head, None);
    let rebased = f.commit_on_forge("swan-lake", "master", "m2");
    let forge = f.forge_repo("swan-lake");
    f.git(&forge, &["update-ref", "refs/pull/3/head", &rebased]);
    f.git(&forge, &["update-ref", "-d", "refs/heads/sl-0051-merged"]);
    f.api.set_pr(
        "swan-lake",
        3,
        "merged",
        "refs/pull/3/head",
        &rebased,
        Some(&rebased),
    );
    ws
}

/// The requests of `run`, which it makes with `keys` as fj's login.
fn requests_of(f: &Forge, keys: Option<&str>, args: &[&str]) -> (String, Vec<Seen>) {
    f.api.requests.lock().unwrap().clear();
    let env: Vec<(&str, &str)> = keys.map(|k| ("SWL_FJ_KEYS", k)).into_iter().collect();
    let out = f.swl_env(&f.root, args, &env);
    assert!(out.status.success(), "{}", text(&out));
    (text(&out), f.api.requests.lock().unwrap().clone())
}

/// How often each GET path was asked, by whether it carried a token.
fn counts(seen: &[Seen], authed: bool) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for r in seen.iter().filter(|r| r.auth.is_some() == authed) {
        assert_eq!(r.method, "GET", "{r:?}");
        *counts.entry(r.path.clone()).or_default() += 1;
    }
    counts
}

#[test]
fn ls_and_status_ask_each_url_once_with_the_token_first() {
    let f = Forge::new("reads-once");
    let ws = published(&f);
    let keys = f.login().display().to_string();
    let ws_s = ws.display().to_string();
    for args in [&["ls"][..], &["status", "--workspace", &ws_s]] {
        let (out, seen) = requests_of(&f, Some(&keys), args);
        assert!(!seen.is_empty(), "{out}");
        // The token first, to public and private repos alike: no read
        // goes anonymously.
        assert!(counts(&seen, false).is_empty(), "{seen:#?}\n{out}");
        let authed = counts(&seen, true);
        assert!(
            authed.values().all(|n| *n == 1),
            "{args:?}: {authed:#?}\n{out}"
        );
        assert!(
            seen.iter()
                .all(|r| r.auth.as_deref() == Some(&format!("token {TOKEN}"))),
            "{seen:#?}"
        );
        assert!(
            authed.contains_key("/api/v1/repos/binarin/swan-lake-common/pulls/1"),
            "{authed:#?}"
        );
        assert!(
            authed.contains_key("/api/v1/repos/binarin/swan-lake/pulls/2"),
            "{authed:#?}"
        );
        assert!(!out.contains("unknown ("), "{out}");
    }

    // Without a login, anonymously only, each URL once too.
    let (out, seen) = requests_of(&f, None, &["ls"]);
    assert!(counts(&seen, true).is_empty(), "{seen:#?}");
    assert!(counts(&seen, false).values().all(|n| *n == 1), "{out}");
}

#[test]
fn a_rejected_login_is_one_warning_then_anonymous_reads() {
    let f = Forge::new("reads-rejected");
    let ws = published(&f);
    let bad = f.login_with("bad-keys.json", "wrong-token", None);
    let bad = bad.display().to_string();
    let ws_s = ws.display().to_string();
    for args in [&["ls"][..], &["status", "--workspace", &ws_s]] {
        let (out, seen) = requests_of(&f, Some(&bad), args);
        assert_eq!(
            out.matches(
                "fj login rejected: run fj auth login (HTTP 401); reading the forge \
                         anonymously"
            )
            .count(),
            1,
            "{out}"
        );
        // Each URL at most once with the token and once without.
        let authed = counts(&seen, true);
        let anon = counts(&seen, false);
        assert!(!authed.is_empty(), "{seen:#?}");
        assert!(authed.values().all(|n| *n == 1), "{authed:#?}");
        assert!(anon.values().all(|n| *n == 1), "{anon:#?}");
        // The public common is read anonymously; what the anonymous API
        // cannot see, the private consumer, is unknown.
        assert!(
            anon.contains_key("/api/v1/repos/binarin/swan-lake-common/pulls/1"),
            "{anon:#?}"
        );
        assert!(
            out.contains("unknown (fj login rejected: run fj auth login)"),
            "{out}"
        );
    }
    // In `ls`, whose threads' warnings come in the order of reading one
    // after another, the warning comes first, whichever thread met the
    // rejection.
    for _ in 0..3 {
        let out = f.swl_env(&f.root, &["ls"], &[("SWL_FJ_KEYS", &bad)]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            err.lines().next(),
            Some(
                "swl: warning: fj login rejected: run fj auth login (HTTP 401); reading the \
                 forge anonymously"
            ),
            "{err}"
        );
        assert!(err.lines().count() > 1, "{err}");
    }
    let (out, _) = requests_of(&f, Some(&bad), &["status", "--workspace", &ws_s]);
    let common = out
        .lines()
        .find(|l| l.contains("swan-lake-common@lib  "))
        .unwrap_or_else(|| panic!("no row of common in\n{out}"));
    assert!(common.contains("CI green"), "{out}");
}
