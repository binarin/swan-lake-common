//! Certificate issuance through `ssh-keygen -s`, and validation of what it
//! returns.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use signature::Verifier;
use ssh_agent_lib::blocking::Client;
use ssh_encoding::Decode;
use ssh_encoding::base64::{Base64, Encoding};
use ssh_key::certificate::CertType;
use ssh_key::public::KeyData;
use ssh_key::{Certificate, HashAlg, PublicKey};
use tempfile::TempDir;

use crate::policy::CaIdentity;
use crate::signature::{certificate_offsets, reencode_ecdsa_signature};

/// Set while `ssh-keygen` runs, so an interrupt is left to the child and the
/// staging directory is still cleaned up on the way out.
pub static CHILD_RUNNING: AtomicBool = AtomicBool::new(false);

/// How the CA private key is reached.
#[derive(Debug, Clone)]
pub enum Signer {
    /// An SSH agent holding the CA identity (YubiKey via ssh-agent, trezor-agent, ...).
    Agent { socket: PathBuf },
    /// A private key file; for FIDO keys, the resident-key handle file.
    KeyFile {
        path: PathBuf,
        yubikey_serial: Option<String>,
    },
}

impl Signer {
    pub fn describe(&self) -> String {
        match self {
            Signer::Agent { socket } => format!(
                "SSH agent at {} (agent identities carry no device serial)",
                socket.display()
            ),
            Signer::KeyFile {
                path,
                yubikey_serial: None,
            } => format!("key file {}", path.display()),
            Signer::KeyFile {
                path,
                yubikey_serial: Some(serial),
            } => format!(
                "key file {} on YubiKey serial {serial} (OpenSSH signs on the device holding the credential)",
                path.display()
            ),
        }
    }

    /// Check, before anything is signed, that the transport really offers the
    /// expected CA. Never falls back to another key, agent or device.
    pub fn preflight(&self, ca: &CaIdentity) -> Result<()> {
        match self {
            Signer::Agent { socket } => {
                let stream = UnixStream::connect(socket)
                    .with_context(|| format!("cannot connect to CA agent {}", socket.display()))?;
                let identities = Client::new(stream)
                    .request_identities()
                    .context("CA agent did not list its identities")?;
                if !identities
                    .iter()
                    .any(|i| i.credential.key_data() == ca.public_key.key_data())
                {
                    bail!(
                        "CA agent {} does not hold {} ({})",
                        socket.display(),
                        ca.id,
                        ca.fingerprint()
                    );
                }
            }
            Signer::KeyFile {
                path,
                yubikey_serial,
            } => {
                let key = key_file_public_key(path)
                    .with_context(|| format!("cannot read CA key file {}", path.display()))?;
                if &key != ca.public_key.key_data() {
                    bail!(
                        "CA key file {} holds {}, not {} ({})",
                        path.display(),
                        key.fingerprint(HashAlg::Sha256),
                        ca.id,
                        ca.fingerprint()
                    );
                }
                if let Some(serial) = yubikey_serial {
                    check_yubikey_present(serial)?;
                }
            }
        }
        Ok(())
    }
}

/// The public key of an OpenSSH private key file, read from the clear header
/// alone: this needs neither the device nor a passphrase, and does not parse
/// the private part. ssh-key 0.6 refuses valid ECDSA keys whose private
/// scalar OpenSSH stores without its leading zero bytes.
fn key_file_public_key(path: &Path) -> Result<KeyData> {
    const BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
    const END: &str = "-----END OPENSSH PRIVATE KEY-----";
    const MAGIC: &[u8] = b"openssh-key-v1\0";
    let text = fs::read_to_string(path)?;
    let body = text
        .split_once(BEGIN)
        .and_then(|(_, rest)| rest.split_once(END))
        .map(|(body, _)| body)
        .context("not an OpenSSH private key file")?;
    let body: String = body.split_whitespace().collect();
    let blob = Base64::decode_vec(&body).context("malformed base64")?;
    let mut r = blob
        .strip_prefix(MAGIC)
        .context("not an OpenSSH private key file")?;
    let reader = &mut r;
    let _cipher = Vec::<u8>::decode(reader)?;
    let _kdf = Vec::<u8>::decode(reader)?;
    let _kdf_options = Vec::<u8>::decode(reader)?;
    let keys = u32::decode(reader)?;
    if keys != 1 {
        bail!("holds {keys} keys, expected one");
    }
    let public = Vec::<u8>::decode(reader)?;
    let mut public = public.as_slice();
    let key = KeyData::decode(&mut public)?;
    if !public.is_empty() {
        bail!("trailing data after the public key");
    }
    Ok(key)
}

/// The requested YubiKey must be connected. Other keys may be present: a
/// FIDO credential only works on the authenticator that created it, and
/// OpenSSH signs on the device that holds the handle file's credential, which
/// `preflight` has already matched to the expected CA.
fn check_yubikey_present(serial: &str) -> Result<()> {
    let ykman = env::var_os("SSH_CA_YKMAN").unwrap_or_else(|| OsString::from("ykman"));
    let out = Command::new(&ykman)
        .arg("list")
        .output()
        .with_context(|| format!("cannot run {}", ykman.to_string_lossy()))?;
    if !out.status.success() {
        bail!(
            "ykman list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let devices: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let serial_of = |line: &str| {
        line.rsplit_once("Serial: ")
            .map(|(_, s)| s.trim().to_string())
    };
    if devices
        .iter()
        .any(|d| serial_of(d).as_deref() == Some(serial))
    {
        return Ok(());
    }
    if devices.is_empty() {
        bail!("YubiKey {serial} is not connected");
    }
    bail!(
        "YubiKey {serial} is not connected (found: {})",
        devices.join("; ")
    )
}

/// `valid_after` and `valid_before` of a certificate without expiry, which
/// `ssh-keygen -V always:forever` issues.
pub const ALWAYS: u64 = 0;
pub const FOREVER: u64 = u64::MAX;

/// What the certificate must contain.
#[derive(Debug, Clone)]
pub struct Request {
    pub cert_type: CertType,
    pub key_id: String,
    pub principals: Vec<String>,
    pub valid_after: u64,
    pub valid_before: u64,
}

impl Request {
    pub fn is_forever(&self) -> bool {
        self.valid_after == ALWAYS && self.valid_before == FOREVER
    }

    /// `user` or `host`.
    pub fn kind(&self) -> &'static str {
        match self.cert_type {
            CertType::User => "user",
            CertType::Host => "host",
        }
    }
}

/// A private directory on volatile runtime storage for the public subject
/// key and the returned certificate. Private key material is never put here.
pub fn staging_dir() -> Result<TempDir> {
    let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") else {
        bail!(
            "XDG_RUNTIME_DIR is not set; refusing to stage certificate files on persistent storage"
        );
    };
    let runtime = PathBuf::from(runtime);
    if !runtime.is_dir() {
        bail!("XDG_RUNTIME_DIR {} is not a directory", runtime.display());
    }
    // tempfile creates the directory with mode 0700.
    tempfile::Builder::new()
        .prefix("ssh-ca-")
        .tempdir_in(&runtime)
        .with_context(|| format!("cannot create a staging directory in {}", runtime.display()))
}

pub fn ssh_keygen() -> OsString {
    env::var_os("SSH_CA_SSH_KEYGEN").unwrap_or_else(|| OsString::from("ssh-keygen"))
}

/// A validated certificate from `ssh-keygen`.
pub struct Issued {
    /// The parsed certificate; for one valid forever, with `valid before`
    /// lowered as `Forever` describes.
    pub certificate: Certificate,
    pub forever: Option<Forever>,
    /// The ECDSA CA signature had redundant leading zero bytes in its
    /// integers, removed before validation.
    pub reencoded_signature: bool,
}

/// OpenSSH encodes `forever` as a `valid before` of `u64::MAX`, which ssh-key
/// refuses: it holds at most `i64::MAX`. Such a certificate is parsed with
/// that field lowered to `i64::MAX`, so the parsed signature no longer covers
/// it; the certificate as issued is kept here.
pub struct Forever {
    /// The certificate as issued, in OpenSSH text form.
    pub openssh: String,
    /// The bytes its CA signature covers.
    signed: Vec<u8>,
}

impl Issued {
    /// The certificate as it is written to a file.
    pub fn to_openssh(&self) -> Result<String> {
        Ok(match &self.forever {
            Some(f) => f.openssh.clone(),
            None => self.certificate.to_openssh()?,
        })
    }
}

/// Run `ssh-keygen -s` for `subject` and return the validated certificate.
pub fn issue(
    staging: &Path,
    signer: &Signer,
    ca: &CaIdentity,
    subject: &PublicKey,
    request: &Request,
) -> Result<Issued> {
    let subject_path = staging.join("subject.pub");
    let cert_path = staging.join("subject-cert.pub");
    fs::write(&subject_path, subject.to_openssh()? + "\n")?;

    let mut cmd = Command::new(ssh_keygen());
    match signer {
        Signer::Agent { socket } => {
            let ca_path = staging.join("ca.pub");
            fs::write(&ca_path, ca.public_key.to_openssh()? + "\n")?;
            cmd.arg("-U")
                .arg("-s")
                .arg(&ca_path)
                .env("SSH_AUTH_SOCK", socket);
        }
        Signer::KeyFile { path, .. } => {
            cmd.arg("-s").arg(path).env_remove("SSH_AUTH_SOCK");
        }
    }
    if request.cert_type == CertType::Host {
        cmd.arg("-h");
    }
    let validity = if request.is_forever() {
        "always:forever".to_string()
    } else {
        format!("{:#x}:{:#x}", request.valid_after, request.valid_before)
    };
    cmd.arg("-I")
        .arg(&request.key_id)
        .arg("-n")
        .arg(request.principals.join(","))
        .arg("-V")
        .arg(validity)
        .arg(&subject_path);

    CHILD_RUNNING.store(true, Ordering::SeqCst);
    let status = cmd.status();
    CHILD_RUNNING.store(false, Ordering::SeqCst);
    let status =
        status.with_context(|| format!("cannot run {}", ssh_keygen().to_string_lossy()))?;
    if !status.success() {
        bail!("ssh-keygen failed to sign the certificate ({status})");
    }

    let text = fs::read_to_string(&cert_path).context("ssh-keygen produced no certificate")?;
    let issued =
        parse_certificate(text.trim()).context("ssh-keygen returned an unparsable certificate")?;
    validate(&issued, ca, subject.key_data(), request)?;
    Ok(issued)
}

fn parse_certificate(text: &str) -> Result<Issued> {
    let Some(lowered) = lower_forever(text) else {
        return parse_bounded(text);
    };
    let mut issued = parse_bounded(&lowered)?;
    let openssh = if issued.reencoded_signature {
        reencode_ecdsa_signature(text)?
            .context("the certificate does not re-encode as its lowered form did")?
    } else {
        text.to_string()
    };
    let blob = certificate_blob(&openssh).context("malformed certificate encoding")?;
    let offsets = certificate_offsets(&blob).context("malformed certificate")?;
    issued.forever = Some(Forever {
        signed: blob[..offsets.signature].to_vec(),
        openssh,
    });
    Ok(issued)
}

fn certificate_blob(text: &str) -> Option<Vec<u8>> {
    Base64::decode_vec(text.split(' ').nth(1)?).ok()
}

/// `text` with `valid before` lowered from `u64::MAX` to `i64::MAX`, or `None`
/// when it is not a certificate valid forever.
fn lower_forever(text: &str) -> Option<String> {
    let mut fields: Vec<&str> = text.splitn(3, ' ').collect();
    let mut blob = certificate_blob(text)?;
    let at = certificate_offsets(&blob)?.valid_before;
    let field = &mut blob[at..at + 8];
    if field != u64::MAX.to_be_bytes() {
        return None;
    }
    field.copy_from_slice(&(i64::MAX as u64).to_be_bytes());
    let encoded = Base64::encode_string(&blob);
    fields[1] = &encoded;
    Some(fields.join(" "))
}

fn parse_bounded(text: &str) -> Result<Issued> {
    let error = match Certificate::from_openssh(text) {
        Ok(certificate) => {
            return Ok(Issued {
                certificate,
                forever: None,
                reencoded_signature: false,
            });
        }
        Err(e) => e,
    };
    let Some(canonical) = reencode_ecdsa_signature(text)? else {
        return Err(error.into());
    };
    let certificate = Certificate::from_openssh(&canonical)
        .context("the certificate does not parse after re-encoding its ECDSA signature")?;
    Ok(Issued {
        certificate,
        forever: None,
        reencoded_signature: true,
    })
}

/// The returned certificate must be exactly what was planned.
pub fn validate(
    issued: &Issued,
    ca: &CaIdentity,
    subject: &KeyData,
    request: &Request,
) -> Result<()> {
    let cert = &issued.certificate;
    if cert.cert_type() != request.cert_type {
        bail!(
            "returned certificate is not a {} certificate",
            request.kind()
        );
    }
    if cert.signature_key() != ca.public_key.key_data() {
        bail!("returned certificate is signed by an unexpected CA");
    }
    if cert.public_key() != subject {
        bail!("returned certificate certifies an unexpected subject key");
    }
    let got: BTreeSet<&String> = cert.valid_principals().iter().collect();
    let want: BTreeSet<&String> = request.principals.iter().collect();
    if got != want || cert.valid_principals().len() != request.principals.len() {
        bail!(
            "returned certificate principals {:?} differ from the requested {:?}",
            cert.valid_principals(),
            request.principals
        );
    }
    let valid_before = match issued.forever {
        Some(_) => FOREVER,
        None => cert.valid_before(),
    };
    if cert.valid_after() != request.valid_after || valid_before != request.valid_before {
        bail!("returned certificate validity differs from the requested interval");
    }
    if cert.key_id() != request.key_id {
        bail!("returned certificate key id differs from the requested one");
    }
    let verified = match &issued.forever {
        Some(f) => ca
            .public_key
            .key_data()
            .verify(&f.signed, cert.signature())
            .map_err(anyhow::Error::from),
        None => {
            let fp = ca.public_key.fingerprint(HashAlg::Sha256);
            cert.validate_at(request.valid_after, [&fp])
                .map_err(anyhow::Error::from)
        }
    };
    verified.context("returned certificate signature does not verify against the CA")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_encoding::Encode;

    /// A host certificate for `h.example` from real `ssh-keygen`, with a fresh
    /// CA of `kind` and validity `-V validity`.
    fn host_cert(dir: &Path, kind: &str, validity: &str) -> (CaIdentity, PublicKey, String) {
        for (name, kind) in [("ca", kind), ("subject", "ed25519")] {
            let st = Command::new("ssh-keygen")
                .args(["-q", "-t", kind, "-N", "", "-C", "test", "-f"])
                .arg(dir.join(name))
                .status()
                .unwrap();
            assert!(st.success());
        }
        let st = Command::new("ssh-keygen")
            .arg("-q")
            .arg("-s")
            .arg(dir.join("ca"))
            .args(["-h", "-I", "k", "-n", "h.example", "-V", validity])
            .arg(dir.join("subject.pub"))
            .status()
            .unwrap();
        assert!(st.success());
        let ca = CaIdentity {
            id: "ca".to_string(),
            public_key: PublicKey::read_openssh_file(&dir.join("ca.pub")).unwrap(),
        };
        let subject = PublicKey::read_openssh_file(&dir.join("subject.pub")).unwrap();
        let text = fs::read_to_string(dir.join("subject-cert.pub")).unwrap();
        (ca, subject, text.trim().to_string())
    }

    /// An ECDSA key whose private scalar has a zero top byte, so OpenSSH
    /// stores it in 31 bytes; ssh-key 0.6 cannot parse the private part.
    #[test]
    fn key_file_public_key_reads_ecdsa_with_short_scalar() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let path = data.join("ecdsa-short-scalar");
        assert!(ssh_key::PrivateKey::read_openssh_file(&path).is_err());
        let expected = PublicKey::read_openssh_file(&data.join("ecdsa-short-scalar.pub")).unwrap();
        assert_eq!(&key_file_public_key(&path).unwrap(), expected.key_data());
    }

    #[test]
    fn key_file_public_key_reads_encrypted_keys_and_refuses_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k");
        let st = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "secret", "-C", "test", "-f"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(st.success());
        let expected = PublicKey::read_openssh_file(&path.with_extension("pub")).unwrap();
        assert_eq!(&key_file_public_key(&path).unwrap(), expected.key_data());
        assert!(key_file_public_key(&path.with_extension("pub")).is_err());
    }

    fn forever_request() -> Request {
        Request {
            cert_type: CertType::Host,
            key_id: "k".to_string(),
            principals: vec!["h.example".to_string()],
            valid_after: ALWAYS,
            valid_before: FOREVER,
        }
    }

    /// `text` with the blob edited by `edit`.
    fn edited(text: &str, edit: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut fields: Vec<&str> = text.splitn(3, ' ').collect();
        let mut blob = certificate_blob(text).unwrap();
        edit(&mut blob);
        let encoded = Base64::encode_string(&blob);
        fields[1] = &encoded;
        fields.join(" ")
    }

    /// A redundant leading zero byte on both ECDSA signature integers, as
    /// trezor-agent returns them.
    fn pad_ecdsa_signature(blob: &mut Vec<u8>) {
        let at = certificate_offsets(blob).unwrap().signature;
        let mut rest = &blob[at..];
        let sig = Vec::<u8>::decode(&mut rest).unwrap();
        let mut sig = sig.as_slice();
        let algorithm = String::decode(&mut sig).unwrap();
        let ints = Vec::<u8>::decode(&mut sig).unwrap();
        let mut ints = ints.as_slice();
        let mut padded = Vec::new();
        for _ in 0..2 {
            let mut i = Vec::<u8>::decode(&mut ints).unwrap();
            i.insert(0, 0);
            i.encode(&mut padded).unwrap();
        }
        let mut signature = Vec::new();
        algorithm.encode(&mut signature).unwrap();
        padded.encode(&mut signature).unwrap();
        blob.truncate(at);
        signature.encode(blob).unwrap();
    }

    #[test]
    fn forever_certificate_is_kept_as_issued_and_verified() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, subject, text) = host_cert(dir.path(), "ed25519", "always:forever");
        assert!(
            Certificate::from_openssh(&text).is_err(),
            "ssh-key now parses forever"
        );
        let issued = parse_certificate(&text).unwrap();
        assert!(issued.forever.is_some());
        assert!(!issued.reencoded_signature);
        assert_eq!(issued.to_openssh().unwrap(), text);
        validate(&issued, &ca, subject.key_data(), &forever_request()).unwrap();

        let bounded = Request {
            valid_after: 1,
            valid_before: 2,
            ..forever_request()
        };
        let err = validate(&issued, &ca, subject.key_data(), &bounded).unwrap_err();
        assert!(err.to_string().contains("validity differs"), "{err}");
        let user = Request {
            cert_type: CertType::User,
            ..forever_request()
        };
        let err = validate(&issued, &ca, subject.key_data(), &user).unwrap_err();
        assert!(err.to_string().contains("not a user certificate"), "{err}");

        // A changed byte in the signed part, here the nonce.
        let tampered = parse_certificate(&edited(&text, |b| b[40] ^= 1)).unwrap();
        let err = validate(&tampered, &ca, subject.key_data(), &forever_request()).unwrap_err();
        assert!(err.to_string().contains("does not verify"), "{err}");
    }

    #[test]
    fn forever_certificate_with_padded_ecdsa_signature() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, subject, text) = host_cert(dir.path(), "ecdsa", "always:forever");
        let padded = edited(&text, pad_ecdsa_signature);
        let issued = parse_certificate(&padded).unwrap();
        assert!(issued.reencoded_signature);
        assert!(issued.forever.is_some());
        // ssh-keygen's own certificate is minimally encoded already.
        assert_eq!(issued.to_openssh().unwrap(), text);
        validate(&issued, &ca, subject.key_data(), &forever_request()).unwrap();
    }

    #[test]
    fn bounded_certificate_at_ssh_key_limit_is_not_forever() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, subject, text) = host_cert(dir.path(), "ed25519", "always:0x7fffffffffffffff");
        let issued = parse_certificate(&text).unwrap();
        assert!(issued.forever.is_none());
        let err = validate(&issued, &ca, subject.key_data(), &forever_request()).unwrap_err();
        assert!(err.to_string().contains("validity differs"), "{err}");
    }
}
