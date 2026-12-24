//! `swl ci log`: the CI runs and jobs of an MR's head, a commit or a run,
//! and their jobs' logs, read from the forge with fj's login (as `status`
//! reads). Read-only.

use std::process::ExitCode;

use anyhow::{Result, anyhow, bail};

use crate::{
    forge::{self, ActionJob, ActionRun, FORGE_OWNER, ForgeReader, PrReader},
    git::{is_rev, short},
    mr_ref::MrRef,
    style::{self, Tone},
};

const PREFIX: &str = "swl ci log";

/// A trimmed log keeps this many lines at its end.
pub const TAIL_LINES: usize = 60;
/// A trimmed log keeps at most this many failing lines from before its
/// tail, the last ones.
pub const MAX_FAILING_LINES: usize = 30;

/// What `swl ci log` reads the runs of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `<repo>#<n>`: the runs at the MR's head.
    Mr { repo: String, number: u64 },
    /// `<repo>@<rev>`: the runs at a commit (a sha, short or full, or a
    /// branch).
    Commit { repo: String, rev: String },
    /// `<repo> --run <id>`: one run, by its API id.
    Run { repo: String, id: u64 },
    /// A run's web URL, `<forge>/<owner>/<repo>/actions/runs/<number>`, by
    /// its number in the repo; with `/jobs/<job>`, the job at that 0-based
    /// position in the run's job list; with `/attempt/<n>` after it, that
    /// attempt's log.
    Web {
        repo: String,
        number: u64,
        job: Option<usize>,
        attempt: Option<u64>,
    },
}

impl Target {
    /// The target argument and `--run`; a web URL must be on the forge
    /// ([`forge::git_base`]).
    pub fn parse(target: &str, run: Option<u64>) -> Result<Self> {
        Self::parse_at(target, run, &forge::git_base())
    }

    /// [`Target::parse`] with the forge's web base `web`.
    fn parse_at(target: &str, run: Option<u64>, web: &str) -> Result<Self> {
        let usage = || {
            anyhow!(
                "{target:?} is not <repo>#<MR>, <repo>@<commit>, a run's web URL or <repo> with \
                 --run <id>, e.g. swan-lake-common#12"
            )
        };
        let repo_ok = |r: &str| !r.is_empty() && !r.contains(['#', '@', '/']);
        if target.contains("://") {
            let parsed = parse_url(target, web)
                .filter(|t| repo_ok(t.repo()))
                .ok_or_else(|| {
                    anyhow!(
                        "{target:?} is not a run's web URL, \
                     {}/{FORGE_OWNER}/<repo>/actions/runs/<n>[/jobs/<job>[/attempt/<n>]]",
                        web.trim_end_matches('/')
                    )
                })?;
            if let Some(id) = run {
                bail!("--run {id} is for a repo alone: give {target:?} or --run, not both");
            }
            return Ok(parsed);
        }
        let parsed = if let Some((repo, n)) = target.split_once('#') {
            let number = n.parse().ok().filter(|n| *n > 0).ok_or_else(usage)?;
            Self::Mr {
                repo: repo.to_string(),
                number,
            }
        } else if let Some((repo, rev)) = target.split_once('@') {
            if rev.is_empty() {
                return Err(usage());
            }
            Self::Commit {
                repo: repo.to_string(),
                rev: rev.to_string(),
            }
        } else {
            match run {
                Some(id) => Self::Run {
                    repo: target.to_string(),
                    id,
                },
                None => return Err(usage()),
            }
        };
        if !repo_ok(parsed.repo()) {
            return Err(usage());
        }
        if let (Some(id), Self::Mr { .. } | Self::Commit { .. }) = (run, &parsed) {
            bail!("--run {id} is for a repo alone: give {target:?} or --run, not both");
        }
        Ok(parsed)
    }

    fn repo(&self) -> &str {
        match self {
            Self::Mr { repo, .. }
            | Self::Commit { repo, .. }
            | Self::Run { repo, .. }
            | Self::Web { repo, .. } => repo,
        }
    }
}

/// A run's web URL under `web` (http or https alike), as the forge's web
/// UI links it: `<owner>/<repo>/actions/runs/<number>`, then optionally
/// `/jobs/<job>`, `/attempt/<n>` and `/logs`, and a trailing slash. The
/// owner must be [`FORGE_OWNER`], as [`forge::slug`] builds every path.
fn parse_url(target: &str, web: &str) -> Option<Target> {
    fn unscheme(u: &str) -> Option<&str> {
        u.strip_prefix("https://")
            .or_else(|| u.strip_prefix("http://"))
    }
    let base = unscheme(web.trim_end_matches('/'))?;
    let rest = unscheme(target)?.strip_prefix(base)?.strip_prefix('/')?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let num = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let [owner, repo, "actions", "runs", number, tail @ ..] = parts.as_slice() else {
        return None;
    };
    if *owner != FORGE_OWNER {
        return None;
    }
    let number = num(number).filter(|n| *n > 0)?;
    let index = |n: &str| num(n).and_then(|n| usize::try_from(n).ok());
    let (job, attempt) = match tail {
        [] => (None, None),
        ["jobs", n] => (Some(index(n)?), None),
        ["jobs", n, "attempt", m] | ["jobs", n, "attempt", m, "logs"] => {
            (Some(index(n)?), Some(num(m).filter(|m| *m > 0)?))
        }
        _ => return None,
    };
    Some(Target::Web {
        repo: repo.to_string(),
        number,
        job,
        attempt,
    })
}

/// A run and its jobs, the latest attempt of each.
struct RunJobs {
    run: ActionRun,
    jobs: Vec<ActionJob>,
}

/// Prints the runs and jobs of `target`; with `job`, that job's log; else
/// every failed job's log. A log is its tail and the failing lines before
/// it ([`trim`]), or all of it with `full`. `again` is the command line
/// that lists them, for hints.
pub fn run(
    reader: &ForgeReader,
    target: &Target,
    job: Option<&str>,
    full: bool,
    again: &str,
) -> Result<ExitCode> {
    let repo = target.repo();
    if let (Target::Web { job: Some(n), .. }, Some(want)) = (target, job) {
        bail!("the URL names job {n} already: give the URL's job or {want:?}, not both");
    }
    let (heading, runs) = match target {
        Target::Mr { repo, number } => {
            let pr = reader
                .pr(repo, *number)?
                .ok_or_else(|| anyhow!("{repo}#{number}: {}", reader.not_found()))?;
            let runs = reader.head_runs(repo, &pr.head_sha)?;
            let heading = format!(
                "{} at {}",
                MrRef::new(repo.as_str(), *number).mention(),
                short(&pr.head_sha)
            );
            (heading, runs)
        }
        Target::Commit { repo, rev } => {
            let sha = match is_rev(rev) {
                true => rev.clone(),
                false => reader
                    .commit_sha(repo, rev)?
                    .ok_or_else(|| anyhow!(reader.missing(repo, &format!("commit {rev}"))))?,
            };
            let runs = reader.head_runs(repo, &sha)?;
            (format!("{repo} at {}", short(&sha)), runs)
        }
        Target::Run { repo, id } => {
            let run = reader
                .action_run(repo, *id)?
                .ok_or_else(|| anyhow!(reader.missing(repo, &format!("run {id}"))))?;
            let heading = format!("{repo} at {}", short(&run.commit_sha));
            (heading, vec![run])
        }
        Target::Web { repo, number, .. } => {
            let run = reader
                .run_by_number(repo, *number)?
                .ok_or_else(|| anyhow!(reader.missing(repo, &format!("run number {number}"))))?;
            let heading = format!("{repo} at {}", short(&run.commit_sha));
            (heading, vec![run])
        }
    };
    if let (
        Target::Web {
            number,
            job: Some(n),
            attempt,
            ..
        },
        [run],
    ) = (target, runs.as_slice())
    {
        // The web URL counts the run's jobs from 0 in the order the API
        // lists them, every job once; a rerun is a later attempt of the
        // same job.
        let jobs = reader
            .run_jobs(repo, run.id)?
            .ok_or_else(|| anyhow!(reader.missing(repo, &format!("run {}", run.id))))?;
        let job = jobs.get(*n).ok_or_else(|| {
            anyhow!(
                "{repo}: run number {number} has {} jobs, no job {n} (counted from 0)",
                jobs.len()
            )
        })?;
        print_log(reader, repo, run, job, *attempt, full)?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut all = Vec::new();
    for run in runs {
        let jobs = reader
            .run_jobs(repo, run.id)?
            .ok_or_else(|| anyhow!(reader.missing(repo, &format!("run {}", run.id))))?;
        all.push(RunJobs {
            jobs: latest_attempts(jobs),
            run,
        });
    }
    if let Some(want) = job {
        let (run, job) = select(&all, want, again)?;
        print_log(reader, repo, run, job, None, full)?;
        return Ok(ExitCode::SUCCESS);
    }
    let count = |n: usize, what: &str| match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    };
    style::out(format!("{heading}: {}", count(all.len(), "run")));
    if all.is_empty() {
        style::say(PREFIX, Tone::Plain, "no CI runs (yet)");
        return Ok(ExitCode::SUCCESS);
    }
    let width = all
        .iter()
        .flat_map(|r| &r.jobs)
        .map(|j| j.status.len())
        .max()
        .unwrap_or(0);
    for r in &all {
        style::out(run_line(&r.run));
        for j in &r.jobs {
            style::out(format!(
                "  {}{}  {}  {}",
                paint_status(&j.status),
                style::pad(width, j.status.len()),
                j.name,
                style::paint(style::DIM, format!("job {}", j.id))
            ));
        }
    }
    let failed: Vec<_> = all
        .iter()
        .flat_map(|r| r.jobs.iter().map(move |j| (&r.run, j)))
        .filter(|(_, j)| j.status == "failure")
        .collect();
    if failed.is_empty() {
        style::say(
            PREFIX,
            Tone::Plain,
            format!("no failed job; `{again} <job>` prints a job's log"),
        );
    }
    for (run, job) in failed {
        print_log(reader, repo, run, job, None, full)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `run <id> <workflow> (<event> <ref>): <status>  <url>`.
fn run_line(run: &ActionRun) -> String {
    let event = match &run.prettyref {
        Some(r) if !r.is_empty() => format!("{} {r}", run.event),
        _ => run.event.clone(),
    };
    let mut line = format!(
        "run {} {} ({event}): {}",
        run.id,
        run.workflow,
        paint_status(&run.status)
    );
    if !run.html_url.is_empty() {
        line.push_str(&format!("  {}", run.html_url));
    }
    line
}

fn paint_status(status: &str) -> String {
    let tone = match status {
        "success" => Tone::Good,
        "failure" => Tone::Error,
        "cancelled" | "skipped" => Tone::Plain,
        _ => Tone::Nobody,
    };
    style::paint(tone.style(), status)
}

/// The jobs, of each name its latest attempt only, in the forge's order.
fn latest_attempts(jobs: Vec<ActionJob>) -> Vec<ActionJob> {
    let latest = |j: &ActionJob| {
        jobs.iter()
            .filter(|o| o.name == j.name)
            .all(|o| (o.attempt, o.id) <= (j.attempt, j.id))
    };
    jobs.iter().filter(|j| latest(j)).cloned().collect()
}

/// A job's name without a matrix job's values: `t:swl` of `t:swl
/// (map[label:t:swl name:test-swl])`.
fn base_name(name: &str) -> &str {
    name.split_once(" (").map_or(name, |(base, _)| base)
}

/// The one job that `want` names: its id, its name or the name without
/// its matrix values, else the one job whose name contains it.
fn select<'a>(
    all: &'a [RunJobs],
    want: &str,
    again: &str,
) -> Result<(&'a ActionRun, &'a ActionJob)> {
    let jobs: Vec<(&ActionRun, &ActionJob)> = all
        .iter()
        .flat_map(|r| r.jobs.iter().map(move |j| (&r.run, j)))
        .collect();
    if let Ok(id) = want.parse::<u64>()
        && let Some(found) = jobs.iter().find(|(_, j)| j.id == id)
    {
        return Ok(*found);
    }
    let pick = |matches: Vec<(&'a ActionRun, &'a ActionJob)>| match matches.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        several => {
            let names: Vec<String> = several
                .iter()
                .map(|(r, j)| format!("{} (job {} of run {})", j.name, j.id, r.id))
                .collect();
            Err(anyhow!(
                "{want:?} names {} jobs: {}; give more of the name, or the job id",
                several.len(),
                names.join(", ")
            ))
        }
    };
    let exact = jobs
        .iter()
        .filter(|(_, j)| j.name == want || base_name(&j.name) == want)
        .copied()
        .collect();
    if let Some(found) = pick(exact)? {
        return Ok(found);
    }
    let part = jobs
        .iter()
        .filter(|(_, j)| j.name.contains(want))
        .copied()
        .collect();
    pick(part)?.ok_or_else(|| anyhow!("no job matches {want:?}; `{again}` lists them"))
}

fn print_log(
    reader: &ForgeReader,
    repo: &str,
    run: &ActionRun,
    job: &ActionJob,
    attempt: Option<u64>,
    full: bool,
) -> Result<()> {
    let log = reader.job_log(repo, job.id, attempt)?.ok_or_else(|| {
        let what = match attempt {
            Some(a) => format!("log of job {} attempt {a}", job.id),
            None => format!("log of job {}", job.id),
        };
        anyhow!(reader.missing(repo, &what))
    })?;
    // The job list has the latest attempt's status only.
    let line = match attempt {
        Some(a) if a != job.attempt => format!(
            "job {} {}, attempt {a} of {}, of run {} {}",
            job.id, job.name, job.attempt, run.id, run.workflow
        ),
        _ => format!(
            "job {} {} of run {} {}: {}",
            job.id,
            job.name,
            run.id,
            run.workflow,
            paint_status(&job.status)
        ),
    };
    style::say(PREFIX, Tone::Plain, line);
    let lines = match full {
        true => log.lines().map(str::to_string).collect(),
        false => trim(&log),
    };
    for line in lines {
        style::out(line);
    }
    Ok(())
}

/// Whether a log line tells of a failure: it has `error`, `fail` or
/// `panicked`, in any case.
fn is_failing(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    ["error", "fail", "panicked"]
        .iter()
        .any(|w| line.contains(w))
}

/// The lines of `log` to print: all of a short log; of a longer one, its
/// last [`TAIL_LINES`], after the failing lines ([`is_failing`]) before
/// them, at most [`MAX_FAILING_LINES`] of them, each with its line number,
/// and a note of what was left out. Plain text, as the log is.
pub fn trim(log: &str) -> Vec<String> {
    let lines: Vec<&str> = log.lines().collect();
    let total = lines.len();
    if total <= TAIL_LINES {
        return lines.into_iter().map(str::to_string).collect();
    }
    let start = total - TAIL_LINES;
    let failing: Vec<(usize, &str)> = lines[..start]
        .iter()
        .enumerate()
        .filter(|(_, l)| is_failing(l))
        .map(|(i, l)| (i + 1, *l))
        .collect();
    let kept = &failing[failing.len().saturating_sub(MAX_FAILING_LINES)..];
    let among = match (failing.len(), kept.len()) {
        (0, _) => "no failing lines among them".to_string(),
        (n, k) if n == k => format!("the failing lines among them ({n}):"),
        (n, k) => format!("the last {k} of the {n} failing lines among them:"),
    };
    let mut out = vec![format!(
        "{PREFIX}: lines 1-{start} of {total} left out (--full prints them); {among}"
    )];
    out.extend(kept.iter().map(|(n, l)| format!("{n}: {l}")));
    out.push(format!("{PREFIX}: lines {}-{total}:", start + 1));
    out.extend(lines[start..].iter().map(|l| l.to_string()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64, name: &str, status: &str, attempt: u64) -> ActionJob {
        ActionJob {
            id,
            name: name.into(),
            status: status.into(),
            attempt,
        }
    }

    fn run_of(id: u64) -> ActionRun {
        ActionRun {
            id,
            workflow: "check.yaml".into(),
            event: "pull_request".into(),
            status: "failure".into(),
            prettyref: Some("#3".into()),
            commit_sha: "a".repeat(40),
            number: 0,
            html_url: String::new(),
        }
    }

    #[test]
    fn targets() {
        let t = |s: &str, run| Target::parse(s, run).map_err(|e| e.to_string());
        assert_eq!(
            t("swan-lake-common#169", None),
            Ok(Target::Mr {
                repo: "swan-lake-common".into(),
                number: 169
            })
        );
        assert_eq!(
            t("swan-lake@a821ee8", None),
            Ok(Target::Commit {
                repo: "swan-lake".into(),
                rev: "a821ee8".into()
            })
        );
        assert_eq!(
            t("swan-lake-common", Some(13193)),
            Ok(Target::Run {
                repo: "swan-lake-common".into(),
                id: 13193
            })
        );
        for bad in ["swan-lake", "x#0", "x#y", "#3", "x@", "@abc", "a/b#3"] {
            assert!(t(bad, None).is_err(), "{bad}");
        }
        assert!(t("x#3", Some(1)).unwrap_err().contains("--run 1"));
    }

    #[test]
    fn web_urls() {
        let web = "https://forgejo.lynx-lizard.ts.net";
        let t = |s: &str, run| Target::parse_at(s, run, web).map_err(|e| e.to_string());
        let url = |job, attempt| {
            Ok(Target::Web {
                repo: "swan-lake".into(),
                number: 1194,
                job,
                attempt,
            })
        };
        let base = "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/1194";
        assert_eq!(t(base, None), url(None, None));
        assert_eq!(t(&format!("{base}/"), None), url(None, None));
        assert_eq!(
            t(
                "http://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/1194",
                None
            ),
            url(None, None)
        );
        assert_eq!(t(&format!("{base}/jobs/5"), None), url(Some(5), None));
        assert_eq!(t(&format!("{base}/jobs/0/"), None), url(Some(0), None));
        assert_eq!(
            t(&format!("{base}/jobs/5/attempt/1"), None),
            url(Some(5), Some(1))
        );
        assert_eq!(
            t(&format!("{base}/jobs/5/attempt/2/logs"), None),
            url(Some(5), Some(2))
        );
        for bad in [
            "https://example.org/binarin/swan-lake/actions/runs/1194",
            "https://forgejo.lynx-lizard.ts.net.evil/binarin/swan-lake/actions/runs/1194",
            "https://forgejo.lynx-lizard.ts.net/someone/swan-lake/actions/runs/1194",
            "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/0",
            "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/x",
            "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs",
            "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/pulls/3",
            "ftp://forgejo.lynx-lizard.ts.net/binarin/swan-lake/actions/runs/1194",
            &format!("{base}/jobs"),
            &format!("{base}/jobs/+5"),
            &format!("{base}/jobs/5/attempt"),
            &format!("{base}/jobs/5/attempt/0"),
            &format!("{base}/jobs/5/logs"),
            &format!("{base}/attempt/1"),
            &format!("{base}?x=1"),
        ] {
            let e = t(bad, None).unwrap_err();
            assert!(e.contains("is not a run's web URL"), "{bad}: {e}");
        }
        assert!(t(base, Some(1)).unwrap_err().contains("--run 1"));
    }

    #[test]
    fn a_short_log_is_kept_whole() {
        let log = "a\nerror: b\nc\n";
        assert_eq!(trim(log), ["a", "error: b", "c"]);
    }

    #[test]
    fn a_long_log_is_its_tail_after_the_failing_lines_before_it() {
        let mut lines: Vec<String> = (1..=100).map(|n| format!("line {n}")).collect();
        lines[4] = "error: the first".into();
        lines[9] = "test x ... FAILED".into();
        lines[19] = "thread 'x' panicked at src/a.rs:1:2:".into();
        let out = trim(&lines.join("\n"));
        assert_eq!(out.len(), 3 + 2 + TAIL_LINES, "{out:#?}");
        assert_eq!(
            out[0],
            "swl ci log: lines 1-40 of 100 left out (--full prints them); \
             the failing lines among them (3):"
        );
        assert_eq!(
            out[1..4],
            [
                "5: error: the first",
                "10: test x ... FAILED",
                "20: thread 'x' panicked at src/a.rs:1:2:"
            ]
        );
        assert_eq!(out[4], "swl ci log: lines 41-100:");
        assert_eq!(out[5], "line 41");
        assert_eq!(out.last().unwrap(), "line 100");
    }

    #[test]
    fn a_trimmed_log_keeps_the_last_failing_lines_only() {
        let lines: Vec<String> = (1..=200).map(|n| format!("error {n}")).collect();
        let out = trim(&lines.join("\n"));
        assert!(
            out[0].ends_with("the last 30 of the 140 failing lines among them:"),
            "{}",
            out[0]
        );
        assert_eq!(out[1], "111: error 111");
        assert_eq!(out[30], "140: error 140");
        let quiet: Vec<String> = (1..=70).map(|n| format!("ok {n}")).collect();
        assert!(trim(&quiet.join("\n"))[0].ends_with("no failing lines among them"));
    }

    #[test]
    fn a_rerun_job_is_its_latest_attempt() {
        let jobs = latest_attempts(vec![
            job(1, "build", "failure", 1),
            job(2, "test", "success", 1),
            job(3, "build", "success", 2),
        ]);
        assert_eq!(jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn a_job_is_named_by_id_name_matrix_name_or_a_unique_part() {
        let all = vec![
            RunJobs {
                run: run_of(10),
                jobs: vec![
                    job(1, "nix flake check", "success", 1),
                    job(2, "t:swl (map[label:t:swl name:test-swl])", "failure", 1),
                    job(3, "t:swl-wrapper (map[label:t:swl-wrapper])", "success", 1),
                ],
            },
            RunJobs {
                run: run_of(11),
                jobs: vec![job(4, "common-workflow", "failure", 1)],
            },
        ];
        let id = |want: &str| select(&all, want, "swl ci log x#3").map(|(_, j)| j.id);
        assert_eq!(id("3").unwrap(), 3);
        assert_eq!(id("t:swl").unwrap(), 2);
        assert_eq!(id("wrapper").unwrap(), 3);
        assert_eq!(id("common").unwrap(), 4);
        let e = id("t:").unwrap_err().to_string();
        assert!(
            e.contains("names 2 jobs") && e.contains("job 3 of run 10"),
            "{e}"
        );
        let e = id("nothing").unwrap_err().to_string();
        assert_eq!(e, "no job matches \"nothing\"; `swl ci log x#3` lists them");
    }
}
