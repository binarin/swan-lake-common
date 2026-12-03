//! End-to-end tests against real OpenSSH tools with disposable keys and agents.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::json;
use ssh_encoding::base64::{Base64, Encoding};
use ssh_encoding::{Decode, Encode};
use ssh_key::Certificate;

struct Agent {
    child: Child,
    socket: PathBuf,
}

impl Agent {
    fn start(dir: &Path, name: &str) -> Agent {
        let socket = dir.join(name);
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("ssh-agent");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "ssh-agent did not start");
            sleep(Duration::from_millis(20));
        }
        Agent { child, socket }
    }

    fn add(&self, key: &Path) {
        let st = Command::new("ssh-add")
            .arg(key)
            .env("SSH_AUTH_SOCK", &self.socket)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
    }

    fn list(&self) -> String {
        let out = Command::new("ssh-add")
            .arg("-L")
            .env("SSH_AUTH_SOCK", &self.socket)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    runtime: PathBuf,
}

fn keygen(path: &Path, kind: &str) -> String {
    let st = Command::new("ssh-keygen")
        .args(["-q", "-t", kind, "-N", "", "-C", "test", "-f"])
        .arg(path)
        .status()
        .unwrap();
    assert!(st.success());
    let pubkey = fs::read_to_string(path.with_extension("pub")).unwrap();
    pubkey
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        let f = Fixture { dir, runtime };
        let ca = keygen(&f.path("ca"), "ed25519");
        let ca2 = keygen(&f.path("ca2"), "ecdsa");
        let other = keygen(&f.path("other"), "ed25519");
        let host_only = keygen(&f.path("host-only"), "ed25519");
        keygen(&f.path("subject"), "ed25519");
        f.write_json(
            "registry.json",
            json!({
                "schema": "swan-lake-ssh-trust-registry",
                "version": 1,
                "keys": {
                    "test-ca": { "publicKey": ca, "description": "", "trust": { "login": true, "userCa": true, "hostCa": true } },
                    "test-ca2": { "publicKey": ca2, "description": "", "trust": { "login": true, "userCa": true } },
                    "host-only-ca": { "publicKey": host_only, "description": "", "trust": { "login": false, "userCa": false, "hostCa": true } },
                    "not-ca": { "publicKey": other, "description": "", "trust": { "login": false, "userCa": false, "hostCa": false } }
                }
            }),
        );
        let p = |name: &str| json!({ "name": name, "options": null });
        f.write_json(
            "manifest.json",
            json!({
                "schema": "swan-lake-ssh-trust-manifest",
                "version": 1,
                "userCaKeys": [ { "id": "test-ca", "publicKey": ca }, { "id": "test-ca2", "publicKey": ca2 } ],
                "machines": {
                    "alpha": {
                        "root": { "defaultPrincipal": "alpha--root", "principals": [p("alpha--root"), p("root")] },
                        "binarin": { "defaultPrincipal": "alpha--binarin", "principals": [p("alpha--binarin"), p("root"), p("binarin")] }
                    },
                    "beta": {
                        "root": { "defaultPrincipal": null, "principals": [p("root")] },
                        "builder": { "defaultPrincipal": null, "principals": [
                            { "name": "builder", "options": "restrict,command=\"nix-daemon --stdio\"" }
                        ] }
                    },
                    "gamma": {
                        "root": { "defaultPrincipal": "gamma--root", "principals": [p("gamma--root"), p("alpha--binarin")] }
                    }
                }
            }),
        );
        f
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write_json(&self, name: &str, v: serde_json::Value) {
        fs::write(self.path(name), serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ssh-ca"));
        cmd.args(args)
            .env("SSH_CA_REGISTRY", self.path("registry.json"))
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env_remove("SSH_AUTH_SOCK")
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn sign(&self, extra: &[&str]) -> Output {
        let subject = self.path("subject.pub");
        let ca = self.path("ca");
        let mut args = vec![
            "sign",
            subject.to_str().unwrap(),
            "--ca",
            "test-ca",
            "--ca-key",
            ca.to_str().unwrap(),
            "--yes",
        ];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn manifest(&self) -> String {
        self.path("manifest.json").to_str().unwrap().to_string()
    }

    fn cert(&self) -> PathBuf {
        self.path("subject-cert.pub")
    }

    fn runtime_is_empty(&self) -> bool {
        fs::read_dir(&self.runtime).unwrap().next().is_none()
    }
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// `ssh-keygen -L` view of a certificate: (principals, key id, signing CA line).
fn inspect(cert: &Path) -> (Vec<String>, String) {
    let out = Command::new("ssh-keygen")
        .arg("-L")
        .arg("-f")
        .arg(cert)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let mut principals = Vec::new();
    let mut in_principals = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("Principals:") {
            in_principals = true;
            continue;
        }
        if in_principals {
            if t.ends_with(':') || t.starts_with("Critical Options") {
                in_principals = false;
            } else {
                principals.push(t.to_string());
            }
        }
    }
    (principals, text)
}

#[test]
fn no_subcommand_shows_help_only() {
    let f = Fixture::new();
    let o = f.run(&[]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("Usage"));
    assert!(f.runtime_is_empty());
}

#[test]
fn sign_with_manifest_target() {
    let f = Fixture::new();
    let m = f.manifest();
    let o = f.sign(&["--policy", &m, "--target", "alpha/root"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let (principals, text) = inspect(&f.cert());
    assert_eq!(principals, vec!["alpha--root"]);
    assert!(text.contains("Type: ssh-ed25519-cert-v01@openssh.com user certificate"));
    assert!(f.runtime_is_empty(), "staging directory left behind");

    // Never replaces an existing certificate implicitly.
    let o = f.sign(&["--policy", &m, "--target", "alpha/root"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("--force"));
    let o = f.sign(&[
        "--policy",
        &m,
        "--target",
        "alpha/binarin",
        "--allow-shared-principals",
        "--force",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["alpha--binarin"]);
    assert!(
        stderr(&o).contains("alpha--binarin: gamma/root"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn sign_with_ecdsa_ca_and_cartesian_union() {
    let f = Fixture::new();
    let subject = f.path("subject.pub");
    let ca2 = f.path("ca2");
    let out = f.path("out-cert.pub");
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--ca",
        "test-ca2",
        "--ca-key",
        ca2.to_str().unwrap(),
        "--default-principals",
        "--cartesian",
        "a,b",
        "root,binarin",
        "--cartesian",
        "c",
        "deploy",
        "--target",
        "a/root",
        "--valid-for",
        "2h",
        "--output",
        out.to_str().unwrap(),
        "--yes",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let (principals, text) = inspect(&out);
    assert_eq!(
        principals,
        vec![
            "a--binarin",
            "a--root",
            "b--binarin",
            "b--root",
            "c--deploy"
        ]
    );
    assert!(text.contains("Signing CA: ECDSA"));
}

#[test]
fn plan_touches_nothing() {
    let f = Fixture::new();
    let m = f.manifest();
    let missing = f.path("no-such-agent");
    let o = f.run(&[
        "session",
        "--ca",
        "test-ca",
        "--ca-agent",
        missing.to_str().unwrap(),
        "--agent",
        missing.to_str().unwrap(),
        "--policy",
        &m,
        "--target",
        "alpha/root",
        "--plan",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("Principals:  alpha--root"), "{stdout}");
    assert!(stdout.contains("Agent TTL:   7d00h"), "{stdout}");
    assert!(f.runtime_is_empty());

    let o = f.sign(&["--policy", &m, "--target", "alpha/root", "--plan"]);
    // --yes and --plan are exclusive.
    assert_eq!(o.status.code(), Some(2));
    let subject = f.path("subject.pub");
    let ca = f.path("ca");
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--ca",
        "test-ca",
        "--ca-key",
        ca.to_str().unwrap(),
        "--policy",
        &m,
        "--target",
        "alpha/root",
        "--plan",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(!f.cert().exists());
}

#[test]
fn target_resolution_failures() {
    let f = Fixture::new();
    let m = f.manifest();
    let cases: &[(&[&str], &str)] = &[
        (
            &["--policy", &m, "--target", "delta/root"],
            "not in the manifest: delta/root",
        ),
        (&["--target", "alpha/root"], "needs --policy"),
        (
            &["--policy", &m, "--target", "beta/root"],
            "--allow-shared-principals",
        ),
        // gamma/root also accepts alpha--binarin.
        (
            &["--policy", &m, "--target", "alpha/binarin"],
            "also accepted elsewhere",
        ),
        (
            &[
                "--policy",
                &m,
                "--target",
                "alpha/root",
                "--valid-for",
                "1y",
            ],
            "invalid duration",
        ),
        (
            &[
                "--policy",
                &m,
                "--target",
                "alpha/root",
                "--valid-for",
                "400d",
            ],
            "--valid-for must be between",
        ),
        (
            &["--policy", &m, "--principal", "root"],
            "--allow-shared-principals",
        ),
        (&["--policy", &m], "nothing to certify"),
        // Targets beside explicit principals still need a manifest or default principals.
        (
            &["--principal", "x", "--target", "alpha/root"],
            "needs --policy",
        ),
        (
            &["--principal", "x", "--cartesian", "alpha", "root"],
            "needs --policy",
        ),
    ];
    for (args, want) in cases {
        let o = f.sign(args);
        assert!(!o.status.success(), "{args:?}");
        assert!(stderr(&o).contains(want), "{args:?}: {}", stderr(&o));
        assert!(!f.cert().exists());
    }
}

#[test]
fn shared_principals_need_acknowledgement() {
    let f = Fixture::new();
    let m = f.manifest();
    let o = f.sign(&["--policy", &m, "--target", "beta/builder"]);
    assert!(!o.status.success());
    let o = f.sign(&[
        "--policy",
        &m,
        "--target",
        "beta/builder",
        "--target",
        "beta/root",
        "--allow-shared-principals",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["builder", "root"]);
    let err = stderr(&o);
    assert!(
        err.contains("[server options: restrict,command=\"nix-daemon --stdio\"]"),
        "{err}"
    );
    assert!(err.contains("root: alpha/binarin, alpha/root"), "{err}");
}

#[test]
fn raw_principals_exactly() {
    let f = Fixture::new();
    let o = f.sign(&[
        "--principal",
        "zeta",
        "--principal",
        "eta",
        "--principal",
        "zeta",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["eta", "zeta"]);
    let err = stderr(&o);
    assert!(err.contains("which servers accept these principals is unknown"));
    assert!(
        err.contains("Targets:     none inferred (explicit principals)\nPrincipals:  eta,zeta\n"),
        "{err}"
    );
}

#[test]
fn explicit_principals_with_targets_plan_and_union() {
    let f = Fixture::new();
    let m = f.manifest();
    let args = [
        "--policy",
        &m,
        "--principal",
        "zeta",
        "--principal",
        "eta",
        "--cartesian",
        "alpha,gamma",
        "root",
    ];
    let missing = f.path("no-such-agent");
    let mut plan = vec![
        "session",
        "--ca",
        "test-ca",
        "--ca-agent",
        missing.to_str().unwrap(),
        "--agent",
        missing.to_str().unwrap(),
        "--plan",
    ];
    plan.extend_from_slice(&args);
    let o = f.run(&plan);
    assert!(o.status.success(), "{}", stderr(&o));
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("Targets:     2 (manifest)\n"), "{stdout}");
    assert!(
        stdout.contains(&format!("  {:<32} -> alpha--root\n", "alpha/root")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("  {:<32} -> gamma--root\n", "gamma/root")),
        "{stdout}"
    );
    assert!(
        stdout.contains("Explicit:    eta,zeta (as given, not from targets)\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Principals:  alpha--root,eta,gamma--root,zeta\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("which servers accept"), "{stdout}");

    let o = f.sign(&args);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(
        inspect(&f.cert()).0,
        vec!["alpha--root", "eta", "gamma--root", "zeta"]
    );
    assert!(
        stderr(&o).contains("Explicit:    eta,zeta"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn explicit_principals_with_default_principals() {
    let f = Fixture::new();
    let o = f.sign(&[
        "--default-principals",
        "--principal",
        "root",
        "--target",
        "a/root",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["a--root", "root"]);
    let err = stderr(&o);
    assert!(err.contains("Targets:     1 (default principals)"), "{err}");
    assert!(
        err.contains("assuming each target accepts MACHINE--ACCOUNT"),
        "{err}"
    );
    assert!(
        err.contains("which servers accept these principals is unknown"),
        "{err}"
    );

    // Without targets, --default-principals has nothing to resolve.
    fs::remove_file(f.cert()).unwrap();
    let o = f.sign(&["--default-principals", "--principal", "x"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["x"]);
}

#[test]
fn explicit_principals_beside_targets_are_checked_for_sharing() {
    let f = Fixture::new();
    let m = f.manifest();
    // gamma/root accepts gamma--root, but only alpha/root is requested.
    let o = f.sign(&[
        "--policy",
        &m,
        "--target",
        "alpha/root",
        "--principal",
        "gamma--root",
    ]);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("principals gamma--root are also accepted elsewhere"),
        "{}",
        stderr(&o)
    );
    assert!(!f.cert().exists());

    let o = f.sign(&[
        "--policy",
        &m,
        "--target",
        "alpha/root",
        "--principal",
        "gamma--root",
        "--allow-shared-principals",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["alpha--root", "gamma--root"]);
    assert!(
        stderr(&o).contains("gamma--root: gamma/root"),
        "{}",
        stderr(&o)
    );

    // Accepted only by requested targets: nothing is shared.
    let o = f.sign(&[
        "--policy",
        &m,
        "--target",
        "alpha/root",
        "--target",
        "gamma/root",
        "--principal",
        "gamma--root",
        "--force",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(inspect(&f.cert()).0, vec!["alpha--root", "gamma--root"]);
    assert!(
        stderr(&o).contains("Sharing:     no other manifest target accepts these principals"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn ca_selection_is_strict() {
    let f = Fixture::new();
    let m = f.manifest();
    let subject = f.path("subject.pub");
    let wrong = f.path("ca2");
    // The key file holds another CA than requested.
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--ca",
        "test-ca",
        "--ca-key",
        wrong.to_str().unwrap(),
        "--policy",
        &m,
        "--target",
        "alpha/root",
        "--yes",
    ]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("not test-ca"), "{}", stderr(&o));
    // A registry key without the userCa role.
    let other = f.path("other");
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--ca",
        "not-ca",
        "--ca-key",
        other.to_str().unwrap(),
        "--principal",
        "x",
        "--yes",
    ]);
    assert!(
        stderr(&o).contains("not a trusted user CA"),
        "{}",
        stderr(&o)
    );
    // An agent that does not hold the CA.
    let agent = Agent::start(f.dir.path(), "ca.sock");
    agent.add(&f.path("ca2"));
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--ca",
        "test-ca",
        "--ca-agent",
        agent.socket.to_str().unwrap(),
        "--principal",
        "x",
        "--yes",
    ]);
    assert!(
        stderr(&o).contains("does not hold test-ca"),
        "{}",
        stderr(&o)
    );
    assert!(!f.cert().exists());
    assert!(f.runtime_is_empty());
}

#[test]
fn manifest_must_match_schema_version_and_ca() {
    let f = Fixture::new();
    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(f.path("manifest.json")).unwrap()).unwrap();
    doc["version"] = json!(2);
    f.write_json("v2.json", doc.clone());
    doc["version"] = json!(1);
    doc["userCaKeys"] = json!([]);
    f.write_json("untrusted.json", doc);
    for (file, want) in [
        ("v2.json", "unsupported"),
        ("untrusted.json", "do not trust CA"),
        ("registry.json", "expected schema"),
    ] {
        let p = f.path(file);
        let o = f.sign(&["--policy", p.to_str().unwrap(), "--target", "alpha/root"]);
        assert!(stderr(&o).contains(want), "{file}: {}", stderr(&o));
    }
}

#[test]
fn session_installs_certified_identity_with_lifetime() {
    let f = Fixture::new();
    let m = f.manifest();
    let ca_agent = Agent::start(f.dir.path(), "ca.sock");
    ca_agent.add(&f.path("ca"));
    let dest = Agent::start(f.dir.path(), "dest.sock");
    let ca_before = ca_agent.list();

    let o = f.run(&[
        "session",
        "--ca",
        "test-ca",
        "--ca-agent",
        ca_agent.socket.to_str().unwrap(),
        "--agent",
        dest.socket.to_str().unwrap(),
        "--policy",
        &m,
        "--cartesian",
        "alpha,gamma",
        "root",
        "--agent-lifetime",
        "3s",
        "--yes",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let listed = dest.list();
    let cert_line = listed
        .lines()
        .find(|l| l.starts_with("ssh-ed25519-cert-v01@openssh.com "))
        .unwrap_or_else(|| panic!("no certificate in destination agent: {listed}"));
    let cert = f.path("listed-cert.pub");
    fs::write(&cert, format!("{cert_line}\n")).unwrap();
    assert_eq!(inspect(&cert).0, vec!["alpha--root", "gamma--root"]);
    assert_eq!(
        ca_agent.list(),
        ca_before,
        "CA agent must not receive the session identity"
    );
    assert!(f.runtime_is_empty(), "staging directory left behind");

    // The agent forgets the identity after the explicit lifetime.
    let deadline = Instant::now() + Duration::from_secs(15);
    while dest.list().contains("cert-v01") {
        assert!(
            Instant::now() < deadline,
            "identity outlived its agent lifetime"
        );
        sleep(Duration::from_millis(250));
    }
}

#[test]
fn session_needs_reachable_destination_agent() {
    let f = Fixture::new();
    let ca_agent = Agent::start(f.dir.path(), "ca.sock");
    ca_agent.add(&f.path("ca"));
    let missing = f.path("missing.sock");
    let o = f.run(&[
        "session",
        "--ca",
        "test-ca",
        "--ca-agent",
        ca_agent.socket.to_str().unwrap(),
        "--agent",
        missing.to_str().unwrap(),
        "--principal",
        "x",
        "--yes",
    ]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("no SSH agent at"), "{}", stderr(&o));
    assert!(f.runtime_is_empty());

    let o = f.run(&[
        "session",
        "--ca",
        "test-ca",
        "--ca-agent",
        ca_agent.socket.to_str().unwrap(),
        "--principal",
        "x",
        "--yes",
    ]);
    assert!(
        stderr(&o).contains("SSH_AUTH_SOCK is unset"),
        "{}",
        stderr(&o)
    );

    let dest = Agent::start(f.dir.path(), "dest.sock");
    let o = f.run(&[
        "session",
        "--ca",
        "test-ca",
        "--ca-agent",
        ca_agent.socket.to_str().unwrap(),
        "--agent",
        dest.socket.to_str().unwrap(),
        "--principal",
        "x",
        "--valid-for",
        "1h",
        "--agent-lifetime",
        "2h",
        "--yes",
    ]);
    assert!(
        stderr(&o).contains("exceeds the certificate validity"),
        "{}",
        stderr(&o)
    );
    assert!(dest.list().trim().is_empty() || dest.list().contains("no identities"));
}

#[test]
fn staging_requires_runtime_dir() {
    let f = Fixture::new();
    let subject = f.path("subject.pub");
    let ca = f.path("ca");
    let o = Command::new(env!("CARGO_BIN_EXE_ssh-ca"))
        .args([
            "sign",
            subject.to_str().unwrap(),
            "--ca",
            "test-ca",
            "--ca-key",
            ca.to_str().unwrap(),
            "--principal",
            "x",
            "--yes",
        ])
        .env("SSH_CA_REGISTRY", f.path("registry.json"))
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(stderr(&o).contains("XDG_RUNTIME_DIR is not set"));
    assert!(!f.cert().exists());
}

#[test]
fn yubikey_serial_must_be_connected() {
    let f = Fixture::new();
    let subject = f.path("subject.pub");
    let ca = f.path("ca");
    let ykman = f.path("ykman");
    let cases = [
        (
            "YubiKey 5 NFC (5.2.7) [OTP+FIDO+CCID] Serial: 123",
            true,
            "",
        ),
        ("", false, "is not connected"),
        (
            "YubiKey 5 NFC (5.2.7) [OTP+FIDO+CCID] Serial: 1234",
            false,
            "is not connected (found",
        ),
        // Other keys may be connected alongside the requested one.
        (
            "YubiKey 5C (5.7.1) [OTP+FIDO+CCID] Serial: 999\nYubiKey 5 NFC (5.2.7) [OTP+FIDO+CCID] Serial: 123\nSecurity Key NFC (5.7.1) [FIDO]",
            true,
            "",
        ),
        (
            "YubiKey 5C (5.7.1) [OTP+FIDO+CCID] Serial: 999\nSecurity Key NFC (5.7.1) [FIDO]",
            false,
            "is not connected (found",
        ),
    ];
    for (listing, ok, want) in cases {
        fs::write(&ykman, format!("#!/bin/sh\ncat <<'X'\n{listing}\nX\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ykman, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(f.cert());
        let o = Command::new(env!("CARGO_BIN_EXE_ssh-ca"))
            .args([
                "sign",
                subject.to_str().unwrap(),
                "--ca",
                "test-ca",
                "--ca-key",
                ca.to_str().unwrap(),
                "--yubikey-serial",
                "123",
                "--principal",
                "x",
                "--yes",
            ])
            .env("SSH_CA_REGISTRY", f.path("registry.json"))
            .env("SSH_CA_YKMAN", &ykman)
            .env("XDG_RUNTIME_DIR", &f.runtime)
            .output()
            .unwrap();
        assert_eq!(o.status.success(), ok, "{listing}: {}", stderr(&o));
        assert!(stderr(&o).contains(want), "{listing}: {}", stderr(&o));
        assert_eq!(f.cert().exists(), ok);
    }
}

#[test]
fn session_replaces_older_certificates_from_the_same_ca() {
    let f = Fixture::new();
    let ca_agent = Agent::start(f.dir.path(), "ca.sock");
    ca_agent.add(&f.path("ca"));
    ca_agent.add(&f.path("ca2"));
    let dest = Agent::start(f.dir.path(), "dest.sock");
    // A plain key in the destination agent must survive.
    dest.add(&f.path("other"));
    let session = |ca: &str, extra: &[&str]| {
        let mut args = vec![
            "session",
            "--ca",
            ca,
            "--ca-agent",
            ca_agent.socket.to_str().unwrap(),
            "--agent",
            dest.socket.to_str().unwrap(),
            "--principal",
            "x",
            "--yes",
        ];
        args.extend_from_slice(extra);
        let o = f.run(&args);
        assert!(o.status.success(), "{}", stderr(&o));
        o
    };
    let certs = || -> Vec<String> {
        dest.list()
            .lines()
            .filter(|l| l.contains("-cert-v01@openssh.com "))
            .map(|l| l.split_whitespace().nth(1).unwrap().to_string())
            .collect()
    };

    session("test-ca", &[]);
    let first = certs();
    assert_eq!(first.len(), 1);
    // Another CA's certificate is not superseded.
    session("test-ca2", &[]);
    assert_eq!(certs().len(), 2);

    let o = session("test-ca", &[]);
    assert!(
        stderr(&o).contains("Removed older certificate from test-ca"),
        "{}",
        stderr(&o)
    );
    let now = certs();
    assert_eq!(now.len(), 2, "{now:?}");
    assert!(
        !now.contains(&first[0]),
        "old test-ca certificate still present"
    );

    session("test-ca", &["--keep-existing"]);
    assert_eq!(certs().len(), 3);
    assert!(
        dest.list().contains(
            &fs::read_to_string(f.path("other.pub"))
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .to_string()
        )
    );
}

/// A copy of the rewritten certificate, kept by `rewriting_ssh_keygen` after
/// ssh-ca removes its staging directory.
const REWRITTEN_COPY: &str = "rewritten-cert.pub";

/// An `ssh-keygen` that signs with the real one, then rewrites the CA
/// signature of the new certificate through `rewrite_ca_signature_helper`.
fn rewriting_ssh_keygen(f: &Fixture, rewrite: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = f.path(&format!("ssh-keygen-{rewrite}"));
    let helper = std::env::current_exe().unwrap();
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             ssh-keygen \"$@\" || exit 1\n\
             for subject; do :; done\n\
             SSH_CA_TEST_REWRITE='{rewrite}' \\\n\
             SSH_CA_TEST_REWRITE_CERT=\"${{subject%.pub}}-cert.pub\" \\\n\
             SSH_CA_TEST_REWRITE_COPY='{}' \\\n\
             exec '{}' --exact rewrite_ca_signature_helper --quiet >/dev/null\n",
            f.path(REWRITTEN_COPY).display(),
            helper.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn cert_blob(text: &str) -> Vec<u8> {
    Base64::decode_vec(text.split_whitespace().nth(1).unwrap()).unwrap()
}

/// The ECDSA integers r and s of a signature's data.
fn ecdsa_integers(mut data: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let r = Vec::<u8>::decode(&mut data).unwrap();
    let s = Vec::<u8>::decode(&mut data).unwrap();
    assert!(data.is_empty());
    (r, s)
}

/// Run by the fake ssh-keygen from `rewriting_ssh_keygen`; does nothing in a
/// normal test run. Rewrites the CA signature of a freshly signed certificate
/// as `SSH_CA_TEST_REWRITE` names:
/// - `pad`: a redundant leading zero byte on both ECDSA integers, as
///   trezor-agent does;
/// - `pad-corrupt`: as `pad`, with a flipped bit in s;
/// - `negative`: r negative (high bit set, no zero byte), s padded;
/// - `truncate`: the signature data one byte short.
#[test]
fn rewrite_ca_signature_helper() {
    let (Ok(rewrite), Some(path), Some(copy)) = (
        std::env::var("SSH_CA_TEST_REWRITE"),
        std::env::var_os("SSH_CA_TEST_REWRITE_CERT"),
        std::env::var_os("SSH_CA_TEST_REWRITE_COPY"),
    ) else {
        return;
    };
    let text = fs::read_to_string(&path).unwrap();
    let cert = Certificate::from_openssh(text.trim()).unwrap();
    let blob = cert_blob(&text);
    let signature = cert.signature();
    let signed = &blob[..blob.len() - signature.encoded_len_prefixed().unwrap()];

    let data = if rewrite == "truncate" {
        let data = signature.as_bytes();
        data[..data.len() - 1].to_vec()
    } else {
        let (mut r, mut s) = ecdsa_integers(signature.as_bytes());
        s.insert(0, 0);
        match rewrite.as_str() {
            "pad" => r.insert(0, 0),
            "pad-corrupt" => {
                r.insert(0, 0);
                *s.last_mut().unwrap() ^= 1;
            }
            "negative" => {
                if r[0] == 0 {
                    r.remove(0);
                }
                r[0] |= 0x80;
            }
            other => panic!("unknown rewrite {other}"),
        }
        let mut data = Vec::new();
        r.encode(&mut data).unwrap();
        s.encode(&mut data).unwrap();
        data
    };
    let mut sig = Vec::new();
    signature.algorithm().as_str().encode(&mut sig).unwrap();
    data.encode(&mut sig).unwrap();
    let mut rewritten = signed.to_vec();
    sig.encode(&mut rewritten).unwrap();
    let out = format!(
        "{} {} {}\n",
        cert.algorithm().to_certificate_type(),
        Base64::encode_string(&rewritten),
        cert.comment()
    );
    fs::write(&path, &out).unwrap();
    fs::write(&copy, &out).unwrap();
}

/// `canonical` is `padded` with the redundant zero bytes of its ECDSA CA
/// signature removed, and nothing else changed.
fn assert_canonical_form_of(canonical: &str, padded: &str) {
    assert!(Certificate::from_openssh(padded.trim()).is_err());
    let cert = Certificate::from_openssh(canonical.trim()).unwrap();
    let canonical_blob = cert_blob(canonical);
    let signed_len = canonical_blob.len() - cert.signature().encoded_len_prefixed().unwrap();
    let padded_blob = cert_blob(padded);
    assert_eq!(padded_blob[..signed_len], canonical_blob[..signed_len]);

    let mut rest = &padded_blob[signed_len..];
    let sig = Vec::<u8>::decode(&mut rest).unwrap();
    assert!(rest.is_empty());
    let mut sig = sig.as_slice();
    assert_eq!(String::decode(&mut sig).unwrap(), "ecdsa-sha2-nistp256");
    let (r, s) = ecdsa_integers(&Vec::<u8>::decode(&mut sig).unwrap());
    assert!(sig.is_empty());
    let (canonical_r, canonical_s) = ecdsa_integers(cert.signature().as_bytes());
    assert_eq!((r[0], s[0]), (0, 0));
    assert_eq!(r[1..], canonical_r);
    assert_eq!(s[1..], canonical_s);
}

#[test]
fn sign_reencodes_zero_padded_ecdsa_ca_signature() {
    let f = Fixture::new();
    let subject = f.path("subject.pub");
    let ca2 = f.path("ca2");
    let keygen = rewriting_ssh_keygen(&f, "pad");
    let o = f
        .command(&[
            "sign",
            subject.to_str().unwrap(),
            "--ca",
            "test-ca2",
            "--ca-key",
            ca2.to_str().unwrap(),
            "--principal",
            "x",
            "--yes",
        ])
        .env("SSH_CA_SSH_KEYGEN", &keygen)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("Re-encoded the CA's ECDSA signature"),
        "{}",
        stderr(&o)
    );
    let written = fs::read_to_string(f.cert()).unwrap();
    assert_canonical_form_of(
        &written,
        &fs::read_to_string(f.path(REWRITTEN_COPY)).unwrap(),
    );
    let (principals, text) = inspect(&f.cert());
    assert_eq!(principals, vec!["x"]);
    assert!(text.contains("Signing CA: ECDSA"));
    assert!(f.runtime_is_empty(), "staging directory left behind");
}

#[test]
fn session_reencodes_zero_padded_ecdsa_ca_signature() {
    let f = Fixture::new();
    let ca_agent = Agent::start(f.dir.path(), "ca.sock");
    ca_agent.add(&f.path("ca2"));
    let dest = Agent::start(f.dir.path(), "dest.sock");
    let keygen = rewriting_ssh_keygen(&f, "pad");
    let o = f
        .command(&[
            "session",
            "--ca",
            "test-ca2",
            "--ca-agent",
            ca_agent.socket.to_str().unwrap(),
            "--agent",
            dest.socket.to_str().unwrap(),
            "--principal",
            "x",
            "--yes",
        ])
        .env("SSH_CA_SSH_KEYGEN", &keygen)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("Re-encoded the CA's ECDSA signature"),
        "{}",
        stderr(&o)
    );
    let listed = dest.list();
    let cert_line = listed
        .lines()
        .find(|l| l.starts_with("ssh-ed25519-cert-v01@openssh.com "))
        .unwrap_or_else(|| panic!("no certificate in destination agent: {listed}"));
    assert_canonical_form_of(
        cert_line,
        &fs::read_to_string(f.path(REWRITTEN_COPY)).unwrap(),
    );
    let cert = f.path("listed-cert.pub");
    fs::write(&cert, format!("{cert_line}\n")).unwrap();
    assert_eq!(inspect(&cert).0, vec!["x"]);
    assert!(f.runtime_is_empty(), "staging directory left behind");
}

#[test]
fn malformed_ca_signatures_are_refused() {
    let f = Fixture::new();
    let subject = f.path("subject.pub");
    let cases = [
        (
            "test-ca2",
            "ca2",
            "pad-corrupt",
            "signature does not verify against the CA",
        ),
        ("test-ca2", "ca2", "negative", "negative ECDSA integer"),
        ("test-ca", "ca", "truncate", "unparsable certificate"),
    ];
    for (ca, key, rewrite, want) in cases {
        let keygen = rewriting_ssh_keygen(&f, rewrite);
        let key = f.path(key);
        let o = f
            .command(&[
                "sign",
                subject.to_str().unwrap(),
                "--ca",
                ca,
                "--ca-key",
                key.to_str().unwrap(),
                "--principal",
                "x",
                "--yes",
            ])
            .env("SSH_CA_SSH_KEYGEN", &keygen)
            .output()
            .unwrap();
        assert!(!o.status.success(), "{rewrite}");
        assert!(stderr(&o).contains(want), "{rewrite}: {}", stderr(&o));
        assert!(!stderr(&o).contains("Re-encoded"), "{rewrite}");
        assert!(f.path(REWRITTEN_COPY).exists(), "{rewrite}: not rewritten");
        fs::remove_file(f.path(REWRITTEN_COPY)).unwrap();
        assert!(!f.cert().exists(), "{rewrite}");
        assert!(f.runtime_is_empty(), "{rewrite}");
    }
}

/// `sign --host` with the subject and CA key of the fixture.
fn sign_host(f: &Fixture, ca: &str, ca_key: &str, extra: &[&str]) -> Output {
    let subject = f.path("subject.pub");
    let key = f.path(ca_key);
    let mut args = vec![
        "sign",
        subject.to_str().unwrap(),
        "--host",
        "--ca",
        ca,
        "--ca-key",
        key.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    f.run(&args)
}

fn subject_fingerprint(f: &Fixture) -> String {
    ssh_key::PublicKey::read_openssh_file(&f.path("subject.pub"))
        .unwrap()
        .fingerprint(ssh_key::HashAlg::Sha256)
        .to_string()
}

#[test]
fn sign_host_certificate() {
    let f = Fixture::new();
    let o = sign_host(
        &f,
        "test-ca",
        "ca",
        &[
            "--principal",
            "furfur.home.example",
            "--principal",
            "192.168.2.10",
            "--principal",
            "furfur",
            "--yes",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let (principals, text) = inspect(&f.cert());
    assert_eq!(
        principals,
        vec!["192.168.2.10", "furfur", "furfur.home.example"]
    );
    assert!(
        text.contains("Type: ssh-ed25519-cert-v01@openssh.com host certificate"),
        "{text}"
    );
    assert!(text.contains("Valid: forever"), "{text}");
    // The first principal as given names the default key id.
    let key_id = format!(
        "ssh-ca:test-ca:host:furfur.home.example:{}",
        subject_fingerprint(&f)
    );
    assert!(text.contains(&format!("Key ID: \"{key_id}\"")), "{text}");
    assert!(text.contains("Extensions: (none)"), "{text}");
    let err = stderr(&o);
    assert!(err.contains("Type:        host certificate\n"), "{err}");
    assert!(err.contains("Valid:       forever (no expiry)\n"), "{err}");
    assert!(!err.contains("which servers accept"), "{err}");
    assert!(f.runtime_is_empty(), "staging directory left behind");
}

#[test]
fn sign_host_certificate_through_agent_to_output_with_key_id() {
    let f = Fixture::new();
    // swan-lake keeps host public keys as `NAME.public`.
    let public = f.path("m.ssh_host_ed25519-key.public");
    fs::copy(f.path("subject.pub"), &public).unwrap();
    let out = f.path("m.ssh_host_ed25519-key-cert.pub");
    let agent = Agent::start(f.dir.path(), "ca.sock");
    agent.add(&f.path("ca"));
    let o = f.run(&[
        "sign",
        public.to_str().unwrap(),
        "--host",
        "--ca",
        "test-ca",
        "--ca-agent",
        agent.socket.to_str().unwrap(),
        "--principal",
        "m.example",
        "--key-id",
        "m initrd",
        "--output",
        out.to_str().unwrap(),
        "--yes",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let (principals, text) = inspect(&out);
    assert_eq!(principals, vec!["m.example"]);
    assert!(text.contains("host certificate"), "{text}");
    assert!(text.contains("Key ID: \"m initrd\""), "{text}");

    // Without --output the certificate is `NAME-cert.pub`, beside the key.
    let o = f.run(&[
        "sign",
        public.to_str().unwrap(),
        "--host",
        "--ca",
        "test-ca",
        "--ca-agent",
        agent.socket.to_str().unwrap(),
        "--principal",
        "m.example",
        "--yes",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(f.path("m.ssh_host_ed25519-key.public-cert.pub").exists());
}

#[test]
fn certificate_kind_needs_its_ca_role() {
    let f = Fixture::new();
    // A user CA without the hostCa role.
    let o = sign_host(&f, "test-ca2", "ca2", &["--principal", "h", "--yes"]);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("registry key `test-ca2` is not a trusted host CA"),
        "{}",
        stderr(&o)
    );
    let o = sign_host(&f, "not-ca", "other", &["--principal", "h", "--yes"]);
    assert!(
        stderr(&o).contains("is not a trusted host CA"),
        "{}",
        stderr(&o)
    );
    assert!(!f.cert().exists());

    // A host CA without the userCa role signs no user certificates.
    let subject = f.path("subject.pub");
    let host_only = f.path("host-only");
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--ca",
        "host-only-ca",
        "--ca-key",
        host_only.to_str().unwrap(),
        "--principal",
        "x",
        "--yes",
    ]);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("registry key `host-only-ca` is not a trusted user CA"),
        "{}",
        stderr(&o)
    );
    assert!(!f.cert().exists());

    let o = sign_host(
        &f,
        "host-only-ca",
        "host-only",
        &["--principal", "h", "--yes"],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(inspect(&f.cert()).1.contains("host certificate"));
}

#[test]
fn host_certificate_takes_explicit_principals_only() {
    let f = Fixture::new();
    let m = f.manifest();
    let usage: &[(&[&str], &str)] = &[
        (&["--principal", "h", "--target", "alpha/root"], "--target"),
        (
            &["--principal", "h", "--cartesian", "a", "root"],
            "--cartesian",
        ),
        (&["--principal", "h", "--policy", &m], "--policy"),
        (
            &["--principal", "h", "--default-principals"],
            "--default-principals",
        ),
        (
            &["--principal", "h", "--allow-shared-principals"],
            "--allow-shared-principals",
        ),
        (&["--principal", "h", "--valid-for", "1d"], "--valid-for"),
    ];
    for (args, conflicting) in usage {
        let o = sign_host(&f, "test-ca", "ca", args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        let err = stderr(&o);
        assert!(
            err.contains("'--host' cannot be used with") && err.contains(conflicting),
            "{args:?}: {err}"
        );
    }

    let o = sign_host(&f, "test-ca", "ca", &["--yes"]);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("a host certificate needs at least one --principal"),
        "{}",
        stderr(&o)
    );
    let o = sign_host(
        &f,
        "test-ca",
        "ca",
        &["--principal", "h", "--key-id", "", "--yes"],
    );
    assert!(stderr(&o).contains("invalid --key-id"), "{}", stderr(&o));
    let o = sign_host(&f, "test-ca", "ca", &["--principal", "a,b", "--yes"]);
    assert!(stderr(&o).contains("invalid principal"), "{}", stderr(&o));
    assert!(!f.cert().exists());

    // --key-id is for host certificates.
    let o = f.sign(&["--principal", "x", "--key-id", "k"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("--host"), "{}", stderr(&o));
}

#[test]
fn host_plan_touches_nothing() {
    let f = Fixture::new();
    let missing = f.path("no-such-agent");
    let subject = f.path("subject.pub");
    let o = f.run(&[
        "sign",
        subject.to_str().unwrap(),
        "--host",
        "--ca",
        "test-ca",
        "--ca-agent",
        missing.to_str().unwrap(),
        "--principal",
        "h.example",
        "--plan",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let stdout = String::from_utf8_lossy(&o.stdout);
    for want in [
        "Type:        host certificate\n",
        "Targets:     none inferred (explicit principals)\nPrincipals:  h.example\n",
        "Valid:       forever (no expiry)\n",
        "Key id:      ssh-ca:test-ca:host:h.example:SHA256:",
    ] {
        assert!(stdout.contains(want), "{want}: {stdout}");
    }
    assert!(!f.cert().exists());
    assert!(f.runtime_is_empty());
}

/// An `ssh-keygen` that passes its arguments through `sed EXPR` first.
fn editing_ssh_keygen(f: &Fixture, name: &str, sed: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = f.path(name);
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             for a; do shift; set -- \"$@\" \"$(printf %s \"$a\" | sed '{sed}')\"; done\n\
             exec ssh-keygen \"$@\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[test]
fn host_certificate_is_validated_against_the_plan() {
    let f = Fixture::new();
    let subject = f.path("subject.pub");
    let ca = f.path("ca");
    let cases = [
        // `-h` becomes the no-op `-q`: a user certificate comes back.
        ("user", "s/^-h$/-q/", "not a host certificate"),
        ("bounded", "s/^always:forever$/-5m:+1d/", "validity differs"),
        ("principals", "s/^h.example$/other.example/", "principals"),
    ];
    for (name, sed, want) in cases {
        let keygen = editing_ssh_keygen(&f, name, sed);
        let o = f
            .command(&[
                "sign",
                subject.to_str().unwrap(),
                "--host",
                "--ca",
                "test-ca",
                "--ca-key",
                ca.to_str().unwrap(),
                "--principal",
                "h.example",
                "--yes",
            ])
            .env("SSH_CA_SSH_KEYGEN", &keygen)
            .output()
            .unwrap();
        assert!(!o.status.success(), "{name}");
        assert!(stderr(&o).contains(want), "{name}: {}", stderr(&o));
        assert!(!f.cert().exists(), "{name}");
        assert!(f.runtime_is_empty(), "{name}");
    }

    // User certificates are still checked for their bounded validity.
    let keygen = editing_ssh_keygen(&f, "forever", "s/^0x[0-9a-f]*:0x[0-9a-f]*$/always:forever/");
    let o = f
        .command(&[
            "sign",
            subject.to_str().unwrap(),
            "--ca",
            "test-ca",
            "--ca-key",
            ca.to_str().unwrap(),
            "--principal",
            "x",
            "--yes",
        ])
        .env("SSH_CA_SSH_KEYGEN", &keygen)
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(stderr(&o).contains("validity differs"), "{}", stderr(&o));
}
