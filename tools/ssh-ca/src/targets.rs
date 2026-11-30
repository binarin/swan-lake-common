//! Turn `--target`, `--cartesian` and `--principal` arguments into the
//! principal set of one certificate: the targets' principals, resolved through
//! a manifest or as default principals, united with the `--principal` values,
//! which are taken as given.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use crate::policy::{Manifest, validate_principal};

/// Upper bound on expanded machine/account pairs and on certificate principals.
pub const MAX_TARGETS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    pub machine: String,
    pub account: String,
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.machine, self.account)
    }
}

fn validate_name(kind: &str, s: &str) -> Result<()> {
    if s.is_empty()
        || s.chars()
            .any(|c| c.is_whitespace() || c == ',' || c == '/' || c.is_control())
    {
        bail!("invalid {kind} name `{s}`");
    }
    Ok(())
}

pub fn parse_target(s: &str) -> Result<Target> {
    let Some((machine, account)) = s.split_once('/') else {
        bail!("invalid target `{s}`: expected MACHINE/ACCOUNT");
    };
    validate_name("machine", machine)?;
    validate_name("account", account)?;
    Ok(Target {
        machine: machine.to_string(),
        account: account.to_string(),
    })
}

fn split_list(kind: &str, s: &str) -> Result<Vec<String>> {
    let items: Vec<String> = s.split(',').map(str::to_string).collect();
    for item in &items {
        validate_name(kind, item)?;
    }
    Ok(items)
}

/// Union of explicit targets and each `--cartesian MACHINES ACCOUNTS` group,
/// expanded independently: groups never multiply with each other.
pub fn expand(targets: &[String], cartesian: &[Vec<String>]) -> Result<BTreeSet<Target>> {
    let mut out = BTreeSet::new();
    let push = |t: Target, out: &mut BTreeSet<Target>| -> Result<()> {
        out.insert(t);
        if out.len() > MAX_TARGETS {
            bail!("more than {MAX_TARGETS} targets requested");
        }
        Ok(())
    };
    for t in targets {
        push(parse_target(t)?, &mut out)?;
    }
    for group in cartesian {
        let [machines, accounts] = group.as_slice() else {
            bail!("--cartesian takes exactly MACHINES and ACCOUNTS");
        };
        let machines = split_list("machine", machines)?;
        let accounts = split_list("account", accounts)?;
        if machines.len().saturating_mul(accounts.len()) > MAX_TARGETS {
            bail!(
                "--cartesian {} {}: more than {MAX_TARGETS} targets",
                group[0],
                group[1]
            );
        }
        for m in &machines {
            for a in &accounts {
                push(
                    Target {
                        machine: m.clone(),
                        account: a.clone(),
                    },
                    &mut out,
                )?;
            }
        }
    }
    Ok(out)
}

/// How one requested target is satisfied.
#[derive(Debug, Clone)]
pub struct Grant {
    pub target: Target,
    pub principal: String,
    /// Server-side options attached to this principal, such as a forced command.
    pub options: Option<String>,
    /// True when the target has no scoped default principal.
    pub legacy: bool,
}

/// How the requested targets are satisfied.
#[derive(Debug, Clone)]
pub struct TargetResolution {
    pub grants: Vec<Grant>,
    /// Whether a manifest backed the resolution.
    pub from_manifest: bool,
}

#[derive(Debug, Clone)]
pub struct Resolution {
    /// `--principal` values, deduplicated and sorted; nothing is inferred from them.
    pub explicit: Vec<String>,
    /// `None` when no target was requested.
    pub targets: Option<TargetResolution>,
}

impl Resolution {
    /// Validates the explicit principals and bounds the certificate's principal set.
    pub fn new(explicit: &[String], targets: Option<TargetResolution>) -> Result<Resolution> {
        let mut set = BTreeSet::new();
        for p in explicit {
            validate_principal(p)?;
            set.insert(p.clone());
        }
        let resolution = Resolution {
            explicit: set.into_iter().collect(),
            targets,
        };
        if resolution.principals().len() > MAX_TARGETS {
            bail!("more than {MAX_TARGETS} principals requested");
        }
        Ok(resolution)
    }

    /// Deduplicated, sorted certificate principals: the explicit ones and the
    /// targets' grants.
    pub fn principals(&self) -> Vec<String> {
        let granted = self
            .targets
            .iter()
            .flat_map(|t| t.grants.iter().map(|g| g.principal.clone()));
        let set: BTreeSet<String> = self.explicit.iter().cloned().chain(granted).collect();
        set.into_iter().collect()
    }
}

pub fn resolve_default_principals(targets: &BTreeSet<Target>) -> Result<TargetResolution> {
    let grants = targets
        .iter()
        .map(|t| {
            let principal = format!("{}--{}", t.machine, t.account);
            validate_principal(&principal)?;
            Ok(Grant {
                target: t.clone(),
                principal,
                options: None,
                legacy: false,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(TargetResolution {
        grants,
        from_manifest: false,
    })
}

/// Each target must be in the manifest. Its scoped default principal is
/// preferred; otherwise its first accepted principal is used, which is
/// typically shared with other machines.
pub fn resolve_manifest(
    manifest: &Manifest,
    targets: &BTreeSet<Target>,
) -> Result<TargetResolution> {
    let mut unknown = Vec::new();
    let mut grants = Vec::new();
    for t in targets {
        let Some(account) = manifest
            .machines
            .get(&t.machine)
            .and_then(|accounts| accounts.get(&t.account))
        else {
            unknown.push(t.to_string());
            continue;
        };
        let (principal, legacy) = match &account.default_principal {
            Some(p) => (p.clone(), false),
            None => match account.principals.first() {
                Some(p) => (p.name.clone(), true),
                None => bail!("target {t} accepts no certificate principals"),
            },
        };
        let options = account
            .principals
            .iter()
            .find(|p| p.name == principal)
            .and_then(|p| p.options.clone());
        grants.push(Grant {
            target: t.clone(),
            principal,
            options,
            legacy,
        });
    }
    if !unknown.is_empty() {
        bail!("targets not in the manifest: {}", unknown.join(", "));
    }
    Ok(TargetResolution {
        grants,
        from_manifest: true,
    })
}

/// Every manifest target that accepts each principal, with its options.
pub fn acceptance(
    manifest: &Manifest,
    principals: &[String],
) -> BTreeMap<String, Vec<(Target, Option<String>)>> {
    let mut out: BTreeMap<String, Vec<(Target, Option<String>)>> =
        principals.iter().map(|p| (p.clone(), Vec::new())).collect();
    for (machine, accounts) in &manifest.machines {
        for (account, acc) in accounts {
            for p in &acc.principals {
                if let Some(list) = out.get_mut(&p.name) {
                    list.push((
                        Target {
                            machine: machine.clone(),
                            account: account.clone(),
                        },
                        p.options.clone(),
                    ));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn cartesian_groups_expand_independently() {
        let got = expand(
            &s(&["server-d/root"]),
            &[
                s(&["server-a,server-b", "binarin,root"]),
                s(&["server-c", "deploy"]),
            ],
        )
        .unwrap();
        let got: Vec<String> = got.iter().map(|t| t.to_string()).collect();
        assert_eq!(
            got,
            s(&[
                "server-a/binarin",
                "server-a/root",
                "server-b/binarin",
                "server-b/root",
                "server-c/deploy",
                "server-d/root",
            ])
        );
    }

    #[test]
    fn duplicates_collapse() {
        let got = expand(&s(&["a/root", "a/root"]), &[s(&["a", "root,root"])]).unwrap();
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn bad_targets_rejected() {
        for bad in ["a", "/root", "a/", "a/b/c", "a b/root", "a,b/root"] {
            assert!(parse_target(bad).is_err(), "{bad}");
        }
        assert!(expand(&[], &[s(&["a,", "root"])]).is_err());
    }

    #[test]
    fn expansion_is_bounded() {
        let machines: Vec<String> = (0..20).map(|i| format!("m{i}")).collect();
        let users: Vec<String> = (0..20).map(|i| format!("u{i}")).collect();
        let err = expand(&[], &[vec![machines.join(","), users.join(",")]]).unwrap_err();
        assert!(err.to_string().contains("more than"));
    }

    #[test]
    fn explicit_principals_validated_and_deduplicated() {
        let r = Resolution::new(&s(&["b", "a", "b"]), None).unwrap();
        assert_eq!(r.explicit, s(&["a", "b"]));
        assert_eq!(r.principals(), s(&["a", "b"]));
        assert!(Resolution::new(&s(&["a b"]), None).is_err());
        assert!(Resolution::new(&s(&["a,b"]), None).is_err());
    }

    #[test]
    fn explicit_principals_unite_with_target_grants() {
        let targets = expand(&s(&["a/root", "b/root"]), &[]).unwrap();
        let grants = resolve_default_principals(&targets).unwrap();
        let r = Resolution::new(&s(&["root", "a--root"]), Some(grants)).unwrap();
        assert_eq!(r.explicit, s(&["a--root", "root"]));
        assert_eq!(r.principals(), s(&["a--root", "b--root", "root"]));
    }

    #[test]
    fn principal_union_is_bounded() {
        let machines: Vec<String> = (0..200).map(|i| format!("m{i}")).collect();
        let targets = expand(&[], &[vec![machines.join(","), "root".to_string()]]).unwrap();
        let grants = resolve_default_principals(&targets).unwrap();
        let explicit: Vec<String> = (0..100).map(|i| format!("p{i}")).collect();
        let err = Resolution::new(&explicit, Some(grants.clone())).unwrap_err();
        assert!(err.to_string().contains("more than"), "{err}");
        // Explicit principals that the grants already carry do not count twice.
        let overlapping: Vec<String> = (0..100).map(|i| format!("m{i}--root")).collect();
        assert_eq!(
            Resolution::new(&overlapping, Some(grants))
                .unwrap()
                .principals()
                .len(),
            200
        );
    }
}
