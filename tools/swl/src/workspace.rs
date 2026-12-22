//! A workspace: a directory of checkouts, and the `--override-input` hops its
//! shared checkouts give a flake in it.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use crate::{
    config::Config,
    env::shell_quote,
    git::git_ok,
    lock::{InputRef, Lock},
};

/// Directory, inside the workspace, of the generated wrappers.
pub const WRAPPER_DIR: &str = ".swl/bin";

#[derive(Debug)]
pub struct Workspace {
    pub root: PathBuf,
    /// Sorted by name.
    pub checkouts: Vec<Checkout>,
}

#[derive(Debug)]
pub struct Checkout {
    /// The directory name: `<repo>` for a consumer, `<repo>@<input>` for a
    /// shared checkout.
    pub name: String,
    pub dir: PathBuf,
    /// `(repo, input)` of a shared checkout.
    pub shared: Option<(String, String)>,
}

impl Checkout {
    pub fn is_consumer(&self) -> bool {
        self.shared.is_none()
    }
}

/// One `--override-input <input_path> git+file://<dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    /// `common`, or a nested hop such as `common/zwanenzang`.
    pub input_path: String,
    pub checkout: String,
    pub dir: PathBuf,
}

impl Override {
    pub fn url(&self) -> String {
        format!("git+file://{}", self.dir.display())
    }
}

/// `common←swan-lake-common@common common/zwanenzang←zwanenzang@zwanenzang`,
/// the value of `SWAN_LAKE_OVERRIDES`.
pub fn overrides_summary(overrides: &[Override]) -> String {
    overrides
        .iter()
        .map(|o| format!("{}←{}", o.input_path, o.checkout))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A checkout whose name makes it override nothing that it is meant to
/// ([`Workspace::misnamed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Misnamed {
    /// A consumer by name whose repo `locker`'s lock has as the root
    /// inputs `inputs`, which no shared checkout overrides.
    NotOverridden {
        checkout: String,
        locker: String,
        inputs: Vec<String>,
    },
    /// A shared checkout `<repo>@<input>` whose input no checkout's lock has
    /// as a root input locked to the repo. `locked_as`: the checkouts that
    /// lock the repo as other root inputs that nothing overrides, with those
    /// inputs.
    OverridesNothing {
        checkout: String,
        repo: String,
        input: String,
        locked_as: Vec<(String, Vec<String>)>,
    },
}

impl Misnamed {
    /// The misnamed checkout.
    pub fn checkout(&self) -> &str {
        match self {
            Self::NotOverridden { checkout, .. } | Self::OverridesNothing { checkout, .. } => {
                checkout
            }
        }
    }

    /// Whether the checkout `name` is the misnamed one or, for
    /// [`Misnamed::NotOverridden`], the one whose lock makes it so.
    pub fn involves(&self, name: &str) -> bool {
        self.checkout() == name || self.row() == name
    }

    /// The checkout whose status row carries [`Misnamed::text`]: the one
    /// whose input is not overridden, else the shared checkout.
    pub fn row(&self) -> &str {
        match self {
            Self::NotOverridden { locker, .. } => locker,
            Self::OverridesNothing { checkout, .. } => checkout,
        }
    }

    /// The name `<repo>@<input>` the checkout should have: none when its repo
    /// is locked as several inputs, or as none.
    pub fn suggested_name(&self) -> Option<String> {
        let (repo, inputs): (&str, Vec<&String>) = match self {
            Self::NotOverridden {
                checkout, inputs, ..
            } => (checkout, inputs.iter().collect()),
            Self::OverridesNothing {
                repo, locked_as, ..
            } => {
                let mut all: Vec<&String> = locked_as.iter().flat_map(|(_, i)| i).collect();
                all.sort();
                all.dedup();
                (repo, all)
            }
        };
        match inputs.as_slice() {
            [input] => Some(format!("{repo}@{input}")),
            _ => None,
        }
    }

    /// What is wrong, without a fix: `swl env`'s and `swl status`'s warning
    /// and status's detail line.
    pub fn text(&self) -> String {
        match self {
            Self::NotOverridden {
                checkout,
                locker,
                inputs,
            } => {
                let (what, are, them) = match inputs.as_slice() {
                    [one] => (format!("input {one}"), "is", "it is"),
                    many => (format!("inputs {}", many.join(", ")), "are", "they are"),
                };
                format!(
                    "{locker}: {what} {are} locked to {checkout}, which is checked out here as \
                     the consumer {checkout}, so {them} not overridden"
                )
            }
            Self::OverridesNothing {
                checkout,
                repo,
                input,
                locked_as,
            } => format!(
                "{checkout} overrides nothing: no checkout locks {repo} as {input}{}",
                locked_as_note(locked_as)
            ),
        }
    }

    /// `git -C <dir> worktree move <dir> <ws>/<new>`, with `<repo>@<input>`
    /// for a name it cannot suggest.
    fn move_command(&self, ws: &Workspace) -> String {
        let dir = ws.root.join(self.checkout());
        let to = match self.suggested_name() {
            Some(name) => shell_quote(ws.root.join(name).as_os_str()),
            None => format!(
                "{}/{}@<input>",
                shell_quote(ws.root.as_os_str()),
                self.repo()
            ),
        };
        let dir = shell_quote(dir.as_os_str());
        format!("git -C {dir} worktree move {dir} {to}")
    }

    fn repo(&self) -> &str {
        match self {
            Self::NotOverridden { checkout, .. } => checkout,
            Self::OverridesNothing { repo, .. } => repo,
        }
    }

    /// Whether there is a name to move the checkout to: none for a shared
    /// checkout whose repo no checkout locks without an override.
    fn has_fix(&self) -> bool {
        !matches!(self, Self::OverridesNothing { locked_as, .. } if locked_as.is_empty())
    }

    /// `Fix: `, saying what `<input>` is when there is no name to suggest.
    fn fix_label(&self) -> &'static str {
        match self.suggested_name() {
            Some(_) => "Fix: ",
            None => "Fix, <input> the input it is to override: ",
        }
    }

    /// [`Misnamed::text`] with the fix: the move, `swl env`, then `direnv
    /// reload` in the other consumers, if any.
    pub fn warning(&self, ws: &Workspace) -> String {
        let text = self.text();
        if !self.has_fix() {
            return text;
        }
        let consumers: Vec<&str> = ws
            .checkouts
            .iter()
            .filter(|c| c.is_consumer() && c.name != self.checkout())
            .map(|c| c.name.as_str())
            .collect();
        let reload = match consumers.is_empty() {
            true => String::new(),
            false => format!(", then direnv reload in {}", consumers.join(", ")),
        };
        format!(
            "{text}. {}{} && swl env{reload}",
            self.fix_label(),
            self.move_command(ws),
        )
    }

    /// The refusal of `swl start` and `swl ws add`: for a checkout that
    /// `exists` already, [`Misnamed::text`] with the move; else that it
    /// would be misnamed, with the name to give it.
    pub fn refusal(&self, ws: &Workspace, exists: bool) -> String {
        if exists {
            let text = self.text();
            if !self.has_fix() {
                return text;
            }
            return format!(
                "{text}. {}{}, then rerun",
                self.fix_label(),
                self.move_command(ws)
            );
        }
        let name = match self.suggested_name() {
            _ if !self.has_fix() => String::new(),
            Some(name) => format!("; name the checkout {name}"),
            None => format!(
                "; name the checkout {}@<input>, <input> the input it is to override",
                self.repo()
            ),
        };
        match self {
            Self::NotOverridden {
                checkout,
                locker,
                inputs,
            } => {
                let (what, it) = match inputs.as_slice() {
                    [one] => (format!("its input {one}"), "it"),
                    many => (format!("its inputs {}", many.join(", ")), "them"),
                };
                format!(
                    "{checkout} would be a consumer, but {locker} locks {checkout} as {what}, \
                     and nothing would override {it}{name}"
                )
            }
            Self::OverridesNothing {
                checkout,
                repo,
                input,
                locked_as,
            } => format!(
                "{checkout} would override nothing: no checkout locks {repo} as {input}{}{name}",
                locked_as_note(locked_as)
            ),
        }
    }
}

/// ` (swan-lake locks it as common; nixos-config locks it as common, common-next)`.
fn locked_as_note(locked_as: &[(String, Vec<String>)]) -> String {
    if locked_as.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = locked_as
        .iter()
        .map(|(locker, inputs)| format!("{locker} locks it as {}", inputs.join(", ")))
        .collect();
    format!(" ({})", parts.join("; "))
}

/// Splits a checkout directory name; `None` for a consumer name.
pub fn parse_shared_name(name: &str) -> Result<Option<(String, String)>> {
    match name.split_once('@') {
        None => Ok(None),
        Some((repo, input))
            if !repo.is_empty() && !input.is_empty() && !input.contains(['@', '/']) =>
        {
            Ok(Some((repo.to_string(), input.to_string())))
        }
        Some(_) => bail!("{name:?} is not <repo>@<input>"),
    }
}

impl Workspace {
    /// The workspace's branch: the one its checkouts on a topic branch (not
    /// detached, not on their repo's base branch) are all on, as `swl start
    /// --branch B` and `swl start --from` leave them; else, with none or
    /// several, the name of its directory lower-cased, as `swl start` names
    /// branches (`SL-0123-short-name` gives `sl-0123-short-name`).
    pub fn branch(&self, config: &Config) -> Option<String> {
        let mut topics = BTreeSet::new();
        for c in &self.checkouts {
            let Some(on) = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) else {
                continue;
            };
            let repo = c
                .shared
                .as_ref()
                .map_or(c.name.as_str(), |(r, _)| r.as_str());
            let base = config.base_for(repo);
            if on != base.split_once('/').map_or(base, |(_, b)| b) {
                topics.insert(on);
            }
        }
        if topics.len() == 1 {
            return topics.pop_first();
        }
        self.root
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
    }

    /// Every direct subdirectory with a `flake.nix` is a checkout; dot
    /// directories are skipped.
    pub fn scan(root: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("workspace {}", root.display()))?;
        let mut checkouts = Vec::new();
        for (name, dir) in checkout_dirs(&root)? {
            let shared = parse_shared_name(&name)?;
            checkouts.push(Checkout { name, dir, shared });
        }
        let mut inputs = BTreeSet::new();
        for c in &checkouts {
            if let Some((_, input)) = &c.shared
                && !inputs.insert(input.as_str())
            {
                bail!(
                    "two checkouts in {} override the input {input:?}",
                    root.display()
                );
            }
        }
        Ok(Self { root, checkouts })
    }

    pub fn wrapper_dir(&self) -> PathBuf {
        self.root.join(WRAPPER_DIR)
    }

    fn shared_for_input(&self, input: &str) -> Option<&Checkout> {
        self.checkouts
            .iter()
            .find(|c| c.shared.as_ref().is_some_and(|(_, i)| i == input))
    }

    /// The checkout whose top directory is the flake directory `dir`.
    pub fn checkout_at(&self, dir: &Path) -> Option<&Checkout> {
        let dir = dir.canonicalize().ok()?;
        self.checkouts.iter().find(|c| c.dir == dir)
    }

    /// The checkouts named so that they override nothing they are meant to,
    /// from the checkouts' locks (`load`, called once per checkout):
    /// - a consumer by name whose repo another checkout's lock has as a root
    ///   input, not a `follows`, that no shared checkout overrides;
    /// - a shared checkout `<repo>@<input>` whose input no other checkout's
    ///   lock has as a root input locked to the repo, judged only once the
    ///   workspace has a consumer.
    ///
    /// Only root inputs count, as in hop derivation: a nested input counts
    /// through the lock of the checkout of the repo that declares it.
    pub fn misnamed(
        &self,
        config: &Config,
        load: &dyn Fn(&Checkout) -> Result<Option<Lock>>,
    ) -> Result<Vec<Misnamed>> {
        let mut locks = Vec::new();
        for c in &self.checkouts {
            if let Some(lock) = load(c)? {
                locks.push((c, lock));
            }
        }
        let overridden = |input: &str, repo: &str| {
            self.shared_for_input(input)
                .and_then(|c| c.shared.as_ref())
                .is_some_and(|(r, _)| r == repo)
        };
        // `(locker, inputs)` of the checkouts but `not` that lock `repo` as
        // root inputs.
        let locked_as = |repo: &str, not: &str| -> Vec<(String, Vec<String>)> {
            locks
                .iter()
                .filter(|(c, _)| c.name != not)
                .map(|(c, lock)| (c.name.clone(), root_inputs_locked_to(config, lock, repo)))
                .filter(|(_, inputs)| !inputs.is_empty())
                .collect()
        };
        let has_consumer = self.checkouts.iter().any(Checkout::is_consumer);
        let mut out = Vec::new();
        for c in &self.checkouts {
            match &c.shared {
                None => {
                    for (locker, mut inputs) in locked_as(&c.name, &c.name) {
                        inputs.retain(|i| !overridden(i, &c.name));
                        if !inputs.is_empty() {
                            out.push(Misnamed::NotOverridden {
                                checkout: c.name.clone(),
                                locker,
                                inputs,
                            });
                        }
                    }
                }
                Some((repo, input)) if has_consumer => {
                    let locked = locked_as(repo, &c.name);
                    if locked.iter().any(|(_, inputs)| inputs.contains(input)) {
                        continue;
                    }
                    let locked_as = locked
                        .into_iter()
                        .map(|(locker, mut inputs)| {
                            inputs.retain(|i| !overridden(i, repo));
                            (locker, inputs)
                        })
                        .filter(|(_, inputs)| !inputs.is_empty())
                        .collect();
                    out.push(Misnamed::OverridesNothing {
                        checkout: c.name.clone(),
                        repo: repo.clone(),
                        input: input.clone(),
                        locked_as,
                    });
                }
                Some(_) => {}
            }
        }
        Ok(out)
    }

    /// The overrides for the flake of checkout `target`, read from the
    /// checkouts' `flake.lock` files.
    pub fn overrides_for(&self, config: &Config, target: &Checkout) -> Result<Vec<Override>> {
        let Some(lock) = Lock::read(&target.dir)? else {
            return Ok(Vec::new());
        };
        self.derive_overrides(config, &target.name, &lock, &|c| Lock::read(&c.dir))
    }

    /// Hop derivation. A root input of the target that is not a `follows`, is
    /// named like a shared checkout's input and is locked to that checkout's
    /// repo is overridden. The walk then continues in that checkout's own
    /// lock, which Nix uses below the override: its inputs get the path prefix
    /// `<input>/`. Inputs that `follows` another, in either lock, are left to
    /// the follows. Only checkouts in the workspace are walked through, so a
    /// hop needs its intermediate repo checked out too.
    pub fn derive_overrides(
        &self,
        config: &Config,
        target: &str,
        target_lock: &Lock,
        load: &dyn Fn(&Checkout) -> Result<Option<Lock>>,
    ) -> Result<Vec<Override>> {
        let mut out = Vec::new();
        let mut chain = vec![target.to_string()];
        self.hops(
            config,
            target_lock,
            &target_lock.root,
            "",
            &BTreeSet::new(),
            &mut chain,
            load,
            &mut out,
        )?;
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn hops(
        &self,
        config: &Config,
        lock: &Lock,
        node_key: &str,
        prefix: &str,
        outer_follows: &BTreeSet<String>,
        chain: &mut Vec<String>,
        load: &dyn Fn(&Checkout) -> Result<Option<Lock>>,
        out: &mut Vec<Override>,
    ) -> Result<()> {
        let Some(node) = lock.node(node_key) else {
            return Ok(());
        };
        for (name, input) in &node.inputs {
            let InputRef::Node(key) = input else { continue };
            if outer_follows.contains(name) {
                continue;
            }
            let Some(checkout) = self.shared_for_input(name) else {
                continue;
            };
            let Some((repo, _)) = &checkout.shared else {
                continue;
            };
            if chain.contains(&checkout.name) {
                continue;
            }
            let Some(child) = lock.node(key) else {
                continue;
            };
            if !child.urls().iter().any(|u| config.url_names_repo(u, repo)) {
                continue;
            }
            let input_path = format!("{prefix}{name}");
            out.push(Override {
                input_path: input_path.clone(),
                checkout: checkout.name.clone(),
                dir: checkout.dir.clone(),
            });
            let follows: BTreeSet<String> = child
                .inputs
                .iter()
                .filter(|(_, i)| matches!(i, InputRef::Follows(_)))
                .map(|(n, _)| n.clone())
                .collect();
            if let Some(checkout_lock) = load(checkout)? {
                chain.push(checkout.name.clone());
                self.hops(
                    config,
                    &checkout_lock,
                    &checkout_lock.root,
                    &format!("{input_path}/"),
                    &follows,
                    chain,
                    load,
                    out,
                )?;
                chain.pop();
            }
        }
        Ok(())
    }
}

/// The root inputs of `lock`, not `follows`, locked to `repo`.
fn root_inputs_locked_to(config: &Config, lock: &Lock, repo: &str) -> Vec<String> {
    let Some(root) = lock.node(&lock.root) else {
        return Vec::new();
    };
    root.inputs
        .iter()
        .filter_map(|(name, input)| match input {
            InputRef::Node(key) => Some((name, lock.node(key)?)),
            InputRef::Follows(_) => None,
        })
        .filter(|(_, node)| node.urls().iter().any(|u| config.url_names_repo(u, repo)))
        .map(|(name, _)| name.clone())
        .collect()
}

/// The checkouts of the workspace at `root` as `(name, dir)`, sorted by
/// name: every direct subdirectory with a `flake.nix`, but dot directories.
pub fn checkout_dirs(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut checkouts = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("reading {}", root.display()))? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let dir = entry.path();
        if name.starts_with('.') || !dir.is_dir() || !dir.join("flake.nix").is_file() {
            continue;
        }
        checkouts.push((name, dir));
    }
    checkouts.sort();
    Ok(checkouts)
}

/// The directory of the flake a path flake reference names: the nearest
/// directory at or above `path` with a `flake.nix`, as Nix searches.
pub fn find_flake_dir(path: &Path) -> Option<PathBuf> {
    let mut dir = path.canonicalize().ok()?;
    if !dir.is_dir() {
        dir.pop();
    }
    loop {
        if dir.join("flake.nix").is_file() {
            return Some(dir);
        }
        if dir.join(".git").exists() || !dir.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn github(repo: &str) -> String {
        format!(
            r#"{{ "type": "github", "owner": "binarin", "repo": "{repo}", "rev": "r-{repo}" }}"#
        )
    }

    fn forgejo(repo: &str) -> String {
        format!(
            r#"{{ "type": "git", "url": "https://forgejo.lynx-lizard.ts.net/binarin/{repo}", "rev": "r-{repo}" }}"#
        )
    }

    /// Like swan-lake: common, a common-next that is not checked out, and
    /// root inputs that follow common's.
    fn consumer_lock() -> Lock {
        Lock::parse(&format!(
            r#"{{ "root": "root", "version": 7, "nodes": {{
              "root": {{ "inputs": {{
                "common": "common", "common-next": "common-next",
                "nixpkgs": ["common", "nixpkgs"], "zwanenzang": ["common", "zwanenzang"] }} }},
              "common": {{ "inputs": {{ "nixpkgs": "nixpkgs", "zwanenzang": "zwanenzang" }},
                           "locked": {common}, "original": {common} }},
              "common-next": {{ "inputs": {{ "zwanenzang": "zwanenzang_2" }},
                                "locked": {common}, "original": {common} }},
              "nixpkgs": {{ "locked": {nixpkgs}, "original": {nixpkgs} }},
              "zwanenzang": {{ "inputs": {{ "nixpkgs": ["common", "nixpkgs"] }},
                               "locked": {zw}, "original": {zw} }},
              "zwanenzang_2": {{ "locked": {zw}, "original": {zw} }}
            }} }}"#,
            common = github("swan-lake-common"),
            nixpkgs = github("nixpkgs"),
            zw = forgejo("zwanenzang"),
        ))
        .unwrap()
    }

    fn common_lock() -> Lock {
        Lock::parse(&format!(
            r#"{{ "root": "root", "version": 7, "nodes": {{
              "root": {{ "inputs": {{ "nixpkgs": "nixpkgs", "zwanenzang": "zwanenzang" }} }},
              "nixpkgs": {{ "locked": {nixpkgs}, "original": {nixpkgs} }},
              "zwanenzang": {{ "inputs": {{ "nixpkgs": ["nixpkgs"] }}, "locked": {zw}, "original": {zw} }}
            }} }}"#,
            nixpkgs = github("nixpkgs"),
            zw = forgejo("zwanenzang"),
        ))
        .unwrap()
    }

    fn workspace(names: &[&str]) -> Workspace {
        Workspace {
            root: PathBuf::from("/ws"),
            checkouts: names
                .iter()
                .map(|n| Checkout {
                    name: n.to_string(),
                    dir: PathBuf::from("/ws").join(n),
                    shared: parse_shared_name(n).unwrap(),
                })
                .collect(),
        }
    }

    fn derive(ws: &Workspace, target: &str, lock: &Lock, locks: BTreeMap<&str, Lock>) -> String {
        let locks = std::cell::RefCell::new(locks);
        let load = |c: &Checkout| Ok(locks.borrow_mut().remove(c.name.as_str()));
        let out = ws
            .derive_overrides(&Config::default(), target, lock, &load)
            .unwrap();
        overrides_summary(&out)
    }

    #[test]
    fn root_hop_only_for_checked_out_input() {
        let ws = workspace(&["swan-lake", "swan-lake-common@common"]);
        let s = derive(&ws, "swan-lake", &consumer_lock(), BTreeMap::new());
        assert_eq!(s, "common←swan-lake-common@common");
    }

    #[test]
    fn nested_hop_comes_from_the_checkout_lock() {
        let ws = workspace(&[
            "swan-lake",
            "swan-lake-common@common",
            "zwanenzang@zwanenzang",
        ]);
        let locks = BTreeMap::from([("swan-lake-common@common", common_lock())]);
        let s = derive(&ws, "swan-lake", &consumer_lock(), locks);
        // The root `zwanenzang` follows common/zwanenzang, and common-next
        // is not checked out, so neither gets an override of its own.
        assert_eq!(
            s,
            "common←swan-lake-common@common common/zwanenzang←zwanenzang@zwanenzang"
        );
    }

    #[test]
    fn no_hop_through_a_repo_that_is_not_checked_out() {
        let ws = workspace(&["swan-lake", "zwanenzang@zwanenzang"]);
        assert_eq!(
            derive(&ws, "swan-lake", &consumer_lock(), BTreeMap::new()),
            ""
        );
    }

    #[test]
    fn shared_checkout_as_target_gets_its_own_inputs() {
        let ws = workspace(&["swan-lake-common@common", "zwanenzang@zwanenzang"]);
        let s = derive(
            &ws,
            "swan-lake-common@common",
            &common_lock(),
            BTreeMap::new(),
        );
        assert_eq!(s, "zwanenzang←zwanenzang@zwanenzang");
    }

    #[test]
    fn input_locked_to_another_repo_is_not_overridden() {
        let ws = workspace(&["swan-lake", "nixpkgs-fork@common"]);
        assert_eq!(
            derive(&ws, "swan-lake", &consumer_lock(), BTreeMap::new()),
            ""
        );
    }

    #[test]
    fn follows_declared_by_the_outer_flake_win_over_the_checkout_lock() {
        // The consumer makes common's zwanenzang follow its own root input;
        // the checkout's lock still has it as a node of its own.
        let consumer = Lock::parse(&format!(
            r#"{{ "root": "root", "version": 7, "nodes": {{
              "root": {{ "inputs": {{ "common": "common", "zwanenzang": "zwanenzang" }} }},
              "common": {{ "inputs": {{ "zwanenzang": ["zwanenzang"] }}, "locked": {common} }},
              "zwanenzang": {{ "locked": {zw} }}
            }} }}"#,
            common = github("swan-lake-common"),
            zw = forgejo("zwanenzang"),
        ))
        .unwrap();
        let ws = workspace(&[
            "swan-lake",
            "swan-lake-common@common",
            "zwanenzang@zwanenzang",
        ]);
        let locks = BTreeMap::from([("swan-lake-common@common", common_lock())]);
        assert_eq!(
            derive(&ws, "swan-lake", &consumer, locks),
            "common←swan-lake-common@common zwanenzang←zwanenzang@zwanenzang"
        );
    }

    /// Like nixos-config: common alone, its nixpkgs following common's.
    fn nixos_lock() -> Lock {
        Lock::parse(&format!(
            r#"{{ "root": "root", "version": 7, "nodes": {{
              "root": {{ "inputs": {{ "common": "common", "nixpkgs": ["common", "nixpkgs"] }} }},
              "common": {{ "inputs": {{ "nixpkgs": "nixpkgs" }}, "locked": {common}, "original": {common} }},
              "nixpkgs": {{ "locked": {nixpkgs}, "original": {nixpkgs} }}
            }} }}"#,
            common = github("swan-lake-common"),
            nixpkgs = github("nixpkgs"),
        ))
        .unwrap()
    }

    /// The misnamed checkouts of a workspace of `names`, where nixos-config,
    /// swan-lake and swan-lake-common checkouts have their locks.
    fn misnamed(names: &[&str]) -> (Workspace, Vec<Misnamed>) {
        let ws = workspace(names);
        let load = |c: &Checkout| {
            Ok(match c.name.split('@').next().unwrap() {
                "nixos-config" => Some(nixos_lock()),
                "swan-lake" => Some(consumer_lock()),
                "swan-lake-common" => Some(common_lock()),
                _ => None,
            })
        };
        let found = ws.misnamed(&Config::default(), &load).unwrap();
        (ws, found)
    }

    #[test]
    fn misnamed_consumer_whose_repo_another_checkout_locks() {
        let (ws, found) = misnamed(&["nixos-config", "swan-lake-common"]);
        let [m] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(
            *m,
            Misnamed::NotOverridden {
                checkout: "swan-lake-common".into(),
                locker: "nixos-config".into(),
                inputs: vec!["common".into()],
            }
        );
        assert_eq!(m.row(), "nixos-config");
        assert!(m.involves("nixos-config") && m.involves("swan-lake-common"));
        assert_eq!(
            m.text(),
            "nixos-config: input common is locked to swan-lake-common, which is checked out \
             here as the consumer swan-lake-common, so it is not overridden"
        );
        assert_eq!(
            m.warning(&ws),
            format!(
                "{}. Fix: git -C /ws/swan-lake-common worktree move /ws/swan-lake-common \
                 /ws/swan-lake-common@common && swl env, then direnv reload in nixos-config",
                m.text()
            )
        );
        assert_eq!(
            m.refusal(&ws, false),
            "swan-lake-common would be a consumer, but nixos-config locks swan-lake-common as \
             its input common, and nothing would override it; name the checkout \
             swan-lake-common@common"
        );
        assert_eq!(
            m.refusal(&ws, true),
            format!(
                "{}. Fix: git -C /ws/swan-lake-common worktree move /ws/swan-lake-common \
                 /ws/swan-lake-common@common, then rerun",
                m.text()
            )
        );
    }

    #[test]
    fn misnamed_shared_checkout_whose_input_no_checkout_locks() {
        let (ws, found) = misnamed(&["nixos-config", "swan-lake-common@extra"]);
        let [m] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(
            *m,
            Misnamed::OverridesNothing {
                checkout: "swan-lake-common@extra".into(),
                repo: "swan-lake-common".into(),
                input: "extra".into(),
                locked_as: vec![("nixos-config".into(), vec!["common".into()])],
            }
        );
        assert_eq!(m.row(), "swan-lake-common@extra");
        assert!(!m.involves("nixos-config"));
        assert_eq!(
            m.text(),
            "swan-lake-common@extra overrides nothing: no checkout locks swan-lake-common as \
             extra (nixos-config locks it as common)"
        );
        assert_eq!(
            m.refusal(&ws, false),
            "swan-lake-common@extra would override nothing: no checkout locks swan-lake-common \
             as extra (nixos-config locks it as common); name the checkout \
             swan-lake-common@common"
        );
        assert!(
            m.warning(&ws).ends_with(
                "Fix: git -C /ws/swan-lake-common@extra worktree move \
                 /ws/swan-lake-common@extra /ws/swan-lake-common@common && swl env, then \
                 direnv reload in nixos-config"
            ),
            "{}",
            m.warning(&ws)
        );

        // Its input already overridden by another checkout: no name to give.
        let (ws, found) = misnamed(&[
            "nixos-config",
            "swan-lake-common@common",
            "swan-lake-common@extra",
        ]);
        let [m] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(
            m.warning(&ws),
            "swan-lake-common@extra overrides nothing: no checkout locks swan-lake-common as \
             extra"
        );
        assert_eq!(
            m.refusal(&ws, false),
            m.warning(&ws).replace("overrides", "would override")
        );
    }

    #[test]
    fn misnamed_repo_locked_as_several_inputs_gets_no_name() {
        let (ws, found) = misnamed(&["swan-lake", "swan-lake-common"]);
        let [m] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(m.suggested_name(), None);
        assert_eq!(
            m.text(),
            "swan-lake: inputs common, common-next are locked to swan-lake-common, which is \
             checked out here as the consumer swan-lake-common, so they are not overridden"
        );
        assert!(
            m.warning(&ws).ends_with(
                "so they are not overridden. Fix, <input> the input it is to override: git -C \
                 /ws/swan-lake-common worktree move /ws/swan-lake-common \
                 /ws/swan-lake-common@<input> && swl env, then direnv reload in swan-lake"
            ),
            "{}",
            m.warning(&ws)
        );
        assert!(
            m.refusal(&ws, false).ends_with(
                "as its inputs common, common-next, and nothing would override them; name the \
                 checkout swan-lake-common@<input>, <input> the input it is to override"
            ),
            "{}",
            m.refusal(&ws, false)
        );

        // One of them overridden: the other is still not.
        let (_, found) = misnamed(&["swan-lake", "swan-lake-common", "swan-lake-common@common"]);
        let [m] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(
            m.suggested_name().as_deref(),
            Some("swan-lake-common@common-next")
        );
    }

    #[test]
    fn misnamed_counts_a_nested_input_through_the_checkout_lock() {
        let (_, found) = misnamed(&[
            "swan-lake",
            "swan-lake-common@common",
            "zwanenzang@zwanenzang",
        ]);
        // common-next is not checked out: nothing names swan-lake-common as
        // a consumer, so it is not this check's business.
        assert_eq!(found, []);
        let (_, found) = misnamed(&["swan-lake", "swan-lake-common@common", "zwanenzang"]);
        assert_eq!(
            found,
            [Misnamed::NotOverridden {
                checkout: "zwanenzang".into(),
                locker: "swan-lake-common@common".into(),
                inputs: vec!["zwanenzang".into()],
            }]
        );
        // Locked by a shared checkout alone (itself overriding nothing
        // then): no other consumer to reload.
        let (ws, found) = misnamed(&["swan-lake-common@common", "zwanenzang"]);
        let [_, m @ Misnamed::NotOverridden { .. }] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(
            m.warning(&ws),
            format!(
                "{}. Fix: git -C /ws/zwanenzang worktree move /ws/zwanenzang \
                 /ws/zwanenzang@zwanenzang && swl env",
                m.text()
            )
        );
    }

    #[test]
    fn misnamed_ignores_follows() {
        // swan-lake's root zwanenzang and nixpkgs follow common's.
        let (_, found) = misnamed(&["swan-lake", "zwanenzang"]);
        assert_eq!(found, []);
        let (_, found) = misnamed(&["nixos-config", "nixpkgs@nixpkgs"]);
        assert_eq!(
            found,
            [Misnamed::OverridesNothing {
                checkout: "nixpkgs@nixpkgs".into(),
                repo: "nixpkgs".into(),
                input: "nixpkgs".into(),
                locked_as: Vec::new(),
            }]
        );
    }

    #[test]
    fn misnamed_leaves_a_plain_consumer_alone() {
        for names in [
            &["swan-lake"][..],
            &["swan-lake-common"],
            &["nixos-config", "swan-lake-common@common"],
            // No consumer yet: a shared checkout is not judged.
            &["swan-lake-common@extra"],
        ] {
            assert_eq!(misnamed(names).1, [], "{names:?}");
        }
    }

    #[test]
    fn shared_names() {
        assert_eq!(parse_shared_name("swan-lake").unwrap(), None);
        assert_eq!(
            parse_shared_name("swan-lake-common@common-next-disko").unwrap(),
            Some(("swan-lake-common".into(), "common-next-disko".into()))
        );
        assert!(parse_shared_name("@common").is_err());
        assert!(parse_shared_name("a@b@c").is_err());
    }
}
