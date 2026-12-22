//! The routing decision: which browser opens a URL, and which rule chose it.

use std::collections::BTreeMap;
use std::fmt;

use regex::Regex;
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Browser {
    /// Program and leading arguments; the URL is appended.
    pub command: Vec<String>,
    /// Start the browser on the real session bus (`$XDG_RUNTIME_DIR/bus`)
    /// instead of the inherited `DBUS_SESSION_BUS_ADDRESS`.
    #[serde(default)]
    pub real_session_bus: bool,
    /// Arguments that select a profile, put before the URL; `{profile}` in
    /// them is replaced by the profile's name. Empty: no profiles.
    #[serde(default)]
    pub profile_args: Vec<String>,
    /// Wayland app id of its windows without a profile. None: its windows
    /// are not looked for, and a link opens wherever the browser puts it.
    #[serde(default)]
    pub app_id: Option<String>,
    /// App id of a profile's windows; `{profile}` is replaced by the
    /// profile's name. None: the same as `app_id`.
    #[serde(default)]
    pub profile_app_id: Option<String>,
    /// Arguments that make it open the URL in a new window, put before the
    /// URL.
    #[serde(default)]
    pub new_window_args: Vec<String>,
}

impl Browser {
    /// The app id of the windows that `profile` runs in.
    pub fn app_id(&self, profile: Option<&str>) -> Option<String> {
        match (profile, &self.profile_app_id) {
            (Some(p), Some(template)) => Some(template.replace("{profile}", p)),
            _ => self.app_id.clone(),
        }
    }

    /// The arguments before the URL: the command, then the profile's.
    pub fn argv(&self, profile: Option<&str>) -> Vec<String> {
        let profile_args = profile.into_iter().flat_map(|p| {
            self.profile_args
                .iter()
                .map(move |a| a.replace("{profile}", p))
        });
        self.command.iter().cloned().chain(profile_args).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectMode {
    /// Everything opens in the project's browser; rules are not consulted.
    Force,
    /// The project's browser replaces the default browser; rules still apply,
    /// and a rule to the project's browser opens it in the project's profile.
    Default,
}

impl fmt::Display for ProjectMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ProjectMode::Force => "force",
            ProjectMode::Default => "default",
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectBrowser {
    pub mode: ProjectMode,
    pub browser: String,
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    pattern: String,
    browser: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRules {
    #[serde(default)]
    files: Vec<RawRule>,
    #[serde(default)]
    hosts: Vec<RawRule>,
    #[serde(default)]
    host_paths: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawConfig {
    browsers: BTreeMap<String, Browser>,
    default_browser: String,
    #[serde(default)]
    rules: RawRules,
    #[serde(default)]
    projects: BTreeMap<String, ProjectBrowser>,
}

#[derive(Debug)]
pub struct Rule {
    pub regex: Regex,
    pub browser: String,
}

#[derive(Debug)]
pub struct Config {
    pub browsers: BTreeMap<String, Browser>,
    pub default_browser: String,
    files: Vec<Rule>,
    hosts: Vec<Rule>,
    host_paths: Vec<Rule>,
    /// Projects with a browser setting; any other project uses the rules
    /// and the default browser.
    pub projects: BTreeMap<String, ProjectBrowser>,
}

impl Config {
    /// Parses the JSON config and compiles its patterns. Every browser a
    /// rule, the default or a project names must be defined, and a project's
    /// profile needs a browser with profile arguments.
    pub fn from_json(text: &str) -> Result<Config, String> {
        let raw: RawConfig = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let known = |name: &str, what: &str| {
            if raw
                .browsers
                .get(name)
                .is_some_and(|b| !b.command.is_empty())
            {
                Ok(())
            } else {
                Err(format!(
                    "{what} names browser {name:?}, which has no command"
                ))
            }
        };
        known(&raw.default_browser, "defaultBrowser")?;
        for (name, p) in &raw.projects {
            let what = format!("project {name:?}");
            known(&p.browser, &what)?;
            if p.profile.is_some() && raw.browsers[&p.browser].profile_args.is_empty() {
                return Err(format!(
                    "{what} names a profile of browser {:?}, which has no profileArgs",
                    p.browser
                ));
            }
        }
        let compile = |kind: &str, rules: Vec<RawRule>| -> Result<Vec<Rule>, String> {
            rules
                .into_iter()
                .map(|r| {
                    known(&r.browser, &format!("{kind} rule {:?}", r.pattern))?;
                    let regex = Regex::new(&r.pattern)
                        .map_err(|e| format!("{kind} rule {:?}: {e}", r.pattern))?;
                    Ok(Rule {
                        regex,
                        browser: r.browser,
                    })
                })
                .collect()
        };
        Ok(Config {
            files: compile("files", raw.rules.files)?,
            hosts: compile("hosts", raw.rules.hosts)?,
            host_paths: compile("hostPaths", raw.rules.host_paths)?,
            browsers: raw.browsers,
            default_browser: raw.default_browser,
            projects: raw.projects,
        })
    }

    /// No rules: everything opens in firefox on the real session bus, as the
    /// module's default browser does.
    pub fn fallback() -> Config {
        let firefox = Browser {
            command: vec!["firefox".into()],
            real_session_bus: true,
            ..Browser::default()
        };
        Config {
            browsers: BTreeMap::from([("firefox".into(), firefox)]),
            default_browser: "firefox".into(),
            files: Vec::new(),
            hosts: Vec::new(),
            host_paths: Vec::new(),
            projects: BTreeMap::new(),
        }
    }

    /// Picks the browser for `url` in `project`. A project in `force` mode
    /// takes everything. Otherwise rule kinds are tried in a fixed order:
    /// file patterns, then any other local file (default browser), then host
    /// patterns, then host+path patterns, then the default browser. A project
    /// in `default` mode replaces the default browser, and a rule that picks
    /// the project's browser gets the project's profile.
    pub fn decide<'a>(&'a self, url: &str, project: &'a str) -> Decision<'a> {
        let setting = self.projects.get(project);
        // A bare absolute path is a local file: foot strips file:// from
        // localhost URLs.
        let file_url = if url.starts_with("file://") {
            Some(url.to_string())
        } else if url.starts_with('/') {
            Some(format!("file://{url}"))
        } else {
            None
        };

        if let Some(p) = setting.filter(|p| p.mode == ProjectMode::Force) {
            return Decision {
                browser: &p.browser,
                profile: p.profile.as_deref(),
                url: file_url.unwrap_or_else(|| url.to_string()),
                reason: Reason::Forced { project },
            };
        }
        // The default browser, replaced by a project in `default` mode.
        let (default_browser, default_profile, by_project) = match setting {
            Some(p) => (p.browser.as_str(), p.profile.as_deref(), Some(project)),
            None => (self.default_browser.as_str(), None, None),
        };
        let rule_profile = |browser: &str| {
            setting
                .filter(|p| p.browser == browser)
                .and_then(|p| p.profile.as_deref())
        };

        if let Some(file_url) = file_url {
            if let Some(rule) = self.files.iter().find(|r| r.regex.is_match(&file_url)) {
                return Decision {
                    browser: &rule.browser,
                    profile: rule_profile(&rule.browser),
                    url: url.to_string(),
                    reason: Reason::File {
                        pattern: rule.regex.as_str(),
                        subject: file_url,
                    },
                };
            }
            // Passed as a file:// URL so that a #fragment of a bare path
            // still works.
            return Decision {
                browser: default_browser,
                profile: default_profile,
                url: file_url,
                reason: Reason::LocalFile {
                    project: by_project,
                },
            };
        }

        let (host, host_path) = split_host(url);
        if let Some(rule) = self.hosts.iter().find(|r| r.regex.is_match(host)) {
            return Decision {
                browser: &rule.browser,
                profile: rule_profile(&rule.browser),
                url: url.to_string(),
                reason: Reason::Host {
                    pattern: rule.regex.as_str(),
                    subject: host.to_string(),
                },
            };
        }
        if let Some(rule) = self
            .host_paths
            .iter()
            .find(|r| r.regex.is_match(&host_path))
        {
            return Decision {
                browser: &rule.browser,
                profile: rule_profile(&rule.browser),
                url: url.to_string(),
                reason: Reason::HostPath {
                    pattern: rule.regex.as_str(),
                    subject: host_path,
                },
            };
        }
        Decision {
            browser: default_browser,
            profile: default_profile,
            url: url.to_string(),
            reason: Reason::Default {
                project: by_project,
            },
        }
    }
}

/// Returns the host (without port) and the host followed by everything from
/// the first `/` after it, query included. Userinfo and IPv6 brackets are not
/// parsed: the patterns are written against plain `host[:port]/path` URLs.
pub fn split_host(url: &str) -> (&str, String) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (hostport, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let host = hostport.split_once(':').map_or(hostport, |(host, _)| host);
    (host, format!("{host}{path}"))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decision<'a> {
    pub browser: &'a str,
    pub profile: Option<&'a str>,
    /// The URL handed to the browser.
    pub url: String,
    pub reason: Reason<'a>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reason<'a> {
    Forced {
        project: &'a str,
    },
    File {
        pattern: &'a str,
        subject: String,
    },
    /// `project` is set when its setting replaced the default browser.
    LocalFile {
        project: Option<&'a str>,
    },
    Host {
        pattern: &'a str,
        subject: String,
    },
    HostPath {
        pattern: &'a str,
        subject: String,
    },
    Default {
        project: Option<&'a str>,
    },
}

fn default_browser_of(project: &Option<&str>) -> String {
    match project {
        Some(p) => format!("project {p:?}'s default browser"),
        None => "default browser".into(),
    }
}

impl fmt::Display for Reason<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::Forced { project } => write!(f, "project {project:?} forces its browser"),
            Reason::File { pattern, subject } => {
                write!(f, "files pattern {pattern:?} matched {subject:?}")
            }
            Reason::LocalFile { project } => {
                write!(f, "local file, {}", default_browser_of(project))
            }
            Reason::Host { pattern, subject } => {
                write!(f, "hosts pattern {pattern:?} matched host {subject:?}")
            }
            Reason::HostPath { pattern, subject } => {
                write!(f, "hostPaths pattern {pattern:?} matched {subject:?}")
            }
            Reason::Default { project } => {
                write!(f, "no rule matched, {}", default_browser_of(project))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::from_json(
            r#"{
              "browsers": {
                "firefox": {
                  "command": ["firefox"],
                  "realSessionBus": true,
                  "profileArgs": ["-P", "{profile}", "--name", "firefox-{profile}"],
                  "appId": "firefox-devedition",
                  "profileAppId": "firefox-{profile}",
                  "newWindowArgs": ["--new-window"]
                },
                "chrome": {
                  "command": ["google-chrome-stable"],
                  "profileArgs": ["--profile-directory={profile}"],
                  "appId": "google-chrome"
                }
              },
              "defaultBrowser": "firefox",
              "projects": {
                "booking": { "mode": "force", "browser": "chrome" },
                "forcode": { "mode": "default", "browser": "firefox", "profile": "forcode" },
                "work": { "mode": "default", "browser": "chrome" },
                "office": { "mode": "default", "browser": "chrome", "profile": "Profile 1" }
              },
              "rules": {
                "files": [
                  { "pattern": "^file://.*GP_HTML.*\\.html$", "browser": "chrome" },
                  { "pattern": "^file:///srv/firefox/", "browser": "firefox" }
                ],
                "hosts": [
                  { "pattern": "(^|\\.)okta(\\.|$)", "browser": "chrome" },
                  { "pattern": "^mail\\.google\\.com$", "browser": "chrome" },
                  { "pattern": "\\.atlassian\\.net$", "browser": "chrome" },
                  { "pattern": "^developer\\.mozilla\\.org$", "browser": "firefox" }
                ],
                "hostPaths": [
                  { "pattern": "^github\\.com/mozilla/", "browser": "firefox" },
                  { "pattern": "^gitlab\\.com/b......-..m", "browser": "chrome" },
                  { "pattern": "^gitlab\\.com/oauth/authorize\\?client_id=790b322", "browser": "chrome" }
                ]
              }
            }"#,
        )
        .unwrap()
    }

    fn pick(url: &str) -> (String, String, String) {
        let c = config();
        let d = c.decide(url, "home");
        let kind = match d.reason {
            Reason::File { .. } => "file",
            Reason::LocalFile { .. } => "local",
            Reason::Host { .. } => "host",
            Reason::HostPath { .. } => "hostpath",
            Reason::Default { .. } => "default",
            Reason::Forced { .. } => "forced",
        };
        (d.browser.to_string(), d.url, kind.to_string())
    }

    fn check(url: &str, browser: &str, passed: &str, kind: &str) {
        assert_eq!(
            pick(url),
            (browser.into(), passed.into(), kind.into()),
            "{url}"
        );
    }

    #[test]
    fn file_patterns_take_file_urls_and_bare_paths() {
        let u = "file:///tmp/GP_HTML_x.html";
        check(u, "chrome", u, "file");
        // The bare path goes to the browser as it came.
        check(
            "/tmp/a/GP_HTML_1.html",
            "chrome",
            "/tmp/a/GP_HTML_1.html",
            "file",
        );
        check(
            "file:///tmp/GP_HTML.htm",
            "firefox",
            "file:///tmp/GP_HTML.htm",
            "local",
        );
    }

    #[test]
    fn local_files_go_to_the_default_browser() {
        check("file:///etc/hosts", "firefox", "file:///etc/hosts", "local");
        check(
            "/home/u/doc.html#sec",
            "firefox",
            "file:///home/u/doc.html#sec",
            "local",
        );
    }

    #[test]
    fn host_patterns_match_the_host_alone() {
        check(
            "https://acme.okta.com/app",
            "chrome",
            "https://acme.okta.com/app",
            "host",
        );
        check(
            "https://okta.example.org",
            "chrome",
            "https://okta.example.org",
            "host",
        );
        check("https://okta/", "chrome", "https://okta/", "host");
        check(
            "https://notokta.com/",
            "firefox",
            "https://notokta.com/",
            "default",
        );
        check(
            "https://mail.google.com:443/x",
            "chrome",
            "https://mail.google.com:443/x",
            "host",
        );
        check(
            "https://xmail.google.com/",
            "firefox",
            "https://xmail.google.com/",
            "default",
        );
        check(
            "https://x.atlassian.net/browse/A-1",
            "chrome",
            "https://x.atlassian.net/browse/A-1",
            "host",
        );
        // A host pattern never sees the path.
        check(
            "https://example.com/okta.com",
            "firefox",
            "https://example.com/okta.com",
            "default",
        );
    }

    #[test]
    fn host_path_patterns_match_host_and_path() {
        check(
            "https://gitlab.com/bxxxxxx-yym/repo",
            "chrome",
            "https://gitlab.com/bxxxxxx-yym/repo",
            "hostpath",
        );
        check(
            "https://gitlab.com:8443/bxxxxxx-yym",
            "chrome",
            "https://gitlab.com:8443/bxxxxxx-yym",
            "hostpath",
        );
        check(
            "https://gitlab.com/oauth/authorize?client_id=790b322abc",
            "chrome",
            "https://gitlab.com/oauth/authorize?client_id=790b322abc",
            "hostpath",
        );
        check(
            "https://gitlab.com/other/repo",
            "firefox",
            "https://gitlab.com/other/repo",
            "default",
        );
    }

    #[test]
    fn anything_else_goes_to_the_default_browser() {
        check(
            "https://example.com/",
            "firefox",
            "https://example.com/",
            "default",
        );
        check("example.com", "firefox", "example.com", "default");
        check("", "firefox", "", "default");
    }

    #[test]
    fn split_host_handles_ports_and_missing_paths() {
        assert_eq!(split_host("https://a.b:80/p?q"), ("a.b", "a.b/p?q".into()));
        assert_eq!(split_host("https://a.b"), ("a.b", "a.b".into()));
        assert_eq!(split_host("a.b/c"), ("a.b", "a.b/c".into()));
    }

    #[test]
    fn rules_must_name_defined_browsers() {
        let err = Config::from_json(
            r#"{"browsers": {"firefox": {"command": ["firefox"]}}, "defaultBrowser": "firefox",
                "rules": {"hosts": [{"pattern": "x", "browser": "chrome"}]}}"#,
        )
        .unwrap_err();
        assert!(err.contains("chrome"), "{err}");
        let err =
            Config::from_json(r#"{"browsers": {}, "defaultBrowser": "firefox"}"#).unwrap_err();
        assert!(err.contains("defaultBrowser"), "{err}");
    }

    #[test]
    fn fallback_opens_everything_in_firefox() {
        let c = Config::fallback();
        let d = c.decide("https://acme.okta.com/", "home");
        assert_eq!(
            (d.browser, d.reason),
            ("firefox", Reason::Default { project: None })
        );
        let d = c.decide("/tmp/a.html#x", "home");
        assert_eq!(d.url, "file:///tmp/a.html#x");
        let firefox = &c.browsers["firefox"];
        assert_eq!(firefox.command, ["firefox"]);
        assert!(firefox.real_session_bus);
    }

    fn decide_in(project: &str, url: &str) -> (String, Option<String>, String, String) {
        let c = config();
        let d = c.decide(url, project);
        let reason = d.reason.to_string();
        (d.browser.into(), d.profile.map(Into::into), d.url, reason)
    }

    #[test]
    fn a_project_without_a_setting_routes_by_the_rules() {
        for project in ["home", "unlisted"] {
            for url in [
                "https://acme.okta.com/",
                "https://example.com/",
                "/tmp/a/GP_HTML_1.html",
                "/etc/hosts",
            ] {
                let c = config();
                let mut bare = config();
                bare.projects.clear();
                let (with, without) = (c.decide(url, project), bare.decide(url, project));
                assert_eq!(with, without, "{project} {url}");
                assert_eq!(with.profile, None);
            }
        }
        assert_eq!(
            decide_in("home", "https://example.com/").3,
            "no rule matched, default browser"
        );
    }

    #[test]
    fn force_takes_every_url_and_file() {
        let forced = |url: &str, passed: &str| {
            assert_eq!(
                decide_in("booking", url),
                (
                    "chrome".into(),
                    None,
                    passed.into(),
                    "project \"booking\" forces its browser".into()
                ),
                "{url}"
            );
        };
        forced("https://example.com/", "https://example.com/");
        forced("https://acme.okta.com/", "https://acme.okta.com/");
        forced("/home/u/doc.html#sec", "file:///home/u/doc.html#sec");
        forced("file:///tmp/GP_HTML_x.html", "file:///tmp/GP_HTML_x.html");
    }

    #[test]
    fn default_replaces_the_default_browser_and_rules_still_win() {
        assert_eq!(
            decide_in("forcode", "https://example.com/"),
            (
                "firefox".into(),
                Some("forcode".into()),
                "https://example.com/".into(),
                "no rule matched, project \"forcode\"'s default browser".into()
            )
        );
        assert_eq!(
            decide_in("work", "/etc/hosts"),
            (
                "chrome".into(),
                None,
                "file:///etc/hosts".into(),
                "local file, project \"work\"'s default browser".into()
            )
        );
        let (browser, profile, _, reason) = decide_in("forcode", "https://acme.okta.com/");
        assert_eq!((browser.as_str(), profile), ("chrome", None));
        assert!(reason.starts_with("hosts pattern"), "{reason}");
        let (browser, _, _, reason) = decide_in("forcode", "/tmp/GP_HTML_1.html");
        assert_eq!(browser, "chrome");
        assert!(reason.starts_with("files pattern"), "{reason}");
    }

    #[test]
    fn a_rule_to_the_projects_browser_uses_the_projects_profile() {
        for (url, kind) in [
            ("https://developer.mozilla.org/en-US/", "hosts"),
            ("https://github.com/mozilla/gecko-dev", "hostPaths"),
            ("/srv/firefox/index.html", "files"),
        ] {
            let (browser, profile, _, reason) = decide_in("forcode", url);
            assert_eq!(
                (browser.as_str(), profile.as_deref()),
                ("firefox", Some("forcode")),
                "{url}"
            );
            assert!(reason.starts_with(kind), "{url}: {reason}");
            // Without a project profile the rule opens the plain browser.
            for project in ["home", "unlisted", "work"] {
                let (browser, profile, _, _) = decide_in(project, url);
                assert_eq!(
                    (browser.as_str(), profile),
                    ("firefox", None),
                    "{project} {url}"
                );
            }
        }
        let (browser, profile, _, _) = decide_in("office", "https://acme.okta.com/");
        assert_eq!(
            (browser.as_str(), profile.as_deref()),
            ("chrome", Some("Profile 1"))
        );
        // A rule to another browser never takes the project's profile.
        let (browser, profile, _, _) = decide_in("office", "https://developer.mozilla.org/");
        assert_eq!((browser.as_str(), profile), ("firefox", None));
        let (browser, profile, _, _) = decide_in("forcode", "https://acme.okta.com/");
        assert_eq!((browser.as_str(), profile), ("chrome", None));
    }

    #[test]
    fn a_profile_goes_before_the_url() {
        let c = config();
        assert_eq!(
            c.browsers["firefox"].argv(Some("forcode")),
            ["firefox", "-P", "forcode", "--name", "firefox-forcode"]
        );
        assert_eq!(c.browsers["firefox"].argv(None), ["firefox"]);
        assert_eq!(c.browsers["chrome"].argv(None), ["google-chrome-stable"]);
    }

    #[test]
    fn projects_must_name_defined_browsers_and_usable_profiles() {
        let err = Config::from_json(
            r#"{"browsers": {"f": {"command": ["f"]}}, "defaultBrowser": "f",
                "projects": {"booking": {"mode": "force", "browser": "chrome"}}}"#,
        )
        .unwrap_err();
        assert!(
            err.contains("project \"booking\"") && err.contains("chrome"),
            "{err}"
        );
        let err = Config::from_json(
            r#"{"browsers": {"f": {"command": ["f"]}}, "defaultBrowser": "f",
                "projects": {"p": {"mode": "default", "browser": "f", "profile": "x"}}}"#,
        )
        .unwrap_err();
        assert!(err.contains("profileArgs"), "{err}");
        let err = Config::from_json(
            r#"{"browsers": {"f": {"command": ["f"]}}, "defaultBrowser": "f",
                "projects": {"p": {"mode": "sometimes", "browser": "f"}}}"#,
        )
        .unwrap_err();
        assert!(err.contains("sometimes"), "{err}");
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        let err = Config::from_json(
            r#"{"browsers": {"f": {"command": ["f"]}}, "defaultBrowser": "f",
                "rules": {"hosts": [{"pattern": "(", "browser": "f"}]}}"#,
        )
        .unwrap_err();
        assert!(err.contains("hosts rule"), "{err}");
    }

    #[test]
    fn app_ids_follow_the_profile() {
        let config = config();
        let firefox = &config.browsers["firefox"];
        assert_eq!(firefox.app_id(None).as_deref(), Some("firefox-devedition"));
        assert_eq!(
            firefox.app_id(Some("forcode")).as_deref(),
            Some("firefox-forcode")
        );
        let chrome = &config.browsers["chrome"];
        assert_eq!(
            chrome.app_id(Some("Profile 1")).as_deref(),
            Some("google-chrome")
        );
        assert_eq!(Config::fallback().browsers["firefox"].app_id(None), None);
    }
}
