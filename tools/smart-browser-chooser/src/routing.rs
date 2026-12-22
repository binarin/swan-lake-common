//! The routing decision: which browser opens a URL, and which rule chose it.

use std::collections::BTreeMap;
use std::fmt;

use regex::Regex;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Browser {
    /// Program and leading arguments; the URL is appended.
    pub command: Vec<String>,
    /// Start the browser on the real session bus (`$XDG_RUNTIME_DIR/bus`)
    /// instead of the inherited `DBUS_SESSION_BUS_ADDRESS`.
    #[serde(default)]
    pub real_session_bus: bool,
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
}

impl Config {
    /// Parses the JSON config and compiles its patterns. Every browser a rule
    /// or the default names must be defined.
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
        })
    }

    /// No rules: everything opens in firefox on the real session bus, as the
    /// module's default browser does.
    pub fn fallback() -> Config {
        let firefox = Browser {
            command: vec!["firefox".into()],
            real_session_bus: true,
        };
        Config {
            browsers: BTreeMap::from([("firefox".into(), firefox)]),
            default_browser: "firefox".into(),
            files: Vec::new(),
            hosts: Vec::new(),
            host_paths: Vec::new(),
        }
    }

    /// Picks the browser for `url`. Rule kinds are tried in a fixed order:
    /// file patterns, then any other local file (default browser), then host
    /// patterns, then host+path patterns, then the default browser.
    pub fn decide(&self, url: &str) -> Decision<'_> {
        // A bare absolute path is a local file: foot strips file:// from
        // localhost URLs.
        let file_url = if url.starts_with("file://") {
            Some(url.to_string())
        } else if url.starts_with('/') {
            Some(format!("file://{url}"))
        } else {
            None
        };

        if let Some(file_url) = file_url {
            if let Some(rule) = self.files.iter().find(|r| r.regex.is_match(&file_url)) {
                return Decision {
                    browser: &rule.browser,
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
                browser: &self.default_browser,
                url: file_url,
                reason: Reason::LocalFile,
            };
        }

        let (host, host_path) = split_host(url);
        if let Some(rule) = self.hosts.iter().find(|r| r.regex.is_match(host)) {
            return Decision {
                browser: &rule.browser,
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
                url: url.to_string(),
                reason: Reason::HostPath {
                    pattern: rule.regex.as_str(),
                    subject: host_path,
                },
            };
        }
        Decision {
            browser: &self.default_browser,
            url: url.to_string(),
            reason: Reason::Default,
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
    /// The URL handed to the browser.
    pub url: String,
    pub reason: Reason<'a>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reason<'a> {
    File { pattern: &'a str, subject: String },
    LocalFile,
    Host { pattern: &'a str, subject: String },
    HostPath { pattern: &'a str, subject: String },
    Default,
}

impl fmt::Display for Reason<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::File { pattern, subject } => {
                write!(f, "files pattern {pattern:?} matched {subject:?}")
            }
            Reason::LocalFile => write!(f, "local file, default browser"),
            Reason::Host { pattern, subject } => {
                write!(f, "hosts pattern {pattern:?} matched host {subject:?}")
            }
            Reason::HostPath { pattern, subject } => {
                write!(f, "hostPaths pattern {pattern:?} matched {subject:?}")
            }
            Reason::Default => write!(f, "no rule matched, default browser"),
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
                "firefox": { "command": ["firefox"], "realSessionBus": true },
                "chrome": { "command": ["google-chrome-stable"] }
              },
              "defaultBrowser": "firefox",
              "rules": {
                "files": [
                  { "pattern": "^file://.*GP_HTML.*\\.html$", "browser": "chrome" }
                ],
                "hosts": [
                  { "pattern": "(^|\\.)okta(\\.|$)", "browser": "chrome" },
                  { "pattern": "^mail\\.google\\.com$", "browser": "chrome" },
                  { "pattern": "\\.atlassian\\.net$", "browser": "chrome" }
                ],
                "hostPaths": [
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
        let d = c.decide(url);
        let kind = match d.reason {
            Reason::File { .. } => "file",
            Reason::LocalFile => "local",
            Reason::Host { .. } => "host",
            Reason::HostPath { .. } => "hostpath",
            Reason::Default => "default",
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
        let d = c.decide("https://acme.okta.com/");
        assert_eq!((d.browser, d.reason), ("firefox", Reason::Default));
        let d = c.decide("/tmp/a.html#x");
        assert_eq!(d.url, "file:///tmp/a.html#x");
        let firefox = &c.browsers["firefox"];
        assert_eq!(firefox.command, ["firefox"]);
        assert!(firefox.real_session_bus);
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
}
