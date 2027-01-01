//! `swl ci override` on a fake forge.

mod support;

use std::{fs, process::Output};

use support::{Forge, TOKEN, failed, stdout, text};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MOVED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LANDING: &str = "CI / common landing (pull_request)";
const BUILD: &str = "CI / build a (pull_request)";

/// swan-lake#7 at [`HEAD`], into a master that requires two patterns.
struct World {
    f: Forge,
}

impl World {
    fn new(name: &str, statuses: &[(&str, &str)]) -> Self {
        let f = Forge::new(name);
        f.api.make_private("swan-lake");
        f.api.set_pr("swan-lake", 7, "open", "topic", HEAD, None);
        f.api.require_checks(
            "swan-lake",
            "master",
            true,
            &[
                "*/ common landing (pull_request)",
                "*/ build * (pull_request)",
            ],
        );
        f.api.set_statuses("swan-lake", HEAD, statuses);
        Self { f }
    }

    /// `user` has added `label` at [`HEAD`].
    fn labeled(&self, user: &str, label: &str) -> Output {
        let event = self.f.root.join("event.json");
        let payload = serde_json::json!({
            "action": "label_updated",
            "number": 7,
            "label": { "name": label },
            "sender": { "login": user },
            "pull_request": {
                "number": 7,
                "user": { "login": "author" },
                "head": { "sha": HEAD },
                "base": { "ref": "master" },
            },
        });
        fs::write(&event, payload.to_string()).unwrap();
        let out = self.f.swl_env(
            &self.f.root,
            &["ci", "override", "--by", "owner", "--by", "second"],
            &[
                ("SWL_FORGE_TOKEN", TOKEN),
                ("SWL_FJ_KEYS", "/none"),
                ("GITHUB_REPOSITORY", "binarin/swan-lake"),
                ("GITHUB_EVENT_PATH", event.to_str().unwrap()),
                ("SWL_LOG", "trace"),
            ],
        );
        assert!(!text(&out).contains(TOKEN));
        assert!(!self.f.api.writes().concat().contains(TOKEN));
        out
    }

    /// The state and description of the newest status of `context`.
    fn status(&self, context: &str) -> (String, String) {
        let path = format!("/api/v1/repos/binarin/swan-lake/commits/{HEAD}/status");
        let body = self.f.api.responses.lock().unwrap()[&path].clone();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let all = v["statuses"].as_array().unwrap();
        let one = all.iter().find(|s| s["context"] == context).unwrap();
        let field = |k: &str| one[k].as_str().unwrap_or("").to_string();
        (field("status"), field("description"))
    }

    /// The bodies of the writes to `path`.
    fn written(&self, method: &str, path: &str) -> Vec<String> {
        let start = format!("{method} /api/v1/repos/binarin/swan-lake/{path} ");
        let writes = self.f.api.writes();
        let bodies = writes.iter().filter_map(|w| w.strip_prefix(&start));
        bodies.map(str::to_string).collect()
    }

    fn overridden(&self) -> usize {
        self.written("POST", &format!("statuses/{HEAD}")).len()
    }

    fn label_removed(&self) -> bool {
        self.written("DELETE", "issues/7/labels/override-checks")
            .len()
            == 1
    }

    /// The one comment; the label is gone.
    fn comment(&self) -> String {
        assert!(self.label_removed());
        let comments = self.written("POST", "issues/7/comments");
        assert_eq!(comments.len(), 1, "{comments:?}");
        let v: serde_json::Value = serde_json::from_str(&comments[0]).unwrap();
        v["body"].as_str().unwrap().to_string()
    }
}

#[test]
fn override_passes_every_failed_check_of_a_required_pattern() {
    let other = "CI / build b (pull_request)";
    let w = World::new(
        "override",
        &[
            (LANDING, "failure"),
            (BUILD, "error"),
            (other, "pending"),
            ("CI / build c (pull_request)", "success"),
            ("lint / lint (pull_request)", "failure"),
        ],
    );
    stdout(&w.labeled("Owner", "override-checks"));
    for context in [LANDING, BUILD] {
        assert_eq!(
            w.status(context),
            ("success".into(), "overridden by Owner".into())
        );
    }
    assert_eq!(w.status(other).0, "pending");
    assert_eq!(w.status("lint / lint (pull_request)").0, "failure");
    assert_eq!(w.overridden(), 2);
    assert_eq!(
        w.comment(),
        format!(
            "Checks of aaaaaaaaaaaa overridden by Owner: `{LANDING}`, `{BUILD}`. \
             Still pending: `{other}`."
        )
    );
}

#[test]
fn override_finds_a_failed_check_past_the_first_page() {
    let names: Vec<String> = (0..60)
        .map(|n| format!("CI / build {n} (pull_request)"))
        .collect();
    let mut statuses: Vec<_> = names.iter().map(|n| (n.as_str(), "success")).collect();
    statuses.push((LANDING, "failure"));
    let w = World::new("override-pages", &statuses);
    stdout(&w.labeled("second", "override-checks"));
    assert_eq!(w.status(LANDING).0, "success");
    assert_eq!(w.overridden(), 1);
}

#[test]
fn override_refuses_other_users_a_moved_head_and_a_closed_mr() {
    let w = World::new("override-user", &[(LANDING, "failure")]);
    failed(&w.labeled("author", "override-checks"), 1, "author may not");
    assert_eq!(w.overridden(), 0);
    assert_eq!(
        w.comment(),
        "Checks not overridden: author may not do that."
    );

    for (name, state, head, why) in [
        ("override-moved", "open", MOVED, "is at bbbbbbbbbbbb now"),
        ("override-closed", "closed", HEAD, "is not open"),
    ] {
        let w = World::new(name, &[(LANDING, "failure")]);
        w.f.api.set_pr("swan-lake", 7, state, "topic", head, None);
        failed(&w.labeled("owner", "override-checks"), 1, why);
        assert_eq!(w.overridden(), 0);
        assert!(w.comment().starts_with("Checks not overridden: "));
    }
}

#[test]
fn override_ignores_another_label() {
    let w = World::new("override-label", &[(LANDING, "failure")]);
    stdout(&w.labeled("owner", "bug"));
    assert!(w.f.api.writes().is_empty());
}

#[test]
fn override_takes_only_the_checks_that_the_target_branch_requires() {
    let w = World::new("override-none", &[(LANDING, "success")]);
    stdout(&w.labeled("owner", "override-checks"));
    assert_eq!(w.overridden(), 0);
    assert_eq!(
        w.comment(),
        "No required check of aaaaaaaaaaaa has failed. \
         Not reported yet: `*/ build * (pull_request)`."
    );

    let w = World::new("override-unprotected", &[(LANDING, "failure")]);
    w.f.api.require_checks("swan-lake", "master", false, &[]);
    stdout(&w.labeled("owner", "override-checks"));
    assert_eq!(w.overridden(), 0);
    w.comment();

    // Checks are required, and none is named: all of them.
    let w = World::new("override-all", &[("lint", "failure")]);
    w.f.api.require_checks("swan-lake", "master", true, &[]);
    stdout(&w.labeled("owner", "override-checks"));
    assert_eq!(w.status("lint").0, "success");
}

#[test]
fn override_goes_on_past_a_failed_request() {
    let w = World::new(
        "override-write",
        &[(LANDING, "failure"), (BUILD, "failure")],
    );
    w.f.api.refuse_writes(&format!("\"context\":\"{LANDING}\""));
    failed(
        &w.labeled("owner", "override-checks"),
        1,
        "could not override",
    );
    assert_eq!(w.status(LANDING).0, "failure");
    assert_eq!(w.status(BUILD).0, "success");
    assert_eq!(
        w.comment(),
        format!(
            "Checks of aaaaaaaaaaaa overridden by owner: `{BUILD}`. \
             Failed to override: `{LANDING}`."
        )
    );

    let w = World::new("override-comment", &[(LANDING, "failure")]);
    w.f.api.refuse_writes("/comments");
    failed(
        &w.labeled("owner", "override-checks"),
        1,
        "could not comment",
    );
    assert_eq!(w.status(LANDING).0, "success");
    assert!(w.label_removed());

    let w = World::new("override-unreadable", &[(LANDING, "failure")]);
    w.f.api.fail_reads("swan-lake", 500);
    failed(&w.labeled("owner", "override-checks"), 2, "HTTP 500");
    assert_eq!(w.overridden(), 0);
    assert!(w.comment().contains("see the log"));
}
