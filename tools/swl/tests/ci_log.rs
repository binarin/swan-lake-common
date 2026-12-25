//! `swl ci log` on a disposable forge: an MR's head, a commit or a run, its
//! runs and jobs, and the failed jobs' logs, read with fj's token (the
//! consumer here is private), which never shows in the output.

mod support;

use support::{Forge, TOKEN, failed, mr_run, stdout, text};

const HEAD: &str = "1111111111111111111111111111111111111111";

/// A log of `n` lines, `line <i>`, with `extra` lines put at their line
/// numbers.
fn log(n: usize, extra: &[(usize, &str)]) -> String {
    let mut lines: Vec<String> = (1..=n).map(|i| format!("line {i}")).collect();
    for (at, text) in extra {
        lines[at - 1] = text.to_string();
    }
    lines.join("\n") + "\n"
}

/// The private swan-lake's MR #2 at [`HEAD`]: its run 11 of check.yaml
/// failed in the matrix job `t:swl (...)` (job 102), the other job green;
/// run 12 of pr.yaml green. Each job has its log.
fn failing_mr(f: &Forge) {
    f.api.make_private("swan-lake");
    f.api
        .set_pr("swan-lake", 2, "open", "sl-0050-x", HEAD, None);
    let mut check = mr_run(11, "check.yaml", "failure", 2, HEAD);
    check["html_url"] = "https://forge.example/binarin/swan-lake/actions/runs/7".into();
    f.api.add_run("swan-lake", check);
    f.api
        .add_run("swan-lake", mr_run(12, "pr.yaml", "success", 2, HEAD));
    let jobs = [
        (
            11,
            serde_json::json!([
                { "id": 101, "run_id": 11, "name": "nix flake check", "status": "success", "attempt": 1 },
                { "id": 100, "run_id": 11, "name": "t:swl (map[label:t:swl name:test-swl])", "status": "failure", "attempt": 1 },
                { "id": 102, "run_id": 11, "name": "t:swl (map[label:t:swl name:test-swl])", "status": "failure", "attempt": 2 },
            ]),
        ),
        (
            12,
            serde_json::json!([
                { "id": 103, "run_id": 12, "name": "swl check", "status": "success", "attempt": 1 },
            ]),
        ),
    ];
    let mut responses = f.api.responses.lock().unwrap();
    for (run, list) in jobs {
        responses.insert(
            format!("/api/v1/repos/binarin/swan-lake/actions/runs/{run}/jobs"),
            list.to_string(),
        );
    }
    let logs = [
        (101, log(5, &[(5, "flake check ok")])),
        (100, log(5, &[(5, "first attempt failed")])),
        (
            102,
            log(
                100,
                &[
                    (3, "thread 'a_test' panicked at src/a.rs:1:2:"),
                    (90, "test result: FAILED. 1 passed; 1 failed"),
                ],
            ),
        ),
        (103, log(3, &[])),
    ];
    for (job, text) in logs {
        responses.insert(
            format!("/api/v1/repos/binarin/swan-lake/actions/jobs/{job}/logs"),
            text,
        );
    }
}

#[test]
fn an_mrs_head_lists_its_runs_and_prints_the_failed_jobs_trimmed_logs_with_the_token() {
    let f = Forge::new("ci-log-mr");
    failing_mr(&f);
    let keys = f.login().display().to_string();
    let env = [("SWL_FJ_KEYS", keys.as_str())];
    let out = f.swl_env(&f.root, &["ci", "log", "swan-lake#2"], &env);
    let all = text(&out);
    let out = stdout(&out);
    assert!(
        out.starts_with(
            "swan-lake#2 (https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/pulls/2) at \
             111111111111: 2 runs\n\
             run 12 pr.yaml (pull_request #2): success\n  \
             success  swl check  job 103\n\
             run 11 check.yaml (pull_request #2): failure  \
             https://forge.example/binarin/swan-lake/actions/runs/7\n  \
             success  nix flake check  job 101\n  \
             failure  t:swl (map[label:t:swl name:test-swl])  job 102\n\
             swl ci log: job 102 t:swl (map[label:t:swl name:test-swl]) of run 11 check.yaml: \
             failure\n\
             swl ci log: lines 1-40 of 100 left out (--full prints them); the failing lines \
             among them (1):\n\
             3: thread 'a_test' panicked at src/a.rs:1:2:\n\
             swl ci log: lines 41-100:\n\
             line 41\n"
        ),
        "{all}"
    );
    assert!(
        out.contains("\ntest result: FAILED. 1 passed; 1 failed\n"),
        "{all}"
    );
    assert!(out.ends_with("\nline 100"), "{all}");
    // Only the failed job's log, of its latest attempt.
    assert!(!out.contains("flake check ok"), "{all}");
    assert!(!out.contains("first attempt failed"), "{all}");
    assert!(!all.contains(TOKEN), "{all}");
    let seen = f.api.requests.lock().unwrap().clone();
    assert!(!seen.is_empty());
    for r in &seen {
        assert_eq!(r.method, "GET", "{r:?}");
        assert_eq!(r.auth.as_deref(), Some(&*format!("token {TOKEN}")), "{r:?}");
    }
    assert!(
        seen.iter()
            .any(|r| r.path == "/api/v1/repos/binarin/swan-lake/actions/jobs/102/logs"),
        "{seen:#?}"
    );
}

#[test]
fn a_job_named_prints_its_log_whole_with_full() {
    let f = Forge::new("ci-log-job");
    failing_mr(&f);
    let keys = f.login().display().to_string();
    let env = [("SWL_FJ_KEYS", keys.as_str())];
    let swl = |args: &[&str]| f.swl_env(&f.root, args, &env);

    // A green job by a unique part of its name: its log alone.
    let out = stdout(&swl(&["ci", "log", "swan-lake#2", "flake check"]));
    assert_eq!(
        out,
        "swl ci log: job 101 nix flake check of run 11 check.yaml: success\n\
         line 1\nline 2\nline 3\nline 4\nflake check ok"
    );
    // A matrix job by its name without its values; --full: every line.
    let out = stdout(&swl(&["ci", "log", "swan-lake#2", "t:swl", "--full"]));
    assert!(!out.contains("left out"), "{out}");
    assert_eq!(out.lines().count(), 1 + 100, "{out}");
    // By id.
    let out = stdout(&swl(&["ci", "log", "swan-lake#2", "103"]));
    assert!(
        out.starts_with("swl ci log: job 103 swl check of run 12"),
        "{out}"
    );

    failed(
        &swl(&["ci", "log", "swan-lake#2", "check"]),
        2,
        "\"check\" names 2 jobs: swl check (job 103 of run 12), nix flake check (job 101 of \
         run 11); give more of the name, or the job id",
    );
    failed(
        &swl(&["ci", "log", "swan-lake#2", "nothing"]),
        2,
        "swl: no job matches \"nothing\"; `swl ci log swan-lake#2` lists them",
    );
}

#[test]
fn a_commit_or_a_run_is_read_as_an_mrs_head() {
    let f = Forge::new("ci-log-commit");
    failing_mr(&f);
    f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/git/commits/1111111?stat=false&verification=false&files=false"
            .into(),
        serde_json::json!({ "sha": HEAD }).to_string(),
    );
    f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/actions/runs/11".into(),
        mr_run(11, "check.yaml", "failure", 2, HEAD).to_string(),
    );
    let keys = f.login().display().to_string();
    let env = [("SWL_FJ_KEYS", keys.as_str())];
    let swl = |args: &[&str]| f.swl_env(&f.root, args, &env);

    let out = stdout(&swl(&["ci", "log", "swan-lake@1111111"]));
    assert!(
        out.starts_with("swan-lake at 111111111111: 2 runs\n"),
        "{out}"
    );
    assert!(out.contains("\nswl ci log: job 102 "), "{out}");

    let out = stdout(&swl(&["ci", "log", "swan-lake", "--run", "11", "t:swl"]));
    assert!(
        out.starts_with("swl ci log: job 102 t:swl (map[label:t:swl name:test-swl]) of run 11"),
        "{out}"
    );
    let out = stdout(&swl(&["ci", "log", "swan-lake", "--run", "11"]));
    assert!(
        out.starts_with("swan-lake at 111111111111: 1 run\nrun 11 "),
        "{out}"
    );
    assert!(!out.contains("run 12"), "{out}");

    failed(
        &swl(&["ci", "log", "swan-lake", "--run", "99"]),
        2,
        "swl: swan-lake: no run 99",
    );
    failed(
        &swl(&["ci", "log", "swan-lake"]),
        2,
        "\"swan-lake\" is not <repo>#<MR>, <repo>@<commit>, a run's web URL or <repo> with \
         --run <id>",
    );
}

#[test]
fn a_run_by_its_web_url_is_its_run_or_a_job_of_it_by_position() {
    let f = Forge::new("ci-log-url");
    failing_mr(&f);
    // Run 11 is number 7 in the repo; another run has number 8.
    for run in f.api.runs.lock().unwrap().get_mut("swan-lake").unwrap() {
        run["index_in_repo"] = match run["id"].as_u64() {
            Some(11) => 7.into(),
            _ => 8.into(),
        };
    }
    let mut run11 = mr_run(11, "check.yaml", "failure", 2, HEAD);
    run11["index_in_repo"] = 7.into();
    run11["html_url"] = "https://forge.example/binarin/swan-lake/actions/runs/7".into();
    f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/actions/runs/11".into(),
        run11.to_string(),
    );
    f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/actions/jobs/102/logs?attempt=1".into(),
        log(3, &[(3, "the first attempt's log")]),
    );
    let keys = f.login().display().to_string();
    let env = [("SWL_FJ_KEYS", keys.as_str())];
    let swl = |args: &[&str]| f.swl_env(&f.root, args, &env);
    let url = "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/7";

    // The run: as --run 11 shows it.
    let by_url = stdout(&swl(&["ci", "log", &format!("{url}/")]));
    assert_eq!(
        by_url,
        stdout(&swl(&["ci", "log", "swan-lake", "--run", "11"]))
    );
    assert!(
        by_url.starts_with("swan-lake at 111111111111: 1 run\nrun 11 "),
        "{by_url}"
    );
    assert!(
        f.api.requests.lock().unwrap().iter().any(|r| r.path
            == "/api/v1/repos/binarin/swan-lake/actions/runs?run_number=7&limit=50"),
        "{:#?}",
        f.api.requests.lock().unwrap()
    );

    // /jobs/N: the run's N-th job as the API lists it, 0-based, the
    // latest attempt.
    let out = stdout(&swl(&["ci", "log", &format!("{url}/jobs/0")]));
    assert_eq!(
        out,
        "swl ci log: job 101 nix flake check of run 11 check.yaml: success\n\
         line 1\nline 2\nline 3\nline 4\nflake check ok"
    );
    // /attempt/M: that attempt's log, here an older one.
    let out = stdout(&swl(&[
        "ci",
        "log",
        "http://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/7/jobs/2/attempt/1/logs",
    ]));
    assert_eq!(
        out,
        "swl ci log: job 102 t:swl (map[label:t:swl name:test-swl]), attempt 1 of 2, of run 11 \
         check.yaml\nline 1\nline 2\nthe first attempt's log"
    );

    failed(
        &swl(&["ci", "log", &format!("{url}/jobs/0"), "t:swl"]),
        2,
        "swl: the URL names job 0 already: give the URL's job or \"t:swl\", not both",
    );
    failed(
        &swl(&["ci", "log", &format!("{url}/jobs/3")]),
        2,
        "swl: swan-lake: run number 7 has 3 jobs, no job 3 (counted from 0)",
    );
    failed(
        &swl(&[
            "ci",
            "log",
            "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/9",
        ]),
        2,
        "swl: swan-lake: no run number 9",
    );
    failed(
        &swl(&[
            "ci",
            "log",
            "https://forgejo.lynx-lizard.ts.net/someone/swan-lake/actions/runs/7",
        ]),
        2,
        "is not a run's web URL, \
         https://forgejo.lynx-lizard.ts.net/binarin/<repo>/actions/runs/<n>",
    );
}

#[test]
fn a_green_head_lists_its_runs_and_no_log() {
    let f = Forge::new("ci-log-green");
    f.api
        .set_pr("swan-lake-common", 5, "open", "sl-0060-y", HEAD, None);
    f.api.add_run(
        "swan-lake-common",
        mr_run(21, "check.yaml", "success", 5, HEAD),
    );
    f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake-common/actions/runs/21/jobs".into(),
        serde_json::json!([{ "id": 7, "name": "build", "status": "success" }]).to_string(),
    );
    // Without a login: a public repo reads anonymously.
    let out = stdout(&f.swl(&f.root, &["ci", "log", "swan-lake-common#5"]));
    assert!(
        out.ends_with(
            "run 21 check.yaml (pull_request #5): success\n  success  build  job 7\n\
             swl ci log: no failed job; `swl ci log swan-lake-common#5 <job>` prints a job's log"
        ),
        "{out}"
    );
    assert!(
        f.api
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.auth.is_none())
    );
}

#[test]
fn a_private_repo_without_a_login_says_so() {
    let f = Forge::new("ci-log-anon");
    failing_mr(&f);
    failed(
        &f.swl(&f.root, &["ci", "log", "swan-lake#2"]),
        2,
        "swl: swan-lake#2: not readable anonymously, and no fj login: no such MR, or the repo is \
         private",
    );
    failed(
        &f.swl(&f.root, &["ci", "log", "swan-lake", "--run", "11"]),
        2,
        "swl: swan-lake: run 11 not readable anonymously, and no fj login (fj auth login): no \
         such run 11, or the repo is private",
    );
}
