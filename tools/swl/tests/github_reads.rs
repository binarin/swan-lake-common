//! Whether the declared source, a GitHub mirror of common, has a merged
//! change, as `swl status` and `swl ls` ask it: through GitHub's compare API
//! with a token, from `SWL_GITHUB_TOKEN` or nix's `access-tokens`, which
//! goes only to the API; without one, or when GitHub rejects it, one
//! history-only fetch of the declared branch per run.

mod support;

use std::{fs, path::PathBuf};

use support::{Forge, github::FakeGitHub, stdout, text};

const COMMON: &str = "swan-lake-common";

/// The forge with a mirror of common that swan-lake declares `lib` from, as
/// the GitHub repo `binarin/swan-lake-common` of a fake GitHub; workspaces
/// `SL-0060-a` and `SL-0061-b` of common alone, whose MRs merged, and
/// promoted to `current`, which the mirror has.
struct Mirrored {
    f: Forge,
    gh: FakeGitHub,
    /// `SWL_GITHUB_GIT`: the mirror's parent directories stand for GitHub.
    git: String,
    /// The merged heads, by workspace.
    heads: Vec<(PathBuf, String)>,
}

impl Mirrored {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        let mirror = f.mirror_common();
        let gh_root = f.root.join("mirror");
        std::os::unix::fs::symlink(&mirror, gh_root.join("binarin/swan-lake-common.git")).unwrap();
        let gh = FakeGitHub::start(gh_root.clone());
        let work = f.root.join("work");
        fs::create_dir_all(&work).unwrap();
        let mut heads: Vec<(PathBuf, String)> = Vec::new();
        for (n, name) in [(1, "SL-0060-a"), (2, "SL-0061-b")] {
            stdout(&f.swl(&work, &["start", name, COMMON]));
            let dir = work.join(name).join(COMMON);
            let branch = name.to_lowercase();
            if let Some((_, previous)) = heads.last() {
                f.git(&dir, &["reset", "-q", "--hard", previous]);
            }
            fs::write(dir.join("value.txt"), name).unwrap();
            f.git(&dir, &["commit", "-qam", name]);
            f.git(&dir, &["push", "-q", "origin", &branch]);
            let head = f.git(&dir, &["rev-parse", "HEAD"]);
            let forge = f.forge_repo(COMMON);
            f.git(
                &forge,
                &["update-ref", &format!("refs/pull/{n}/head"), &head],
            );
            f.git(&forge, &["update-ref", "refs/heads/master", &head]);
            f.git(&forge, &["update-ref", "refs/heads/current", &head]);
            f.api
                .set_pr(COMMON, n, "merged", &branch, &head, Some(&head));
            heads.push((work.join(name), head));
        }
        f.sync_mirror(&mirror);
        let git = format!("file://{}", gh_root.display());
        Self { f, gh, git, heads }
    }

    /// swl `args` with the fake GitHub, its debug log on stderr, and `env`.
    fn swl(&self, dir: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> (String, String) {
        let base = self.gh.base();
        let mut all = vec![
            ("SWL_GITHUB_API", base.as_str()),
            ("SWL_GITHUB_GIT", self.git.as_str()),
            ("SWL_LOG", "swl::cmd=debug"),
        ];
        all.extend(env);
        let out = self.f.swl_env(dir, args, &all);
        assert!(out.status.success(), "{}", text(&out));
        (
            stdout(&out),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The history-only fetches of the declared branch in a debug log.
    fn history_fetches(log: &str) -> usize {
        log.lines()
            .filter(|l| l.contains(" fetch ") && l.contains("--filter=tree:0"))
            .count()
    }

    fn mirror_url(&self) -> String {
        format!(
            "file://{}/mirror/binarin/swan-lake-common",
            self.f.root.display()
        )
    }

    fn github_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.gh.requests.lock().unwrap())
    }
}

#[test]
fn without_a_github_token_the_declared_branch_is_fetched_once_per_run() {
    let m = Mirrored::new("gh-git-route");
    let (out, log) = m.swl(&m.f.root, &["ls"], &[]);
    for name in ["SL-0060-a", "SL-0061-b"] {
        let line = out
            .lines()
            .find(|l| l.starts_with(&format!("  {name}  ")))
            .unwrap_or_else(|| panic!("no line of {name} in\n{out}"));
        assert!(line.contains("landed"), "{out}\n{log}");
    }
    // Two workspaces ask, one fetch answers both.
    assert_eq!(Mirrored::history_fetches(&log), 1, "{log}");
    assert!(m.github_requests().is_empty());
    let (ws, head) = &m.heads[0];
    let (out, log) = m.swl(ws, &["status"], &[]);
    assert!(
        out.contains(&format!(
            "promotion of {}: in current; {} has it",
            &head[..12],
            m.mirror_url()
        )),
        "{out}"
    );
    assert_eq!(Mirrored::history_fetches(&log), 1, "{log}");
}

#[test]
fn with_a_github_token_the_compare_api_answers_and_only_it_gets_the_token() {
    let m = Mirrored::new("gh-compare");
    let (ws, head) = &m.heads[0];
    let stub_nix = format!(
        "{}access-tokens = github.com=nix-stub-token\n",
        m.f.nix_config
    );
    for (env, token) in [
        (vec![("SWL_GITHUB_TOKEN", "gh-env-token")], "gh-env-token"),
        (vec![("NIX_CONFIG", stub_nix.as_str())], "nix-stub-token"),
    ] {
        let (out, log) = m.swl(ws, &["status"], &env);
        assert!(
            out.contains(&format!(
                "promotion of {}: in current; {} has it",
                &head[..12],
                m.mirror_url()
            )),
            "{out}"
        );
        assert_eq!(
            m.github_requests(),
            [format!(
                "GET /repos/binarin/swan-lake-common/compare/{head}...current?per_page=1 \
                 token {token}"
            )]
        );
        assert_eq!(Mirrored::history_fetches(&log), 0, "{log}");
        assert!(!log.contains(token), "{log}");
        assert!(!out.contains(token), "{out}");
        assert!(
            !m.f.api
                .seen_auth
                .lock()
                .unwrap()
                .iter()
                .any(|(_, a)| a.as_deref().is_some_and(|a| a.contains(token))),
            "the forge got the GitHub token"
        );
    }

    // nix's token is not sent to an API that is not GitHub's: the fetch
    // answers instead.
    let out = m.f.swl_env(
        ws,
        &["status"],
        &[
            ("SWL_GITHUB_API", "http://192.0.2.1:9"),
            ("SWL_GITHUB_GIT", &m.git),
            ("SWL_LOG", "swl::cmd=debug"),
            ("NIX_CONFIG", &stub_nix),
        ],
    );
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stdout(&out).contains("has it"), "{}", text(&out));
    assert_eq!(Mirrored::history_fetches(&log), 1, "{log}");
    assert!(m.github_requests().is_empty());
}

#[test]
fn a_github_token_that_github_rejects_is_one_warning_then_git_answers() {
    let m = Mirrored::new("gh-rejected");
    *m.gh.bad_credentials.lock().unwrap() = true;
    let env = [("SWL_GITHUB_TOKEN", "gh-expired-token")];
    let warning = "swl: warning: GitHub rejected the token (HTTP 401); asking git instead for \
                   the rest of the run";

    let (out, log) = m.swl(&m.f.root, &["ls"], &env);
    for name in ["SL-0060-a", "SL-0061-b"] {
        let line = out
            .lines()
            .find(|l| l.starts_with(&format!("  {name}  ")))
            .unwrap_or_else(|| panic!("no line of {name} in\n{out}"));
        assert!(line.contains("landed"), "{out}\n{log}");
    }
    assert_eq!(log.matches(warning).count(), 1, "{log}");
    assert_eq!(Mirrored::history_fetches(&log), 1, "{log}");
    // The workspaces ask side by side: each may have asked GitHub before
    // the first rejection.
    let asked = m.github_requests();
    assert!((1..=2).contains(&asked.len()), "{asked:#?}");
    assert!(!log.contains("gh-expired-token"), "{log}");

    let (ws, head) = &m.heads[0];
    let (out, log) = m.swl(ws, &["status"], &env);
    assert!(
        out.contains(&format!(
            "promotion of {}: in current; {} has it",
            &head[..12],
            m.mirror_url()
        )),
        "{out}\n{log}"
    );
    assert_eq!(log.matches(warning).count(), 1, "{log}");
    assert_eq!(Mirrored::history_fetches(&log), 1, "{log}");
    assert_eq!(
        m.github_requests(),
        [format!(
            "GET /repos/binarin/swan-lake-common/compare/{head}...current?per_page=1 \
             token gh-expired-token"
        )]
    );
}
