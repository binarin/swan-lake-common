//! PGP recipients: the keyring check before sops in `encrypt` and
//! `machine add`, the import of committed public keys (`SECRETCTL_PGP_KEYS`)
//! after a yes on the terminal, and the committed-key check of `--dry-run`.
//! Uses real `gpg` with throwaway GNUPGHOMEs, real `sops` and `age`, and a
//! pseudo-terminal as stdin where the prompt is answered.
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::{
    fs,
    io::Write,
    os::fd::{FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);
const PLAINTEXT: &[u8] = b"secret bytes\0\xff\n";
const PROMPT: &str = "Import it into the keyring of";

/// A Git worktree whose `secrets/values` grants age key `a` and the PGP
/// recipient record `secrets/keys/admin.pgp-key` (written by `pgp_recipient`).
/// `keygen/` is the GNUPGHOME that makes test keys, `gnupg/` the caller's
/// keyring and `pgp-keys/` the committed keys.
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "secretctl-pgp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("secrets/values")).unwrap();
        fs::create_dir_all(path.join("home")).unwrap();
        fs::create_dir_all(path.join("pgp-keys")).unwrap();
        for home in ["keygen", "gnupg"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path.join(home))
                .unwrap();
        }
        let f = Self(path);
        git(&f.0, &["init", "-q"]);
        let identity = f.p("identities/a.identity");
        fs::create_dir_all(identity.parent().unwrap()).unwrap();
        let out = Command::new("age-keygen")
            .arg("-pq=false")
            .arg("-o")
            .arg(&identity)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let out = Command::new("age-keygen")
            .arg("-y")
            .arg(&identity)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        f.put("secrets/keys/a.age-key", &out.stdout);
        f.link("../keys/a.age-key", "secrets/values/a.age-key");
        f.link("../keys/admin.pgp-key", "secrets/values/admin.pgp-key");
        f.put(
            ".gitignore",
            b"/identities/\n/home/\n/keygen/\n/gnupg/\n/pgp-keys/\n/bin/\n/*.log\n",
        );
        f
    }
    fn p(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }
    fn put(&self, relative: &str, bytes: &[u8]) {
        let p = self.p(relative);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }
    fn link(&self, to: &str, relative: &str) {
        let p = self.p(relative);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        symlink(to, p).unwrap();
    }
    /// The recipient record: fingerprint line, then a label.
    fn pgp_recipient(&self, fingerprint: &str) {
        self.put(
            "secrets/keys/admin.pgp-key",
            format!("{}\nadmin@test.invalid", fingerprint.to_lowercase()).as_bytes(),
        );
    }
    fn gpg(&self, home: &str) -> Command {
        let mut c = Command::new("gpg");
        c.env("GNUPGHOME", self.p(home)).args([
            "--batch",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
        ]);
        c
    }
    /// A new key in `keygen/`: ed25519 certify/sign primary key plus, with
    /// `encrypt`, a cv25519 encryption subkey. Returns its fingerprint.
    fn generate(&self, uid: &str, encrypt: bool) -> String {
        self.generate_with(&[], uid, encrypt.then_some("never"))
    }
    /// Like `generate` with `encrypt`, but made on 2020-01-01 with an
    /// encryption subkey that expired a day later.
    fn generate_expired(&self, uid: &str) -> String {
        self.generate_with(
            &["--faked-system-time", "20200101T000000!"],
            uid,
            Some("1d"),
        )
    }
    fn generate_with(&self, gpg_args: &[&str], uid: &str, encrypt_expiry: Option<&str>) -> String {
        run(self.gpg("keygen").args(gpg_args).args([
            "--quick-gen-key",
            uid,
            "ed25519",
            "cert,sign",
            "never",
        ]));
        let listing = run(self
            .gpg("keygen")
            .args(["--with-colons", "--list-keys", uid]));
        let fingerprint = String::from_utf8(listing.stdout)
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("fpr:::::::::"))
            .unwrap()
            .trim_end_matches(':')
            .to_owned();
        if let Some(expiry) = encrypt_expiry {
            run(self.gpg("keygen").args(gpg_args).args([
                "--quick-add-key",
                &fingerprint,
                "cv25519",
                "encr",
                expiry,
            ]));
        }
        fingerprint
    }
    /// The revocation certificate gpg made with key `fingerprint` in
    /// `keygen/`, armored and ready to import.
    fn revocation_certificate(&self, fingerprint: &str) -> Vec<u8> {
        let stored =
            fs::read_to_string(self.p(&format!("keygen/openpgp-revocs.d/{fingerprint}.rev")))
                .unwrap();
        // gpg puts a colon before the armor header against accidental use.
        stored.replace("\n:-----", "\n-----").into_bytes()
    }
    /// Revokes key `fingerprint` in `keygen/`.
    fn revoke(&self, fingerprint: &str) {
        self.put("revocation.asc", &self.revocation_certificate(fingerprint));
        run(self
            .gpg("keygen")
            .arg("--import")
            .arg(self.p("revocation.asc")));
    }
    fn export(&self, fingerprint: &str) -> Vec<u8> {
        run(self
            .gpg("keygen")
            .args(["--armor", "--export", fingerprint]))
        .stdout
    }
    fn export_secret(&self, fingerprint: &str) -> Vec<u8> {
        run(self
            .gpg("keygen")
            .args(["--armor", "--export-secret-keys", fingerprint]))
        .stdout
    }
    /// Commits `armored` as `pgp-keys/<name>.asc`; returns its path.
    fn commit_key(&self, name: &str, armored: &[u8]) -> PathBuf {
        let path = self.p(&format!("pgp-keys/{name}.asc"));
        fs::write(&path, armored).unwrap();
        path
    }
    fn in_keyring(&self, fingerprint: &str) -> bool {
        let out = self
            .gpg("gnupg")
            .args(["--with-colons", "--list-keys", fingerprint])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("fpr:::::::::{fingerprint}:"))
    }
    /// secretctl with a hermetic environment: the caller's keyring is
    /// `gnupg/`, committed keys are in `pgp-keys/`.
    fn secretctl(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_secretctl"));
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"SOPS_") {
                c.env_remove(key);
            }
        }
        c.current_dir(&self.0)
            .env("HOME", self.p("home"))
            .env("XDG_CONFIG_HOME", self.p("home/.config"))
            .env("GNUPGHOME", self.p("gnupg"))
            .env("SOPS_AGE_KEY_FILE", self.p("identities/a.identity"))
            .env("SECRETCTL_PGP_KEYS", self.p("pgp-keys"));
        c
    }
    fn encrypt(&self) -> Command {
        let mut c = self.secretctl();
        c.args(["encrypt", "--root", "secrets", "secrets/values"]);
        c
    }
    fn dry_run(&self) -> Command {
        let mut c = self.secretctl();
        c.args([
            "encrypt",
            "--dry-run",
            "--root",
            "secrets",
            "secrets/values",
        ]);
        c
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for home in ["keygen", "gnupg"] {
            let _ = Command::new("gpgconf")
                .env("GNUPGHOME", self.p(home))
                .args(["--kill", "all"])
                .output();
        }
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn git(path: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args([
            "-c",
            "user.name=secretctl test",
            "-c",
            "user.email=secretctl@test.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}
fn run(command: &mut Command) -> Output {
    let out = command.stdin(Stdio::null()).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    out
}
fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}
fn stderr_text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn without_terminal(command: &mut Command) -> Output {
    command.stdin(Stdio::null()).output().unwrap()
}
/// Runs `command` with a pseudo-terminal as stdin on which `answer` is typed.
fn with_terminal(command: &mut Command, answer: &[u8]) -> Output {
    let (mut master, slave) = {
        let (mut master, mut slave) = (0, 0);
        // SAFETY: openpty only writes the two descriptors; name, termios and
        // winsize may be null.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: openpty succeeded, so both are new descriptors owned here.
        unsafe { (fs::File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
    };
    master.write_all(answer).unwrap();
    let out = command
        .stdin(slave)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    drop(master);
    out
}
fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn pgp_fingerprints(path: &Path) -> Vec<String> {
    json(path)["sops"]["pgp"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["fp"].as_str().unwrap().to_owned())
        .collect()
}
fn decrypts_to(f: &Fixture, path: &Path, expected: &[u8]) {
    let out = Command::new("sops")
        .env("SOPS_AGE_KEY_FILE", f.p("identities/a.identity"))
        .args(["--config", "/dev/null", "decrypt"])
        .args(["--input-type", "binary", "--output-type", "binary"])
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(out.stdout, expected);
}

#[test]
fn missing_key_is_imported_after_yes_and_encrypt_succeeds() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    f.commit_key(&fingerprint, &f.export(&fingerprint));
    f.pgp_recipient(&fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    assert!(!f.in_keyring(&fingerprint));
    let out = with_terminal(&mut f.encrypt(), b"y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let stderr = stderr_text(&out);
    assert!(
        stderr.contains(&format!(
            "the GPG keyring has no usable public key for PGP recipient {fingerprint}"
        )) && stderr.contains("user ID: Admin <admin@test.invalid>")
            && stderr.contains(PROMPT),
        "{stderr}"
    );
    assert!(f.in_keyring(&fingerprint));
    let file = f.p("secrets/values/secret");
    assert_eq!(pgp_fingerprints(&file), std::slice::from_ref(&fingerprint));
    decrypts_to(&f, &file, PLAINTEXT);
    // Now present: a re-key for a new recipient asks nothing.
    let b = Command::new("age-keygen")
        .arg("-pq=false")
        .output()
        .unwrap();
    let b = String::from_utf8(b.stdout).unwrap();
    let b = b
        .lines()
        .find_map(|l| l.strip_prefix("# public key: "))
        .unwrap();
    f.put("secrets/keys/b.age-key", format!("{b}\n").as_bytes());
    f.link("../keys/b.age-key", "secrets/values/b.age-key");
    let out = without_terminal(&mut f.encrypt());
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!stderr_text(&out).contains(PROMPT), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("secrets/values/secret: rotate +age:"));
    assert_eq!(pgp_fingerprints(&file), [fingerprint]);
}

#[test]
fn declined_or_without_terminal_is_refused_with_the_import_command() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    let committed = f.commit_key(&fingerprint, &f.export(&fingerprint));
    f.pgp_recipient(&fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    let hint = format!("import it with `gpg --import {}`", committed.display());
    for (out, reason, prompted) in [
        (with_terminal(&mut f.encrypt(), b"n\n"), "(declined)", true),
        (with_terminal(&mut f.encrypt(), b"\n"), "(declined)", true),
        (
            without_terminal(&mut f.encrypt()),
            "(stdin is not a terminal to ask)",
            false,
        ),
    ] {
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(out.stdout.is_empty(), "{}", text(&out));
        let stderr = stderr_text(&out);
        assert!(
            stderr.contains(&format!(
                "pgp:{fingerprint}: no usable public key in the GPG keyring, and the committed key was not imported {reason}"
            )) && stderr.contains(&hint),
            "{stderr}"
        );
        assert_eq!(stderr.contains(PROMPT), prompted, "{stderr}");
        assert!(!f.in_keyring(&fingerprint));
        assert_eq!(fs::read(f.p("secrets/values/secret")).unwrap(), PLAINTEXT);
    }
}

#[test]
fn unusable_or_missing_committed_key_is_refused_without_asking() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    let other = f.generate("Other <other@test.invalid>", true);
    let sign_only = f.generate("Signer <signer@test.invalid>", false);
    let revoked = f.generate("Revoked <revoked@test.invalid>", true);
    f.revoke(&revoked);
    let expired = f.generate_expired("Expired <expired@test.invalid>");
    f.put("secrets/values/secret", PLAINTEXT);
    for (recipient, armored, reason) in [
        (
            &fingerprint,
            f.export(&other),
            format!("primary key fingerprint {other} does not match recipient pgp:{fingerprint}"),
        ),
        (
            &sign_only,
            f.export(&sign_only),
            "has no usable encryption (sub)key".to_owned(),
        ),
        (
            &revoked,
            f.export(&revoked),
            "has no usable encryption (sub)key".to_owned(),
        ),
        (
            &expired,
            f.export(&expired),
            "has no usable encryption (sub)key".to_owned(),
        ),
        (
            &fingerprint,
            f.export_secret(&fingerprint),
            "contains secret key material".to_owned(),
        ),
        (
            &fingerprint,
            [f.export(&fingerprint), f.export(&other)].concat(),
            "expected exactly one PGP key, found 2".to_owned(),
        ),
    ] {
        f.pgp_recipient(recipient);
        let committed = f.commit_key(recipient, &armored);
        let out = with_terminal(&mut f.encrypt(), b"y\n");
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        let stderr = stderr_text(&out);
        assert!(
            stderr.contains(&format!("{}: {reason}", committed.display())),
            "{stderr}"
        );
        assert!(!stderr.contains(PROMPT), "{stderr}");
        assert!(!f.in_keyring(recipient));
        fs::remove_file(committed).unwrap();
    }
    f.pgp_recipient(&fingerprint);
    let out = with_terminal(&mut f.encrypt(), b"y\n");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        stderr_text(&out).contains(&format!(
            "pgp:{fingerprint}: no usable public key in the GPG keyring, and there is no committed key {}",
            f.p(&format!("pgp-keys/{fingerprint}.asc")).display()
        )),
        "{}",
        text(&out)
    );
    assert_eq!(fs::read(f.p("secrets/values/secret")).unwrap(), PLAINTEXT);
}

#[test]
fn committed_key_with_more_than_the_key_is_refused_and_the_keyring_is_unchanged() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    let other = f.generate("Other <other@test.invalid>", true);
    // The caller's keyring has `other`; `gpg --import` of a file with its
    // revocation certificate would revoke it there.
    f.put("other.asc", &f.export(&other));
    run(f.gpg("gnupg").arg("--import").arg(f.p("other.asc")));
    let keyring = || run(f.gpg("gnupg").args(["--with-colons", "--list-sigs"])).stdout;
    let before = keyring();
    f.pgp_recipient(&fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    let key = f.export(&fingerprint);
    let revocation = f.revocation_certificate(&other);
    for (armored, reason) in [
        (
            [revocation.clone(), key.clone()].concat(),
            "starts with a signature packet, not the public key packet",
        ),
        (
            [key.clone(), revocation.clone()].concat(),
            "contains a key revocation signature (class 0x20)",
        ),
        (
            [key.clone(), f.revocation_certificate(&fingerprint)].concat(),
            "contains a key revocation signature (class 0x20)",
        ),
        (
            [key.clone(), f.export(&other)].concat(),
            "expected exactly one PGP key, found 2",
        ),
    ] {
        let committed = f.commit_key(&fingerprint, &armored);
        let out = with_terminal(&mut f.encrypt(), b"y\n");
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        let stderr = stderr_text(&out);
        assert!(
            stderr.contains(&format!("{}: {reason}", committed.display())),
            "{stderr}"
        );
        assert!(!stderr.contains(PROMPT), "{stderr}");
        assert_eq!(keyring(), before);
    }
    assert_eq!(fs::read(f.p("secrets/values/secret")).unwrap(), PLAINTEXT);
}

#[test]
fn key_already_in_keyring_is_used_without_asking() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    let armored = f.export(&fingerprint);
    f.put("armored.asc", &armored);
    run(f.gpg("gnupg").arg("--import").arg(f.p("armored.asc")));
    f.pgp_recipient(&fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    // No committed key and no terminal: neither is needed.
    let out = without_terminal(&mut f.encrypt());
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!stderr_text(&out).contains(PROMPT), "{}", text(&out));
    assert_eq!(
        pgp_fingerprints(&f.p("secrets/values/secret")),
        [fingerprint]
    );
}

#[test]
fn keyring_copy_with_expired_encryption_subkey_is_updated_from_the_committed_key() {
    let f = Fixture::new();
    let fingerprint = f.generate_expired("Admin <admin@test.invalid>");
    // The caller's keyring has the key with only the expired subkey; the
    // committed copy also has a new encryption subkey.
    f.put("old.asc", &f.export(&fingerprint));
    run(f.gpg("gnupg").arg("--import").arg(f.p("old.asc")));
    assert!(f.in_keyring(&fingerprint));
    run(f
        .gpg("keygen")
        .args(["--quick-add-key", &fingerprint, "cv25519", "encr", "never"]));
    let committed = f.commit_key(&fingerprint, &f.export(&fingerprint));
    f.pgp_recipient(&fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    let out = without_terminal(&mut f.encrypt());
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        stderr_text(&out).contains(&format!(
            "pgp:{fingerprint}: no usable public key in the GPG keyring, and the committed key \
             was not imported (stdin is not a terminal to ask); import it with `gpg --import {}`",
            committed.display()
        )),
        "{}",
        text(&out)
    );
    let out = with_terminal(&mut f.encrypt(), b"y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let stderr = stderr_text(&out);
    assert!(
        stderr.contains(&format!(
            "the GPG keyring has no usable public key for PGP recipient {fingerprint}"
        )) && stderr.contains(PROMPT),
        "{stderr}"
    );
    let file = f.p("secrets/values/secret");
    assert_eq!(pgp_fingerprints(&file), [fingerprint]);
    decrypts_to(&f, &file, PLAINTEXT);
}

#[test]
fn revoked_keyring_copy_still_unusable_after_import_is_reported() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    let committed = f.commit_key(&fingerprint, &f.export(&fingerprint));
    // The caller's keyring has the key revoked; importing the committed
    // copy cannot undo that.
    f.revoke(&fingerprint);
    f.put("revoked.asc", &f.export(&fingerprint));
    run(f.gpg("gnupg").arg("--import").arg(f.p("revoked.asc")));
    f.pgp_recipient(&fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    let out = with_terminal(&mut f.encrypt(), b"y\n");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let stderr = stderr_text(&out);
    assert!(stderr.contains(PROMPT), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "pgp:{fingerprint}: imported {}, but the GPG keyring still has no usable public key \
             for it (expired, revoked or no encryption subkey); see `gpg --list-keys {fingerprint}`",
            committed.display()
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("failed"), "{stderr}");
    assert_eq!(fs::read(f.p("secrets/values/secret")).unwrap(), PLAINTEXT);
}

#[test]
fn dry_run_reports_pgp_recipients_without_committed_key_and_never_runs_gpg() {
    let f = Fixture::new();
    let fingerprint = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
    f.pgp_recipient(fingerprint);
    f.put("secrets/values/secret", PLAINTEXT);
    let shell = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("sh"))
        .find(|p| p.is_file())
        .unwrap();
    f.put(
        "bin/gpg",
        format!(
            "#!{}\nprintf invoked > '{}'\nexit 99\n",
            shell.display(),
            f.p("gpg.log").display()
        )
        .as_bytes(),
    );
    fs::set_permissions(f.p("bin/gpg"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(f.p("bin"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let out = f.dry_run().env("PATH", &path).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(out.stdout.is_empty(), "{}", text(&out));
    assert!(
        stderr_text(&out).contains(&format!(
            "PGP recipient(s) without a committed public key <FINGERPRINT>.asc in {}:\n  pgp:{fingerprint}\n",
            f.p("pgp-keys").display()
        )),
        "{}",
        text(&out)
    );
    // Only the file's presence counts; its content is checked by the flake check.
    f.commit_key(fingerprint, b"not checked by --dry-run");
    let out = f.dry_run().env("PATH", &path).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("secrets/values/secret: encrypt\n"));
    fs::remove_file(f.p(&format!("pgp-keys/{fingerprint}.asc"))).unwrap();
    let out = f
        .dry_run()
        .env("PATH", &path)
        .env_remove("SECRETCTL_PGP_KEYS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr_text(&out).contains("warning: SECRETCTL_PGP_KEYS is not set"),
        "{}",
        text(&out)
    );
    assert!(!f.p("gpg.log").exists(), "--dry-run ran gpg");
}

#[test]
fn machine_add_imports_a_missing_key_after_yes() {
    let f = Fixture::new();
    let fingerprint = f.generate("Admin <admin@test.invalid>", true);
    let committed = f.commit_key(&fingerprint, &f.export(&fingerprint));
    f.pgp_recipient(&fingerprint);
    git(&f.0, &["add", "."]);
    git(&f.0, &["commit", "-qm", "init"]);
    let add = || {
        let mut c = f.secretctl();
        c.args(["machine", "add", "--root", "secrets", "--", "m"]);
        c
    };
    let out = without_terminal(&mut add());
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        stderr_text(&out).contains(&format!("`gpg --import {}`", committed.display())),
        "{}",
        text(&out)
    );
    assert!(!f.p("secrets/keys/machines").exists());
    assert!(!f.p("secrets/values/roots").exists());
    let out = with_terminal(&mut add(), b"yes\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(stderr_text(&out).contains(PROMPT), "{}", text(&out));
    assert!(f.in_keyring(&fingerprint));
    for file in [
        "secrets/values/machines/m/openssh/ssh_host_ed25519_key",
        "secrets/values/roots/m.private",
    ] {
        assert_eq!(
            pgp_fingerprints(&f.p(file)),
            std::slice::from_ref(&fingerprint)
        );
    }
}
