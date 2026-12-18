//! The repos config: which local repository a workspace checkout is created
//! from, and which flake URLs name a repo.

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Deserializer};

/// URL forms that name the repo `{repo}` when a config does not set
/// `url_patterns`.
pub const DEFAULT_URL_PATTERNS: &[&str] = &[
    "github:binarin/{repo}",
    "git+https://forgejo.lynx-lizard.ts.net/binarin/{repo}",
    "git+ssh://forgejo.lynx-lizard.ts.net/binarin/{repo}",
];

pub const DEFAULT_BASE: &str = "origin/master";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    url_patterns: Option<Vec<String>>,
    workspaces: Option<PathBuf>,
    #[serde(default)]
    repos: BTreeMap<String, RepoConfig>,
    /// The exceptions to `swl fork set --auto`'s rules, by fork
    /// (`owner/repo` on GitHub).
    #[serde(default)]
    forks: BTreeMap<String, ForkConfig>,
    /// The file read and where its path came from; `None` for no file.
    #[serde(skip)]
    source: Option<(PathBuf, ConfigSource)>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    /// A bare repository or a main checkout; worktrees are added from it.
    pub source: PathBuf,
    /// Revision new worktrees start from.
    pub base: Option<String>,
    /// Extra URL forms for this repo only, besides `url_patterns`.
    #[serde(default)]
    pub urls: Vec<String>,
    /// A read-only checkout on `master` that `swl views` fast-forwards.
    pub view: Option<PathBuf>,
    /// Workflow file names (`fork-pr.yaml`) whose unfinished runs of an MR
    /// `swl land` and `swl bump` cancel once the MR has landed, and the
    /// merge train once its train MR's head is replaced.
    #[serde(default)]
    pub cancel_after_merge: Vec<String>,
    /// The git URL that `swl ws clone` clones a missing source from, as the
    /// remote its base names.
    pub remote_url: Option<String>,
    /// Repo-local git config of the source, which its worktrees share, by
    /// key (`user.email`): `swl ws clone` sets it, and the commands that
    /// need the source refuse one where it differs. Nested tables flatten
    /// into dotted keys, so `user.email = "…"` is `"user.email" = "…"`.
    #[serde(default, deserialize_with = "git_config_entries")]
    pub git_config: BTreeMap<String, String>,
}

impl RepoConfig {
    pub fn base(&self) -> &str {
        self.base.as_deref().unwrap_or(DEFAULT_BASE)
    }
}

/// `git_config` as `key = value` pairs: nested tables flattened into dotted
/// keys, booleans and integers as git writes them.
fn git_config_entries<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    let table = toml::Table::deserialize(d)?;
    let mut entries = BTreeMap::new();
    flatten_git_config("", &table, &mut entries).map_err(serde::de::Error::custom)?;
    Ok(entries)
}

fn flatten_git_config(
    prefix: &str,
    table: &toml::Table,
    entries: &mut BTreeMap<String, String>,
) -> std::result::Result<(), String> {
    for (k, v) in table {
        let key = match prefix {
            "" => k.clone(),
            _ => format!("{prefix}.{k}"),
        };
        let value = match v {
            toml::Value::Table(t) => {
                flatten_git_config(&key, t, entries)?;
                continue;
            }
            toml::Value::String(s) => s.clone(),
            toml::Value::Boolean(b) => b.to_string(),
            toml::Value::Integer(i) => i.to_string(),
            other => {
                return Err(format!(
                    "git_config {key:?}: a {} is not a git config value",
                    other.type_str()
                ));
            }
        };
        match key.split_once('.') {
            Some((section, name)) if !section.is_empty() && !name.is_empty() => {}
            _ => return Err(format!("git_config {key:?} is not <section>.<name>")),
        }
        if entries.insert(key.clone(), value).is_some() {
            return Err(format!("git_config {key:?} is set twice"));
        }
    }
    Ok(())
}

/// A fork that does not follow its GitHub parent, or whose branches do not
/// follow the upstream branch of their name.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkConfig {
    /// The upstream repo (`owner/repo`) of all its branches, instead of the
    /// fork's GitHub parent.
    pub upstream: Option<String>,
    /// Exceptions by fork branch (`swan-lake-next/nixos-26.11`).
    #[serde(default)]
    pub branches: BTreeMap<String, ForkBranchConfig>,
}

/// What one fork branch follows, when not the upstream branch of its name.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkBranchConfig {
    /// The upstream repo (`owner/repo`), instead of the fork's.
    pub upstream: Option<String>,
    /// An upstream branch or tag to follow, instead of the branch's name.
    #[serde(rename = "ref")]
    pub upstream_ref: Option<String>,
    /// `tag:<glob>`: the highest upstream tag matching the glob, by version
    /// sort.
    pub follow: Option<String>,
}

/// Where the config path came from: only the default location may be
/// missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSource {
    Flag,
    Env,
    Default,
}

/// `--config`, else `$SWL_CONFIG`, else `$XDG_CONFIG_HOME/swl/repos.toml`
/// (`~/.config/swl/repos.toml`).
pub fn config_path(flag: Option<&Path>) -> Option<(PathBuf, ConfigSource)> {
    if let Some(p) = flag {
        return Some((p.to_path_buf(), ConfigSource::Flag));
    }
    if let Some(p) = env::var_os("SWL_CONFIG").filter(|p| !p.is_empty()) {
        return Some((PathBuf::from(p), ConfigSource::Env));
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some((base.join("swl/repos.toml"), ConfigSource::Default))
}

impl Config {
    /// Loads the config; a missing file at the default location is an empty
    /// config, so the shim works without one. A path given by `--config` or
    /// `$SWL_CONFIG` must exist.
    pub fn load(flag: Option<&Path>) -> Result<Self> {
        let Some((path, source)) = config_path(flag) else {
            return Ok(Self::default());
        };
        let path = std::path::absolute(&path).unwrap_or(path);
        let mut config = match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("config {}", path.display()))?,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound && source == ConfigSource::Default =>
            {
                Self::default()
            }
            Err(e) => return Err(e).with_context(|| format!("reading config {}", path.display())),
        };
        config.source = Some((path, source));
        Ok(config)
    }

    /// The absolute config path when it was chosen explicitly (`--config` or
    /// `$SWL_CONFIG`), for the wrappers to pass on to the shim.
    pub fn explicit_path(&self) -> Option<&Path> {
        match &self.source {
            Some((path, ConfigSource::Flag | ConfigSource::Env)) => Some(path),
            _ => None,
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        for (fork, fc) in &config.forks {
            for (branch, bc) in &fc.branches {
                if bc.upstream_ref.is_some() && bc.follow.is_some() {
                    bail!("forks.{fork:?}.branches.{branch:?}: set ref or follow, not both");
                }
                if let Some(f) = &bc.follow
                    && f.strip_prefix("tag:").is_none_or(str::is_empty)
                {
                    bail!("forks.{fork:?}.branches.{branch:?}: follow = {f:?} is not tag:<glob>");
                }
            }
        }
        Ok(config)
    }

    /// The exceptions configured for the fork `owner/repo` (compared
    /// case-insensitively, as GitHub names are); `None` without.
    pub fn fork(&self, fork: &str) -> Option<&ForkConfig> {
        self.forks
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(fork))
            .map(|(_, fc)| fc)
    }

    /// Workspace names live below this directory, independently of the cwd.
    /// Relative config values are relative to the config file, not the caller.
    pub fn workspaces(&self) -> Result<PathBuf> {
        let path =
            expand_home(self.workspaces.as_deref().unwrap_or_else(|| {
                Path::new("~/personal-workspace/swan-lake-umbrella/workspaces")
            }))?;
        let base = self.source.as_ref().and_then(|(p, _)| p.parent());
        Ok(match base {
            Some(base) => base.join(path),
            None => std::path::absolute(path)?,
        })
    }

    /// The configured repos, by name.
    pub fn repos(&self) -> impl Iterator<Item = (&str, &RepoConfig)> {
        self.repos.iter().map(|(name, rc)| (name.as_str(), rc))
    }

    pub fn repo(&self, name: &str) -> Result<&RepoConfig> {
        self.repos.get(name).ok_or_else(|| {
            let read = match &self.source {
                Some((path, _)) => path.display().to_string(),
                None => "no config path".to_string(),
            };
            anyhow!("repo {name:?} is not in the swl config {read} (add a [repos.{name}] table)")
        })
    }

    /// The workflows whose runs of a landed MR of `repo` are cancelled
    /// ([`RepoConfig::cancel_after_merge`]); none for repos not in the
    /// config.
    pub fn cancel_after_merge(&self, repo: &str) -> &[String] {
        self.repos
            .get(repo)
            .map_or(&[], |r| r.cancel_after_merge.as_slice())
    }

    /// The repo's base revision, also for repos not in the config.
    pub fn base_for(&self, repo: &str) -> &str {
        self.repos
            .get(repo)
            .map(RepoConfig::base)
            .unwrap_or(DEFAULT_BASE)
    }

    fn url_patterns(&self) -> Vec<&str> {
        match &self.url_patterns {
            Some(p) => p.iter().map(String::as_str).collect(),
            None => DEFAULT_URL_PATTERNS.to_vec(),
        }
    }

    /// The repo that `url` (as [`Config::url_names_repo`] takes it) names:
    /// the one configured repo it names ([`RepoConfig::urls`] included),
    /// else its last path segment when a URL pattern makes that name it, a
    /// repo that may not be configured. `None` when it names none, or
    /// several configured ones.
    pub fn repo_of_url(&self, url: &str) -> Option<String> {
        let configured: Vec<&str> = self
            .repos
            .keys()
            .map(String::as_str)
            .filter(|repo| self.url_names_repo(url, repo))
            .collect();
        match configured.as_slice() {
            [repo] => return Some(repo.to_string()),
            [] => {}
            _ => return None,
        }
        let url = normalize_url(url);
        let last = url.rsplit(['/', ':']).next()?;
        (!last.is_empty() && self.url_names_repo(&url, last)).then(|| last.to_string())
    }

    /// Whether `url` (a flake URL, as built by [`crate::lock::Node::urls`]) names `repo`.
    pub fn url_names_repo(&self, url: &str, repo: &str) -> bool {
        let url = normalize_url(url);
        let patterns = self.url_patterns();
        let extra = self
            .repos
            .get(repo)
            .map(|r| r.urls.as_slice())
            .unwrap_or(&[]);
        patterns
            .into_iter()
            .map(|p| p.replace("{repo}", repo))
            .chain(extra.iter().cloned())
            .any(|candidate| normalize_url(&candidate) == url)
    }
}

/// Expand only `~` and `~/…`; named users and shell substitutions are not paths.
pub fn expand_home(path: &Path) -> Result<PathBuf> {
    if let Ok(rest) = path.strip_prefix("~") {
        let home = env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .ok_or_else(|| anyhow!("HOME is not set; cannot expand {}", path.display()))?;
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(path.to_path_buf())
}

/// Lower-cases, drops the query and fragment, a trailing `/` or `.git` and the
/// user part of `scheme://user@host`, so that the ssh forms with or without a
/// user compare equal.
pub fn normalize_url(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or("").to_lowercase();
    let mut url = url.trim_end_matches('/').to_string();
    if let Some(stripped) = url.strip_suffix(".git") {
        url = stripped.to_string();
    }
    if let Some(i) = url.find("://") {
        let rest = &url[i + 3..];
        let host_end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..host_end].rfind('@') {
            url = format!("{}{}", &url[..i + 3], &rest[at + 1..]);
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_patterns_recognise_the_lock_url_forms() {
        let c = Config::default();
        for url in [
            "github:binarin/swan-lake-common",
            "github:BinArin/swan-lake-common",
            "git+https://forgejo.lynx-lizard.ts.net/binarin/zwanenzang",
            "git+https://forgejo.lynx-lizard.ts.net/binarin/zwanenzang.git",
            "git+ssh://forgejo@forgejo.lynx-lizard.ts.net/binarin/zwanenzang",
            "git+ssh://git@forgejo.lynx-lizard.ts.net/binarin/zwanenzang/",
        ] {
            let repo = url.rsplit('/').find(|s| !s.is_empty()).unwrap();
            let repo = repo.trim_end_matches(".git");
            assert!(c.url_names_repo(url, repo), "{url}");
        }
        assert!(!c.url_names_repo("github:binarin/swan-lake-common", "swan-lake"));
        assert!(!c.url_names_repo("github:other/swan-lake-common", "swan-lake-common"));
    }

    #[test]
    fn config_patterns_replace_defaults_and_repo_urls_add() {
        let c = Config::parse(
            r#"
url_patterns = ["git+file:///srv/{repo}"]
[repos.zw]
source = "/srv/zw"
urls = ["git+https://example.org/zw-mirror"]
view = "/u/zw"
"#,
        )
        .unwrap();
        assert!(c.url_names_repo("git+file:///srv/zw", "zw"));
        assert!(c.url_names_repo("git+https://example.org/zw-mirror", "zw"));
        assert!(!c.url_names_repo("github:binarin/zw", "zw"));
        assert_eq!(c.repo("zw").unwrap().base(), "origin/master");
        assert_eq!(c.repo("zw").unwrap().view, Some(PathBuf::from("/u/zw")));
        assert!(c.repo("other").is_err());
    }

    #[test]
    fn repo_of_url_prefers_a_configured_repo_then_a_pattern() {
        let c = Config::parse(
            r#"
url_patterns = ["git+file:///srv/{repo}"]
[repos.zw]
source = "/srv/zw"
urls = ["git+https://example.org/zw-mirror"]
"#,
        )
        .unwrap();
        let of = |url: &str| c.repo_of_url(url);
        assert_eq!(of("git+file:///srv/zw").as_deref(), Some("zw"));
        assert_eq!(
            of("git+https://example.org/zw-mirror").as_deref(),
            Some("zw")
        );
        // Not configured, named by the pattern.
        assert_eq!(of("git+file:///srv/other.git").as_deref(), Some("other"));
        assert_eq!(of("github:binarin/other"), None);
        assert_eq!(of("git+file:///elsewhere/other"), None);
        assert_eq!(
            Config::default()
                .repo_of_url("github:binarin/swan-lake-common")
                .as_deref(),
            Some("swan-lake-common")
        );
    }

    #[test]
    fn cancel_after_merge_lists_workflows_and_defaults_to_none() {
        let c = Config::parse(
            r#"
[repos.nixos-config]
source = "/srv/nc"
cancel_after_merge = ["fork-pr.yaml"]
[repos.swan-lake]
source = "/srv/sl"
"#,
        )
        .unwrap();
        assert_eq!(c.cancel_after_merge("nixos-config"), ["fork-pr.yaml"]);
        assert!(c.cancel_after_merge("swan-lake").is_empty());
        assert!(c.cancel_after_merge("other").is_empty());
        assert!(
            Config::parse("[repos.x]\nsource = \"/x\"\ncancel_after_merge = \"a.yaml\"\n").is_err()
        );
    }

    #[test]
    fn remote_url_and_git_config_flatten_nested_keys() {
        let c = Config::parse(
            r#"
[repos.beaking-cove]
source = "/srv/bc.git"
remote_url = "ssh://git@example.org/bc.git"
[repos.beaking-cove.git_config]
user.name = "B C"
"user.email" = "bc@example.org"
core.autocrlf = false
url."https://example.org/".insteadOf = "ex:"
[repos.swan-lake]
source = "/srv/sl"
"#,
        )
        .unwrap();
        let bc = c.repo("beaking-cove").unwrap();
        assert_eq!(
            bc.remote_url.as_deref(),
            Some("ssh://git@example.org/bc.git")
        );
        let entries: Vec<(&str, &str)> = bc
            .git_config
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("core.autocrlf", "false"),
                ("url.https://example.org/.insteadOf", "ex:"),
                ("user.email", "bc@example.org"),
                ("user.name", "B C"),
            ]
        );
        let sl = c.repo("swan-lake").unwrap();
        assert!(sl.remote_url.is_none() && sl.git_config.is_empty());
        for bad in [
            "[repos.x.git_config]\nuser = \"x\"\n",
            "[repos.x.git_config]\n\"user.\" = \"x\"\n",
            "[repos.x.git_config]\nuser.name = [\"x\"]\n",
            "[repos.x.git_config]\nuser.name = \"x\"\n\"user.name\" = \"y\"\n",
        ] {
            let text = format!("[repos.x]\nsource = \"/x\"\n{bad}");
            assert!(Config::parse(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn fork_exceptions() {
        let c = Config::parse(
            r#"
[forks."binarin/nixpkgs"]
upstream = "NixOS/nixpkgs"
[forks."binarin/nixpkgs".branches."swan-lake-next/nixos-26.11"]
follow = "tag:26.11*"
[forks."binarin/home-manager".branches."swan-lake-next/release-26.11"]
ref = "master"
upstream = "nix-community/home-manager"
"#,
        )
        .unwrap();
        let nixpkgs = c.fork("BinArin/NixPkgs").unwrap();
        assert_eq!(nixpkgs.upstream.as_deref(), Some("NixOS/nixpkgs"));
        let next = &nixpkgs.branches["swan-lake-next/nixos-26.11"];
        assert_eq!(next.follow.as_deref(), Some("tag:26.11*"));
        let hm = &c.fork("binarin/home-manager").unwrap().branches;
        assert_eq!(
            hm["swan-lake-next/release-26.11"].upstream_ref.as_deref(),
            Some("master")
        );
        assert!(c.fork("binarin/disko").is_none());
        let both = "[forks.\"o/r\".branches.b]\nref = \"x\"\nfollow = \"tag:*\"\n";
        assert!(Config::parse(both).is_err());
        assert!(Config::parse("[forks.\"o/r\".branches.b]\nfollow = \"x*\"\n").is_err());
        assert!(Config::parse("[forks.\"o/r\"]\nbranch = \"x\"\n").is_err());
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(Config::parse("[repos.x]\nsource = \"/x\"\nbranch = \"m\"\n").is_err());
    }

    #[test]
    fn an_explicit_config_must_exist_and_is_passed_on() {
        let dir = env::temp_dir().join(format!("swl-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.toml");
        let err = Config::load(Some(&missing)).unwrap_err();
        assert!(format!("{err:#}").contains("missing.toml"), "{err:#}");
        let file = dir.join("repos.toml");
        fs::write(&file, "[repos.zw]\nsource = \"/srv/zw\"\n").unwrap();
        let config = Config::load(Some(&file)).unwrap();
        assert_eq!(config.explicit_path(), Some(file.as_path()));
        let err = config.repo("other").unwrap_err().to_string();
        assert!(err.contains(&file.display().to_string()), "{err}");
        assert_eq!(Config::default().explicit_path(), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
