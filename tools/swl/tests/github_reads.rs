//! How swl asks GitHub whether a rev is ahead of another, seen through `swl
//! bump --dry-run` on inputs from a fake GitHub: through the compare API, with
//! the token of `SWL_GITHUB_TOKEN` or nix's `access-tokens`, which goes
//! nowhere else.

mod support;

use std::fs;

use support::{Forge, github::FakeGitHub, stdout, text};

/// Common locking the inputs `a` and `b`, both from the GitHub repo
/// `acme/lib`, whose branch `stable` moved on since.
struct World {
    f: Forge,
    gh: FakeGitHub,
    /// `SWL_GITHUB_GIT`: a directory that stands for GitHub.
    git: String,
    old: String,
    new: String,
}

impl World {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        let root = f.root.join("github");
        let repo = root.join("acme/lib.git");
        f.git(
            &f.root,
            &[
                "clone",
                "-q",
                "--bare",
                &f.forge_repo("zwanenzang").display().to_string(),
                &repo.display().to_string(),
            ],
        );
        let old = f.git(&repo, &["rev-parse", "master"]);
        let new = f.git(
            &repo,
            &[
                "commit-tree",
                "master^{tree}",
                "-p",
                "master",
                "-m",
                "newer",
            ],
        );
        f.git(&repo, &["update-ref", "refs/heads/stable", &new]);
        let seed = f.clone_elsewhere("swan-lake-common", "lock-seed");
        let path = seed.join("flake.lock");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        for input in ["a", "b"] {
            lock["nodes"][input] = serde_json::json!({
                "locked": { "type": "github", "owner": "acme", "repo": "lib", "rev": old,
                            "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                            "lastModified": 1 },
                "original": { "type": "github", "owner": "acme", "repo": "lib", "ref": "stable" },
            });
            lock["nodes"]["root"]["inputs"][input] = input.into();
        }
        fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
        f.git(&seed, &["commit", "-qam", "a and b"]);
        f.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
        let git = format!("file://{}", root.display());
        let gh = FakeGitHub::start(root);
        Self {
            f,
            gh,
            git,
            old,
            new,
        }
    }

    /// The report of a dry run and its debug log.
    fn bump(&self, api: &str, env: &[(&str, &str)]) -> (String, String) {
        let mut all = vec![
            ("SWL_GITHUB_API", api),
            ("SWL_GITHUB_GIT", self.git.as_str()),
            ("SWL_LOG", "swl::cmd=debug"),
        ];
        all.extend(env);
        let run = self.f.swl_env(&self.f.root, &["bump", "--dry-run"], &all);
        assert!(run.status.success(), "{}", text(&run));
        (
            stdout(&run),
            String::from_utf8_lossy(&run.stderr).into_owned(),
        )
    }

    /// The report says that both inputs move.
    fn assert_moves(&self, out: &str) {
        for input in ["a", "b"] {
            let moves = format!("{input} {} -> {}", &self.old[..12], &self.new[..12]);
            assert!(out.contains(&moves), "{out}");
        }
    }

    /// The request of the compare API, with `auth`.
    fn compare(&self, auth: &str) -> String {
        format!(
            "GET /repos/acme/lib/compare/{}...{}?per_page=1 {auth}",
            self.old, self.new
        )
    }

    fn github_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.gh.requests.lock().unwrap())
    }
}

#[test]
fn the_compare_api_answers_and_only_it_gets_the_token() {
    let w = World::new("gh-compare");
    let api = w.gh.base();
    let (out, _) = w.bump(&api, &[]);
    w.assert_moves(&out);
    assert!(w.github_requests().iter().all(|r| *r == w.compare("-")));

    let stub_nix = format!(
        "{}access-tokens = github.com=nix-stub-token\n",
        w.f.nix_config
    );
    for (env, token) in [
        (("SWL_GITHUB_TOKEN", "gh-env-token"), "gh-env-token"),
        (("NIX_CONFIG", stub_nix.as_str()), "nix-stub-token"),
    ] {
        let (out, log) = w.bump(&api, &[env]);
        w.assert_moves(&out);
        let asked = w.github_requests();
        assert!(!asked.is_empty(), "{log}");
        let want = w.compare(&format!("token {token}"));
        assert!(asked.iter().all(|r| *r == want), "{asked:?}");
        assert!(!log.contains(token) && !out.contains(token), "{log}{out}");
        assert!(
            !w.f.api
                .seen_auth
                .lock()
                .unwrap()
                .iter()
                .any(|(_, a)| a.as_deref().is_some_and(|a| a.contains(token))),
            "the forge got the GitHub token"
        );
    }
}

#[test]
fn a_github_token_that_github_rejects_leaves_the_inputs() {
    let w = World::new("gh-rejected");
    *w.gh.bad_credentials.lock().unwrap() = true;
    let (out, log) = w.bump(&w.gh.base(), &[("SWL_GITHUB_TOKEN", "gh-expired-token")]);
    for input in ["a", "b"] {
        assert!(
            out.contains(&format!("{input}: not bumped: cannot determine whether")),
            "{out}"
        );
    }
    assert!(out.contains("HTTP 401"), "{out}");
    assert!(out.contains("nothing to bump"), "{out}");
    assert!(!log.contains("gh-expired-token"), "{log}");
}
