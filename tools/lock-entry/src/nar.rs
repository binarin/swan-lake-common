//! The `narHash` of a source tree, computed from the tar that `git archive`
//! makes of it.
//!
//! The source of a `github:` input is the tarball that GitHub makes with
//! `git archive`, so reading the same format gives the same tree, with
//! `export-ignore` and `export-subst` applied. A `%h` or `%d` in an
//! `export-subst` file depends on the repository and can still differ.

use std::{collections::BTreeMap, io::Read};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub enum Tree {
    File { executable: bool, data: Vec<u8> },
    Symlink(Vec<u8>),
    Directory(BTreeMap<Vec<u8>, Tree>),
}

impl Tree {
    pub fn from_tar(tar: impl Read) -> Result<Self> {
        let mut root = Tree::Directory(BTreeMap::new());
        for entry in tar::Archive::new(tar).entries()? {
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            let tree = if kind.is_pax_global_extensions() {
                continue; // The commit ID, which git archive notes there.
            } else if kind.is_dir() {
                Tree::Directory(BTreeMap::new())
            } else if kind.is_symlink() {
                let target = entry.link_name_bytes().context("a symlink has no target")?;
                Tree::Symlink(target.into_owned())
            } else if kind.is_file() {
                let mut data = Vec::new();
                entry.read_to_end(&mut data)?;
                Tree::File {
                    executable: entry.header().mode()? & 0o100 != 0,
                    data,
                }
            } else {
                bail!("the archive has an entry of type {kind:?}");
            };
            root.insert(&entry.path_bytes(), tree)?;
        }
        Ok(root)
    }

    fn insert(&mut self, path: &[u8], tree: Tree) -> Result<()> {
        let path = path.strip_suffix(b"/").unwrap_or(path);
        let mut names: Vec<&[u8]> = path.split(|b| *b == b'/').collect();
        let last = names.pop().unwrap_or_default();
        let mut at = self;
        for name in names {
            at = match at {
                Tree::Directory(entries) => entries.get_mut(name),
                _ => None,
            }
            .context("an archive entry is outside the archived directories")?;
        }
        let Tree::Directory(entries) = at else {
            bail!("an archive entry is below a file");
        };
        ensure!(
            !matches!(last, b"" | b"." | b".."),
            "an archive entry has no proper name"
        );
        ensure!(
            entries.insert(last.to_vec(), tree).is_none(),
            "an archive entry is there twice"
        );
        Ok(())
    }

    /// The contents of a regular file at the top.
    pub fn file(&self, name: &str) -> Option<&[u8]> {
        match self {
            Tree::Directory(entries) => match entries.get(name.as_bytes())? {
                Tree::File { data, .. } => Some(data),
                _ => None,
            },
            _ => None,
        }
    }

    /// The hash as `flake.lock` has it.
    pub fn nar_hash(&self) -> String {
        let mut hash = Sha256::new();
        string(&mut hash, b"nix-archive-1");
        self.write(&mut hash);
        format!("sha256-{}", BASE64_STANDARD.encode(hash.finalize()))
    }

    fn write(&self, out: &mut Sha256) {
        strings(out, &[b"(", b"type"]);
        match self {
            Tree::File { executable, data } => {
                strings(out, &[b"regular"]);
                if *executable {
                    strings(out, &[b"executable", b""]);
                }
                strings(out, &[b"contents", data]);
            }
            Tree::Symlink(target) => strings(out, &[b"symlink", b"target", target]),
            Tree::Directory(entries) => {
                strings(out, &[b"directory"]);
                for (name, tree) in entries {
                    strings(out, &[b"entry", b"(", b"name", name, b"node"]);
                    tree.write(out);
                    strings(out, &[b")"]);
                }
            }
        }
        strings(out, &[b")"]);
    }
}

fn strings(out: &mut Sha256, all: &[&[u8]]) {
    for s in all {
        string(out, s);
    }
}

/// A NAR string: its length, then its bytes, padded with zeros to a multiple
/// of eight.
fn string(out: &mut Sha256, s: &[u8]) {
    out.update((s.len() as u64).to_le_bytes());
    out.update(s);
    out.update(&[0; 8][..s.len().wrapping_neg() % 8]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar(entries: &[(impl AsRef<[u8]>, tar::EntryType, u32, &str)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (path, kind, mode, data) in entries {
            let path = path.as_ref();
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(*kind);
            header.set_mode(*mode);
            header.as_mut_bytes()[..path.len()].copy_from_slice(path);
            let mut data = data.as_bytes();
            if kind.is_symlink() {
                header.as_mut_bytes()[157..157 + data.len()].copy_from_slice(data);
                data = b"";
            }
            header.set_size(data.len() as u64);
            header.set_cksum();
            tar.append(&header, data).unwrap();
        }
        tar.into_inner().unwrap()
    }

    const DIR: tar::EntryType = tar::EntryType::Directory;
    const FILE: tar::EntryType = tar::EntryType::Regular;

    /// The expected hash is `nix hash path` of the same tree.
    #[test]
    fn hashes_as_nix_does() {
        let tree = Tree::from_tar(&*tar(&[
            ("a.b", FILE, 0o664, "text\n"),
            ("a/", DIR, 0o775, ""),
            ("a/run", FILE, 0o775, "12345678"),
            ("empty", FILE, 0o664, ""),
            ("link", tar::EntryType::Symlink, 0o777, "a/run"),
        ]))
        .unwrap();
        assert_eq!(
            tree.nar_hash(),
            "sha256-cH2gFOjrbOO6GtneSmpmpT/wbTw1NZK4VNS5bzDgmng="
        );
    }

    /// In memory, as some file systems refuse such a name. The expected hash
    /// is also `nix-hash`'s.
    #[test]
    fn names_need_not_be_utf_8() {
        let tree = Tree::from_tar(&*tar(&[(b"caf\xe9", FILE, 0o664, "latin1")])).unwrap();
        assert_eq!(
            tree.nar_hash(),
            "sha256-o0QjlKtg/9KlD3r4AR1dSJlVVl8HEUXJaB4O6j+kWMQ="
        );
    }

    #[test]
    fn odd_archives_are_refused() {
        for entries in [
            &[("../x", FILE, 0o664, "")][..],
            &[("..", FILE, 0o664, "")],
            &[("/x", FILE, 0o664, "")],
            &[("x", FILE, 0o664, ""), ("x", FILE, 0o664, "")],
            &[("x", FILE, 0o664, ""), ("x/y", FILE, 0o664, "")],
            &[("x", tar::EntryType::Fifo, 0o664, "")],
        ] {
            assert!(Tree::from_tar(&*tar(entries)).is_err(), "{entries:?}");
        }
    }
}
